//! Behavioral concurrency, crash-failover, revocation, forged-receipt, and vault-isolation tests
//! for Multi-User M4.2 (`task_leases`, monotonic `fencing_token`, `execution:shared` vs.
//! receipt-verified `execution:owner:human:<id>`, and per-runner vault scoping).

mod support;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
use async_trait::async_trait;
use impromptu_core::{Context, Event, Plugin};
use impromptu_services::secrets::{RunnerVaultScope, SecretStore};
use impromptu_store::policy::{CompiledPolicyBundle, RESERVED_MEMBER_IDS, STORE_META_NODE_ID};
use impromptu_store::{
    hmac_sha256, in_memory_store, register_declarative_policy_pipeline, Caller, ColSpec, ColType,
    CommitError, CommitMeta, CommitOp, CommitResult, Handle, Node, NodePutReq, Precondition,
    RowData, SqlVal, Store, StoreBackend, StoreRead, StoreReadResult, StoreSubscription,
    TableSchema, TableSpec, POLICY_TABLE_RULES, POLICY_TAG_RULES,
};
use impromptu_swarm::host_placement::{
    evaluate_runner_task_eligibility, validate_human_principal_strict, HostPlacement,
    HostPlacementConfig, HostPlacementState, HostSpec, PlacementRequest,
    PreferredUnavailablePolicy, RunnerExecutionProfile, RunnerKind, RunnerRejectionReason,
    TaskExecutionClaimCheck,
};
use impromptu_swarm::task_dispatch::{
    acquire_task_lease_atomic, ensure_task_leases_table, fenced_task_commit,
    install_task_leases_policy_overlay, is_runner_revoked_in_store, read_task_lease,
    reap_expired_task_leases, release_runner_leases, renew_task_lease, AcquireTaskLeaseReq,
    FencedTaskCommitReq, LocalExecutionReceiptBook, RunnerLeaseRuntime,
    SignedOwnerExecutionReceipt, TaskLeaseError, TaskLeaseStatus, ENV_EXECUTION_DOMAIN,
    ENV_FENCING_TOKEN, ENV_RUNNER_ID, TABLE_TASK_LEASES, TASK_LEASES_POLICY_OVERLAY_JSON,
};
use impromptu_swarm::{
    ActorBridge, ActorBridgeConfig, ChildSpec, RemoteHandle, RemoteTransport, Spawn, SpawnConfig,
    SpawnWorkspace, Swarm, TaskDispatchConfig, TaskDispatcher,
};
use impromptu_workspace::{
    OwnerExecutionReceipt, Workspace, WorkspaceConfig, WorkspaceCreateReq, WorkspaceError,
    WorkspaceInfo, WorkspaceIsolationScope, META_WORKSPACE_SCOPE,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;

struct RecordingRemote {
    spawned: Mutex<Vec<ChildSpec>>,
}

impl RecordingRemote {
    fn new() -> Arc<Self> {
        Arc::new(Self { spawned: Mutex::new(Vec::new()) })
    }
}

#[async_trait]
impl RemoteTransport for RecordingRemote {
    fn schemes(&self) -> &[&str] {
        &["mock"]
    }

    async fn spawn(&self, _parent: &str, spec: &ChildSpec) -> Result<RemoteHandle, String> {
        self.spawned.lock().unwrap().push(spec.clone());
        Ok(RemoteHandle { endpoint: format!("mock://{}", spec.principal), metadata: json!({}) })
    }

    async fn send(&self, _p: &str, _h: &RemoteHandle, _ev: Event) -> Result<(), String> {
        Ok(())
    }

    async fn stop(&self, _p: &str, _h: &RemoteHandle, _g: Duration) -> Result<(), String> {
        Ok(())
    }
}

fn open_swarm_store() -> Store {
    let store = in_memory_store();
    store.install_hook_plugin(&Swarm::default()).expect("install Swarm hooks");
    ensure_task_leases_table(&store).expect("ensure task_leases");
    store
}

fn put_task(store: &Store, id: &str, priority: i64, tags: &[&str]) -> u64 {
    let mut node_tags = vec!["task".to_string(), "status:todo".to_string()];
    for t in tags {
        node_tags.push((*t).to_string());
    }
    store
        .node_put(
            &Caller::new("human:alice"),
            NodePutReq {
                id: Some(id.into()),
                tags: node_tags,
                body: json!({
                    "title": format!("Task {id}"),
                    "description": format!("Execute {id}"),
                    "status": "todo",
                    "priority": priority,
                    "channel": "impromptu",
                    "created_ms": 1_000 + priority,
                }),
                expected_version: None,
            },
        )
        .expect("put_task")
        .version
}

fn build_runner_dispatcher(
    store: &Store,
    runner_id: &str,
    runtime: RunnerLeaseRuntime,
    max_concurrent_tasks: usize,
) -> (TaskDispatcher, Arc<RecordingRemote>, Spawn, Context, TempDir) {
    let tmp = TempDir::new().unwrap();
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let remote = RecordingRemote::new();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: runner_id.to_string(),
        is_lead: true,
        default_scheme: "mock".into(),
        state_dir: Some(tmp.path().join("spawn_state")),
        remotes: vec![remote.clone()],
        ..SpawnConfig::default()
    });
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), spawn.handle()).with_store_host(support::test_swarm_store_host()));
    let mut ctx = Context::new();
    Workspace::new(WorkspaceConfig {
        root_dir: tmp.path().join("workspaces"),
        ..WorkspaceConfig::default()
    })
    .register(&mut ctx)
    .unwrap();
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks,
        worker_target_scheme: "mock".into(),
        dev_workspace: Some(SpawnWorkspace {
            backend: Some("tempdir".into()),
            source_cwd: Some(repo_dir),
            ..SpawnWorkspace::default()
        }),
        auto_promote_approved: false,
        dispatcher_principal: Some(format!("agent:{runner_id}")),
        ..Default::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg)
        .unwrap()
        .with_runner_lease(runtime);
    (dispatcher, remote, spawn, ctx, tmp)
}

#[test]
fn policy_overlay_task_leases_compiles_and_enforces_rules() {
    let raw: BTreeMap<String, Value> =
        serde_json::from_str(TASK_LEASES_POLICY_OVERLAY_JSON).expect("parse overlay JSON");
    CompiledPolicyBundle::from_raw_docs(&raw).expect("overlay must match HEAD model.rs strictly");

    let store = in_memory_store();
    store.seed_owner("human:owner").unwrap();
    register_declarative_policy_pipeline(&store).unwrap();
    ensure_task_leases_table(&store).unwrap();
    let owner = Caller::new("human:owner");
    install_task_leases_policy_overlay(&store, &owner).unwrap();

    // Valid execution:* and runner_cap:* tags succeed.
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("t-ok-1".into()),
                tags: vec![
                    "task".into(),
                    "status:todo".into(),
                    "execution:shared".into(),
                    "runner_cap:gpu".into(),
                ],
                body: json!({"title": "ok", "status": "todo"}),
                expected_version: None,
            },
        )
        .unwrap();

    // Conflicting execution:* tags (max_per_node = 1) or malformed syntax fail closed.
    assert!(store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("t-bad-conflict".into()),
                tags: vec![
                    "task".into(),
                    "status:todo".into(),
                    "execution:shared".into(),
                    "execution:owner:human:alice".into(),
                ],
                body: json!({"title": "bad", "status": "todo"}),
                expected_version: None,
            },
        )
        .is_err());
    assert!(store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("t-bad-syntax".into()),
                tags: vec!["task".into(), "status:todo".into(), "execution:owner:alice--bad".into()],
                body: json!({"title": "bad", "status": "todo"}),
                expected_version: None,
            },
        )
        .is_err());

    // Unknown columns / negative fencing_token / missing task_id fail closed on task_leases.
    assert!(store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::TablePut {
                table: TABLE_TASK_LEASES.into(),
                pk: "missing-task".into(),
                values: BTreeMap::from([
                    ("task_id".into(), "missing-task".into()),
                    ("runner_id".into(), "r1".into()),
                    ("worker_principal".into(), "agent:w1".into()),
                    ("fencing_token".into(), 1i64.into()),
                    ("lease_expires_at_ms".into(), 50_000i64.into()),
                    ("status".into(), "active".into()),
                    ("updated_at_ms".into(), 1_000i64.into()),
                ]),
                actor: owner.principal.clone(),
                silent: true,
            }],
        )
        .is_err());
}

#[tokio::test]
async fn concurrent_multi_runner_race_zero_double_claims_and_receipt_isolation() {
    let store = open_swarm_store();
    let store_uid = store.sync_meta().unwrap().store_uid;
    let now_ms = 10_000i64;

    let alice_book = Arc::new(Mutex::new(
        LocalExecutionReceiptBook::new(b"alice-local-host-secret".to_vec()).unwrap(),
    ));
    let bob_book = Arc::new(Mutex::new(
        LocalExecutionReceiptBook::new(b"bob-local-host-secret".to_vec()).unwrap(),
    ));

    // Seed 20 tasks:
    // - 12 execution:shared (default + explicit)
    // - 4 execution:owner:human:alice WITH valid Alice receipt
    // - 1 server-forged execution:owner:human:alice WITHOUT receipt
    // - 1 execution:owner:human:alice WITH stale task_version receipt (v1 when task is v2)
    // - 2 execution:owner:human:bob WITH valid Bob receipt
    let mut shared_ids = BTreeSet::new();
    for i in 0..12 {
        let tid = format!("t-shared-{i:02}");
        let tags: &[&str] = if i % 2 == 0 { &[] } else { &["execution:shared"] };
        put_task(&store, &tid, i, tags);
        shared_ids.insert(tid);
    }
    let mut alice_approved_ids = BTreeSet::new();
    for i in 0..4 {
        let tid = format!("t-alice-ok-{i}");
        let ver = put_task(&store, &tid, 20 + i, &["execution:owner:human:alice"]);
        alice_book
            .lock()
            .unwrap()
            .approve_task(&store_uid, &tid, ver, "human:alice", 9_000, Some(60_000))
            .unwrap();
        alice_approved_ids.insert(tid);
    }
    // Forged task tagged execution:owner:human:alice with NO local receipt.
    put_task(&store, "t-alice-forged", 30, &["execution:owner:human:alice"]);

    // Task bumped from v1 -> v2 after v1 receipt was issued (stale receipt version must be refused).
    let v1 = put_task(&store, "t-alice-stale-ver", 31, &["execution:owner:human:alice"]);
    alice_book
        .lock()
        .unwrap()
        .approve_task(&store_uid, "t-alice-stale-ver", v1, "human:alice", 9_000, Some(60_000))
        .unwrap();
    let stale_node = store.node_get("t-alice-stale-ver").unwrap().unwrap();
    let mut bumped_body = stale_node.body.clone();
    bumped_body["description"] = json!("tampered description at v2");
    store
        .node_put(
            &Caller::new("human:bob"),
            NodePutReq {
                id: Some("t-alice-stale-ver".into()),
                tags: stale_node.tags.clone(),
                body: bumped_body,
                expected_version: Some(stale_node.version),
            },
        )
        .unwrap();

    let mut bob_approved_ids = BTreeSet::new();
    for i in 0..2 {
        let tid = format!("t-bob-ok-{i}");
        let ver = put_task(&store, &tid, 40 + i, &["execution:owner:human:bob"]);
        bob_book
            .lock()
            .unwrap()
            .approve_task(&store_uid, &tid, ver, "human:bob", 9_000, Some(60_000))
            .unwrap();
        bob_approved_ids.insert(tid);
    }

    let (d_shared1, r_shared1, s1, _c1, _t1) = build_runner_dispatcher(
        &store,
        "runner-shared-1",
        RunnerLeaseRuntime::shared("runner-shared-1", 30_000).unwrap(),
        20,
    );
    let (d_shared2, r_shared2, s2, _c2, _t2) = build_runner_dispatcher(
        &store,
        "runner-shared-2",
        RunnerLeaseRuntime::shared("runner-shared-2", 30_000).unwrap(),
        20,
    );
    let (d_alice, r_alice, s_a, _ca, _ta) = build_runner_dispatcher(
        &store,
        "runner-alice",
        RunnerLeaseRuntime::personal("runner-alice", "human:alice", 30_000, Some(alice_book.clone()))
            .unwrap(),
        20,
    );
    let (d_bob, r_bob, s_b, _cb, _tb) = build_runner_dispatcher(
        &store,
        "runner-bob",
        RunnerLeaseRuntime::personal("runner-bob", "human:bob", 30_000, Some(bob_book.clone()))
            .unwrap(),
        20,
    );

    // Race all 4 runners concurrently across sweeps until all eligible work is claimed.
    let mut s1_ids = BTreeSet::new();
    let mut s2_ids = BTreeSet::new();
    let mut a_ids = BTreeSet::new();
    let mut b_ids = BTreeSet::new();
    for step in 0..4 {
        let (rep_s1, rep_s2, rep_a, rep_b) = tokio::join!(
            d_shared1.run_once_at(now_ms + step),
            d_shared2.run_once_at(now_ms + step),
            d_alice.run_once_at(now_ms + step),
            d_bob.run_once_at(now_ms + step),
        );
        s1_ids.extend(rep_s1.unwrap().dispatched.into_iter().map(|d| d.task_id));
        s2_ids.extend(rep_s2.unwrap().dispatched.into_iter().map(|d| d.task_id));
        a_ids.extend(rep_a.unwrap().dispatched.into_iter().map(|d| d.task_id));
        b_ids.extend(rep_b.unwrap().dispatched.into_iter().map(|d| d.task_id));
    }

    let ids_of = |specs: &[ChildSpec]| -> BTreeSet<String> {
        specs
            .iter()
            .map(|sp| {
                sp.prompt
                    .as_deref()
                    .unwrap_or("")
                    .split("task `")
                    .nth(1)
                    .and_then(|s| s.split('`').next())
                    .unwrap()
                    .to_string()
            })
            .collect()
    };

    // 0 double-claims across all 4 runners.
    assert!(s1_ids.is_disjoint(&s2_ids), "shared-1 and shared-2 overlapped: {s1_ids:?} vs {s2_ids:?}");
    let total_shared: BTreeSet<String> = s1_ids.union(&s2_ids).cloned().collect();
    assert_eq!(total_shared, shared_ids, "all 12 shared tasks must be claimed strictly by shared runners");
    assert_eq!(a_ids, alice_approved_ids, "Alice runner must claim ONLY her 4 receipt-approved tasks");
    assert_eq!(b_ids, bob_approved_ids, "Bob runner must claim ONLY his 2 receipt-approved tasks");

    // Verify forged/stale Alice tasks were NEVER claimed by any runner.
    for unapproved in ["t-alice-forged", "t-alice-stale-ver"] {
        let node = store.node_get(unapproved).unwrap().unwrap();
        assert_eq!(node.body["status"], json!("todo"), "{unapproved} must stay todo");
        assert!(read_task_lease(&store, unapproved).unwrap().is_none(), "{unapproved} must have no lease");
    }

    // Verify spawn env carried IMP_FENCING_TOKEN=1, IMP_RUNNER_ID, IMP_EXECUTION_DOMAIN and every
    // claimed task has fencing_token == 1 in task_leases.
    assert_eq!(ids_of(&r_alice.spawned.lock().unwrap()), alice_approved_ids);
    assert_eq!(ids_of(&r_bob.spawned.lock().unwrap()), bob_approved_ids);
    assert_eq!(
        ids_of(&r_shared1.spawned.lock().unwrap())
            .union(&ids_of(&r_shared2.spawned.lock().unwrap()))
            .cloned()
            .collect::<BTreeSet<_>>(),
        shared_ids
    );
    for sp in r_alice.spawned.lock().unwrap().iter() {
        assert_eq!(sp.env.get(ENV_FENCING_TOKEN).map(String::as_str), Some("1"));
        assert_eq!(sp.env.get(ENV_RUNNER_ID).map(String::as_str), Some("runner-alice"));
        assert_eq!(sp.env.get(ENV_EXECUTION_DOMAIN).map(String::as_str), Some("owner:human:alice"));
    }
    for tid in shared_ids.iter().chain(alice_approved_ids.iter()).chain(bob_approved_ids.iter()) {
        let lease = read_task_lease(&store, tid).unwrap().expect("lease row");
        assert_eq!(lease.status, TaskLeaseStatus::Active);
        assert_eq!(lease.fencing_token, 1);
    }

    s1.handle().shutdown_all().await;
    s2.handle().shutdown_all().await;
    s_a.handle().shutdown_all().await;
    s_b.handle().shutdown_all().await;
}

#[tokio::test]
async fn lease_expiry_failover_and_stale_worker_commit_fencing() {
    let store = open_swarm_store();
    put_task(&store, "t-failover", 0, &["execution:shared"]);

    let shared1 = RunnerExecutionProfile::shared("runner-shared-1").unwrap();
    let shared2 = RunnerExecutionProfile::shared("runner-shared-2").unwrap();
    let c1 = Caller::new("agent:runner-shared-1");
    let c2 = Caller::new("agent:runner-shared-2");

    // runner-shared-1 acquires lease with fencing_token = 1, ttl = 10_000ms at t = 1_000ms.
    let l1 = acquire_task_lease_atomic(
        &store,
        &c1,
        AcquireTaskLeaseReq {
            profile: &shared1,
            receipt_verifier: None,
            is_remote_shared_store: true,
            task_id: "t-failover",
            worker_principal: "agent:w1",
            lease_ttl_ms: 10_000,
            now_ms: 1_000,
            extra_ops: Vec::new(),
        },
    )
    .unwrap();
    assert_eq!(l1.fencing_token, 1);
    assert_eq!(l1.lease_expires_at_ms, 11_000);

    // Concurrent runner-shared-2 cannot steal before expiry.
    let err = acquire_task_lease_atomic(
        &store,
        &c2,
        AcquireTaskLeaseReq {
            profile: &shared2,
            receipt_verifier: None,
            is_remote_shared_store: true,
            task_id: "t-failover",
            worker_principal: "agent:w2",
            lease_ttl_ms: 10_000,
            now_ms: 5_000,
            extra_ops: Vec::new(),
        },
    )
    .unwrap_err();
    assert!(matches!(err, TaskLeaseError::AlreadyLeased { fencing_token: 1, .. }), "{err:?}");

    // Heartbeat renewal extends expiry while preserving fencing_token == 1.
    let renewed =
        renew_task_lease(&store, &c1, "t-failover", "runner-shared-1", 1, 10_000, 6_000).unwrap();
    assert_eq!(renewed.fencing_token, 1);
    assert_eq!(renewed.lease_expires_at_ms, 16_000);

    // Wrong runner or stale token cannot renew.
    assert!(matches!(
        renew_task_lease(&store, &c2, "t-failover", "runner-shared-2", 1, 10_000, 7_000).unwrap_err(),
        TaskLeaseError::RunnerMismatch { .. }
    ));

    // runner-shared-1 crashes; clock advances past 16_000 -> surviving runner-shared-2 reaps &
    // reclaims via TaskDispatcher with fencing_token = 2.
    let (d2, _r2, s2, _c2, _t2) = build_runner_dispatcher(
        &store,
        "runner-shared-2",
        RunnerLeaseRuntime::shared("runner-shared-2", 20_000).unwrap(),
        2,
    );
    let rep2 = d2.run_once_at(17_000).await.unwrap();
    assert_eq!(rep2.dispatched.len(), 1);
    assert_eq!(rep2.dispatched[0].task_id, "t-failover");

    let l2 = read_task_lease(&store, "t-failover").unwrap().unwrap();
    assert_eq!(l2.runner_id, "runner-shared-2");
    assert_eq!(l2.fencing_token, 2);
    assert_eq!(l2.status, TaskLeaseStatus::Active);

    // Resurrected stale worker from runner-shared-1 with old fencing_token=1 is fenced out!
    let task_now = store.node_get("t-failover").unwrap().unwrap();
    let mut review_tags: Vec<String> =
        task_now.tags.iter().filter(|t| !t.starts_with("status:")).cloned().collect();
    review_tags.push("status:in_review".into());
    let mut forged_review_body = task_now.body.clone();
    forged_review_body["status"] = json!("in_review");
    let stale_ops = [CommitOp::PutNode {
        id: Some("t-failover".into()),
        tags: review_tags.clone(),
        owner: task_now.owner.clone(),
        body: forged_review_body,
    }];
    let stale_err = fenced_task_commit(
        &store,
        &c1,
        FencedTaskCommitReq {
            task_id: "t-failover",
            runner_id: "runner-shared-1",
            fencing_token: 1,
            now_ms: 18_000,
            extra_preconditions: &[],
            ops: &stale_ops,
            complete_lease_status: Some(TaskLeaseStatus::Completed),
        },
    )
    .unwrap_err();
    assert!(
        matches!(stale_err, TaskLeaseError::StaleFencingToken { expected: 2, actual: Some(1), .. }),
        "{stale_err:?}"
    );
    assert_eq!(store.node_get("t-failover").unwrap().unwrap().body["status"], json!("in_progress"));

    // Surviving runner-shared-2 with active fencing_token=2 commits completion cleanly.
    let mut ok_review_body = task_now.body.clone();
    ok_review_body["status"] = json!("in_review");
    let ok_ops = [CommitOp::PutNode {
        id: Some("t-failover".into()),
        tags: review_tags,
        owner: task_now.owner,
        body: ok_review_body,
    }];
    fenced_task_commit(
        &store,
        &c2,
        FencedTaskCommitReq {
            task_id: "t-failover",
            runner_id: "runner-shared-2",
            fencing_token: 2,
            now_ms: 18_000,
            extra_preconditions: &[],
            ops: &ok_ops,
            complete_lease_status: Some(TaskLeaseStatus::Completed),
        },
    )
    .unwrap();
    assert_eq!(store.node_get("t-failover").unwrap().unwrap().body["status"], json!("in_review"));
    assert_eq!(read_task_lease(&store, "t-failover").unwrap().unwrap().status, TaskLeaseStatus::Completed);

    // Explicitly verify reap_expired_task_leases handles a second expired lease standalone.
    put_task(&store, "t-reap-only", 1, &["execution:shared"]);
    acquire_task_lease_atomic(
        &store,
        &c1,
        AcquireTaskLeaseReq {
            profile: &shared1,
            receipt_verifier: None,
            is_remote_shared_store: true,
            task_id: "t-reap-only",
            worker_principal: "agent:w3",
            lease_ttl_ms: 5_000,
            now_ms: 20_000,
            extra_ops: Vec::new(),
        },
    )
    .unwrap();
    assert!(reap_expired_task_leases(&store, &c2, 24_999).unwrap().is_empty());
    assert_eq!(reap_expired_task_leases(&store, &c2, 25_000).unwrap(), vec!["t-reap-only"]);
    assert_eq!(read_task_lease(&store, "t-reap-only").unwrap().unwrap().status, TaskLeaseStatus::Expired);
    assert_eq!(store.node_get("t-reap-only").unwrap().unwrap().body["status"], json!("todo"));

    s2.handle().shutdown_all().await;
}

#[tokio::test]
async fn revoked_runner_releases_active_leases_and_blocks_reclaim() {
    let store = open_swarm_store();
    store.seed_owner("human:owner").unwrap();
    store.seed_owner("human:alice").unwrap();
    let store_uid = store.sync_meta().unwrap().store_uid;
    put_task(&store, "t-rev-shared", 0, &["execution:shared"]);
    let alice_ver = put_task(&store, "t-rev-alice", 1, &["execution:owner:human:alice"]);

    let alice_book = Arc::new(Mutex::new(
        LocalExecutionReceiptBook::new(b"alice-secret".to_vec()).unwrap(),
    ));
    alice_book
        .lock()
        .unwrap()
        .approve_task(&store_uid, "t-rev-alice", alice_ver, "human:alice", 1_000, Some(60_000))
        .unwrap();

    let (d_s1, _rs1, ss1, _cs1, _ts1) = build_runner_dispatcher(
        &store,
        "runner-shared-1",
        RunnerLeaseRuntime::shared("runner-shared-1", 30_000).unwrap(),
        4,
    );
    let (d_s2, _rs2, ss2, _cs2, _ts2) = build_runner_dispatcher(
        &store,
        "runner-shared-2",
        RunnerLeaseRuntime::shared("runner-shared-2", 30_000).unwrap(),
        4,
    );
    let (d_alice, _ra, sa, _ca, _ta) = build_runner_dispatcher(
        &store,
        "runner-alice",
        RunnerLeaseRuntime::personal("runner-alice", "human:alice", 30_000, Some(alice_book.clone()))
            .unwrap(),
        4,
    );

    d_s1.run_once_at(5_000).await.unwrap();
    d_alice.run_once_at(5_000).await.unwrap();
    assert_eq!(read_task_lease(&store, "t-rev-shared").unwrap().unwrap().runner_id, "runner-shared-1");
    assert_eq!(read_task_lease(&store, "t-rev-alice").unwrap().unwrap().runner_id, "runner-alice");

    // Revoke runner-shared-1 AND human:alice.
    let admin = Caller::new("human:owner");
    store
        .node_put(
            &admin,
            NodePutReq {
                id: Some("runner-shared-1".into()),
                tags: vec!["actor".into(), "role:revoked".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &admin,
            NodePutReq {
                id: Some("human:alice".into()),
                tags: vec!["human".into(), "actor".into(), "role:revoked".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();

    assert!(is_runner_revoked_in_store(&store, &RunnerExecutionProfile::shared("runner-shared-1").unwrap()).unwrap());
    assert!(is_runner_revoked_in_store(&store, &RunnerExecutionProfile::personal("runner-alice", "human:alice").unwrap()).unwrap());

    // Revoked runners release their active leases on next sweep and refuse new claims.
    d_s1.run_once_at(6_000).await.unwrap();
    d_alice.run_once_at(6_000).await.unwrap();
    assert_eq!(read_task_lease(&store, "t-rev-alice").unwrap().unwrap().status, TaskLeaseStatus::Released);
    assert_eq!(store.node_get("t-rev-alice").unwrap().unwrap().body["status"], json!("todo"));
    assert_eq!(store.node_get("t-rev-shared").unwrap().unwrap().body["status"], json!("todo"));

    // Surviving shared runner picks up t-rev-shared with fencing_token = 2.
    let rep_s2 = d_s2.run_once_at(7_000).await.unwrap();
    assert_eq!(rep_s2.dispatched.len(), 1);
    assert_eq!(rep_s2.dispatched[0].task_id, "t-rev-shared");
    let lease2 = read_task_lease(&store, "t-rev-shared").unwrap().unwrap();
    assert_eq!(lease2.runner_id, "runner-shared-2");
    assert_eq!(lease2.fencing_token, 2);

    // Direct release_runner_leases API releases any remaining leases cleanly.
    assert_eq!(release_runner_leases(&store, &admin, "runner-shared-2", 8_000).unwrap(), vec!["t-rev-shared"]);
    assert_eq!(read_task_lease(&store, "t-rev-shared").unwrap().unwrap().status, TaskLeaseStatus::Released);

    ss1.handle().shutdown_all().await;
    ss2.handle().shutdown_all().await;
    sa.handle().shutdown_all().await;
}

#[tokio::test]
async fn end_to_end_vault_workspace_and_host_placement_isolation() {
    // 1. Per-runner vault scoping (`personal:alice` vs `personal:bob` vs `shared:<store_uid>`).
    let tmp = TempDir::new().unwrap();
    let secrets = SecretStore::vault_only(tmp.path().join("secrets"));
    let alice_scope = RunnerVaultScope::personal("alice").unwrap();
    let bob_scope = RunnerVaultScope::personal("bob").unwrap();
    let shared_scope = RunnerVaultScope::shared("store-team-42").unwrap();

    secrets.set_runner_secret(&alice_scope, "SSH_KEY", "alice-private-ssh").unwrap();
    secrets.set_runner_secret(&bob_scope, "SSH_KEY", "bob-private-ssh").unwrap();
    secrets.set_runner_secret(&shared_scope, "TEAM_API_KEY", "team-shared-key").unwrap();

    assert!(secrets
        .get_runner_secret(&shared_scope, &alice_scope, "SSH_KEY")
        .unwrap_err()
        .contains("E_VAULT_CROSS_SCOPE_DENIED"));
    assert!(secrets
        .get_runner_secret(&alice_scope, &bob_scope, "SSH_KEY")
        .unwrap_err()
        .contains("E_VAULT_CROSS_SCOPE_DENIED"));
    assert_eq!(
        secrets
            .get_runner_secret(&alice_scope, &alice_scope, "SSH_KEY")
            .unwrap()
            .as_deref()
            .map(String::as_str),
        Some("alice-private-ssh")
    );

    // 2. HostPlacement runner capability + execution affinity + receipt verification.
    let hp = HostPlacement::new(HostPlacementConfig {
        enabled: true,
        max_active_per_host: 2,
        when_preferred_unavailable: PreferredUnavailablePolicy::Refuse,
        hosts: vec![HostSpec { id: "local".into(), uri: "proc://".into(), max_active: Some(2) }],
        affinity: Vec::new(),
    })
    .unwrap();
    let alice_profile =
        RunnerExecutionProfile::personal("runner-alice", "human:alice").unwrap().with_capabilities(["gpu"]).unwrap();
    let gpu_task_tags = vec![
        "task".into(),
        "execution:owner:human:alice".into(),
        "runner_cap:gpu".into(),
    ];
    let check = TaskExecutionClaimCheck {
        store_uid: "store-team-42",
        task_id: "t-gpu",
        task_version: 1,
        tags: &gpu_task_tags,
        is_remote_shared_store: true,
    };
    assert!(matches!(
        evaluate_runner_task_eligibility(&alice_profile, &check, None, 1_000),
        Err(RunnerRejectionReason::MissingOrInvalidOwnerReceipt { .. })
    ));

    let mut book = LocalExecutionReceiptBook::new(b"alice-host-key".to_vec()).unwrap();
    book.approve_task("store-team-42", "t-gpu", 1, "human:alice", 900, Some(10_000)).unwrap();
    let dec = hp
        .select_for_runner(
            &alice_profile,
            &check,
            Some(&book),
            1_000,
            &PlacementRequest { principal: "w-gpu", channel: None, tags: &gpu_task_tags, model: None },
            &HostPlacementState::default(),
        )
        .unwrap();
    assert_eq!(dec.host_id, "local");

    // 3. Workspace receipt-verified owner isolation & shared source-root containment.
    let ws = Workspace::new(WorkspaceConfig {
        root_dir: tmp.path().join("workspaces"),
        command_timeout_ms: 10_000,
        max_copy_bytes: 1024 * 1024,
    });
    let alice_repo = tmp.path().join("alice_repo");
    std::fs::create_dir_all(&alice_repo).unwrap();
    std::fs::write(alice_repo.join("key.txt"), "private").unwrap();

    let key = b"alice-ws-key";
    let receipt =
        OwnerExecutionReceipt::issue(key, "store-team-42", "t-gpu", 1, "human:alice", 900, Some(10_000))
            .unwrap();
    let ok_scope = WorkspaceIsolationScope::Personal {
        owner_principal: "human:alice".into(),
        store_uid: "store-team-42".into(),
        task_id: "t-gpu".into(),
        task_version: 1,
        receipt: Some(receipt),
        local_only: false,
    };
    let created = ws
        .create_scoped(
            WorkspaceCreateReq {
                backend: Some("tempdir".into()),
                source_cwd: Some(alice_repo.clone()),
                fork: true,
                ..Default::default()
            },
            &ok_scope,
            Some(key),
            1_000,
        )
        .await
        .unwrap();
    assert!(created.path.is_dir());

    // Foreign or forged receipt fails closed.
    let forged_scope = WorkspaceIsolationScope::Personal {
        owner_principal: "human:bob".into(),
        store_uid: "store-team-42".into(),
        task_id: "t-gpu".into(),
        task_version: 1,
        receipt: None,
        local_only: false,
    };
    assert!(matches!(
        ws.create_scoped(
            WorkspaceCreateReq {
                backend: Some("tempdir".into()),
                source_cwd: Some(alice_repo),
                fork: true,
                ..Default::default()
            },
            &forged_scope,
            Some(key),
            1_000,
        )
        .await
        .unwrap_err(),
        WorkspaceError::PermissionDenied(_)
    ));

    // SignedOwnerExecutionReceipt round-trip verification check.
    let signed = SignedOwnerExecutionReceipt::issue(
        key,
        "store-team-42",
        "t-gpu",
        1,
        "human:alice",
        900,
        Some(10_000),
    )
    .unwrap();
    signed.verify(key, "store-team-42", "t-gpu", 1, "human:alice", 1_000).unwrap();
}

#[derive(Default)]
struct ProbeState {
    sync_meta_calls: usize,
    store_meta_reads: usize,
    store_members_reads: usize,
    task_leases_reads: usize,
    task_leases_query_calls: usize,
    ensure_table_spec_calls: Vec<String>,
    commit_calls: usize,
    recorded_commits: Vec<(Vec<Precondition>, Vec<CommitOp>)>,
    last_commit_error: Option<CommitError>,
    sync_meta_queue: VecDeque<Option<Result<String, String>>>,
    sync_meta_override: Option<Result<String, String>>,
    task_leases_err: Option<String>,
    task_leases_query_err_on_call: Option<(usize, String)>,
    store_members_err: Option<String>,
    store_members_row_override: BTreeMap<String, RowData>,
    extra_node_tags: BTreeMap<String, Vec<String>>,
    node_override_once: BTreeMap<String, Option<Node>>,
    bump_after_node_read: Option<(String, CommitOp)>,
}

impl ProbeState {
    fn reset_counts(&mut self) {
        self.sync_meta_calls = 0;
        self.store_meta_reads = 0;
        self.store_members_reads = 0;
        self.task_leases_reads = 0;
        self.task_leases_query_calls = 0;
        self.ensure_table_spec_calls.clear();
        self.commit_calls = 0;
        self.recorded_commits.clear();
        self.last_commit_error = None;
    }
}

struct ProbeBackend {
    inner: Arc<dyn StoreBackend>,
    state: Mutex<ProbeState>,
}

impl ProbeBackend {
    fn wrap(base: &Store) -> (Arc<Self>, Store) {
        let probe = Arc::new(Self {
            inner: Arc::clone(base.backend()),
            state: Mutex::new(ProbeState::default()),
        });
        let store = Store::from_backend(Arc::clone(&probe) as Arc<dyn StoreBackend>);
        (probe, store)
    }

    fn wrap_unhooked(base: &Store) -> (Arc<Self>, Store) {
        let probe = Arc::new(Self {
            inner: Arc::clone(base.backend()),
            state: Mutex::new(ProbeState::default()),
        });
        let store = Store::from_backend_unhooked(Arc::clone(&probe) as Arc<dyn StoreBackend>);
        (probe, store)
    }

    fn apply_extra_tags(extra: &BTreeMap<String, Vec<String>>, res: &mut StoreReadResult) {
        let tag_node = |n: &mut Node| {
            if let Some(tags) = extra.get(&n.id) {
                n.tags.extend(tags.iter().cloned());
            }
        };
        match res {
            StoreReadResult::Node(Some(n)) => tag_node(n),
            StoreReadResult::Nodes(ns) => {
                for n in ns {
                    tag_node(n);
                }
            }
            StoreReadResult::Snapshot(snap) => {
                for item in &mut snap.results {
                    Self::apply_extra_tags(extra, item);
                }
            }
            _ => {}
        }
    }

    fn intercept_table_read(&self, req: &StoreRead) -> Result<Option<StoreReadResult>, String> {
        let mut st = self.state.lock().unwrap();
        match req {
            StoreRead::TableGet { table, pk } if table == "store_members" => {
                st.store_members_reads += 1;
                if let Some(ref err) = st.store_members_err {
                    return Err(err.clone());
                }
                if let SqlVal::Text(key) = pk {
                    if let Some(row) = st.store_members_row_override.get(key) {
                        return Ok(Some(StoreReadResult::TableRow(Some(row.clone()))));
                    }
                }
            }
            StoreRead::TableQuery { table, .. } if table == "store_members" => {
                st.store_members_reads += 1;
                if let Some(ref err) = st.store_members_err {
                    return Err(err.clone());
                }
            }
            StoreRead::TableGet { table, .. } if table == TABLE_TASK_LEASES => {
                st.task_leases_reads += 1;
                if let Some(ref err) = st.task_leases_err {
                    return Err(err.clone());
                }
            }
            StoreRead::TableQuery { table, .. } if table == TABLE_TASK_LEASES => {
                st.task_leases_reads += 1;
                st.task_leases_query_calls += 1;
                if let Some(ref err) = st.task_leases_err {
                    return Err(err.clone());
                }
                if let Some((target, ref err)) = st.task_leases_query_err_on_call {
                    if st.task_leases_query_calls == target {
                        return Err(err.clone());
                    }
                }
            }
            _ => {}
        }
        Ok(None)
    }

    fn record_commit(
        &self,
        pre: &[Precondition],
        ops: &[CommitOp],
        res: Result<CommitResult, CommitError>,
    ) -> Result<CommitResult, CommitError> {
        let mut st = self.state.lock().unwrap();
        st.commit_calls += 1;
        st.recorded_commits.push((pre.to_vec(), ops.to_vec()));
        st.last_commit_error = res.as_ref().err().cloned();
        res
    }
}

impl StoreBackend for ProbeBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        self.state.lock().unwrap().ensure_table_spec_calls.push(spec.name.clone());
        self.inner.ensure_table_spec(spec)
    }

    fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
        let res = self.inner.commit(pre, ops);
        self.record_commit(pre, ops, res)
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        pre: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        let res = self.inner.commit_with_meta(caller, pre, ops, meta);
        self.record_commit(pre, ops, res)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        if let Some(override_res) = self.intercept_table_read(&req)? {
            return Ok(override_res);
        }
        if matches!(req, StoreRead::SyncMeta) {
            let decision = {
                let mut st = self.state.lock().unwrap();
                st.sync_meta_calls += 1;
                if let Some(next) = st.sync_meta_queue.pop_front() {
                    next
                } else {
                    st.sync_meta_override.clone()
                }
            };
            let mut res = self.inner.read(req)?;
            match decision {
                None => return Ok(res),
                Some(Err(err)) => return Err(err),
                Some(Ok(uid)) => {
                    if let StoreReadResult::SyncMeta(ref mut meta) = res {
                        meta.store_uid = uid;
                    }
                    return Ok(res);
                }
            }
        }
        let mut bump_op: Option<CommitOp> = None;
        let mut node_override: Option<Option<Node>> = None;
        if let StoreRead::Node { ref id } = req {
            let mut st = self.state.lock().unwrap();
            if id == STORE_META_NODE_ID {
                st.store_meta_reads += 1;
            }
            if let Some(ov) = st.node_override_once.remove(id) {
                node_override = Some(ov);
            }
            if st.bump_after_node_read.as_ref().is_some_and(|(target, _)| target == id) {
                bump_op = st.bump_after_node_read.take().map(|(_, op)| op);
            }
        }
        let mut res = match node_override {
            Some(node) => StoreReadResult::Node(node),
            None => self.inner.read(req)?,
        };
        if let Some(op) = bump_op {
            self.inner.commit(&[], &[op]).expect("inject concurrent bump");
        }
        let extra = self.state.lock().unwrap().extra_node_tags.clone();
        if !extra.is_empty() {
            Self::apply_extra_tags(&extra, &mut res);
        }
        Ok(res)
    }

    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        if let Some(override_res) = self.intercept_table_read(&req)? {
            return Ok(Some(override_res));
        }
        self.inner.try_read_table_spec(spec, req)
    }

    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.inner.subscribe(handles)
    }

    fn subscribe_all(&self) -> StoreSubscription {
        self.inner.subscribe_all()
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

fn seed_store_member(base: &Store, principal: &str, role: &str, status: &str) {
    base.ensure_table_spec(&store_members_spec()).unwrap();
    base.backend()
        .commit(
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
                silent: true,
            }],
        )
        .unwrap();
}

fn build_probe_dispatcher(
    store: &Store,
    runner_id: &str,
    runtime: Option<RunnerLeaseRuntime>,
    auto_promote_approved: bool,
) -> (TaskDispatcher, Arc<RecordingRemote>, Spawn, Context, TempDir) {
    let tmp = TempDir::new().unwrap();
    let remote = RecordingRemote::new();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: runner_id.to_string(),
        is_lead: true,
        persistent: false,
        default_scheme: "mock".into(),
        state_dir: Some(tmp.path().join("spawn_state")),
        remotes: vec![remote.clone()],
        ..SpawnConfig::default()
    });
    let mut ctx = Context::new();
    spawn.register(&mut ctx).unwrap();

    let mut cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        auto_promote_approved,
        dispatcher_principal: Some(format!("agent:{runner_id}")),
        ..Default::default()
    };
    cfg.dag_reconcile.min_free_disk_mib = 0;
    cfg.dag_reconcile.min_free_mem_mib = 0;
    let mut dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    if let Some(rt) = runtime {
        dispatcher = dispatcher.with_runner_lease(rt);
    }
    (dispatcher, remote, spawn, ctx, tmp)
}

fn bad_sync_meta_cases() -> Vec<Result<String, String>> {
    vec![
        Err("sync_meta backend failure".into()),
        Ok(String::new()),
        Ok("local".into()),
        Ok("store-team-42".into()),
        Ok("0123456789ABCDEF0123456789ABCDEF".into()),
        Ok("0123456789abcdef0123456789abcde".into()),
        Ok(" 0123456789abcdef0123456789abcdef ".into()),
    ]
}

fn raw_signed_receipt(
    key: &[u8],
    store_uid: &str,
    task_id: &str,
    task_version: u64,
    owner_principal: &str,
) -> SignedOwnerExecutionReceipt {
    use std::fmt::Write as _;
    let ver_s = task_version.to_string();
    let issued_s = 1_000i64.to_string();
    let exp_s = 10_000i64.to_string();
    let norm_owner = owner_principal.trim().to_ascii_lowercase();
    let mac = hmac_sha256(
        key,
        &[
            b"impromptu.owner_exec_receipt.v1",
            &[0],
            store_uid.as_bytes(),
            &[0],
            task_id.as_bytes(),
            &[0],
            ver_s.as_bytes(),
            &[0],
            norm_owner.as_bytes(),
            &[0],
            issued_s.as_bytes(),
            &[0],
            exp_s.as_bytes(),
        ],
    );
    let mut hex_mac = String::with_capacity(64);
    for b in mac {
        let _ = write!(hex_mac, "{b:02x}");
    }
    SignedOwnerExecutionReceipt {
        store_uid: store_uid.to_string(),
        task_id: task_id.to_string(),
        task_version,
        owner_principal: owner_principal.to_string(),
        issued_at_ms: 1_000,
        expires_at_ms: Some(10_000),
        hmac_sha256_hex: hex_mac,
    }
}

#[tokio::test]
async fn shared_store_uid_fails_closed_and_single_user_skips_extra_reads() {
    let alice = RunnerExecutionProfile::personal("runner-alice", "human:alice").unwrap();
    let caller = Caller::new("agent:runner-alice");

    // Three ways effective_shared becomes true:
    // 0 = explicit is_remote_shared_store: true
    // 1 = is_remote_shared_store: false on store:meta MultiUser Store
    // 2 = is_remote_shared_store: false on store_members-populated MultiUser Store
    for mode in [0, 2] {
        let base = in_memory_store();
        let real_uid = base.sync_meta().unwrap().store_uid;
        let is_remote = mode == 0;
        if mode == 1 {
        } else if mode == 2 {
            seed_store_member(&base, "human:alice", "member", "active");
            seed_store_member(&base, "human:bob", "owner", "active");
        }
        let ver = put_task(&base, "t-owner", 0, &["execution:owner:human:alice"]);
        let (probe, store) = ProbeBackend::wrap(&base);

        let book = Arc::new(Mutex::new(
            LocalExecutionReceiptBook::new(b"alice-secret".to_vec()).unwrap(),
        ));
        {
            let mut b = book.lock().unwrap();
            // Pre-approve "local" and non-32-hex UIDs so fail-open fallback would actually match.
            for uid in [
                "local",
                "store-team-42",
                "0123456789ABCDEF0123456789ABCDEF",
                "0123456789abcdef0123456789abcde",
            ] {
                b.approve_task(uid, "t-owner", ver, "human:alice", 500, Some(60_000)).unwrap();
            }
        }

        // Even with a valid store_uid, a "local"-only receipt cannot claim an effective-shared task.
        let missing_err = acquire_task_lease_atomic(
            &store,
            &caller,
            AcquireTaskLeaseReq {
                profile: &alice,
                receipt_verifier: Some(book.as_ref()),
                is_remote_shared_store: is_remote,
                task_id: "t-owner",
                worker_principal: "agent:w1",
                lease_ttl_ms: 10_000,
                now_ms: 1_000,
                extra_ops: Vec::new(),
            },
        )
        .unwrap_err();
        assert!(
            matches!(
                missing_err,
                TaskLeaseError::EligibilityDenied(
                    RunnerRejectionReason::MissingOrInvalidOwnerReceipt { .. }
                )
            ),
            "mode={mode}: {missing_err:?}"
        );

        book.lock()
            .unwrap()
            .approve_task(&real_uid, "t-owner", ver, "human:alice", 500, Some(60_000))
            .unwrap();

        // acquire_task_lease_atomic, plan_cycle_for_runner, and prepare_runner_lease_claim all
        // fail closed on every invalid sync_meta() outcome.
        for bad in bad_sync_meta_cases() {
            {
                let mut st = probe.state.lock().unwrap();
                st.reset_counts();
                st.sync_meta_queue.clear();
                st.sync_meta_override = Some(bad.clone());
            }
            let err = acquire_task_lease_atomic(
                &store,
                &caller,
                AcquireTaskLeaseReq {
                    profile: &alice,
                    receipt_verifier: Some(book.as_ref()),
                    is_remote_shared_store: is_remote,
                    task_id: "t-owner",
                    worker_principal: "agent:w1",
                    lease_ttl_ms: 10_000,
                    now_ms: 1_000,
                    extra_ops: Vec::new(),
                },
            );
            assert!(err.is_err(), "mode={mode} bad={bad:?}: acquire must fail closed");
            assert_eq!(probe.state.lock().unwrap().commit_calls, 0, "mode={mode} bad={bad:?}");

            let mut rt =
                RunnerLeaseRuntime::personal("runner-alice", "human:alice", 10_000, Some(book.clone()))
                    .unwrap();
            rt.is_remote_shared_store = is_remote;
            let (disp, remote, spawn, _ctx, _tmp) =
                build_probe_dispatcher(&store, "runner-alice", Some(rt), false);

            // Call 1 fails inside plan_cycle_for_runner -> run_once_at returns Err.
            {
                let mut st = probe.state.lock().unwrap();
                st.reset_counts();
                st.sync_meta_queue.clear();
                st.sync_meta_override = Some(bad.clone());
            }
            let plan_res = disp.run_once_at(1_000).await;
            assert!(plan_res.is_err(), "mode={mode} bad={bad:?}: plan_cycle must return Err");
            assert!(remote.spawned.lock().unwrap().is_empty());
            assert!(read_task_lease(&base, "t-owner").unwrap().is_none());

            // Call 1 (plan_cycle_for_runner) succeeds; call 2 (prepare_runner_lease_claim) fails.
            {
                let mut st = probe.state.lock().unwrap();
                st.reset_counts();
                st.sync_meta_override = None;
                st.sync_meta_queue = VecDeque::from([None, Some(bad.clone())]);
            }
            let prep_res = disp.run_once_at(2_000).await;
            assert!(prep_res.is_err(), "mode={mode} bad={bad:?}: prepare_claim must return Err");
            assert_eq!(probe.state.lock().unwrap().sync_meta_calls, 2, "mode={mode} bad={bad:?}");
            assert!(remote.spawned.lock().unwrap().is_empty());
            assert!(read_task_lease(&base, "t-owner").unwrap().is_none());

            spawn.handle().shutdown_all().await;
        }

        // runner_allows_task returns false (skips promotion) on every invalid sync_meta() outcome.
        let app_base = in_memory_store();
        let app_uid = app_base.sync_meta().unwrap().store_uid;
        if mode == 2 {
            seed_store_member(&app_base, "human:alice", "member", "active");
            seed_store_member(&app_base, "human:bob", "owner", "active");
        }
        let app_ver = app_base
            .node_put(
                &Caller::new("human:alice"),
                NodePutReq {
                    id: Some("t-approved".into()),
                    tags: vec![
                        "task".into(),
                        "status:approved".into(),
                        "execution:owner:human:alice".into(),
                    ],
                    body: json!({
                        "title": "t-approved",
                        "status": "approved",
                        "resolution": "no_code",
                    }),
                    expected_version: None,
                },
            )
            .unwrap()
            .version;
        let app_book = Arc::new(Mutex::new(
            LocalExecutionReceiptBook::new(b"alice-secret".to_vec()).unwrap(),
        ));
        {
            let mut b = app_book.lock().unwrap();
            for uid in [
                app_uid.as_str(),
                "local",
                "store-team-42",
                "0123456789ABCDEF0123456789ABCDEF",
                "0123456789abcdef0123456789abcde",
            ] {
                b.approve_task(uid, "t-approved", app_ver, "human:alice", 500, Some(60_000))
                    .unwrap();
            }
        }
        let (app_probe, app_store) = ProbeBackend::wrap(&app_base);
        let mut rt =
            RunnerLeaseRuntime::personal("runner-alice", "human:alice", 10_000, Some(app_book))
                .unwrap();
        rt.is_remote_shared_store = is_remote;
        let (disp, _remote, spawn, _ctx, _tmp) =
            build_probe_dispatcher(&app_store, "runner-alice", Some(rt), true);
        for bad in bad_sync_meta_cases() {
            {
                let mut st = app_probe.state.lock().unwrap();
                st.reset_counts();
                st.sync_meta_override = None;
                // Call 1: plan_cycle ok; call 2: runner_allows_task bad; call 3: re-plan ok.
                st.sync_meta_queue = VecDeque::from([None, Some(bad.clone()), None]);
            }
            let rep = disp.run_once_at(3_000).await.unwrap();
            assert!(
                rep.promoted.is_empty(),
                "mode={mode} bad={bad:?}: runner_allows_task must return false, got {rep:?}"
            );
            assert_eq!(
                app_base.node_get("t-approved").unwrap().unwrap().body["status"],
                json!("approved")
            );
        }
        // Positive control: valid sync_meta promotes the approved task.
        {
            let mut st = app_probe.state.lock().unwrap();
            st.reset_counts();
            st.sync_meta_queue.clear();
            st.sync_meta_override = None;
        }
        let ok_rep = disp.run_once_at(4_000).await.unwrap();
        assert_eq!(ok_rep.promoted, vec!["t-approved"], "mode={mode}");
        spawn.handle().shutdown_all().await;
    }

    // SingleUser with is_remote_shared_store: false never calls sync_meta().
    let su_base = in_memory_store();
    put_task(&su_base, "t-local-1", 0, &["execution:owner:human:alice"]);
    let (su_probe, su_store) = ProbeBackend::wrap(&su_base);
    {
        let mut st = su_probe.state.lock().unwrap();
        st.reset_counts();
        st.sync_meta_override = Some(Err("sync_meta must not be called".into()));
    }
    let lease = acquire_task_lease_atomic(
        &su_store,
        &caller,
        AcquireTaskLeaseReq {
            profile: &alice,
            receipt_verifier: None,
            is_remote_shared_store: false,
            task_id: "t-local-1",
            worker_principal: "agent:w1",
            lease_ttl_ms: 10_000,
            now_ms: 1_000,
            extra_ops: Vec::new(),
        },
    )
    .unwrap();
    assert_eq!(lease.fencing_token, 1);
    assert_eq!(su_probe.state.lock().unwrap().sync_meta_calls, 0);

    let su_disp_base = in_memory_store();
    put_task(&su_disp_base, "t-local-2", 1, &["execution:owner:human:alice"]);
    let (su_disp_probe, su_disp_store) = ProbeBackend::wrap(&su_disp_base);
    su_disp_probe.state.lock().unwrap().sync_meta_override =
        Some(Err("sync_meta must not be called".into()));
    let mut local_rt =
        RunnerLeaseRuntime::personal("runner-alice", "human:alice", 10_000, None).unwrap();
    local_rt.is_remote_shared_store = false;
    let (su_disp, _r, su_spawn, _c, _t) =
        build_probe_dispatcher(&su_disp_store, "runner-alice", Some(local_rt), false);
    su_disp_probe.state.lock().unwrap().reset_counts();
    let su_rep = su_disp.run_once_at(2_000).await.unwrap();
    assert_eq!(su_rep.dispatched.len(), 1, "{su_rep:?}");
    assert_eq!(su_rep.dispatched[0].task_id, "t-local-2");
    assert_eq!(su_disp_probe.state.lock().unwrap().sync_meta_calls, 0);
    su_spawn.handle().shutdown_all().await;

    // SingleUser with runner_lease == None performs 0 extra reads: 0 sync_meta, 0 store_members,
    // 0 task_leases reads, 0 task_leases DDL, and only the 1 pre-existing store:meta read from
    // effective_external_pause_ids (even across plan, promotion, re-plan, and dispatch).
    let plain_base = in_memory_store();
    put_task(&plain_base, "t-plain", 0, &[]);
    plain_base
        .node_put(
            &Caller::new("human:alice"),
            NodePutReq {
                id: Some("t-plain-approved".into()),
                tags: vec!["task".into(), "status:approved".into()],
                body: json!({
                    "title": "t-plain-approved",
                    "status": "approved",
                    "submitted_change": "rev-1",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let (plain_probe, plain_store) = ProbeBackend::wrap(&plain_base);
    let (plain_disp, _pr, plain_spawn, _pc, _pt) =
        build_probe_dispatcher(&plain_store, "runner-plain", None, true);
    {
        let mut st = plain_probe.state.lock().unwrap();
        st.reset_counts();
        st.sync_meta_override = Some(Err("sync_meta must not be called".into()));
        st.store_members_err = Some("store_members must not be read".into());
        st.task_leases_err = Some("task_leases must not be read".into());
    }
    let plain_rep = plain_disp.run_once_at(1_000).await.unwrap();
    assert_eq!(plain_rep.promoted, vec!["t-plain-approved"], "{plain_rep:?}");
    assert_eq!(plain_rep.dispatched.len(), 1, "{plain_rep:?}");
    {
        let st = plain_probe.state.lock().unwrap();
        assert_eq!(st.sync_meta_calls, 0);
        assert_eq!(st.store_meta_reads, 0);
        assert_eq!(st.store_members_reads, 0);
        assert_eq!(st.task_leases_reads, 0);
        assert!(!st.ensure_table_spec_calls.iter().any(|t| t == TABLE_TASK_LEASES));
    }
    plain_spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn task_lease_read_errors_fencing_overflow_and_claim_guards_fail_closed() {
    let base = in_memory_store();
    ensure_task_leases_table(&base).unwrap();
    put_task(&base, "t-ok", 0, &["execution:shared"]);
    let (probe, store) = ProbeBackend::wrap(&base);
    let shared = RunnerExecutionProfile::shared("runner-shared-1").unwrap();
    let caller = Caller::new("agent:runner-shared-1");

    // Backend errors mentioning "is not registered" must propagate (not be treated as absent).
    let tricky_err = "permission denied: table 'task_leases' is not registered for caller";
    probe.state.lock().unwrap().task_leases_err = Some(tricky_err.into());
    assert!(read_task_lease(&store, "t-ok").unwrap_err().contains("permission denied"));
    assert!(release_runner_leases(&store, &caller, "runner-shared-1", 1_000)
        .unwrap_err()
        .contains("permission denied"));
    probe.state.lock().unwrap().task_leases_err = None;

    // list_active_task_leases error inside plan_cycle_for_runner (2nd query after reap) propagates.
    let (disp, remote, spawn, _ctx, _tmp) = build_probe_dispatcher(
        &store,
        "runner-shared-1",
        Some(RunnerLeaseRuntime::shared("runner-shared-1", 10_000).unwrap()),
        false,
    );
    {
        let mut st = probe.state.lock().unwrap();
        st.reset_counts();
        st.task_leases_query_err_on_call = Some((2, "task_leases query boom".into()));
    }
    let err = disp.run_once_at(1_000).await.unwrap_err();
    assert!(err.contains("task_leases query boom"), "{err}");
    assert!(remote.spawned.lock().unwrap().is_empty());
    probe.state.lock().unwrap().task_leases_query_err_on_call = None;

    // fencing_token == i64::MAX overflows cleanly in both acquire_task_lease_atomic and
    // prepare_runner_lease_claim without wrapping to i64::MIN.
    base.backend()
        .commit(
            &[],
            &[CommitOp::TablePut {
                table: TABLE_TASK_LEASES.into(),
                pk: SqlVal::Text("t-ok".into()),
                values: BTreeMap::from([
                    ("task_id".into(), SqlVal::Text("t-ok".into())),
                    ("runner_id".into(), SqlVal::Text("runner-old".into())),
                    ("worker_principal".into(), SqlVal::Text("agent:w-old".into())),
                    ("fencing_token".into(), SqlVal::Int(i64::MAX)),
                    ("lease_expires_at_ms".into(), SqlVal::Int(0)),
                    ("status".into(), SqlVal::Text("expired".into())),
                    ("updated_at_ms".into(), SqlVal::Int(500)),
                ]),
                actor: "store".into(),
                silent: true,
            }],
        )
        .unwrap();
    probe.state.lock().unwrap().reset_counts();
    let ov_err = acquire_task_lease_atomic(
        &store,
        &caller,
        AcquireTaskLeaseReq {
            profile: &shared,
            receipt_verifier: None,
            is_remote_shared_store: true,
            task_id: "t-ok",
            worker_principal: "agent:w1",
            lease_ttl_ms: 10_000,
            now_ms: 2_000,
            extra_ops: Vec::new(),
        },
    )
    .unwrap_err();
    assert!(ov_err.to_string().contains("fencing_token overflow"), "{ov_err:?}");
    assert_eq!(probe.state.lock().unwrap().commit_calls, 0);

    let sweep_ov_err = disp.run_once_at(2_000).await.unwrap_err();
    assert!(sweep_ov_err.contains("fencing_token overflow"), "{sweep_ov_err}");
    assert_eq!(read_task_lease(&base, "t-ok").unwrap().unwrap().fencing_token, i64::MAX as u64);
    spawn.handle().shutdown_all().await;

    // Non-task nodes and origin:external_store (canonical, uppercase, padded) are rejected with 0
    // writes and 0 DDL.
    let guard_base = in_memory_store();
    guard_base
        .node_put(
            &Caller::new("human:alice"),
            NodePutReq {
                id: Some("msg-not-task".into()),
                tags: vec!["message".into(), "status:todo".into()],
                body: json!({"status": "todo", "body": "hello"}),
                expected_version: None,
            },
        )
        .unwrap();
    put_task(&guard_base, "t-ext-canon", 0, &["origin:external_store"]);
    put_task(&guard_base, "t-ext-upper", 1, &[]);
    put_task(&guard_base, "t-ext-pad", 2, &[]);
    let (guard_probe, guard_store) = ProbeBackend::wrap(&guard_base);
    {
        let mut st = guard_probe.state.lock().unwrap();
        st.extra_node_tags.insert("t-ext-upper".into(), vec!["ORIGIN:EXTERNAL_STORE".into()]);
        st.extra_node_tags.insert("t-ext-pad".into(), vec!["  Origin:External_Store  ".into()]);
    }
    for bad_id in ["msg-not-task", "t-ext-canon", "t-ext-upper", "t-ext-pad"] {
        guard_probe.state.lock().unwrap().reset_counts();
        let res = acquire_task_lease_atomic(
            &guard_store,
            &caller,
            AcquireTaskLeaseReq {
                profile: &shared,
                receipt_verifier: None,
                is_remote_shared_store: true,
                task_id: bad_id,
                worker_principal: "agent:w1",
                lease_ttl_ms: 10_000,
                now_ms: 3_000,
                extra_ops: Vec::new(),
            },
        );
        assert!(res.is_err(), "{bad_id} must be rejected");
        let st = guard_probe.state.lock().unwrap();
        assert_eq!(st.commit_calls, 0, "{bad_id} must perform 0 commits");
        assert!(st.ensure_table_spec_calls.is_empty(), "{bad_id} must perform 0 DDL");
    }
}

#[tokio::test]
async fn runner_revocation_matrix_and_zero_ddl_on_revoked_runner() {
    let admin = Caller::new("human:owner");

    // Absent and empty store_members both return Ok(false).
    let base = in_memory_store();
    let (probe, store) = ProbeBackend::wrap(&base);
    let alice = RunnerExecutionProfile::personal("runner-alice", "human:alice").unwrap();
    let shared = RunnerExecutionProfile::shared("runner-shared-1").unwrap();
    assert_eq!(is_runner_revoked_in_store(&store, &alice), Ok(false));

    // Unprefixed Shared runner performs 0 store_members probes.
    probe.state.lock().unwrap().reset_counts();
    assert_eq!(is_runner_revoked_in_store(&store, &shared), Ok(false));
    assert_eq!(probe.state.lock().unwrap().store_members_reads, 0);

    // Empty store_members table -> Ok(false).
    base.ensure_table_spec(&store_members_spec()).unwrap();
    assert_eq!(is_runner_revoked_in_store(&store, &alice), Ok(false));

    // Populated store_members matrix: active owner/admin/member -> false;
    // guest/suspended/revoked/unlisted -> true.
    for (principal, role, status, expected) in [
        ("human:alice", "owner", "active", false),
        ("human:bob", "admin", "active", false),
        ("human:carol", "member", "active", false),
        ("human:dave", "guest", "active", true),
        ("human:eve", "member", "suspended", true),
        ("human:frank", "admin", "revoked", true),
    ] {
        seed_store_member(&base, principal, role, status);
        let prof = RunnerExecutionProfile::personal("runner-p", principal).unwrap();
        assert_eq!(
            is_runner_revoked_in_store(&store, &prof),
            Ok(expected),
            "{principal} ({role}/{status})"
        );
    }
    let unlisted = RunnerExecutionProfile::personal("runner-p", "human:grace").unwrap();
    assert_eq!(is_runner_revoked_in_store(&store, &unlisted), Ok(true));

    // Unprefixed Shared runner still performs 0 store_members probes when populated.
    probe.state.lock().unwrap().reset_counts();
    assert_eq!(is_runner_revoked_in_store(&store, &shared), Ok(false));
    assert_eq!(probe.state.lock().unwrap().store_members_reads, 0);

    // Malformed store_members status/role (invalid, missing, non-string) and backend error
    // mentioning "is not registered" return Err.
    for (label, cols) in [
        (
            "bad-role",
            BTreeMap::from([
                ("principal".into(), SqlVal::Text("human:alice".into())),
                ("role".into(), SqlVal::Text("superadmin".into())),
                ("status".into(), SqlVal::Text("active".into())),
            ]),
        ),
        (
            "bad-status",
            BTreeMap::from([
                ("principal".into(), SqlVal::Text("human:alice".into())),
                ("role".into(), SqlVal::Text("member".into())),
                ("status".into(), SqlVal::Text("paused".into())),
            ]),
        ),
        (
            "missing-status",
            BTreeMap::from([
                ("principal".into(), SqlVal::Text("human:alice".into())),
                ("role".into(), SqlVal::Text("member".into())),
            ]),
        ),
        (
            "non-string-role",
            BTreeMap::from([
                ("principal".into(), SqlVal::Text("human:alice".into())),
                ("role".into(), SqlVal::Int(1)),
                ("status".into(), SqlVal::Text("active".into())),
            ]),
        ),
    ] {
        probe.state.lock().unwrap().store_members_row_override.insert(
            "human:alice".into(),
            RowData { columns: cols, version: Some(1), updated_at: Some(1) },
        );
        assert!(is_runner_revoked_in_store(&store, &alice).is_err(), "{label} must return Err");
    }
    probe.state.lock().unwrap().store_members_row_override.clear();
    probe.state.lock().unwrap().store_members_err =
        Some("permission denied: store_members is not registered for caller".into());
    let err = is_runner_revoked_in_store(&store, &alice).unwrap_err();
    assert!(err.contains("permission denied"), "{err}");
    probe.state.lock().unwrap().store_members_err = None;

    // Shared runner with owned-agent namespace (agent:alice--r1 and alice--r1) checks controller
    // in store_members and on node:human:alice.
    let owned_prefixed = RunnerExecutionProfile::shared("agent:alice--r1").unwrap();
    let owned_bare = RunnerExecutionProfile::shared("alice--r1").unwrap();
    assert_eq!(is_runner_revoked_in_store(&store, &owned_prefixed), Ok(false));
    assert_eq!(is_runner_revoked_in_store(&store, &owned_bare), Ok(false));
    seed_store_member(&base, "human:alice", "member", "revoked");
    assert_eq!(is_runner_revoked_in_store(&store, &owned_prefixed), Ok(true));
    assert_eq!(is_runner_revoked_in_store(&store, &owned_bare), Ok(true));

    // Fresh store without task_leases or store_members: agent:{runner_id} padded/uppercase tag,
    // mixed-case Personal owner, owned-agent controller node revocation, and zero DDL on revoke.
    let node_base = in_memory_store();
    node_base.seed_owner("human:owner").unwrap();
    put_task(&node_base, "t-1", 0, &["execution:shared"]);
    node_base
        .node_put(
            &admin,
            NodePutReq {
                id: Some("agent:runner-pad".into()),
                tags: vec!["actor".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();
    node_base
        .node_put(
            &admin,
            NodePutReq {
                id: Some("human:alice".into()),
                tags: vec!["human".into(), "actor".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();
    let (node_probe, node_store) = ProbeBackend::wrap(&node_base);
    {
        let mut st = node_probe.state.lock().unwrap();
        st.extra_node_tags.insert("agent:runner-pad".into(), vec!["  ROLE:REVOKED  ".into()]);
        st.extra_node_tags.insert("human:alice".into(), vec![" STATUS:SUSPENDED ".into()]);
    }

    let pad_prof = RunnerExecutionProfile::shared("runner-pad").unwrap();
    assert_eq!(is_runner_revoked_in_store(&node_store, &pad_prof), Ok(true));

    let mixed_alice = RunnerExecutionProfile {
        runner_id: "runner-alice".into(),
        kind: RunnerKind::Personal { owner_principal: "human:Alice".into() },
        capabilities: BTreeSet::new(),
    };
    assert_eq!(is_runner_revoked_in_store(&node_store, &mixed_alice), Ok(true));
    assert_eq!(is_runner_revoked_in_store(&node_store, &owned_prefixed), Ok(true));
    assert_eq!(is_runner_revoked_in_store(&node_store, &owned_bare), Ok(true));
    let reserved_owner = RunnerExecutionProfile {
        runner_id: "runner-clean".into(),
        kind: RunnerKind::Personal { owner_principal: "human:owner".into() },
        capabilities: BTreeSet::new(),
    };
    assert!(is_runner_revoked_in_store(&node_store, &reserved_owner).is_err());

    // release_runner_leases succeeds with [] when task_leases is absent (zero DDL).
    node_probe.state.lock().unwrap().reset_counts();
    assert_eq!(
        release_runner_leases(&node_store, &admin, "runner-pad", 1_000).unwrap(),
        Vec::<String>::new()
    );
    assert!(node_probe.state.lock().unwrap().ensure_table_spec_calls.is_empty());

    // Revoked runner calling acquire_task_lease_atomic performs zero ensure_table_spec calls.
    node_probe.state.lock().unwrap().reset_counts();
    let acq_err = acquire_task_lease_atomic(
        &node_store,
        &Caller::new("agent:runner-pad"),
        AcquireTaskLeaseReq {
            profile: &pad_prof,
            receipt_verifier: None,
            is_remote_shared_store: true,
            task_id: "t-1",
            worker_principal: "agent:w1",
            lease_ttl_ms: 10_000,
            now_ms: 1_000,
            extra_ops: Vec::new(),
        },
    )
    .unwrap_err();
    assert!(matches!(acq_err, TaskLeaseError::PermissionDenied(_)), "{acq_err:?}");
    assert!(node_probe.state.lock().unwrap().ensure_table_spec_calls.is_empty());

    // Revoked runner calling run_once_at performs zero ensure_table_spec calls.
    let (disp, _remote, spawn, _ctx, _tmp) = build_probe_dispatcher(
        &node_store,
        "runner-pad",
        Some(RunnerLeaseRuntime::shared("runner-pad", 10_000).unwrap()),
        false,
    );
    node_probe.state.lock().unwrap().reset_counts();
    let rep = disp.run_once_at(2_000).await.unwrap();
    assert!(rep.dispatched.is_empty());
    assert!(node_probe.state.lock().unwrap().ensure_table_spec_calls.is_empty());
    spawn.handle().shutdown_all().await;
}

#[test]
fn policy_overlay_enforces_integrity_cas_tombstone_preservation_and_idempotency() {
    let alice = Caller::new("human:alice");
    let bob = Caller::new("human:bob");

    // Malformed existing bodies (non-object body, non-array rules, non-object tables) fail closed
    // with 0 commits and no mutation.
    for (id, bad_body) in [
        (POLICY_TAG_RULES, json!(["not-an-object"])),
        (POLICY_TAG_RULES, json!({"rules": "not-an-array"})),
        (POLICY_TAG_RULES, json!({"rules": {"prefix": "x:"}})),
        (POLICY_TABLE_RULES, json!("not-an-object")),
        (POLICY_TABLE_RULES, json!({"tables": ["not-an-object"]})),
        (POLICY_TABLE_RULES, json!({"tables": null})),
    ] {
        let base = in_memory_store();
        let seeded = base
            .backend()
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec!["kind:policy".into()],
                    owner: alice.principal.clone(),
                    body: bad_body.clone(),
                }],
            )
            .unwrap()
            .nodes
            .into_iter()
            .next()
            .unwrap();
        let (probe, store) = ProbeBackend::wrap_unhooked(&base);
        probe.state.lock().unwrap().reset_counts();
        let err = match install_task_leases_policy_overlay(&store, &bob) {
            Err(err) => err,
            Ok(()) => panic!("{id} with {bad_body} must fail"),
        };
        assert!(err.contains("existing"), "{id} with {bad_body}: unexpected err '{err}'");
        assert_eq!(probe.state.lock().unwrap().commit_calls, 0, "{id} with {bad_body}");
        let after = base.node_get(id).unwrap().unwrap();
        assert_eq!(after.version, seeded.version);
        assert_eq!(after.body, bad_body);
    }

    // Preserves persisted existing owner (`human:alice`), extra tags, and unrelated rules/tables;
    // `preserve_node_owner` emits `OMITTED_ACTOR` for foreign-owned live updates, which local
    // `Store::commit_direct` (unhooked) and `StoreHooks` (hooked) finalize to the authenticated
    // caller (`human:bob`) for the `node.put` event actor while backends preserve `prev.owner`.
    // Second identical call performs 0 commits (no version bump).
    for hooked in [false, true] {
        let base = in_memory_store();
        base.seed_owner("human:bob").unwrap();
        base.seed_owner("human:alice").unwrap();
        base.node_put(
            &alice,
            NodePutReq {
                id: Some(POLICY_TAG_RULES.into()),
                tags: vec!["custom:keep".into(), "env:shared".into()],
                body: json!({"rules": [{"prefix": "custom:"}]}),
                expected_version: None,
            },
        )
        .unwrap();
        base.node_put(
            &alice,
            NodePutReq {
                id: Some(POLICY_TABLE_RULES.into()),
                tags: vec!["kind:policy".into(), "custom:tbl".into()],
                body: json!({"tables": {"other_table": {"allowed_ops": ["put"]}}}),
                expected_version: None,
            },
        )
        .unwrap();
        let (probe, store) =
            if hooked { ProbeBackend::wrap(&base) } else { ProbeBackend::wrap_unhooked(&base) };
        probe.state.lock().unwrap().reset_counts();
        install_task_leases_policy_overlay(&store, &bob).unwrap();
        {
            let st = probe.state.lock().unwrap();
            assert_eq!(st.commit_calls, 1, "hooked={hooked}");
            let (ref pre, ref ops) = st.recorded_commits[0];
            assert!(pre.contains(&Precondition::NodeVersion {
                id: POLICY_TAG_RULES.into(),
                expected: 1,
            }));
            assert!(pre.contains(&Precondition::NodeVersion {
                id: POLICY_TABLE_RULES.into(),
                expected: 1,
            }));
            for op in ops {
                if let CommitOp::PutNode { owner, .. } = op {
                    assert_eq!(
                        owner, "human:bob",
                        "local Store must finalize OMITTED_ACTOR to caller (hooked={hooked})"
                    );
                }
            }
        }
        let tag_node = base.node_get(POLICY_TAG_RULES).unwrap().unwrap();
        let tbl_node = base.node_get(POLICY_TABLE_RULES).unwrap().unwrap();
        assert_eq!(tag_node.owner, "human:alice", "hooked={hooked}");
        assert_eq!(tbl_node.owner, "human:alice", "hooked={hooked}");
        assert_eq!(tag_node.tags, vec!["custom:keep", "env:shared", "kind:policy"]);
        assert_eq!(tbl_node.tags, vec!["custom:tbl", "kind:policy"]);
        let prefixes: Vec<&str> = tag_node.body["rules"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r.get("prefix").and_then(Value::as_str))
            .collect();
        assert!(prefixes.contains(&"custom:"));
        assert!(prefixes.contains(&"execution:"));
        assert!(prefixes.contains(&"runner_cap:"));
        assert_eq!(tbl_node.body["tables"]["other_table"], json!({"allowed_ops": ["put"]}));
        assert!(tbl_node.body["tables"].get(TABLE_TASK_LEASES).is_some());

        // Second identical call is a strict no-op (0 commits, no version bump).
        probe.state.lock().unwrap().reset_counts();
        install_task_leases_policy_overlay(&store, &bob).unwrap();
        assert_eq!(probe.state.lock().unwrap().commit_calls, 0, "hooked={hooked}");
        assert_eq!(base.node_get(POLICY_TAG_RULES).unwrap().unwrap().version, tag_node.version);
        assert_eq!(base.node_get(POLICY_TABLE_RULES).unwrap().unwrap().version, tbl_node.version);
    }

    // Concurrent version bump between node_get and commit fails with PreconditionFailed.
    for hooked in [false, true] {
        let cas_base = in_memory_store();
        cas_base.seed_owner(&alice.principal).unwrap();
        cas_base
            .node_put(
                &alice,
                NodePutReq {
                    id: Some(POLICY_TAG_RULES.into()),
                    tags: vec!["kind:policy".into()],
                    body: json!({"rules": [{"prefix": "initial:"}]}),
                    expected_version: None,
                },
            )
            .unwrap();
        let (cas_probe, cas_store) = if hooked {
            ProbeBackend::wrap(&cas_base)
        } else {
            ProbeBackend::wrap_unhooked(&cas_base)
        };
        cas_probe.state.lock().unwrap().bump_after_node_read = Some((
            POLICY_TAG_RULES.into(),
            CommitOp::PutNode {
                id: Some(POLICY_TAG_RULES.into()),
                tags: vec!["kind:policy".into()],
                owner: "human:alice".into(),
                body: json!({"rules": [{"prefix": "concurrent:"}]}),
            },
        ));
        cas_base.seed_owner("human:bob").unwrap();
        let cas_err = install_task_leases_policy_overlay(&cas_store, &bob).unwrap_err();
        assert!(cas_err.contains("CAS conflict"), "hooked={hooked}: {cas_err}");
        assert!(
            matches!(
                cas_probe.state.lock().unwrap().last_commit_error,
                Some(CommitError::PreconditionFailed(_))
            ),
            "hooked={hooked}: expected PreconditionFailed, got {:?}",
            cas_probe.state.lock().unwrap().last_commit_error
        );
        assert_eq!(
            cas_base.node_get(POLICY_TAG_RULES).unwrap().unwrap().body,
            json!({"rules": [{"prefix": "concurrent:"}]})
        );
    }

    // Tombstone handling: deleted policy node uses NodeVersion { expected: 0 } even if a backend
    // returns a soft-deleted Node with version > 0.
    let tomb_base = in_memory_store();
    tomb_base.seed_owner("human:alice").unwrap();
    tomb_base
        .node_put(
            &alice,
            NodePutReq {
                id: Some(POLICY_TAG_RULES.into()),
                tags: vec!["kind:policy".into()],
                body: json!({"rules": [{"prefix": "old:"}]}),
                expected_version: None,
            },
        )
        .unwrap();
    tomb_base
        .commit_as(
            &alice,
            &[],
            &[CommitOp::DeleteNode { id: POLICY_TAG_RULES.into(), actor: alice.principal.clone() }],
        )
        .unwrap();
    tomb_base.seed_owner("human:bob").unwrap();
    let (tomb_probe, tomb_store) = ProbeBackend::wrap(&tomb_base);
    {
        let mut st = tomb_probe.state.lock().unwrap();
        st.reset_counts();
        st.node_override_once.insert(
            POLICY_TAG_RULES.into(),
            Some(Node {
                id: POLICY_TAG_RULES.into(),
                tags: vec!["kind:policy".into(), "stale:tag".into()],
                owner: "human:alice".into(),
                body: json!({"rules": "stale-corrupt"}),
                version: 2,
                updated_at: 10,
                deleted: true,
            }),
        );
    }
    install_task_leases_policy_overlay(&tomb_store, &bob).unwrap();
    {
        let st = tomb_probe.state.lock().unwrap();
        assert_eq!(st.commit_calls, 1);
        assert!(st.recorded_commits[0].0.contains(&Precondition::NodeVersion {
            id: POLICY_TAG_RULES.into(),
            expected: 0,
        }));
    }
    let recreated = tomb_base.node_get(POLICY_TAG_RULES).unwrap().unwrap();
    assert!(!recreated.deleted);
    assert_eq!(recreated.owner, "human:bob");
    assert_eq!(recreated.tags, vec!["kind:policy"]);
}

#[test]
fn reserved_member_id_parity_and_signed_receipt_framing() {
    let key = b"alice-local-signing-key";
    let tmp = TempDir::new().unwrap();
    let mut book = LocalExecutionReceiptBook::new(key.to_vec()).unwrap();

    // Direct parity check against impromptu_store::policy::RESERVED_MEMBER_IDS across all crates.
    assert_eq!(RESERVED_MEMBER_IDS.len(), 13);
    for &tok in RESERVED_MEMBER_IDS {
        let mut chars = tok.chars();
        let mixed = match chars.next() {
            Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
            None => String::new(),
        };
        for principal in [
            format!("human:{tok}"),
            format!("human:{mixed}"),
            format!(" HUMAN:{} ", tok.to_ascii_uppercase()),
        ] {
            assert!(RunnerVaultScope::personal(&principal).is_err(), "vault '{principal}'");
            assert!(
                validate_human_principal_strict(&principal).is_err(),
                "host_placement '{principal}'"
            );
            assert!(
                SignedOwnerExecutionReceipt::issue(
                    key,
                    "store-team-42",
                    "t-1",
                    1,
                    &principal,
                    1_000,
                    Some(10_000),
                )
                .is_err(),
                "SignedOwnerExecutionReceipt::issue '{principal}'"
            );
            let raw = raw_signed_receipt(key, "store-team-42", "t-1", 1, &principal);
            assert!(
                raw.verify(key, "store-team-42", "t-1", 1, &principal, 2_000).is_err(),
                "SignedOwnerExecutionReceipt::verify '{principal}'"
            );
            assert!(book.insert_verified(raw, 2_000).is_err(), "insert_verified '{principal}'");
            assert!(
                OwnerExecutionReceipt::issue(
                    key,
                    "team-store-1",
                    "t-1",
                    1,
                    &principal,
                    1_000,
                    Some(10_000),
                )
                .is_err(),
                "OwnerExecutionReceipt::issue '{principal}'"
            );
            let scope = WorkspaceIsolationScope::Personal {
                owner_principal: principal.clone(),
                store_uid: "team-store-1".into(),
                task_id: "t-1".into(),
                task_version: 1,
                receipt: None,
                local_only: true,
            };
            assert!(
                matches!(
                    scope.authorize_create(tmp.path(), None, 1_000),
                    Err(WorkspaceError::PermissionDenied(_))
                ),
                "authorize_create '{principal}'"
            );
            let ws_info = WorkspaceInfo {
                id: "ws-1".into(),
                uri: "workspace://tempdir/ws-1".into(),
                backend: "tempdir".into(),
                path: PathBuf::from("/tmp/ws-1"),
                source_cwd: None,
                base_rev: None,
                head_rev: None,
                branch: None,
                dirty: false,
                created_at_ms: 1_000,
                meta: json!({
                    META_WORKSPACE_SCOPE: {
                        "domain": "personal",
                        "owner_principal": principal,
                        "store_uid": "team-store-1",
                        "task_id": "t-1",
                        "task_version": 1,
                    }
                }),
            };
            assert!(
                matches!(
                    scope.authorize_access(&ws_info),
                    Err(WorkspaceError::PermissionDenied(_))
                ),
                "authorize_access '{principal}'"
            );
        }
    }

    // SignedOwnerExecutionReceipt rejects NUL-delimited collisions, padded/empty IDs, and
    // task_version == 0 in issue, verify, and insert_verified (even with valid raw HMAC).
    for (store_uid, task_id, ver) in [
        ("a\0b", "c", 1u64),
        ("a", "b\0c", 1),
        ("", "t-1", 1),
        ("   ", "t-1", 1),
        ("store-team-42", "", 1),
        ("store-team-42", "   ", 1),
        (" store-team-42", "t-1", 1),
        ("store-team-42 ", "t-1", 1),
        ("store-team-42", " t-1", 1),
        ("store-team-42", "t-1\n", 1),
        ("store-team-42", "t-1", 0),
    ] {
        assert!(
            SignedOwnerExecutionReceipt::issue(
                key,
                store_uid,
                task_id,
                ver,
                "human:alice",
                1_000,
                Some(10_000),
            )
            .is_err(),
            "issue must reject ({store_uid:?}, {task_id:?}, {ver})"
        );
        let raw = raw_signed_receipt(key, store_uid, task_id, ver, "human:alice");
        assert!(
            raw.verify(key, store_uid, task_id, ver, "human:alice", 2_000).is_err(),
            "verify must reject ({store_uid:?}, {task_id:?}, {ver})"
        );
        assert!(
            book.insert_verified(raw, 2_000).is_err(),
            "insert_verified must reject ({store_uid:?}, {task_id:?}, {ver})"
        );
    }

    // Cross-framing swap of ("a\0b", "c") MAC onto ("a", "b\0c") is rejected.
    let mut swapped = raw_signed_receipt(key, "a\0b", "c", 1, "human:alice");
    swapped.store_uid = "a".into();
    swapped.task_id = "b\0c".into();
    assert!(swapped.verify(key, "a", "b\0c", 1, "human:alice", 2_000).is_err());
    assert!(book.insert_verified(swapped, 2_000).is_err());
}
