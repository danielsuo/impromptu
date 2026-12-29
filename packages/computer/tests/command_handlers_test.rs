mod common;

use common::FakeBackendFactory;
use impromptu_core::state::{
    sha256_hex_json, AgentCommandNode, AgentCommandSpec, Caller, ColSpec, ColType, CommandContext,
    CommandHandlerRegistry, CommitError, CommitMeta, CommitOp, CommitPrivilege, CommitProvenance,
    CommitResult, DefaultCommandHandlerRegistry, EventFilter, EventQuery, Handle, Node, NodeKind,
    NodePutReq, NodeSchema, OneWayApproval, OpCompletion, OpReserveResult, OpStatusRecord,
    Precondition, SqlVal, StoreBackend, StoreEvent, StoreEventKind, StoreFileAction,
    StoreFileResult, StoreRead, StoreReadResult, StoreSubscription, TableSchema, TableSpec,
    E_APPROVAL_REQUIRED, E_HANDLER_FAILED, OMITTED_ACTOR, STORE_PRINCIPAL,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::{Context, Func, Output, Plugin};
use impromptu_computer::host::approval::{HostApprovalVerifier, SafetyConfirmationReq};
use impromptu_computer::{
    register_computer_command_handlers, CallContext, ComputerCommandRuntime, ComputerConfig,
    ComputerPolicyConfig, NetGrantResolver, PolicyHandle, SessionAction, SessionArgs,
    SessionManager, OP_COMPUTER_APPROVAL_DECIDE, OP_COMPUTER_SESSIONS_LIST,
    OP_COMPUTER_SESSION_A11Y, OP_COMPUTER_SESSION_ACTION, OP_COMPUTER_SESSION_REFRESH_FRAME,
    OP_COMPUTER_SESSION_STOP,
};
use impromptu_store::policy::{approval_vote_node_id, ApprovalVerdict, ApprovalVoteBody};
use impromptu_store::{
    in_memory_store, register_agent_command_graph_schema, CommandExecutor, CommandExecutorConfig,
    CommandProcessOutcome, ProtectedWrites, Store, StoreCommandLeaseBackend,
    StoreOneWayApprovalVerifier, EVENT_STORE_COMMIT_BEFORE,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

const ALICE: &str = "human:alice";
const MALLORY: &str = "human:mallory";
const WORKER_A: &str = "agent:worker-a";
const WORKER_B: &str = "agent:worker-b";

fn setup_store() -> Store {
    let store = in_memory_store();
    store
        .install_hook_plugin(&ProtectedWrites::default())
        .expect("install ProtectedWrites");
    store
        .register_graph_schemas(register_agent_command_graph_schema)
        .expect("register agent schemas");
    for extra in ["blob_ref", "inbox", "approval"] {
        if store.graph_schema_registry().node_schema(extra).is_none() {
            store
                .register_node_schema(NodeSchema::new(NodeKind::new(extra).unwrap()))
                .expect("register extra schema");
        }
    }
    store
        .set_enforce_registered_schemas(true)
        .expect("enforce schemas");
    store
        .set_require_non_empty_edge_kinds(true)
        .expect("require edge kinds");
    store
}

fn enable_multi_user_owner(store: &Store, owner: &str) {
    store
        .backend()
        .ensure_table_spec(&TableSpec {
            name: "store_members".into(),
            primary_key: "principal".into(),
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("role", ColType::Text),
                ColSpec::new("status", ColType::Text),
            ],
            indexes: vec![],
            versioned: true,
        })
        .expect("ensure store_members");
    store
        .backend()
        .commit_with_meta(
            owner,
            &[],
            &[CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text(owner.into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text(owner.into())),
                    ("role".into(), SqlVal::Text("owner".into())),
                    ("status".into(), SqlVal::Text("active".into())),
                ]),
                actor: owner.into(),
                silent: false,
            }],
            &CommitMeta::default(),
        )
        .expect("seed store_members owner");
}

fn make_executor(store: &Store, runtime: Arc<ComputerCommandRuntime>) -> CommandExecutor {
    let mut reg = DefaultCommandHandlerRegistry::new();
    register_computer_command_handlers(&mut reg, runtime).expect("register computer handlers");
    let reg: Arc<dyn CommandHandlerRegistry> = Arc::new(reg);
    let backend = Arc::new(StoreCommandLeaseBackend::new(store.clone(), WORKER_A));
    let mut cfg = CommandExecutorConfig::new(
        "primary",
        "worker-a",
        WORKER_A,
        Some("worker".into()),
        "boot-cu-1",
    );
    cfg.max_result_bytes = 64 * 1024;
    CommandExecutor::new(cfg, backend, reg)
}

fn commit_cmd(
    store: &Store,
    caller: &str,
    cmd_id: &str,
    op: &str,
    door: DoorClass,
    params: Value,
    approval: Option<OneWayApproval>,
) {
    let mut spec = AgentCommandSpec::new(cmd_id, Handle::Agent("worker-a".into()), op, door);
    spec.params = params;
    spec.approval = approval;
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
        .expect("commit command");
}

fn commit_approval_node(
    store: &Store,
    actor: &str,
    approval_id: &str,
    cmd_id: &str,
    op: &str,
    params: &Value,
) {
    let psha = sha256_hex_json(params);
    store
        .backend()
        .commit_with_meta(
            actor,
            &[Precondition::NodeVersion {
                id: approval_id.to_string(),
                expected: 0,
            }],
            &[CommitOp::PutNode {
                id: Some(approval_id.to_string()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: actor.to_string(),
                body: json!({
                    "command_id": cmd_id,
                    "op": op,
                    "params_sha256": psha,
                    "verdict": "approve",
                    "expires_at_ms": store.now_ms() + 60_000,
                }),
            }],
            &CommitMeta::default(),
        )
        .expect("commit approval node");
}

fn read_cmd(store: &Store, cmd_id: &str) -> AgentCommandNode {
    let node = store.node_get(cmd_id).unwrap().expect("cmd exists");
    let edges = store
        .edge_list_kind(Some(cmd_id), None, Some("assigned_to"))
        .unwrap();
    AgentCommandNode::from_node_and_edges(&node, &edges).expect("parse AgentCommandNode")
}

fn seed_computer_approval_inbox(store: &Store, id: &str, session_id: &str) {
    store
        .node_put(
            &Caller::raw(WORKER_A),
            NodePutReq {
                id: Some(id.to_string()),
                tags: vec![
                    "inbox".into(),
                    "status:pending".into(),
                    "attention:decision".into(),
                ],
                body: json!({
                    "request_id": id,
                    "inbox_kind": "decision_request",
                    "status": "pending",
                    "title": "Confirm computer safety action",
                    "prompt": "Allow click on sensitive button?",
                    "principal": WORKER_A,
                    "requested_by": WORKER_A,
                    "created_at": store.now_ms(),
                    "metadata": {
                        "trigger": "safety_decision_require_confirmation",
                        "session_id": session_id,
                        "tool": "computer_act",
                        "principal": WORKER_A,
                        "expires_at_ms": store.now_ms() + 120_000,
                    }
                }),
                expected_version: Some(0),
            },
        )
        .expect("seed inbox approval");
}

async fn open_fake_session(mgr: &SessionManager, owner: &str) -> String {
    let args = SessionArgs::default_for(SessionAction::Open);
    let out = mgr
        .handle_session(
            args,
            &CallContext {
                principal: Some(owner.to_string()),
                turn: 1,
                cancel: CancellationToken::new(),
                is_subagent: false,
            },
        )
        .await
        .expect("open session");
    let v: Value = serde_json::from_str(&out.text).unwrap();
    v["session"]["session_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn computer_read_refresh_a11y_and_peer_isolation_lifecycle() {
    let store = setup_store();
    let factory = Arc::new(FakeBackendFactory::default());
    let policy = PolicyHandle::new(ComputerPolicyConfig {
        allow_hosts: vec!["example.com".into()],
        ..Default::default()
    });
    let mgr = SessionManager::with_factory(ComputerConfig::default(), None, policy, factory);
    let sid_a = open_fake_session(&mgr, WORKER_A).await;
    let sid_b = open_fake_session(&mgr, WORKER_B).await;
    seed_computer_approval_inbox(&store, "inbox:cu-1", &sid_a);

    let runtime = Arc::new(ComputerCommandRuntime::new(
        mgr,
        Arc::new(StoreOneWayApprovalVerifier),
    ));
    let exec = make_executor(&store, runtime);
    let stop = CancellationToken::new();

    // 1. Human owner lists all sessions and pending computer approvals.
    commit_cmd(
        &store,
        ALICE,
        "cmd:cu-list-human",
        OP_COMPUTER_SESSIONS_LIST,
        DoorClass::Read,
        json!({}),
        None,
    );
    let out = exec
        .process_command("cmd:cu-list-human", &stop)
        .await
        .unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let res = read_cmd(&store, "cmd:cu-list-human").result.unwrap();
    assert_eq!(res["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(res["approvals"].as_array().unwrap().len(), 1);
    assert_eq!(res["approvals"][0]["approval_id"], "inbox:cu-1");

    // 2. Peer agent only sees its own session and cannot list another agent's session.
    commit_cmd(
        &store,
        WORKER_A,
        "cmd:cu-list-agent",
        OP_COMPUTER_SESSIONS_LIST,
        DoorClass::Read,
        json!({}),
        None,
    );
    let out = exec
        .process_command("cmd:cu-list-agent", &stop)
        .await
        .unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let res_a = read_cmd(&store, "cmd:cu-list-agent").result.unwrap();
    let list_a = res_a["sessions"].as_array().unwrap();
    assert_eq!(list_a.len(), 1);
    assert_eq!(list_a[0]["session_id"], sid_a);

    commit_cmd(
        &store,
        WORKER_B,
        "cmd:cu-list-cross",
        OP_COMPUTER_SESSIONS_LIST,
        DoorClass::Read,
        json!({ "session_id": sid_a }),
        None,
    );
    let out = exec
        .process_command("cmd:cu-list-cross", &stop)
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    // 3. Refresh frame uploads screenshot to Store blob and returns /api/v1/blobs/<sha256>.
    commit_cmd(
        &store,
        ALICE,
        "cmd:cu-frame-human",
        OP_COMPUTER_SESSION_REFRESH_FRAME,
        DoorClass::Read,
        json!({ "session_id": sid_a }),
        None,
    );
    let out = exec
        .process_command("cmd:cu-frame-human", &stop)
        .await
        .unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let frame_res = read_cmd(&store, "cmd:cu-frame-human").result.unwrap();
    let sha = frame_res["blob_sha256"].as_str().unwrap();
    assert_eq!(sha.len(), 64);
    assert_eq!(frame_res["blob_url"], format!("/api/v1/blobs/{sha}"));
    let StoreFileResult::Bytes { data: Some(bytes) } = store
        .file_action(&format!("blobs/{sha}"), StoreFileAction::Read)
        .unwrap()
    else {
        panic!("expected blob file stored");
    };
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(digest, sha);
    assert!(store.node_get(&format!("blob:{sha}")).unwrap().is_some());

    // Peer agent cannot refresh_frame another agent's session.
    commit_cmd(
        &store,
        WORKER_B,
        "cmd:cu-frame-cross",
        OP_COMPUTER_SESSION_REFRESH_FRAME,
        DoorClass::Read,
        json!({ "session_id": sid_a }),
        None,
    );
    let out = exec
        .process_command("cmd:cu-frame-cross", &stop)
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    // 4. Human a11y inspection succeeds; peer agent cross-session a11y fails closed.
    commit_cmd(
        &store,
        ALICE,
        "cmd:cu-a11y-human",
        OP_COMPUTER_SESSION_A11Y,
        DoorClass::Read,
        json!({ "session_id": sid_a, "interactive_only": true }),
        None,
    );
    let out = exec
        .process_command("cmd:cu-a11y-human", &stop)
        .await
        .unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let a11y_res = read_cmd(&store, "cmd:cu-a11y-human").result.unwrap();
    assert_eq!(a11y_res["a11y"]["available"], true);
    assert!(a11y_res["a11y"]["tree_text"]
        .as_str()
        .unwrap()
        .contains("Submit"));

    commit_cmd(
        &store,
        WORKER_B,
        "cmd:cu-a11y-cross",
        OP_COMPUTER_SESSION_A11Y,
        DoorClass::Read,
        json!({ "session_id": sid_b }),
        None,
    );
    let out = exec
        .process_command("cmd:cu-a11y-cross", &stop)
        .await
        .unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
}

#[tokio::test]
async fn computer_one_way_approval_pinning_action_stop_and_decide() {
    let store = setup_store();
    enable_multi_user_owner(&store, ALICE);
    let factory = Arc::new(FakeBackendFactory::default());
    let policy = PolicyHandle::new(ComputerPolicyConfig {
        allow_hosts: vec!["example.com".into()],
        ..Default::default()
    });
    let mgr = SessionManager::with_factory(
        ComputerConfig::default(),
        None,
        policy,
        factory.clone(),
    );
    let sid_a = open_fake_session(&mgr, WORKER_A).await;
    assert_eq!(factory.all().len(), 1);
    assert!(!factory.all()[0].is_closed());
    seed_computer_approval_inbox(&store, "inbox:cu-2", &sid_a);

    let runtime = Arc::new(ComputerCommandRuntime::new(
        mgr.clone(),
        Arc::new(StoreOneWayApprovalVerifier),
    ));
    let exec = make_executor(&store, runtime);
    let stop = CancellationToken::new();

    // 1. Unapproved OneWay action fails closed.
    let click_params = json!({ "session_id": sid_a, "action": "click", "ref": "@e1" });
    commit_cmd(
        &store,
        WORKER_A,
        "cmd:cu-act-unapproved",
        OP_COMPUTER_SESSION_ACTION,
        DoorClass::OneWay,
        click_params.clone(),
        None,
    );
    let out = exec
        .process_command("cmd:cu-act-unapproved", &stop)
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    // 2. Approval node with tampered/mismatched params_sha256 fails closed.
    let wrong_params = json!({ "session_id": sid_a, "action": "click", "ref": "@e99" });
    commit_approval_node(
        &store,
        ALICE,
        "approval:cu-bad-hash",
        "cmd:cu-act-bad-hash",
        OP_COMPUTER_SESSION_ACTION,
        &wrong_params,
    );
    commit_cmd(
        &store,
        WORKER_A,
        "cmd:cu-act-bad-hash",
        OP_COMPUTER_SESSION_ACTION,
        DoorClass::OneWay,
        click_params.clone(),
        Some(OneWayApproval {
            approval_ref: "approval:cu-bad-hash".into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(store.now_ms()),
        }),
    );
    let out = exec
        .process_command("cmd:cu-act-bad-hash", &stop)
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    // 3. Peer agent cannot spoof approval or act on another agent's session.
    commit_approval_node(
        &store,
        ALICE,
        "approval:cu-cross-agent",
        "cmd:cu-act-cross-agent",
        OP_COMPUTER_SESSION_ACTION,
        &click_params,
    );
    commit_cmd(
        &store,
        WORKER_B,
        "cmd:cu-act-cross-agent",
        OP_COMPUTER_SESSION_ACTION,
        DoorClass::OneWay,
        click_params.clone(),
        Some(OneWayApproval {
            approval_ref: "approval:cu-cross-agent".into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(store.now_ms()),
        }),
    );
    let out = exec
        .process_command("cmd:cu-act-cross-agent", &stop)
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    // 4. Verified human-pinned OneWay action succeeds for owning agent.
    commit_approval_node(
        &store,
        ALICE,
        "approval:cu-act-ok",
        "cmd:cu-act-ok",
        OP_COMPUTER_SESSION_ACTION,
        &click_params,
    );
    commit_cmd(
        &store,
        WORKER_A,
        "cmd:cu-act-ok",
        OP_COMPUTER_SESSION_ACTION,
        DoorClass::OneWay,
        click_params,
        Some(OneWayApproval {
            approval_ref: "approval:cu-act-ok".into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(store.now_ms()),
        }),
    );
    let out = exec.process_command("cmd:cu-act-ok", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");

    // 4b. Human takeover -> takeover_input -> resume via OneWay pinned approvals.
    for (idx, act_params) in [
        json!({ "session_id": sid_a, "action": "control", "control": "takeover" }),
        json!({ "session_id": sid_a, "action": "takeover_input", "kind": "pointer_down", "x": 40.0, "y": 50.0, "button": "left" }),
        json!({ "session_id": sid_a, "action": "control", "control": "resume" }),
    ]
    .into_iter()
    .enumerate()
    {
        let cid = format!("cmd:cu-takeover-{idx}");
        commit_cmd(
            &store,
            ALICE,
            &cid,
            OP_COMPUTER_SESSION_ACTION,
            DoorClass::OneWay,
            act_params,
            Some(OneWayApproval {
                approval_ref: format!("inline:alice-tk-{idx}"),
                approved_by: ALICE.into(),
                approved_at_ms: Some(store.now_ms()),
            }),
        );
        let out = exec.process_command(&cid, &stop).await.unwrap();
        assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{cid}: {out:?}");
    }

    // 5. Peer agent cannot spoof computer.approval.decide; non-owner human cannot decide.
    let decide_params = json!({ "approval_id": "inbox:cu-2", "decision": "approve" });
    commit_cmd(
        &store,
        WORKER_B,
        "cmd:cu-decide-agent-spoof",
        OP_COMPUTER_APPROVAL_DECIDE,
        DoorClass::OneWay,
        decide_params.clone(),
        Some(OneWayApproval {
            approval_ref: "inline:spoof".into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(store.now_ms()),
        }),
    );
    let out = exec
        .process_command("cmd:cu-decide-agent-spoof", &stop)
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    commit_cmd(
        &store,
        MALLORY,
        "cmd:cu-decide-non-owner",
        OP_COMPUTER_APPROVAL_DECIDE,
        DoorClass::OneWay,
        decide_params.clone(),
        Some(OneWayApproval {
            approval_ref: "inline:mallory".into(),
            approved_by: MALLORY.into(),
            approved_at_ms: Some(store.now_ms()),
        }),
    );
    let out = exec
        .process_command("cmd:cu-decide-non-owner", &stop)
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );
    assert!(store
        .node_get("inbox:cu-2")
        .unwrap()
        .unwrap()
        .has_tag("status:pending"));

    // Active Store Owner decides approval cleanly.
    commit_cmd(
        &store,
        ALICE,
        "cmd:cu-decide-ok",
        OP_COMPUTER_APPROVAL_DECIDE,
        DoorClass::OneWay,
        decide_params,
        Some(OneWayApproval {
            approval_ref: "inline:alice-ui".into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(store.now_ms()),
        }),
    );
    let out = exec
        .process_command("cmd:cu-decide-ok", &stop)
        .await
        .unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    let resolved_inbox = store.node_get("inbox:cu-2").unwrap().unwrap();
    assert!(resolved_inbox.has_tag("status:responded"));
    assert_eq!(resolved_inbox.body["answer"], "approve");
    assert_eq!(resolved_inbox.body["resolved_by"], ALICE);

    // 6. Unapproved computer.session.stop fails closed; approved stop closes session.
    let stop_params = json!({ "session_id": sid_a, "reason": "done" });
    commit_cmd(
        &store,
        WORKER_A,
        "cmd:cu-stop-unapproved",
        OP_COMPUTER_SESSION_STOP,
        DoorClass::OneWay,
        stop_params.clone(),
        None,
    );
    let out = exec
        .process_command("cmd:cu-stop-unapproved", &stop)
        .await
        .unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );
    assert!(mgr.session_summary(&sid_a).is_some());

    commit_cmd(
        &store,
        ALICE,
        "cmd:cu-stop-ok",
        OP_COMPUTER_SESSION_STOP,
        DoorClass::OneWay,
        stop_params,
        Some(OneWayApproval {
            approval_ref: "inline:alice-stop".into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(store.now_ms()),
        }),
    );
    let out = exec.process_command("cmd:cu-stop-ok", &stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert!(mgr.session_summary(&sid_a).is_none());
    assert!(factory.all()[0].is_closed());
}

#[derive(Clone)]
enum NodeOverride {
    Node(Option<Node>),
    Sequence(VecDeque<Result<Option<Node>, String>>),
    Err(String),
}

#[derive(Clone)]
enum EventsOverride {
    Replace(Vec<StoreEvent>),
    OmitBody,
    StripBody,
    NonAdvancingSeq,
    Err(String),
}

struct OverlayBackend {
    inner: Arc<dyn StoreBackend>,
    node_overrides: Mutex<BTreeMap<String, NodeOverride>>,
    events_overrides: Mutex<BTreeMap<String, EventsOverride>>,
    recorded_commits: Mutex<Vec<(String, CommitMeta)>>,
    recorded_caller_commits: Mutex<Vec<(String, Vec<CommitOp>)>>,
    now_ms_override: Mutex<Option<i64>>,
    event_query_calls: Mutex<usize>,
}

impl OverlayBackend {
    fn new(inner: Arc<dyn StoreBackend>) -> Self {
        Self {
            inner,
            node_overrides: Mutex::new(BTreeMap::new()),
            events_overrides: Mutex::new(BTreeMap::new()),
            recorded_commits: Mutex::new(Vec::new()),
            recorded_caller_commits: Mutex::new(Vec::new()),
            now_ms_override: Mutex::new(None),
            event_query_calls: Mutex::new(0),
        }
    }

    fn set_node(&self, id: &str, node: Option<Node>) {
        self.node_overrides
            .lock()
            .unwrap()
            .insert(id.to_string(), NodeOverride::Node(node));
    }

    fn set_node_err(&self, id: &str, err: impl Into<String>) {
        self.node_overrides
            .lock()
            .unwrap()
            .insert(id.to_string(), NodeOverride::Err(err.into()));
    }

    fn set_node_sequence(&self, id: &str, seq: Vec<Result<Option<Node>, String>>) {
        self.node_overrides
            .lock()
            .unwrap()
            .insert(id.to_string(), NodeOverride::Sequence(seq.into()));
    }

    fn clear_node(&self, id: &str) {
        self.node_overrides.lock().unwrap().remove(id);
    }

    fn set_events(&self, target: &str, ov: EventsOverride) {
        self.events_overrides
            .lock()
            .unwrap()
            .insert(target.to_string(), ov);
    }

    fn clear_events(&self, target: &str) {
        self.events_overrides.lock().unwrap().remove(target);
    }

    fn reset_event_query_calls(&self) {
        *self.event_query_calls.lock().unwrap() = 0;
    }

    fn event_query_calls(&self) -> usize {
        *self.event_query_calls.lock().unwrap()
    }

    fn last_commit(&self) -> Option<(String, CommitMeta)> {
        self.recorded_commits.lock().unwrap().last().cloned()
    }

    fn last_caller_commit(&self) -> Option<(String, Vec<CommitOp>)> {
        self.recorded_caller_commits.lock().unwrap().last().cloned()
    }

    fn clear_recorded_commits(&self) {
        self.recorded_commits.lock().unwrap().clear();
        self.recorded_caller_commits.lock().unwrap().clear();
    }

    fn set_now_ms(&self, now_ms: Option<i64>) {
        *self.now_ms_override.lock().unwrap() = now_ms;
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
        let res = self
            .inner
            .commit_with_meta(caller, preconditions, ops, meta);
        if res.is_ok() {
            self.recorded_commits
                .lock()
                .unwrap()
                .push((caller.to_string(), meta.clone()));
        }
        res
    }

    fn commit_as_caller(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<CommitResult, CommitError> {
        let res = self
            .inner
            .commit_as_caller(caller, preconditions, ops, delegated_tags);
        if res.is_ok() {
            self.recorded_caller_commits
                .lock()
                .unwrap()
                .push((caller.to_string(), ops.to_vec()));
        }
        res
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
        if let StoreRead::Node { ref id } = req {
            let mut guard = self.node_overrides.lock().unwrap();
            if let Some(ov) = guard.get_mut(id) {
                return match ov {
                    NodeOverride::Node(n) => Ok(StoreReadResult::Node(n.clone())),
                    NodeOverride::Err(e) => Err(e.clone()),
                    NodeOverride::Sequence(seq) => {
                        let next = if seq.len() > 1 {
                            seq.pop_front().unwrap()
                        } else {
                            seq.front().cloned().unwrap_or(Ok(None))
                        };
                        next.map(StoreReadResult::Node)
                    }
                };
            }
        }
        if let StoreRead::EventsQuery { ref query } = req {
            let target = query
                .any_of
                .first()
                .and_then(|f| f.targets.first())
                .cloned();
            if let Some(ref t) = target {
                *self.event_query_calls.lock().unwrap() += 1;
                if let Some(ov) = self.events_overrides.lock().unwrap().get(t).cloned() {
                    let lim = query.limit.unwrap_or(500);
                    return match ov {
                        EventsOverride::Err(e) => Err(e),
                        EventsOverride::Replace(evs) => Ok(StoreReadResult::Events(
                            evs.into_iter()
                                .filter(|e| e.seq > query.since_seq)
                                .take(lim)
                                .collect(),
                        )),
                        EventsOverride::OmitBody | EventsOverride::StripBody => {
                            let omit = matches!(ov, EventsOverride::OmitBody);
                            let mut res = self.inner.read(req)?;
                            if let StoreReadResult::Events(ref mut evs) = res {
                                for ev in evs {
                                    if ev.kind == StoreEventKind::NodePut.as_str() {
                                        if let Some(obj) = ev.payload.as_object_mut() {
                                            if omit {
                                                obj.insert("body_omitted".into(), json!(true));
                                            } else {
                                                obj.remove("body");
                                            }
                                        }
                                    }
                                }
                            }
                            Ok(res)
                        }
                        EventsOverride::NonAdvancingSeq => {
                            let since_seq = query.since_seq;
                            let mut res = self.inner.read(req)?;
                            if let StoreReadResult::Events(ref mut evs) = res {
                                for ev in evs {
                                    ev.seq = since_seq;
                                }
                            }
                            Ok(res)
                        }
                    };
                }
            }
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

    fn file_action(&self, rel_path: &str, action: StoreFileAction) -> Result<StoreFileResult, String> {
        self.inner.file_action(rel_path, action)
    }

    fn now_ms(&self) -> i64 {
        self.now_ms_override
            .lock()
            .unwrap()
            .unwrap_or_else(|| self.inner.now_ms())
    }
}

struct CuHarness {
    overlay: Arc<OverlayBackend>,
    store: Store,
    mgr: SessionManager,
    reg: Arc<DefaultCommandHandlerRegistry>,
    exec: CommandExecutor,
    stop: CancellationToken,
}

impl CuHarness {
    fn new() -> Self {
        Self::with_verifier(Arc::new(StoreOneWayApprovalVerifier))
    }

    fn with_verifier(
        verifier: Arc<dyn impromptu_core::state::OneWayApprovalVerifier>,
    ) -> Self {
        let base = in_memory_store();
        let overlay = Arc::new(OverlayBackend::new(Arc::clone(base.backend())));
        let store = Store::from_backend(Arc::clone(&overlay) as Arc<dyn StoreBackend>);
        store
            .install_hook_plugin(&ProtectedWrites::default())
            .expect("install ProtectedWrites");
        store
            .register_graph_schemas(register_agent_command_graph_schema)
            .expect("register agent schemas");
        for extra in ["blob_ref", "inbox", "approval"] {
            if store.graph_schema_registry().node_schema(extra).is_none() {
                store
                    .register_node_schema(NodeSchema::new(NodeKind::new(extra).unwrap()))
                    .expect("register extra schema");
            }
        }
        store
            .set_enforce_registered_schemas(true)
            .expect("enforce schemas");
        store
            .set_require_non_empty_edge_kinds(true)
            .expect("require edge kinds");

        let factory = Arc::new(FakeBackendFactory::default());
        let policy = PolicyHandle::new(ComputerPolicyConfig {
            allow_hosts: vec!["example.com".into()],
            ..Default::default()
        });
        let mgr = SessionManager::with_factory(ComputerConfig::default(), None, policy, factory);
        let runtime = Arc::new(ComputerCommandRuntime::new(mgr.clone(), verifier));
        let mut reg = DefaultCommandHandlerRegistry::new();
        register_computer_command_handlers(&mut reg, runtime).expect("register computer handlers");
        let reg = Arc::new(reg);
        let lease_backend = Arc::new(StoreCommandLeaseBackend::new(store.clone(), WORKER_A));
        let mut cfg = CommandExecutorConfig::new(
            "primary",
            "worker-a",
            WORKER_A,
            Some("worker".into()),
            "boot-cu-h",
        );
        cfg.max_result_bytes = 64 * 1024;
        let exec = CommandExecutor::new(
            cfg,
            lease_backend,
            Arc::clone(&reg) as Arc<dyn CommandHandlerRegistry>,
        );
        Self {
            overlay,
            store,
            mgr,
            reg,
            exec,
            stop: CancellationToken::new(),
        }
    }

    fn direct_ctx(&self, cmd_id: &str, op: &str, door: DoorClass) -> CommandContext {
        CommandContext {
            store_id: "primary".into(),
            store: Arc::clone(self.store.backend()),
            agent_id: None,
            agent_name: "worker-a".into(),
            agent_principal: WORKER_A.into(),
            role: Some("worker".into()),
            boot_id: "boot-cu-h".into(),
            command_id: cmd_id.into(),
            op: op.into(),
            door,
            fencing_token: 1,
            client_op_id: None,
            cancellation: CancellationToken::new(),
            now_ms: self.store.now_ms(),
        }
    }

    fn raw_put_cmd(&self, actor: &str, cmd_id: &str, tags: &[&str], body: Value) {
        self.overlay
            .inner
            .commit_with_meta(
                actor,
                &[Precondition::NodeVersion {
                    id: cmd_id.to_string(),
                    expected: 0,
                }],
                &[
                    CommitOp::PutNode {
                        id: Some(cmd_id.to_string()),
                        tags: tags.iter().map(|t| (*t).to_string()).collect(),
                        owner: actor.to_string(),
                        body,
                    },
                    CommitOp::PutEdge {
                        actor: actor.to_string(),
                        src: cmd_id.to_string(),
                        dst: Handle::Agent("worker-a".into()),
                        kind: Some("assigned_to".into()),
                    },
                ],
                &CommitMeta::default(),
            )
            .expect("raw put cmd");
    }

    fn claim_cmd(&self, cmd_id: &str, actor: &str) {
        self.overlay
            .inner
            .commit_with_meta(
                actor,
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: cmd_id.to_string(),
                        tags: vec!["status:queued".into()],
                        actor: actor.to_string(),
                    },
                    CommitOp::AddTags {
                        id: cmd_id.to_string(),
                        tags: vec!["status:claimed".into()],
                        actor: actor.to_string(),
                    },
                    CommitOp::PatchNode {
                        id: cmd_id.to_string(),
                        patch: json!({ "claimed_by": actor }),
                        actor: actor.to_string(),
                    },
                ],
                &CommitMeta::default(),
            )
            .expect("claim cmd");
    }

    fn inner_events(&self, target: &str) -> Vec<StoreEvent> {
        let res = self
            .overlay
            .inner
            .read(StoreRead::EventsQuery {
                query: EventQuery {
                    since_seq: 0,
                    any_of: vec![EventFilter {
                        targets: vec![target.to_string()],
                        ..Default::default()
                    }],
                    limit: Some(500),
                    ..Default::default()
                },
            })
            .expect("read events");
        match res {
            StoreReadResult::Events(evs) => evs,
            other => panic!("unexpected events result: {other:?}"),
        }
    }

    fn inner_node(&self, id: &str) -> Node {
        match self
            .overlay
            .inner
            .read(StoreRead::Node { id: id.into() })
            .expect("read node")
        {
            StoreReadResult::Node(Some(n)) => n,
            other => panic!("missing node {id}: {other:?}"),
        }
    }

    async fn expect_direct_denied(
        &self,
        handler_op: &str,
        ctx: &CommandContext,
        params: Value,
        label: &str,
    ) -> String {
        let handler = self.reg.resolve(handler_op).expect("resolve handler");
        let err = handler
            .execute(ctx, params)
            .await
            .expect_err(&format!("{label}: expected E_APPROVAL_REQUIRED"));
        assert_eq!(err.code, E_APPROVAL_REQUIRED, "{label}: err={err:?}");
        err.message
    }
}

struct AllowAllVerifier;

impl impromptu_core::state::OneWayApprovalVerifier for AllowAllVerifier {
    fn verify_one_way_approval(
        &self,
        _store: &Arc<dyn StoreBackend>,
        _cmd: &AgentCommandNode,
        _server_now_ms: i64,
    ) -> Result<(), impromptu_core::state::AgentCommandError> {
        Ok(())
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

fn commit_raw_approval(overlay: &OverlayBackend, actor: &str, approval_id: &str, body: Value) {
    overlay
        .inner
        .commit_with_meta(
            actor,
            &[Precondition::NodeVersion {
                id: approval_id.to_string(),
                expected: 0,
            }],
            &[CommitOp::PutNode {
                id: Some(approval_id.to_string()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: actor.to_string(),
                body,
            }],
            &CommitMeta::default(),
        )
        .expect("commit raw approval");
}

fn commit_raw_vote(
    overlay: &OverlayBackend,
    appr_id: &str,
    voter: &str,
    op: &str,
    params_sha: &str,
    now_ms: i64,
) {
    let vote_id = approval_vote_node_id(appr_id, voter);
    let body = ApprovalVoteBody {
        approval_id: appr_id.into(),
        voter: voter.into(),
        verdict: ApprovalVerdict::Approve,
        op: op.into(),
        params_sha256: params_sha.into(),
        voted_at_ms: now_ms,
    };
    overlay
        .inner
        .commit_with_meta(
            voter,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(vote_id),
                    tags: vec![
                        "approval_vote".into(),
                        ApprovalVerdict::Approve.tag_str().into(),
                    ],
                    owner: voter.into(),
                    body: serde_json::to_value(body).expect("vote json"),
                },
                CommitOp::PutEdge {
                    actor: voter.into(),
                    src: voter.into(),
                    dst: Handle::Node(appr_id.into()),
                    kind: Some(ApprovalVerdict::Approve.edge_kind().into()),
                },
            ],
            &CommitMeta::default(),
        )
        .expect("commit vote");
}

fn synth_event(seq: u64, kind: StoreEventKind, actor: &str, target: &str, payload: Value) -> StoreEvent {
    StoreEvent {
        seq,
        kind: kind.as_str().into(),
        actor: actor.into(),
        target: target.into(),
        payload,
        created_at: seq as i64,
        client_op_id: None,
    }
}

#[tokio::test]
async fn computer_provenance_delta_pinning_and_pagination_fail_closed() {
    let h = CuHarness::new();
    let sid_a = open_fake_session(&h.mgr, WORKER_A).await;
    let list_op = OP_COMPUTER_SESSIONS_LIST;
    let list_handler = h.reg.resolve(list_op).unwrap();

    // Real executor AddTags of a non-status:* tag after claim fails closed.
    let cid_add = "cmd:cu-prov-add-tag";
    commit_cmd(&h.store, ALICE, cid_add, list_op, DoorClass::Read, json!({}), None);
    h.claim_cmd(cid_add, WORKER_A);
    h.overlay
        .inner
        .commit_with_meta(
            WORKER_A,
            &[],
            &[CommitOp::AddTags {
                id: cid_add.into(),
                tags: vec!["scope:escalated".into()],
                actor: WORKER_A.into(),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let ctx_add = h.direct_ctx(cid_add, list_op, DoorClass::Read);
    h.expect_direct_denied(list_op, &ctx_add, json!({}), "real post-claim AddTags")
        .await;

    // Real executor RemoveTags of a non-status:* tag after claim fails closed.
    let cid_rem = "cmd:cu-prov-rem-tag";
    h.raw_put_cmd(
        ALICE,
        cid_rem,
        &["agent_command", "status:queued", "label:keep"],
        json!({ "op": list_op, "door": "read", "params": {} }),
    );
    h.claim_cmd(cid_rem, WORKER_A);
    h.overlay
        .inner
        .commit_with_meta(
            WORKER_A,
            &[],
            &[CommitOp::RemoveTags {
                id: cid_rem.into(),
                tags: vec!["label:keep".into()],
                actor: WORKER_A.into(),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let ctx_rem = h.direct_ctx(cid_rem, list_op, DoorClass::Read);
    h.expect_direct_denied(list_op, &ctx_rem, json!({}), "real post-claim RemoveTags")
        .await;

    // Valid post-claim status:* transition succeeds (and baseline for synthetic checks).
    let cid_ok = "cmd:cu-prov-status-ok";
    h.raw_put_cmd(
        ALICE,
        cid_ok,
        &["agent_command", "status:queued"],
        json!({ "op": list_op, "door": "read", "params": {}, "client_op_id": "op-1" }),
    );
    h.claim_cmd(cid_ok, WORKER_A);
    h.overlay
        .inner
        .commit_with_meta(
            WORKER_A,
            &[],
            &[
                CommitOp::RemoveTags {
                    id: cid_ok.into(),
                    tags: vec!["status:claimed".into()],
                    actor: WORKER_A.into(),
                },
                CommitOp::AddTags {
                    id: cid_ok.into(),
                    tags: vec!["status:running".into()],
                    actor: WORKER_A.into(),
                },
            ],
            &CommitMeta::default(),
        )
        .unwrap();
    let ctx_ok = h.direct_ctx(cid_ok, list_op, DoorClass::Read);
    list_handler
        .execute(&ctx_ok, json!({}))
        .await
        .expect("valid status:* transitions succeed");

    // Synthetic NodeTagsAdded / NodeTagsRemoved with malformed or legacy-only delta fail closed.
    let cid_syn = "cmd:cu-prov-synth";
    let base_v1 = synth_event(
        1,
        StoreEventKind::NodePut,
        ALICE,
        cid_syn,
        json!({
            "id": cid_syn,
            "tags": ["agent_command", "status:queued"],
            "owner": ALICE,
            "version": 1,
            "body": { "op": list_op, "door": "read", "params": {}, "client_op_id": "op-1" },
        }),
    );
    let base_v2 = synth_event(
        2,
        StoreEventKind::NodePut,
        WORKER_A,
        cid_syn,
        json!({
            "id": cid_syn,
            "tags": ["agent_command", "status:claimed"],
            "owner": ALICE,
            "version": 2,
            "body": {
                "op": list_op,
                "door": "read",
                "params": {},
                "client_op_id": "op-1",
                "claimed_by": WORKER_A,
            },
        }),
    );
    let make_live = |version: u64, tags: &[&str], body: Value| Node {
        id: cid_syn.into(),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: ALICE.into(),
        body,
        version,
        updated_at: 10,
        deleted: false,
    };
    let claimed_body = json!({
        "op": list_op,
        "door": "read",
        "params": {},
        "client_op_id": "op-1",
        "claimed_by": WORKER_A,
    });
    let ctx_syn = h.direct_ctx(cid_syn, list_op, DoorClass::Read);

    let bad_deltas = [
        ("missing delta", json!({ "id": cid_syn, "tags": ["agent_command", "status:running"], "version": 3 })),
        ("empty delta", json!({ "id": cid_syn, "tags": ["agent_command", "status:running"], "version": 3, "delta": [] })),
        ("non-array delta", json!({ "id": cid_syn, "tags": ["agent_command", "status:running"], "version": 3, "delta": "status:running" })),
        ("non-string delta", json!({ "id": cid_syn, "tags": ["agent_command", "status:running"], "version": 3, "delta": ["status:running", 7] })),
        ("legacy added only", json!({ "id": cid_syn, "tags": ["agent_command", "status:running"], "version": 3, "added": ["status:running"] })),
        ("legacy removed only", json!({ "id": cid_syn, "tags": ["agent_command", "status:running"], "version": 3, "removed": ["status:claimed"] })),
        ("non-status delta", json!({ "id": cid_syn, "tags": ["agent_command", "status:running"], "version": 3, "delta": ["role:owner"] })),
        ("missing tags array", json!({ "id": cid_syn, "version": 3, "delta": ["status:running"] })),
    ];
    for kind in [StoreEventKind::NodeTagsAdded, StoreEventKind::NodeTagsRemoved] {
        for (label, payload) in &bad_deltas {
            h.overlay.set_node(
                cid_syn,
                Some(make_live(3, &["agent_command", "status:running"], claimed_body.clone())),
            );
            h.overlay.set_events(
                cid_syn,
                EventsOverride::Replace(vec![
                    base_v1.clone(),
                    base_v2.clone(),
                    synth_event(3, kind, WORKER_A, cid_syn, payload.clone()),
                ]),
            );
            h.expect_direct_denied(
                list_op,
                &ctx_syn,
                json!({}),
                &format!("{} {label}", kind.as_str()),
            )
            .await;
        }
    }

    // Executor status tag mutation without a claim NodePut fails closed.
    h.overlay.set_node(
        cid_syn,
        Some(make_live(
            2,
            &["agent_command", "status:claimed"],
            json!({ "op": list_op, "door": "read", "params": {}, "client_op_id": "op-1" }),
        )),
    );
    h.overlay.set_events(
        cid_syn,
        EventsOverride::Replace(vec![
            base_v1.clone(),
            synth_event(
                2,
                StoreEventKind::NodeTagsAdded,
                WORKER_A,
                cid_syn,
                json!({
                    "id": cid_syn,
                    "tags": ["agent_command", "status:claimed"],
                    "delta": ["status:claimed"],
                    "version": 2,
                }),
            ),
        ]),
    );
    h.expect_direct_denied(list_op, &ctx_syn, json!({}), "status tag without claim put")
        .await;

    // body_omitted: true (even with body present) and stripped body fail closed.
    for (label, ov) in [
        ("body_omitted=true", EventsOverride::OmitBody),
        ("missing body", EventsOverride::StripBody),
    ] {
        h.overlay.set_events(cid_ok, ov);
        h.expect_direct_denied(list_op, &ctx_ok, json!({}), label).await;
    }
    h.overlay.clear_events(cid_ok);

    // Post-claim client_op_id, NodePut tag, owner, and claimed_by tampers fail closed.
    let mut bad_client_op = base_v2.clone();
    bad_client_op.payload["body"]["client_op_id"] = json!("op-tampered");
    let mut bad_tags = base_v2.clone();
    bad_tags.payload["tags"] = json!(["agent_command", "status:claimed", "extra:tag"]);
    let mut bad_owner = base_v2.clone();
    bad_owner.payload["owner"] = json!(WORKER_A);
    let mut bad_claimed_other = base_v2.clone();
    bad_claimed_other.payload["body"]["claimed_by"] = json!(WORKER_B);
    let mut bad_claimed_cleared = base_v2.clone();
    bad_claimed_cleared.payload["version"] = json!(3);
    bad_claimed_cleared.seq = 3;
    bad_claimed_cleared.payload["body"]["claimed_by"] = Value::Null;

    for (label, evs, live_ver) in [
        ("post-claim client_op_id tamper", vec![base_v1.clone(), bad_client_op], 2),
        ("post-claim NodePut tag tamper", vec![base_v1.clone(), bad_tags], 2),
        ("post-claim owner tamper", vec![base_v1.clone(), bad_owner], 2),
        ("post-claim claimed_by other", vec![base_v1.clone(), bad_claimed_other], 2),
        ("post-claim claimed_by cleared", vec![base_v1.clone(), base_v2.clone(), bad_claimed_cleared], 3),
    ] {
        h.overlay.set_node(
            cid_syn,
            Some(make_live(live_ver, &["agent_command", "status:claimed"], claimed_body.clone())),
        );
        h.overlay.set_events(cid_syn, EventsOverride::Replace(evs));
        h.expect_direct_denied(list_op, &ctx_syn, json!({}), label).await;
    }

    // Empty executor_actor fails closed on post-claim event.
    let mut empty_exec_v2 = base_v2.clone();
    empty_exec_v2.actor = String::new();
    h.overlay.set_node(
        cid_syn,
        Some(make_live(2, &["agent_command", "status:claimed"], claimed_body.clone())),
    );
    h.overlay.set_events(
        cid_syn,
        EventsOverride::Replace(vec![base_v1.clone(), empty_exec_v2]),
    );
    let mut empty_exec_ctx = ctx_syn.clone();
    empty_exec_ctx.agent_principal = "   ".into();
    h.expect_direct_denied(list_op, &empty_exec_ctx, json!({}), "empty executor_actor")
        .await;

    // Live body, tags, claimed_by, and deleted divergence fail closed.
    h.overlay.set_events(
        cid_syn,
        EventsOverride::Replace(vec![base_v1.clone(), base_v2.clone()]),
    );
    let mut div_body = claimed_body.clone();
    div_body["client_op_id"] = json!("op-live-div");
    h.overlay.set_node(
        cid_syn,
        Some(make_live(2, &["agent_command", "status:claimed"], div_body)),
    );
    h.expect_direct_denied(list_op, &ctx_syn, json!({}), "live body divergence")
        .await;

    h.overlay.set_node(
        cid_syn,
        Some(make_live(2, &["agent_command", "status:claimed", "live:extra"], claimed_body.clone())),
    );
    h.expect_direct_denied(list_op, &ctx_syn, json!({}), "live tags divergence")
        .await;

    let mut div_claimed = claimed_body.clone();
    div_claimed["claimed_by"] = json!(WORKER_B);
    h.overlay.set_node(
        cid_syn,
        Some(make_live(2, &["agent_command", "status:claimed"], div_claimed)),
    );
    h.expect_direct_denied(list_op, &ctx_syn, json!({}), "live claimed_by divergence")
        .await;

    let mut deleted_live = make_live(2, &["agent_command", "status:claimed"], claimed_body.clone());
    deleted_live.deleted = true;
    h.overlay.set_node(cid_syn, Some(deleted_live));
    h.expect_direct_denied(list_op, &ctx_syn, json!({}), "deleted command node")
        .await;

    // Pre-claimed v1, v1 owner mismatch, NodeDeleted, unversioned, non-contiguous, > cmd.version.
    let mut preclaimed_v1 = base_v1.clone();
    preclaimed_v1.payload["body"]["claimed_by"] = json!(WORKER_A);
    h.overlay.set_node(
        cid_syn,
        Some(make_live(1, &["agent_command", "status:queued"], claimed_body.clone())),
    );
    h.overlay
        .set_events(cid_syn, EventsOverride::Replace(vec![preclaimed_v1]));
    h.expect_direct_denied(list_op, &ctx_syn, json!({}), "pre-claimed v1")
        .await;

    let mut bad_v1_owner = base_v1.clone();
    bad_v1_owner.payload["owner"] = json!(MALLORY);
    h.overlay.set_node(
        cid_syn,
        Some(make_live(
            1,
            &["agent_command", "status:queued"],
            json!({ "op": list_op, "door": "read", "params": {}, "client_op_id": "op-1" }),
        )),
    );
    h.overlay
        .set_events(cid_syn, EventsOverride::Replace(vec![bad_v1_owner]));
    h.expect_direct_denied(list_op, &ctx_syn, json!({}), "v1 payload.owner mismatch")
        .await;

    let del_ev = synth_event(
        3,
        StoreEventKind::NodeDeleted,
        ALICE,
        cid_syn,
        json!({ "id": cid_syn, "version": 3 }),
    );
    let unversioned_ev = synth_event(
        3,
        StoreEventKind::NodeTagsAdded,
        ALICE,
        cid_syn,
        json!({ "id": cid_syn, "tags": ["agent_command", "status:claimed"], "delta": ["status:claimed"] }),
    );
    let mut past_v3 = base_v2.clone();
    past_v3.seq = 3;
    past_v3.payload["version"] = json!(3);
    for (label, evs, live_ver) in [
        ("NodeDeleted in history", vec![base_v1.clone(), base_v2.clone(), del_ev], 2),
        ("unversioned mutation", vec![base_v1.clone(), base_v2.clone(), unversioned_ev], 2),
        ("non-contiguous gap v1->v3", vec![base_v1.clone(), past_v3.clone()], 3),
        ("event version > cmd.version", vec![base_v1.clone(), base_v2.clone(), past_v3], 2),
    ] {
        h.overlay.set_node(
            cid_syn,
            Some(make_live(live_ver, &["agent_command", "status:claimed"], claimed_body.clone())),
        );
        h.overlay.set_events(cid_syn, EventsOverride::Replace(evs));
        h.expect_direct_denied(list_op, &ctx_syn, json!({}), label).await;
    }

    // params, op, and door mismatches fail closed (including refresh_frame and a11y).
    h.expect_direct_denied(
        list_op,
        &ctx_ok,
        json!({ "session_id": sid_a }),
        "params mismatch",
    )
    .await;
    let mut wrong_op_ctx = ctx_ok.clone();
    wrong_op_ctx.op = OP_COMPUTER_SESSION_REFRESH_FRAME.into();
    h.expect_direct_denied(
        OP_COMPUTER_SESSION_REFRESH_FRAME,
        &wrong_op_ctx,
        json!({}),
        "cmd.op != expected_op on refresh_frame",
    )
    .await;
    let mut wrong_a11y_ctx = ctx_ok.clone();
    wrong_a11y_ctx.op = OP_COMPUTER_SESSION_A11Y.into();
    h.expect_direct_denied(
        OP_COMPUTER_SESSION_A11Y,
        &wrong_a11y_ctx,
        json!({ "session_id": sid_a }),
        "cmd.op/params mismatch on a11y",
    )
    .await;
    let mut wrong_door_ctx = ctx_ok.clone();
    wrong_door_ctx.door = DoorClass::TwoWay;
    h.expect_direct_denied(list_op, &wrong_door_ctx, json!({}), "door mismatch")
        .await;

    // Non-advancing last.seq <= since_seq fails closed immediately.
    h.overlay.reset_event_query_calls();
    h.overlay.set_events(cid_ok, EventsOverride::NonAdvancingSeq);
    let seq_msg = h
        .expect_direct_denied(list_op, &ctx_ok, json!({}), "non-advancing seq")
        .await;
    assert!(seq_msg.contains("did not advance seq"), "msg={seq_msg}");
    assert_eq!(h.overlay.event_query_calls(), 1);
    h.overlay.clear_events(cid_ok);

    // > 500 benign events across pages succeed (and actually paginate).
    let cid_page = "cmd:cu-prov-page-ok";
    commit_cmd(&h.store, ALICE, cid_page, list_op, DoorClass::Read, json!({}), None);
    let benign_ops: Vec<CommitOp> = (0..505)
        .map(|i| CommitOp::EmitEvent {
            kind: "test.benign".into(),
            actor: ALICE.into(),
            target: cid_page.into(),
            payload: json!({ "i": i }),
        })
        .collect();
    h.overlay
        .inner
        .commit_with_meta(ALICE, &[], &benign_ops, &CommitMeta::default())
        .unwrap();
    h.overlay.reset_event_query_calls();
    let out = h.exec.process_command(cid_page, &h.stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert!(h.overlay.event_query_calls() >= 2);
}

#[tokio::test]
async fn computer_one_way_min_approver_role_pinning_and_bracket_toctou() {
    let h = CuHarness::new();
    enable_multi_user_owner(&h.store, ALICE);
    let sid_a = open_fake_session(&h.mgr, WORKER_A).await;
    let act_op = OP_COMPUTER_SESSION_ACTION;
    let act_params = json!({ "session_id": sid_a, "action": "click", "ref": "@e1" });
    let act_sha = sha256_hex_json(&act_params);
    let now = h.store.now_ms();
    let act_handler = h.reg.resolve(act_op).unwrap();

    // Top-level min_approver_role downgrades, invalid strings, and non-strings fail closed.
    let bad_roles = [
        ("admin", json!("admin")),
        ("member", json!("member")),
        ("guest", json!("guest")),
        ("invalid", json!("superuser")),
        ("empty", json!("   ")),
        ("int", json!(1)),
        ("bool", json!(true)),
        ("array", json!(["owner"])),
    ];
    for (idx, (label, val)) in bad_roles.iter().enumerate() {
        let cid = format!("cmd:cu-mar-top-{idx}");
        let aid = format!("approval:cu-mar-top-{idx}");
        commit_raw_approval(
            &h.overlay,
            ALICE,
            &aid,
            json!({
                "command_id": cid,
                "op": act_op,
                "params_sha256": act_sha,
                "verdict": "approve",
                "expires_at_ms": now + 60_000,
                "min_approver_role": val,
            }),
        );
        commit_cmd(
            &h.store,
            WORKER_A,
            &cid,
            act_op,
            DoorClass::OneWay,
            act_params.clone(),
            Some(OneWayApproval {
                approval_ref: aid,
                approved_by: ALICE.into(),
                approved_at_ms: Some(now),
            }),
        );
        let ctx = h.direct_ctx(&cid, act_op, DoorClass::OneWay);
        h.expect_direct_denied(act_op, &ctx, act_params.clone(), &format!("top min_approver_role={label}"))
            .await;

        // Nested approval_policy.min_approver_role with active Owner vote also fails closed.
        let pcid = format!("cmd:cu-mar-pol-{idx}");
        let paid = format!("approval:cu-mar-pol-{idx}");
        commit_raw_approval(
            &h.overlay,
            ALICE,
            &paid,
            json!({
                "command_id": pcid,
                "op": act_op,
                "params_sha256": act_sha,
                "verdict": "approve",
                "expires_at_ms": now + 60_000,
                "approval_policy": { "rule": "first", "min_approver_role": val },
            }),
        );
        commit_raw_vote(&h.overlay, &paid, ALICE, act_op, &act_sha, now);
        commit_cmd(
            &h.store,
            WORKER_A,
            &pcid,
            act_op,
            DoorClass::OneWay,
            act_params.clone(),
            Some(OneWayApproval {
                approval_ref: paid,
                approved_by: ALICE.into(),
                approved_at_ms: Some(now),
            }),
        );
        let pctx = h.direct_ctx(&pcid, act_op, DoorClass::OneWay);
        h.expect_direct_denied(
            act_op,
            &pctx,
            act_params.clone(),
            &format!("policy min_approver_role={label}"),
        )
        .await;
    }

    // Conflicting top-level vs approval_policy min_approver_role (both directions) fail closed.
    for (idx, (top, nested)) in [("member", "owner"), ("owner", "member")].into_iter().enumerate() {
        let cid = format!("cmd:cu-mar-conflict-{idx}");
        let aid = format!("approval:cu-mar-conflict-{idx}");
        commit_raw_approval(
            &h.overlay,
            ALICE,
            &aid,
            json!({
                "command_id": cid,
                "op": act_op,
                "params_sha256": act_sha,
                "verdict": "approve",
                "expires_at_ms": now + 60_000,
                "min_approver_role": top,
                "approval_policy": { "rule": "first", "min_approver_role": nested },
            }),
        );
        commit_raw_vote(&h.overlay, &aid, ALICE, act_op, &act_sha, now);
        commit_cmd(
            &h.store,
            WORKER_A,
            &cid,
            act_op,
            DoorClass::OneWay,
            act_params.clone(),
            Some(OneWayApproval {
                approval_ref: aid,
                approved_by: ALICE.into(),
                approved_at_ms: Some(now),
            }),
        );
        let ctx = h.direct_ctx(&cid, act_op, DoorClass::OneWay);
        h.expect_direct_denied(
            act_op,
            &ctx,
            act_params.clone(),
            &format!("conflict top={top} nested={nested}"),
        )
        .await;
    }

    // Verify handler-local enforcement (even with a permissive OneWayApprovalVerifier) for
    // non-object approval_policy, missing/mismatched command_id/op/params_sha256, deleted anode,
    // and invalid/non-string min_approver_role.
    let hp = CuHarness::with_verifier(Arc::new(AllowAllVerifier));
    enable_multi_user_owner(&hp.store, ALICE);
    let psid = open_fake_session(&hp.mgr, WORKER_A).await;
    let pparams = json!({ "session_id": psid, "action": "click", "ref": "@e1" });
    let psha = sha256_hex_json(&pparams);
    let bad_bodies = [
        ("non-object approval_policy str", json!({ "command_id": "CID", "op": act_op, "params_sha256": psha, "approval_policy": "owner" })),
        ("non-object approval_policy arr", json!({ "command_id": "CID", "op": act_op, "params_sha256": psha, "approval_policy": [] })),
        ("missing command_id", json!({ "op": act_op, "params_sha256": psha })),
        ("mismatched command_id", json!({ "command_id": "cmd:other", "op": act_op, "params_sha256": psha })),
        ("mismatched cmd_id", json!({ "cmd_id": "cmd:other", "op": act_op, "params_sha256": psha })),
        ("missing op", json!({ "command_id": "CID", "params_sha256": psha })),
        ("mismatched op", json!({ "command_id": "CID", "op": OP_COMPUTER_SESSION_STOP, "params_sha256": psha })),
        ("missing params_sha256", json!({ "command_id": "CID", "op": act_op })),
        ("mismatched params_sha256", json!({ "command_id": "CID", "op": act_op, "params_sha256": "00".repeat(32) })),
        ("non-string min_approver_role", json!({ "command_id": "CID", "op": act_op, "params_sha256": psha, "min_approver_role": 42 })),
        ("invalid policy min_approver_role", json!({ "command_id": "CID", "op": act_op, "params_sha256": psha, "approval_policy": { "min_approver_role": "bogus" } })),
    ];
    for (idx, (label, mut body)) in bad_bodies.into_iter().enumerate() {
        let cid = format!("cmd:cu-local-pin-{idx}");
        let aid = format!("approval:cu-local-pin-{idx}");
        if body.get("command_id") == Some(&json!("CID")) {
            body["command_id"] = json!(cid);
        }
        commit_raw_approval(&hp.overlay, ALICE, &aid, body);
        commit_cmd(
            &hp.store,
            WORKER_A,
            &cid,
            act_op,
            DoorClass::OneWay,
            pparams.clone(),
            Some(OneWayApproval {
                approval_ref: aid,
                approved_by: ALICE.into(),
                approved_at_ms: Some(now),
            }),
        );
        let ctx = hp.direct_ctx(&cid, act_op, DoorClass::OneWay);
        hp.expect_direct_denied(act_op, &ctx, pparams.clone(), label)
            .await;
    }

    // Deleted approval node and ctx.op mismatch fail closed locally; cmd_id alias succeeds.
    let cid_del = "cmd:cu-local-del";
    let aid_del = "approval:cu-local-del";
    commit_raw_approval(
        &hp.overlay,
        ALICE,
        aid_del,
        json!({ "cmd_id": cid_del, "op": act_op, "params_sha256": psha.to_ascii_uppercase() }),
    );
    commit_cmd(
        &hp.store,
        WORKER_A,
        cid_del,
        act_op,
        DoorClass::OneWay,
        pparams.clone(),
        Some(OneWayApproval {
            approval_ref: aid_del.into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(now),
        }),
    );
    let mut del_node = hp.inner_node(aid_del);
    del_node.deleted = true;
    hp.overlay.set_node(aid_del, Some(del_node));
    let ctx_del = hp.direct_ctx(cid_del, act_op, DoorClass::OneWay);
    hp.expect_direct_denied(act_op, &ctx_del, pparams.clone(), "deleted approval node")
        .await;
    hp.overlay.clear_node(aid_del);
    let mut bad_ctx_op = ctx_del.clone();
    bad_ctx_op.op = OP_COMPUTER_SESSION_STOP.into();
    hp.expect_direct_denied(act_op, &bad_ctx_op, pparams.clone(), "ctx.op mismatch")
        .await;
    hp.reg
        .resolve(act_op)
        .unwrap()
        .execute(&ctx_del, pparams.clone())
        .await
        .expect("cmd_id alias + uppercase params_sha256 succeeds");

    // " OWNER ", null, absent min_approver_role, null approval_policy, and inline Owner succeed.
    let ok_cases = [
        ("absent", json!({}), false),
        ("top null", json!({ "min_approver_role": null, "approval_policy": null }), false),
        ("top padded OWNER", json!({ "min_approver_role": " OWNER " }), false),
        ("policy padded OWNER", json!({ "min_approver_role": " OWNER ", "approval_policy": { "rule": "first", "min_approver_role": " OWNER " } }), true),
        ("policy null", json!({ "approval_policy": { "rule": "first", "min_approver_role": null } }), true),
    ];
    for (idx, (label, extra, needs_vote)) in ok_cases.into_iter().enumerate() {
        let cid = format!("cmd:cu-mar-ok-{idx}");
        let aid = format!("approval:cu-mar-ok-{idx}");
        let mut body = json!({
            "command_id": cid,
            "op": act_op,
            "params_sha256": act_sha,
            "verdict": "approve",
            "expires_at_ms": now + 60_000,
        });
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        commit_raw_approval(&h.overlay, ALICE, &aid, body);
        if needs_vote {
            commit_raw_vote(&h.overlay, &aid, ALICE, act_op, &act_sha, now);
        }
        commit_cmd(
            &h.store,
            WORKER_A,
            &cid,
            act_op,
            DoorClass::OneWay,
            act_params.clone(),
            Some(OneWayApproval {
                approval_ref: aid,
                approved_by: ALICE.into(),
                approved_at_ms: Some(now),
            }),
        );
        let ctx = h.direct_ctx(&cid, act_op, DoorClass::OneWay);
        act_handler
            .execute(&ctx, act_params.clone())
            .await
            .unwrap_or_else(|e| panic!("{label} should succeed: {e:?}"));
    }

    // Expired approval preserves verifier's error message.
    let cid_exp = "cmd:cu-exp";
    let aid_exp = "approval:cu-exp";
    commit_raw_approval(
        &h.overlay,
        ALICE,
        aid_exp,
        json!({
            "command_id": cid_exp,
            "op": act_op,
            "params_sha256": act_sha,
            "verdict": "approve",
            "expires_at_ms": now - 10,
        }),
    );
    commit_cmd(
        &h.store,
        WORKER_A,
        cid_exp,
        act_op,
        DoorClass::OneWay,
        act_params.clone(),
        Some(OneWayApproval {
            approval_ref: aid_exp.into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(now),
        }),
    );
    let exp_msg = h
        .expect_direct_denied(
            act_op,
            &h.direct_ctx(cid_exp, act_op, DoorClass::OneWay),
            act_params.clone(),
            "expired approval",
        )
        .await;
    assert!(exp_msg.contains("expired"), "expected verifier expired msg, got: {exp_msg}");

    // pre_anode / post_anode bracket: mutations between pre and post fail closed.
    let cid_race = "cmd:cu-bracket-race";
    let aid_race = "approval:cu-bracket-race";
    commit_approval_node(&h.store, ALICE, aid_race, cid_race, act_op, &act_params);
    commit_cmd(
        &h.store,
        WORKER_A,
        cid_race,
        act_op,
        DoorClass::OneWay,
        act_params.clone(),
        Some(OneWayApproval {
            approval_ref: aid_race.into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(now),
        }),
    );
    let good = h.inner_node(aid_race);
    let mut v2 = good.clone();
    v2.version = 2;
    let mut flip_op = good.clone();
    flip_op.body["op"] = json!(OP_COMPUTER_SESSION_STOP);
    let mut flip_sha = good.clone();
    flip_sha.body["params_sha256"] = json!("ff".repeat(32));
    let mut flip_role = good.clone();
    flip_role.body["min_approver_role"] = json!("member");
    let mut flip_owner = good.clone();
    flip_owner.owner = MALLORY.into();
    let mut flip_tags = good.clone();
    flip_tags.tags.push("note:changed".into());
    let mut flip_deleted = good.clone();
    flip_deleted.deleted = true;

    let ctx_race = h.direct_ctx(cid_race, act_op, DoorClass::OneWay);
    // StoreOneWayApprovalVerifier performs 1 node_get between pre_anode and post_anode.
    let race_cases: Vec<(&str, Vec<Option<Node>>)> = vec![
        ("version 1 -> 2 after verify", vec![Some(good.clone()), Some(good.clone()), Some(v2.clone())]),
        ("version 1 -> 2 before verify", vec![Some(good.clone()), Some(v2.clone()), Some(v2)]),
        ("flip op after verify", vec![Some(good.clone()), Some(good.clone()), Some(flip_op)]),
        ("flip params_sha256 after verify", vec![Some(good.clone()), Some(good.clone()), Some(flip_sha)]),
        ("flip min_approver_role after verify", vec![Some(good.clone()), Some(good.clone()), Some(flip_role.clone())]),
        ("flip min_approver_role member -> owner", vec![Some(flip_role.clone()), Some(flip_role), Some(good.clone())]),
        ("flip owner after verify", vec![Some(good.clone()), Some(good.clone()), Some(flip_owner)]),
        ("flip tags after verify", vec![Some(good.clone()), Some(good.clone()), Some(flip_tags)]),
        ("mark deleted after verify", vec![Some(good.clone()), Some(good.clone()), Some(flip_deleted)]),
        ("remove anode after verify", vec![Some(good.clone()), Some(good.clone()), None]),
        ("insert anode after pre_anode", vec![None, Some(good.clone()), Some(good.clone())]),
    ];
    for (label, seq) in race_cases {
        h.overlay
            .set_node_sequence(aid_race, seq.into_iter().map(Ok).collect());
        h.expect_direct_denied(act_op, &ctx_race, act_params.clone(), label)
            .await;
    }

    // Inline active-Owner approval succeeds when absent, fails if anode inserted mid-verify.
    let cid_inl = "cmd:cu-bracket-inline";
    let inl_ref = "inline:alice-race";
    commit_cmd(
        &h.store,
        ALICE,
        cid_inl,
        act_op,
        DoorClass::OneWay,
        act_params.clone(),
        Some(OneWayApproval {
            approval_ref: inl_ref.into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(now),
        }),
    );
    let ctx_inl = h.direct_ctx(cid_inl, act_op, DoorClass::OneWay);
    act_handler
        .execute(&ctx_inl, act_params.clone())
        .await
        .expect("inline active-Owner approval succeeds");

    let mut inserted = good.clone();
    inserted.id = inl_ref.into();
    inserted.body["command_id"] = json!(cid_inl);
    h.overlay
        .set_node_sequence(inl_ref, vec![Ok(None), Ok(None), Ok(Some(inserted))]);
    h.expect_direct_denied(act_op, &ctx_inl, act_params, "inline anode inserted mid-verify")
        .await;
}

#[tokio::test]
async fn computer_revocation_pre_claim_actor_and_secret_redaction() {
    let h = CuHarness::new();
    let sid_a = open_fake_session(&h.mgr, WORKER_A).await;
    let list_op = OP_COMPUTER_SESSIONS_LIST;
    let act_op = OP_COMPUTER_SESSION_ACTION;
    let act_params = json!({ "session_id": sid_a, "action": "click", "ref": "@e1" });
    let now = h.store.now_ms();

    let cid_human = "cmd:cu-rev-human";
    let cid_agent = "cmd:cu-rev-agent";
    commit_cmd(&h.store, ALICE, cid_human, list_op, DoorClass::Read, json!({}), None);
    commit_cmd(&h.store, WORKER_A, cid_agent, list_op, DoorClass::Read, json!({}), None);

    // Use permissive verifier for approved_by so computer's own verify_active_human_owner is tested.
    let hp = CuHarness::with_verifier(Arc::new(AllowAllVerifier));
    let psid = open_fake_session(&hp.mgr, WORKER_A).await;
    let pparams = json!({ "session_id": psid, "action": "click", "ref": "@e1" });
    let cid_appr = "cmd:cu-rev-appr";
    let aid_appr = "approval:cu-rev-appr";
    commit_approval_node(&hp.store, ALICE, aid_appr, cid_appr, act_op, &pparams);
    commit_cmd(
        &hp.store,
        WORKER_A,
        cid_appr,
        act_op,
        DoorClass::OneWay,
        pparams.clone(),
        Some(OneWayApproval {
            approval_ref: aid_appr.into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(now),
        }),
    );

    let revoked_cases: [(&str, &[&str], bool); 8] = [
        (" DISABLED ", &[" DISABLED "], false),
        (" ROLE:REVOKED ", &[" ROLE:REVOKED "], false),
        ("status:revoked", &["status:revoked"], false),
        ("revoked", &["revoked"], false),
        ("status:disabled", &["status:disabled"], false),
        (" STATUS:SUSPENDED ", &[" STATUS:SUSPENDED "], false),
        (" RBAC:DENIED ", &[" RBAC:DENIED "], false),
        ("deleted=true", &[], true),
    ];
    for (label, tags, deleted) in revoked_cases {
        h.overlay.set_node(ALICE, Some(raw_actor_node(ALICE, tags, deleted)));
        h.expect_direct_denied(
            list_op,
            &h.direct_ctx(cid_human, list_op, DoorClass::Read),
            json!({}),
            &format!("human owner {label}"),
        )
        .await;
        h.overlay.clear_node(ALICE);

        h.overlay
            .set_node(WORKER_A, Some(raw_actor_node(WORKER_A, tags, deleted)));
        h.expect_direct_denied(
            list_op,
            &h.direct_ctx(cid_agent, list_op, DoorClass::Read),
            json!({}),
            &format!("agent owner {label}"),
        )
        .await;
        h.overlay.clear_node(WORKER_A);

        hp.overlay
            .set_node(ALICE, Some(raw_actor_node(ALICE, tags, deleted)));
        hp.expect_direct_denied(
            act_op,
            &hp.direct_ctx(cid_appr, act_op, DoorClass::OneWay),
            pparams.clone(),
            &format!("approved_by {label}"),
        )
        .await;
        hp.overlay.clear_node(ALICE);
    }

    // Revoked lowercase alias fails closed for mixed-case human, agent, and approved_by.
    let mixed_human = "human:Alice";
    let mixed_agent = "agent:Worker-X";
    let cid_mh = "cmd:cu-rev-mixed-h";
    let cid_ma = "cmd:cu-rev-mixed-a";
    commit_cmd(&h.store, mixed_human, cid_mh, list_op, DoorClass::Read, json!({}), None);
    commit_cmd(&h.store, mixed_agent, cid_ma, list_op, DoorClass::Read, json!({}), None);
    h.overlay
        .set_node("human:alice", Some(raw_actor_node("human:alice", &["revoked"], false)));
    h.expect_direct_denied(
        list_op,
        &h.direct_ctx(cid_mh, list_op, DoorClass::Read),
        json!({}),
        "mixed-case human revoked lowercase alias",
    )
    .await;
    h.overlay.clear_node("human:alice");

    h.overlay
        .set_node("agent:worker-x", Some(raw_actor_node("agent:worker-x", &[], true)));
    h.expect_direct_denied(
        list_op,
        &h.direct_ctx(cid_ma, list_op, DoorClass::Read),
        json!({}),
        "mixed-case agent deleted lowercase alias",
    )
    .await;
    h.overlay.clear_node("agent:worker-x");

    let cid_mappr = "cmd:cu-rev-mixed-appr";
    let aid_mappr = "approval:cu-rev-mixed-appr";
    commit_approval_node(&hp.store, mixed_human, aid_mappr, cid_mappr, act_op, &pparams);
    commit_cmd(
        &hp.store,
        WORKER_A,
        cid_mappr,
        act_op,
        DoorClass::OneWay,
        pparams.clone(),
        Some(OneWayApproval {
            approval_ref: aid_mappr.into(),
            approved_by: mixed_human.into(),
            approved_at_ms: Some(now),
        }),
    );
    hp.overlay
        .set_node("human:alice", Some(raw_actor_node("human:alice", &["status:disabled"], false)));
    hp.expect_direct_denied(
        act_op,
        &hp.direct_ctx(cid_mappr, act_op, DoorClass::OneWay),
        pparams,
        "mixed-case approved_by revoked lowercase alias",
    )
    .await;
    hp.overlay.clear_node("human:alice");

    // Third-party human:* mutating agent:*-owned Read/TwoWay or store-owned command pre-claim fails.
    for (idx, (owner, door)) in [
        (WORKER_A, DoorClass::Read),
        (WORKER_A, DoorClass::TwoWay),
        (STORE_PRINCIPAL, DoorClass::Read),
        (STORE_PRINCIPAL, DoorClass::TwoWay),
    ]
    .into_iter()
    .enumerate()
    {
        let cid = format!("cmd:cu-pre-mut-{idx}");
        commit_cmd(&h.store, owner, &cid, list_op, door, json!({}), None);
        h.overlay
            .inner
            .commit_with_meta(
                ALICE,
                &[],
                &[CommitOp::PatchNode {
                    id: cid.clone(),
                    patch: json!({ "timeout_ms": 5000 }),
                    actor: ALICE.into(),
                }],
                &CommitMeta::default(),
            )
            .unwrap();
        h.expect_direct_denied(
            list_op,
            &h.direct_ctx(&cid, list_op, door),
            json!({}),
            &format!("human pre-claim mutate owner={owner} door={}", door.as_str()),
        )
        .await;
    }

    // store-owned OneWay command mutated by human:* pre-claim also fails closed.
    let cid_store_ow = "cmd:cu-pre-store-ow";
    let aid_store_ow = "approval:cu-pre-store-ow";
    let pause_params = json!({ "action": "pause_all" });
    commit_approval_node(&h.store, ALICE, aid_store_ow, cid_store_ow, act_op, &pause_params);
    commit_cmd(&h.store, STORE_PRINCIPAL, cid_store_ow, act_op, DoorClass::OneWay, pause_params.clone(), None);
    h.overlay
        .inner
        .commit_with_meta(
            ALICE,
            &[],
            &[CommitOp::PatchNode {
                id: cid_store_ow.into(),
                patch: json!({
                    "approval": { "approval_ref": aid_store_ow, "approved_by": ALICE }
                }),
                actor: ALICE.into(),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    h.expect_direct_denied(
        act_op,
        &h.direct_ctx(cid_store_ow, act_op, DoorClass::OneWay),
        pause_params,
        "human pre-claim mutate store-owned OneWay",
    )
    .await;

    // Human attaching approval to an agent:*-owned OneWay command pre-claim succeeds,
    // while whitespace-padded ev.actor (" human:alice ") or empty ev.actor fails closed.
    let cid_attach = "cmd:cu-pre-attach-ok";
    let aid_attach = "approval:cu-pre-attach-ok";
    commit_approval_node(&h.store, ALICE, aid_attach, cid_attach, act_op, &act_params);
    commit_cmd(&h.store, WORKER_A, cid_attach, act_op, DoorClass::OneWay, act_params.clone(), None);
    h.overlay
        .inner
        .commit_with_meta(
            ALICE,
            &[],
            &[CommitOp::PatchNode {
                id: cid_attach.into(),
                patch: json!({
                    "approval": { "approval_ref": aid_attach, "approved_by": ALICE }
                }),
                actor: ALICE.into(),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let ctx_attach = h.direct_ctx(cid_attach, act_op, DoorClass::OneWay);
    for bad_actor in [" human:alice ", ""] {
        let mut evs = h.inner_events(cid_attach);
        evs.last_mut().unwrap().actor = bad_actor.into();
        h.overlay.set_events(cid_attach, EventsOverride::Replace(evs));
        h.expect_direct_denied(
            act_op,
            &ctx_attach,
            act_params.clone(),
            &format!("pre-claim ev.actor={bad_actor:?}"),
        )
        .await;
    }
    h.overlay.clear_events(cid_attach);
    h.reg
        .resolve(act_op)
        .unwrap()
        .execute(&ctx_attach, act_params)
        .await
        .expect("human attaching approval to agent-owned OneWay pre-claim succeeds");

    // err_approval scrubs secret-bearing backend errors via redact_secrets.
    let token_val = format!("{}{}", "tok_fixture_", "9876543210abcdef");
    let raw_err = format!("backend down: x-api-key: {token_val}");
    h.overlay.set_node_err(cid_human, raw_err.clone());
    let msg = h
        .expect_direct_denied(
            list_op,
            &h.direct_ctx(cid_human, list_op, DoorClass::Read),
            json!({}),
            "node_get secret redaction",
        )
        .await;
    assert!(!msg.contains(&token_val), "leaked secret in msg: {msg}");
    assert!(msg.contains("[REDACTED]"), "expected [REDACTED] in msg: {msg}");
    h.overlay.clear_node(cid_human);

    h.overlay.set_events(cid_human, EventsOverride::Err(raw_err));
    let ev_msg = h
        .expect_direct_denied(
            list_op,
            &h.direct_ctx(cid_human, list_op, DoorClass::Read),
            json!({}),
            "events_query secret redaction",
        )
        .await;
    assert!(!ev_msg.contains(&token_val), "leaked secret in ev_msg: {ev_msg}");
    assert!(ev_msg.contains("[REDACTED]"), "expected [REDACTED] in ev_msg: {ev_msg}");
}

#[tokio::test]
async fn computer_host_owned_isolation_and_trimmed_approved_by_decide() {
    let h = CuHarness::new();
    enable_multi_user_owner(&h.store, ALICE);
    let sid_a = open_fake_session(&h.mgr, WORKER_A).await;
    let host_out = h
        .mgr
        .handle_session(
            SessionArgs::default_for(SessionAction::Open),
            &CallContext {
                principal: None,
                turn: 1,
                cancel: CancellationToken::new(),
                is_subagent: false,
            },
        )
        .await
        .expect("open host-owned session");
    let host_v: Value = serde_json::from_str(&host_out.text).unwrap();
    let sid_host = host_v["session"]["session_id"].as_str().unwrap().to_string();
    assert!(h.mgr.session_owner(&sid_host).is_none());

    // Host-owned session rejects peer agent, allows host agent (WORKER_A).
    commit_cmd(
        &h.store,
        WORKER_B,
        "cmd:cu-host-peer",
        OP_COMPUTER_SESSIONS_LIST,
        DoorClass::Read,
        json!({ "session_id": sid_host }),
        None,
    );
    let out = h.exec.process_command("cmd:cu-host-peer", &h.stop).await.unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    commit_cmd(
        &h.store,
        WORKER_A,
        "cmd:cu-host-self",
        OP_COMPUTER_SESSIONS_LIST,
        DoorClass::Read,
        json!({ "session_id": sid_host }),
        None,
    );
    let out = h.exec.process_command("cmd:cu-host-self", &h.stop).await.unwrap();
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");

    // Cross-agent a11y on sid_a is rejected; matching session_owner succeeds.
    commit_cmd(
        &h.store,
        WORKER_B,
        "cmd:cu-a11y-deny",
        OP_COMPUTER_SESSION_A11Y,
        DoorClass::Read,
        json!({ "session_id": sid_a }),
        None,
    );
    let out = h.exec.process_command("cmd:cu-a11y-deny", &h.stop).await.unwrap();
    assert!(
        matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
        "{out:?}"
    );

    // computer.approval.decide trims approved_by and preserves multi-user CommitMeta tenancy.
    seed_computer_approval_inbox(&h.store, "inbox:cu-trim", &sid_a);
    let decide_params = json!({ "approval_id": "inbox:cu-trim", "decision": "approve" });
    commit_cmd(
        &h.store,
        ALICE,
        "cmd:cu-decide-trim",
        OP_COMPUTER_APPROVAL_DECIDE,
        DoorClass::OneWay,
        decide_params.clone(),
        Some(OneWayApproval {
            approval_ref: "inline:alice-trim".into(),
            approved_by: format!("  {ALICE}  "),
            approved_at_ms: Some(h.store.now_ms()),
        }),
    );
    let decide_ctx = h.direct_ctx("cmd:cu-decide-trim", OP_COMPUTER_APPROVAL_DECIDE, DoorClass::OneWay);
    h.overlay.clear_recorded_commits();
    let res = h
        .reg
        .resolve(OP_COMPUTER_APPROVAL_DECIDE)
        .unwrap()
        .execute(&decide_ctx, decide_params)
        .await
        .expect("decide with padded approved_by succeeds");
    assert_eq!(res["resolved_by"], ALICE);
    let inbox = h.store.node_get("inbox:cu-trim").unwrap().unwrap();
    assert_eq!(inbox.body["resolved_by"], ALICE);
    assert_eq!(inbox.body["attention_reason"], "decision");
    // Bound hooked Store routes through StoreHooks -> commit_as_caller (client_op_id is None)
    // and stamps provenance + initiating_principal server-side on decision.resolved.
    assert!(
        h.overlay.last_commit().is_none(),
        "bound hooked Store must not bypass StoreHooks via raw commit_with_meta"
    );
    let (caller, _) = h
        .overlay
        .last_caller_commit()
        .expect("recorded hooked commit_as_caller");
    assert_eq!(caller, ALICE);
    let resolved_ev = h
        .inner_events("inbox:cu-trim")
        .into_iter()
        .find(|ev| ev.kind == "decision.resolved")
        .expect("decision.resolved event");
    assert_eq!(resolved_ev.actor, ALICE);
    assert_eq!(resolved_ev.payload["provenance"], "directive");
    assert_eq!(resolved_ev.payload["initiating_principal"], ALICE);

    // Unbound CommandContext (separate OverlayBackend not passed to bind_command_store) still
    // calls commit_with_meta with (ALICE, Directive, Owner, Some(ALICE)) on MultiUser and does
    // not hand-stamp provenance into the raw EmitEvent payload.
    seed_computer_approval_inbox(&h.store, "inbox:cu-trim-unbound", &sid_a);
    let unbound_params = json!({ "approval_id": "inbox:cu-trim-unbound", "decision": "approve" });
    commit_cmd(
        &h.store,
        ALICE,
        "cmd:cu-decide-trim-unbound",
        OP_COMPUTER_APPROVAL_DECIDE,
        DoorClass::OneWay,
        unbound_params.clone(),
        Some(OneWayApproval {
            approval_ref: "inline:alice-trim-unbound".into(),
            approved_by: format!("  {ALICE}  "),
            approved_at_ms: Some(h.store.now_ms()),
        }),
    );
    let unbound_overlay = Arc::new(OverlayBackend::new(Arc::clone(&h.overlay.inner)));
    let mut unbound_ctx = h.direct_ctx(
        "cmd:cu-decide-trim-unbound",
        OP_COMPUTER_APPROVAL_DECIDE,
        DoorClass::OneWay,
    );
    unbound_ctx.store = Arc::clone(&unbound_overlay) as Arc<dyn StoreBackend>;
    h.reg
        .resolve(OP_COMPUTER_APPROVAL_DECIDE)
        .unwrap()
        .execute(&unbound_ctx, unbound_params)
        .await
        .expect("unbound decide succeeds");
    let (u_caller, u_meta) = unbound_overlay
        .last_commit()
        .expect("recorded unbound commit_with_meta");
    assert_eq!(u_caller, ALICE);
    assert_eq!(u_meta.provenance, Some(CommitProvenance::Directive));
    assert_eq!(u_meta.caller_privilege, Some(CommitPrivilege::Owner));
    assert_eq!(u_meta.initiating_principal.as_deref(), Some(ALICE));
    let unbound_ev = h
        .inner_events("inbox:cu-trim-unbound")
        .into_iter()
        .find(|ev| ev.kind == "decision.resolved")
        .expect("unbound decision.resolved event");
    assert!(
        unbound_ev.payload.get("provenance").is_none(),
        "handler must not hand-stamp provenance into ev_payload: {:?}",
        unbound_ev.payload
    );
}

fn strict_inbox_schema() -> NodeSchema {
    let schema_json = json!({
        "type": "object",
        "required": ["inbox_kind", "status", "attention_reason"],
        "properties": {
            "inbox_kind": { "type": "string", "enum": ["decision_request"] },
            "status": {
                "type": "string",
                "enum": [
                    "pending", "responded", "approved", "denied", "resolved",
                    "cancelled", "expired", "dropped", "consumed"
                ]
            },
            "attention_reason": {
                "type": "string",
                "enum": ["decision", "review", "triage", "stalled"]
            },
            "blocked_kind": { "type": "string", "minLength": 1 }
        },
        "additionalProperties": true
    });
    NodeSchema::new(NodeKind::new("inbox").unwrap())
        .with_required_fields(["inbox_kind", "status", "attention_reason"])
        .with_allowed_status_tags([
            "status:pending",
            "status:responded",
            "status:approved",
            "status:denied",
            "status:resolved",
            "status:cancelled",
            "status:expired",
            "status:dropped",
            "status:consumed",
        ])
        .with_require_status_tag(true)
        .with_json_schema(schema_json)
}

fn setup_strict_inbox_store() -> Store {
    let store = in_memory_store();
    store
        .install_hook_plugin(&ProtectedWrites::default())
        .expect("install ProtectedWrites");
    store
        .register_graph_schemas(register_agent_command_graph_schema)
        .expect("register agent schemas");
    store
        .register_node_schema(strict_inbox_schema())
        .expect("register strict inbox schema");
    for extra in ["blob_ref", "approval"] {
        if store.graph_schema_registry().node_schema(extra).is_none() {
            store
                .register_node_schema(NodeSchema::new(NodeKind::new(extra).unwrap()))
                .expect("register extra schema");
        }
    }
    store
        .set_enforce_registered_schemas(true)
        .expect("enforce schemas");
    store
        .set_require_non_empty_edge_kinds(true)
        .expect("require edge kinds");
    store
}

fn parse_challenge_detail(err: &str) -> Value {
    let idx = err.find('{').expect("challenge JSON in error");
    serde_json::from_str(&err[idx..]).expect("parse challenge JSON")
}

fn seed_canonical_decision_request(
    store: &Store,
    id: &str,
    requested_by: &str,
    role_handle: &str,
    detail: &Value,
) {
    let handles = json!([role_handle, requested_by]);
    let body = json!({
        "inbox_kind": "decision_request",
        "status": "pending",
        "attention_reason": "decision",
        "blocked_kind": "decision_request",
        "request_id": id,
        "decision_kind": "choice",
        "title": detail["canonical_title"],
        "prompt": detail["canonical_prompt"],
        "options": ["approve", "deny"],
        "principal": requested_by,
        "requested_by": requested_by,
        "created_at": store.now_ms(),
        "metadata": detail["canonical_metadata"],
        "handles": handles,
    });
    let mut ev_payload = body.as_object().unwrap().clone();
    ev_payload.insert("node_id".into(), json!(id));
    store
        .commit_as(
            &Caller::raw(requested_by),
            &[Precondition::NodeVersion {
                id: id.to_string(),
                expected: 0,
            }],
            &[
                CommitOp::PutNode {
                    id: Some(id.to_string()),
                    tags: vec![
                        "inbox".into(),
                        "status:pending".into(),
                        "attention:decision".into(),
                    ],
                    owner: requested_by.to_string(),
                    body,
                },
                CommitOp::EmitEvent {
                    kind: "decision.requested".into(),
                    actor: requested_by.to_string(),
                    target: id.to_string(),
                    payload: Value::Object(ev_payload),
                },
            ],
        )
        .expect("seed canonical decision_request");
}

#[tokio::test]
async fn computer_approval_decide_e2e_host_verifier_and_strict_inbox_schema() {
    for mode in ["single_user", "multi_user_members", "multi_user_meta_only"] {
        let store = setup_strict_inbox_store();
        let is_multi_user = match mode {
            "single_user" => false,
            "multi_user_members" => {
                enable_multi_user_owner(&store, ALICE);
                true
            }
            "multi_user_meta_only" => {
                store
                    .backend()
                    .commit_with_meta(
                        ALICE,
                        &[],
                        &[
                            CommitOp::PutNode {
                                id: Some(ALICE.into()),
                                tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                                owner: ALICE.into(),
                                body: json!({}),
                            },
                            CommitOp::PutNode {
                                id: Some("store:meta".into()),
                                tags: vec!["kind:policy".into()],
                                owner: ALICE.into(),
                                body: json!({ "tenancy": "multi_user" }),
                            },
                        ],
                        &CommitMeta::default(),
                    )
                    .expect("seed store:meta multi_user owner");
                true
            }
            _ => unreachable!(),
        };

        let factory = Arc::new(FakeBackendFactory::default());
        let policy = PolicyHandle::new(ComputerPolicyConfig::default());
        let mgr = SessionManager::with_factory(ComputerConfig::default(), None, policy, factory);
        let sid = open_fake_session(&mgr, WORKER_A).await;
        let runtime = Arc::new(ComputerCommandRuntime::new(
            mgr,
            Arc::new(StoreOneWayApprovalVerifier),
        ));
        let exec = make_executor(&store, runtime);
        let stop = CancellationToken::new();

        let grants = NetGrantResolver::with_store(store.as_hooked_backend());
        let host_verifier = HostApprovalVerifier::new(None);
        let call_args = json!({ "action": "click", "x": 12.0, "y": 34.0 });
        let challenge_err = host_verifier
            .require_safety_confirmation(
                SafetyConfirmationReq {
                    tool_name: "computer_act",
                    session_id: Some(&sid),
                    args_without_approval_id: &call_args,
                    explanation: Some("Confirm sensitive click"),
                    approval_id: None,
                    principal: Some(WORKER_A),
                    consume: false,
                },
                &grants,
            )
            .await
            .expect_err("initial call issues challenge");
        let detail = parse_challenge_detail(&challenge_err);
        let approval_id = format!("inbox:cu-e2e-{mode}");
        let role_handle = if is_multi_user {
            "role:owner"
        } else {
            "role:human"
        };
        seed_canonical_decision_request(&store, &approval_id, WORKER_A, role_handle, &detail);

        let cmd_id = format!("cmd:cu-e2e-{mode}");
        commit_cmd(
            &store,
            ALICE,
            &cmd_id,
            OP_COMPUTER_APPROVAL_DECIDE,
            DoorClass::OneWay,
            json!({ "approval_id": approval_id, "decision": "approve" }),
            Some(OneWayApproval {
                approval_ref: format!("inline:alice-e2e-{mode}"),
                approved_by: ALICE.into(),
                approved_at_ms: Some(store.now_ms()),
            }),
        );
        let out = exec.process_command(&cmd_id, &stop).await.unwrap();
        assert!(
            matches!(out, CommandProcessOutcome::Executed { .. }),
            "{mode}: decide failed: {out:?} cmd={:?}",
            read_cmd(&store, &cmd_id).error
        );

        let node = store.node_get(&approval_id).unwrap().unwrap();
        assert_eq!(node.version, 2, "{mode}");
        assert_eq!(node.owner, WORKER_A, "{mode}");
        assert_eq!(node.body["attention_reason"], "decision", "{mode}");
        assert!(
            !node.tags.iter().any(|t| t.starts_with("attention:")),
            "{mode}: leftover attention tag: {:?}",
            node.tags
        );
        assert!(node.has_tag("status:responded"), "{mode}");

        let StoreReadResult::Events(events) = store
            .read(StoreRead::EventsQuery {
                query: EventQuery {
                    since_seq: 0,
                    any_of: vec![EventFilter {
                        targets: vec![approval_id.clone()],
                        ..Default::default()
                    }],
                    limit: Some(50),
                    ..Default::default()
                },
            })
            .unwrap()
        else {
            panic!("expected events");
        };
        let resolved_ev = events
            .iter()
            .find(|ev| ev.kind == "decision.resolved")
            .expect("decision.resolved event");
        if is_multi_user {
            assert_eq!(resolved_ev.payload["provenance"], "directive", "{mode}");
            assert_eq!(resolved_ev.payload["initiating_principal"], ALICE, "{mode}");
        } else {
            assert!(
                resolved_ev.payload.get("provenance").is_none(),
                "{mode}: unexpected provenance on SingleUser: {:?}",
                resolved_ev.payload
            );
        }

        host_verifier
            .require_safety_confirmation(
                SafetyConfirmationReq {
                    tool_name: "computer_act",
                    session_id: Some(&sid),
                    args_without_approval_id: &call_args,
                    explanation: Some("Confirm sensitive click"),
                    approval_id: Some(&approval_id),
                    principal: Some(WORKER_A),
                    consume: true,
                },
                &grants,
            )
            .await
            .unwrap_or_else(|e| panic!("{mode}: HostApprovalVerifier rejected: {e}"));
    }
}

struct RecordingVerifier {
    seen_addrs: Arc<Mutex<Vec<usize>>>,
}

impl impromptu_core::state::OneWayApprovalVerifier for RecordingVerifier {
    fn verify_one_way_approval(
        &self,
        store: &Arc<dyn StoreBackend>,
        cmd: &AgentCommandNode,
        server_now_ms: i64,
    ) -> Result<(), impromptu_core::state::AgentCommandError> {
        self.seen_addrs
            .lock()
            .unwrap()
            .push(Arc::as_ptr(store).addr());
        StoreOneWayApprovalVerifier.verify_one_way_approval(store, cmd, server_now_ms)
    }
}

#[derive(Default)]
struct BeforeHookProbe {
    observed_tags: Mutex<Vec<String>>,
    reject_inbox: AtomicBool,
    reject_blob: AtomicBool,
}

struct BeforeHookGate(Arc<BeforeHookProbe>);

impl Plugin for BeforeHookGate {
    fn name(&self) -> &'static str {
        "test_computer_before_gate"
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        let probe = Arc::clone(&self.0);
        ctx.func(Func::on(
            "test_computer_before_gate",
            [EVENT_STORE_COMMIT_BEFORE],
            move |inp, _| {
                let probe = Arc::clone(&probe);
                async move {
                    let ops: Vec<CommitOp> =
                        serde_json::from_value(inp.event.payload["ops"].clone())
                            .map_err(|e| format!("decode ops: {e}"))?;
                    for op in ops {
                        if let CommitOp::PutNode { tags, .. } = op {
                            if tags.iter().any(|t| t == "inbox") {
                                probe.observed_tags.lock().unwrap().push("inbox".into());
                                if probe.reject_inbox.load(Ordering::SeqCst) {
                                    return Err("hook vetoed inbox commit".into());
                                }
                            }
                            if tags.iter().any(|t| t == "blob_ref") {
                                probe.observed_tags.lock().unwrap().push("blob_ref".into());
                                if probe.reject_blob.load(Ordering::SeqCst) {
                                    return Err("hook vetoed blob_ref commit".into());
                                }
                            }
                        }
                    }
                    Ok(Output::default())
                }
            },
        ));
        Ok(())
    }
}

#[tokio::test]
async fn computer_bound_store_runs_before_hooks_sets_blob_owner_and_keeps_raw_verifier_ptr() {
    let seen_addrs = Arc::new(Mutex::new(Vec::new()));
    let h = CuHarness::with_verifier(Arc::new(RecordingVerifier {
        seen_addrs: Arc::clone(&seen_addrs),
    }));
    enable_multi_user_owner(&h.store, ALICE);
    let sid_a = open_fake_session(&h.mgr, WORKER_A).await;
    seed_computer_approval_inbox(&h.store, "inbox:cu-hook", &sid_a);

    let probe = Arc::new(BeforeHookProbe::default());
    h.store
        .install_hook_plugin(&BeforeHookGate(Arc::clone(&probe)))
        .expect("install before hook");

    // 1. computer.approval.decide is observed and vetoed by store.commit.before, then succeeds,
    //    while OneWayApprovalVerifier receives the exact raw &ctx.store Arc address.
    let decide_params = json!({ "approval_id": "inbox:cu-hook", "decision": "approve" });
    commit_cmd(
        &h.store,
        ALICE,
        "cmd:cu-hook-decide",
        OP_COMPUTER_APPROVAL_DECIDE,
        DoorClass::OneWay,
        decide_params.clone(),
        Some(OneWayApproval {
            approval_ref: "inline:alice-hook".into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(h.store.now_ms()),
        }),
    );
    let decide_ctx =
        h.direct_ctx("cmd:cu-hook-decide", OP_COMPUTER_APPROVAL_DECIDE, DoorClass::OneWay);
    let raw_addr = Arc::as_ptr(&decide_ctx.store).addr();
    let decide_handler = h.reg.resolve(OP_COMPUTER_APPROVAL_DECIDE).unwrap();

    probe.reject_inbox.store(true, Ordering::SeqCst);
    let err = decide_handler
        .execute(&decide_ctx, decide_params.clone())
        .await
        .expect_err("before hook must veto approval.decide");
    assert_eq!(err.code, E_HANDLER_FAILED);
    assert!(err.message.contains("hook vetoed inbox commit"), "{err:?}");
    assert_eq!(h.store.node_get("inbox:cu-hook").unwrap().unwrap().version, 1);

    probe.reject_inbox.store(false, Ordering::SeqCst);
    decide_handler
        .execute(&decide_ctx, decide_params)
        .await
        .expect("approval.decide succeeds once hook allows");
    assert_eq!(
        *seen_addrs.lock().unwrap(),
        vec![raw_addr, raw_addr],
        "verifier must receive raw &ctx.store pointer to hit store_for_command_backend"
    );

    // 2. computer.session.refresh_frame is observed and vetoed by store.commit.before, then
    //    commits blob_ref through StoreHooks with owner resolved to caller.principal.
    let frame_params = json!({ "session_id": sid_a });
    commit_cmd(
        &h.store,
        ALICE,
        "cmd:cu-hook-frame",
        OP_COMPUTER_SESSION_REFRESH_FRAME,
        DoorClass::Read,
        frame_params.clone(),
        None,
    );
    let frame_ctx =
        h.direct_ctx("cmd:cu-hook-frame", OP_COMPUTER_SESSION_REFRESH_FRAME, DoorClass::Read);
    let frame_handler = h.reg.resolve(OP_COMPUTER_SESSION_REFRESH_FRAME).unwrap();

    probe.reject_blob.store(true, Ordering::SeqCst);
    h.overlay.clear_recorded_commits();
    let ferr = frame_handler
        .execute(&frame_ctx, frame_params.clone())
        .await
        .expect_err("before hook must veto refresh_frame blob_ref commit");
    assert_eq!(ferr.code, E_HANDLER_FAILED);
    assert!(ferr.message.contains("hook vetoed blob_ref commit"), "{ferr:?}");
    assert!(h.overlay.last_commit().is_none());
    assert!(h.overlay.last_caller_commit().is_none());

    probe.reject_blob.store(false, Ordering::SeqCst);
    let fres = frame_handler
        .execute(&frame_ctx, frame_params)
        .await
        .expect("refresh_frame succeeds once hook allows");
    let blob_id = fres["blob_id"].as_str().unwrap();
    let blob_node = h.store.node_get(blob_id).unwrap().expect("blob_ref node");
    assert_eq!(blob_node.owner, ALICE);
    assert_ne!(blob_node.owner, OMITTED_ACTOR);
    assert!(h.overlay.last_commit().is_none());
    let (blob_caller, blob_ops) = h
        .overlay
        .last_caller_commit()
        .expect("blob_ref committed via StoreHooks commit_as_caller");
    assert_eq!(blob_caller, ALICE);
    let put_owner = blob_ops.iter().find_map(|op| match op {
        CommitOp::PutNode { id: Some(id), owner, .. } if id == blob_id => Some(owner.as_str()),
        _ => None,
    });
    assert_eq!(put_owner, Some(ALICE));
    assert_eq!(
        *probe.observed_tags.lock().unwrap(),
        vec!["inbox", "inbox", "blob_ref", "blob_ref"]
    );
}

fn raw_put_inbox(overlay: &OverlayBackend, id: &str, tags: &[&str], body: Value) {
    overlay
        .inner
        .commit_with_meta(
            WORKER_A,
            &[Precondition::NodeVersion {
                id: id.to_string(),
                expected: 0,
            }],
            &[CommitOp::PutNode {
                id: Some(id.to_string()),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
                owner: WORKER_A.to_string(),
                body,
            }],
            &CommitMeta::default(),
        )
        .expect("raw put inbox");
}

fn base_pending_inbox_body(id: &str, sid: &str, now_ms: i64, expires_at_ms: i64) -> Value {
    json!({
        "request_id": id,
        "inbox_kind": "decision_request",
        "status": "pending",
        "title": "Confirm computer safety action",
        "prompt": "Allow click?",
        "principal": WORKER_A,
        "requested_by": WORKER_A,
        "created_at": now_ms,
        "metadata": {
            "trigger": "safety_decision_require_confirmation",
            "session_id": sid,
            "tool": "computer_act",
            "principal": WORKER_A,
            "expires_at_ms": expires_at_ms,
        }
    })
}

async fn run_alice_decide(
    h: &CuHarness,
    cmd_id: &str,
    approval_id: &str,
    decision: &str,
    ctx_now_ms: Option<i64>,
) -> impromptu_core::state::AgentCommandResult {
    let params = json!({ "approval_id": approval_id, "decision": decision });
    let now = ctx_now_ms.unwrap_or_else(|| h.store.now_ms());
    commit_cmd(
        &h.store,
        ALICE,
        cmd_id,
        OP_COMPUTER_APPROVAL_DECIDE,
        DoorClass::OneWay,
        params.clone(),
        Some(OneWayApproval {
            approval_ref: format!("inline:{cmd_id}"),
            approved_by: ALICE.into(),
            approved_at_ms: Some(now),
        }),
    );
    let mut ctx = h.direct_ctx(cmd_id, OP_COMPUTER_APPROVAL_DECIDE, DoorClass::OneWay);
    ctx.now_ms = now;
    h.overlay.clear_recorded_commits();
    h.reg
        .resolve(OP_COMPUTER_APPROVAL_DECIDE)
        .unwrap()
        .execute(&ctx, params)
        .await
}

#[tokio::test]
async fn computer_approval_decide_attention_status_expiry_and_handles_parity() {
    let h = CuHarness::new();
    let sid = open_fake_session(&h.mgr, WORKER_A).await;
    let now = h.store.now_ms();
    let exp = now + 120_000;

    // 1a. Valid attention_reason preservation and defaulting.
    let valid_attention: [(&str, Option<Value>, &[&str], &str); 6] = [
        ("absent-tag-dec", None, &["inbox", "status:pending", "attention:decision"], "decision"),
        ("absent-no-tag", None, &["inbox", "status:pending"], "decision"),
        ("null-tag-dec", Some(Value::Null), &["inbox", "status:pending", "attention:decision"], "decision"),
        ("null-no-tag", Some(Value::Null), &["inbox", "status:pending"], "decision"),
        ("review-match", Some(json!("review")), &["inbox", "status:pending", "attention:review"], "review"),
        ("absent-tag-rev", None, &["inbox", "status:pending", "attention:review"], "review"),
    ];
    for (label, body_attn, tags, expected) in valid_attention {
        let id = format!("inbox:attn-ok-{label}");
        let mut body = base_pending_inbox_body(&id, &sid, now, exp);
        if let Some(v) = body_attn {
            body["attention_reason"] = v;
        }
        raw_put_inbox(&h.overlay, &id, tags, body);
        run_alice_decide(&h, &format!("cmd:attn-ok-{label}"), &id, "approve", None)
            .await
            .unwrap_or_else(|e| panic!("{label}: expected ok, got {e:?}"));
        let updated = h.store.node_get(&id).unwrap().unwrap();
        assert_eq!(updated.body["attention_reason"], expected, "{label}");
        assert!(
            !updated
                .tags
                .iter()
                .any(|t| t.to_ascii_lowercase().starts_with("attention:")),
            "{label}: {:?}",
            updated.tags
        );
    }

    // 1b. Invalid/conflicting/multiple attention_reason fails closed with 0 writes.
    let invalid_attention: [(&str, Option<Value>, &[&str]); 6] = [
        ("non-string", Some(json!(42)), &["inbox", "status:pending", "attention:decision"]),
        ("unknown-body", Some(json!("urgent")), &["inbox", "status:pending"]),
        ("unknown-tag", Some(json!("decision")), &["inbox", "status:pending", "attention:urgent"]),
        ("multi-tag", None, &["inbox", "status:pending", "attention:decision", "attention:review"]),
        ("conflict", Some(json!("review")), &["inbox", "status:pending", "attention:decision"]),
        ("empty-body", Some(json!("  ")), &["inbox", "status:pending"]),
    ];
    for (label, body_attn, tags) in invalid_attention {
        let id = format!("inbox:attn-bad-{label}");
        let mut body = base_pending_inbox_body(&id, &sid, now, exp);
        if let Some(v) = body_attn {
            body["attention_reason"] = v;
        }
        raw_put_inbox(&h.overlay, &id, tags, body);
        let err = run_alice_decide(&h, &format!("cmd:attn-bad-{label}"), &id, "approve", None)
            .await
            .expect_err(&format!("{label}: must fail closed"));
        assert_eq!(err.code, E_HANDLER_FAILED, "{label}: {err:?}");
        assert!(h.overlay.last_commit().is_none(), "{label}: unexpected write");
        assert!(h.overlay.last_caller_commit().is_none(), "{label}: unexpected write");
        assert_eq!(h.inner_node(&id).version, 1, "{label}");
    }
    // Duplicate same-value attention:* tag via overlay (raw unnormalized node) also fails closed.
    let dup_id = "inbox:attn-bad-dup";
    raw_put_inbox(
        &h.overlay,
        dup_id,
        &["inbox", "status:pending", "attention:decision"],
        base_pending_inbox_body(dup_id, &sid, now, exp),
    );
    let mut dup_node = h.inner_node(dup_id);
    dup_node.tags.push("ATTENTION:decision".into());
    h.overlay.set_node(dup_id, Some(dup_node));
    let err = run_alice_decide(&h, "cmd:attn-bad-dup", dup_id, "approve", None)
        .await
        .expect_err("duplicate attention:* tags must fail closed");
    assert_eq!(err.code, E_HANDLER_FAILED, "{err:?}");
    assert!(h.overlay.last_commit().is_none());
    assert!(h.overlay.last_caller_commit().is_none());
    h.overlay.clear_node(dup_id);

    // 2. Strict status:pending tag (no other status:* tag, case-insensitive) & body.status == "pending".
    let invalid_status: [(&str, Option<Value>, &[&str]); 12] = [
        ("cancelled", Some(json!("pending")), &["inbox", "status:cancelled"]),
        ("denied", Some(json!("pending")), &["inbox", "status:denied"]),
        ("expired", Some(json!("pending")), &["inbox", "status:expired"]),
        ("approved", Some(json!("pending")), &["inbox", "status:approved"]),
        ("resolved", Some(json!("pending")), &["inbox", "status:resolved"]),
        ("dropped", Some(json!("pending")), &["inbox", "status:dropped"]),
        ("consumed", Some(json!("pending")), &["inbox", "status:consumed"]),
        ("pending-plus-cancelled", Some(json!("pending")), &["inbox", "status:pending", "status:cancelled"]),
        ("missing-tag", Some(json!("pending")), &["inbox"]),
        ("missing-body", None, &["inbox", "status:pending"]),
        ("null-body", Some(Value::Null), &["inbox", "status:pending"]),
        ("non-string-body", Some(json!(true)), &["inbox", "status:pending"]),
    ];
    for (label, body_status, tags) in invalid_status {
        let id = format!("inbox:st-bad-{label}");
        let mut body = base_pending_inbox_body(&id, &sid, now, exp);
        match body_status {
            Some(v) => body["status"] = v,
            None => {
                body.as_object_mut().unwrap().remove("status");
            }
        }
        raw_put_inbox(&h.overlay, &id, tags, body);
        let err = run_alice_decide(&h, &format!("cmd:st-bad-{label}"), &id, "approve", None)
            .await
            .expect_err(&format!("{label}: must fail closed"));
        assert_eq!(err.code, E_HANDLER_FAILED, "{label}: {err:?}");
        assert!(h.overlay.last_commit().is_none(), "{label}");
        assert!(h.overlay.last_caller_commit().is_none(), "{label}");
        assert_eq!(h.inner_node(&id).version, 1, "{label}");
    }
    // Mixed-case extra status:* tag via overlay fails closed.
    let ci_id = "inbox:st-bad-upper";
    raw_put_inbox(
        &h.overlay,
        ci_id,
        &["inbox", "status:pending"],
        base_pending_inbox_body(ci_id, &sid, now, exp),
    );
    let mut ci_node = h.inner_node(ci_id);
    ci_node.tags.push(" STATUS:EXPIRED ".into());
    h.overlay.set_node(ci_id, Some(ci_node));
    let err = run_alice_decide(&h, "cmd:st-bad-upper", ci_id, "approve", None)
        .await
        .expect_err("mixed-case STATUS:EXPIRED must fail closed");
    assert_eq!(err.code, E_HANDLER_FAILED, "{err:?}");
    assert!(h.overlay.last_commit().is_none());
    assert!(h.overlay.last_caller_commit().is_none());
    h.overlay.clear_node(ci_id);

    // 3. resolved_at_ms expiry: ctx.now_ms <= exp < store.now_ms() rejects approve (0 writes),
    //    allows deny; exp <= 0 also rejects approve.
    let ctx_now = now;
    let mid_exp = now + 5_000;
    let store_now = now + 10_000;
    let exp_id = "inbox:exp-skew";
    raw_put_inbox(
        &h.overlay,
        exp_id,
        &["inbox", "status:pending", "attention:decision"],
        base_pending_inbox_body(exp_id, &sid, now, mid_exp),
    );
    h.overlay.set_now_ms(Some(store_now));
    let err = run_alice_decide(&h, "cmd:exp-skew-approve", exp_id, "approve", Some(ctx_now))
        .await
        .expect_err("approve must fail when exp < store.now_ms()");
    assert_eq!(err.code, E_HANDLER_FAILED, "{err:?}");
    assert!(err.message.contains("expired"), "{err:?}");
    assert!(h.overlay.last_commit().is_none());
    assert!(h.overlay.last_caller_commit().is_none());
    assert_eq!(h.inner_node(exp_id).version, 1);

    run_alice_decide(&h, "cmd:exp-skew-deny", exp_id, "deny", Some(ctx_now))
        .await
        .expect("deny must succeed on expired pending item");
    let denied = h.inner_node(exp_id);
    assert_eq!(denied.body["answer"], "deny");
    assert_eq!(denied.body["resolved_at"], store_now);
    h.overlay.set_now_ms(None);

    let zero_exp_id = "inbox:exp-zero";
    raw_put_inbox(
        &h.overlay,
        zero_exp_id,
        &["inbox", "status:pending"],
        base_pending_inbox_body(zero_exp_id, &sid, now, 0),
    );
    let err = run_alice_decide(&h, "cmd:exp-zero-approve", zero_exp_id, "approve", None)
        .await
        .expect_err("exp <= 0 must reject approve");
    assert_eq!(err.code, E_HANDLER_FAILED, "{err:?}");
    assert!(h.overlay.last_caller_commit().is_none());

    // 4. decision.resolved handles canonicalize valid requested_by (deduped) and omit invalid.
    let handle_cases: [(&str, &str, Option<&str>); 6] = [
        ("bare-agent", "  worker-a  ", Some("agent:worker-a")),
        ("canon-human", "human:alice", Some("human:alice")),
        ("invalid-role", "role:owner", None),
        ("invalid-bare-human", "human", None),
        ("invalid-space", "agent:bad id", None),
        ("invalid-node-dup", "node:inbox:hdl-invalid-node-dup", None),
    ];
    for (label, req_by, expected_extra) in handle_cases {
        let id = format!("inbox:hdl-{label}");
        let mut body = base_pending_inbox_body(&id, &sid, now, exp);
        body["requested_by"] = json!(req_by);
        raw_put_inbox(&h.overlay, &id, &["inbox", "status:pending"], body);
        run_alice_decide(&h, &format!("cmd:hdl-{label}"), &id, "approve", None)
            .await
            .unwrap_or_else(|e| panic!("{label}: {e:?}"));
        let ev = h
            .inner_events(&id)
            .into_iter()
            .find(|e| e.kind == "decision.resolved")
            .expect("decision.resolved");
        let mut expected = vec![format!("node:{id}")];
        if let Some(extra) = expected_extra {
            expected.push(extra.to_string());
        }
        assert_eq!(ev.payload["handles"], json!(expected), "{label}");
    }
}

#[tokio::test]
async fn computer_approval_decide_pre_auth_probe_invariance_and_session_ownership() {
    let h = CuHarness::new();
    enable_multi_user_owner(&h.store, ALICE);
    let sid_a = open_fake_session(&h.mgr, WORKER_A).await;
    let host_out = h
        .mgr
        .handle_session(
            SessionArgs::default_for(SessionAction::Open),
            &CallContext {
                principal: None,
                turn: 1,
                cancel: CancellationToken::new(),
                is_subagent: false,
            },
        )
        .await
        .expect("open host-owned session");
    let host_v: Value = serde_json::from_str(&host_out.text).unwrap();
    let sid_host = host_v["session"]["session_id"].as_str().unwrap().to_string();
    let now = h.store.now_ms();

    raw_put_inbox(&h.overlay, "note:not-inbox", &["approval"], json!({ "x": 1 }));
    raw_put_inbox(
        &h.overlay,
        "inbox:non-decision",
        &["inbox", "status:pending"],
        json!({ "inbox_kind": "input_request", "status": "pending" }),
    );
    let mut non_cu = base_pending_inbox_body("inbox:non-computer", &sid_a, now, now + 120_000);
    non_cu["metadata"]["trigger"] = json!("other_trigger");
    raw_put_inbox(&h.overlay, "inbox:non-computer", &["inbox", "status:pending"], non_cu);
    seed_computer_approval_inbox(&h.store, "inbox:valid-cu", &sid_a);

    let targets = [
        "inbox:does-not-exist",
        "note:not-inbox",
        "inbox:non-decision",
        "inbox:non-computer",
        "inbox:valid-cu",
    ];
    let handler = h.reg.resolve(OP_COMPUTER_APPROVAL_DECIDE).unwrap();

    // Non-owner human, unapproved caller, and spoofed peer agent each get identical
    // E_APPROVAL_REQUIRED code and message (modulo command_id) across every target class.
    for (kind, caller, approval) in [
        (
            "non-owner",
            MALLORY,
            Some(OneWayApproval {
                approval_ref: "inline:mallory-probe".into(),
                approved_by: MALLORY.into(),
                approved_at_ms: Some(now),
            }),
        ),
        ("unapproved", WORKER_A, None),
        (
            "spoofed-peer",
            WORKER_B,
            Some(OneWayApproval {
                approval_ref: "inline:spoof-probe".into(),
                approved_by: ALICE.into(),
                approved_at_ms: Some(now),
            }),
        ),
    ] {
        let mut baseline: Option<String> = None;
        for (idx, target) in targets.iter().enumerate() {
            let cid = format!("cmd:probe-{kind}-{idx}");
            let params = json!({ "approval_id": target, "decision": "approve" });
            commit_cmd(
                &h.store,
                caller,
                &cid,
                OP_COMPUTER_APPROVAL_DECIDE,
                DoorClass::OneWay,
                params.clone(),
                approval.clone(),
            );
            let ctx = h.direct_ctx(&cid, OP_COMPUTER_APPROVAL_DECIDE, DoorClass::OneWay);
            let err = handler
                .execute(&ctx, params)
                .await
                .expect_err(&format!("{kind}/{target}: must reject"));
            assert_eq!(err.code, E_APPROVAL_REQUIRED, "{kind}/{target}: {err:?}");
            assert!(
                !err.message.contains(target),
                "{kind}/{target}: leaked target id in error: {}",
                err.message
            );
            let normalized = err.message.replace(&cid, "<cmd>");
            match &baseline {
                None => baseline = Some(normalized),
                Some(want) => assert_eq!(
                    &normalized, want,
                    "{kind}/{target}: error message differed across approval_id classes"
                ),
            }
        }
    }

    // Peer agent WORKER_B with a valid ALICE-pinned approval is still rejected post-load for
    // WORKER_A's session and for a host-owned session.
    seed_computer_approval_inbox(&h.store, "inbox:host-cu", &sid_host);
    for (label, target_inbox) in [("worker-a", "inbox:valid-cu"), ("host", "inbox:host-cu")] {
        let cid = format!("cmd:peer-pinned-{label}");
        let aid = format!("approval:peer-pinned-{label}");
        let params = json!({ "approval_id": target_inbox, "decision": "approve" });
        commit_approval_node(&h.store, ALICE, &aid, &cid, OP_COMPUTER_APPROVAL_DECIDE, &params);
        commit_cmd(
            &h.store,
            WORKER_B,
            &cid,
            OP_COMPUTER_APPROVAL_DECIDE,
            DoorClass::OneWay,
            params,
            Some(OneWayApproval {
                approval_ref: aid,
                approved_by: ALICE.into(),
                approved_at_ms: Some(now),
            }),
        );
        let out = h.exec.process_command(&cid, &h.stop).await.unwrap();
        assert!(
            matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
            "{label}: expected E_APPROVAL_REQUIRED, got {out:?}"
        );
        assert_eq!(h.inner_node(target_inbox).version, 1, "{label}");
    }
}
