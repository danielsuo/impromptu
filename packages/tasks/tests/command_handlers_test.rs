use impromptu_core::state::{
    sha256_hex_json, AfterCommitContext, AfterCommitRegistry, Caller, CommitMeta, CommitOp,
    DefaultCommandHandlerRegistry, Handle, Precondition, StoreEventKind, E_APPROVAL_REQUIRED,
    E_INVALID_COMMAND,
};
use impromptu_store::{
    register_agent_command_graph_schema, CommandExecutor, CommandExecutorConfig,
    CommandProcessOutcome, MemoryBackend, Store, StoreCommandLeaseBackend,
};
use impromptu_tasks::{
    register_tasks_after_commit, register_tasks_after_commit_with_config,
    register_tasks_command_handlers, register_tasks_graph_schemas, ReviewGateAfterConfig,
    ReviewGateMode, OP_TASKS_NUDGE, OP_TASKS_ORGANIZE, OP_TASKS_PIPELINE_CONTROL, OP_TASKS_TRIAGE,
};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

fn register_tasks_schemas_on_store(store: &Store) -> Result<(), String> {
    if store.hooks().is_none() {
        return Ok(());
    }
    store.register_graph_schemas(register_tasks_graph_schemas)
}

fn open_tasks_store() -> Store {
    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    store
        .register_graph_schemas(register_agent_command_graph_schema)
        .expect("register agent schemas");
    register_tasks_schemas_on_store(&store).expect("register tasks schemas");
    store
}

fn executor_for(store: Store) -> CommandExecutor {
    let mut reg = DefaultCommandHandlerRegistry::new();
    register_tasks_command_handlers(&mut reg).expect("register");
    let backend = Arc::new(StoreCommandLeaseBackend::new(store, "agent:worker-tasks"));
    CommandExecutor::new(
        CommandExecutorConfig::new(
            "default",
            "worker-tasks",
            "agent:worker-tasks",
            Some("worker".into()),
            "boot-tasks",
        ),
        backend,
        Arc::new(reg),
    )
}

fn create_task_node(store: &Store, id: &str, status: &str, title: &str) {
    let caller = Caller::new("agent:lead");
    store
        .commit_as(
            &caller,
            &[],
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags: vec!["task".into(), format!("status:{status}")],
                owner: "agent:lead".into(),
                body: json!({
                    "title": title,
                    "status": status,
                    "priority": 2,
                    "owner": "agent:worker-1",
                    "created_by": "agent:lead",
                }),
            }],
        )
        .expect("create task");
}

fn queue_two_way(store: &Store, caller: &Caller, cmd_id: &str, op: &str, params: Value) {
    store
        .commit_as(
            caller,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(cmd_id.into()),
                    tags: vec!["agent_command".into(), "status:queued".into()],
                    owner: caller.principal.clone(),
                    body: json!({
                        "op": op,
                        "door": "two_way",
                        "params": params,
                        "created_at_ms": store.now_ms(),
                    }),
                },
                CommitOp::PutEdge {
                    actor: caller.principal.clone(),
                    src: cmd_id.into(),
                    dst: Handle::parse("agent:worker-tasks").unwrap(),
                    kind: Some("assigned_to".into()),
                },
            ],
        )
        .expect("queue two_way command");
}

fn queue_one_way_with_approval_node(
    store: &Store,
    cmd_owner: &Caller,
    cmd_id: &str,
    op: &str,
    params: &Value,
    approval_op: &str,
    approval_params_sha256: &str,
) {
    let human = Caller::new("human:alice");
    let approval_id = format!("approval:{cmd_id}");
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::PutNode {
                id: Some(approval_id.clone()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: "human:alice".into(),
                body: json!({
                    "kind": "command_approval",
                    "status": "approved",
                    "command_id": cmd_id,
                    "op": approval_op,
                    "params_sha256": approval_params_sha256,
                    "decided_by": "human:alice",
                }),
            }],
        )
        .expect("create approval");
    store
        .commit_as(
            cmd_owner,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(cmd_id.into()),
                    tags: vec!["agent_command".into(), "status:queued".into()],
                    owner: cmd_owner.principal.clone(),
                    body: json!({
                        "op": op,
                        "door": "one_way",
                        "params": params,
                        "approval": {
                            "approved_by": "human:alice",
                            "approval_ref": approval_id,
                        },
                        "created_at_ms": store.now_ms(),
                    }),
                },
                CommitOp::PutEdge {
                    actor: cmd_owner.principal.clone(),
                    src: cmd_id.into(),
                    dst: Handle::parse("agent:worker-tasks").unwrap(),
                    kind: Some("assigned_to".into()),
                },
            ],
        )
        .expect("queue one_way command");
}

#[tokio::test]
async fn tasks_organize_and_nudge_execute_via_command_executor() {
    let store = open_tasks_store();
    create_task_node(&store, "task-0001", "todo", "Ready task one");
    create_task_node(&store, "task-0002", "todo", "Task two");
    let exec = executor_for(store.clone());
    let stop = CancellationToken::new();
    let lead = Caller::new("agent:lead");

    queue_two_way(
        &store,
        &lead,
        "cmd:org",
        OP_TASKS_ORGANIZE,
        json!({ "action": "run", "dry_run": true }),
    );
    let org_res = exec
        .process_command("cmd:org", &stop)
        .await
        .expect("process organize");
    assert!(matches!(org_res, CommandProcessOutcome::Executed { .. }));
    let out = &store.node_get("cmd:org").unwrap().unwrap().body["result"];
    assert_eq!(out["ok"], json!(true));
    assert_eq!(out["dry_run"], json!(true));

    queue_two_way(
        &store,
        &lead,
        "cmd:nudge",
        OP_TASKS_NUDGE,
        json!({ "task_id": "task-0001", "force": true }),
    );
    let nudge_res = exec
        .process_command("cmd:nudge", &stop)
        .await
        .expect("process nudge");
    assert!(matches!(nudge_res, CommandProcessOutcome::Executed { .. }));
    let nudged = &store.node_get("cmd:nudge").unwrap().unwrap().body["result"];
    assert_eq!(nudged["ok"], json!(true));
    assert_eq!(nudged["task_id"], json!("task-0001"));
    assert_eq!(nudged["nudged"], json!(true));
    assert!(nudged["message_id"].as_str().is_some());
}

#[tokio::test]
async fn tasks_pipeline_control_on_hooked_store_and_pinned_one_way() {
    let store = open_tasks_store();
    store.seed_owner("human:alice").unwrap();
    let exec = executor_for(store.clone());
    let stop = CancellationToken::new();
    let lead = Caller::new("agent:lead");
    let human = Caller::new("human:alice");

    // `pause_dispatch` falls back to `state:<agent>:swarm.task_dispatch.pause` when `policy:*` is owner-protected!
    queue_two_way(
        &store,
        &lead,
        "cmd:pause",
        OP_TASKS_PIPELINE_CONTROL,
        json!({ "action": "pause_dispatch", "reason": "maintenance" }),
    );
    let pause_out = exec
        .process_command("cmd:pause", &stop)
        .await
        .expect("process pause");
    assert!(matches!(pause_out, CommandProcessOutcome::Executed { .. }));
    let paused = &store.node_get("cmd:pause").unwrap().unwrap().body["result"];
    assert_eq!(paused["ok"], json!(true));
    assert_eq!(paused["detail"]["paused"], json!(true));
    let pause_state_id = paused["detail"]["state_id"].as_str().expect("state_id");
    assert!(
        pause_state_id == "policy:swarm.task_dispatch.pause"
            || pause_state_id == "state:agent:worker-tasks:swarm.task_dispatch.pause"
    );
    assert_eq!(
        store.node_get(pause_state_id).unwrap().unwrap().body["paused"],
        json!(true)
    );

    // Unapproved OneWay `reset_breaker` fails closed at CommandExecutor.
    let reset_params = json!({ "action": "reset_breaker", "reason": "recovered" });
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("cmd:unapp-reset".into()),
                    tags: vec!["agent_command".into(), "status:queued".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "op": OP_TASKS_PIPELINE_CONTROL,
                        "door": "one_way",
                        "params": reset_params,
                        "created_at_ms": store.now_ms(),
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "cmd:unapp-reset".into(),
                    dst: Handle::parse("agent:worker-tasks").unwrap(),
                    kind: Some("assigned_to".into()),
                },
            ],
        )
        .expect("queue unapproved");
    let unapp_out = exec
        .process_command("cmd:unapp-reset", &stop)
        .await
        .expect("process unapp");
    assert!(matches!(
        unapp_out,
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    // Wrong `params_sha256` fails inside handler pinning check.
    queue_one_way_with_approval_node(
        &store,
        &lead,
        "cmd:bad-sha",
        OP_TASKS_PIPELINE_CONTROL,
        &reset_params,
        OP_TASKS_PIPELINE_CONTROL,
        "0000000000000000000000000000000000000000000000000000000000000000",
    );
    let bad_out = exec
        .process_command("cmd:bad-sha", &stop)
        .await
        .expect("process bad sha");
    assert!(matches!(
        bad_out,
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    // Deleted approval node also fails closed.
    let good_sha = sha256_hex_json(&reset_params);
    queue_one_way_with_approval_node(
        &store,
        &lead,
        "cmd:del-appr",
        OP_TASKS_PIPELINE_CONTROL,
        &reset_params,
        OP_TASKS_PIPELINE_CONTROL,
        &good_sha,
    );
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::DeleteNode {
                id: "approval:cmd:del-appr".into(),
                actor: "human:alice".into(),
            }],
        )
        .expect("delete approval");
    let del_out = exec
        .process_command("cmd:del-appr", &stop)
        .await
        .expect("process deleted appr");
    assert!(matches!(
        del_out,
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    // Both agent-owned+approval:* AND human-owned+approval:* OneWay succeed through real CommandExecutor!
    queue_one_way_with_approval_node(
        &store,
        &lead,
        "cmd:good-agent-reset",
        OP_TASKS_PIPELINE_CONTROL,
        &reset_params,
        OP_TASKS_PIPELINE_CONTROL,
        &good_sha,
    );
    let agent_ok = exec
        .process_command("cmd:good-agent-reset", &stop)
        .await
        .expect("process agent reset");
    assert!(matches!(agent_ok, CommandProcessOutcome::Executed { .. }));
    let res_a = &store.node_get("cmd:good-agent-reset").unwrap().unwrap().body["result"];
    assert_eq!(res_a["ok"], json!(true));
    assert_eq!(res_a["action"], json!("reset_breaker"));
    assert_eq!(res_a["detail"]["paused"], json!(false));

    queue_one_way_with_approval_node(
        &store,
        &human,
        "cmd:good-human-reset",
        OP_TASKS_PIPELINE_CONTROL,
        &reset_params,
        OP_TASKS_PIPELINE_CONTROL,
        &good_sha,
    );
    let human_ok = exec
        .process_command("cmd:good-human-reset", &stop)
        .await
        .expect("process human reset");
    assert!(matches!(human_ok, CommandProcessOutcome::Executed { .. }));
    let res_h = &store.node_get("cmd:good-human-reset").unwrap().unwrap().body["result"];
    assert_eq!(res_h["ok"], json!(true));
    assert_eq!(res_h["detail"]["paused"], json!(false));

    // Inline human-owned OneWay (without an approval:* node) also succeeds at version=3 under real CommandExecutor!
    let inline_params = json!({ "action": "pause_dispatch", "reason": "inline" });
    store
        .commit_as(
            &human,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("cmd:inline-human-pause".into()),
                    tags: vec!["agent_command".into(), "status:queued".into()],
                    owner: "human:alice".into(),
                    body: json!({
                        "op": OP_TASKS_PIPELINE_CONTROL,
                        "door": "one_way",
                        "params": inline_params,
                        "approval": {
                            "approved_by": "human:alice",
                            "approval_ref": "inline-confirmed",
                        },
                        "created_at_ms": store.now_ms(),
                    }),
                },
                CommitOp::PutEdge {
                    actor: "human:alice".into(),
                    src: "cmd:inline-human-pause".into(),
                    dst: Handle::parse("agent:worker-tasks").unwrap(),
                    kind: Some("assigned_to".into()),
                },
            ],
        )
        .expect("queue inline human");
    let inline_ok = exec
        .process_command("cmd:inline-human-pause", &stop)
        .await
        .expect("process inline human");
    assert!(matches!(inline_ok, CommandProcessOutcome::Executed { .. }));
    assert_eq!(
        store.node_get("cmd:inline-human-pause").unwrap().unwrap().body["result"]["detail"]["paused"],
        json!(true)
    );
}

#[tokio::test]
async fn tasks_triage_list_defer_and_dismiss_via_command_executor() {
    let store = open_tasks_store();
    let lead = Caller::new("agent:lead");
    store
        .commit_as(
            &lead,
            &[],
            &[CommitOp::PutNode {
                id: Some("prop-0001".into()),
                tags: vec!["task_proposal".into(), "status:pending".into()],
                owner: "agent:lead".into(),
                body: json!({
                    "title": "Proposed task",
                    "rule": "keyword",
                    "fingerprint": "fp-prop-0001",
                    "score": 0.9,
                    "member_ids": ["task-0001"],
                }),
            }],
        )
        .expect("seed proposal");

    let exec = executor_for(store.clone());
    let stop = CancellationToken::new();

    queue_two_way(
        &store,
        &lead,
        "cmd:t0",
        OP_TASKS_TRIAGE,
        json!({ "action": "list" }),
    );
    assert!(matches!(
        exec.process_command("cmd:t0", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    let listed = &store.node_get("cmd:t0").unwrap().unwrap().body["result"];
    assert_eq!(listed["ok"], json!(true));
    assert_eq!(listed["proposals"].as_array().map(Vec::len), Some(1));

    queue_two_way(
        &store,
        &lead,
        "cmd:t1",
        OP_TASKS_TRIAGE,
        json!({ "action": "defer" }),
    );
    assert!(matches!(
        exec.process_command("cmd:t1", &stop).await.unwrap(),
        CommandProcessOutcome::Failed { ref code, .. } if code == E_INVALID_COMMAND
    ));

    queue_two_way(
        &store,
        &lead,
        "cmd:t2",
        OP_TASKS_TRIAGE,
        json!({ "action": "defer", "proposal_id": "prop-0001", "deferred_until_ms": 1_700_005_000_000i64 }),
    );
    assert!(matches!(
        exec.process_command("cmd:t2", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    let deferred = &store.node_get("cmd:t2").unwrap().unwrap().body["result"];
    assert_eq!(deferred["ok"], json!(true));
    assert_eq!(deferred["action"], json!("defer"));
    assert_eq!(deferred["proposal_id"], json!("prop-0001"));

    queue_two_way(
        &store,
        &lead,
        "cmd:t3",
        OP_TASKS_TRIAGE,
        json!({ "action": "dismiss", "proposal_id": "prop-0001" }),
    );
    assert!(matches!(
        exec.process_command("cmd:t3", &stop).await.unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    assert_eq!(
        store.node_get("cmd:t3").unwrap().unwrap().body["result"]["ok"],
        json!(true)
    );
}

#[tokio::test]
async fn after_commit_review_gate_human_wait_and_inbox_resolver() {
    let store = open_tasks_store();
    let human = Caller::new("human:alice");
    let lead = Caller::new("agent:lead");
    store.seed_owner("human:alice").unwrap();
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::PutNode {
                id: Some("agent:reviewer-1".into()),
                tags: vec!["actor".into(), "role:reviewer".into()],
                owner: "human:alice".into(),
                body: json!({
                    "name": "reviewer-1",
                    "principal": "agent:reviewer-1",
                    "role": "reviewer",
                    "status": "idle",
                }),
            }],
        )
        .expect("seed actor");
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-root".into()),
                    tags: vec!["message".into(), "channel:impromptu".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "text": "Original thread" }),
                },
                CommitOp::PutNode {
                    id: Some("task-r1".into()),
                    tags: vec![
                        "task".into(),
                        "status:in_review".into(),
                        "attention:human".into(),
                    ],
                    owner: "agent:lead".into(),
                    body: json!({
                        "title": "Review me",
                        "status": "in_review",
                        "owner": "agent:worker-1",
                        "created_by": "agent:lead",
                        "waiting_on": ["human:alice"],
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "task-r1".into(),
                    dst: Handle::parse("human:alice").unwrap(),
                    kind: Some("awaits".into()),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "task-r1".into(),
                    dst: Handle::Node("msg-root".into()),
                    kind: Some("about".into()),
                },
                CommitOp::PutNode {
                    id: Some("inbox-rev-1".into()),
                    tags: vec![
                        "inbox".into(),
                        "status:pending".into(),
                        "inbox:review_request".into(),
                        "task:task-r1".into(),
                    ],
                    owner: "agent:lead".into(),
                    body: json!({
                        "kind": "review_request",
                        "status": "pending",
                        "task_id": "task-r1",
                    }),
                },
            ],
        )
        .expect("seed");

    let ac_reg = AfterCommitRegistry::new();
    register_tasks_after_commit_with_config(
        &ac_reg,
        ReviewGateAfterConfig {
            enabled: true,
            default_required_approvals: 1,
            block_self_approve: true,
            mode: ReviewGateMode::RoundRobin,
            reviewers: Vec::new(),
        },
    )
    .expect("register custom after_commit");
    let default_reg = AfterCommitRegistry::new();
    register_tasks_after_commit(&default_reg).expect("default after_commit");

    let backend = Arc::new(StoreCommandLeaseBackend::new(store.clone(), "agent:host"));
    let ac_ctx = AfterCommitContext {
        store_id: "default".into(),
        backend,
        agent_principal: "agent:host".into(),
        boot_id: "boot-ac".into(),
        now_ms: 1_700_000_001_000,
    };

    let mut ev_review = store
        .emit_event(
            &Caller::store(),
            StoreEventKind::NodeTagsAdded.as_str(),
            "task-r1",
            Some(json!({ "delta": ["status:in_review"] })),
        )
        .expect("emit tags added");
    ev_review.actor = "agent:worker-1".into();
    let results = ac_reg.dispatch_event(&ac_ctx, &ev_review).await;
    assert!(results.iter().all(|(_, r)| r.is_ok()));

    let rev_edges = store
        .edge_list_kind(Some("task-r1"), None, Some("review_by"))
        .expect("review_by edges");
    assert_eq!(rev_edges.len(), 1);
    assert_eq!(rev_edges[0].dst, "agent:reviewer-1");

    store
        .commit_as(
            &Caller::new("human:alice"),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-reply".into()),
                    tags: vec!["message".into(), "channel:impromptu".into()],
                    owner: "human:alice".into(),
                    body: json!({ "text": "Here is my answer" }),
                },
                CommitOp::PutEdge {
                    actor: "human:alice".into(),
                    src: "msg-reply".into(),
                    dst: Handle::Node("msg-root".into()),
                    kind: Some("replies_to".into()),
                },
            ],
        )
        .expect("human reply");
    let ev_msg = store
        .events_since(0, Some(100))
        .expect("events")
        .into_iter()
        .find(|e| e.target == "msg-reply" && e.kind == StoreEventKind::NodePut.as_str())
        .expect("node created event for msg-reply");
    let results = ac_reg.dispatch_event(&ac_ctx, &ev_msg).await;
    assert!(results.iter().all(|(_, r)| r.is_ok()));

    let updated_task = store.node_get("task-r1").unwrap().unwrap();
    assert!(!updated_task.tags.iter().any(|t| t == "attention:human"));
    assert_eq!(updated_task.body["waiting_on"], json!([]));
    assert!(store
        .edge_list_kind(Some("task-r1"), None, Some("awaits"))
        .unwrap()
        .is_empty());

    store
        .commit_with_meta(
            &Caller::new("human:alice"),
            &[Precondition::NodeVersion {
                id: "task-r1".into(),
                expected: updated_task.version,
            }],
            &[
                CommitOp::RemoveTags {
                    id: "task-r1".into(),
                    tags: vec!["status:in_review".into()],
                    actor: "human:alice".into(),
                },
                CommitOp::AddTags {
                    id: "task-r1".into(),
                    tags: vec!["status:done".into()],
                    actor: "human:alice".into(),
                },
                CommitOp::EmitEvent {
                    kind: "task.reviewed".into(),
                    actor: "human:alice".into(),
                    target: "task-r1".into(),
                    payload: json!({
                        "task_id": "task-r1",
                        "verdict": "approve",
                        "status": "done",
                    }),
                },
            ],
            CommitMeta::default(),
        )
        .expect("human task.reviewed");
    let ev_reviewed = store
        .events_since(0, Some(200))
        .expect("events")
        .into_iter()
        .find(|e| e.kind == "task.reviewed")
        .expect("task.reviewed event");
    let results = ac_reg.dispatch_event(&ac_ctx, &ev_reviewed).await;
    assert!(results.iter().all(|(_, r)| r.is_ok()));

    let inbox_after = store.node_get("inbox-rev-1").unwrap().unwrap();
    assert!(inbox_after.tags.iter().any(|t| t == "status:resolved"));
    assert_eq!(inbox_after.body["status"], json!("resolved"));
    assert_eq!(inbox_after.body["verdict"], json!("approve"));
}

mod multi_user_hardening {
    use super::*;
    use impromptu_core::state::{
        AfterCommitHandler, ColSpec, ColType, CommitError, CommitResult, EventsPageQuery,
        EventsPageResult, Node, SqlVal, StoreBackend, StoreEvent, StoreRead, StoreReadResult,
        StoreSubscription, TableSchema, TableSpec, DEFAULT_HUMAN_PRINCIPAL, OMITTED_ACTOR,
        STORE_PRINCIPAL,
    };
    use impromptu_store::policy::{EDGE_KIND_OWNED_BY, STORE_META_NODE_ID};
    use impromptu_tasks::{
        review_task_in_store, HumanReplyWaitAfterCommitHandler, ReviewGateAfterCommitHandler,
        ReviewVerdict, TaskLinkedReviewInboxAfterCommitHandler, TaskReviewReq,
    };
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    const REVOKED_CASES: &[(&str, &[&str], bool)] = &[
        ("disabled", &["actor", "human", "role:owner", "disabled"], false),
        (
            "status:suspended",
            &["actor", "human", "role:owner", "status:suspended"],
            false,
        ),
        (
            "role:revoked",
            &["actor", "human", "role:owner", "role:revoked"],
            false,
        ),
        (
            "rbac:denied",
            &["actor", "human", "role:owner", "rbac:denied"],
            false,
        ),
        (
            "raw disabled",
            &["actor", "human", "role:owner", " DiSaBlEd "],
            false,
        ),
        (
            "raw status:suspended",
            &["actor", "human", "role:owner", "\tSTATUS:SUSPENDED\n"],
            false,
        ),
        (
            "raw role:revoked",
            &["actor", "human", "role:owner", "  Role:Revoked "],
            false,
        ),
        (
            "raw rbac:denied",
            &["actor", "human", "role:owner", " RBAC:DENIED "],
            false,
        ),
        ("deleted tombstone", &["actor", "human", "role:owner"], true),
    ];

    #[derive(Default)]
    struct OverrideState {
        node_errors: BTreeMap<String, String>,
        node_overrides: BTreeMap<String, Option<Node>>,
        extra_node_tags: BTreeMap<String, Vec<String>>,
        store_members_error: Option<String>,
        store_members_query_error: Option<String>,
        owned_by_srcs: Vec<String>,
    }

    struct OverrideBackend {
        inner: Arc<MemoryBackend>,
        state: Mutex<OverrideState>,
        commits: AtomicUsize,
        store_members_probes: AtomicUsize,
        store_meta_reads: AtomicUsize,
    }

    impl OverrideBackend {
        fn new(inner: Arc<MemoryBackend>) -> Arc<Self> {
            Arc::new(Self {
                inner,
                state: Mutex::new(OverrideState::default()),
                commits: AtomicUsize::new(0),
                store_members_probes: AtomicUsize::new(0),
                store_meta_reads: AtomicUsize::new(0),
            })
        }

        fn reset_counters(&self) {
            self.commits.store(0, Ordering::SeqCst);
            self.store_members_probes.store(0, Ordering::SeqCst);
            self.store_meta_reads.store(0, Ordering::SeqCst);
            self.state.lock().unwrap().owned_by_srcs.clear();
        }

        fn clear_faults(&self) {
            let mut st = self.state.lock().unwrap();
            st.node_errors.clear();
            st.node_overrides.clear();
            st.extra_node_tags.clear();
            st.store_members_error = None;
            st.store_members_query_error = None;
        }

        fn set_node_error(&self, id: &str, err: &str) {
            self.state
                .lock()
                .unwrap()
                .node_errors
                .insert(id.to_string(), err.to_string());
        }

        fn set_node_override(&self, id: &str, node: Option<Node>) {
            self.state
                .lock()
                .unwrap()
                .node_overrides
                .insert(id.to_string(), node);
        }

        fn set_extra_tags(&self, id: &str, tags: &[&str]) {
            self.state.lock().unwrap().extra_node_tags.insert(
                id.to_string(),
                tags.iter().map(|t| (*t).to_string()).collect(),
            );
        }

        fn set_store_members_error(&self, err: Option<&str>) {
            self.state.lock().unwrap().store_members_error = err.map(str::to_string);
        }

        fn set_store_members_query_error(&self, err: Option<&str>) {
            self.state.lock().unwrap().store_members_query_error = err.map(str::to_string);
        }

        fn commits(&self) -> usize {
            self.commits.load(Ordering::SeqCst)
        }

        fn store_members_probes(&self) -> usize {
            self.store_members_probes.load(Ordering::SeqCst)
        }

        fn store_meta_reads(&self) -> usize {
            self.store_meta_reads.load(Ordering::SeqCst)
        }

        fn owned_by_srcs(&self) -> Vec<String> {
            self.state.lock().unwrap().owned_by_srcs.clone()
        }

        fn apply_extra_tags(&self, node: &mut Node) {
            if let Some(extra) = self.state.lock().unwrap().extra_node_tags.get(&node.id) {
                node.tags.extend(extra.iter().cloned());
            }
        }

        fn check_store_members_req(&self, req: &StoreRead) -> Result<(), String> {
            let (table, is_query) = match req {
                StoreRead::TableGet { table, .. } => (table.as_str(), false),
                StoreRead::TableQuery { table, .. } => (table.as_str(), true),
                _ => return Ok(()),
            };
            if !table.trim().eq_ignore_ascii_case("store_members") {
                return Ok(());
            }
            self.store_members_probes.fetch_add(1, Ordering::SeqCst);
            let st = self.state.lock().unwrap();
            if let Some(ref err) = st.store_members_error {
                return Err(err.clone());
            }
            if is_query {
                if let Some(ref err) = st.store_members_query_error {
                    return Err(err.clone());
                }
            }
            Ok(())
        }
    }

    impl StoreBackend for OverrideBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }

        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(spec)
        }

        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.commits.fetch_add(1, Ordering::SeqCst);
            self.inner.commit(pre, ops)
        }

        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.commits.fetch_add(1, Ordering::SeqCst);
            self.inner.commit_with_meta(caller, pre, ops, meta)
        }

        fn commit_as_caller(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            delegated_tags: &[String],
        ) -> Result<CommitResult, CommitError> {
            self.commits.fetch_add(1, Ordering::SeqCst);
            self.inner
                .commit_as_caller(caller, pre, ops, delegated_tags)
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

        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.check_store_members_req(&req)?;
            match &req {
                StoreRead::Node { id } => {
                    let key = id.trim();
                    if key == STORE_META_NODE_ID {
                        self.store_meta_reads.fetch_add(1, Ordering::SeqCst);
                    }
                    {
                        let st = self.state.lock().unwrap();
                        if let Some(err) = st.node_errors.get(key) {
                            return Err(err.clone());
                        }
                        if let Some(ov) = st.node_overrides.get(key) {
                            return Ok(StoreReadResult::Node(ov.clone()));
                        }
                    }
                    let mut res = self.inner.read(req)?;
                    if let StoreReadResult::Node(Some(ref mut node)) = res {
                        self.apply_extra_tags(node);
                    }
                    Ok(res)
                }
                StoreRead::Nodes { .. } => {
                    let mut res = self.inner.read(req)?;
                    if let StoreReadResult::Nodes(ref mut nodes) = res {
                        let st = self.state.lock().unwrap();
                        for node in nodes.iter_mut() {
                            if let Some(Some(ov)) = st.node_overrides.get(&node.id) {
                                *node = ov.clone();
                            } else if let Some(extra) = st.extra_node_tags.get(&node.id) {
                                node.tags.extend(extra.iter().cloned());
                            }
                        }
                    }
                    Ok(res)
                }
                StoreRead::Edges {
                    src: Some(src),
                    kind: Some(kind),
                    ..
                } if kind == EDGE_KIND_OWNED_BY => {
                    self.state.lock().unwrap().owned_by_srcs.push(src.clone());
                    self.inner.read(req)
                }
                StoreRead::Snapshot { reads } => {
                    let mut results = Vec::with_capacity(reads.len());
                    for sub in reads {
                        results.push(self.read(sub.clone())?);
                    }
                    let mut res = self
                        .inner
                        .read(StoreRead::Snapshot { reads: Vec::new() })?;
                    if let StoreReadResult::Snapshot(ref mut snap) = res {
                        snap.results = results;
                    }
                    Ok(res)
                }
                _ => self.inner.read(req),
            }
        }

        fn query_events_page(&self, req: &EventsPageQuery) -> Result<EventsPageResult, String> {
            self.inner.query_events_page(req)
        }

        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.check_store_members_req(&req)?;
            self.inner.try_read_table_spec(spec, req)
        }

        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }

        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }

        fn deleted_node_tags(&self, id: &str) -> Option<Vec<String>> {
            self.inner.deleted_node_tags(id)
        }

        fn isolate_edge_kind(&self, kind: &str) {
            self.inner.isolate_edge_kind(kind);
        }

        fn isolated_edge_kinds(&self) -> Vec<String> {
            self.inner.isolated_edge_kinds()
        }

        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }

        fn after_cursor(&self) -> Result<u64, String> {
            self.inner.after_cursor()
        }

        fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
            self.inner.advance_after_cursor(seq)
        }
    }

    fn store_members_spec() -> TableSpec {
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

    fn seed_members(mem: &MemoryBackend, rows: &[(&str, &str, &str)]) {
        mem.ensure_table_spec(&store_members_spec())
            .expect("ensure store_members");
        if rows.is_empty() {
            return;
        }
        let ops: Vec<CommitOp> = rows
            .iter()
            .map(|(principal, role, status)| CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text((*principal).into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text((*principal).into())),
                    ("role".into(), SqlVal::Text((*role).into())),
                    ("status".into(), SqlVal::Text((*status).into())),
                ]),
                actor: STORE_PRINCIPAL.into(),
                silent: false,
            })
            .collect();
        mem.commit(&[], &ops).expect("seed store_members");
    }

    fn raw_node(id: &str, owner: &str, tags: &[&str], body: Value, deleted: bool) -> Node {
        Node {
            id: id.to_string(),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            owner: owner.to_string(),
            body,
            version: 1,
            updated_at: 1_700_000_000_000,
            deleted,
        }
    }

    fn put_raw_node(mem: &MemoryBackend, id: &str, owner: &str, tags: &[&str], body: Value) {
        mem.commit(
            &[],
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
                owner: owner.into(),
                body,
            }],
        )
        .expect("put raw node");
    }

    fn put_raw_edge(mem: &MemoryBackend, src: &str, dst: Handle, kind: &str) {
        mem.commit(
            &[],
            &[CommitOp::PutEdge {
                src: src.into(),
                dst,
                kind: Some(kind.into()),
                actor: STORE_PRINCIPAL.into(),
            }],
        )
        .expect("put raw edge");
    }

    fn new_harness() -> (Arc<MemoryBackend>, Arc<OverrideBackend>, Store) {
        let mem = Arc::new(MemoryBackend::new());
        let ov = OverrideBackend::new(Arc::clone(&mem));
        let store = Store::from_backend(Arc::clone(&ov) as Arc<dyn StoreBackend>);
        store
            .register_graph_schemas(register_agent_command_graph_schema)
            .expect("register agent schemas");
        register_tasks_schemas_on_store(&store).expect("register tasks schemas");
        (mem, ov, store)
    }

    fn ac_ctx_for(store: &Store) -> AfterCommitContext {
        AfterCommitContext {
            store_id: "default".into(),
            backend: Arc::new(StoreCommandLeaseBackend::new(store.clone(), "agent:host")),
            agent_principal: "agent:host".into(),
            boot_id: "boot-mu".into(),
            now_ms: 1_700_000_002_000,
        }
    }

    fn mk_event(seq: u64, kind: &str, actor: &str, target: &str, payload: Value) -> StoreEvent {
        StoreEvent {
            seq,
            kind: kind.into(),
            actor: actor.into(),
            target: target.into(),
            payload,
            created_at: 1_700_000_002_000,
            client_op_id: None,
        }
    }

    fn seed_waiting_task(mem: &MemoryBackend, root_id: &str, task_id: &str, waits: &[&str]) {
        put_raw_node(
            mem,
            root_id,
            "agent:lead",
            &["message", "channel:main"],
            json!({ "text": "Question" }),
        );
        put_raw_node(
            mem,
            task_id,
            "agent:lead",
            &["task", "status:in_progress", "attention:human"],
            json!({
                "title": "Waiting task",
                "status": "in_progress",
                "owner": "agent:worker-1",
                "thread_id": root_id,
                "waiting_on": waits,
            }),
        );
        for w in waits {
            put_raw_edge(mem, task_id, Handle::parse(w).unwrap(), "awaits");
        }
    }

    fn seed_reply(
        mem: &MemoryBackend,
        msg_id: &str,
        root_id: &str,
        owner: &str,
        tags: &[&str],
        body: Value,
    ) {
        put_raw_node(mem, msg_id, owner, tags, body);
        put_raw_edge(mem, msg_id, Handle::Node(root_id.into()), "replies_to");
    }

    fn remaining_waits(store: &Store, task_id: &str) -> (BTreeSet<String>, BTreeSet<String>) {
        let task = store.node_get(task_id).unwrap().unwrap();
        let body_waits = task.body["waiting_on"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        let edge_waits = store
            .edge_list_kind(Some(task_id), None, Some("awaits"))
            .unwrap()
            .into_iter()
            .map(|e| e.dst)
            .collect();
        (body_waits, edge_waits)
    }

    fn seed_done_task_and_inbox(mem: &MemoryBackend, task_id: &str, inbox_id: &str) {
        put_raw_node(
            mem,
            task_id,
            "agent:lead",
            &["task", "status:approved"],
            json!({ "title": "Reviewed", "status": "approved", "owner": "agent:worker-1" }),
        );
        put_raw_node(
            mem,
            inbox_id,
            "agent:lead",
            &["inbox", "status:pending", "inbox:review_request"],
            json!({ "kind": "review_request", "status": "pending", "task_id": task_id }),
        );
    }

    fn delegate_handler() -> (HumanReplyWaitAfterCommitHandler, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let handler = HumanReplyWaitAfterCommitHandler::with_delegate(Arc::new(move |_, _, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(1)
        }));
        (handler, calls)
    }

    #[tokio::test]
    async fn ec1_human_reply_wait_store_members_delegate_errors_and_external_store() {
        let (mem, ov, store) = new_harness();
        seed_members(
            &mem,
            &[
                ("human:alice", "owner", "active"),
                ("human:carol", "admin", "active"),
                ("human:bob", "member", "active"),
                ("human:guest", "guest", "active"),
                ("human:susp", "owner", "suspended"),
                ("human:rev", "owner", "revoked"),
            ],
        );
        assert!(store.node_get(STORE_META_NODE_ID).unwrap().is_none());

        // Stale role:owner/role:admin node tags must not override store_members.
        for p in [
            "human:guest",
            "human:susp",
            "human:rev",
            "human:unlisted",
            DEFAULT_HUMAN_PRINCIPAL,
            "human:bob",
        ] {
            put_raw_node(
                &mem,
                p,
                STORE_PRINCIPAL,
                &["actor", "human", "role:owner", "role:admin"],
                json!({}),
            );
        }
        // Active admin with an actor node lacking any role:* tag; active owner has no node at all.
        put_raw_node(
            &mem,
            "human:carol",
            STORE_PRINCIPAL,
            &["actor", "human"],
            json!({}),
        );

        let ctx = ac_ctx_for(&store);
        let direct = HumanReplyWaitAfterCommitHandler::default();
        let (delegated, delegate_calls) = delegate_handler();

        let denied = [
            "human:guest",
            "human:susp",
            "human:rev",
            "human:unlisted",
            DEFAULT_HUMAN_PRINCIPAL,
        ];
        for (idx, actor) in denied.iter().enumerate() {
            let root = format!("root-d-{idx}");
            let task = format!("task-d-{idx}");
            let msg = format!("msg-d-{idx}");
            let waits = [*actor, "role:owner", "role:admin"];
            seed_waiting_task(&mem, &root, &task, &waits);
            seed_reply(
                &mem,
                &msg,
                &root,
                actor,
                &["message", "channel:main"],
                json!({ "text": "spoofed" }),
            );
            let ev = mk_event(
                100 + idx as u64,
                StoreEventKind::NodePut.as_str(),
                actor,
                &msg,
                json!({ "version": 1, "provenance": "directive" }),
            );

            ov.reset_counters();
            delegate_calls.store(0, Ordering::SeqCst);
            assert_eq!(delegated.on_event(&ctx, &ev).await, Ok(()), "{actor}");
            assert_eq!(delegate_calls.load(Ordering::SeqCst), 0, "{actor}");
            assert_eq!(ov.commits(), 0, "{actor}");

            ov.reset_counters();
            assert_eq!(direct.on_event(&ctx, &ev).await, Ok(()), "{actor}");
            assert_eq!(ov.commits(), 0, "{actor}");
            let expected: BTreeSet<String> = waits.iter().map(|s| (*s).to_string()).collect();
            assert_eq!(remaining_waits(&store, &task), (expected.clone(), expected));
        }

        // Demoted Member with stale role:owner/role:admin clears only human:bob.
        seed_waiting_task(
            &mem,
            "root-bob",
            "task-bob",
            &["human:bob", "role:owner", "role:admin"],
        );
        seed_reply(
            &mem,
            "msg-bob",
            "root-bob",
            "human:bob",
            &["message", "channel:main"],
            json!({ "text": "member reply" }),
        );
        let ev_bob = mk_event(
            200,
            StoreEventKind::NodePut.as_str(),
            "human:bob",
            "msg-bob",
            json!({ "version": 1 }),
        );
        assert_eq!(direct.on_event(&ctx, &ev_bob).await, Ok(()));
        let bob_left = BTreeSet::from(["role:owner".to_string(), "role:admin".to_string()]);
        assert_eq!(
            remaining_waits(&store, "task-bob"),
            (bob_left.clone(), bob_left)
        );
        assert!(store
            .node_get("task-bob")
            .unwrap()
            .unwrap()
            .has_tag("attention:human"));

        // Active Owner without role:* node tag clears human:alice and role:owner (not role:admin).
        seed_waiting_task(
            &mem,
            "root-alice",
            "task-alice",
            &["human:alice", "role:owner", "role:admin"],
        );
        seed_reply(
            &mem,
            "msg-alice",
            "root-alice",
            "human:alice",
            &["message", "channel:main"],
            json!({ "text": "owner reply" }),
        );
        let ev_alice = mk_event(
            201,
            StoreEventKind::NodePut.as_str(),
            "human:alice",
            "msg-alice",
            json!({ "version": 1 }),
        );
        assert_eq!(direct.on_event(&ctx, &ev_alice).await, Ok(()));
        let alice_left = BTreeSet::from(["role:admin".to_string()]);
        assert_eq!(
            remaining_waits(&store, "task-alice"),
            (alice_left.clone(), alice_left)
        );

        // Active Admin without role:* node tag clears human:carol and role:admin (not role:owner).
        seed_waiting_task(
            &mem,
            "root-carol",
            "task-carol",
            &["human:carol", "role:owner", "role:admin"],
        );
        seed_reply(
            &mem,
            "msg-carol",
            "root-carol",
            "human:carol",
            &["message", "channel:main"],
            json!({ "text": "admin reply" }),
        );
        let ev_carol = mk_event(
            202,
            StoreEventKind::NodePut.as_str(),
            "human:carol",
            "msg-carol",
            json!({ "version": 1 }),
        );
        assert_eq!(direct.on_event(&ctx, &ev_carol).await, Ok(()));
        let carol_left = BTreeSet::from(["role:owner".to_string()]);
        assert_eq!(
            remaining_waits(&store, "task-carol"),
            (carol_left.clone(), carol_left)
        );

        // Messages tagged origin:external_store (incl. untrimmed/mixed-case) skip before delegate.
        seed_waiting_task(&mem, "root-ext", "task-ext", &["human:alice"]);
        for (idx, raw_tag) in [
            "origin:external_store",
            " origin:external_store ",
            "Origin:External_Store",
            "\tORIGIN:EXTERNAL_STORE\n",
        ]
        .iter()
        .enumerate()
        {
            let msg = format!("msg-ext-{idx}");
            seed_reply(
                &mem,
                &msg,
                "root-ext",
                "human:alice",
                &["message", "channel:main"],
                json!({ "text": "imported", "promoted_from": { "store": "shared" } }),
            );
            ov.set_extra_tags(&msg, &[raw_tag]);
            let ev = mk_event(
                210 + idx as u64,
                StoreEventKind::NodePut.as_str(),
                "human:alice",
                &msg,
                json!({ "version": 1 }),
            );
            ov.reset_counters();
            delegate_calls.store(0, Ordering::SeqCst);
            assert_eq!(delegated.on_event(&ctx, &ev).await, Ok(()), "{raw_tag:?}");
            assert_eq!(delegate_calls.load(Ordering::SeqCst), 0, "{raw_tag:?}");
            assert_eq!(direct.on_event(&ctx, &ev).await, Ok(()), "{raw_tag:?}");
            assert_eq!(ov.commits(), 0, "{raw_tag:?}");
        }

        // body.promoted_from without origin:external_store still delegates and clears waits.
        seed_reply(
            &mem,
            "msg-promoted",
            "root-ext",
            "human:alice",
            &["message", "channel:main"],
            json!({ "text": "promoted", "promoted_from": { "store": "shared", "id": "m-1" } }),
        );
        let ev_prom = mk_event(
            220,
            StoreEventKind::NodePut.as_str(),
            "human:alice",
            "msg-promoted",
            json!({ "version": 1 }),
        );
        delegate_calls.store(0, Ordering::SeqCst);
        assert_eq!(delegated.on_event(&ctx, &ev_prom).await, Ok(()));
        assert_eq!(delegate_calls.load(Ordering::SeqCst), 1);
        assert_eq!(direct.on_event(&ctx, &ev_prom).await, Ok(()));
        assert_eq!(
            remaining_waits(&store, "task-ext"),
            (BTreeSet::new(), BTreeSet::new())
        );

        // Non-human actor passed directly to on_event is skipped before delegate.
        let ev_agent = mk_event(
            221,
            StoreEventKind::NodePut.as_str(),
            "agent:spoof",
            "msg-promoted",
            json!({ "version": 1 }),
        );
        delegate_calls.store(0, Ordering::SeqCst);
        assert_eq!(delegated.on_event(&ctx, &ev_agent).await, Ok(()));
        assert_eq!(delegate_calls.load(Ordering::SeqCst), 0);

        // Backend read errors on store:meta, store_members (get & query), and node:<actor> return Err.
        let (emem, eov, estore) = new_harness();
        seed_waiting_task(
            &emem,
            "root-err",
            "task-err",
            &[DEFAULT_HUMAN_PRINCIPAL, "role:owner", "human:alice"],
        );
        seed_reply(
            &emem,
            "msg-err",
            "root-err",
            "human:alice",
            &["message", "channel:main"],
            json!({ "text": "reply" }),
        );
        let ectx = ac_ctx_for(&estore);
        let ev_err = mk_event(
            300,
            StoreEventKind::NodePut.as_str(),
            "human:alice",
            "msg-err",
            json!({ "version": 1 }),
        );
        let ev_owner_err = mk_event(
            301,
            StoreEventKind::NodePut.as_str(),
            DEFAULT_HUMAN_PRINCIPAL,
            "msg-err",
            json!({ "version": 1 }),
        );
        for case in ["store_members_get", "actor_node"] {
            eov.clear_faults();
            let ev = match case {
                "store:meta" => {
                    eov.set_node_error(STORE_META_NODE_ID, "meta read boom");
                    &ev_owner_err
                }
                "store_members_get" => {
                    eov.set_store_members_error(Some("members read boom"));
                    &ev_err
                }
                "store_members_query" => {
                    eov.set_store_members_query_error(Some("members query boom"));
                    &ev_owner_err
                }
                "actor_node" => {
                    eov.set_node_error("human:alice", "actor read boom");
                    &ev_err
                }
                _ => unreachable!(),
            };
            eov.reset_counters();
            delegate_calls.store(0, Ordering::SeqCst);
            assert!(delegated.on_event(&ectx, ev).await.is_err(), "{case}");
            assert_eq!(delegate_calls.load(Ordering::SeqCst), 0, "{case}");
            assert!(direct.on_event(&ectx, ev).await.is_err(), "{case}");
            assert_eq!(eov.commits(), 0, "{case}");
        }
        eov.clear_faults();
        let all_err_waits = BTreeSet::from([
            DEFAULT_HUMAN_PRINCIPAL.to_string(),
            "role:owner".to_string(),
            "human:alice".to_string(),
        ]);
        assert_eq!(
            remaining_waits(&estore, "task-err"),
            (all_err_waits.clone(), all_err_waits)
        );
    }

    #[tokio::test]
    async fn ec2_revocation_mixed_case_provenance_and_review_inbox_resolver() {
        let wait_handler = HumanReplyWaitAfterCommitHandler::default();
        let (delegated_wait, delegate_calls) = delegate_handler();
        let inbox_handler = TaskLinkedReviewInboxAfterCommitHandler;

        // All 4 revocation tags (exact + trimmed/mixed-case) and deleted: true on exact or
        // lowercased actor node skip both handlers in SingleUser and MultiUser.
        for is_mu in [false, true] {
            for (actor, node_key) in [
                ("human:alice", "human:alice"),
                ("human:Alice", "human:Alice"),
                ("human:Alice", "human:alice"),
            ] {
                let (mem, ov, store) = new_harness();
                if is_mu {
                    seed_members(&mem, &[(actor, "owner", "active")]);
                }
                seed_waiting_task(&mem, "root-r", "task-w", &["human:alice", "role:owner"]);
                seed_reply(
                    &mem,
                    "msg-r",
                    "root-r",
                    actor,
                    &["message", "channel:main"],
                    json!({ "text": "reply" }),
                );
                seed_done_task_and_inbox(&mem, "task-i", "inbox-i");
                let ctx = ac_ctx_for(&store);

                for (idx, (label, tags, deleted)) in REVOKED_CASES.iter().enumerate() {
                    ov.clear_faults();
                    ov.set_node_override(
                        node_key,
                        Some(raw_node(node_key, STORE_PRINCIPAL, tags, json!({}), *deleted)),
                    );
                    let ev_wait = mk_event(
                        400 + idx as u64,
                        StoreEventKind::NodePut.as_str(),
                        actor,
                        "msg-r",
                        json!({ "version": 1, "provenance": "directive" }),
                    );
                    let ev_inbox = mk_event(
                        500 + idx as u64,
                        "task.reviewed",
                        actor,
                        "task-i",
                        json!({
                            "task_id": "task-i",
                            "verdict": "approve",
                            "status": "approved",
                            "provenance": "directive",
                        }),
                    );
                    assert!(wait_handler.handles_event(&ev_wait));
                    assert!(inbox_handler.handles_event(&ev_inbox));
                    ov.reset_counters();
                    delegate_calls.store(0, Ordering::SeqCst);
                    assert_eq!(
                        delegated_wait.on_event(&ctx, &ev_wait).await,
                        Ok(()),
                        "mu={is_mu} actor={actor} key={node_key} {label}"
                    );
                    assert_eq!(
                        delegate_calls.load(Ordering::SeqCst),
                        0,
                        "mu={is_mu} actor={actor} key={node_key} {label}"
                    );
                    assert_eq!(
                        wait_handler.on_event(&ctx, &ev_wait).await,
                        Ok(()),
                        "mu={is_mu} actor={actor} key={node_key} {label}"
                    );
                    assert_eq!(
                        inbox_handler.on_event(&ctx, &ev_inbox).await,
                        Ok(()),
                        "mu={is_mu} actor={actor} key={node_key} {label}"
                    );
                    assert_eq!(
                        ov.commits(),
                        0,
                        "mu={is_mu} actor={actor} key={node_key} {label}"
                    );
                }

                // Read error on the lowercased alias also propagates fail-closed.
                ov.clear_faults();
                ov.set_node_error(node_key, "alias read boom");
                let ev_inbox = mk_event(
                    599,
                    "task.reviewed",
                    actor,
                    "task-i",
                    json!({ "task_id": "task-i", "verdict": "approve", "status": "approved" }),
                );
                assert!(
                    inbox_handler.on_event(&ctx, &ev_inbox).await.is_err(),
                    "mu={is_mu} actor={actor} key={node_key}"
                );
                assert!(store
                    .node_get("inbox-i")
                    .unwrap()
                    .unwrap()
                    .has_tag("status:pending"));
            }
        }

        // Downward-only event.payload["provenance"] and store_members gating on inbox resolution.
        let (mem, ov, store) = new_harness();
        seed_members(
            &mem,
            &[
                ("human:alice", "owner", "active"),
                ("human:guest", "guest", "active"),
                ("human:susp", "owner", "suspended"),
                ("human:rev", "owner", "revoked"),
            ],
        );
        seed_waiting_task(&mem, "root-p", "task-pw", &["human:alice"]);
        seed_reply(
            &mem,
            "msg-p",
            "root-p",
            "human:alice",
            &["message", "channel:main"],
            json!({ "text": "ok" }),
        );
        seed_done_task_and_inbox(&mem, "task-pi", "inbox-pi");
        let ctx = ac_ctx_for(&store);

        for (idx, bad_prov) in [
            json!("untrusted_data"),
            json!(" UNTRUSTED_DATA "),
            json!("bogus"),
            json!(""),
            json!(123),
            json!(true),
        ]
        .into_iter()
        .enumerate()
        {
            let ev_w = mk_event(
                600 + idx as u64,
                StoreEventKind::NodePut.as_str(),
                "human:alice",
                "msg-p",
                json!({ "version": 1, "provenance": bad_prov }),
            );
            let ev_i = mk_event(
                620 + idx as u64,
                "task.reviewed",
                "human:alice",
                "task-pi",
                json!({
                    "task_id": "task-pi",
                    "verdict": "approve",
                    "status": "approved",
                    "provenance": bad_prov,
                }),
            );
            ov.reset_counters();
            delegate_calls.store(0, Ordering::SeqCst);
            assert_eq!(delegated_wait.on_event(&ctx, &ev_w).await, Ok(()));
            assert_eq!(delegate_calls.load(Ordering::SeqCst), 0, "{bad_prov}");
            assert_eq!(wait_handler.on_event(&ctx, &ev_w).await, Ok(()));
            assert_eq!(inbox_handler.on_event(&ctx, &ev_i).await, Ok(()));
            assert_eq!(ov.commits(), 0, "{bad_prov}");
        }

        // Spoofed "directive" does not let guest/suspended/revoked/unlisted/human:owner resolve.
        for (idx, actor) in [
            "human:guest",
            "human:susp",
            "human:rev",
            "human:unlisted",
            DEFAULT_HUMAN_PRINCIPAL,
            "agent:spoof",
        ]
        .iter()
        .enumerate()
        {
            let ev_i = mk_event(
                640 + idx as u64,
                "task.reviewed",
                actor,
                "task-pi",
                json!({
                    "task_id": "task-pi",
                    "verdict": "approve",
                    "status": "approved",
                    "provenance": "directive",
                }),
            );
            ov.reset_counters();
            assert_eq!(inbox_handler.on_event(&ctx, &ev_i).await, Ok(()), "{actor}");
            assert_eq!(ov.commits(), 0, "{actor}");
        }

        // store_members read error fails closed on inbox resolution.
        ov.set_store_members_error(Some("members boom"));
        let ev_null_i = mk_event(
            660,
            "task.reviewed",
            "human:alice",
            "task-pi",
            json!({
                "task_id": "task-pi",
                "verdict": "approve",
                "status": "approved",
                "provenance": null,
            }),
        );
        assert!(inbox_handler.on_event(&ctx, &ev_null_i).await.is_err());
        ov.clear_faults();

        // null and absent provenance proceed to Store checks and allow active human:alice.
        assert_eq!(inbox_handler.on_event(&ctx, &ev_null_i).await, Ok(()));
        assert!(store
            .node_get("inbox-pi")
            .unwrap()
            .unwrap()
            .has_tag("status:resolved"));
        let ev_null_w = mk_event(
            661,
            StoreEventKind::NodePut.as_str(),
            "human:alice",
            "msg-p",
            json!({ "version": 1, "provenance": null }),
        );
        assert_eq!(wait_handler.on_event(&ctx, &ev_null_w).await, Ok(()));
        assert_eq!(
            remaining_waits(&store, "task-pw"),
            (BTreeSet::new(), BTreeSet::new())
        );

        // store:meta-only MultiUser (no store_members): skip human:owner and guest-only humans.
        // Seed replies before enabling store:meta multi-user to model pre-transition replay.
        let (mmem, mov, mstore) = new_harness();
        put_raw_node(
            &mmem,
            DEFAULT_HUMAN_PRINCIPAL,
            STORE_PRINCIPAL,
            &["actor", "human", "role:owner"],
            json!({}),
        );
        put_raw_node(
            &mmem,
            "human:guest",
            STORE_PRINCIPAL,
            &["actor", "human", "role:guest"],
            json!({}),
        );
        put_raw_node(
            &mmem,
            "human:guest-member",
            STORE_PRINCIPAL,
            &["actor", "human", "role:guest", "role:member"],
            json!({}),
        );
        put_raw_node(
            &mmem,
            "human:guest-admin",
            STORE_PRINCIPAL,
            &["actor", "human", "role:guest", "role:admin"],
            json!({}),
        );
        mov.set_node_override(
            "human:raw-guest",
            Some(raw_node(
                "human:raw-guest",
                STORE_PRINCIPAL,
                &["actor", "human", " ROLE:GUEST "],
                json!({}),
                false,
            )),
        );
        let mctx = ac_ctx_for(&mstore);
        seed_done_task_and_inbox(&mmem, "task-mi", "inbox-mi");
        let meta_denied = [
            DEFAULT_HUMAN_PRINCIPAL,
            "human:OWNER",
            "human:guest",
            "human:Guest",
            "human:guest-member",
            "human:raw-guest",
        ];
        for (idx, actor) in meta_denied.iter().enumerate() {
            let root = format!("mroot-{idx}");
            let task = format!("mtask-{idx}");
            let msg = format!("mmsg-{idx}");
            let low = actor.to_ascii_lowercase();
            seed_waiting_task(&mmem, &root, &task, &[&low, "role:owner"]);
            seed_reply(
                &mmem,
                &msg,
                &root,
                actor,
                &["message", "channel:main"],
                json!({ "text": "hi" }),
            );
        }
        for (idx, actor) in meta_denied.iter().enumerate() {
            let msg = format!("mmsg-{idx}");
            let ev_w = mk_event(
                700 + idx as u64,
                StoreEventKind::NodePut.as_str(),
                actor,
                &msg,
                json!({ "version": 1, "provenance": "directive" }),
            );
            let ev_i = mk_event(
                720 + idx as u64,
                "task.reviewed",
                actor,
                "task-mi",
                json!({
                    "task_id": "task-mi",
                    "verdict": "approve",
                    "status": "approved",
                    "provenance": "directive",
                }),
            );
            mov.reset_counters();
            delegate_calls.store(0, Ordering::SeqCst);
            assert_eq!(delegated_wait.on_event(&mctx, &ev_w).await, Ok(()));
            assert_eq!(delegate_calls.load(Ordering::SeqCst), 0, "{actor}");
            assert_eq!(wait_handler.on_event(&mctx, &ev_w).await, Ok(()));
            assert_eq!(inbox_handler.on_event(&mctx, &ev_i).await, Ok(()));
            assert_eq!(mov.commits(), 0, "{actor}");
        }

        // role:guest paired with role:admin (and absent-node member) still proceeds on store:meta-only.
        seed_waiting_task(
            &mmem,
            "mroot-ga",
            "mtask-ga",
            &["human:guest-admin", "role:admin", "role:owner"],
        );
        seed_reply(
            &mmem,
            "mmsg-ga",
            "mroot-ga",
            "human:guest-admin",
            &["message", "channel:main"],
            json!({ "text": "admin ok" }),
        );
        let ev_ga = mk_event(
            740,
            StoreEventKind::NodePut.as_str(),
            "human:guest-admin",
            "mmsg-ga",
            json!({ "version": 1 }),
        );
        assert_eq!(wait_handler.on_event(&mctx, &ev_ga).await, Ok(()));
        let ga_left = BTreeSet::from(["role:owner".to_string()]);
        assert_eq!(
            remaining_waits(&mstore, "mtask-ga"),
            (ga_left.clone(), ga_left)
        );

        let ev_mi_ok = mk_event(
            741,
            "task.reviewed",
            "human:alice",
            "task-mi",
            json!({ "task_id": "task-mi", "verdict": "approve", "status": "approved" }),
        );
        assert_eq!(inbox_handler.on_event(&mctx, &ev_mi_ok).await, Ok(()));
        assert!(mstore
            .node_get("inbox-mi")
            .unwrap()
            .unwrap()
            .has_tag("status:resolved"));
    }

    #[tokio::test]
    async fn ec3_review_gate_controller_veto_claims_dedup_eligibility_and_candidates() {
        let (mem, ov, store) = new_harness();
        seed_members(
            &mem,
            &[
                ("human:alice", "member", "active"),
                ("human:bob", "member", "active"),
                ("human:carol", "member", "active"),
                ("human:guest", "guest", "active"),
                ("human:susp", "member", "suspended"),
                ("human:rev", "member", "revoked"),
                ("human:ctrl-rev", "member", "active"),
                ("human:ctrl-del", "member", "active"),
            ],
        );
        // Unprefixed agents linked directly via owned_by (proves edge lookup, not just prefix).
        put_raw_edge(
            &mem,
            "agent:alice-linked-rev",
            Handle::parse("human:alice").unwrap(),
            EDGE_KIND_OWNED_BY,
        );
        put_raw_edge(
            &mem,
            "agent:alice-linked-w",
            Handle::parse("human:alice").unwrap(),
            EDGE_KIND_OWNED_BY,
        );
        put_raw_edge(
            &mem,
            "agent:guest-linked-rev",
            Handle::parse("human:guest").unwrap(),
            EDGE_KIND_OWNED_BY,
        );
        let ctx = ac_ctx_for(&store);

        // 1. Controller conflict exclusion across owner, creator, assigned_to, working_on, claims
        //    (both directions, including owned_by-linked agents) for auto-assign and approval.
        let conflicted_reviewers = vec![
            "human:alice".to_string(),
            "agent:alice--rev".to_string(),
            "agent:alice-linked-rev".to_string(),
        ];
        let rg_pool_conflict = ReviewGateAfterCommitHandler::new(ReviewGateAfterConfig {
            enabled: true,
            default_required_approvals: 1,
            block_self_approve: true,
            mode: ReviewGateMode::Pool,
            reviewers: conflicted_reviewers.clone(),
        });
        let mut seq = 1_000u64;
        for relation in ["owner", "created_by", "assigned_to", "working_on", "claims"] {
            for subject in ["human:alice", "agent:alice--w1", "agent:alice-linked-w"] {
                let tid = format!("t-veto-{seq}");
                seq += 1;
                let mut body = json!({
                    "title": "Veto task",
                    "status": "in_review",
                    "required_approvals": 1,
                    "creator": OMITTED_ACTOR,
                    "dispatched_worker": STORE_PRINCIPAL,
                });
                let node_owner = match relation {
                    "owner" => subject,
                    "created_by" => {
                        body["created_by"] = json!(subject);
                        STORE_PRINCIPAL
                    }
                    _ => STORE_PRINCIPAL,
                };
                put_raw_node(&mem, &tid, node_owner, &["task", "status:in_review"], body);
                match relation {
                    "assigned_to" => {
                        put_raw_edge(&mem, &tid, Handle::parse(subject).unwrap(), "assigned_to");
                    }
                    "working_on" | "claims" => {
                        put_raw_edge(&mem, subject, Handle::Node(tid.clone()), relation);
                    }
                    _ => {}
                }

                ov.reset_counters();
                let ev_assign = mk_event(
                    seq,
                    StoreEventKind::NodeTagsAdded.as_str(),
                    "agent:lead",
                    &tid,
                    json!({ "delta": ["status:in_review"] }),
                );
                seq += 1;
                assert_eq!(
                    rg_pool_conflict.on_event(&ctx, &ev_assign).await,
                    Ok(()),
                    "{relation}/{subject}"
                );
                assert_eq!(ov.commits(), 0, "auto-assign {relation}/{subject}");
                let srcs = ov.owned_by_srcs();
                assert!(
                    !srcs.iter().any(|s| s == "agent:store" || s.contains('\0')),
                    "unexpected owned_by probe for reserved/omitted actor: {srcs:?}"
                );

                for rev in &conflicted_reviewers {
                    put_raw_edge(&mem, rev, Handle::Node(tid.clone()), "approves");
                    let ev_app = mk_event(
                        seq,
                        StoreEventKind::EdgePut.as_str(),
                        rev,
                        &tid,
                        json!({ "src": rev, "dst": format!("node:{tid}"), "kind": "approves" }),
                    );
                    seq += 1;
                    ov.reset_counters();
                    assert_eq!(rg_pool_conflict.on_event(&ctx, &ev_app).await, Ok(()));
                    assert_eq!(ov.commits(), 0, "approve {relation}/{subject} by {rev}");
                }
                assert!(store
                    .node_get(&tid)
                    .unwrap()
                    .unwrap()
                    .has_tag("status:in_review"));
            }
        }

        // 2. Same-controller quorum deduplication: keeps 1 vote per controller.
        let rg_default = ReviewGateAfterCommitHandler::new(ReviewGateAfterConfig::default());
        for (pair_idx, (a1, a2)) in [
            ("agent:bob--r1", "agent:bob--r2"),
            ("human:bob", "agent:bob--r1"),
        ]
        .iter()
        .enumerate()
        {
            let t1 = format!("t-dedup-q1-{pair_idx}");
            put_raw_node(
                &mem,
                &t1,
                "agent:lead",
                &["task", "status:in_review"],
                json!({ "title": "Q1", "status": "in_review", "required_approvals": 1 }),
            );
            put_raw_edge(&mem, a1, Handle::Node(t1.clone()), "approves");
            put_raw_edge(&mem, a2, Handle::Node(t1.clone()), "approves");
            let ev1 = mk_event(
                seq,
                StoreEventKind::EdgePut.as_str(),
                a2,
                &t1,
                json!({ "src": a2, "dst": format!("node:{t1}"), "kind": "approves" }),
            );
            seq += 1;
            assert_eq!(rg_default.on_event(&ctx, &ev1).await, Ok(()));
            assert!(
                store.node_get(&t1).unwrap().unwrap().has_tag("status:approved"),
                "q1 {a1}+{a2}"
            );

            for third in ["human:carol", "agent:rev-1"] {
                let t2 = format!("t-dedup-q2-{pair_idx}-{seq}");
                seq += 1;
                put_raw_node(
                    &mem,
                    &t2,
                    "agent:lead",
                    &["task", "status:in_review"],
                    json!({ "title": "Q2", "status": "in_review", "required_approvals": 2 }),
                );
                put_raw_edge(&mem, a1, Handle::Node(t2.clone()), "approves");
                put_raw_edge(&mem, a2, Handle::Node(t2.clone()), "approves");
                let ev2 = mk_event(
                    seq,
                    StoreEventKind::EdgePut.as_str(),
                    a2,
                    &t2,
                    json!({ "src": a2, "dst": format!("node:{t2}"), "kind": "approves" }),
                );
                seq += 1;
                assert_eq!(rg_default.on_event(&ctx, &ev2).await, Ok(()));
                assert!(
                    store
                        .node_get(&t2)
                        .unwrap()
                        .unwrap()
                        .has_tag("status:in_review"),
                    "q2 {a1}+{a2} must stay in_review"
                );

                put_raw_edge(&mem, third, Handle::Node(t2.clone()), "approves");
                let ev3 = mk_event(
                    seq,
                    StoreEventKind::EdgePut.as_str(),
                    third,
                    &t2,
                    json!({ "src": third, "dst": format!("node:{t2}"), "kind": "approves" }),
                );
                seq += 1;
                assert_eq!(rg_default.on_event(&ctx, &ev3).await, Ok(()));
                assert!(
                    store
                        .node_get(&t2)
                        .unwrap()
                        .unwrap()
                        .has_tag("status:approved"),
                    "q2 {a1}+{a2}+{third} must approve"
                );
            }
        }

        // Revoked sibling agent must not consume its controller's single vote before eligibility.
        put_raw_node(
            &mem,
            "agent:bob--r0-rev",
            STORE_PRINCIPAL,
            &["actor", "disabled"],
            json!({}),
        );
        put_raw_node(
            &mem,
            "t-dedup-rev-sib",
            "agent:lead",
            &["task", "status:in_review"],
            json!({ "title": "Sib", "status": "in_review", "required_approvals": 1 }),
        );
        put_raw_edge(
            &mem,
            "agent:bob--r0-rev",
            Handle::Node("t-dedup-rev-sib".into()),
            "approves",
        );
        put_raw_edge(
            &mem,
            "agent:bob--r2",
            Handle::Node("t-dedup-rev-sib".into()),
            "approves",
        );
        let ev_sib = mk_event(
            seq,
            StoreEventKind::EdgePut.as_str(),
            "agent:bob--r2",
            "t-dedup-rev-sib",
            json!({
                "src": "agent:bob--r2",
                "dst": "node:t-dedup-rev-sib",
                "kind": "approves",
            }),
        );
        seq += 1;
        assert_eq!(rg_default.on_event(&ctx, &ev_sib).await, Ok(()));
        assert!(store
            .node_get("t-dedup-rev-sib")
            .unwrap()
            .unwrap()
            .has_tag("status:approved"));

        // 3. Approver eligibility on store_members-only MultiUser.
        put_raw_node(
            &mem,
            "agent:team-dis",
            STORE_PRINCIPAL,
            &["actor", "disabled"],
            json!({}),
        );
        put_raw_node(
            &mem,
            "agent:team-susp",
            STORE_PRINCIPAL,
            &["actor", "status:suspended"],
            json!({}),
        );
        put_raw_node(
            &mem,
            "agent:team-rev",
            STORE_PRINCIPAL,
            &["actor", "role:revoked"],
            json!({}),
        );
        put_raw_node(
            &mem,
            "agent:team-den",
            STORE_PRINCIPAL,
            &["actor", "rbac:denied"],
            json!({}),
        );
        ov.set_node_override(
            "agent:team-del",
            Some(raw_node(
                "agent:team-del",
                STORE_PRINCIPAL,
                &["actor"],
                json!({}),
                true,
            )),
        );
        ov.set_node_override(
            "human:ctrl-rev",
            Some(raw_node(
                "human:ctrl-rev",
                STORE_PRINCIPAL,
                &["actor", "human", " RBAC:DENIED "],
                json!({}),
                false,
            )),
        );
        ov.set_node_override(
            "human:ctrl-del",
            Some(raw_node(
                "human:ctrl-del",
                STORE_PRINCIPAL,
                &["actor", "human"],
                json!({}),
                true,
            )),
        );
        put_raw_node(
            &mem,
            "t-elig",
            "agent:lead",
            &["task", "status:in_review"],
            json!({ "title": "Elig", "status": "in_review", "required_approvals": 1 }),
        );
        for bad in [
            "agent:team-dis",
            "agent:team-susp",
            "agent:team-rev",
            "agent:team-den",
            "agent:team-del",
            "agent:ctrl-rev--r1",
            "agent:ctrl-del--r1",
            "agent:guest--r1",
            "agent:guest-linked-rev",
            "agent:susp--r1",
            "agent:rev--r1",
            "agent:unlisted--r1",
            "agent:owner--r1",
            "human:guest",
            "human:susp",
            "human:rev",
            "human:unlisted",
            DEFAULT_HUMAN_PRINCIPAL,
            "HUMAN:owner",
            STORE_PRINCIPAL,
        ] {
            put_raw_edge(&mem, bad, Handle::Node("t-elig".into()), "approves");
            let ev = mk_event(
                seq,
                StoreEventKind::EdgePut.as_str(),
                bad,
                "t-elig",
                json!({ "src": bad, "dst": "node:t-elig", "kind": "approves" }),
            );
            seq += 1;
            ov.reset_counters();
            assert_eq!(rg_default.on_event(&ctx, &ev).await, Ok(()), "{bad}");
            assert_eq!(ov.commits(), 0, "ineligible approver {bad}");
        }
        // Active unprefixed team agent stays eligible, yet requests_changes remains conservative.
        put_raw_edge(
            &mem,
            "agent:team-rev",
            Handle::Node("t-elig".into()),
            "requests_changes",
        );
        put_raw_edge(&mem, "agent:rev-1", Handle::Node("t-elig".into()), "approves");
        let ev_blocked = mk_event(
            seq,
            StoreEventKind::EdgePut.as_str(),
            "agent:rev-1",
            "t-elig",
            json!({ "src": "agent:rev-1", "dst": "node:t-elig", "kind": "approves" }),
        );
        seq += 1;
        assert_eq!(rg_default.on_event(&ctx, &ev_blocked).await, Ok(()));
        assert!(store
            .node_get("t-elig")
            .unwrap()
            .unwrap()
            .has_tag("status:in_review"));

        // Removing the blocking requests_changes lets active unprefixed agent:rev-1 approve.
        mem.commit(
            &[],
            &[CommitOp::DeleteEdge {
                src: "agent:team-rev".into(),
                dst: Handle::Node("t-elig".into()),
                kind: Some("requests_changes".into()),
                actor: STORE_PRINCIPAL.into(),
            }],
        )
        .unwrap();
        let ev_unblocked = mk_event(
            seq,
            StoreEventKind::EdgeDeleted.as_str(),
            "agent:team-rev",
            "t-elig",
            json!({
                "src": "agent:team-rev",
                "dst": "node:t-elig",
                "kind": "requests_changes",
            }),
        );
        seq += 1;
        assert_eq!(rg_default.on_event(&ctx, &ev_unblocked).await, Ok(()));
        assert!(store
            .node_get("t-elig")
            .unwrap()
            .unwrap()
            .has_tag("status:approved"));

        // 4. store:meta-only MultiUser approver eligibility: skips human:owner, guest-only human,
        //    and agent:<guest>--* while keeping non-guest human and unprefixed team agent.
        let (mmem, mov, mstore) = new_harness();
        put_raw_node(
            &mmem,
            "human:guest",
            STORE_PRINCIPAL,
            &["actor", "human", "role:guest"],
            json!({}),
        );
        put_raw_node(
            &mmem,
            "t-meta-elig",
            "agent:lead",
            &["task", "status:in_review"],
            json!({ "title": "Meta elig", "status": "in_review", "required_approvals": 1 }),
        );
        let mctx = ac_ctx_for(&mstore);
        for bad in [
            DEFAULT_HUMAN_PRINCIPAL,
            "human:guest",
            "agent:guest--r1",
            "agent:owner--r1",
        ] {
            put_raw_edge(&mmem, bad, Handle::Node("t-meta-elig".into()), "approves");
            let ev = mk_event(
                seq,
                StoreEventKind::EdgePut.as_str(),
                bad,
                "t-meta-elig",
                json!({ "src": bad, "dst": "node:t-meta-elig", "kind": "approves" }),
            );
            seq += 1;
            mov.reset_counters();
            assert_eq!(rg_default.on_event(&mctx, &ev).await, Ok(()), "{bad}");
            assert_eq!(mov.commits(), 0, "meta-only {bad}");
        }
        put_raw_edge(
            &mmem,
            "human:carol",
            Handle::Node("t-meta-elig".into()),
            "approves",
        );
        let ev_meta_ok = mk_event(
            seq,
            StoreEventKind::EdgePut.as_str(),
            "human:carol",
            "t-meta-elig",
            json!({ "src": "human:carol", "dst": "node:t-meta-elig", "kind": "approves" }),
        );
        seq += 1;
        assert_eq!(rg_default.on_event(&mctx, &ev_meta_ok).await, Ok(()));
        assert!(mstore
            .node_get("t-meta-elig")
            .unwrap()
            .unwrap()
            .has_tag("status:approved"));

        // 5. on_task_in_review skips origin:external_store tasks; resolve_candidates skips
        //    4-tag-revoked reviewers in Pool, RoundRobin, and discovered modes (leaving Fixed intact).
        let (cmem, cov, cstore) = new_harness();
        for (id, tag) in [
            ("agent:r-dis", "disabled"),
            ("agent:r-susp", "status:suspended"),
            ("agent:r-rev", "role:revoked"),
            ("agent:r-den", "rbac:denied"),
        ] {
            put_raw_node(
                &cmem,
                id,
                STORE_PRINCIPAL,
                &["actor", "role:reviewer", tag],
                json!({}),
            );
        }
        put_raw_node(
            &cmem,
            "agent:r-raw",
            STORE_PRINCIPAL,
            &["actor", "role:reviewer"],
            json!({}),
        );
        cov.set_extra_tags("agent:r-raw", &[" ROLE:REVOKED "]);
        put_raw_node(
            &cmem,
            "agent:r-ok",
            STORE_PRINCIPAL,
            &["actor", "role:reviewer"],
            json!({}),
        );
        let cctx = ac_ctx_for(&cstore);
        let all_configured = vec![
            "agent:r-dis".into(),
            "agent:r-susp".into(),
            "agent:r-rev".into(),
            "agent:r-den".into(),
            "agent:r-raw".into(),
            "agent:r-ok".into(),
        ];

        for (label, mode, reviewers) in [
            ("pool", ReviewGateMode::Pool, all_configured.clone()),
            ("rr", ReviewGateMode::RoundRobin, all_configured.clone()),
            ("disc-pool", ReviewGateMode::Pool, Vec::new()),
            ("disc-rr", ReviewGateMode::RoundRobin, Vec::new()),
        ] {
            let tid = format!("t-cand-{label}");
            put_raw_node(
                &cmem,
                &tid,
                "agent:lead",
                &["task", "status:in_review"],
                json!({ "title": label, "status": "in_review", "required_approvals": 3 }),
            );
            let rg = ReviewGateAfterCommitHandler::new(ReviewGateAfterConfig {
                enabled: true,
                default_required_approvals: 3,
                block_self_approve: true,
                mode,
                reviewers,
            });
            let ev = mk_event(
                seq,
                StoreEventKind::NodePut.as_str(),
                "agent:lead",
                &tid,
                json!({ "version": 1 }),
            );
            seq += 1;
            assert_eq!(rg.on_event(&cctx, &ev).await, Ok(()), "{label}");
            let assigned: Vec<String> = cstore
                .edge_list_kind(Some(&tid), None, Some("review_by"))
                .unwrap()
                .into_iter()
                .map(|e| e.dst)
                .collect();
            assert_eq!(assigned, vec!["agent:r-ok".to_string()], "{label}");
        }

        // Fixed mode candidate filtering stays unchanged.
        put_raw_node(
            &cmem,
            "t-cand-fixed",
            "agent:lead",
            &["task", "status:in_review"],
            json!({ "title": "fixed", "status": "in_review", "required_approvals": 1 }),
        );
        let rg_fixed = ReviewGateAfterCommitHandler::new(ReviewGateAfterConfig {
            enabled: true,
            default_required_approvals: 1,
            block_self_approve: true,
            mode: ReviewGateMode::Fixed,
            reviewers: vec!["agent:r-dis".into()],
        });
        let ev_fixed = mk_event(
            seq,
            StoreEventKind::NodePut.as_str(),
            "agent:lead",
            "t-cand-fixed",
            json!({ "version": 1 }),
        );
        seq += 1;
        assert_eq!(rg_fixed.on_event(&cctx, &ev_fixed).await, Ok(()));
        assert_eq!(
            cstore
                .edge_list_kind(Some("t-cand-fixed"), None, Some("review_by"))
                .unwrap()
                .len(),
            1
        );

        // origin:external_store tasks (incl. untrimmed/mixed-case) are skipped in on_task_in_review.
        let rg_disc = ReviewGateAfterCommitHandler::new(ReviewGateAfterConfig {
            enabled: true,
            default_required_approvals: 1,
            block_self_approve: true,
            mode: ReviewGateMode::Pool,
            reviewers: Vec::new(),
        });
        for (idx, raw_tag) in ["origin:external_store", " Origin:External_Store "]
            .iter()
            .enumerate()
        {
            let tid = format!("t-ext-{idx}");
            put_raw_node(
                &cmem,
                &tid,
                "agent:lead",
                &["task", "status:in_review"],
                json!({ "title": "ext", "status": "in_review", "required_approvals": 1 }),
            );
            cov.set_extra_tags(&tid, &[raw_tag]);
            let ev = mk_event(
                seq,
                StoreEventKind::NodePut.as_str(),
                "agent:lead",
                &tid,
                json!({ "version": 1 }),
            );
            seq += 1;
            cov.reset_counters();
            assert_eq!(rg_disc.on_event(&cctx, &ev).await, Ok(()), "{raw_tag:?}");
            assert_eq!(cov.commits(), 0, "{raw_tag:?}");
        }
    }

    #[tokio::test]
    async fn ec4_single_user_parity_with_absent_and_empty_store_members() {
        for empty_table in [false, true] {
            let (mem, _ov, store) = new_harness();
            if empty_table {
                seed_members(&mem, &[]);
            }
            assert!(store.node_get(STORE_META_NODE_ID).unwrap().is_none());
            assert!(store.node_get(DEFAULT_HUMAN_PRINCIPAL).unwrap().is_none());
            assert!(store.node_get("human:alice").unwrap().is_none());

            let ctx = ac_ctx_for(&store);
            let wait_handler = HumanReplyWaitAfterCommitHandler::default();
            let inbox_handler = TaskLinkedReviewInboxAfterCommitHandler;
            let rg = ReviewGateAfterCommitHandler::new(ReviewGateAfterConfig::default());

            // Absent human:owner clears human:owner, role:owner, and msg.body.author.
            seed_waiting_task(
                &mem,
                "root-su-o",
                "task-su-o",
                &[DEFAULT_HUMAN_PRINCIPAL, "role:owner", "human:alice"],
            );
            seed_reply(
                &mem,
                "msg-su-o",
                "root-su-o",
                DEFAULT_HUMAN_PRINCIPAL,
                &["message", "channel:main"],
                json!({ "text": "approved", "author": "human:alice" }),
            );
            let ev_wo = mk_event(
                10,
                StoreEventKind::NodePut.as_str(),
                DEFAULT_HUMAN_PRINCIPAL,
                "msg-su-o",
                json!({ "version": 1 }),
            );
            assert_eq!(wait_handler.on_event(&ctx, &ev_wo).await, Ok(()));
            let want_o: BTreeSet<String> =
                [DEFAULT_HUMAN_PRINCIPAL, "role:owner", "human:alice"]
                    .into_iter()
                    .map(str::to_string)
                    .collect();
            assert_eq!(remaining_waits(&store, "task-su-o"), (want_o.clone(), want_o));

            // Absent human:alice clears human:alice (and human:owner when root author matches).
            seed_waiting_task(&mem, "root-su-a", "task-su-a", &["human:alice"]);
            seed_reply(
                &mem,
                "msg-su-a",
                "root-su-a",
                "human:alice",
                &["message", "channel:main"],
                json!({ "text": "reply" }),
            );
            let ev_wa = mk_event(
                11,
                StoreEventKind::NodePut.as_str(),
                "human:alice",
                "msg-su-a",
                json!({ "version": 1 }),
            );
            assert_eq!(wait_handler.on_event(&ctx, &ev_wa).await, Ok(()));
            assert_eq!(remaining_waits(&store, "task-su-a"), (BTreeSet::new(), BTreeSet::new()));

            // Absent human:owner and human:alice both resolve inbox cards and flip status:approved.
            for (idx, actor) in [DEFAULT_HUMAN_PRINCIPAL, "human:alice"].iter().enumerate() {
                let tid_i = format!("task-su-i-{idx}");
                let iid = format!("inbox-su-{idx}");
                seed_done_task_and_inbox(&mem, &tid_i, &iid);
                let ev_i = mk_event(
                    20 + idx as u64,
                    "task.reviewed",
                    actor,
                    &tid_i,
                    json!({ "task_id": tid_i, "verdict": "approve", "status": "approved" }),
                );
                assert_eq!(inbox_handler.on_event(&ctx, &ev_i).await, Ok(()));
                assert_eq!(
                    store.node_get(&iid).unwrap().unwrap().has_tag("status:resolved"),
                    *actor == "human:alice",
                    "actor={actor}"
                );

                let tid_r = format!("task-su-r-{idx}");
                put_raw_node(
                    &mem,
                    &tid_r,
                    "agent:lead",
                    &["task", "status:in_review"],
                    json!({ "title": "SU rev", "status": "in_review", "required_approvals": 1 }),
                );
                put_raw_edge(&mem, actor, Handle::Node(tid_r.clone()), "approves");
                let ev_r = mk_event(
                    30 + idx as u64,
                    StoreEventKind::EdgePut.as_str(),
                    actor,
                    &tid_r,
                    json!({ "src": actor, "dst": format!("node:{tid_r}"), "kind": "approves" }),
                );
                assert_eq!(rg.on_event(&ctx, &ev_r).await, Ok(()));
                assert_eq!(
                    store.node_get(&tid_r).unwrap().unwrap().has_tag("status:approved"),
                    *actor == "human:alice",
                    "actor={actor}"
                );
            }
        }
    }

    #[test]
    fn ec5_review_task_in_store_effective_multi_user_and_zero_extra_probes() {
        let mem = Arc::new(MemoryBackend::new());
        seed_members(&mem, &[("human:alice", "owner", "active")]);
        put_raw_node(
            &mem,
            DEFAULT_HUMAN_PRINCIPAL,
            STORE_PRINCIPAL,
            &["actor", "human"],
            json!({}),
        );
        put_raw_node(
            &mem,
            "t-rev-1",
            "agent:lead",
            &["task", "status:in_review"],
            json!({
                "title": "Review target",
                "status": "in_review",
                "owner": "agent:worker-1",
                "required_approvals": 2,
            }),
        );
        let ov = OverrideBackend::new(Arc::clone(&mem));
        let unhooked = Store::from_backend_unhooked(Arc::clone(&ov) as Arc<dyn StoreBackend>);
        let hooked = Store::from_backend(Arc::clone(&ov) as Arc<dyn StoreBackend>);
        register_tasks_schemas_on_store(&hooked).expect("register tasks schemas");
        assert!(unhooked.node_get(STORE_META_NODE_ID).unwrap().is_none());

        let mk_req = |task_id: &str| TaskReviewReq {
            store: None,
            task_id: task_id.into(),
            verdict: ReviewVerdict::Approve,
            comment: None,
            defect_class: None,
        };

        for (label, store) in [("unhooked", &unhooked), ("hooked", &hooked)] {
            for bad in [
                "human",
                "Human",
                DEFAULT_HUMAN_PRINCIPAL,
                "HUMAN:OWNER",
                "human:OWNER",
                "@human:owner",
                "owner",
            ] {
                ov.reset_counters();
                let err = match review_task_in_store(store, &Caller::raw(bad), mk_req("t-rev-1")) {
                    Err(e) => e,
                    Ok(_) => panic!("{label}: expected rejection for {bad}"),
                };
                assert!(
                    err.starts_with("PermissionDenied:"),
                    "{label}/{bad}: expected PermissionDenied, got {err}"
                );
                assert_eq!(ov.commits(), 0, "{label}/{bad}");
            }
        }

        // On an unhooked Store, full review_task_in_store for human:alice and agent:rev-1
        // performs 0 store_members probes and 0 store:meta reads in resolve_reviewer_principal.
        for good in ["human:alice", "agent:rev-1"] {
            ov.reset_counters();
            let resp = review_task_in_store(&unhooked, &Caller::raw(good), mk_req("t-rev-1"))
                .expect(good);
            assert_eq!(resp.edge.src, good);
            assert_eq!(ov.store_members_probes(), 0, "{good}");
            assert_eq!(ov.store_meta_reads(), 0, "{good}");
        }

        // On a hooked Store, resolve_reviewer_principal also performs 0 store_members probes
        // before commit (verified via missing-task exit immediately after principal resolution).
        for good in ["human:alice", "agent:rev-1"] {
            ov.reset_counters();
            let err = review_task_in_store(&hooked, &Caller::raw(good), mk_req("t-missing"))
                .unwrap_err();
            assert!(!err.starts_with("PermissionDenied:"), "{good}: {err}");
            assert_eq!(ov.store_members_probes(), 0, "{good}");
            assert_eq!(ov.store_meta_reads(), 0, "{good}");
        }

        // SingleUser parity: empty store_members and no store:meta still allows human / human:owner.
        let su_mem = Arc::new(MemoryBackend::new());
        seed_members(&su_mem, &[]);
        let su_store = Store::from_backend(Arc::clone(&su_mem) as Arc<dyn StoreBackend>);
        register_tasks_schemas_on_store(&su_store).expect("register tasks schemas");
        for (idx, p) in ["human", "Human", DEFAULT_HUMAN_PRINCIPAL]
            .iter()
            .enumerate()
        {
            let tid = format!("t-su-{idx}");
            put_raw_node(
                &su_mem,
                &tid,
                "agent:lead",
                &["task", "status:in_review"],
                json!({ "title": "SU", "status": "in_review", "required_approvals": 1 }),
            );
            if *p == DEFAULT_HUMAN_PRINCIPAL {
                let err = review_task_in_store(&su_store, &Caller::raw(*p), mk_req(&tid))
                    .expect_err("unrostered human:owner must be rejected at S = 0");
                assert!(err.contains("PermissionDenied"), "{p}: {err}");
            } else {
                let err = review_task_in_store(&su_store, &Caller::raw(*p), mk_req(&tid))
                    .expect_err("bare human must be rejected");
                assert!(err.contains("bare 'human'"), "{p}: {err}");
            }
        }
    }
}

#[tokio::test]
async fn v1_tasks_terminal_decision_cancel_policy_grant_and_snooze_transition() {
    use impromptu_core::state::StoreEvent;
    use impromptu_tasks::types::{
        is_task_notice_dismissed, TaskStatus, MAX_TASK_SNOOZE_HORIZON_MS,
    };
    use impromptu_tasks::{
        is_snoozed, reconcile_protected_root_grant_decisions, snooze_task_in_store,
        transition_task_in_store, TaskSnoozeReq, TasksConfig,
    };

    let store = open_tasks_store();
    let alice = Caller::new("human:alice");
    let lead = Caller::new("agent:lead");
    let now_ms = store.now_ms();

    store
        .commit_as(
            &Caller::store(),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task-v1".into()),
                    tags: vec!["task".into(), "status:in_review".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "title": "V1 task", "status": "in_review" }),
                },
                CommitOp::PutNode {
                    id: Some("inbox-rv-1".into()),
                    tags: vec!["inbox".into(), "status:pending".into(), "attention:review".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "inbox_kind": "review_request",
                        "status": "pending",
                        "task_id": "task-v1",
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "inbox-rv-1".into(),
                    dst: Handle::Node("task-v1".into()),
                    kind: Some("inbox_for".into()),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "inbox-rv-1".into(),
                    dst: Handle::Human("alice".into()),
                    kind: Some("awaits".into()),
                },
                CommitOp::PutNode {
                    id: Some("inbox-dec-1".into()),
                    tags: vec![
                        "inbox".into(),
                        "decision:v1".into(),
                        "status:pending".into(),
                        "attention:decision".into(),
                    ],
                    owner: "agent:lead".into(),
                    body: json!({
                        "inbox_kind": "decision_request",
                        "status": "pending",
                        "decision_status": "open",
                        "decision_packet": { "headline": "Pick?", "options": [] },
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "inbox-dec-1".into(),
                    dst: Handle::Node("task-v1".into()),
                    kind: Some("inbox_for".into()),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "inbox-dec-1".into(),
                    dst: Handle::Human("alice".into()),
                    kind: Some("awaits".into()),
                },
            ],
        )
        .unwrap();

    // 1. `snooze_task_in_store` enforces 365d horizon + paired revision-fenced dismiss.
    let v0 = store.node_get("task-v1").unwrap().unwrap().version;
    assert!(
        snooze_task_in_store(
            &store,
            &alice,
            &TaskSnoozeReq {
                task_id: "task-v1".into(),
                expected_version: v0,
                snoozed_until_ms: Some(Some(now_ms + MAX_TASK_SNOOZE_HORIZON_MS + 1)),
                ..Default::default()
            },
            now_ms,
        )
        .is_err()
    );
    assert!(
        snooze_task_in_store(
            &store,
            &alice,
            &TaskSnoozeReq {
                task_id: "task-v1".into(),
                expected_version: v0,
                dismissed_at_ms: Some(Some(now_ms)),
                ..Default::default()
            },
            now_ms,
        )
        .is_err()
    );
    let sn = snooze_task_in_store(
        &store,
        &alice,
        &TaskSnoozeReq {
            task_id: "task-v1".into(),
            expected_version: v0,
            snoozed_until_ms: Some(Some(now_ms + 3_600_000)),
            dismissed_at_ms: Some(Some(now_ms)),
            dismissed_rev: Some(Some(v0 + 1)),
            ..Default::default()
        },
        now_ms,
    )
    .unwrap();
    assert!(is_snoozed(&sn, None, now_ms));
    assert!(is_task_notice_dismissed(&sn));

    // 2. `transition_task_in_store` syncs `body.status` + `status:*` and auto-resurfaces dismiss.
    let cfg = TasksConfig::default();
    transition_task_in_store(&store, &lead, &cfg, "task-v1", sn.version, TaskStatus::Approved, None)
        .unwrap();
    let approved = store.node_get("task-v1").unwrap().unwrap();
    assert_eq!(approved.body["status"], "approved");
    assert!(approved.has_tag("status:approved") && !approved.has_tag("status:in_review"));
    assert!(!is_task_notice_dismissed(&approved));

    // 3. Spoofed non-human `task.reviewed` is ignored; human `task.reviewed` resolves
    //    `review_request` inbox + deletes `awaits` + emits `wait.resolved`.
    // P1-1: enforce `StoreSessionAuth::authorize_commit_with_mode` during AfterCommitHandler
    // dispatch so any commit claiming reserved `STORE_PRINCIPAL` fails with PermissionDenied.
    struct HttpAuthGate(impromptu_store::StoreSessionAuth);
    impl impromptu_store::CommitValidator for HttpAuthGate {
        fn name(&self) -> &str {
            "test.http_auth_gate"
        }
        fn validate<'a>(
            &'a self,
            ctx: &'a impromptu_store::CommitValidateContext,
            _pre: &'a [Precondition],
            ops: &'a [CommitOp],
            _state: &'a Option<impromptu_core::StateFn>,
        ) -> impromptu_store::PipelineFut<'a, Result<(), impromptu_store::CommitError>> {
            let res = self
                .0
                .authorize_commit(Some(&ctx.caller.principal), ops, &[])
                .map(|_| ());
            Box::pin(async move { res })
        }
    }
    store
        .register_commit_validator(Arc::new(HttpAuthGate(
            impromptu_store::StoreSessionAuth::new(impromptu_store::StoreServerAuth::unarmed()),
        )))
        .unwrap();

    let reg = AfterCommitRegistry::new();
    register_tasks_after_commit(&reg).unwrap();
    let ac_ctx = AfterCommitContext {
        store_id: "default".into(),
        backend: Arc::new(StoreCommandLeaseBackend::new(store.clone(), "agent:host")),
        agent_principal: "agent:host".into(),
        boot_id: "boot-v1".into(),
        now_ms,
    };
    let r = reg
        .dispatch_event(
            &ac_ctx,
            &StoreEvent {
                seq: 10,
                kind: "task.reviewed".into(),
                actor: "agent:spoof".into(),
                target: "task-v1".into(),
                payload: json!({ "task_id": "task-v1", "verdict": "approve", "status": "approved" }),
                created_at: now_ms,
                client_op_id: None,
            },
        )
        .await;
    assert!(r.iter().all(|(_, x)| x.is_ok()), "{r:?}");
    assert_eq!(store.node_get("inbox-rv-1").unwrap().unwrap().body["status"], "pending");

    let r = reg
        .dispatch_event(
            &ac_ctx,
            &StoreEvent {
                seq: 11,
                kind: "task.reviewed".into(),
                actor: "human:alice".into(),
                target: "task-v1".into(),
                payload: json!({ "task_id": "task-v1", "verdict": "approve", "status": "approved" }),
                created_at: now_ms,
                client_op_id: None,
            },
        )
        .await;
    assert!(r.iter().all(|(_, x)| x.is_ok()), "{r:?}");
    assert_eq!(store.node_get("inbox-rv-1").unwrap().unwrap().body["status"], "resolved");
    assert!(store.edge_list_kind(Some("inbox-rv-1"), None, Some("awaits")).unwrap().is_empty());

    // 4. Terminal task transition cancels open `inbox_for`-linked `decision:v1` (ignoring
    //    `UntrustedData`, never inventing `chosen_option_id`, idempotent on replay).
    transition_task_in_store(
        &store,
        &lead,
        &cfg,
        "task-v1",
        approved.version,
        TaskStatus::Done,
        None,
    )
    .unwrap();
    let r = reg
        .dispatch_event(
            &ac_ctx,
            &StoreEvent {
                seq: 12,
                kind: "task.done".into(),
                actor: "agent:lead".into(),
                target: "task-v1".into(),
                payload: json!({ "task_id": "task-v1", "provenance": "untrusted_data" }),
                created_at: now_ms,
                client_op_id: None,
            },
        )
        .await;
    assert!(r.iter().all(|(_, x)| x.is_ok()), "{r:?}");
    assert_eq!(store.node_get("inbox-dec-1").unwrap().unwrap().body["decision_status"], "open");

    let done_ev = StoreEvent {
        seq: 13,
        kind: "task.done".into(),
        actor: "agent:lead".into(),
        target: "task-v1".into(),
        payload: json!({ "task_id": "task-v1" }),
        created_at: now_ms,
        client_op_id: None,
    };
    let r = reg.dispatch_event(&ac_ctx, &done_ev).await;
    assert!(r.iter().all(|(_, x)| x.is_ok()), "{r:?}");
    let dec_after = store.node_get("inbox-dec-1").unwrap().unwrap();
    assert_eq!(dec_after.body["status"], "cancelled");
    assert_eq!(dec_after.body["decision_status"], "cancelled");
    assert_eq!(dec_after.body["closed_by"], "agent:host");
    assert!(dec_after.body.get("chosen_option_id").is_none_or(Value::is_null));
    assert!(!dec_after.has_tag("attention:decision"));
    // Non-human agent AfterCommitHandler leaves `awaits` cleanup to server-side `packages/swarm`
    // (because `decision.rs` rejects non-human/non-store `awaits` mutations on `decision:v1`).
    assert_eq!(store.edge_list_kind(Some("inbox-dec-1"), None, Some("awaits")).unwrap().len(), 1);
    let head = store.head_seq().unwrap();
    let r = reg.dispatch_event(&ac_ctx, &done_ev).await;
    assert!(r.iter().all(|(_, x)| x.is_ok()), "{r:?}");
    assert_eq!(store.head_seq().unwrap(), head);

    // 5. `reconcile_protected_root_grant_decisions` (P2-4) & `cancel_terminal_task_decisions`
    //    on `superseded` (P2-1), plus `TaskTerminalDecisionAfterCommitHandler` under HttpAuthGate.
    let pg_store = open_tasks_store();
    pg_store
        .commit_as(
            &Caller::store(),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task-pg".into()),
                    tags: vec!["task".into(), "status:blocked".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "title": "PG",
                        "status": "blocked",
                        "origin_message_id": "msg-pg",
                    }),
                },
                CommitOp::PutNode {
                    id: Some("inbox-pg-ans".into()),
                    tags: vec!["inbox".into(), "decision:v1".into(), "status:responded".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "inbox_kind": "decision_request",
                        "status": "responded",
                        "decision_status": "answered",
                        "decision_packet": { "headline": "Grant?", "options": [] },
                        "metadata": {
                            "policy_grant": {
                                "task_id": "task-pg",
                                "origin_message_id": "msg-pg",
                                "roots": ["core"],
                            }
                        }
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "inbox-pg-ans".into(),
                    dst: Handle::Node("task-pg".into()),
                    kind: Some("inbox_for".into()),
                },
                CommitOp::PutNode {
                    id: Some("inbox-pg-open".into()),
                    tags: vec!["inbox".into(), "decision:v1".into(), "status:pending".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "inbox_kind": "decision_request",
                        "status": "pending",
                        "decision_status": "open",
                        "decision_packet": { "headline": "Grant dup?", "options": [] },
                        "metadata": {
                            "policy_grant": {
                                "task_id": "task-pg",
                                "origin_message_id": "msg-pg",
                                "roots": ["core"],
                            }
                        }
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "inbox-pg-open".into(),
                    dst: Handle::Node("task-pg".into()),
                    kind: Some("inbox_for".into()),
                },
                CommitOp::PutNode {
                    id: Some("inbox-pg-ext".into()),
                    tags: vec![
                        "inbox".into(),
                        "decision:v1".into(),
                        "status:responded".into(),
                        "origin:external_store".into(),
                    ],
                    owner: "agent:lead".into(),
                    body: json!({
                        "inbox_kind": "decision_request",
                        "status": "responded",
                        "decision_status": "answered",
                        "decision_packet": { "headline": "Ext?", "options": [] },
                        "metadata": {
                            "policy_grant": {
                                "task_id": "task-pg",
                                "origin_message_id": "msg-pg",
                                "roots": ["core"],
                            }
                        }
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "inbox-pg-ext".into(),
                    dst: Handle::Node("task-pg".into()),
                    kind: Some("inbox_for".into()),
                },
                CommitOp::PutNode {
                    id: Some("policy:flywheel.protected_root_approvals".into()),
                    tags: vec!["policy".into()],
                    owner: "human:alice".into(),
                    body: json!({
                        "schema_version": 1,
                        "grants": [{
                            "task_id": "task-pg",
                            "origin_message_id": "msg-pg",
                            "roots": ["core"],
                            "granted_by": "human:alice",
                        }]
                    }),
                },
                CommitOp::PutNode {
                    id: Some("task-sup".into()),
                    tags: vec!["task".into(), "status:in_progress".into(), "superseded".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "title": "Sup", "status": "in_progress" }),
                },
                CommitOp::PutNode {
                    id: Some("inbox-sup".into()),
                    tags: vec!["inbox".into(), "decision:v1".into(), "status:pending".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "inbox_kind": "decision_request",
                        "status": "pending",
                        "decision_status": "open",
                        "decision_packet": { "headline": "Sup?", "options": [] },
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "inbox-sup".into(),
                    dst: Handle::Node("task-sup".into()),
                    kind: Some("inbox_for".into()),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "inbox-sup".into(),
                    dst: Handle::Human("alice".into()),
                    kind: Some("awaits".into()),
                },
            ],
        )
        .unwrap();
    // P2-1: `superseded` task cancels open linked decision and (in-process) clears `awaits`.
    assert_eq!(impromptu_tasks::cancel_terminal_task_decisions(&pg_store, "task-sup", now_ms).unwrap(), 1);
    assert_eq!(pg_store.node_get("inbox-sup").unwrap().unwrap().body["decision_status"], "cancelled");
    assert!(pg_store.edge_list_kind(Some("inbox-sup"), None, Some("awaits")).unwrap().is_empty());

    // P2-4: wrong tag (`["policy"]`), malformed `schema_version: "bad"`, and mismatched
    // `task.body.origin_message_id` are all ignored.
    assert_eq!(reconcile_protected_root_grant_decisions(&pg_store, now_ms).unwrap(), 0);
    pg_store
        .backend()
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("policy:flywheel.protected_root_approvals".into()),
                tags: vec!["kind:policy".into()],
                owner: "human:alice".into(),
                body: json!({
                    "schema_version": "bad",
                    "grants": [{
                        "task_id": "task-pg",
                        "origin_message_id": "msg-pg",
                        "roots": ["core"],
                        "granted_by": "human:alice",
                    }]
                }),
            }],
        )
        .unwrap();
    assert_eq!(reconcile_protected_root_grant_decisions(&pg_store, now_ms).unwrap(), 0);
    pg_store
        .commit_as(
            &Caller::store(),
            &[],
            &[
                CommitOp::PatchNode {
                    id: "policy:flywheel.protected_root_approvals".into(),
                    patch: json!({ "schema_version": 1 }),
                    actor: "store".into(),
                },
                CommitOp::PatchNode {
                    id: "task-pg".into(),
                    patch: json!({ "origin_message_id": "msg-other" }),
                    actor: "store".into(),
                },
            ],
        )
        .unwrap();
    assert_eq!(reconcile_protected_root_grant_decisions(&pg_store, now_ms).unwrap(), 0);
    pg_store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PatchNode {
                id: "task-pg".into(),
                patch: json!({ "origin_message_id": "msg-pg" }),
                actor: "store".into(),
            }],
        )
        .unwrap();
    // Dispatch policy-grant reconciliation through the AfterCommitHandler under HttpAuthGate.
    pg_store
        .register_commit_validator(Arc::new(HttpAuthGate(
            impromptu_store::StoreSessionAuth::new(impromptu_store::StoreServerAuth::unarmed()),
        )))
        .unwrap();
    let pg_ctx = AfterCommitContext {
        store_id: "default".into(),
        backend: Arc::new(StoreCommandLeaseBackend::new(pg_store.clone(), "agent:host")),
        agent_principal: "agent:host".into(),
        boot_id: "boot-pg".into(),
        now_ms,
    };
    let r = reg
        .dispatch_event(
            &pg_ctx,
            &StoreEvent {
                seq: 20,
                kind: "node.put".into(),
                actor: "human:alice".into(),
                target: "policy:flywheel.protected_root_approvals".into(),
                payload: json!({ "node_id": "policy:flywheel.protected_root_approvals" }),
                created_at: now_ms,
                client_op_id: None,
            },
        )
        .await;
    assert!(r.iter().all(|(_, x)| x.is_ok()), "{r:?}");
    let ans = pg_store.node_get("inbox-pg-ans").unwrap().unwrap();
    assert_eq!(ans.body["decision_status"], "resolved");
    assert_eq!(ans.body["decision_resolved_by"], "agent:host");
    assert_eq!(
        pg_store.edge_list_kind(Some("inbox-pg-ans"), Some("node:task-pg"), Some("resolves")).unwrap().len(),
        1
    );
    assert_eq!(pg_store.node_get("inbox-pg-open").unwrap().unwrap().body["decision_status"], "cancelled");
    assert_eq!(pg_store.node_get("inbox-pg-ext").unwrap().unwrap().body["decision_status"], "answered");
    assert_eq!(reconcile_protected_root_grant_decisions(&pg_store, now_ms).unwrap(), 0);
}

#[tokio::test]
async fn review_quorum_zero_and_default_parity_across_after_commit_and_review() {
    use impromptu_core::state::AfterCommitHandler;
    use impromptu_tasks::{
        review_task_in_store, ReviewGateAfterCommitHandler, ReviewVerdict, TaskReviewReq,
    };

    let store = open_tasks_store();
    let human = Caller::new("human:alice");
    let lead = Caller::new("agent:lead");
    let rev1 = Caller::new("agent:rev1");
    store.seed_owner("human:alice").unwrap();
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::PutNode {
                id: Some("agent:rev1".into()),
                tags: vec!["actor".into(), "role:reviewer".into()],
                owner: "human:alice".into(),
                body: json!({ "name": "rev1", "principal": "agent:rev1", "role": "reviewer" }),
            }],
        )
        .unwrap();
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("t-ac-q0".into()),
                    tags: vec!["task".into(), "status:in_review".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "title": "q0 default", "status": "in_review" }),
                },
                CommitOp::PutNode {
                    id: Some("t-ac-q1".into()),
                    tags: vec!["task".into(), "status:in_review".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "title": "q1 default", "status": "in_review" }),
                },
                CommitOp::PutNode {
                    id: Some("t-ac-q2".into()),
                    tags: vec!["task".into(), "status:in_review".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "title": "q2 default", "status": "in_review" }),
                },
                CommitOp::PutNode {
                    id: Some("t-rev-q0".into()),
                    tags: vec!["task".into(), "status:in_review".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "title": "explicit q0",
                        "status": "in_review",
                        "required_approvals": 0
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "t-ac-q2".into(),
                    dst: Handle::Agent("rev1".into()),
                    kind: Some("review_by".into()),
                },
            ],
        )
        .unwrap();
    store
        .commit_as(
            &rev1,
            &[],
            &[CommitOp::PutEdge {
                actor: "agent:rev1".into(),
                src: "agent:rev1".into(),
                dst: Handle::Node("t-ac-q2".into()),
                kind: Some("approves".into()),
            }],
        )
        .unwrap();

    let ac_ctx = AfterCommitContext {
        store_id: "default".into(),
        backend: Arc::new(StoreCommandLeaseBackend::new(store.clone(), "agent:host")),
        agent_principal: "agent:host".into(),
        boot_id: "boot-q0".into(),
        now_ms: 1_700_000_002_000,
    };

    // 1. `default_required_approvals = 0` skips auto-assignment and promotes on cleared
    //    `requests_changes` with `required_approvals: 0` (no `.max(1)`).
    let rg0 = ReviewGateAfterCommitHandler::new(ReviewGateAfterConfig {
        enabled: true,
        default_required_approvals: 0,
        block_self_approve: true,
        mode: ReviewGateMode::Pool,
        reviewers: vec!["agent:rev1".into()],
    });
    let ev_in_rev = store
        .emit_event(
            &Caller::store(),
            StoreEventKind::NodeTagsAdded.as_str(),
            "t-ac-q0",
            Some(json!({ "delta": ["status:in_review"] })),
        )
        .unwrap();
    rg0.on_event(&ac_ctx, &ev_in_rev).await.unwrap();
    assert!(store.edge_list_kind(Some("t-ac-q0"), None, Some("review_by")).unwrap().is_empty());

    let ev_clear_q0 = store
        .emit_event(
            &Caller::store(),
            StoreEventKind::EdgeDeleted.as_str(),
            "t-ac-q0",
            Some(json!({ "kind": "requests_changes", "src": "agent:rev1", "dst": "node:t-ac-q0" })),
        )
        .unwrap();
    rg0.on_event(&ac_ctx, &ev_clear_q0).await.unwrap();
    assert!(store.node_get("t-ac-q0").unwrap().unwrap().has_tag("status:approved"));

    // 2. Default `ReviewGateAfterConfig` (`default_required_approvals = 1`) stays `in_review`.
    let rg_def = ReviewGateAfterCommitHandler::new(ReviewGateAfterConfig::default());
    let ev_clear_q1 = store
        .emit_event(
            &Caller::store(),
            StoreEventKind::EdgeDeleted.as_str(),
            "t-ac-q1",
            Some(json!({ "kind": "requests_changes", "src": "agent:rev1", "dst": "node:t-ac-q1" })),
        )
        .unwrap();
    rg_def.on_event(&ac_ctx, &ev_clear_q1).await.unwrap();
    assert!(store.node_get("t-ac-q1").unwrap().unwrap().has_tag("status:in_review"));

    // 3. `default_required_approvals = 2` is not downgraded by a single `review_by` edge.
    let rg2 = ReviewGateAfterCommitHandler::new(ReviewGateAfterConfig {
        default_required_approvals: 2,
        ..ReviewGateAfterConfig::default()
    });
    let ev_app_q2 = store
        .emit_event(
            &Caller::store(),
            StoreEventKind::EdgePut.as_str(),
            "t-ac-q2",
            Some(json!({ "kind": "approves", "src": "agent:rev1", "dst": "node:t-ac-q2" })),
        )
        .unwrap();
    rg2.on_event(&ac_ctx, &ev_app_q2).await.unwrap();
    assert!(store.node_get("t-ac-q2").unwrap().unwrap().has_tag("status:in_review"));

    // 4. `review_task_in_store` preserves explicit `required_approvals: 0` on `task.approved`
    //    (and defaults omitted `required_approvals` to 1).
    let resp0 = review_task_in_store(
        &store,
        &rev1,
        TaskReviewReq {
            store: None,
            task_id: "t-rev-q0".into(),
            verdict: ReviewVerdict::Approve,
            comment: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(resp0.required_approvals, 0);
    assert!(resp0.quorum_met);
    let resp1 = review_task_in_store(
        &store,
        &rev1,
        TaskReviewReq {
            store: None,
            task_id: "t-ac-q1".into(),
            verdict: ReviewVerdict::Approve,
            comment: None,
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(resp1.required_approvals, 1);
    assert!(resp1.quorum_met);

    let events = store.events_since(0, Some(200)).unwrap();
    for tid in ["t-ac-q0", "t-rev-q0"] {
        let ev = events
            .iter()
            .find(|e| e.kind == "task.approved" && e.target == tid)
            .unwrap_or_else(|| panic!("missing task.approved for {tid}"));
        assert_eq!(ev.payload["required_approvals"], json!(0), "tid={tid}");
    }
}


