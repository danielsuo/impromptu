use impromptu_core::state::{
    AgentCommandSpec, CommandHandlerRegistry, DefaultCommandHandlerRegistry, OneWayApproval,
    E_APPROVAL_REQUIRED, E_HANDLER_FAILED,
};
use impromptu_store::{
    register_agent_command_graph_schema, CommandExecutor, CommandExecutorConfig,
    CommandProcessOutcome, StoreCommandLeaseBackend,
};
use impromptu_flywheel::{
    register_flywheel_command_handlers, register_flywheel_graph_schemas, FlywheelCommandRuntime,
    FlywheelConfig, HealthGateMode, HealthSuiteConfig, HealthSuiteKind, OP_FLYWHEEL_CONTROL,
    OP_FLYWHEEL_HEALTH_RUN, OP_FLYWHEEL_STATUS,
};
use impromptu_store::{
    in_memory_store, sha256_hex_json, Caller, ColSpec, ColType, CommitMeta, CommitOp, Handle,
    NodeKind, NodeSchema, Precondition, ProtectedWrites, SqlVal, Store, TableSpec,
    DEFAULT_HUMAN_PRINCIPAL,
};
use impromptu_core::tool::DoorClass;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

const ALICE: &str = "human:alice";
const MALLORY: &str = "human:mallory";
const PEER_AGENT: &str = "agent:peer-bot";

fn setup_store() -> Store {
    let store = in_memory_store();
    store
        .install_hook_plugin(&ProtectedWrites::default())
        .expect("install ProtectedWrites");
    store
        .register_graph_schemas(register_agent_command_graph_schema)
        .expect("register agent schemas");
    store.register_graph_schemas(register_flywheel_graph_schemas).expect("register flywheel schemas");
    for extra in ["approval", "task", "kind:policy", "state"] {
        if store.graph_schema_registry().node_schema(extra).is_none() {
            store
                .register_node_schema(NodeSchema::new(NodeKind::new(extra).unwrap()))
                .expect("register extra schema");
        }
    }
    store
        .set_enforce_registered_schemas(true)
        .expect("enable strict schemas");
    store
}

fn ensure_store_members_table(store: &Store) {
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
}

fn put_store_member(store: &Store, principal: &str, role: &str, status: &str) {
    ensure_store_members_table(store);
    store
        .backend()
        .commit_with_meta(
            "store",
            &[],
            &[CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text(principal.into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text(principal.into())),
                    ("role".into(), SqlVal::Text(role.into())),
                    ("status".into(), SqlVal::Text(status.into())),
                ]),
                actor: "store".into(),
                silent: false,
            }],
            &CommitMeta::default(),
        )
        .expect("seed store_members row");
}

fn enable_multi_user_owner(store: &Store, owner: &str) {
    put_store_member(store, owner, "owner", "active");
}

fn put_actor_node(store: &Store, principal: &str, tags: &[&str]) {
    store
        .backend()
        .commit_with_meta(
            "store",
            &[],
            &[CommitOp::PutNode {
                id: Some(principal.into()),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
                owner: "store".into(),
                body: json!({}),
            }],
            &CommitMeta::default(),
        )
        .expect("seed actor node");
}

fn smoke_health_config() -> FlywheelConfig {
    let mut cfg = FlywheelConfig::default();
    cfg.health.enabled = true;
    cfg.health.suites.push(HealthSuiteConfig {
        id: "smoke-health".into(),
        label: Some("Smoke Health".into()),
        description: None,
        kind: HealthSuiteKind::Static,
        gate: HealthGateMode::Advisory,
        enabled: true,
        check_cmd: vec![
            "/bin/sh".into(),
            "-c".into(),
            r#"printf '{"schema_version":1,"suite_id":"smoke-health","kind":"static","status":"pass","metrics":[{"id":"lint_errors","label":"Lint Errors","value":0,"unit":"count","direction":"down"}],"violations":[]}'"#.into(),
        ],
        working_dir: None,
        ratchet_file: None,
        report_suite_id: None,
        schedule_cron: None,
        trigger_paths: Vec::new(),
        timeout_secs: Some(15),
    });
    cfg
}

fn make_executor_for(
    store: Store,
    cfg: FlywheelConfig,
    agent_name: &str,
    boot_id: &str,
) -> CommandExecutor {
    let agent_principal = format!("agent:{agent_name}");
    let mut reg = DefaultCommandHandlerRegistry::new();
    let runtime = Arc::new(FlywheelCommandRuntime::new(cfg));
    register_flywheel_command_handlers(&mut reg, runtime).expect("register flywheel handlers");
    let reg: Arc<dyn CommandHandlerRegistry> = Arc::new(reg);
    let backend = Arc::new(StoreCommandLeaseBackend::new(store, &agent_principal));
    CommandExecutor::new(
        CommandExecutorConfig::new(
            "primary",
            agent_name,
            agent_principal,
            Some("worker".into()),
            boot_id,
        ),
        backend,
        reg,
    )
}

fn make_executor(store: Store, cfg: FlywheelConfig) -> CommandExecutor {
    make_executor_for(store, cfg, "worker-fw", "boot-fw-1")
}

fn commit_cmd_spec(store: &Store, caller: &str, spec: AgentCommandSpec) {
    let cmd_id = spec.id.clone();
    let ops = spec.to_commit_ops(caller).expect("build command ops");
    store
        .backend()
        .commit_with_meta(
            caller,
            &[Precondition::NodeVersion {
                id: cmd_id,
                expected: 0,
            }],
            &ops,
            &CommitMeta::default(),
        )
        .expect("commit command");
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
    let mut spec = AgentCommandSpec::new(cmd_id, Handle::Agent("worker-fw".into()), op, door);
    spec.params = params;
    spec.approval = approval;
    commit_cmd_spec(store, caller, spec);
}

fn commit_approval_node(
    store: &Store,
    actor: &str,
    approval_id: &str,
    cmd_id: &str,
    op: &str,
    params_sha256: Option<String>,
) {
    let mut body = json!({
        "command_id": cmd_id,
        "op": op,
        "verdict": "approve",
        "expires_at_ms": store.now_ms() + 60_000,
    });
    if let Some(sha) = params_sha256 {
        body.as_object_mut()
            .unwrap()
            .insert("params_sha256".into(), Value::String(sha));
    }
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
                body,
            }],
            &CommitMeta::default(),
        )
        .expect("commit approval node");
}

#[tokio::test]
async fn flywheel_status_and_health_run_execute_and_reject_peer_agents() {
    let store = setup_store();
    enable_multi_user_owner(&store, ALICE);

    let exec = make_executor(store.clone(), smoke_health_config());
    let stop = CancellationToken::new();

    // 1. Peer agent cannot invoke flywheel.status.
    commit_cmd(
        &store,
        PEER_AGENT,
        "cmd:fw-status-peer",
        OP_FLYWHEEL_STATUS,
        DoorClass::Read,
        json!({}),
        None,
    );
    let peer_status = exec
        .process_command("cmd:fw-status-peer", &stop)
        .await
        .expect("process peer status");
    assert!(matches!(
        peer_status,
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    // 2. Non-owner human cannot invoke flywheel.status in multi_user.
    commit_cmd(
        &store,
        MALLORY,
        "cmd:fw-status-mallory",
        OP_FLYWHEEL_STATUS,
        DoorClass::Read,
        json!({}),
        None,
    );
    let mallory_status = exec
        .process_command("cmd:fw-status-mallory", &stop)
        .await
        .expect("process mallory status");
    assert!(matches!(
        mallory_status,
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    // 3. Peer agent cannot invoke flywheel.health.run.
    commit_cmd(
        &store,
        PEER_AGENT,
        "cmd:fw-health-peer",
        OP_FLYWHEEL_HEALTH_RUN,
        DoorClass::TwoWay,
        json!({ "suite_id": "smoke-health", "force": true }),
        None,
    );
    let peer_health = exec
        .process_command("cmd:fw-health-peer", &stop)
        .await
        .expect("process peer health");
    assert!(matches!(
        peer_health,
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    // 4. Active Store Owner runs flywheel.health.run and persists snapshot.
    commit_cmd(
        &store,
        ALICE,
        "cmd:fw-health-alice",
        OP_FLYWHEEL_HEALTH_RUN,
        DoorClass::TwoWay,
        json!({ "suite_id": "smoke-health", "force": true }),
        None,
    );
    let alice_health = exec
        .process_command("cmd:fw-health-alice", &stop)
        .await
        .expect("process alice health");
    assert!(matches!(alice_health, CommandProcessOutcome::Executed { .. }));
    let health_res = &store.node_get("cmd:fw-health-alice").unwrap().unwrap().body["result"];
    assert_eq!(health_res["ok"], json!(true));
    assert_eq!(health_res["suites_run"], json!(1));
    assert_eq!(health_res["failures"], json!(0));
    assert!(store
        .node_get("flywheel_health_snapshot:smoke-health")
        .unwrap()
        .is_some());

    // 5. Active Store Owner queries flywheel.status and observes the persisted suite snapshot.
    commit_cmd(
        &store,
        ALICE,
        "cmd:fw-status-alice",
        OP_FLYWHEEL_STATUS,
        DoorClass::Read,
        json!({}),
        None,
    );
    let alice_status = exec
        .process_command("cmd:fw-status-alice", &stop)
        .await
        .expect("process alice status");
    assert!(matches!(alice_status, CommandProcessOutcome::Executed { .. }));
    let status_res = &store.node_get("cmd:fw-status-alice").unwrap().unwrap().body["result"];
    assert_eq!(status_res["ok"], json!(true));
    assert_eq!(status_res["dispatch_pause"]["paused"], json!(false));
    assert_eq!(status_res["health"]["suites"][0]["suite_id"], json!("smoke-health"));
    assert_eq!(status_res["health"]["suites"][0]["last_status"], json!("pass"));
}

#[tokio::test]
async fn flywheel_control_executes_dispatch_train_unpark_and_enforces_one_way_pinning() {
    let store = setup_store();
    enable_multi_user_owner(&store, ALICE);
    let exec = make_executor(store.clone(), FlywheelConfig::default());
    let stop = CancellationToken::new();

    // Seed a canary-parked task and a manual-parked task.
    store
        .commit_as(
            &Caller::new("agent:lead"),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task-canary".into()),
                    tags: vec!["task".into(), "status:blocked".into(), "parked".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "title": "Canary parked task",
                        "status": "blocked",
                        "parked": true,
                        "parked_stage": "canary",
                        "canary_failures": 2,
                    }),
                },
                CommitOp::PutNode {
                    id: Some("task-manual".into()),
                    tags: vec![
                        "task".into(),
                        "status:blocked".into(),
                        "parked".into(),
                        "circuit-open".into(),
                    ],
                    owner: "agent:lead".into(),
                    body: json!({
                        "title": "Manual parked task",
                        "status": "blocked",
                        "parked": true,
                        "circuit_open": true,
                    }),
                },
            ],
        )
        .expect("seed tasks");

    // 1. Peer agent rejected on flywheel.control (TwoWay).
    commit_cmd(
        &store,
        PEER_AGENT,
        "cmd:fw-ctrl-peer",
        OP_FLYWHEEL_CONTROL,
        DoorClass::TwoWay,
        json!({ "action": "pause_dispatch", "reason": "peer attempt" }),
        None,
    );
    let peer_ctrl = exec
        .process_command("cmd:fw-ctrl-peer", &stop)
        .await
        .expect("process peer ctrl");
    assert!(matches!(
        peer_ctrl,
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    // 2. Human owner pauses and resumes dispatch, pauses and resumes train, and unparks task.
    commit_cmd(
        &store,
        ALICE,
        "cmd:fw-pause-dispatch",
        OP_FLYWHEEL_CONTROL,
        DoorClass::TwoWay,
        json!({ "action": "pause_dispatch", "reason": "maintenance window" }),
        None,
    );
    assert!(matches!(
        exec.process_command("cmd:fw-pause-dispatch", &stop)
            .await
            .unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    assert_eq!(
        store
            .node_get("policy:swarm.task_dispatch.pause")
            .unwrap()
            .unwrap()
            .body["paused"],
        json!(true)
    );

    commit_cmd(
        &store,
        ALICE,
        "cmd:fw-pause-train",
        OP_FLYWHEEL_CONTROL,
        DoorClass::TwoWay,
        json!({ "action": "pause_train", "lane": "both", "reason": "hold train" }),
        None,
    );
    assert!(matches!(
        exec.process_command("cmd:fw-pause-train", &stop)
            .await
            .unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    let pause_train_res = &store.node_get("cmd:fw-pause-train").unwrap().unwrap().body["result"];
    assert_eq!(pause_train_res["detail"]["submit_lane"]["paused"], json!(true));
    assert_eq!(pause_train_res["detail"]["promote_lane"]["paused"], json!(true));
    assert_eq!(
        pause_train_res["detail"]["submit_lane"]["state_id"],
        json!("state:store:flywheel.merge_train.state")
    );
    assert_eq!(
        pause_train_res["detail"]["promote_lane"]["state_id"],
        json!("state:store:flywheel.promote_train.state")
    );
    assert!(store
        .node_get("state:human:owner:flywheel.merge_train.state")
        .unwrap()
        .is_none());
    assert!(store
        .node_get("state:human:owner:flywheel.promote_train.state")
        .unwrap()
        .is_none());

    commit_cmd(
        &store,
        ALICE,
        "cmd:fw-resume-train",
        OP_FLYWHEEL_CONTROL,
        DoorClass::TwoWay,
        json!({ "action": "resume_train", "lane": "both" }),
        None,
    );
    assert!(matches!(
        exec.process_command("cmd:fw-resume-train", &stop)
            .await
            .unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));

    commit_cmd(
        &store,
        ALICE,
        "cmd:fw-unpark-one",
        OP_FLYWHEEL_CONTROL,
        DoorClass::TwoWay,
        json!({ "action": "unpark_task", "task_id": "task-manual", "reason": "fixed" }),
        None,
    );
    assert!(matches!(
        exec.process_command("cmd:fw-unpark-one", &stop)
            .await
            .unwrap(),
        CommandProcessOutcome::Executed { .. }
    ));
    let unparked = store.node_get("task-manual").unwrap().unwrap();
    assert!(unparked.has_tag("status:todo"));
    assert!(!unparked.has_tag("parked"));

    // 3. `reset_breaker` rejects TwoWay bypass.
    let reset_params = json!({
        "action": "reset_breaker",
        "reason": "circuit recovered",
        "unpark_canary_tasks": true,
    });
    commit_cmd(
        &store,
        ALICE,
        "cmd:fw-reset-twoway",
        OP_FLYWHEEL_CONTROL,
        DoorClass::TwoWay,
        reset_params.clone(),
        None,
    );
    let tw_res = exec
        .process_command("cmd:fw-reset-twoway", &stop)
        .await
        .expect("process twoway reset");
    assert!(matches!(
        tw_res,
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    // 4. `reset_breaker` with OneWay and no approval fails closed.
    commit_cmd(
        &store,
        PEER_AGENT,
        "cmd:fw-reset-noappr",
        OP_FLYWHEEL_CONTROL,
        DoorClass::OneWay,
        reset_params.clone(),
        None,
    );
    let no_appr_res = exec
        .process_command("cmd:fw-reset-noappr", &stop)
        .await
        .expect("process noappr");
    assert!(matches!(
        no_appr_res,
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    // 5. `reset_breaker` with wrong `op` pin on approval node fails closed.
    let good_sha = sha256_hex_json(&reset_params);
    commit_approval_node(
        &store,
        ALICE,
        "approval:cmd:fw-reset-badop",
        "cmd:fw-reset-badop",
        "tasks.pipeline.control",
        Some(good_sha.clone()),
    );
    commit_cmd(
        &store,
        PEER_AGENT,
        "cmd:fw-reset-badop",
        OP_FLYWHEEL_CONTROL,
        DoorClass::OneWay,
        reset_params.clone(),
        Some(OneWayApproval {
            approval_ref: "approval:cmd:fw-reset-badop".into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(store.now_ms()),
        }),
    );
    let bad_op_res = exec
        .process_command("cmd:fw-reset-badop", &stop)
        .await
        .expect("process badop");
    assert!(matches!(
        bad_op_res,
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    // 6. `reset_breaker` with wrong `params_sha256` pin fails closed.
    commit_approval_node(
        &store,
        ALICE,
        "approval:cmd:fw-reset-badsha",
        "cmd:fw-reset-badsha",
        OP_FLYWHEEL_CONTROL,
        Some("0000000000000000000000000000000000000000000000000000000000000000".into()),
    );
    commit_cmd(
        &store,
        PEER_AGENT,
        "cmd:fw-reset-badsha",
        OP_FLYWHEEL_CONTROL,
        DoorClass::OneWay,
        reset_params.clone(),
        Some(OneWayApproval {
            approval_ref: "approval:cmd:fw-reset-badsha".into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(store.now_ms()),
        }),
    );
    let bad_sha_res = exec
        .process_command("cmd:fw-reset-badsha", &stop)
        .await
        .expect("process badsha");
    assert!(matches!(
        bad_sha_res,
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    // 7. `reset_breaker` missing `params_sha256` on approval node fails closed.
    commit_approval_node(
        &store,
        ALICE,
        "approval:cmd:fw-reset-nosha",
        "cmd:fw-reset-nosha",
        OP_FLYWHEEL_CONTROL,
        None,
    );
    commit_cmd(
        &store,
        PEER_AGENT,
        "cmd:fw-reset-nosha",
        OP_FLYWHEEL_CONTROL,
        DoorClass::OneWay,
        reset_params.clone(),
        Some(OneWayApproval {
            approval_ref: "approval:cmd:fw-reset-nosha".into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(store.now_ms()),
        }),
    );
    let no_sha_res = exec
        .process_command("cmd:fw-reset-nosha", &stop)
        .await
        .expect("process nosha");
    assert!(matches!(
        no_sha_res,
        CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED
    ));

    // 8. Valid `approval:*`-backed `reset_breaker` SUCCEEDS under post-claim CommandExecutor!
    commit_approval_node(
        &store,
        ALICE,
        "approval:cmd:fw-reset-appr-ok",
        "cmd:fw-reset-appr-ok",
        OP_FLYWHEEL_CONTROL,
        Some(good_sha),
    );
    commit_cmd(
        &store,
        PEER_AGENT,
        "cmd:fw-reset-appr-ok",
        OP_FLYWHEEL_CONTROL,
        DoorClass::OneWay,
        reset_params.clone(),
        Some(OneWayApproval {
            approval_ref: "approval:cmd:fw-reset-appr-ok".into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(store.now_ms()),
        }),
    );
    let appr_ok_res = exec
        .process_command("cmd:fw-reset-appr-ok", &stop)
        .await
        .expect("process appr ok");
    assert!(
        matches!(appr_ok_res, CommandProcessOutcome::Executed { .. }),
        "expected Executed, got {appr_ok_res:?}"
    );
    let out = &store.node_get("cmd:fw-reset-appr-ok").unwrap().unwrap().body["result"];
    assert_eq!(out["ok"], json!(true));
    assert_eq!(out["action"], json!("reset_breaker"));
    assert_eq!(out["detail"]["reset_circuit"], json!(true));
    assert_eq!(out["detail"]["paused"], json!(false));
    assert_eq!(out["detail"]["unparked_canary_task_ids"], json!(["task-canary"]));
    assert!(store.node_get("task-canary").unwrap().unwrap().has_tag("status:todo"));

    // 9. Valid inline human-owned `reset_breaker` ALSO SUCCEEDS under post-claim CommandExecutor!
    let inline_params = json!({
        "action": "reset_breaker",
        "reason": "inline owner reset",
        "unpark_canary_tasks": false,
    });
    commit_cmd(
        &store,
        ALICE,
        "cmd:fw-reset-inline-ok",
        OP_FLYWHEEL_CONTROL,
        DoorClass::OneWay,
        inline_params,
        Some(OneWayApproval {
            approval_ref: "inline:human:alice".into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(store.now_ms()),
        }),
    );
    let inline_ok_res = exec
        .process_command("cmd:fw-reset-inline-ok", &stop)
        .await
        .expect("process inline ok");
    assert!(
        matches!(inline_ok_res, CommandProcessOutcome::Executed { .. }),
        "expected Executed, got {inline_ok_res:?}"
    );
    let inline_out = &store.node_get("cmd:fw-reset-inline-ok").unwrap().unwrap().body["result"];
    assert_eq!(inline_out["ok"], json!(true));
    assert_eq!(inline_out["receipt"]["door"], json!("one_way"));
    assert_eq!(inline_out["receipt"]["actor"], json!(ALICE));
}

#[tokio::test]
async fn flywheel_handlers_fail_closed_when_store_members_table_is_read_restricted() {
    use impromptu_store::backend::store_members_is_populated;
    use impromptu_store::{
        CommitError, CommitResult, OpCompletion, OpReserveResult, OpStatusRecord, StoreBackend,
        StoreRead, StoreReadResult, StoreSubscription, TableSchema,
    };

    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ReadRestrictedStoreBackend {
        inner: Arc<dyn StoreBackend>,
        deny_table_query: bool,
        human_state_reads: Arc<AtomicUsize>,
    }

    impl ReadRestrictedStoreBackend {
        fn denies(&self, table: &str, req: &StoreRead) -> bool {
            if !table.eq_ignore_ascii_case("store_members") {
                return false;
            }
            match req {
                StoreRead::TableGet { .. } => true,
                StoreRead::TableQuery { .. } => self.deny_table_query,
                _ => false,
            }
        }
    }

    impl StoreBackend for ReadRestrictedStoreBackend {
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
            self.inner.commit_with_meta(caller, preconditions, ops, meta)
        }

        fn lookup_commit_dedupe(
            &self,
            caller: &str,
            client_op_id: &str,
            request_hash: &str,
        ) -> Result<Option<CommitResult>, CommitError> {
            self.inner.lookup_commit_dedupe(caller, client_op_id, request_hash)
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
            if let StoreRead::Node { id } = &req {
                if id.starts_with("state:human:") {
                    self.human_state_reads.fetch_add(1, Ordering::SeqCst);
                }
            }
            if let StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } = &req {
                if self.denies(table, &req) {
                    return Err("E_PERMISSION_DENIED: permission denied".into());
                }
            }
            self.inner.read(req)
        }

        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            if self.denies(&spec.name, &req) {
                return Err("E_PERMISSION_DENIED: permission denied".into());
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

    fn cmd_spec(
        cmd_id: &str,
        target_agent: &str,
        op: &str,
        door: DoorClass,
        params: Value,
    ) -> AgentCommandSpec {
        let mut spec = AgentCommandSpec::new(cmd_id, Handle::Agent(target_agent.into()), op, door);
        spec.params = params;
        spec
    }

    fn error_message(store: &Store, cmd_id: &str) -> String {
        store
            .node_get(cmd_id)
            .expect("read command node")
            .expect("command node exists")
            .body
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    }

    fn check_approval_required(
        store: &Store,
        cmd_id: &str,
        outcome: &CommandProcessOutcome,
        expected_substrings: &[&str],
    ) -> Option<String> {
        let msg = error_message(store, cmd_id);
        if !matches!(
            outcome,
            CommandProcessOutcome::Failed { code, .. } if code == E_APPROVAL_REQUIRED
        ) {
            return Some(format!(
                "{cmd_id}: expected {E_APPROVAL_REQUIRED}, got {outcome:?} (error='{msg}')"
            ));
        }
        for needle in expected_substrings {
            if !msg.contains(needle) {
                return Some(format!("{cmd_id}: expected error containing '{needle}', got '{msg}'"));
            }
        }
        None
    }

    const BOB: &str = "human:bob";
    const CAROL: &str = "human:carol";
    const ALICE_WORKER_NAME: &str = "alice--worker-1";
    const ALICE_WORKER: &str = "agent:alice--worker-1";
    const BOB_WORKER_NAME: &str = "bob--worker-1";

    let stop = CancellationToken::new();
    let backing = setup_store();
    backing
        .commit_as(
            &Caller::new(DEFAULT_HUMAN_PRINCIPAL),
            &[],
            &[CommitOp::PutNode {
                id: Some("state:human:owner:swarm.task_dispatch.pause".into()),
                tags: vec!["state".into()],
                owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                body: json!({ "paused": true, "reason": "legacy-owner-pause" }),
            }],
        )
        .expect("seed legacy owner pause");
    enable_multi_user_owner(&backing, ALICE);
    backing
        .commit_as(
            &Caller::new("agent:lead"),
            &[],
            &[CommitOp::PutNode {
                id: Some("task-canary-restricted".into()),
                tags: vec!["task".into(), "status:blocked".into(), "parked".into()],
                owner: "agent:lead".into(),
                body: json!({
                    "title": "Canary parked task",
                    "status": "blocked",
                    "parked": true,
                    "parked_stage": "canary",
                    "canary_failures": 2,
                }),
            }],
        )
        .expect("seed canary task");

    // Use unhooked handles (matching remote RPC/HTTP clients) so local `StoreHooks` does not mask
    // handler-level authorization bypasses when committing to the backing store.
    let restricted_human_reads = Arc::new(AtomicUsize::new(0));
    let get_restricted_human_reads = Arc::new(AtomicUsize::new(0));
    let restricted_store = Store::from_backend_unhooked(Arc::new(ReadRestrictedStoreBackend {
        inner: Arc::clone(backing.backend()),
        deny_table_query: true,
        human_state_reads: Arc::clone(&restricted_human_reads),
    }));
    let get_only_restricted_store =
        Store::from_backend_unhooked(Arc::new(ReadRestrictedStoreBackend {
            inner: Arc::clone(backing.backend()),
            deny_table_query: false,
            human_state_reads: Arc::clone(&get_restricted_human_reads),
        }));

    let bob_restricted = make_executor_for(
        restricted_store.clone(),
        smoke_health_config(),
        BOB_WORKER_NAME,
        "boot-bob-restricted",
    );
    let alice_restricted = make_executor_for(
        restricted_store.clone(),
        smoke_health_config(),
        ALICE_WORKER_NAME,
        "boot-alice-restricted",
    );
    let fw_restricted = make_executor_for(
        restricted_store,
        smoke_health_config(),
        "worker-fw",
        "boot-fw-restricted",
    );
    let alice_get_restricted = make_executor_for(
        get_only_restricted_store,
        smoke_health_config(),
        ALICE_WORKER_NAME,
        "boot-alice-get-restricted",
    );

    let mut failures = Vec::new();

    // 1. Unreadable `store_members` (E_PERMISSION_DENIED) rejects own-controller reads for both
    //    non-owner `human:bob` and `human:alice`, plus `human:bob` mutations, even when
    //    `store:meta` is unset.
    for (exec, caller, spec) in [
        (
            &bob_restricted,
            BOB,
            cmd_spec("cmd:bob-status-own", BOB_WORKER_NAME, OP_FLYWHEEL_STATUS, DoorClass::Read, json!({})),
        ),
        (
            &alice_restricted,
            ALICE,
            cmd_spec("cmd:alice-status-own", ALICE_WORKER_NAME, OP_FLYWHEEL_STATUS, DoorClass::Read, json!({})),
        ),
        (
            &bob_restricted,
            BOB,
            cmd_spec(
                "cmd:bob-ctrl-escalate",
                BOB_WORKER_NAME,
                OP_FLYWHEEL_CONTROL,
                DoorClass::TwoWay,
                json!({ "action": "pause_dispatch", "reason": "non-owner hijack" }),
            ),
        ),
        (
            &bob_restricted,
            BOB,
            cmd_spec(
                "cmd:bob-health-escalate",
                BOB_WORKER_NAME,
                OP_FLYWHEEL_HEALTH_RUN,
                DoorClass::TwoWay,
                json!({ "suite_id": "smoke-health", "force": true }),
            ),
        ),
    ] {
        let cmd_id = spec.id.clone();
        commit_cmd_spec(&backing, caller, spec);
        let out = exec.process_command(&cmd_id, &stop).await.expect("process restricted cmd");
        if let Some(err) = check_approval_required(
            &backing,
            &cmd_id,
            &out,
            &["tenancy lookup failed", "E_PERMISSION_DENIED"],
        ) {
            failures.push(err);
        }
    }

    // 3a. Readable `store_members`: active Owner `human:alice` succeeds on `agent:alice--worker-1`,
    //     non-owner `human:bob` and `human:owner` are rejected, and self-invoked `agent` stays
    //     allowed (while peer agents stay rejected).
    let alice_readable = make_executor_for(
        backing.clone(),
        smoke_health_config(),
        ALICE_WORKER_NAME,
        "boot-alice-readable",
    );
    let bob_readable = make_executor_for(
        backing.clone(),
        smoke_health_config(),
        BOB_WORKER_NAME,
        "boot-bob-readable",
    );
    for (exec, caller, cmd_id) in [
        (&alice_readable, ALICE, "cmd:readable-alice-status"),
        (&alice_readable, ALICE_WORKER, "cmd:readable-self-status"),
        (&alice_get_restricted, ALICE_WORKER, "cmd:get-restricted-self-status"),
    ] {
        commit_cmd_spec(
            &backing,
            caller,
            cmd_spec(cmd_id, ALICE_WORKER_NAME, OP_FLYWHEEL_STATUS, DoorClass::Read, json!({})),
        );
        let out = exec.process_command(cmd_id, &stop).await.expect("process allowed status");
        assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{cmd_id}: {out:?}");
        let res = &backing.node_get(cmd_id).unwrap().unwrap().body["result"];
        assert_eq!(res["ok"], json!(true));
        assert_eq!(
            res["merge_train"]["state_id"],
            json!("state:store:flywheel.merge_train.state"),
            "{cmd_id}"
        );
        assert_eq!(
            res["promote_train"]["state_id"],
            json!("state:store:flywheel.promote_train.state"),
            "{cmd_id}"
        );
        assert_eq!(res["dispatch_pause"]["paused"], json!(false), "{cmd_id}");
    }
    // With `store:meta` unset and `store_members` `TableQuery` denied, self-invoked status passes
    // caller auth and fails closed in the handler with `E_HANDLER_FAILED` (never
    // `E_APPROVAL_REQUIRED` and never reading `state:human:owner:*`).
    commit_cmd_spec(
        &backing,
        ALICE_WORKER,
        cmd_spec(
            "cmd:restricted-self-status",
            ALICE_WORKER_NAME,
            OP_FLYWHEEL_STATUS,
            DoorClass::Read,
            json!({}),
        ),
    );
    let restricted_self_out = alice_restricted
        .process_command("cmd:restricted-self-status", &stop)
        .await
        .expect("process restricted self status");
    assert!(
        matches!(
            &restricted_self_out,
            CommandProcessOutcome::Failed { code, .. } if code == E_HANDLER_FAILED
        ),
        "cmd:restricted-self-status: expected {E_HANDLER_FAILED}, got {restricted_self_out:?}"
    );
    let restricted_self_msg = error_message(&backing, "cmd:restricted-self-status");
    assert!(
        restricted_self_msg.contains("E_PERMISSION_DENIED"),
        "cmd:restricted-self-status: {restricted_self_msg}"
    );
    assert_eq!(restricted_human_reads.load(Ordering::SeqCst), 0);
    assert_eq!(get_restricted_human_reads.load(Ordering::SeqCst), 0);
    for (exec, caller, target, cmd_id, needle) in [
        (&bob_readable, BOB, BOB_WORKER_NAME, "cmd:readable-bob-own-status", "not an active Store Owner"),
        (&alice_readable, BOB, ALICE_WORKER_NAME, "cmd:readable-bob-alice-status", "not an active Store Owner"),
        (&alice_readable, DEFAULT_HUMAN_PRINCIPAL, ALICE_WORKER_NAME, "cmd:readable-default-owner", DEFAULT_HUMAN_PRINCIPAL),
        (&alice_readable, PEER_AGENT, ALICE_WORKER_NAME, "cmd:readable-peer-status", "peer agent"),
    ] {
        commit_cmd_spec(
            &backing,
            caller,
            cmd_spec(cmd_id, target, OP_FLYWHEEL_STATUS, DoorClass::Read, json!({})),
        );
        let out = exec.process_command(cmd_id, &stop).await.expect("process denied status");
        if let Some(err) = check_approval_required(&backing, cmd_id, &out, &[needle]) {
            failures.push(err);
        }
    }

    // 2. Unreadable `store_members` rejects a stale `role:owner` actor-node tag when `human:alice`
    //    is demoted or revoked in `store_members` across `flywheel.status`, `flywheel.control`,
    //    `flywheel.health.run`, and `OneWay` approval (pinned `approval:*` node and inline), and
    //    also propagates `TableGet`-only `resolve_store_members_caller_auth` E_PERMISSION_DENIED.
    put_store_member(&backing, CAROL, "owner", "active");
    put_actor_node(&backing, ALICE, &["actor", "role:owner"]);
    let reset_params = json!({
        "action": "reset_breaker",
        "reason": "stale owner attempt",
        "unpark_canary_tasks": true,
    });
    let reset_sha = sha256_hex_json(&reset_params);

    for (label, role, status) in [("demoted", "member", "active"), ("revoked", "owner", "revoked")] {
        put_store_member(&backing, ALICE, role, status);

        let status_id = format!("cmd:stale-{label}-status");
        let own_status_id = format!("cmd:stale-{label}-own-status");
        let ctrl_id = format!("cmd:stale-{label}-ctrl");
        let health_id = format!("cmd:stale-{label}-health");
        let appr_cmd_id = format!("cmd:stale-{label}-oneway-appr");
        let appr_node_id = format!("approval:{appr_cmd_id}");
        let inline_id = format!("cmd:stale-{label}-oneway-inline");

        commit_approval_node(
            &backing,
            ALICE,
            &appr_node_id,
            &appr_cmd_id,
            OP_FLYWHEEL_CONTROL,
            Some(reset_sha.clone()),
        );
        let mut appr_spec = cmd_spec(
            &appr_cmd_id,
            "worker-fw",
            OP_FLYWHEEL_CONTROL,
            DoorClass::OneWay,
            reset_params.clone(),
        );
        appr_spec.approval = Some(OneWayApproval {
            approval_ref: appr_node_id,
            approved_by: ALICE.into(),
            approved_at_ms: Some(backing.now_ms()),
        });
        let mut inline_spec = cmd_spec(
            &inline_id,
            "worker-fw",
            OP_FLYWHEEL_CONTROL,
            DoorClass::OneWay,
            reset_params.clone(),
        );
        inline_spec.approval = Some(OneWayApproval {
            approval_ref: "inline:human:alice".into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(backing.now_ms()),
        });

        for (exec, caller, spec) in [
            (&fw_restricted, ALICE, cmd_spec(&status_id, "worker-fw", OP_FLYWHEEL_STATUS, DoorClass::Read, json!({}))),
            (&alice_restricted, ALICE, cmd_spec(&own_status_id, ALICE_WORKER_NAME, OP_FLYWHEEL_STATUS, DoorClass::Read, json!({}))),
            (
                &fw_restricted,
                ALICE,
                cmd_spec(
                    &ctrl_id,
                    "worker-fw",
                    OP_FLYWHEEL_CONTROL,
                    DoorClass::TwoWay,
                    json!({ "action": "pause_dispatch", "reason": "stale owner pause" }),
                ),
            ),
            (
                &fw_restricted,
                ALICE,
                cmd_spec(
                    &health_id,
                    "worker-fw",
                    OP_FLYWHEEL_HEALTH_RUN,
                    DoorClass::TwoWay,
                    json!({ "suite_id": "smoke-health", "force": true }),
                ),
            ),
            (&fw_restricted, PEER_AGENT, appr_spec),
            (&fw_restricted, ALICE, inline_spec),
        ] {
            let cmd_id = spec.id.clone();
            // `OneWay` commands run `verify_one_way_approval` before
            // `verify_active_human_owner` (pinned `approval:*` nodes fail closed on
            // `store_members` lookup there first), so assert `E_PERMISSION_DENIED`
            // propagation without pinning which gate's error prefix fires first.
            let expected: &[&str] = if spec.door == DoorClass::OneWay {
                &["E_PERMISSION_DENIED"]
            } else {
                &["tenancy lookup failed", "E_PERMISSION_DENIED"]
            };
            commit_cmd_spec(&backing, caller, spec);
            let out = exec.process_command(&cmd_id, &stop).await.expect("process stale-owner cmd");
            if let Some(err) = check_approval_required(&backing, &cmd_id, &out, expected) {
                failures.push(err);
            }
        }

        let readable_stale_id = format!("cmd:readable-stale-{label}-status");
        commit_cmd_spec(
            &backing,
            ALICE,
            cmd_spec(&readable_stale_id, ALICE_WORKER_NAME, OP_FLYWHEEL_STATUS, DoorClass::Read, json!({})),
        );
        let readable_stale_out = alice_readable
            .process_command(&readable_stale_id, &stop)
            .await
            .expect("process readable stale-owner status");
        if let Some(err) = check_approval_required(
            &backing,
            &readable_stale_id,
            &readable_stale_out,
            &["not an active Store Owner"],
        ) {
            failures.push(err);
        }
    }

    // Point-lookup (`TableGet`) denial after a succeeding `TableQuery` also fails closed.
    commit_cmd_spec(
        &backing,
        ALICE,
        cmd_spec("cmd:alice-get-denied", ALICE_WORKER_NAME, OP_FLYWHEEL_STATUS, DoorClass::Read, json!({})),
    );
    let get_denied_out = alice_get_restricted
        .process_command("cmd:alice-get-denied", &stop)
        .await
        .expect("process get-denied status");
    if let Some(err) = check_approval_required(
        &backing,
        "cmd:alice-get-denied",
        &get_denied_out,
        &["owner authorization failed", "E_PERMISSION_DENIED"],
    ) {
        failures.push(err);
    }

    if backing.node_get("policy:swarm.task_dispatch.pause").unwrap().is_some() {
        failures.push("policy:swarm.task_dispatch.pause was mutated".into());
    }
    if backing.node_get("flywheel_health_snapshot:smoke-health").unwrap().is_some() {
        failures.push("flywheel_health_snapshot:smoke-health was mutated".into());
    }
    let canary = backing.node_get("task-canary-restricted").unwrap().unwrap();
    if !canary.has_tag("parked") || canary.has_tag("status:todo") {
        failures.push(format!("task-canary-restricted was unparked: {:?}", canary.tags));
    }

    // 3b. Remaining active Owner `human:carol` still succeeds on readable `store_members`.
    commit_cmd_spec(
        &backing,
        CAROL,
        cmd_spec("cmd:readable-carol-status", ALICE_WORKER_NAME, OP_FLYWHEEL_STATUS, DoorClass::Read, json!({})),
    );
    let carol_out = alice_readable
        .process_command("cmd:readable-carol-status", &stop)
        .await
        .expect("process carol status");
    assert!(matches!(carol_out, CommandProcessOutcome::Executed { .. }), "{carol_out:?}");

    // 4a. `SingleUser` parity with readable, empty `store_members` (`Ok(false)`).
    let single_user = setup_store();
    ensure_store_members_table(&single_user);
    assert_eq!(store_members_is_populated(single_user.backend().as_ref()), Ok(false));
    put_actor_node(&single_user, MALLORY, &["actor", "disabled"]);
    let su_exec = make_executor(single_user.clone(), FlywheelConfig::default());
    for (caller, spec) in [
        (ALICE, cmd_spec("cmd:su-alice-status", "worker-fw", OP_FLYWHEEL_STATUS, DoorClass::Read, json!({}))),
        (
            ALICE,
            cmd_spec(
                "cmd:su-alice-ctrl",
                "worker-fw",
                OP_FLYWHEEL_CONTROL,
                DoorClass::TwoWay,
                json!({ "action": "pause_dispatch", "reason": "single-user pause" }),
            ),
        ),
        (
            DEFAULT_HUMAN_PRINCIPAL,
            cmd_spec("cmd:su-owner-status", "worker-fw", OP_FLYWHEEL_STATUS, DoorClass::Read, json!({})),
        ),
    ] {
        let cmd_id = spec.id.clone();
        commit_cmd_spec(&single_user, caller, spec);
        let out = su_exec.process_command(&cmd_id, &stop).await.expect("process single-user cmd");
        assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{cmd_id}: {out:?}");
    }
    commit_cmd_spec(
        &single_user,
        MALLORY,
        cmd_spec("cmd:su-revoked-status", "worker-fw", OP_FLYWHEEL_STATUS, DoorClass::Read, json!({})),
    );
    let su_revoked = su_exec
        .process_command("cmd:su-revoked-status", &stop)
        .await
        .expect("process single-user revoked cmd");
    assert_eq!(
        check_approval_required(&single_user, "cmd:su-revoked-status", &su_revoked, &["disabled/revoked"]),
        None
    );
    let su_status_res = &single_user
        .node_get("cmd:su-alice-status")
        .unwrap()
        .unwrap()
        .body["result"];
    assert_eq!(
        su_status_res["merge_train"]["state_id"],
        json!("state:human:owner:flywheel.merge_train.state")
    );
    assert_eq!(
        su_status_res["promote_train"]["state_id"],
        json!("state:human:owner:flywheel.promote_train.state")
    );

    // 4b. Empty-roster `multi_user` parity: non-revoked, non-`human:owner` `role:owner` succeeds;
    //     non-owner, revoked `role:owner`, and implicit `human:owner` are rejected.
    let empty_mu = setup_store();
    ensure_store_members_table(&empty_mu);
    assert_eq!(store_members_is_populated(empty_mu.backend().as_ref()), Ok(false));
    put_actor_node(&empty_mu, DEFAULT_HUMAN_PRINCIPAL, &["actor", "role:owner"]);
    // Queue before enabling `store:meta` multi-user so the handler itself evaluates `human:owner`.
    commit_cmd_spec(
        &empty_mu,
        DEFAULT_HUMAN_PRINCIPAL,
        cmd_spec("cmd:mu-empty-default-owner", "worker-fw", OP_FLYWHEEL_STATUS, DoorClass::Read, json!({})),
    );
    empty_mu.set_multi_user(true).expect("enable multi_user");
    put_actor_node(&empty_mu, ALICE, &["actor", "role:owner"]);
    put_actor_node(&empty_mu, MALLORY, &["actor", "role:owner", "role:revoked"]);

    let mu_fw_exec = make_executor(empty_mu.clone(), FlywheelConfig::default());
    let mu_bob_exec = make_executor_for(
        empty_mu.clone(),
        FlywheelConfig::default(),
        BOB_WORKER_NAME,
        "boot-mu-bob",
    );
    for spec in [
        cmd_spec("cmd:mu-empty-alice-status", "worker-fw", OP_FLYWHEEL_STATUS, DoorClass::Read, json!({})),
        cmd_spec(
            "cmd:mu-empty-alice-ctrl",
            "worker-fw",
            OP_FLYWHEEL_CONTROL,
            DoorClass::TwoWay,
            json!({ "action": "pause_dispatch", "reason": "empty-roster owner pause" }),
        ),
    ] {
        let cmd_id = spec.id.clone();
        commit_cmd_spec(&empty_mu, ALICE, spec);
        let out = mu_fw_exec.process_command(&cmd_id, &stop).await.expect("process empty-mu alice cmd");
        assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{cmd_id}: {out:?}");
    }
    commit_cmd_spec(
        &empty_mu,
        BOB,
        cmd_spec("cmd:mu-empty-bob-own", BOB_WORKER_NAME, OP_FLYWHEEL_STATUS, DoorClass::Read, json!({})),
    );
    commit_cmd_spec(
        &empty_mu,
        MALLORY,
        cmd_spec("cmd:mu-empty-revoked", "worker-fw", OP_FLYWHEEL_STATUS, DoorClass::Read, json!({})),
    );
    for (exec, cmd_id, needle) in [
        (&mu_bob_exec, "cmd:mu-empty-bob-own", "not an active Store Owner"),
        (&mu_fw_exec, "cmd:mu-empty-revoked", "disabled/revoked"),
        (&mu_fw_exec, "cmd:mu-empty-default-owner", DEFAULT_HUMAN_PRINCIPAL),
    ] {
        let out = exec.process_command(cmd_id, &stop).await.expect("process empty-mu denied cmd");
        assert_eq!(check_approval_required(&empty_mu, cmd_id, &out, &[needle]), None);
    }

    // 4c. With `store:meta` set to `multi_user = true`, effective tenancy short-circuits so
    //     self-invoked `flywheel.status` executes against `state:store:*` even when
    //     `store_members` `TableQuery` is denied, while human callers remain rejected.
    let meta_mu = setup_store();
    meta_mu
        .commit_as(
            &Caller::new(DEFAULT_HUMAN_PRINCIPAL),
            &[],
            &[CommitOp::PutNode {
                id: Some("state:human:owner:swarm.task_dispatch.pause".into()),
                tags: vec!["state".into()],
                owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                body: json!({ "paused": true, "reason": "legacy-owner-pause" }),
            }],
        )
        .expect("seed meta_mu legacy owner pause");
    enable_multi_user_owner(&meta_mu, ALICE);
    meta_mu.set_multi_user(true).expect("enable store:meta multi_user");
    let meta_human_reads = Arc::new(AtomicUsize::new(0));
    let meta_restricted_exec = make_executor_for(
        Store::from_backend_unhooked(Arc::new(ReadRestrictedStoreBackend {
            inner: Arc::clone(meta_mu.backend()),
            deny_table_query: true,
            human_state_reads: Arc::clone(&meta_human_reads),
        })),
        smoke_health_config(),
        ALICE_WORKER_NAME,
        "boot-meta-restricted",
    );
    commit_cmd_spec(
        &meta_mu,
        ALICE_WORKER,
        cmd_spec(
            "cmd:meta-restricted-self-status",
            ALICE_WORKER_NAME,
            OP_FLYWHEEL_STATUS,
            DoorClass::Read,
            json!({}),
        ),
    );
    let meta_self_out = meta_restricted_exec
        .process_command("cmd:meta-restricted-self-status", &stop)
        .await
        .expect("process meta-restricted self status");
    assert!(
        matches!(meta_self_out, CommandProcessOutcome::Executed { .. }),
        "cmd:meta-restricted-self-status: {meta_self_out:?}"
    );
    let meta_self_res = &meta_mu
        .node_get("cmd:meta-restricted-self-status")
        .unwrap()
        .unwrap()
        .body["result"];
    assert_eq!(meta_self_res["ok"], json!(true));
    assert_eq!(
        meta_self_res["merge_train"]["state_id"],
        json!("state:store:flywheel.merge_train.state")
    );
    assert_eq!(
        meta_self_res["promote_train"]["state_id"],
        json!("state:store:flywheel.promote_train.state")
    );
    assert_eq!(meta_self_res["dispatch_pause"]["paused"], json!(false));
    commit_cmd_spec(
        &meta_mu,
        ALICE,
        cmd_spec(
            "cmd:meta-restricted-alice-status",
            ALICE_WORKER_NAME,
            OP_FLYWHEEL_STATUS,
            DoorClass::Read,
            json!({}),
        ),
    );
    let meta_alice_out = meta_restricted_exec
        .process_command("cmd:meta-restricted-alice-status", &stop)
        .await
        .expect("process meta-restricted alice status");
    assert_eq!(
        check_approval_required(
            &meta_mu,
            "cmd:meta-restricted-alice-status",
            &meta_alice_out,
            &["tenancy lookup failed", "E_PERMISSION_DENIED"],
        ),
        None
    );
    assert_eq!(meta_human_reads.load(Ordering::SeqCst), 0);
    assert_eq!(restricted_human_reads.load(Ordering::SeqCst), 0);
    assert_eq!(get_restricted_human_reads.load(Ordering::SeqCst), 0);

    assert!(
        failures.is_empty(),
        "store_members fail-closed checks failed:\n{}",
        failures.join("\n")
    );
}

#[tokio::test]
async fn flywheel_handlers_reject_disabled_and_raw_unnormalized_revocation_tags() {
    use impromptu_core::state::CommandContext;
    use impromptu_store::{
        CommitError, CommitResult, OpCompletion, OpReserveResult, OpStatusRecord, StoreBackend,
        StoreRead, StoreReadResult, StoreSubscription, TableSchema,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    const RAW_REVOCATION_TAGS: &[&str] = &[
        "disabled",
        "DISABLED",
        " disabled ",
        " STATUS:SUSPENDED ",
        "ROLE:REVOKED",
        " rbac:denied ",
    ];

    struct RawTagOverlayBackend {
        inner: Arc<dyn StoreBackend>,
        target_id: String,
        raw_tag: String,
        skip_reads: usize,
        seen_reads: AtomicUsize,
    }

    impl RawTagOverlayBackend {
        fn wrap(
            inner: Arc<dyn StoreBackend>,
            target_id: &str,
            raw_tag: &str,
            skip_reads: usize,
        ) -> Arc<dyn StoreBackend> {
            Arc::new(Self {
                inner,
                target_id: target_id.to_string(),
                raw_tag: raw_tag.to_string(),
                skip_reads,
                seen_reads: AtomicUsize::new(0),
            })
        }
    }

    impl StoreBackend for RawTagOverlayBackend {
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
            self.inner.commit_with_meta(caller, preconditions, ops, meta)
        }

        fn lookup_commit_dedupe(
            &self,
            caller: &str,
            client_op_id: &str,
            request_hash: &str,
        ) -> Result<Option<CommitResult>, CommitError> {
            self.inner.lookup_commit_dedupe(caller, client_op_id, request_hash)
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
            let mut res = self.inner.read(req)?;
            if let StoreReadResult::Node(Some(ref mut node)) = res {
                if node.id == self.target_id {
                    let prev = self.seen_reads.fetch_add(1, Ordering::SeqCst);
                    if prev >= self.skip_reads {
                        node.tags.push(self.raw_tag.clone());
                    }
                }
            }
            Ok(res)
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

        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }
    }

    let err_msg = |store: &Store, cmd_id: &str| -> String {
        store
            .node_get(cmd_id)
            .expect("read command node")
            .expect("command node exists")
            .body
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };

    let stop = CancellationToken::new();
    let backing = setup_store();
    enable_multi_user_owner(&backing, ALICE);
    put_actor_node(&backing, ALICE, &["actor", "human", "role:owner"]);
    put_actor_node(&backing, "agent:worker-fw", &["actor", "agent", "role:worker"]);
    put_actor_node(&backing, PEER_AGENT, &["actor", "agent", "role:worker"]);

    let reset_params = json!({
        "action": "reset_breaker",
        "reason": "revocation check",
        "unpark_canary_tasks": false,
    });
    let reset_sha = sha256_hex_json(&reset_params);

    // Baseline: unrevoked active owner and pinned one-way approval both execute.
    let base_exec = make_executor(
        Store::from_backend_unhooked(Arc::clone(backing.backend())),
        FlywheelConfig::default(),
    );
    commit_cmd(&backing, ALICE, "cmd:rev-base-status", OP_FLYWHEEL_STATUS, DoorClass::Read, json!({}), None);
    let base_status = base_exec.process_command("cmd:rev-base-status", &stop).await.unwrap();
    assert!(matches!(base_status, CommandProcessOutcome::Executed { .. }), "{base_status:?}");

    commit_approval_node(
        &backing,
        ALICE,
        "approval:cmd:rev-base-reset",
        "cmd:rev-base-reset",
        OP_FLYWHEEL_CONTROL,
        Some(reset_sha.clone()),
    );
    commit_cmd(
        &backing,
        PEER_AGENT,
        "cmd:rev-base-reset",
        OP_FLYWHEEL_CONTROL,
        DoorClass::OneWay,
        reset_params.clone(),
        Some(OneWayApproval {
            approval_ref: "approval:cmd:rev-base-reset".into(),
            approved_by: ALICE.into(),
            approved_at_ms: Some(backing.now_ms()),
        }),
    );
    let base_reset = base_exec.process_command("cmd:rev-base-reset", &stop).await.unwrap();
    assert!(matches!(base_reset, CommandProcessOutcome::Executed { .. }), "{base_reset:?}");

    let mut reg = DefaultCommandHandlerRegistry::new();
    register_flywheel_command_handlers(
        &mut reg,
        Arc::new(FlywheelCommandRuntime::new(FlywheelConfig::default())),
    )
    .expect("register handlers");
    let status_handler = reg.resolve(OP_FLYWHEEL_STATUS).expect("status handler");

    let mut failures = Vec::new();
    for (idx, &raw_tag) in RAW_REVOCATION_TAGS.iter().enumerate() {
        // 1. Command-owner check (load_and_verify_command) for human owner (active in
        //    store_members) and self-agent owner.
        for (owner, slug) in [(ALICE, "alice"), ("agent:worker-fw", "self")] {
            let cmd_id = format!("cmd:rev-owner-{slug}-{idx}");
            commit_cmd(&backing, owner, &cmd_id, OP_FLYWHEEL_STATUS, DoorClass::Read, json!({}), None);
            let backend = RawTagOverlayBackend::wrap(Arc::clone(backing.backend()), owner, raw_tag, 0);
            let exec = make_executor(Store::from_backend_unhooked(backend), FlywheelConfig::default());
            let out = exec.process_command(&cmd_id, &stop).await.expect("process cmd");
            let msg = err_msg(&backing, &cmd_id);
            let expected = format!("command owner '{owner}' is disabled/revoked");
            if !matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED)
                || !msg.contains(&expected)
            {
                failures.push(format!(
                    "{cmd_id} tag={raw_tag:?}: expected '{expected}', got {out:?} (msg='{msg}')"
                ));
            }
        }

        // 2. Active-human-owner check (verify_active_human_owner) reached directly when the tag
        //    appears after load_and_verify_command's first node read.
        let direct_id = format!("cmd:rev-direct-owner-{idx}");
        commit_cmd(&backing, ALICE, &direct_id, OP_FLYWHEEL_STATUS, DoorClass::Read, json!({}), None);
        let delayed_backend =
            RawTagOverlayBackend::wrap(Arc::clone(backing.backend()), ALICE, raw_tag, 1);
        let ctx = CommandContext {
            store_id: "primary".into(),
            store: delayed_backend,
            agent_id: None,
            agent_name: "worker-fw".into(),
            agent_principal: "agent:worker-fw".into(),
            role: Some("worker".into()),
            boot_id: "boot-rev-direct".into(),
            command_id: direct_id.clone(),
            op: OP_FLYWHEEL_STATUS.into(),
            door: DoorClass::Read,
            fencing_token: 1,
            client_op_id: None,
            cancellation: CancellationToken::new(),
            now_ms: backing.now_ms(),
        };
        let expected_owner = format!("human principal '{ALICE}' is disabled/revoked");
        match status_handler.execute(&ctx, json!({})).await {
            Err(err) if err.code == E_APPROVAL_REQUIRED && err.message.contains(&expected_owner) => {}
            other => failures.push(format!(
                "{direct_id} tag={raw_tag:?}: expected '{expected_owner}', got {other:?}"
            )),
        }

        // 3. One-way approval by ALICE on an unrevoked peer-agent command (exercises
        //    verify_active_human_owner on approved_by even when store_members says active owner).
        let appr_cmd_id = format!("cmd:rev-appr-{idx}");
        let appr_id = format!("approval:{appr_cmd_id}");
        commit_approval_node(
            &backing,
            ALICE,
            &appr_id,
            &appr_cmd_id,
            OP_FLYWHEEL_CONTROL,
            Some(reset_sha.clone()),
        );
        commit_cmd(
            &backing,
            PEER_AGENT,
            &appr_cmd_id,
            OP_FLYWHEEL_CONTROL,
            DoorClass::OneWay,
            reset_params.clone(),
            Some(OneWayApproval {
                approval_ref: appr_id,
                approved_by: ALICE.into(),
                approved_at_ms: Some(backing.now_ms()),
            }),
        );
        let backend = RawTagOverlayBackend::wrap(Arc::clone(backing.backend()), ALICE, raw_tag, 0);
        let exec = make_executor(Store::from_backend_unhooked(backend), FlywheelConfig::default());
        let out = exec.process_command(&appr_cmd_id, &stop).await.expect("process appr cmd");
        let msg = err_msg(&backing, &appr_cmd_id);
        if !matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED)
            || !msg.contains("revoked")
        {
            failures.push(format!(
                "{appr_cmd_id} tag={raw_tag:?}: expected revoked {E_APPROVAL_REQUIRED}, got {out:?} (msg='{msg}')"
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "command handler revocation checks failed:\n{}",
        failures.join("\n")
    );
}

#[tokio::test]
async fn v1_flywheel_decision_actuator_all_nine_options_and_triage_command() {
    use impromptu_core::state::{AfterCommitContext, AfterCommitRegistry, StoreEvent};
    use impromptu_flywheel::health_findings::route_health_finding_with_sla;
    use impromptu_flywheel::triage::{
        commit_binding_cas, emit_triage_decision_node, load_binding_node, route_lane_stop_with_sla,
        EscalationOutcome, ExecutionPhase, FlywheelBinding, LaneStopKind, LaneStopSpec, SourceItem,
        SourceItemKind, TriageState, LEAD_FIRST_ESCALATION_SLA_MS,
    };
    use impromptu_flywheel::{
        actuate_flywheel_decision, register_flywheel_after_commit_with_runtime,
        FlywheelDecisionActuation, FlywheelExecutorConfig, DEFAULT_DECISION_SNOOZE_MS,
        OP_FLYWHEEL_TRIAGE,
    };
    use impromptu_store::{EdgeKind, EdgeSchema};

    let store = setup_store();
    for extra in ["inbox", "message", "policy"] {
        if store.graph_schema_registry().node_schema(extra).is_none() {
            store.register_node_schema(NodeSchema::new(NodeKind::new(extra).unwrap())).unwrap();
        }
    }
    if store.graph_schema_registry().edge_schema("inbox_for").is_none() {
        store.register_edge_schema(EdgeSchema::any(EdgeKind::new("inbox_for").unwrap())).unwrap();
    }

    let cfg = FlywheelConfig {
        executors: vec![FlywheelExecutorConfig {
            id: "ext-board".into(),
            kind: Some("external".into()),
            enabled: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    let fw = Caller::new("agent:flywheel");
    let alice = Caller::new(ALICE);
    let t0 = store.now_ms();

    let mk_binding = |source: &str, id: &str, exec: &str, meta: Value| {
        FlywheelBinding::from_source_item(
            &SourceItem {
                source_name: source.into(),
                source_item_id: id.into(),
                dedup_key: format!("{source}:{id}"),
                item_kind: SourceItemKind::Issue,
                author: "reporter".into(),
                trusted_author: true,
                title: format!("Item {id}"),
                body: format!("Details for {id}"),
                url: None,
                labels: vec![],
                file_scopes: vec![],
                revision_fingerprint: "rev-1".into(),
                head_sha: None,
                snapshot_id: None,
                priority: 2,
                created_at_ms: t0,
                updated_at_ms: t0,
                metadata: meta,
            },
            TriageState::Pending { re_triage_reason: None, prior_revision: None },
            Some(exec),
            t0,
        )
    };
    let mark_answered = |dec_id: &str, opt: Option<&str>, text: Option<&str>, extra: Value| {
        let mut patch = json!({
            "status": "responded",
            "decision_status": "answered",
            "answered_by": ALICE,
            "answered_at_ms": t0 + 1_000,
            "chosen_option_id": opt,
            "answer_text": text,
        });
        if let Some(m) = extra.as_object() {
            for (k, v) in m {
                patch[k] = v.clone();
            }
        }
        store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::PatchNode {
                        id: dec_id.into(),
                        patch,
                        actor: ALICE.into(),
                    },
                    CommitOp::RemoveTags {
                        id: dec_id.into(),
                        tags: vec!["status:pending".into(), "attention:decision".into()],
                        actor: ALICE.into(),
                    },
                    CommitOp::AddTags {
                        id: dec_id.into(),
                        tags: vec!["status:responded".into()],
                        actor: ALICE.into(),
                    },
                ],
            )
            .unwrap();
    };
    let count_applied = |dec_id: &str| {
        store
            .events_since(0, None)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "decision.applied" && e.target == dec_id)
            .count()
    };

    // 1. Triage scope: accept, defer, reject (+ inbox_for, resolves, snoozed_until_ms, replay).
    for opt in ["accept", "defer", "reject"] {
        let b = mk_binding("github", &format!("t-{opt}"), "impromptu", json!({}));
        commit_binding_cas(&store, &fw, &b, None, None).unwrap();
        let EscalationOutcome::EscalatedToOwner { decision_id, .. } =
            emit_triage_decision_node(&store, &fw, &b, t0).unwrap()
        else {
            panic!("expected triage decision for {opt}");
        };
        assert!(decision_id.starts_with("inbox_decision_fw_triage_"));
        let b_dst = Handle::Node(b.binding_id.clone()).as_str();
        assert_eq!(
            store.edge_list_kind(Some(&decision_id), Some(&b_dst), Some("inbox_for")).unwrap().len(),
            1
        );
        mark_answered(&decision_id, Some(opt), Some("ok"), json!({}));
        // UntrustedData and non-human event actors are ignored fail-closed.
        assert_eq!(
            actuate_flywheel_decision(
                &store,
                &cfg,
                &decision_id,
                Some(ALICE),
                &json!({ "provenance": "untrusted_data" }),
                t0 + 2_000,
            )
            .unwrap(),
            FlywheelDecisionActuation::NoOp
        );
        assert_eq!(
            actuate_flywheel_decision(
                &store,
                &cfg,
                &decision_id,
                Some(PEER_AGENT),
                &json!({}),
                t0 + 2_000,
            )
            .unwrap(),
            FlywheelDecisionActuation::NoOp
        );
        let out = actuate_flywheel_decision(
            &store,
            &cfg,
            &decision_id,
            Some(ALICE),
            &json!({}),
            t0 + 2_000,
        )
        .unwrap();
        assert_eq!(
            out,
            FlywheelDecisionActuation::Applied {
                option_id: opt.into(),
                resolves_target: Some(b.binding_id.clone()),
            }
        );
        let (bn, ba) = load_binding_node(&store, &b.binding_id).unwrap().unwrap();
        match opt {
            "accept" => assert!(ba.triage_state.is_accepted_for("rev-1")),
            "defer" => {
                assert!(matches!(ba.triage_state, TriageState::Deferred { .. }));
                assert_eq!(ba.snoozed_until_ms, Some(t0 + 2_000 + DEFAULT_DECISION_SNOOZE_MS));
            }
            "reject" => assert!(matches!(ba.triage_state, TriageState::Rejected { .. })),
            _ => unreachable!(),
        }
        assert_eq!(store.node_get(&decision_id).unwrap().unwrap().body["decision_status"], "resolved");
        assert_eq!(
            store.edge_list_kind(Some(&decision_id), Some(&b_dst), Some("resolves")).unwrap().len(),
            1
        );
        assert_eq!(count_applied(&decision_id), 1);
        // Replay is a strict no-op.
        assert_eq!(
            actuate_flywheel_decision(&store, &cfg, &decision_id, Some(ALICE), &json!({}), t0 + 3_000)
                .unwrap(),
            FlywheelDecisionActuation::NoOp
        );
        assert_eq!(load_binding_node(&store, &b.binding_id).unwrap().unwrap().0.version, bn.version);
        assert_eq!(count_applied(&decision_id), 1);
    }

    // 2. Health scope: create_task, snooze, dismiss (+ inbox_for -> binding, resolves, replay).
    for opt in ["create_task", "snooze", "dismiss"] {
        let b = mk_binding(
            "health",
            &format!("h-{opt}"),
            "impromptu",
            json!({ "health_suite_id": "arch", "suite_id": "arch" }),
        );
        commit_binding_cas(&store, &fw, &b, None, None).unwrap();
        let _ = route_health_finding_with_sla(&store, &fw, &b, t0).unwrap();
        let EscalationOutcome::EscalatedToOwner { decision_id, .. } =
            route_health_finding_with_sla(&store, &fw, &b, t0 + LEAD_FIRST_ESCALATION_SLA_MS)
                .unwrap()
        else {
            panic!("expected health decision for {opt}");
        };
        assert!(decision_id.starts_with("inbox_decision_fw_health_"));
        let b_dst = Handle::Node(b.binding_id.clone()).as_str();
        assert_eq!(
            store.edge_list_kind(Some(&decision_id), Some(&b_dst), Some("inbox_for")).unwrap().len(),
            1
        );
        let extra = if opt == "snooze" {
            json!({ "snoozed_until_ms": t0 + 7_200_000 })
        } else {
            json!({})
        };
        mark_answered(&decision_id, Some(opt), Some("health decision"), extra);
        let out = actuate_flywheel_decision(
            &store,
            &cfg,
            &decision_id,
            Some(ALICE),
            &json!({}),
            t0 + 2_000,
        )
        .unwrap();
        assert_eq!(
            out,
            FlywheelDecisionActuation::Applied {
                option_id: opt.into(),
                resolves_target: Some(b.binding_id.clone()),
            }
        );
        let (bn, ba) = load_binding_node(&store, &b.binding_id).unwrap().unwrap();
        match opt {
            "create_task" => assert!(ba.triage_state.is_accepted_for("rev-1")),
            "snooze" => assert_eq!(ba.snoozed_until_ms, Some(t0 + 7_200_000)),
            "dismiss" => assert!(matches!(ba.triage_state, TriageState::Rejected { .. })),
            _ => unreachable!(),
        }
        assert_eq!(
            store.edge_list_kind(Some(&decision_id), Some(&b_dst), Some("resolves")).unwrap().len(),
            1
        );
        assert_eq!(count_applied(&decision_id), 1);
        assert_eq!(
            actuate_flywheel_decision(&store, &cfg, &decision_id, Some(ALICE), &json!({}), t0 + 3_000)
                .unwrap(),
            FlywheelDecisionActuation::NoOp
        );
        assert_eq!(load_binding_node(&store, &b.binding_id).unwrap().unwrap().0.version, bn.version);
    }

    // P1-1: enforce `StoreSessionAuth::authorize_commit_with_mode` on all subsequent commits so
    // any `STORE_PRINCIPAL` caller or op actor (rejected by `HttpStoreBackend`) fails closed.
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
            // Pre-existing `packages/flywheel/src/control.rs:1776-1784` (shared with
            // `FlywheelControlHandler`) writes `state:<owner>:flywheel.{merge,promote}_train`
            // as `Caller::store()` when `caller != state_owner` (required by
            // `check_state_namespace`). Every actuator-owned commit (`decision.applied`,
            // `resolves`, `fw-alert:*`, triage, and `flywheel.triage`) must strictly pass
            // `authorize_commit_with_mode`.
            let is_legacy_train_state_only = !ops.is_empty()
                && ops.iter().all(|op| match op {
                    CommitOp::PutNode { id: Some(id), .. } => {
                        id.starts_with("state:")
                            && (id.ends_with(impromptu_flywheel::STATE_PROMOTE_TRAIN_KEY)
                                || id.ends_with(impromptu_flywheel::STATE_MERGE_TRAIN_KEY))
                    }
                    CommitOp::EmitEvent { kind, .. } => kind == "trace.flywheel_control",
                    _ => false,
                });
            if is_legacy_train_state_only {
                return Box::pin(async { Ok(()) });
            }
            let res = self
                .0
                .authorize_commit_with_mode(Some(&ctx.caller.principal), ops, &[], false)
                .map(|_| ());
            Box::pin(async move { res })
        }
    }
    store
        .register_commit_validator(Arc::new(HttpAuthGate(
            impromptu_store::StoreSessionAuth::new(impromptu_store::StoreServerAuth::unarmed()),
        )))
        .unwrap();

    // 3. Lane scope: ping_lead, keep_paused, retry_lane (via AfterCommitRegistry + replay).
    let after = AfterCommitRegistry::new();
    register_flywheel_after_commit_with_runtime(
        &after,
        Arc::new(FlywheelCommandRuntime::new(cfg.clone())),
    )
    .unwrap();
    let ac_ctx = AfterCommitContext {
        store_id: "default".into(),
        backend: Arc::new(StoreCommandLeaseBackend::new(store.clone(), "agent:host")),
        agent_principal: "agent:host".into(),
        boot_id: "boot-fw".into(),
        now_ms: t0 + 2_000,
    };
    for (idx, opt) in ["ping_lead", "keep_paused", "retry_lane"].into_iter().enumerate() {
        let spec = LaneStopSpec {
            kind: LaneStopKind::PromoteCulprit { culprit_rev: 100 + idx as u64 },
            waiting_count: 2,
            error: Some(format!("err-{opt}")),
            since_ms: Some(t0),
            incident_key: Some(format!("inc-{opt}")),
            resolved: false,
        };
        let _ = route_lane_stop_with_sla(&store, &fw, &spec, t0).unwrap();
        let EscalationOutcome::EscalatedToOwner { decision_id, .. } =
            route_lane_stop_with_sla(&store, &fw, &spec, t0 + LEAD_FIRST_ESCALATION_SLA_MS).unwrap()
        else {
            panic!("expected lane decision for {opt}");
        };
        assert!(decision_id.starts_with("inbox_decision_fw_lane_"));
        mark_answered(&decision_id, Some(opt), Some("lane action"), json!({}));
        let ev = StoreEvent {
            seq: 1000 + idx as u64,
            kind: "decision.answered".into(),
            actor: ALICE.into(),
            target: decision_id.clone(),
            payload: json!({ "node_id": decision_id }),
            created_at: t0 + 2_000,
            client_op_id: None,
        };
        let res = after.dispatch_event(&ac_ctx, &ev).await;
        assert!(res.iter().all(|(_, r)| r.is_ok()), "lane {opt}: {res:?}");
        let lane_dec = store.node_get(&decision_id).unwrap().unwrap();
        assert_eq!(
            lane_dec.body["decision_status"],
            "resolved",
            "lane option {opt} should resolve"
        );
        assert_eq!(lane_dec.body["decision_resolved_by"], "agent:host");
        assert_eq!(count_applied(&decision_id), 1);
        let head_before = store.head_seq().unwrap();
        let res2 = after.dispatch_event(&ac_ctx, &ev).await;
        assert!(res2.iter().all(|(_, r)| r.is_ok()), "lane {opt} replay: {res2:?}");
        assert_eq!(store.head_seq().unwrap(), head_before, "lane {opt} replay must be no-op");
    }

    // 4. `other_direction` stays `answered` and wakes `role:lead` (deduped on replay).
    let b_other = mk_binding("github", "t-other", "impromptu", json!({}));
    commit_binding_cas(&store, &fw, &b_other, None, None).unwrap();
    let EscalationOutcome::EscalatedToOwner { decision_id: other_id, .. } =
        emit_triage_decision_node(&store, &fw, &b_other, t0).unwrap()
    else {
        panic!("expected other_direction decision");
    };
    mark_answered(&other_id, None, Some("split into two smaller cards"), json!({}));
    let FlywheelDecisionActuation::OtherDirectionAlerted { alert_id, newly_emitted } =
        actuate_flywheel_decision(&store, &cfg, &other_id, Some(ALICE), &json!({}), t0 + 2_000)
            .unwrap()
    else {
        panic!("expected OtherDirectionAlerted");
    };
    assert!(newly_emitted);
    assert_eq!(store.node_get(&other_id).unwrap().unwrap().body["decision_status"], "answered");
    assert_eq!(store.node_get(&alert_id).unwrap().unwrap().body["to"], json!(["role:lead"]));
    assert_eq!(count_applied(&other_id), 0);
    assert_eq!(
        actuate_flywheel_decision(&store, &cfg, &other_id, Some(ALICE), &json!({}), t0 + 3_000)
            .unwrap(),
        FlywheelDecisionActuation::OtherDirectionAlerted { alert_id, newly_emitted: false }
    );

    // 5. External executor `accept` carries `door: "one_way"` and requires a live Store-verified
    //    `OneWayApproval` (P1-2: missing, rejected, expired, external-store, `store` event actor,
    //    and `body.approval: null` non-shadowing).
    let b_ext = mk_binding("github", "t-ext", "ext-board", json!({}));
    commit_binding_cas(&store, &fw, &b_ext, None, None).unwrap();
    let EscalationOutcome::EscalatedToOwner { decision_id: ext_id, .. } =
        emit_triage_decision_node(&store, &fw, &b_ext, t0).unwrap()
    else {
        panic!("expected ext decision");
    };
    assert_eq!(
        store.node_get(&ext_id).unwrap().unwrap().body["decision_packet"]["options"][0]["door"],
        "one_way"
    );
    mark_answered(&ext_id, Some("accept"), None, json!({ "approval": null }));
    assert!(matches!(
        actuate_flywheel_decision(&store, &cfg, &ext_id, Some(ALICE), &json!({}), t0 + 2_000)
            .unwrap(),
        FlywheelDecisionActuation::BlockedApproval { .. }
    ));
    assert_eq!(store.node_get(&ext_id).unwrap().unwrap().body["decision_status"], "answered");
    let mk_appr_payload = |r: &str| {
        json!({
            "approval": {
                "approval_ref": r,
                "approved_by": ALICE,
                "approved_at_ms": t0 + 1_000,
            }
        })
    };
    // Missing approval node fails closed.
    let appr_payload = mk_appr_payload("approval:ext-1");
    assert!(matches!(
        actuate_flywheel_decision(&store, &cfg, &ext_id, Some(ALICE), &appr_payload, t0 + 2_000)
            .unwrap(),
        FlywheelDecisionActuation::BlockedApproval { .. }
    ));
    // Rejected, expired, and `origin:external_store` approval nodes all fail closed.
    for (aid, tags, exp_ms) in [
        ("approval:ext-rej", vec!["approval", "status:rejected"], t0 + 60_000),
        ("approval:ext-exp", vec!["approval", "status:approved"], t0 + 1_000),
        (
            "approval:ext-mirror",
            vec!["approval", "status:approved", "origin:external_store"],
            t0 + 60_000,
        ),
    ] {
        store
            .backend()
            .commit_with_meta(
                ALICE,
                &[],
                &[CommitOp::PutNode {
                    id: Some(aid.into()),
                    tags: tags.into_iter().map(String::from).collect(),
                    owner: ALICE.into(),
                    body: json!({
                        "decision_id": ext_id,
                        "op": OP_FLYWHEEL_TRIAGE,
                        "verdict": "approve",
                        "expires_at_ms": exp_ms,
                    }),
                }],
                &CommitMeta::default(),
            )
            .unwrap();
        assert!(
            matches!(
                actuate_flywheel_decision(
                    &store,
                    &cfg,
                    &ext_id,
                    Some(ALICE),
                    &mk_appr_payload(aid),
                    t0 + 2_000,
                )
                .unwrap(),
                FlywheelDecisionActuation::BlockedApproval { .. }
            ),
            "{aid} must fail closed"
        );
    }
    commit_approval_node(&store, ALICE, "approval:ext-1", &ext_id, OP_FLYWHEEL_TRIAGE, None);
    // `STORE_PRINCIPAL` event_actor cannot supply `event_payload.approval`.
    assert!(matches!(
        actuate_flywheel_decision(&store, &cfg, &ext_id, Some("store"), &appr_payload, t0 + 2_000)
            .unwrap(),
        FlywheelDecisionActuation::BlockedApproval { .. }
    ));
    // A different human cannot inject an `approval` payload claiming `approved_by: ALICE`.
    assert_eq!(
        actuate_flywheel_decision(&store, &cfg, &ext_id, Some(MALLORY), &appr_payload, t0 + 2_000)
            .unwrap(),
        FlywheelDecisionActuation::NoOp
    );
    // Valid live approval succeeds (and `body.approval: null` does not shadow it).
    assert!(matches!(
        actuate_flywheel_decision(&store, &cfg, &ext_id, Some(ALICE), &appr_payload, t0 + 2_000)
            .unwrap(),
        FlywheelDecisionActuation::Applied { .. }
    ));

    // 5b. P1-3: `FlywheelConfig::default()` fails closed on unlisted `ext-board` for both
    //     `accept` (even when `door` was downgraded to `two_way`) and active `reject`.
    let default_cfg = FlywheelConfig::default();
    let b_ext_tw = mk_binding("github", "t-ext-tw", "ext-board", json!({}));
    commit_binding_cas(&store, &fw, &b_ext_tw, None, None).unwrap();
    let EscalationOutcome::EscalatedToOwner { decision_id: ext_tw_id, .. } =
        emit_triage_decision_node(&store, &fw, &b_ext_tw, t0).unwrap()
    else {
        panic!("expected ext-tw decision");
    };
    let mut tw_pkt = store.node_get(&ext_tw_id).unwrap().unwrap().body["decision_packet"].clone();
    tw_pkt["options"][0]["door"] = json!("two_way");
    mark_answered(&ext_tw_id, Some("accept"), None, json!({ "decision_packet": tw_pkt }));
    assert!(matches!(
        actuate_flywheel_decision(&store, &default_cfg, &ext_tw_id, Some(ALICE), &json!({}), t0 + 2_000)
            .unwrap(),
        FlywheelDecisionActuation::BlockedApproval { .. }
    ));
    let mut b_ext_rej = mk_binding("github", "t-ext-rej", "ext-board", json!({}));
    b_ext_rej.execution_id = Some("ext-99".into());
    commit_binding_cas(&store, &fw, &b_ext_rej, None, None).unwrap();
    let EscalationOutcome::EscalatedToOwner { decision_id: ext_rej_id, .. } =
        emit_triage_decision_node(&store, &fw, &b_ext_rej, t0).unwrap()
    else {
        panic!("expected ext-rej decision");
    };
    mark_answered(&ext_rej_id, Some("reject"), None, json!({}));
    assert!(matches!(
        actuate_flywheel_decision(&store, &default_cfg, &ext_rej_id, Some(ALICE), &json!({}), t0 + 2_000)
            .unwrap(),
        FlywheelDecisionActuation::BlockedApproval { .. }
    ));

    // 5c. P2-2: stale expired `decision_packet.snoozed_until_ms` does not override
    //     `response.until_ms` (and falls back to default when absent).
    let b_snz = mk_binding("github", "t-snz", "impromptu", json!({}));
    commit_binding_cas(&store, &fw, &b_snz, None, None).unwrap();
    let EscalationOutcome::EscalatedToOwner { decision_id: snz_id, .. } =
        emit_triage_decision_node(&store, &fw, &b_snz, t0).unwrap()
    else {
        panic!("expected snz decision");
    };
    let fresh_until = t0 + 7_200_000;
    mark_answered(
        &snz_id,
        Some("defer"),
        None,
        json!({
            "snoozed_until_ms": t0 - 1_000,
            "decision_packet": { "snoozed_until_ms": t0 - 1_000 },
            "response": { "until_ms": fresh_until },
        }),
    );
    assert!(matches!(
        actuate_flywheel_decision(&store, &cfg, &snz_id, Some(ALICE), &json!({}), t0 + 2_000)
            .unwrap(),
        FlywheelDecisionActuation::Applied { .. }
    ));
    let (_, snz_after) = load_binding_node(&store, &b_snz.binding_id).unwrap().unwrap();
    assert_eq!(snz_after.snoozed_until_ms, Some(fresh_until));

    // 6. Terminal `phase:landed` / `phase:cancelled` strips `triage:pending` and cancels decision.
    for (slug, phase) in [("landed", ExecutionPhase::Landed), ("cancelled", ExecutionPhase::Cancelled)] {
        let mut b = mk_binding("github", &format!("t-{slug}"), "impromptu", json!({}));
        commit_binding_cas(&store, &fw, &b, None, None).unwrap();
        let EscalationOutcome::EscalatedToOwner { decision_id, .. } =
            emit_triage_decision_node(&store, &fw, &b, t0).unwrap()
        else {
            panic!("expected decision");
        };
        let (bn, _) = load_binding_node(&store, &b.binding_id).unwrap().unwrap();
        b.execution_phase = phase;
        b.updated_at_ms = t0 + 5_000;
        commit_binding_cas(&store, &fw, &b, Some(bn.version), None).unwrap();
        let (bn_after, _) = load_binding_node(&store, &b.binding_id).unwrap().unwrap();
        assert!(!bn_after.has_tag("triage:pending"), "{slug} kept triage:pending");
        assert!(bn_after.has_tag(&format!("phase:{slug}")));
        assert_eq!(
            store.node_get(&decision_id).unwrap().unwrap().body["decision_status"],
            "cancelled"
        );
    }

    // 7. `flywheel.triage` CommandHandler executes human triage and rejects peer agent.
    let b_cmd = mk_binding("github", "t-cmd", "impromptu", json!({}));
    commit_binding_cas(&store, &fw, &b_cmd, None, None).unwrap();
    let exec = make_executor(store.clone(), cfg);
    let stop = CancellationToken::new();
    let params = json!({
        "action": "reject",
        "target_ref": b_cmd.binding_id,
        "expected_revision": "rev-1",
        "reason": "duplicate",
    });
    commit_cmd(&store, PEER_AGENT, "cmd:triage-peer", OP_FLYWHEEL_TRIAGE, DoorClass::TwoWay, params.clone(), None);
    let peer_out = exec.process_command("cmd:triage-peer", &stop).await.unwrap();
    assert!(matches!(peer_out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED), "{peer_out:?}");
    commit_cmd(&store, ALICE, "cmd:triage-ok", OP_FLYWHEEL_TRIAGE, DoorClass::TwoWay, params, None);
    let ok_out = exec.process_command("cmd:triage-ok", &stop).await.unwrap();
    assert!(matches!(ok_out, CommandProcessOutcome::Executed { .. }), "{ok_out:?}");
    let (_, b_cmd_after) = load_binding_node(&store, &b_cmd.binding_id).unwrap().unwrap();
    assert!(matches!(b_cmd_after.triage_state, TriageState::Rejected { .. }));

    // P1-3: `FlywheelTriageHandler` with `FlywheelConfig::default()` requires `one_way` on
    // unlisted non-local `ext-board` `accept` and active `reject`.
    let default_exec = make_executor(store.clone(), default_cfg);
    for (cid, action, bid) in [
        ("cmd:triage-ext-acc", "accept", &b_ext_tw.binding_id),
        ("cmd:triage-ext-rej", "reject", &b_ext_rej.binding_id),
    ] {
        let ep = json!({
            "action": action,
            "target_ref": bid,
            "expected_revision": "rev-1",
            "reason": "test",
        });
        commit_cmd(&store, ALICE, cid, OP_FLYWHEEL_TRIAGE, DoorClass::TwoWay, ep, None);
        let out = default_exec.process_command(cid, &stop).await.unwrap();
        assert!(
            matches!(out, CommandProcessOutcome::Failed { ref code, .. } if code == E_APPROVAL_REQUIRED),
            "{cid}: {out:?}"
        );
    }
}
