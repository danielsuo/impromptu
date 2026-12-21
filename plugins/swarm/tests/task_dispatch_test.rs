//! Behavioral unit & integration tests for [`TaskDispatcher`]:
//! - disjoint file-scope lock serialization (`PathLocks::patterns_overlap`)
//! - bounded WIP capacity enforcement
//! - isolated `dev` sandbox spawning (`SpawnWorkspace` + `IMP_TIER=dev`)
//! - `>=2` consecutive failure circuit-breaker & parking
//! - `ReviewGate` -> `:7701` canary verification -> LKG promotion -> `status:done` + lock release.

use async_trait::async_trait;
use impromptu_core::{Context, Event, Plugin};
use impromptu_store::{
    format_state_node_id, in_memory_store, Caller, CommitOp, Handle, NodePutReq, Store,
    STORE_PRINCIPAL,
};
use impromptu_swarm::{
    extract_task_file_scopes, lock_node_id_for_task, plan_dispatch_cycle, ActorBridge,
    ActorBridgeConfig, CanaryPromotionGate, ChildSpec, DispatchLedger, GateError, LockIndex,
    LockLease, LockMode, PromotionReceipt, RemoteHandle, RemoteTransport, Spawn, SpawnConfig,
    SpawnWorkspace, Swarm, TaskDispatchConfig, TaskDispatcher, EDGE_APPROVES, EDGE_KIND_DEPENDS_ON,
    EVENT_TASK_CIRCUIT_OPEN, GATE_TEMPFAIL_EXIT_CODE, STATE_LOCKS_INDEX, STATE_TASK_DISPATCH_PAUSE,
    STATE_TASK_DISPATCH_STATE,
};
use impromptu_workspace::{Workspace, WorkspaceConfig};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;

fn open_memory_store_with_swarm() -> Store {
    let store = in_memory_store();
    store.install_hook_plugin(&Swarm::default()).expect("install Swarm store rules");
    store
}

fn put_task(
    store: &Store,
    id: &str,
    status: &str,
    priority: i64,
    tags: &[&str],
    body_extra: Value,
) {
    let mut node_tags = vec!["task".to_string(), format!("status:{status}")];
    for t in tags {
        node_tags.push((*t).to_string());
    }
    let mut body = json!({
        "title": format!("Task {id}"),
        "description": format!("Execute {id}"),
        "status": status,
        "priority": priority,
        "channel": "impromptu",
        "created_ms": 1_000 + priority,
    });
    if let (Some(dst), Some(src)) = (body.as_object_mut(), body_extra.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq { id: Some(id.into()), tags: node_tags, body, expected_version: None },
        )
        .unwrap();
}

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

    async fn send(
        &self,
        _principal: &str,
        _handle: &RemoteHandle,
        _event: Event,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn stop(
        &self,
        _principal: &str,
        _handle: &RemoteHandle,
        _grace: Duration,
    ) -> Result<(), String> {
        Ok(())
    }
}

struct StubCanaryGate {
    calls: AtomicUsize,
    fail_until_call: usize,
}

impl StubCanaryGate {
    fn always_pass() -> Arc<Self> {
        Arc::new(Self { calls: AtomicUsize::new(0), fail_until_call: 0 })
    }

    fn fail_first_n(n: usize) -> Arc<Self> {
        Arc::new(Self { calls: AtomicUsize::new(0), fail_until_call: n })
    }
}

#[async_trait]
impl CanaryPromotionGate for StubCanaryGate {
    async fn verify_and_promote(
        &self,
        task: &impromptu_store::Node,
    ) -> Result<PromotionReceipt, GateError> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if idx <= self.fail_until_call {
            return Err(GateError::Fatal(format!(
                "simulated :7701 canary failure #{idx} on {}",
                task.id
            )));
        }
        Ok(PromotionReceipt {
            canary_passed: true,
            promoted: true,
            rolled_back: false,
            summary: format!(":7701 canary + LKG promoted {} (call #{idx})", task.id),
            details: json!({ "call": idx }),
            ..Default::default()
        })
    }
}

fn build_supervisor(
    store: Store,
    root: &TempDir,
    with_workspace_tool: bool,
) -> (Spawn, ActorBridge, Arc<RecordingRemote>, Context) {
    let remote = RecordingRemote::new();
    let sc = SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: false,
        default_scheme: "mock".into(),
        state_dir: Some(root.path().join("spawn_state")),
        remotes: vec![Arc::clone(&remote) as Arc<dyn RemoteTransport>],
        ..SpawnConfig::default()
    };
    let spawn = Spawn::new(sc);
    let bridge = ActorBridge::new(ActorBridgeConfig::new(store, spawn.handle()));
    let mut ctx = Context::new();
    if with_workspace_tool {
        Workspace::new(WorkspaceConfig {
            root_dir: root.path().join("workspaces"),
            ..WorkspaceConfig::default()
        })
        .register(&mut ctx)
        .expect("register Workspace tool");
    }
    spawn.register(&mut ctx).expect("register Spawn");
    bridge.register(&mut ctx).expect("register ActorBridge");
    (spawn, bridge, remote, ctx)
}

#[test]
fn pure_planner_enforces_disjoint_locks_wip_cap_and_deps() {
    let store = open_memory_store_with_swarm();
    put_task(&store, "t-ui-1", "todo", 1, &["ui"], json!({}));
    put_task(&store, "t-ui-2", "todo", 1, &[], json!({ "file_scopes": ["ui/src/**"] }));
    put_task(&store, "t-demo", "todo", 2, &["impromptu_demo_tools"], json!({}));
    put_task(&store, "t-host", "todo", 3, &["host"], json!({}));
    put_task(&store, "t-dep", "todo", 0, &["core"], json!({}));

    // Block t-dep on t-host via depends_on.
    store
        .commit_as(
            &Caller::new("lead"),
            &[],
            &[CommitOp::PutEdge {
                actor: "agent:lead".into(),
                src: "t-dep".into(),
                dst: Handle::Node("t-host".into()),
                kind: Some(EDGE_KIND_DEPENDS_ON.into()),
            }],
        )
        .unwrap();

    let nodes = store.node_query(Default::default()).unwrap();
    let edges = store.edge_list(None, None).unwrap();
    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        ..TaskDispatchConfig::default()
    };
    let plan = plan_dispatch_cycle(
        10_000,
        &cfg,
        &nodes,
        &LockIndex::default(),
        &edges,
        &HashSet::new(),
        &DispatchLedger::default(),
    );

    let dispatched_ids: Vec<&str> = plan.dispatches.iter().map(|d| d.task_id.as_str()).collect();
    // t-dep blocked by t-host, t-ui-1 dispatched (ui/**), t-ui-2 overlaps t-ui-1, t-demo dispatched
    // (impromptu_demo_tools/**), t-host deferred by WIP cap (=2).
    assert_eq!(dispatched_ids, vec!["t-ui-1", "t-demo"]);
    assert_eq!(plan.deferred_blocked, vec!["t-dep"]);
    assert_eq!(plan.deferred_lock_conflicts, vec!["t-ui-2"]);
    assert_eq!(plan.deferred_wip_cap, vec!["t-host"]);

    // Also verify external LockIndex leases block overlapping candidates.
    let active_lease = LockIndex {
        leases: vec![LockLease {
            lock_id: "lock-ext".into(),
            holder: "agent:other".into(),
            paths: vec!["ui/**".into()],
            mode: LockMode::Exclusive,
            task_id: Some("ext".into()),
            claimed_at_ms: 9_000,
            expires_at_ms: 90_000,
        }],
    };
    let plan2 = plan_dispatch_cycle(
        10_000,
        &cfg,
        &nodes,
        &active_lease,
        &edges,
        &HashSet::new(),
        &DispatchLedger::default(),
    );
    let ids2: Vec<&str> = plan2.dispatches.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(ids2, vec!["t-demo", "t-host"]);
    assert!(plan2.deferred_lock_conflicts.contains(&"t-ui-1".to_string()));
    assert!(plan2.deferred_lock_conflicts.contains(&"t-ui-2".to_string()));
}

#[tokio::test]
async fn dispatcher_serializes_locks_caps_wip_and_spawns_isolated_dev_sandbox() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, remote, _ctx) = build_supervisor(store.clone(), &root, true);

    put_task(&store, "t1", "todo", 1, &["ui"], json!({}));
    put_task(&store, "t2", "todo", 1, &[], json!({ "file_scopes": ["ui/widgets/**"] }));
    put_task(&store, "t3", "todo", 2, &["impromptu_demo_tools"], json!({}));
    put_task(&store, "t4", "todo", 3, &["host"], json!({}));

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: Some(SpawnWorkspace {
            backend: Some("tempdir".into()),
            source_cwd: Some(root.path().to_path_buf()),
            ..SpawnWorkspace::default()
        }),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg)
        .unwrap()
        .with_canary_gate(StubCanaryGate::always_pass());

    let rep = dispatcher.run_once().await.unwrap();
    let dispatched: Vec<&str> = rep.dispatched.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(dispatched, vec!["t1", "t3"]);
    assert_eq!(rep.deferred_lock_conflicts, vec!["t2"]);
    assert_eq!(rep.deferred_wip_cap, vec!["t4"]);

    // Verify isolated dev sandbox + IMP_TIER=dev + distinct workspace cwd per worker.
    let spawned = remote.spawned.lock().unwrap().clone();
    assert_eq!(spawned.len(), 2);
    for spec in &spawned {
        assert_eq!(spec.env.get("IMP_TIER").map(String::as_str), Some("dev"));
        assert!(spec.cwd.as_ref().is_some_and(|p| p != root.path() && p.exists()));
        assert!(!spec.tags.iter().any(|t| t.starts_with("tier:")));
        assert!(spec.tags.iter().any(|t| t == "sandbox:dev"));
    }
    assert_ne!(spawned[0].cwd, spawned[1].cwd);

    // Verify Store PathLocks lease + lock node exist for t1 and t3.
    let locks_sid = format_state_node_id(STORE_PRINCIPAL, STATE_LOCKS_INDEX).unwrap();
    let lock_idx: LockIndex =
        serde_json::from_value(store.node_get(&locks_sid).unwrap().unwrap().body).unwrap();
    assert_eq!(lock_idx.leases.len(), 2);
    assert!(store.node_get(&lock_node_id_for_task("t1")).unwrap().is_some());
    assert!(store.node_get(&lock_node_id_for_task("t3")).unwrap().is_some());

    // Running a second sweep while t1 & t3 are still running must NOT dispatch t2 or t4.
    let rep2 = dispatcher.run_once().await.unwrap();
    assert!(rep2.dispatched.is_empty());
    assert_eq!(rep2.deferred_lock_conflicts, vec!["t2"]);
    assert_eq!(rep2.deferred_wip_cap, vec!["t4"]);
}

#[tokio::test]
async fn canary_promotion_gates_done_releases_lock_and_unblocks_overlapping_task() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    put_task(&store, "t-ui-a", "todo", 1, &["ui"], json!({ "required_approvals": 1 }));
    put_task(&store, "t-ui-b", "todo", 2, &[], json!({ "file_scopes": ["ui/src/**"] }));

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let gate = StubCanaryGate::always_pass();
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg)
        .unwrap()
        .with_canary_gate(Arc::clone(&gate) as Arc<dyn CanaryPromotionGate>);

    // 1. Dispatches t-ui-a and holds lock on ui/**, deferring t-ui-b.
    let r1 = dispatcher.run_once().await.unwrap();
    assert_eq!(
        r1.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-ui-a"]
    );
    assert_eq!(r1.deferred_lock_conflicts, vec!["t-ui-b"]);

    // 2. Worker transitions t-ui-a to status:in_review; reviewer-beta2 approves -> ReviewGate
    //    auto-advances t-ui-a to status:approved!
    let worker_id = r1.dispatched[0].worker_id.clone();
    let n = store.node_get("t-ui-a").unwrap().unwrap();
    let mut tags_rev = n.tags.into_iter().filter(|t| !t.starts_with("status:")).collect::<Vec<_>>();
    tags_rev.push("status:in_review".into());
    let mut body_rev = n.body.clone();
    body_rev["status"] = json!("in_review");
    store
        .node_put(
            &Caller::new(&worker_id),
            NodePutReq {
                id: Some("t-ui-a".into()),
                tags: tags_rev,
                body: body_rev,
                expected_version: Some(n.version),
            },
        )
        .unwrap();

    // Non-self reviewer approves -> ReviewGate promotes to status:approved.
    store
        .commit_as(
            &Caller::new("reviewer-beta2"),
            &[],
            &[CommitOp::PutEdge {
                actor: "agent:reviewer-beta2".into(),
                src: "agent:reviewer-beta2".into(),
                dst: Handle::Node("t-ui-a".into()),
                kind: Some(EDGE_APPROVES.into()),
            }],
        )
        .unwrap();
    let approved = store.node_get("t-ui-a").unwrap().unwrap();
    assert!(approved.tags.contains(&"status:approved".to_string()));

    // 3. Dispatcher runs canary + LKG promotion, moves t-ui-a -> status:done, releases ui/**
    //    lock, AND immediately dispatches t-ui-b in the same sweep!
    let r2 = dispatcher.run_once().await.unwrap();
    assert_eq!(r2.promoted, vec!["t-ui-a"]);
    assert_eq!(
        r2.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-ui-b"]
    );
    assert_eq!(gate.calls.load(Ordering::SeqCst), 1);

    let done_node = store.node_get("t-ui-a").unwrap().unwrap();
    assert!(done_node.tags.contains(&"status:done".to_string()));
    assert_eq!(done_node.body["promotion_receipt"]["promoted"], json!(true));
    assert!(store.node_get(&lock_node_id_for_task("t-ui-a")).unwrap().is_none());
    assert!(store.node_get(&lock_node_id_for_task("t-ui-b")).unwrap().is_some());
}

#[tokio::test]
async fn circuit_breaker_parks_task_and_halts_dispatch_after_two_canary_failures() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    put_task(&store, "t-bad", "approved", 1, &["ui"], json!({ "required_approvals": 0 }));
    put_task(&store, "t-next", "todo", 2, &["host"], json!({}));

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        max_consecutive_failures: 2,
        canary_retry_backoff_ms: 0,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let gate = StubCanaryGate::fail_first_n(10);
    let dispatcher =
        TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap().with_canary_gate(gate);

    // Failure #1: consecutive_failures=1, NOT parked yet; t-next still dispatches.
    let r1 = dispatcher.run_once().await.unwrap();
    assert_eq!(r1.failed, vec!["t-bad"]);
    assert!(r1.circuit_opened.is_empty());
    assert!(!r1.global_circuit_open);

    // Failure #2: >=2 consecutive failures trips circuit breaker, parks t-bad, halts new work.
    put_task(&store, "t-later", "todo", 1, &["core"], json!({}));
    let r2 = dispatcher.run_once().await.unwrap();
    assert_eq!(r2.circuit_opened, vec!["t-bad"]);
    assert!(r2.global_circuit_open);
    assert!(r2.dispatched.is_empty());

    let bad_node = store.node_get("t-bad").unwrap().unwrap();
    assert!(bad_node.tags.contains(&"status:blocked".to_string()));
    assert!(bad_node.tags.contains(&"parked".to_string()));
    assert!(bad_node.tags.contains(&"circuit-open".to_string()));
    assert_eq!(bad_node.body["circuit_open"], json!(true));

    // Verify circuit-open escalation event was emitted.
    let evs = store.events_since(0, Some(200)).unwrap();
    assert!(evs.iter().any(|e| e.kind == EVENT_TASK_CIRCUIT_OPEN));
}

#[tokio::test]
async fn stale_worker_exit_retries_once_then_parks() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    put_task(&store, "t-crash", "todo", 1, &["core"], json!({}));

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        max_consecutive_failures: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // Dispatch attempt 1.
    let r1 = dispatcher.run_once().await.unwrap();
    assert_eq!(r1.dispatched.len(), 1);
    let w1 = r1.dispatched[0].worker_id.clone();

    // Stop w1 abruptly without transitioning task out of status:in_progress.
    spawn
        .handle()
        .tool_stop(impromptu_swarm::AgentStopArgs {
            principal: w1,
            delete: Some(true),
            reason: Some("simulated_crash".into()),
        })
        .await
        .unwrap();

    // Sweep 2 detects stale worker exit -> failure #1 -> returns task to todo and immediately
    // dispatches retry attempt 2 in Phase 2.
    let r2 = dispatcher.run_once().await.unwrap();
    assert_eq!(r2.failed, vec!["t-crash"]);
    assert_eq!(r2.dispatched.len(), 1);
    let w2 = r2.dispatched[0].worker_id.clone();
    let after_f1 = store.node_get("t-crash").unwrap().unwrap();
    assert!(after_f1.tags.contains(&"status:in_progress".to_string()));
    assert_eq!(after_f1.body["consecutive_failures"], json!(1));

    spawn
        .handle()
        .tool_stop(impromptu_swarm::AgentStopArgs {
            principal: w2,
            delete: Some(true),
            reason: Some("simulated_crash_2".into()),
        })
        .await
        .unwrap();

    // Sweep 3 detects 2nd stale exit -> >=2 consecutive failures -> parks task (no 3rd dispatch)!
    let r3 = dispatcher.run_once().await.unwrap();
    assert_eq!(r3.circuit_opened, vec!["t-crash"]);
    assert!(r3.dispatched.is_empty());
    let parked = store.node_get("t-crash").unwrap().unwrap();
    assert!(parked.tags.contains(&"status:blocked".to_string()));
    assert!(parked.tags.contains(&"parked".to_string()));
    assert!(parked.tags.contains(&"circuit-open".to_string()));
    assert_eq!(extract_task_file_scopes(&parked), vec!["core/**"]);
}

#[test]
fn default_config_requires_isolated_dev_workspace_and_inproc_rejects_none() {
    let def_enabled = TaskDispatchConfig { enabled: true, ..TaskDispatchConfig::default() };
    assert!(def_enabled.dev_workspace.is_some());
    assert!(def_enabled.validate().is_ok());

    let unsafe_inproc =
        TaskDispatchConfig { enabled: true, dev_workspace: None, ..TaskDispatchConfig::default() };
    assert!(unsafe_inproc.validate().is_err());
}

#[tokio::test]
async fn orphan_lock_and_direct_task_closure_do_not_deadlock_dispatches() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    put_task(&store, "t1", "todo", 1, &["ui"], json!({}));
    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // 1. Dispatch t1 -> creates lock-t1 + claims edge + LockIndex lease.
    let r1 = dispatcher.run_once().await.unwrap();
    assert_eq!(r1.dispatched.len(), 1);
    assert!(store.node_get(&lock_node_id_for_task("t1")).unwrap().is_some());

    // 2. Externally close t1 (as ImpromptuSink::close_task or a human does): PathLocks releases
    //    only the `claims` edge & LockIndex entry, leaving `lock-t1` node behind.
    let n = store.node_get("t1").unwrap().unwrap();
    let mut tags_done: Vec<String> =
        n.tags.into_iter().filter(|t| !t.starts_with("status:")).collect();
    tags_done.push("status:done".into());
    let mut body_done = n.body.clone();
    body_done["status"] = json!("done");
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("t1".into()),
                tags: tags_done,
                body: body_done,
                expected_version: Some(n.version),
            },
        )
        .unwrap();

    // 3. Add overlapping t2 (`ui`): dispatcher must NOT deadlock on leftover `lock-t1`; it must
    //    GC `lock-t1` and immediately dispatch `t2`!
    put_task(&store, "t2", "todo", 2, &["ui"], json!({}));
    let r2 = dispatcher.run_once().await.unwrap();
    assert_eq!(r2.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(), vec!["t2"]);
    assert!(r2.deferred_lock_conflicts.is_empty());
    assert!(store.node_get(&lock_node_id_for_task("t1")).unwrap().is_none());
}

#[tokio::test]
async fn global_canary_circuit_breaker_trips_across_distinct_tasks_and_backoff_holds_lock() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    put_task(&store, "t-a", "approved", 1, &["ui"], json!({}));
    put_task(&store, "t-ui-wait", "todo", 2, &["ui"], json!({}));

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        max_consecutive_failures: 3,
        max_global_canary_failures: 2,
        canary_retry_backoff_ms: 30_000,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let gate = StubCanaryGate::fail_first_n(10);
    let dispatcher =
        TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap().with_canary_gate(gate);

    // Pre-create lock for t-a as if worker had dispatched it.
    let lock_id = lock_node_id_for_task("t-a");
    store
        .commit_as(
            &Caller::new("lead"),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(lock_id.clone()),
                    tags: vec!["lock".into()],
                    owner: "lead".into(),
                    body: json!({ "paths": ["ui/**"], "mode": "exclusive", "task_id": "t-a" }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "agent:lead".into(),
                    dst: Handle::Node(lock_id.clone()),
                    kind: Some("claims".into()),
                },
            ],
        )
        .unwrap();

    // Sweep 1: t-a fails canary #1 -> stays `approved` in backoff, keeps lock (t-ui-wait deferred).
    let r1 = dispatcher.run_once().await.unwrap();
    assert_eq!(r1.failed, vec!["t-a"]);
    assert!(!r1.global_circuit_open);
    assert_eq!(r1.deferred_lock_conflicts, vec!["t-ui-wait"]);
    assert!(store.node_get(&lock_id).unwrap().is_some());

    // Sweep 2 (immediately): t-a is in 30s backoff -> NOT spin-retried!
    let r2 = dispatcher.run_once().await.unwrap();
    assert!(r2.failed.is_empty());
    assert!(r2.promoted.is_empty());

    // Now distinct task `t-b` fails canary -> 2nd consecutive global canary failure trips global circuit!
    put_task(&store, "t-b", "approved", 1, &["host"], json!({}));
    put_task(&store, "t-host-wait", "todo", 2, &["core"], json!({}));
    let r3 = dispatcher.run_once().await.unwrap();
    assert_eq!(r3.failed, vec!["t-b"]);
    assert!(r3.global_circuit_open);
    assert!(r3.dispatched.is_empty());
    let ledger = dispatcher.load_ledger().unwrap();
    assert!(ledger.circuit_open);
    assert_eq!(ledger.global_canary_failures, 2);
}

#[tokio::test]
async fn done_prerequisite_beyond_500_historical_tasks_unblocks_dependent() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    put_task(&store, "prereq-old", "done", 1, &["core"], json!({}));
    for i in 0..505 {
        put_task(&store, &format!("hist-done-{i:03}"), "done", 2, &["core"], json!({}));
    }
    put_task(&store, "dep-ready", "todo", 1, &["host"], json!({}));
    store
        .edge_put_kind(
            &Caller::new("lead"),
            "dep-ready",
            &Handle::Node("prereq-old".into()),
            EDGE_KIND_DEPENDS_ON,
        )
        .unwrap();

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let rep = dispatcher.run_once().await.unwrap();
    assert_eq!(
        rep.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["dep-ready"]
    );
    assert!(rep.deferred_blocked.is_empty());
}

#[tokio::test]
async fn cmd_canary_promotion_gate_passes_json_on_stdin_and_enforces_timeout() {
    let store = open_memory_store_with_swarm();
    put_task(&store, "t-cmd", "approved", 1, &["ui"], json!({}));
    let task_node = store.node_get("t-cmd").unwrap().unwrap();

    // Verify stdin carries task JSON and IMP_CANARY_TASK_JSON is absent (avoids Linux env E2BIG).
    let gate_ok = impromptu_swarm::CmdCanaryPromotionGate {
        submit_cmd: None,
        canary_verify_cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            "test -z \"$IMP_CANARY_TASK_JSON\" && grep -q t-cmd".into(),
        ]),
        lkg_promote_cmd: None,
        rollback_cmd: None,
        timeout_secs: 5,
    };
    let receipt = gate_ok.verify_and_promote(&task_node).await.unwrap();
    assert!(receipt.canary_passed);
    assert!(!receipt.promoted);

    // Verify timeout fires cleanly on a hung command and classifies as TempFail (never trips circuit).
    let gate_timeout = impromptu_swarm::CmdCanaryPromotionGate {
        submit_cmd: None,
        canary_verify_cmd: Some(vec!["/bin/sleep".into(), "5".into()]),
        lkg_promote_cmd: None,
        rollback_cmd: None,
        timeout_secs: 1,
    };
    let err = gate_timeout.verify_and_promote(&task_node).await.unwrap_err();
    assert!(err.is_tempfail(), "gate timeout must be TempFail, got: {err}");
    assert!(err.to_string().contains("timed out"), "unexpected err: {err}");

    let root = TempDir::new().unwrap();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let disp = TaskDispatcher::new(
        store.clone(),
        spawn.handle(),
        TaskDispatchConfig {
            enabled: true,
            worker_target_scheme: "mock".into(),
            dev_workspace: None,
            canary_retry_backoff_ms: 60_000,
            ..TaskDispatchConfig::default()
        },
    )
    .unwrap()
    .with_canary_gate(Arc::new(gate_timeout));
    let rep = disp.run_once().await.unwrap();
    assert_eq!(rep.deferred_promotions, vec!["t-cmd"]);
    assert!(!rep.global_circuit_open);
    assert_eq!(disp.load_ledger().unwrap().global_canary_failures, 0);
    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn external_pause_override_node_opens_circuit_breaker_and_halts_dispatch() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, remote, _ctx) = build_supervisor(store.clone(), &root, false);

    put_task(&store, "t-todo", "todo", 1, &["ui"], json!({}));
    put_task(&store, "t-approved", "approved", 0, &["host"], json!({}));

    let pause_id =
        format_state_node_id("human:owner", impromptu_swarm::STATE_TASK_DISPATCH_PAUSE).unwrap();
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some(pause_id),
                tags: vec!["state".into()],
                body: json!({
                    "paused": true,
                    "reason": "external watchdog pause on rollback storm",
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let rep = dispatcher.run_once().await.unwrap();
    assert!(rep.global_circuit_open);
    assert!(rep.dispatched.is_empty());
    assert!(rep.promoted.is_empty());
    assert!(remote.spawned.lock().unwrap().is_empty());

    let ledger = dispatcher.load_ledger().unwrap();
    assert!(ledger.circuit_open);
    assert!(ledger.circuit_opened_by_external_pause);
    assert_eq!(ledger.circuit_reason.as_deref(), Some("external watchdog pause on rollback storm"));

    let events = store.events_since(0, Some(64)).unwrap();
    assert!(events.iter().any(|ev| ev.kind == EVENT_TASK_CIRCUIT_OPEN));

    // Clearing external pause (`paused: false`) resets external-pause circuit_open and resumes dispatch.
    let pause_id =
        format_state_node_id("human:owner", impromptu_swarm::STATE_TASK_DISPATCH_PAUSE).unwrap();
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some(pause_id),
                tags: vec!["state".into()],
                body: json!({ "paused": false }),
                expected_version: None,
            },
        )
        .unwrap();
    let rep2 = dispatcher.run_once().await.unwrap();
    assert!(!rep2.global_circuit_open);
    assert_eq!(
        rep2.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-todo"]
    );
    let ledger2 = dispatcher.load_ledger().unwrap();
    assert!(!ledger2.circuit_open);
    assert!(!ledger2.circuit_opened_by_external_pause);

    // Clearing an external pause must NOT reset an internal canary-tripped circuit breaker.
    let self_caller = Caller::new(&spawn.handle().config().self_principal);
    let state_id =
        format_state_node_id(&self_caller.principal, impromptu_swarm::STATE_TASK_DISPATCH_STATE)
            .unwrap();
    let mut internal_ledger = ledger2;
    internal_ledger.circuit_open = true;
    internal_ledger.circuit_opened_by_external_pause = false;
    internal_ledger.circuit_reason = Some("internal canary failures".into());
    store
        .node_put(
            &self_caller,
            NodePutReq {
                id: Some(state_id),
                tags: vec!["state".into()],
                body: serde_json::to_value(&internal_ledger).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
    let rep3 = dispatcher.run_once().await.unwrap();
    assert!(rep3.global_circuit_open);
    assert_eq!(rep3.global_circuit_reason.as_deref(), Some("internal canary failures"));
    let ledger3 = dispatcher.load_ledger().unwrap();
    assert!(ledger3.circuit_open);
    assert!(!ledger3.circuit_opened_by_external_pause);
    assert_eq!(ledger3.circuit_reason.as_deref(), Some("internal canary failures"));
}

#[tokio::test]
async fn reset_circuit_is_one_shot_respects_active_pause_and_claim_clears_stale_park_fields() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let self_caller = Caller::new(&spawn.handle().config().self_principal);
    let state_id =
        format_state_node_id(&self_caller.principal, impromptu_swarm::STATE_TASK_DISPATCH_STATE)
            .unwrap();
    let owner_pause_id =
        format_state_node_id("human:owner", impromptu_swarm::STATE_TASK_DISPATCH_PAUSE).unwrap();
    let self_pause_id =
        format_state_node_id(&self_caller.principal, impromptu_swarm::STATE_TASK_DISPATCH_PAUSE)
            .unwrap();

    // Seed a todo task carrying stale park/error metadata from an earlier unparked failure.
    put_task(
        &store,
        "t-stale-meta",
        "todo",
        1,
        &["ui"],
        json!({
            "circuit_open": true,
            "parked_reason": "max child agents (8)",
            "last_dispatch_error": "old error",
            "consecutive_failures": 2,
        }),
    );

    // Seed a legacy internal canary-tripped ledger (circuit_opened_at_ms = None).
    let mut ledger = dispatcher.load_ledger().unwrap();
    ledger.circuit_open = true;
    ledger.circuit_opened_by_external_pause = false;
    ledger.circuit_opened_at_ms = None;
    ledger.circuit_reason = Some("legacy canary trip".into());
    ledger.global_canary_failures = 2;
    store
        .node_put(
            &self_caller,
            NodePutReq {
                id: Some(state_id.clone()),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ledger).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    // Active `paused: true` on the dispatcher's own pause node wins over owner's reset_circuit.
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some(owner_pause_id.clone()),
                tags: vec!["state".into()],
                body: json!({ "paused": false, "reset_circuit": true }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &self_caller,
            NodePutReq {
                id: Some(self_pause_id.clone()),
                tags: vec!["state".into()],
                body: json!({ "paused": true, "reason": "maintenance hold" }),
                expected_version: None,
            },
        )
        .unwrap();
    let held = dispatcher.run_once().await.unwrap();
    assert!(held.global_circuit_open);
    assert!(held.dispatched.is_empty());
    assert_eq!(dispatcher.load_ledger().unwrap().global_canary_failures, 2);

    // Once the active pause clears, the unconsumed reset_circuit clears the legacy internal trip.
    store
        .node_put(
            &self_caller,
            NodePutReq {
                id: Some(self_pause_id),
                tags: vec!["state".into()],
                body: json!({ "paused": false }),
                expected_version: None,
            },
        )
        .unwrap();
    let seq_before = store.head_seq().unwrap();
    let resumed = dispatcher.run_once().await.unwrap();
    assert!(!resumed.global_circuit_open);
    assert_eq!(resumed.global_circuit_reason, None);
    assert_eq!(
        resumed.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-stale-meta"]
    );
    let after_reset = dispatcher.load_ledger().unwrap();
    assert!(!after_reset.circuit_open);
    assert_eq!(after_reset.global_canary_failures, 0);
    assert_eq!(after_reset.circuit_reason, None);
    assert_eq!(after_reset.circuit_opened_at_ms, None);
    assert!(after_reset.consumed_circuit_resets.contains_key(&owner_pause_id));

    let events = store.events_since(seq_before, Some(64)).unwrap();
    assert!(events.iter().any(|ev| {
        ev.kind == impromptu_swarm::EVENT_TASK_DISPATCH_RESUME
            && ev.payload.get("source").and_then(|v| v.as_str()) == Some("circuit_reset")
    }));

    // Fresh claim stripped stale park/error fields because the ledger had 0 consecutive failures.
    let claimed = store.node_get("t-stale-meta").unwrap().unwrap();
    assert!(claimed.body.get("circuit_open").is_none());
    assert!(claimed.body.get("parked_reason").is_none());
    assert!(claimed.body.get("last_dispatch_error").is_none());
    assert!(claimed.body.get("consecutive_failures").is_none());

    // Leaving the same reset_circuit node untouched must NOT clear a later internal trip.
    put_task(&store, "t-after-retrip", "todo", 1, &["host"], json!({}));
    let mut retripped = after_reset;
    retripped.circuit_open = true;
    retripped.circuit_opened_by_external_pause = false;
    retripped.circuit_opened_at_ms = Some(store.now_ms());
    retripped.circuit_reason = Some("second canary trip".into());
    retripped.global_canary_failures = 2;
    store
        .node_put(
            &self_caller,
            NodePutReq {
                id: Some(state_id.clone()),
                tags: vec!["state".into()],
                body: serde_json::to_value(&retripped).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
    let still_open = dispatcher.run_once().await.unwrap();
    assert!(still_open.global_circuit_open);
    assert_eq!(still_open.global_circuit_reason.as_deref(), Some("second canary trip"));
    assert!(still_open.dispatched.is_empty());

    // Even an unconsumed reset_circuit node older than circuit_opened_at_ms is ignored.
    let mut future_trip = dispatcher.load_ledger().unwrap();
    future_trip.consumed_circuit_resets.clear();
    future_trip.circuit_opened_at_ms = Some(store.now_ms() + 60_000);
    store
        .node_put(
            &self_caller,
            NodePutReq {
                id: Some(state_id.clone()),
                tags: vec!["state".into()],
                body: serde_json::to_value(&future_trip).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
    let stale_ignored = dispatcher.run_once().await.unwrap();
    assert!(stale_ignored.global_circuit_open);
    assert!(stale_ignored.dispatched.is_empty());

    // Writing a new reset_circuit revision at/after circuit_opened_at_ms clears it again.
    let mut current_trip = dispatcher.load_ledger().unwrap();
    current_trip.circuit_opened_at_ms = Some(store.now_ms());
    store
        .node_put(
            &self_caller,
            NodePutReq {
                id: Some(state_id),
                tags: vec!["state".into()],
                body: serde_json::to_value(&current_trip).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some(owner_pause_id),
                tags: vec!["state".into()],
                body: json!({ "paused": false, "reset_circuit": true }),
                expected_version: None,
            },
        )
        .unwrap();
    let cleared_again = dispatcher.run_once().await.unwrap();
    assert!(!cleared_again.global_circuit_open);
    assert_eq!(
        cleared_again.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-after-retrip"]
    );
}

#[tokio::test]
async fn human_owned_viewport_task_dispatches_via_inproc_preserves_owner_and_acquires_lock() {
    use agent_test_common::{reply_calls, reply_text, tc, MockModel};
    use impromptu_core::{Func, Output};
    use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt};
    use impromptu_swarm::EVENT_TASK_DISPATCHED;
    use impromptu_turn::Turn;
    use tokio::sync::Notify;

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();

    let task_id = "task-fb-node-1797279103424-8";
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some(task_id.into()),
                tags: vec![
                    "priority:0".into(),
                    "scope:viewport".into(),
                    "source:human_feedback".into(),
                    "status:todo".into(),
                    "task".into(),
                ],
                body: json!({
                    "title": "Fix viewport clipping on feedback modal",
                    "description": "Reported via human feedback on :7700",
                    "priority": 0,
                    "status": "todo",
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let observed = Arc::new(Mutex::new(Vec::<(String, String, String, String)>::new()));
    let obs_clone = Arc::clone(&observed);
    let ran = Arc::new(Notify::new());
    let ran_clone = Arc::clone(&ran);

    let mut parent = Context::new();
    Workspace::new(WorkspaceConfig {
        root_dir: root.path().join("workspaces"),
        ..WorkspaceConfig::default()
    })
    .register(&mut parent)
    .expect("register Workspace");
    parent.tool(Func::tool(
        json!({
            "name": "probe_worker_env",
            "description": "record worker context in isolated dev sandbox",
            "parameters": { "type": "object" },
        }),
        move |inp| {
            let obs_clone = Arc::clone(&obs_clone);
            let ran_clone = Arc::clone(&ran_clone);
            async move {
                let c = inp.ctx.as_ref().expect("ctx");
                let trusted = c.trusted();
                let spawn_id =
                    trusted.get("spawn_id").and_then(Value::as_str).unwrap_or("").to_string();
                let role = trusted.get("role").and_then(Value::as_str).unwrap_or("").to_string();
                let ws_backend = trusted
                    .get("workspace_backend")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let cwd = trusted.get("cwd").and_then(Value::as_str).unwrap_or("").to_string();
                obs_clone.lock().unwrap().push((spawn_id, role, ws_backend, cwd));
                ran_clone.notify_one();
                Ok(Output::text("probed"))
            }
        },
    ));
    let model = MockModel::scripted(vec![
        reply_calls(vec![tc("p1", "probe_worker_env", json!({}))]),
        reply_text("worker finished"),
    ]);
    parent.set_model(Arc::new(model));
    parent.install(&Turn::default()).expect("install Turn");

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: true,
        default_scheme: "inproc".into(),
        cwd: root.path().to_path_buf(),
        state_dir: Some(root.path().join("spawn_state")),
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    parent.install(&spawn).expect("install Spawn");
    parent
        .install(&ActorBridge::new(ActorBridgeConfig::new(store.clone(), sh.clone())))
        .expect("install ActorBridge");
    sh.sync_context(&parent);

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        worker_target_scheme: "inproc".into(),
        dev_workspace: Some(SpawnWorkspace {
            backend: Some("tempdir".into()),
            fork: true,
            ..Default::default()
        }),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), sh.clone(), cfg).unwrap();

    let rep = dispatcher.run_once().await.unwrap();
    assert!(rep.failed.is_empty(), "unexpected dispatch failures: {:?}", rep.failed);
    assert_eq!(rep.dispatched.len(), 1);
    assert_eq!(rep.dispatched[0].task_id, task_id);
    assert_eq!(rep.dispatched[0].scopes, vec!["viewport"]);

    tokio::time::timeout(Duration::from_secs(5), ran.notified())
        .await
        .expect("inproc worker should execute inside dev sandbox");
    let obs = observed.lock().unwrap();
    assert_eq!(obs.len(), 1);
    assert_eq!(obs[0].0, rep.dispatched[0].worker_id);
    assert_eq!(obs[0].1, "worker");
    assert_eq!(obs[0].2, "tempdir");
    assert!(
        obs[0].3.starts_with(root.path().join("workspaces").to_string_lossy().as_ref()),
        "worker cwd must be isolated under workspaces/: {}",
        obs[0].3
    );

    // Task node transitioned to status:in_progress while preserving human:owner & non-status tags.
    let updated = store.node_get(task_id).unwrap().unwrap();
    assert_eq!(updated.owner, "human:owner");
    assert!(updated.tags.contains(&"status:in_progress".to_string()));
    assert!(!updated.tags.contains(&"status:todo".to_string()));
    for preserved in ["priority:0", "scope:viewport", "source:human_feedback", "task"] {
        assert!(
            updated.tags.contains(&preserved.to_string()),
            "lost tag {preserved}: {:?}",
            updated.tags
        );
    }

    // Lock node & LockIndex lease were acquired with scope ["viewport"].
    let lock_id = lock_node_id_for_task(task_id);
    let lock_node = store.node_get(&lock_id).unwrap().expect("lock node created");
    assert_eq!(lock_node.body["paths"], json!(["viewport"]));
    assert_eq!(lock_node.body["task_id"], json!(task_id));
    let locks_sid = format_state_node_id(STORE_PRINCIPAL, STATE_LOCKS_INDEX).unwrap();
    let idx_node = store.node_get(&locks_sid).unwrap().expect("LockIndex persisted");
    let idx: LockIndex = serde_json::from_value(idx_node.body).unwrap();
    assert!(
        idx.leases
            .iter()
            .any(|l| l.task_id.as_deref() == Some(task_id) && l.paths == vec!["viewport"]),
        "missing lease in LockIndex: {:?}",
        idx.leases
    );

    // Ledger & events updated cleanly.
    let ledger = dispatcher.load_ledger().unwrap();
    let rec = ledger.tasks.get(task_id).expect("ledger task entry");
    assert_eq!(rec.dispatch_attempts, 1);
    assert_eq!(rec.consecutive_failures, 0);
    assert_eq!(rec.last_worker.as_deref(), Some(rep.dispatched[0].worker_id.as_str()));

    let events = store.events_since(0, Some(64)).unwrap();
    assert!(events
        .iter()
        .any(|ev| ev.kind == EVENT_TASK_DISPATCHED && ev.target == format!("node:{task_id}")));
}

#[tokio::test]
async fn idle_sweeps_do_not_churn_ledger_or_self_wake() {
    use tokio_util::sync::CancellationToken;

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        poll_interval_secs: 60,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let state_id =
        format_state_node_id("agent:lead", impromptu_swarm::STATE_TASK_DISPATCH_STATE).unwrap();

    // Consecutive idle sweeps with no state changes must not create or bump the ledger node.
    for _ in 0..4 {
        let rep = dispatcher.run_once().await.unwrap();
        assert!(rep.dispatched.is_empty());
        assert!(rep.failed.is_empty());
        assert!(store.node_get(&state_id).unwrap().is_none(), "no-op sweep must not write ledger");
    }

    // Dispatch one task (creating ledger v=1), then run 4 more idle sweeps while it is in flight.
    put_task(&store, "t-steady", "todo", 1, &["core"], json!({}));
    let rep1 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep1.dispatched.len(), 1);
    let v_after_dispatch = store.node_get(&state_id).unwrap().unwrap().version;
    let put_events_before = store
        .events_since(0, Some(256))
        .unwrap()
        .into_iter()
        .filter(|e| {
            e.kind == "node.put" && e.target.ends_with(impromptu_swarm::STATE_TASK_DISPATCH_STATE)
        })
        .count();

    for _ in 0..4 {
        let rep = dispatcher.run_once().await.unwrap();
        assert!(rep.dispatched.is_empty());
        assert_eq!(
            store.node_get(&state_id).unwrap().unwrap().version,
            v_after_dispatch,
            "idle sweep must not bump ledger version"
        );
    }

    // Also verify run_loop ignores `node.put` on `swarm.task_dispatch.state` (zero self-wake spin).
    let stop = CancellationToken::new();
    let loop_disp = dispatcher.clone();
    let loop_stop = stop.clone();
    let handle = tokio::spawn(async move { loop_disp.run_loop(loop_stop).await });
    tokio::time::sleep(Duration::from_millis(120)).await;
    // Write a synthetic update to `state:agent:lead:swarm.task_dispatch.state` while a todo task
    // exists in `t-wake-check`? No, check that writing the state node itself does NOT trigger a
    // storm of extra state writes!
    let cur = store.node_get(&state_id).unwrap().unwrap();
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some(state_id.clone()),
                tags: vec!["state".into()],
                body: cur.body,
                expected_version: None,
            },
        )
        .unwrap();
    let v_after_manual = store.node_get(&state_id).unwrap().unwrap().version;
    tokio::time::sleep(Duration::from_millis(350)).await;
    stop.cancel();
    let _ = handle.await;

    assert_eq!(store.node_get(&state_id).unwrap().unwrap().version, v_after_manual);
    let put_events_after = store
        .events_since(0, Some(256))
        .unwrap()
        .into_iter()
        .filter(|e| {
            e.kind == "node.put" && e.target.ends_with(impromptu_swarm::STATE_TASK_DISPATCH_STATE)
        })
        .count();
    assert_eq!(put_events_after, put_events_before + 1);
}

#[tokio::test]
async fn commit_as_failure_records_diagnostic_backoff_and_trips_circuit_without_spin() {
    use impromptu_core::Output;
    use impromptu_swarm::EVENT_TASK_DISPATCH_FAILED;

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    put_task(&store, "t-veto", "todo", 0, &["core"], json!({}));

    // Install a Store commit.before veto that simulates a policy rejection on claim `PutNode`.
    let mut veto_ctx = Context::new();
    veto_ctx.on(
        "test_claim_veto",
        [impromptu_store::EVENT_STORE_COMMIT_BEFORE],
        |inp, _| async move {
            let payload = &inp.event.payload;
            let caller = payload.get("caller").and_then(Value::as_str).unwrap_or("");
            if caller == "agent:lead"
                && payload["ops"].as_array().is_some_and(|ops| {
                    ops.iter().any(|op| {
                        op.get("PutNode").and_then(|p| p.get("id")).and_then(Value::as_str)
                            == Some("t-veto")
                    })
                })
            {
                return Err("simulated commit veto on t-veto".to_string());
            }
            Ok(Output::default())
        },
    );
    let veto_plugin = VetoHookPlugin(veto_ctx);
    store.install_hook_plugin(&veto_plugin).unwrap();

    // 1. With nonzero backoff, first commit_as failure records error + backoff; immediate second
    //    sweep skips retrying until backoff expires (preventing 2s infinite spin).
    let cfg_backoff = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        max_consecutive_failures: 2,
        canary_retry_backoff_ms: 60_000,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let disp_backoff = TaskDispatcher::new(store.clone(), spawn.handle(), cfg_backoff).unwrap();
    let r1 = disp_backoff.run_once().await.unwrap();
    assert_eq!(r1.failed, vec!["t-veto"]);
    assert!(r1.dispatched.is_empty());

    let state_id =
        format_state_node_id("agent:lead", impromptu_swarm::STATE_TASK_DISPATCH_STATE).unwrap();
    let v1 = store.node_get(&state_id).unwrap().unwrap().version;
    let ledger1 = disp_backoff.load_ledger().unwrap();
    let rec1 = ledger1.tasks.get("t-veto").unwrap();
    assert_eq!(rec1.consecutive_failures, 1);
    assert!(rec1.next_retry_at_ms.is_some());
    assert!(rec1.last_error.as_deref().unwrap_or("").contains("simulated commit veto"));

    let events1 = store.events_since(0, Some(64)).unwrap();
    assert!(events1.iter().any(|ev| {
        ev.kind == EVENT_TASK_DISPATCH_FAILED
            && ev.payload["task_id"] == "t-veto"
            && ev.payload["reason"].as_str().unwrap_or("").contains("simulated commit veto")
    }));

    // Immediate second sweep honors backoff: zero failure churn, zero ledger write.
    let r2 = disp_backoff.run_once().await.unwrap();
    assert!(r2.failed.is_empty());
    assert!(r2.dispatched.is_empty());
    assert_eq!(store.node_get(&state_id).unwrap().unwrap().version, v1);

    // 2. With backoff elapsed (0ms), 2nd consecutive failure trips circuit-open & parks task in ledger.
    let cfg_park = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        max_consecutive_failures: 2,
        canary_retry_backoff_ms: 0,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    // Clear retry timestamp so next sweep executes immediately.
    let mut cleared = ledger1;
    cleared.tasks.get_mut("t-veto").unwrap().next_retry_at_ms = None;
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some(state_id.clone()),
                tags: vec!["state".into()],
                body: serde_json::to_value(&cleared).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    let disp_park = TaskDispatcher::new(store.clone(), spawn.handle(), cfg_park).unwrap();
    let r3 = disp_park.run_once().await.unwrap();
    assert_eq!(r3.circuit_opened, vec!["t-veto"]);
    let ledger3 = disp_park.load_ledger().unwrap();
    assert!(ledger3.tasks["t-veto"].parked);
    assert_eq!(ledger3.tasks["t-veto"].consecutive_failures, 2);

    // Subsequent sweep ignores parked task.
    let v3 = store.node_get(&state_id).unwrap().unwrap().version;
    let r4 = disp_park.run_once().await.unwrap();
    assert!(r4.failed.is_empty());
    assert!(r4.circuit_opened.is_empty());
    assert_eq!(store.node_get(&state_id).unwrap().unwrap().version, v3);
}

#[tokio::test]
async fn claim_precondition_failed_preserves_concurrent_claim_lock_and_status() {
    use impromptu_swarm::EDGE_KIND_CLAIMS;

    struct RacingRemote {
        store: Store,
        raced: Mutex<bool>,
        spawned: Mutex<Vec<ChildSpec>>,
    }

    #[async_trait]
    impl RemoteTransport for RacingRemote {
        fn schemes(&self) -> &[&str] {
            &["mock"]
        }

        async fn spawn(&self, _parent: &str, spec: &ChildSpec) -> Result<RemoteHandle, String> {
            self.spawned.lock().unwrap().push(spec.clone());
            // While `t-first` is spawning, a concurrent actor (`agent:other`) claims `t-race`,
            // acquiring `lock-t-race` and moving `t-race` to `status:in_progress`.
            let mut raced = self.raced.lock().unwrap();
            if !*raced {
                *raced = true;
                drop(raced);
                let lock_id = lock_node_id_for_task("t-race");
                let other = Caller::new("other");
                self.store
                    .commit_as(
                        &other,
                        &[],
                        &[
                            CommitOp::PutNode {
                                id: Some(lock_id.clone()),
                                tags: vec!["lock".into()],
                                owner: other.principal.clone(),
                                body: json!({
                                    "paths": ["core/**"],
                                    "mode": LockMode::Exclusive,
                                    "task_id": "t-race",
                                    "worker": "other-worker",
                                }),
                            },
                            CommitOp::PutEdge {
                                actor: other.principal.clone(),
                                src: other.principal.clone(),
                                dst: Handle::Node(lock_id),
                                kind: Some(EDGE_KIND_CLAIMS.into()),
                            },
                            CommitOp::PutNode {
                                id: Some("t-race".into()),
                                tags: vec![
                                    "task".into(),
                                    "status:in_progress".into(),
                                    "core".into(),
                                ],
                                owner: "human:owner".into(),
                                body: json!({
                                    "title": "Task t-race",
                                    "status": "in_progress",
                                    "priority": 1,
                                }),
                            },
                        ],
                    )
                    .expect("concurrent claim of t-race must succeed");
            }
            Ok(RemoteHandle { endpoint: format!("mock://{}", spec.principal), metadata: json!({}) })
        }

        async fn send(
            &self,
            _principal: &str,
            _handle: &RemoteHandle,
            _event: Event,
        ) -> Result<(), String> {
            Ok(())
        }

        async fn stop(
            &self,
            _principal: &str,
            _handle: &RemoteHandle,
            _grace: Duration,
        ) -> Result<(), String> {
            Ok(())
        }
    }

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    put_task(&store, "t-first", "todo", 0, &["ui"], json!({}));
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("t-race".into()),
                tags: vec!["task".into(), "status:todo".into(), "core".into()],
                body: json!({ "title": "Task t-race", "status": "todo", "priority": 1 }),
                expected_version: None,
            },
        )
        .unwrap();

    let remote = Arc::new(RacingRemote {
        store: store.clone(),
        raced: Mutex::new(false),
        spawned: Mutex::new(Vec::new()),
    });
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: false,
        default_scheme: "mock".into(),
        state_dir: Some(root.path().join("spawn_state")),
        remotes: vec![Arc::clone(&remote) as Arc<dyn RemoteTransport>],
        ..SpawnConfig::default()
    });
    let bridge = ActorBridge::new(ActorBridgeConfig::new(store.clone(), spawn.handle()));
    let mut ctx = Context::new();
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        max_consecutive_failures: 1,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    let rep = dispatcher.run_once().await.unwrap();
    assert_eq!(
        rep.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-first"]
    );
    assert!(
        rep.failed.is_empty(),
        "benign PreconditionFailed CAS race must not record failure: {:?}",
        rep.failed
    );
    assert!(
        rep.circuit_opened.is_empty(),
        "benign PreconditionFailed CAS race must not park t-race: {:?}",
        rep.circuit_opened
    );

    // Concurrent claim's live lock, claims edge, and status:in_progress must all remain intact.
    let lock_id = lock_node_id_for_task("t-race");
    let lock_node =
        store.node_get(&lock_id).unwrap().expect("concurrent claim lock must not be deleted");
    assert!(!lock_node.deleted);
    assert_eq!(lock_node.owner, "agent:other");
    let claims = store
        .edge_list_kind(
            Some("agent:other"),
            Some(&format!("node:{lock_id}")),
            Some(EDGE_KIND_CLAIMS),
        )
        .unwrap();
    assert_eq!(claims.len(), 1, "concurrent claims edge must remain intact");

    let raced_node = store.node_get("t-race").unwrap().unwrap();
    assert!(raced_node.tags.contains(&"status:in_progress".to_string()));
    assert!(!raced_node.tags.contains(&"parked".to_string()));

    let ledger = dispatcher.load_ledger().unwrap();
    assert!(
        ledger
            .tasks
            .get("t-race")
            .is_none_or(|r| !r.parked && r.consecutive_failures == 0 && r.last_error.is_none()),
        "t-race must not be parked or penalized in ledger: {:?}",
        ledger.tasks.get("t-race")
    );

    // Phase 2: pure `CommitError::PreconditionFailed` (concurrent todo metadata edit bumps
    // version without acquiring a lock) is also skipped without penalizing/parking, and the next
    // sweep dispatches `t-cas-only` cleanly.
    struct CasBumpRemote {
        store: Store,
        bumped: Mutex<bool>,
    }
    #[async_trait]
    impl RemoteTransport for CasBumpRemote {
        fn schemes(&self) -> &[&str] {
            &["mock"]
        }
        async fn spawn(&self, _parent: &str, spec: &ChildSpec) -> Result<RemoteHandle, String> {
            let mut bumped = self.bumped.lock().unwrap();
            if !*bumped {
                *bumped = true;
                drop(bumped);
                self.store
                    .node_put(
                        &Caller::new("human:owner"),
                        NodePutReq {
                            id: Some("t-cas-only".into()),
                            tags: vec!["task".into(), "status:todo".into(), "host".into()],
                            body: json!({
                                "title": "Task t-cas-only (edited)",
                                "status": "todo",
                                "priority": 1
                            }),
                            expected_version: None,
                        },
                    )
                    .unwrap();
            }
            Ok(RemoteHandle { endpoint: format!("mock://{}", spec.principal), metadata: json!({}) })
        }
        async fn send(&self, _: &str, _: &RemoteHandle, _: Event) -> Result<(), String> {
            Ok(())
        }
        async fn stop(&self, _: &str, _: &RemoteHandle, _: Duration) -> Result<(), String> {
            Ok(())
        }
    }

    let store2 = open_memory_store_with_swarm();
    put_task(&store2, "t-trigger", "todo", 0, &["ui"], json!({}));
    store2
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("t-cas-only".into()),
                tags: vec!["task".into(), "status:todo".into(), "host".into()],
                body: json!({ "title": "Task t-cas-only", "status": "todo", "priority": 1 }),
                expected_version: None,
            },
        )
        .unwrap();
    let remote2 = Arc::new(CasBumpRemote { store: store2.clone(), bumped: Mutex::new(false) });
    let spawn2 = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: false,
        default_scheme: "mock".into(),
        state_dir: Some(root.path().join("spawn_state_2")),
        remotes: vec![Arc::clone(&remote2) as Arc<dyn RemoteTransport>],
        ..SpawnConfig::default()
    });
    let bridge2 = ActorBridge::new(ActorBridgeConfig::new(store2.clone(), spawn2.handle()));
    let mut ctx2 = Context::new();
    spawn2.register(&mut ctx2).unwrap();
    bridge2.register(&mut ctx2).unwrap();
    let disp2 = TaskDispatcher::new(
        store2.clone(),
        spawn2.handle(),
        TaskDispatchConfig {
            enabled: true,
            max_concurrent_tasks: 2,
            max_consecutive_failures: 1,
            worker_target_scheme: "mock".into(),
            dev_workspace: None,
            ..TaskDispatchConfig::default()
        },
    )
    .unwrap();
    let r_cas1 = disp2.run_once().await.unwrap();
    assert_eq!(
        r_cas1.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-trigger"]
    );
    assert!(r_cas1.failed.is_empty());
    assert!(r_cas1.circuit_opened.is_empty());
    assert!(disp2
        .load_ledger()
        .unwrap()
        .tasks
        .get("t-cas-only")
        .is_none_or(|r| !r.parked && r.consecutive_failures == 0));

    let r_cas2 = disp2.run_once().await.unwrap();
    assert_eq!(
        r_cas2.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-cas-only"]
    );
}

#[tokio::test]
async fn inproc_worker_idle_without_handoff_exits_and_reclaims_wip_slot() {
    use agent_test_common::MockModel;
    use impromptu_turn::ContextTurnExt;
    use impromptu_turn::Turn;

    let root = TempDir::new().unwrap();
    let src_dir = root.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let store = open_memory_store_with_swarm();
    put_task(&store, "t-stall", "todo", 0, &["ui"], json!({ "required_approvals": 1 }));
    put_task(&store, "t-next", "todo", 1, &["core"], json!({ "required_approvals": 1 }));

    let model = Arc::new(MockModel::static_reply(
        "finished turn without transitioning task out of in_progress",
    ));
    let mut parent = Context::new();
    Workspace::new(WorkspaceConfig {
        root_dir: root.path().join("workspaces"),
        ..WorkspaceConfig::default()
    })
    .register(&mut parent)
    .expect("register Workspace");
    parent.set_model(Arc::clone(&model) as Arc<dyn impromptu_turn::Model>);
    parent.install(&Turn::default()).expect("install Turn");

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: true,
        default_scheme: "inproc".into(),
        cwd: src_dir,
        state_dir: Some(root.path().join("spawn_state")),
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    parent.install(&spawn).expect("install Spawn");
    parent
        .install(&ActorBridge::new(ActorBridgeConfig::new(store.clone(), sh.clone())))
        .expect("install ActorBridge");
    sh.sync_context(&parent);

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 1,
        max_consecutive_failures: 2,
        canary_retry_backoff_ms: 0,
        worker_target_scheme: "inproc".into(),
        dev_workspace: Some(SpawnWorkspace {
            backend: Some("tempdir".into()),
            fork: true,
            ..Default::default()
        }),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), sh.clone(), cfg).unwrap();

    // Sweep 1 dispatches t-stall (attempt 1); t-next is deferred by WIP cap = 1.
    let r1 = dispatcher.run_once().await.unwrap();
    assert_eq!(
        r1.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-stall"]
    );
    assert_eq!(r1.deferred_wip_cap, vec!["t-next"]);
    let w1 = r1.dispatched[0].worker_id.clone();

    // Wait for ephemeral inproc worker (`keep_alive: Some(false)`) to finish its turn and exit
    // `running_workers` (`shared.active`).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if sh.list(None, false).is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "inproc worker {w1} stayed in running_workers after turn completed: {:?}",
            sh.list(None, false)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Verify prompt instructed worker/reviewer on status:in_review -> status:approved gate.
    let reqs = model.reqs();
    assert!(!reqs.is_empty());
    let prompt_text = reqs[0].iter().map(|m| m.content.as_str()).collect::<Vec<_>>().join("\n");
    assert!(prompt_text.contains("status:in_review"), "{prompt_text}");
    assert!(
        prompt_text.contains("status:approved")
            && prompt_text.contains("NEVER directly to `status:done`"),
        "{prompt_text}"
    );

    // Sweep 2 detects stale exit of w1 (failure #1 -> retries t-stall attempt 2, t-next still deferred).
    let r2 = dispatcher.run_once().await.unwrap();
    assert_eq!(r2.failed, vec!["t-stall"]);
    assert_eq!(
        r2.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-stall"]
    );
    let w2 = r2.dispatched[0].worker_id.clone();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if sh.list(None, false).is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "inproc retry worker {w2} stayed in running_workers after turn completed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Sweep 3 detects 2nd stale exit -> parks t-stall, releases lock, frees WIP slot, and
    // immediately dispatches t-next!
    let r3 = dispatcher.run_once().await.unwrap();
    assert_eq!(r3.circuit_opened, vec!["t-stall"]);
    assert_eq!(
        r3.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-next"]
    );
    assert!(store.node_get(&lock_node_id_for_task("t-stall")).unwrap().is_none());
    let stalled = store.node_get("t-stall").unwrap().unwrap();
    assert!(stalled.tags.contains(&"status:blocked".to_string()));
    assert!(stalled.tags.contains(&"parked".to_string()));

    // Clean up t-next's inproc worker before test exit.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !sh.list(None, false).is_empty() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(sh.list(None, false).is_empty());
}

#[tokio::test]
async fn inproc_worker_clean_handoff_to_in_review_exits_and_awaits_approved_gate() {
    use agent_test_common::{reply_calls, reply_text, tc, MockModel};
    use impromptu_core::{Func, Output};
    use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt};
    use impromptu_turn::Turn;
    use std::sync::atomic::AtomicBool;

    let root = TempDir::new().unwrap();
    let src_dir = root.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let store = open_memory_store_with_swarm();
    let task_id = "t-clean-exit";
    put_task(&store, task_id, "todo", 0, &["ui"], json!({ "required_approvals": 1 }));

    let store_tool = store.clone();
    let handed_off = Arc::new(AtomicBool::new(false));
    let handed_off_flag = Arc::clone(&handed_off);

    let mut parent = Context::new();
    Workspace::new(WorkspaceConfig {
        root_dir: root.path().join("workspaces"),
        ..WorkspaceConfig::default()
    })
    .register(&mut parent)
    .expect("register Workspace");
    parent.tool(Func::tool(
        json!({
            "name": "handoff_to_review",
            "description": "transition task to status:in_review",
            "parameters": { "type": "object" },
        }),
        move |inp| {
            let store_tool = store_tool.clone();
            let handed_off_flag = Arc::clone(&handed_off_flag);
            async move {
                let principal = inp
                    .ctx
                    .as_ref()
                    .and_then(|c| {
                        c.trusted().get("spawn_id").and_then(Value::as_str).map(str::to_string)
                    })
                    .unwrap_or_else(|| "worker".to_string());
                let cur = store_tool.node_get(task_id).unwrap().unwrap();
                let mut tags: Vec<String> =
                    cur.tags.into_iter().filter(|t| !t.starts_with("status:")).collect();
                tags.push("status:in_review".into());
                let mut body = cur.body.clone();
                body["status"] = json!("in_review");
                store_tool
                    .node_put(
                        &Caller::new(&principal),
                        NodePutReq {
                            id: Some(task_id.into()),
                            tags,
                            body,
                            expected_version: Some(cur.version),
                        },
                    )
                    .unwrap();
                handed_off_flag.store(true, Ordering::SeqCst);
                Ok(Output::text("moved to status:in_review"))
            }
        },
    ));
    let model = Arc::new(MockModel::scripted(vec![
        reply_calls(vec![tc("h1", "handoff_to_review", json!({}))]),
        reply_text("ready for review"),
    ]));
    parent.set_model(model);
    parent.install(&Turn::default()).expect("install Turn");

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: true,
        default_scheme: "inproc".into(),
        cwd: src_dir,
        state_dir: Some(root.path().join("spawn_state")),
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    parent.install(&spawn).expect("install Spawn");
    parent
        .install(&ActorBridge::new(ActorBridgeConfig::new(store.clone(), sh.clone())))
        .expect("install ActorBridge");
    sh.sync_context(&parent);

    let gate = StubCanaryGate::always_pass();
    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 1,
        worker_target_scheme: "inproc".into(),
        dev_workspace: Some(SpawnWorkspace {
            backend: Some("tempdir".into()),
            fork: true,
            ..Default::default()
        }),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), sh.clone(), cfg)
        .unwrap()
        .with_canary_gate(Arc::clone(&gate) as Arc<dyn CanaryPromotionGate>);

    let r1 = dispatcher.run_once().await.unwrap();
    assert_eq!(r1.dispatched.len(), 1);

    // Wait for worker to hand off to status:in_review AND exit running_workers (`keep_alive=false`).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if handed_off.load(Ordering::SeqCst) && sh.list(None, false).is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "clean inproc handoff worker leaked in running_workers: handed_off={}, active={:?}",
            handed_off.load(Ordering::SeqCst),
            sh.list(None, false)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Sweep while still in_review must NOT flag stale_failures or bypass ReviewGate -> approved.
    let r2 = dispatcher.run_once().await.unwrap();
    assert!(r2.failed.is_empty());
    assert!(r2.promoted.is_empty());
    assert_eq!(gate.calls.load(Ordering::SeqCst), 0);

    // Reviewer approves -> ReviewGate moves to status:approved -> next sweep promotes -> status:done.
    store
        .commit_as(
            &Caller::new("reviewer1"),
            &[],
            &[CommitOp::PutEdge {
                actor: "agent:reviewer1".into(),
                src: "agent:reviewer1".into(),
                dst: Handle::Node(task_id.into()),
                kind: Some(EDGE_APPROVES.into()),
            }],
        )
        .unwrap();
    let r3 = dispatcher.run_once().await.unwrap();
    assert_eq!(r3.promoted, vec![task_id]);
    assert_eq!(gate.calls.load(Ordering::SeqCst), 1);
    assert!(store.node_get(task_id).unwrap().unwrap().tags.contains(&"status:done".to_string()));
}

#[tokio::test]
async fn canary_gate_tempfail_exit_75_defers_without_burning_failure_budget() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    let task_id = "t-tempfail";
    put_task(&store, task_id, "approved", 1, &["ui"], json!({}));

    let marker = root.path().join("lock_busy.flag");
    std::fs::write(&marker, "busy").unwrap();
    let rollback_marker = root.path().join("rollback_ran.flag");

    // First verify CmdCanaryPromotionGate distinguishes exit 75 from fatal errors and does NOT
    // invoke rollback_cmd when lkg_promote_cmd exits 75.
    let cmd_gate_promote_75 = impromptu_swarm::CmdCanaryPromotionGate {
        submit_cmd: None,
        canary_verify_cmd: Some(vec!["/bin/true".into()]),
        lkg_promote_cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            format!(
                "if [ -f '{}' ]; then echo 'lock busy' >&2; exit {GATE_TEMPFAIL_EXIT_CODE}; fi",
                marker.display()
            ),
        ]),
        rollback_cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("touch '{}'", rollback_marker.display()),
        ]),
        timeout_secs: 5,
    };
    let task_node = store.node_get(task_id).unwrap().unwrap();
    let err = cmd_gate_promote_75.verify_and_promote(&task_node).await.unwrap_err();
    assert!(err.is_tempfail(), "expected TempFail for exit 75, got {err:?}");
    assert!(
        !rollback_marker.exists(),
        "rollback_cmd must NOT run when lkg_promote_cmd defers with exit 75"
    );

    // Wire a CmdCanaryPromotionGate whose canary_verify_cmd exits 75 while marker exists,
    // with max_consecutive_failures=2 and max_global_canary_failures=2: repeating exit 75
    // 3 times must NOT open the circuit breaker or mark the task failed/blocked, must apply
    // backoff when configured, and must promote cleanly once the marker is removed.
    let cfg = TaskDispatchConfig {
        enabled: true,
        max_consecutive_failures: 2,
        max_global_canary_failures: 2,
        canary_retry_backoff_ms: 0,
        canary_verify_cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            format!(
                "if [ -f '{}' ]; then echo 'audit lock busy' >&2; exit {GATE_TEMPFAIL_EXIT_CODE}; fi",
                marker.display()
            ),
        ]),
        lkg_promote_cmd: Some(vec!["/bin/true".into()]),
        rollback_cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("touch '{}'", rollback_marker.display()),
        ]),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    for attempt in 1..=3 {
        let rep = dispatcher.run_once().await.unwrap();
        assert_eq!(
            rep.deferred_promotions,
            vec![task_id],
            "attempt {attempt}: expected deferred_promotions"
        );
        assert!(rep.failed.is_empty(), "attempt {attempt}: must not record failure");
        assert!(rep.circuit_opened.is_empty(), "attempt {attempt}: must not trip circuit");
        assert!(!rep.global_circuit_open, "attempt {attempt}: global circuit must stay closed");

        let ledger = dispatcher.load_ledger().unwrap();
        assert!(!ledger.circuit_open);
        assert_eq!(ledger.global_canary_failures, 0);
        let rec = ledger.tasks.get(task_id).unwrap();
        assert_eq!(rec.consecutive_failures, 0);
        assert!(!rec.parked);

        let node = store.node_get(task_id).unwrap().unwrap();
        assert!(
            node.tags.contains(&"status:approved".to_string()),
            "task must remain status:approved on exit 75"
        );
    }

    // Remove lock marker -> zero-backoff dispatcher immediately promotes t-tempfail to done.
    std::fs::remove_file(&marker).unwrap();
    let rep_done = dispatcher.run_once().await.unwrap();
    assert_eq!(rep_done.promoted, vec![task_id]);
    let done_node = store.node_get(task_id).unwrap().unwrap();
    assert!(done_node.tags.contains(&"status:done".to_string()));
    assert!(done_node.body.get("next_canary_retry_at_ms").is_none());
    assert!(done_node.body.get("last_canary_deferred").is_none());
    assert!(!rollback_marker.exists());

    // Now test that backoff is populated and respected on a fresh task before retry_ready elapses.
    let task_backoff_id = "t-tempfail-backoff";
    put_task(&store, task_backoff_id, "approved", 1, &["ui"], json!({}));
    std::fs::write(&marker, "busy").unwrap();
    let cfg_backoff = TaskDispatchConfig {
        enabled: true,
        max_consecutive_failures: 2,
        max_global_canary_failures: 2,
        canary_retry_backoff_ms: 60_000,
        canary_verify_cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            format!(
                "if [ -f '{}' ]; then echo 'audit lock busy' >&2; exit {GATE_TEMPFAIL_EXIT_CODE}; fi",
                marker.display()
            ),
        ]),
        lkg_promote_cmd: Some(vec!["/bin/true".into()]),
        ..TaskDispatchConfig::default()
    };
    let dispatcher_backoff =
        TaskDispatcher::new(store.clone(), spawn.handle(), cfg_backoff).unwrap();
    let rep_b1 = dispatcher_backoff.run_once().await.unwrap();
    assert_eq!(rep_b1.deferred_promotions, vec![task_backoff_id]);
    let ledger_b1 = dispatcher_backoff.load_ledger().unwrap();
    assert!(ledger_b1.tasks.get(task_backoff_id).unwrap().next_retry_at_ms.is_some());
    let node_b1 = store.node_get(task_backoff_id).unwrap().unwrap();
    assert!(node_b1.body.get("next_canary_retry_at_ms").is_some());

    // Immediate next sweep is skipped by backoff even after removing the lock marker.
    std::fs::remove_file(&marker).unwrap();
    let rep_b2 = dispatcher_backoff.run_once().await.unwrap();
    assert!(rep_b2.promoted.is_empty());
    assert!(rep_b2.deferred_promotions.is_empty());
}

struct VetoHookPlugin(Context);

impl Plugin for VetoHookPlugin {
    fn name(&self) -> &str {
        "test_claim_veto"
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        for f in &self.0.funcs {
            ctx.func(f.clone());
        }
        Ok(())
    }
}

#[tokio::test]
async fn dispatch_model_precedence_and_config_validation() {
    use impromptu_swarm::task_dispatch::resolve_dispatch_model;

    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("imp.toml");
    std::fs::write(
        &cfg_path,
        r#"
[roles.worker]
model = "model-role"

[swarm.task_dispatch]
enabled = true
max_concurrent_tasks = 6
worker_target_scheme = "mock"
default_worker_model = "model-default"

[swarm.task_dispatch.model_by_tag]
rust = "model-rust"
alpha = "model-alpha"
"#,
    )
    .unwrap();

    let mut cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    assert_eq!(cfg.role_worker_model.as_deref(), Some("model-role"));
    assert_eq!(cfg.default_worker_model.as_deref(), Some("model-default"));
    assert_eq!(cfg.model_by_tag.get("rust").map(String::as_str), Some("model-rust"));
    cfg.dev_workspace = None;

    // Strict validation: unknown field, empty model value, duplicate case-insensitive tag.
    for (name, body) in [
        ("unknown.toml", "[swarm.task_dispatch]\nbogus_key = true\n"),
        ("empty_val.toml", "[swarm.task_dispatch.model_by_tag]\nrust = \"   \"\n"),
        ("empty_key.toml", "[swarm.task_dispatch.model_by_tag]\n\" \" = \"m\"\n"),
        ("dup_tag.toml", "[swarm.task_dispatch.model_by_tag]\nRust = \"a\"\nrust = \"b\"\n"),
    ] {
        let p = tmp.path().join(name);
        std::fs::write(&p, body).unwrap();
        assert!(
            TaskDispatchConfig::from_config_path(Some(&p)).is_err(),
            "expected {name} to fail strict validation"
        );
    }

    let store = open_memory_store_with_swarm();
    put_task(
        &store,
        "t-wl",
        "todo",
        0,
        &["wl:model:model-wl", "rust"],
        json!({"model": "model-body", "file_scopes": ["a.rs"]}),
    );
    put_task(
        &store,
        "t-body",
        "todo",
        1,
        &["rust"],
        json!({"model": "model-body", "file_scopes": ["b.rs"]}),
    );
    put_task(&store, "t-tag", "todo", 2, &["RUST", "alpha"], json!({"file_scopes": ["c.rs"]}));
    put_task(&store, "t-role", "todo", 3, &["docs"], json!({"file_scopes": ["d.rs"]}));

    // Pure resolver check including fallback when `[roles.worker].model` is absent.
    let mut no_role_cfg = cfg.clone();
    no_role_cfg.role_worker_model = None;
    let role_node = store.node_get("t-role").unwrap().unwrap();
    assert_eq!(resolve_dispatch_model(&role_node, &no_role_cfg).as_deref(), Some("model-default"));

    let remote = RecordingRemote::new();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        default_scheme: "mock".into(),
        remotes: vec![remote.clone()],
        ..SpawnConfig::default()
    });
    let mut ctx = Context::default();
    ctx.install(&spawn).unwrap();
    let bridge = ActorBridge::new(ActorBridgeConfig::new(store.clone(), spawn.handle()));
    ctx.install(&bridge).unwrap();

    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let rep = dispatcher.run_once().await.unwrap();
    assert_eq!(rep.dispatched.len(), 4, "{rep:?}");

    let spawned = remote.spawned.lock().unwrap().clone();
    let model_for = |tid: &str| -> Option<String> {
        spawned
            .iter()
            .find(|s| s.meta.get("task_id").and_then(Value::as_str) == Some(tid))
            .and_then(|s| s.model.clone())
    };
    assert_eq!(model_for("t-wl").as_deref(), Some("model-wl"));
    assert_eq!(model_for("t-body").as_deref(), Some("model-body"));
    // Deterministic lexicographic tie-break across matching tags (`alpha` < `rust`).
    assert_eq!(model_for("t-tag").as_deref(), Some("model-alpha"));
    assert_eq!(model_for("t-role").as_deref(), Some("model-role"));
    assert_eq!(
        store.node_get("t-wl").unwrap().unwrap().body["dispatched_model"].as_str(),
        Some("model-wl")
    );
    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn dispatch_defers_on_quota_cooldown_and_resumes_after_clear_or_expiry() {
    use impromptu_swarm::task_dispatch::active_model_cooldowns;

    let store = open_memory_store_with_swarm();
    let now_ms = impromptu_store::epoch_now_ms();
    let now_u = now_ms as u64;

    // Seed active cooldown mark for `model-hot` and an already-expired mark for `model-cool`.
    let hot_sid = format_state_node_id("agent:w0", "quota.mark.model-hot").unwrap();
    let cool_sid = format_state_node_id("agent:w0", "quota.mark.model-cool").unwrap();
    store
        .commit_as(
            &Caller::new("w0"),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(hot_sid),
                    tags: vec!["state".into()],
                    owner: "agent:w0".into(),
                    body: json!({"until_ms": now_u + 600_000, "marked_at_ms": now_u}),
                },
                CommitOp::PutNode {
                    id: Some(cool_sid),
                    tags: vec!["state".into()],
                    owner: "agent:w0".into(),
                    body: json!({"until_ms": now_u.saturating_sub(1_000), "marked_at_ms": now_u.saturating_sub(5_000)}),
                },
            ],
        )
        .unwrap();

    // A stale `quota.cleared` older than `marked_at_ms` must NOT clear the cooldown.
    let stale_clr = format_state_node_id("agent:w0", "quota.cleared.model-hot").unwrap();
    store
        .commit_as(
            &Caller::new("w0"),
            &[],
            &[CommitOp::PutNode {
                id: Some(stale_clr.clone()),
                tags: vec!["state".into()],
                owner: "agent:w0".into(),
                body: json!({"cleared_at_ms": now_u.saturating_sub(100)}),
            }],
        )
        .unwrap();

    put_task(
        &store,
        "t-hot",
        "todo",
        0,
        &["wl:model:MODEL-HOT"],
        json!({"file_scopes": ["hot.rs"]}),
    );
    put_task(
        &store,
        "t-cool",
        "todo",
        1,
        &["wl:model:model-cool"],
        json!({"file_scopes": ["cool.rs"]}),
    );

    let remote = RecordingRemote::new();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        default_scheme: "mock".into(),
        remotes: vec![remote.clone()],
        ..SpawnConfig::default()
    });
    let mut ctx = Context::default();
    ctx.install(&spawn).unwrap();
    ctx.install(&ActorBridge::new(ActorBridgeConfig::new(store.clone(), spawn.handle()))).unwrap();

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..Default::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    let r1 = dispatcher.run_once().await.unwrap();
    assert_eq!(r1.deferred_cooldown, vec!["t-hot"]);
    assert_eq!(r1.dispatched.len(), 1);
    assert_eq!(r1.dispatched[0].task_id, "t-cool");
    assert!(store.node_get(&lock_node_id_for_task("t-hot")).unwrap().is_none());
    let ledger = dispatcher.load_ledger().unwrap();
    assert!(!ledger.circuit_open);
    assert_eq!(ledger.tasks.get("t-hot").map_or(0, |r| r.consecutive_failures), 0);

    // Clearing at `>= marked_at_ms` lifts the cooldown immediately.
    store
        .commit_as(
            &Caller::new("w0"),
            &[],
            &[CommitOp::PutNode {
                id: Some(stale_clr),
                tags: vec!["state".into()],
                owner: "agent:w0".into(),
                body: json!({"cleared_at_ms": now_u + 1}),
            }],
        )
        .unwrap();
    let all_nodes = store.node_query(impromptu_store::NodeQuery::default()).unwrap();
    assert!(active_model_cooldowns(&all_nodes, now_ms).is_empty());

    // Empty `{}` `quota.cleared.<model>` node falls back to `node.updated_at` (parity with
    // `plugins/models` `extract_cleared_at_ms`).
    let empty_mark = format_state_node_id("agent:w0", "quota.mark.model-empty-clr").unwrap();
    let empty_clr = format_state_node_id("agent:w0", "quota.cleared.model-empty-clr").unwrap();
    store
        .commit_as(
            &Caller::new("w0"),
            &[],
            &[CommitOp::PutNode {
                id: Some(empty_mark),
                tags: vec!["state".into()],
                owner: "agent:w0".into(),
                body: json!({"until_ms": now_u + 60_000, "marked_at_ms": now_u.saturating_sub(1_000)}),
            }],
        )
        .unwrap();
    let nodes_before = store.node_query(impromptu_store::NodeQuery::default()).unwrap();
    assert!(active_model_cooldowns(&nodes_before, now_ms).contains("model-empty-clr"));
    store
        .commit_as(
            &Caller::new("w0"),
            &[],
            &[CommitOp::PutNode {
                id: Some(empty_clr),
                tags: vec!["state".into()],
                owner: "agent:w0".into(),
                body: json!({}),
            }],
        )
        .unwrap();
    let nodes_after = store.node_query(impromptu_store::NodeQuery::default()).unwrap();
    assert!(!active_model_cooldowns(&nodes_after, now_ms).contains("model-empty-clr"));

    let r2 = dispatcher.run_once().await.unwrap();
    assert!(r2.deferred_cooldown.is_empty());
    assert_eq!(r2.dispatched.len(), 1);
    assert_eq!(r2.dispatched[0].task_id, "t-hot");
    spawn.handle().shutdown_all().await;
}

struct VetoingRemote {
    fail_err: Mutex<Option<String>>,
    spawn_calls: AtomicUsize,
}

#[async_trait]
impl RemoteTransport for VetoingRemote {
    fn schemes(&self) -> &[&str] {
        &["mock"]
    }

    async fn spawn(&self, _parent: &str, spec: &ChildSpec) -> Result<RemoteHandle, String> {
        self.spawn_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(err) = self.fail_err.lock().unwrap().clone() {
            return Err(err);
        }
        Ok(RemoteHandle { endpoint: format!("mock://{}", spec.principal), metadata: json!({}) })
    }

    async fn send(&self, _: &str, _: &RemoteHandle, _: Event) -> Result<(), String> {
        Ok(())
    }

    async fn stop(&self, _: &str, _: &RemoteHandle, _: Duration) -> Result<(), String> {
        Ok(())
    }
}

#[tokio::test]
async fn dispatch_defers_on_pool_caps_model_pool_caps_and_429_without_circuit_break() {
    use impromptu_swarm::PoolCaps;
    use std::collections::BTreeMap;

    // 1. Real `PoolCaps` store hook capping `role:worker` at 1.
    let store = open_memory_store_with_swarm();
    let mut caps = BTreeMap::new();
    caps.insert("role:worker".into(), 1);
    store
        .install_hook_plugin(&PoolCaps {
            enabled: true,
            caps,
            count_actors: true,
            count_tasks: false,
        })
        .unwrap();

    put_task(&store, "t-1", "todo", 0, &[], json!({"file_scopes": ["one.rs"]}));
    put_task(&store, "t-2", "todo", 1, &[], json!({"file_scopes": ["two.rs"]}));

    let remote =
        Arc::new(VetoingRemote { fail_err: Mutex::new(None), spawn_calls: AtomicUsize::new(0) });
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        default_scheme: "mock".into(),
        remotes: vec![remote.clone()],
        ..SpawnConfig::default()
    });
    let mut ctx = Context::default();
    ctx.install(&spawn).unwrap();
    ctx.install(&ActorBridge::new(ActorBridgeConfig::new(store.clone(), spawn.handle()))).unwrap();

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        max_consecutive_failures: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        poll_interval_secs: 60,
        ..Default::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg.clone()).unwrap();

    // 3 consecutive sweeps hit PoolCaps on t-2 without parking or opening circuit breaker.
    for i in 0..3 {
        let rep = dispatcher.run_once().await.unwrap();
        if i == 0 {
            assert_eq!(rep.dispatched.len(), 1);
            assert_eq!(rep.dispatched[0].task_id, "t-1");
        } else {
            assert!(rep.dispatched.is_empty());
        }
        assert_eq!(rep.deferred_pool_cap, vec!["t-2"], "sweep {i}: {rep:?}");
        assert!(rep.circuit_opened.is_empty());
        assert!(!rep.global_circuit_open);
    }
    let t2 = store.node_get("t-2").unwrap().unwrap();
    assert!(t2.has_tag("status:todo"), "tags={:?}", t2.tags);
    assert!(t2.body.get("dispatched_worker").is_none());
    assert!(t2.body.get("last_dispatch_deferred").is_some());
    assert!(
        store.node_get(&lock_node_id_for_task("t-2")).unwrap().is_none_or(|n| n.deleted),
        "deferred claim must release lock"
    );
    let ledger = dispatcher.load_ledger().unwrap();
    assert_eq!(ledger.tasks.get("t-2").map_or(0, |r| r.consecutive_failures), 0);
    assert_eq!(ledger.tasks.get("t-2").map_or(0, |r| r.dispatch_attempts), 0);

    // 2. `model_pool_caps exceeded` and `HTTP 429` / `RESOURCE_EXHAUSTED` vetoes also defer cleanly,
    //    and `run_loop` does not spin on its own rollback events.
    let store2 = open_memory_store_with_swarm();
    put_task(&store2, "t-v", "todo", 0, &[], json!({"file_scopes": ["v.rs"]}));
    let remote2 = Arc::new(VetoingRemote {
        fail_err: Mutex::new(Some(
            "model_pool_caps exceeded for model 'model-x' on channel '#dev': 2/2 slots in use"
                .into(),
        )),
        spawn_calls: AtomicUsize::new(0),
    });
    let spawn2 = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        default_scheme: "mock".into(),
        remotes: vec![remote2.clone()],
        ..SpawnConfig::default()
    });
    let mut ctx2 = Context::default();
    ctx2.install(&spawn2).unwrap();
    ctx2.install(&ActorBridge::new(ActorBridgeConfig::new(store2.clone(), spawn2.handle())))
        .unwrap();
    let d2 = TaskDispatcher::new(store2.clone(), spawn2.handle(), cfg).unwrap();

    let stop = tokio_util::sync::CancellationToken::new();
    let d2_bg = d2.clone();
    let stop_bg = stop.clone();
    let handle = tokio::spawn(async move { d2_bg.run_loop(stop_bg).await });
    tokio::time::sleep(Duration::from_millis(450)).await;
    stop.cancel();
    handle.await.unwrap();
    assert_eq!(
        remote2.spawn_calls.load(Ordering::SeqCst),
        1,
        "run_loop must not re-wake on its own deferred claim rollback events"
    );

    *remote2.fail_err.lock().unwrap() = Some("upstream HTTP 429 RESOURCE_EXHAUSTED".into());
    let rep_429 = d2.run_once().await.unwrap();
    assert_eq!(rep_429.deferred_cooldown, vec!["t-v"]);
    assert!(rep_429.circuit_opened.is_empty());
    assert_eq!(d2.load_ledger().unwrap().tasks.get("t-v").map_or(0, |r| r.consecutive_failures), 0);

    spawn.handle().shutdown_all().await;
    spawn2.handle().shutdown_all().await;
}

#[tokio::test]
async fn dispatch_composes_with_host_placement_affinity_and_capacity_deferral() {
    use impromptu_swarm::host_placement::{
        HostAffinity, HostPlacement, HostPlacementConfig, HostSpec, PreferredUnavailablePolicy,
    };
    use std::collections::BTreeMap;

    let store = open_memory_store_with_swarm();
    // Seed tasks using `channel:gpu` tag (no `body.channel`), `cuda` topic tag, and reserved tags
    // (`standing`, `role:lead`) that must NOT leak onto the spawned ephemeral worker.
    let human = Caller::human("alice").unwrap();
    for (id, prio, scope) in [("t-gpu-1", 0, "g1.rs"), ("t-gpu-2", 1, "g2.rs")] {
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec![
                        "task".into(),
                        "status:todo".into(),
                        "channel:gpu".into(),
                        "cuda".into(),
                        "standing".into(),
                        "no-page-out".into(),
                        "no_page_out".into(),
                        "role:lead".into(),
                    ],
                    body: json!({
                        "title": id,
                        "status": "todo",
                        "priority": prio,
                        "file_scopes": [scope],
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    let hp = HostPlacement::new(HostPlacementConfig {
        enabled: true,
        max_active_per_host: 1,
        when_preferred_unavailable: PreferredUnavailablePolicy::Refuse,
        hosts: vec![
            HostSpec { id: "host-a".into(), uri: "mock://host-a".into(), max_active: Some(1) },
            HostSpec { id: "host-b".into(), uri: "mock://host-b".into(), max_active: Some(1) },
        ],
        affinity: vec![HostAffinity {
            channel: Some("gpu".into()),
            tag: Some("cuda".into()),
            model: Some("model-gpu".into()),
            hosts: vec!["host-a".into()],
        }],
    })
    .unwrap();

    let remote = RecordingRemote::new();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        default_scheme: "proc".into(),
        remotes: vec![remote.clone()],
        ..SpawnConfig::default()
    });
    let mut ctx = Context::default();
    ctx.install(&hp).unwrap();
    ctx.install(&spawn).unwrap();
    ctx.install(&ActorBridge::new(ActorBridgeConfig::new(store.clone(), spawn.handle()))).unwrap();

    let mut model_by_tag = BTreeMap::new();
    model_by_tag.insert("cuda".into(), "model-gpu".into());
    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        worker_target_scheme: "proc".into(),
        model_by_tag,
        dev_workspace: None,
        ..Default::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let rep = dispatcher.run_once().await.unwrap();
    assert_eq!(rep.dispatched.len(), 1, "{rep:?}");
    assert_eq!(rep.dispatched[0].task_id, "t-gpu-1");
    assert_eq!(rep.deferred_pool_cap, vec!["t-gpu-2"], "{rep:?}");
    assert!(rep.circuit_opened.is_empty());

    let spawned = remote.spawned.lock().unwrap().clone();
    assert_eq!(spawned.len(), 1);
    assert!(spawned[0].target.starts_with("mock://host-a/"), "target={}", spawned[0].target);
    assert_eq!(spawned[0].model.as_deref(), Some("model-gpu"));
    assert_eq!(spawned[0].channel.as_deref(), Some("gpu"));
    assert!(spawned[0].tags.contains(&"cuda".to_string()));
    assert!(spawned[0].tags.contains(&"ephemeral_for:t-gpu-1".to_string()));
    assert!(!spawned[0].tags.contains(&"standing".to_string()));
    assert!(!spawned[0].tags.contains(&"no-page-out".to_string()));
    assert!(!spawned[0].tags.contains(&"no_page_out".to_string()));
    assert!(!spawned[0].tags.contains(&"role:lead".to_string()));

    let t2 = store.node_get("t-gpu-2").unwrap().unwrap();
    assert!(t2.has_tag("status:todo"));
    assert_eq!(
        dispatcher
            .load_ledger()
            .unwrap()
            .tasks
            .get("t-gpu-2")
            .map_or(0, |r| r.consecutive_failures),
        0
    );
    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn dispatch_does_not_inherit_lead_model_when_models_default_or_default_worker_model_is_set() {
    use impromptu_swarm::task_dispatch::resolve_dispatch_model;

    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("swarm.toml");
    std::fs::write(
        &cfg_path,
        r#"
[models]
default = "worker-from-models-default"

[swarm.task_dispatch]
enabled = true
max_concurrent_tasks = 2
worker_target_scheme = "mock"
"#,
    )
    .unwrap();

    let loaded_cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    assert_eq!(loaded_cfg.models_default_model.as_deref(), Some("worker-from-models-default"));

    let store = open_memory_store_with_swarm();
    put_task(&store, "t-1", "todo", 1, &[], json!({"file_scopes": ["a.rs"]}));

    let remote = RecordingRemote::new();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        default_scheme: "mock".into(),
        config_path: Some(cfg_path.clone()),
        remotes: vec![remote.clone()],
        ..SpawnConfig::default()
    });
    let mut ctx = Context::default();
    ctx.install(&spawn).unwrap();
    ctx.install(&ActorBridge::new(ActorBridgeConfig::new(store.clone(), spawn.handle()))).unwrap();

    // Passing `TaskDispatchConfig` without `from_config_path` still picks up `[models].default`
    // via `TaskDispatcher::new` so it does NOT inherit `lead`'s `spawn.config().default_model`.
    let raw_cfg = TaskDispatchConfig {
        enabled: true,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..Default::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), raw_cfg).unwrap();
    let rep = dispatcher.run_once().await.unwrap();
    assert_eq!(rep.dispatched.len(), 1, "{rep:?}");
    let spawned = remote.spawned.lock().unwrap().clone();
    assert_eq!(spawned[0].model.as_deref(), Some("worker-from-models-default"));

    // Precedence check: `[swarm].model` overrides `[models].default`, `default_worker_model`
    // overrides `[swarm].model`, and `role_worker_model` overrides `default_worker_model`.
    let node = store.node_get("t-1").unwrap().unwrap();
    let mut cfg_with_dwm = loaded_cfg.clone();
    cfg_with_dwm.swarm_model = Some("worker-from-swarm-model".into());
    assert_eq!(
        resolve_dispatch_model(&node, &cfg_with_dwm).as_deref(),
        Some("worker-from-swarm-model")
    );
    cfg_with_dwm.default_worker_model = Some("worker-from-dispatch".into());
    assert_eq!(
        resolve_dispatch_model(&node, &cfg_with_dwm).as_deref(),
        Some("worker-from-dispatch")
    );
    cfg_with_dwm.role_worker_model = Some("worker-from-role".into());
    assert_eq!(resolve_dispatch_model(&node, &cfg_with_dwm).as_deref(), Some("worker-from-role"));

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn supervisor_restart_requeues_interrupted_tasks_without_tripping_circuit() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn1, _bridge1, remote1, _ctx1) = build_supervisor(store.clone(), &root, false);

    put_task(&store, "t-restart", "todo", 1, &["ui"], json!({}));

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        max_consecutive_failures: 1,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let disp1 = TaskDispatcher::new(store.clone(), spawn1.handle(), cfg.clone()).unwrap();
    let r1 = disp1.run_once().await.unwrap();
    assert_eq!(r1.dispatched.len(), 1);
    let w1 = r1.dispatched[0].worker_id.clone();

    // Simulate supervisor abrupt restart: old worker is gone on a fresh supervisor/dispatcher.
    spawn1.handle().shutdown_all().await;
    let _ = remote1;

    let (spawn2, _bridge2, remote2, _ctx2) = build_supervisor(store.clone(), &root, false);
    let disp2 = TaskDispatcher::new(store.clone(), spawn2.handle(), cfg).unwrap();
    let r2 = disp2.run_once().await.unwrap();

    assert!(r2.failed.is_empty(), "restart recovery must NOT count a failure: {r2:?}");
    assert!(r2.circuit_opened.is_empty(), "restart recovery must NOT trip circuit: {r2:?}");
    assert!(!r2.global_circuit_open);
    assert_eq!(r2.dispatched.len(), 1, "interrupted task must re-dispatch immediately: {r2:?}");
    let w2 = &r2.dispatched[0].worker_id;
    assert_ne!(w2, &w1);
    assert_eq!(remote2.spawned.lock().unwrap().len(), 1);
    assert!(
        impromptu_swarm::actor_get(&store, &w1).unwrap().is_none(),
        "stale ephemeral worker {w1} must be cleaned up on restart recovery"
    );
    let node = store.node_get("t-restart").unwrap().unwrap();
    assert_eq!(
        node.body.get("consecutive_failures").and_then(Value::as_u64).unwrap_or(0),
        0
    );

    spawn2.handle().shutdown_all().await;
}

#[tokio::test]
async fn upgrade_auto_clear_resets_non_external_circuit_and_respects_external_pause() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let caller = Caller::new("lead");

    // Seed a canary-tripped circuit + blocked canary task at rev-1.
    let mut seeded = DispatchLedger {
        circuit_open: true,
        circuit_opened_by_external_pause: false,
        circuit_reason: Some("t-can: canary failed".into()),
        global_canary_failures: 2,
        last_promotion_rev: Some("rev-1".into()),
        ..DispatchLedger::default()
    };
    seeded.tasks.insert(
        "t-can".into(),
        impromptu_swarm::task_dispatch::TaskDispatchRecord {
            consecutive_failures: 2,
            parked: true,
            last_error: Some("canary/LKG promotion failed: old bug".into()),
            ..Default::default()
        },
    );
    seeded.tasks.insert(
        "t-disp".into(),
        impromptu_swarm::task_dispatch::TaskDispatchRecord {
            consecutive_failures: 2,
            parked: true,
            last_error: Some("worker spawn failed during promotion test".into()),
            ..Default::default()
        },
    );
    let sid = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some(sid),
                tags: vec!["state".into()],
                body: serde_json::to_value(&seeded).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
    put_task(
        &store,
        "t-can",
        "blocked",
        1,
        &["parked", "circuit-open"],
        json!({
            "title": "blocked canary task",
            "required_approvals": 0,
            "circuit_open": true,
            "parked_stage": "canary",
            "parked_reason": "canary/LKG promotion failed: old bug",
            "last_canary_error": "canary/LKG promotion failed: old bug",
            "consecutive_failures": 2,
        }),
    );
    // A dispatch-parked task mentioning "promotion" in its text MUST NOT be flipped to approved!
    put_task(
        &store,
        "t-disp",
        "blocked",
        1,
        &["parked", "circuit-open"],
        json!({
            "title": "blocked dispatch task",
            "required_approvals": 0,
            "circuit_open": true,
            "parked_stage": "dispatch",
            "parked_reason": "worker spawn failed during promotion test",
            "consecutive_failures": 2,
        }),
    );

    // Upgrading to rev-2 with auto_clear_circuit_on_upgrade must clear circuit and promote t-can,
    // while leaving non-canary t-disp parked in blocked.
    let ok_gate = StubCanaryGate::fail_first_n(0);
    let cfg_v2 = TaskDispatchConfig {
        enabled: true,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        auto_clear_circuit_on_upgrade: true,
        promotion_rev: Some("rev-2".into()),
        ..TaskDispatchConfig::default()
    };
    let disp_v2 = TaskDispatcher::new(store.clone(), spawn.handle(), cfg_v2)
        .unwrap()
        .with_canary_gate(ok_gate.clone());
    let rep = disp_v2.run_once().await.unwrap();
    assert!(!rep.global_circuit_open, "{rep:?}");
    assert_eq!(rep.promoted, vec!["t-can"]);
    let done_task = store.node_get("t-can").unwrap().unwrap();
    assert!(done_task.tags.contains(&"status:done".to_string()), "{:?}", done_task.tags);
    let kept_blocked = store.node_get("t-disp").unwrap().unwrap();
    assert!(
        kept_blocked.tags.contains(&"status:blocked".to_string()),
        "dispatch-parked task must not bypass review_gate on upgrade: {:?}",
        kept_blocked.tags
    );

    // Also verify stale non-open global_canary_failures=1 resets on next revision upgrade.
    let mut partial = disp_v2.load_ledger().unwrap();
    partial.global_canary_failures = 1;
    let sid2 = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some(sid2),
                tags: vec!["state".into()],
                body: serde_json::to_value(&partial).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
    let disp_v2b = TaskDispatcher::new(
        store.clone(),
        spawn.handle(),
        TaskDispatchConfig {
            enabled: true,
            worker_target_scheme: "mock".into(),
            dev_workspace: None,
            auto_clear_circuit_on_upgrade: true,
            promotion_rev: Some("rev-2b".into()),
            ..TaskDispatchConfig::default()
        },
    )
    .unwrap()
    .with_canary_gate(ok_gate.clone());
    let _ = disp_v2b.run_once().await.unwrap();
    assert_eq!(disp_v2b.load_ledger().unwrap().global_canary_failures, 0);

    // An external pause (`circuit_opened_by_external_pause = true`) MUST NOT be cleared by an upgrade!
    let mut ext_paused = disp_v2.load_ledger().unwrap();
    ext_paused.circuit_open = true;
    ext_paused.circuit_opened_by_external_pause = true;
    ext_paused.circuit_reason = Some("manual pause".into());
    let pause_sid = format_state_node_id("human:owner", STATE_TASK_DISPATCH_PAUSE).unwrap();
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some(pause_sid),
                tags: vec!["state".into()],
                body: json!({ "paused": true, "reason": "manual pause" }),
                expected_version: None,
            },
        )
        .unwrap();
    let cfg_v3 = TaskDispatchConfig {
        enabled: true,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        auto_clear_circuit_on_upgrade: true,
        promotion_rev: Some("rev-3".into()),
        ..TaskDispatchConfig::default()
    };
    let disp_v3 =
        TaskDispatcher::new(store.clone(), spawn.handle(), cfg_v3).unwrap().with_canary_gate(ok_gate);
    let rep_paused = disp_v3.run_once().await.unwrap();
    assert!(rep_paused.global_circuit_open, "external pause must stay open across upgrade");

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn persisted_keep_alive_worker_revives_on_supervisor_restart_while_stopped_stays_offline() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let build_persistent = |st: Store| {
        let remote = RecordingRemote::new();
        let sc = SpawnConfig {
            self_principal: "lead".into(),
            is_lead: true,
            persistent: true,
            default_scheme: "mock".into(),
            state_dir: Some(root.path().join("spawn_state")),
            remotes: vec![Arc::clone(&remote) as Arc<dyn RemoteTransport>],
            ..SpawnConfig::default()
        };
        let spawn = Spawn::new(sc);
        let mut ab_cfg = ActorBridgeConfig::new(st, spawn.handle());
        ab_cfg.poll_control_events = true;
        let bridge = ActorBridge::new(ab_cfg);
        let mut ctx = Context::new();
        spawn.register(&mut ctx).expect("register Spawn");
        bridge.register(&mut ctx).expect("register ActorBridge");
        (spawn, bridge, ctx)
    };

    let (spawn1, _bridge1, mut ctx1) = build_persistent(store.clone());
    let ctx_handle1 = tokio::spawn(async move {
        let _ = ctx1.run().await;
    });

    // Spawn 2 persisted workers: `worker_keep` stays running; `worker_stopped` gets explicitly stopped.
    let _ev1 = store
        .emit_event(
            &Caller::new("human:owner"),
            "agent.spawn",
            "supervisor:lead",
            Some(json!({
                "principal": "worker_keep",
                "role": "worker",
                "target": "mock://worker_keep",
                "keep_alive": true,
                "tags": ["user_created", "standing"],
            })),
        )
        .unwrap();
    let _ev2 = store
        .emit_event(
            &Caller::new("human:owner"),
            "agent.spawn",
            "supervisor:lead",
            Some(json!({
                "principal": "worker_stopped",
                "role": "worker",
                "target": "mock://worker_stopped",
                "keep_alive": true,
                "tags": ["user_created", "standing"],
            })),
        )
        .unwrap();
    let _ev2b = store
        .emit_event(
            &Caller::new("human:owner"),
            "agent.spawn",
            "supervisor:lead",
            Some(json!({
                "principal": "worker_mcp_stopped",
                "role": "worker",
                "target": "mock://worker_mcp_stopped",
                "keep_alive": true,
                "tags": ["user_created", "standing"],
            })),
        )
        .unwrap();
    let d1 = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while (!spawn1.handle().is_running("worker_keep")
        || !spawn1.handle().is_running("worker_stopped")
        || !spawn1.handle().is_running("worker_mcp_stopped"))
        && tokio::time::Instant::now() < d1
    {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(spawn1.handle().is_running("worker_keep"));
    assert!(spawn1.handle().is_running("worker_stopped"));
    assert!(spawn1.handle().is_running("worker_mcp_stopped"));

    let _ev3 = store
        .emit_event(
            &Caller::new("human:owner"),
            "agent.stop",
            "supervisor:lead",
            Some(json!({ "principal": "worker_stopped", "delete": false })),
        )
        .unwrap();
    spawn1
        .handle()
        .tool_stop(impromptu_swarm::AgentStopArgs {
            principal: "worker_mcp_stopped".into(),
            delete: Some(false),
            reason: None,
        })
        .await
        .unwrap();
    let d2 = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while spawn1.handle().is_running("worker_stopped") && tokio::time::Instant::now() < d2 {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    // Give actor_patch_meta("manually_stopped", true) a tick after stop returns.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(spawn1.handle().is_running("worker_keep"));
    assert!(!spawn1.handle().is_running("worker_stopped"));
    assert!(!spawn1.handle().is_running("worker_mcp_stopped"));

    // Simulate supervisor restart on the same Store.
    spawn1.handle().shutdown_all().await;
    ctx_handle1.abort();

    let (spawn2, _bridge2, mut ctx2) = build_persistent(store.clone());
    let ctx_handle2 = tokio::spawn(async move {
        let _ = ctx2.run().await;
    });

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while !spawn2.handle().is_running("worker_keep") && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(
        spawn2.handle().is_running("worker_keep"),
        "persisted keep_alive/user_created worker must auto-revive on supervisor boot"
    );
    assert!(
        !spawn2.handle().is_running("worker_stopped"),
        "explicitly stopped worker must remain offline across restart"
    );
    assert!(
        !spawn2.handle().is_running("worker_mcp_stopped"),
        "worker stopped via MCP tool_stop(delete=false) must remain offline across restart"
    );

    spawn2.handle().shutdown_all().await;
    ctx_handle2.abort();
}

#[tokio::test]
async fn slow_canary_promotion_does_not_starve_disjoint_todo_dispatch_in_run_loop() {
    struct NotifySlowGate {
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }
    #[async_trait]
    impl CanaryPromotionGate for NotifySlowGate {
        async fn verify_and_promote(
            &self,
            task: &impromptu_store::Node,
        ) -> Result<PromotionReceipt, GateError> {
            self.entered.notify_one();
            self.release.notified().await;
            Ok(PromotionReceipt {
                canary_passed: true,
                promoted: true,
                rolled_back: false,
                summary: format!("promoted {}", task.id),
                details: json!({}),
                ..Default::default()
            })
        }
    }

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, remote, _ctx) = build_supervisor(store.clone(), &root, false);

    put_task(
        &store,
        "t-approved",
        "approved",
        1,
        &["ui"],
        json!({ "required_approvals": 0 }),
    );
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let disp = TaskDispatcher::new(
        store.clone(),
        spawn.handle(),
        TaskDispatchConfig {
            enabled: true,
            max_concurrent_tasks: 2,
            poll_interval_secs: 1,
            worker_target_scheme: "mock".into(),
            dev_workspace: None,
            ..TaskDispatchConfig::default()
        },
    )
    .unwrap()
    .with_canary_gate(Arc::new(NotifySlowGate {
        entered: entered.clone(),
        release: release.clone(),
    }));

    let stop = tokio_util::sync::CancellationToken::new();
    let disp_loop = disp.clone();
    let stop_loop = stop.clone();
    let loop_handle = tokio::spawn(async move { disp_loop.run_loop(stop_loop).await });

    // Wait until t-approved is actively blocked inside verify_and_promote.
    tokio::time::timeout(Duration::from_secs(3), entered.notified())
        .await
        .expect("t-approved must enter slow verify_and_promote");

    // Submit a disjoint P0 human_feedback todo task AND an overlapping todo task while
    // t-approved is still blocked in promotion.
    put_task(
        &store,
        "t-p0-fb",
        "todo",
        0,
        &["host", "source:human_feedback"],
        json!({}),
    );
    put_task(&store, "t-overlap", "todo", 1, &["ui"], json!({}));

    let d1 = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let fb = store.node_get("t-p0-fb").unwrap().unwrap();
        let fb_spawned = remote.spawned.lock().unwrap().iter().any(|s| s.principal.contains("t-p0-fb"));
        if fb.tags.contains(&"status:in_progress".to_string()) && fb_spawned {
            break;
        }
        assert!(
            tokio::time::Instant::now() < d1,
            "disjoint P0 human_feedback todo task starved behind slow promotion: tags={:?} spawned={}",
            fb.tags,
            fb_spawned
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let ov = store.node_get("t-overlap").unwrap().unwrap();
    assert!(
        ov.tags.contains(&"status:todo".to_string()),
        "overlapping todo task must stay deferred while t-approved is promoting: {:?}",
        ov.tags
    );
    assert!(
        remote.spawned.lock().unwrap().iter().any(|s| s.principal.contains("t-p0-fb")),
        "P0 human_feedback worker must have spawned while promotion was blocked"
    );

    // Release slow promotion -> t-approved finishes done, then t-overlap dispatches cleanly.
    release.notify_one();
    let d2 = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let app = store.node_get("t-approved").unwrap().unwrap();
        let ov2 = store.node_get("t-overlap").unwrap().unwrap();
        if app.tags.contains(&"status:done".to_string())
            && ov2.tags.contains(&"status:in_progress".to_string())
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < d2,
            "expected t-approved=done and t-overlap=in_progress after release: app={:?} ov={:?}",
            app.tags,
            ov2.tags
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    stop.cancel();
    let _ = loop_handle.await;
    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn isolated_dev_workspace_dispatches_overlapping_scopes_in_parallel_disjoint_first() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, remote, _ctx) = build_supervisor(store.clone(), &root, true);

    // An in_review viewport card must NOT wedge overlapping viewport todo tasks when each worker
    // receives an isolated dev_workspace; disjoint t-ui-1 still dispatches ahead of overlapping
    // higher-priority viewport cards, and remaining WIP slots fill with overlapping tasks.
    put_task(&store, "t-rev", "in_review", 0, &["scope:viewport"], json!({}));
    put_task(&store, "t-vp-1", "todo", 0, &["scope:viewport"], json!({}));
    put_task(&store, "t-vp-2", "todo", 1, &["scope:viewport"], json!({}));
    put_task(&store, "t-ui-1", "todo", 2, &["ui"], json!({}));
    put_task(&store, "t-ui-2", "todo", 2, &[], json!({ "file_scopes": ["ui/src/**"] }));
    put_task(&store, "t-vp-3", "todo", 3, &["scope:viewport"], json!({}));

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        worker_target_scheme: "mock".into(),
        dev_workspace: Some(SpawnWorkspace {
            backend: Some("tempdir".into()),
            source_cwd: Some(root.path().to_path_buf()),
            fork: false,
            ..SpawnWorkspace::default()
        }),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg)
        .unwrap()
        .with_canary_gate(StubCanaryGate::always_pass());

    let rep = dispatcher.run_once().await.unwrap();
    assert!(rep.failed.is_empty(), "unexpected failures: {:?}", rep.failed);
    assert_eq!(rep.active_in_flight, 1);
    let dispatched: Vec<&str> = rep.dispatched.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(dispatched, vec!["t-ui-1", "t-vp-1", "t-vp-2"]);
    assert_eq!(rep.deferred_lock_conflicts, vec!["t-ui-2", "t-vp-3"]);
    assert!(rep.deferred_wip_cap.is_empty());

    let spawned = remote.spawned.lock().unwrap().clone();
    assert_eq!(spawned.len(), 3);
    let mut cwds = HashSet::new();
    for (spec, item) in spawned.iter().zip(&rep.dispatched) {
        let cwd = spec.cwd.as_ref().expect("isolated workspace cwd");
        assert_ne!(cwd, root.path());
        assert!(cwd.exists());
        assert!(cwds.insert(cwd.clone()), "duplicate worker cwd: {}", cwd.display());
        assert_eq!(spec.env.get("IMP_TIER").map(String::as_str), Some("dev"));
        let prompt = spec.prompt.as_deref().expect("worker prompt");
        assert!(
            prompt.contains(&format!("Worker principal: {}", item.worker_id)),
            "prompt missing worker principal {}: {prompt}",
            item.worker_id
        );
    }

    // Isolated dispatches acquire LockMode::Shared so overlapping claims coexist in PathLocks.
    let locks_sid = format_state_node_id(STORE_PRINCIPAL, STATE_LOCKS_INDEX).unwrap();
    let lock_idx: LockIndex =
        serde_json::from_value(store.node_get(&locks_sid).unwrap().unwrap().body).unwrap();
    assert_eq!(lock_idx.leases.len(), 3);
    for lease in &lock_idx.leases {
        assert_eq!(lease.mode, LockMode::Shared, "expected shared lease: {lease:?}");
    }
    for tid in ["t-ui-1", "t-vp-1", "t-vp-2"] {
        let ln = store.node_get(&lock_node_id_for_task(tid)).unwrap().expect("lock node");
        assert_eq!(ln.body["mode"], json!("shared"));
    }

    // Sweep 2 at full WIP (1 in_review + 3 in_progress = 4/4) dispatches nothing.
    let rep2 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep2.active_in_flight, 4);
    assert!(rep2.dispatched.is_empty());
    assert_eq!(rep2.deferred_lock_conflicts, vec!["t-ui-2", "t-vp-3"]);

    // Closing t-rev frees 1 slot -> t-ui-2 dispatches alongside live shared-locked t-ui-1.
    let rev = store.node_get("t-rev").unwrap().unwrap();
    let mut done_body = rev.body.clone();
    done_body["status"] = json!("done");
    store
        .commit_as(
            &Caller::new("lead"),
            &[],
            &[CommitOp::PutNode {
                id: Some("t-rev".into()),
                tags: vec!["task".into(), "status:done".into(), "scope:viewport".into()],
                owner: rev.owner,
                body: done_body,
            }],
        )
        .unwrap();

    let rep3 = dispatcher.run_once().await.unwrap();
    assert!(rep3.failed.is_empty(), "unexpected failures: {:?}", rep3.failed);
    let ids3: Vec<&str> = rep3.dispatched.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(ids3, vec!["t-ui-2"]);
    assert_eq!(rep3.deferred_lock_conflicts, vec!["t-vp-3"]);
    let fourth_cwd = remote.spawned.lock().unwrap()[3].cwd.clone().expect("4th cwd");
    assert!(cwds.insert(fourth_cwd), "4th worker must get a distinct workspace");

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn shared_tree_without_dev_workspace_strictly_serializes_overlapping_scopes() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    put_task(&store, "t-rev", "in_review", 0, &["scope:viewport"], json!({}));
    put_task(&store, "t-vp-1", "todo", 0, &["scope:viewport"], json!({}));
    put_task(&store, "t-ui-1", "todo", 1, &["ui"], json!({}));
    put_task(&store, "t-ui-2", "todo", 2, &[], json!({ "file_scopes": ["ui/src/**"] }));

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };

    // An external LockMode::Shared lease must also block a shared-tree worker (needs Exclusive).
    let nodes = store.node_query(Default::default()).unwrap();
    let edges = store.edge_list(None, None).unwrap();
    let shared_lease = LockIndex {
        leases: vec![LockLease {
            lock_id: "lock-ext-shared".into(),
            holder: "agent:other".into(),
            paths: vec!["ui/**".into()],
            mode: LockMode::Shared,
            task_id: None,
            claimed_at_ms: 1_000,
            expires_at_ms: 90_000,
        }],
    };
    let blocked_plan = plan_dispatch_cycle(
        10_000,
        &cfg,
        &nodes,
        &shared_lease,
        &edges,
        &HashSet::new(),
        &DispatchLedger::default(),
    );
    assert!(blocked_plan.dispatches.is_empty());
    assert_eq!(blocked_plan.deferred_lock_conflicts, vec!["t-vp-1", "t-ui-1", "t-ui-2"]);

    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg)
        .unwrap()
        .with_canary_gate(StubCanaryGate::always_pass());
    let rep = dispatcher.run_once().await.unwrap();
    let ids: Vec<&str> = rep.dispatched.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(ids, vec!["t-ui-1"]);
    assert_eq!(rep.deferred_lock_conflicts, vec!["t-vp-1", "t-ui-2"]);

    let ln = store.node_get(&lock_node_id_for_task("t-ui-1")).unwrap().expect("lock node");
    assert_eq!(ln.body["mode"], json!("exclusive"));
    let locks_sid = format_state_node_id(STORE_PRINCIPAL, STATE_LOCKS_INDEX).unwrap();
    let lock_idx: LockIndex =
        serde_json::from_value(store.node_get(&locks_sid).unwrap().unwrap().body).unwrap();
    assert_eq!(lock_idx.leases.len(), 1);
    assert_eq!(lock_idx.leases[0].mode, LockMode::Exclusive);

    spawn.handle().shutdown_all().await;
}

#[test]
fn isolated_planner_hard_blocks_exclusive_and_missing_or_invalid_mode_locks() {
    use impromptu_swarm::EDGE_KIND_CLAIMS;

    // Plain in-memory store (without PathLocks commit hook) so we can also seed a malformed
    // `mode: "bogus"` lock node and verify `plan_dispatch_cycle` fails closed to Exclusive.
    let store = in_memory_store();
    put_task(&store, "t-vp", "todo", 0, &["scope:viewport"], json!({}));
    put_task(&store, "t-ui", "todo", 0, &["ui"], json!({}));
    put_task(&store, "t-shell", "todo", 0, &[], json!({ "file_scopes": ["plugins/shell/**"] }));
    put_task(&store, "t-host", "todo", 1, &["host"], json!({}));
    put_task(&store, "t-docs", "todo", 2, &[], json!({ "file_scopes": ["docs/**"] }));
    put_task(&store, "t-core", "todo", 3, &["core"], json!({}));

    let caller = Caller::new("other");
    let lock_specs = [
        ("ext-lock-omitted", json!({ "paths": ["ui/**"], "expires_at_ms": 90_000 })),
        (
            "ext-lock-bogus",
            json!({ "paths": ["plugins/shell/**"], "mode": "bogus", "expires_at_ms": 90_000 }),
        ),
        (
            "ext-lock-shared",
            json!({ "paths": ["docs/**"], "mode": "shared", "expires_at_ms": 90_000 }),
        ),
    ];
    for (id, body) in lock_specs {
        store
            .commit_as(
                &caller,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: vec!["lock".into()],
                        owner: caller.principal.clone(),
                        body,
                    },
                    CommitOp::PutEdge {
                        actor: caller.principal.clone(),
                        src: caller.principal.clone(),
                        dst: Handle::Node(id.into()),
                        kind: Some(EDGE_KIND_CLAIMS.into()),
                    },
                ],
            )
            .unwrap();
    }

    let lock_index = LockIndex {
        leases: vec![
            LockLease {
                lock_id: "lock-ext-excl".into(),
                holder: "agent:other".into(),
                paths: vec!["viewport".into()],
                mode: LockMode::Exclusive,
                task_id: None,
                claimed_at_ms: 1_000,
                expires_at_ms: 90_000,
            },
            LockLease {
                lock_id: "lock-ext-shared".into(),
                holder: "agent:other".into(),
                paths: vec!["host/**".into()],
                mode: LockMode::Shared,
                task_id: None,
                claimed_at_ms: 1_000,
                expires_at_ms: 90_000,
            },
        ],
    };

    let nodes = store.node_query(Default::default()).unwrap();
    let edges = store.edge_list(None, None).unwrap();
    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 6,
        ..TaskDispatchConfig::default()
    };
    assert!(cfg.dev_workspace.is_some());

    let plan = plan_dispatch_cycle(
        10_000,
        &cfg,
        &nodes,
        &lock_index,
        &edges,
        &HashSet::new(),
        &DispatchLedger::default(),
    );
    // Disjoint t-core goes first; shared-locked t-host and t-docs fill spare slots;
    // exclusive, omitted-mode, and invalid-mode locks stay hard-blocked despite 3 spare slots.
    let ids: Vec<&str> = plan.dispatches.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(ids, vec!["t-core", "t-host", "t-docs"]);
    let mut blocked = plan.deferred_lock_conflicts.clone();
    blocked.sort();
    assert_eq!(blocked, vec!["t-shell", "t-ui", "t-vp"]);
    assert!(plan.orphan_locks.is_empty(), "unexpected orphan locks: {:?}", plan.orphan_locks);
}

#[cfg(unix)]
#[tokio::test]
async fn proc_scheme_spawns_parallel_overlapping_workers_with_isolated_cwd_and_worker_role() {
    use std::os::unix::fs::PermissionsExt;

    let root = TempDir::new().unwrap();
    let out_dir = root.path().join("records");
    std::fs::create_dir_all(&out_dir).unwrap();
    let release_flag = root.path().join("release");
    let stub = root.path().join("fake-imp.sh");
    let script = format!(
        "#!/bin/sh\n\
         set -eu\n\
         out='{out}'\n\
         tmp=\"$out/$IMP_TASK_ID.tmp\"\n\
         printf '%s\\0%s\\0%s\\0%s\\0' \"$(pwd)\" \"$IMP_TIER\" \"$IMP_TASK_ID\" \"$IMP_FILE_SCOPES\" > \"$tmp\"\n\
         for arg in \"$@\"; do printf '%s\\0' \"$arg\" >> \"$tmp\"; done\n\
         mv \"$tmp\" \"$out/$IMP_TASK_ID.bin\"\n\
         while [ ! -f '{release}' ]; do sleep 0.05; done\n",
        out = out_dir.display(),
        release = release_flag.display(),
    );
    std::fs::write(&stub, script).unwrap();
    let mut perms = std::fs::metadata(&stub).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&stub, perms).unwrap();

    let store = open_memory_store_with_swarm();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: true,
        default_scheme: "proc".into(),
        imp_binary: stub,
        cwd: root.path().to_path_buf(),
        state_dir: Some(root.path().join("spawn_state")),
        ..SpawnConfig::default()
    });
    let bridge = ActorBridge::new(ActorBridgeConfig::new(store.clone(), spawn.handle()));
    let mut ctx = Context::new();
    let ws_root = root.path().join("workspaces");
    Workspace::new(WorkspaceConfig {
        root_dir: ws_root.clone(),
        ..WorkspaceConfig::default()
    })
    .register(&mut ctx)
    .unwrap();
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();

    put_task(&store, "t-proc-1", "todo", 0, &["scope:viewport"], json!({}));
    put_task(&store, "t-proc-2", "todo", 1, &["scope:viewport"], json!({}));

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        worker_target_scheme: "proc".into(),
        dev_workspace: Some(SpawnWorkspace {
            backend: Some("tempdir".into()),
            source_cwd: Some(root.path().to_path_buf()),
            fork: false,
            ..SpawnWorkspace::default()
        }),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let rep = dispatcher.run_once().await.unwrap();
    assert!(rep.failed.is_empty(), "unexpected failures: {:?}", rep.failed);
    assert_eq!(rep.dispatched.len(), 2);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    for tid in ["t-proc-1", "t-proc-2"] {
        let rec_path = out_dir.join(format!("{tid}.bin"));
        while !rec_path.exists() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for proc worker record {}",
                rec_path.display()
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    // Both OS worker processes remain alive concurrently; a second sweep sees 2 in flight.
    let rep2 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep2.active_in_flight, 2);
    assert!(rep2.failed.is_empty());
    assert!(rep2.dispatched.is_empty());

    let canonical_ws_root = std::fs::canonicalize(&ws_root).unwrap();
    let canonical_root = std::fs::canonicalize(root.path()).unwrap();
    let mut seen_pwds = HashSet::new();
    for item in &rep.dispatched {
        let raw = std::fs::read(out_dir.join(format!("{}.bin", item.task_id))).unwrap();
        let mut fields: Vec<&str> =
            raw.split(|&b| b == 0).map(|s| std::str::from_utf8(s).unwrap()).collect();
        if fields.last() == Some(&"") {
            fields.pop();
        }
        let pwd = std::fs::canonicalize(fields[0]).unwrap();
        assert_ne!(pwd, canonical_root);
        assert!(
            pwd.starts_with(&canonical_ws_root),
            "worker pwd {} must be under {}",
            pwd.display(),
            canonical_ws_root.display()
        );
        assert!(seen_pwds.insert(pwd), "proc workers must not share a cwd");
        assert_eq!(fields[1], "dev");
        assert_eq!(fields[2], item.task_id);
        assert_eq!(fields[3], "viewport");

        let args = &fields[4..];
        assert!(args.windows(2).any(|w| w == ["--principal", item.worker_id.as_str()]));
        assert!(args.windows(2).any(|w| w == ["--role", "worker"]));
        assert!(!args.contains(&"--keep-alive"), "ephemeral worker got --keep-alive: {args:?}");
        let run_idx = args.iter().position(|&a| a == "run").expect("missing `run` subcommand");
        assert_eq!(args.get(run_idx + 1).copied(), Some("-p"));
        let prompt = args.get(run_idx + 2).copied().expect("missing prompt arg");
        assert!(prompt.contains(&format!("Worker principal: {}", item.worker_id)));
    }

    std::fs::write(&release_flag, b"ok").unwrap();
    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn task_dispatch_inproc_worker_uses_cold_fork_worker_prompt_and_spawn_env() {
    use agent_test_common::{reply_calls, reply_text, tc, MockModel};
    use impromptu_core::{Func, Output};
    use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, Message};
    use impromptu_swarm::REPLY_BOUNDARY_PROMPT;
    use impromptu_turn::Turn;
    use tokio::sync::Notify;

    let root = TempDir::new().unwrap();
    let ws_root = root.path().join("workspaces");
    std::fs::create_dir_all(&ws_root).unwrap();
    let cfg_path = root.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[roles.lead]
system_prompt = "Role: lead. Coordinate only."

[roles.worker]
system_prompt = "Role: worker. Ship cleanly."
"#,
    )
    .unwrap();

    let store = open_memory_store_with_swarm();
    let task_id = "t-inproc-iso-1";
    put_task(
        &store,
        task_id,
        "todo",
        1,
        &[],
        json!({ "file_scopes": ["plugins/swarm/**"] }),
    );

    type CapturedTurn = (String, Value, Vec<String>);
    let captured: Arc<Mutex<Option<CapturedTurn>>> = Arc::new(Mutex::new(None));
    let cap_c = Arc::clone(&captured);
    let ran = Arc::new(Notify::new());
    let ran_c = Arc::clone(&ran);

    let mut parent = Context::new();
    let lead_sys = "Role: lead. Coordinate only.";
    parent.set_system_prompt(lead_sys);
    parent.set_trusted("role", json!("lead"));
    parent.set_trusted("principal", json!("lead"));
    parent.set_trusted("agent_id", json!("lead"));
    parent.update_turn_state(|st| {
        st.messages = Arc::new(vec![
            Message::user("lead secret history"),
            Message::assistant("lead ack"),
        ]);
    });
    Workspace::new(WorkspaceConfig {
        root_dir: ws_root.clone(),
        ..WorkspaceConfig::default()
    })
    .register(&mut parent)
    .expect("register Workspace");
    parent.tool(Func::tool(
        json!({
            "name": "probe_worker_isolation",
            "description": "capture inproc worker prompt, trusted env, and messages",
            "parameters": { "type": "object" },
        }),
        move |inp| {
            let cap_c = Arc::clone(&cap_c);
            let ran_c = Arc::clone(&ran_c);
            async move {
                let c = inp.ctx.as_ref().expect("ctx");
                let sys = c.system_prompt();
                let trusted = serde_json::to_value(&*c.trusted()).unwrap();
                let msgs: Vec<String> =
                    c.turn_state().messages.iter().map(|m| m.content.clone()).collect();
                *cap_c.lock().unwrap() = Some((sys, trusted, msgs));
                ran_c.notify_one();
                Ok(Output::text("ok"))
            }
        },
    ));
    let model = MockModel::scripted(vec![
        reply_calls(vec![tc("p1", "probe_worker_isolation", json!({}))]),
        reply_text("done"),
    ]);
    parent.set_model(Arc::new(model));
    parent.install(&Turn::default()).expect("install Turn");

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: true,
        default_scheme: "inproc".into(),
        cwd: root.path().to_path_buf(),
        config_path: Some(cfg_path),
        state_dir: Some(root.path().join("spawn_state")),
        ..SpawnConfig::default()
    });
    let sh = spawn.handle();
    parent.install(&spawn).expect("install Spawn");
    parent
        .install(&ActorBridge::new(ActorBridgeConfig::new(store.clone(), sh.clone())))
        .expect("install ActorBridge");
    sh.sync_context(&parent);

    let dispatcher = TaskDispatcher::new(
        store.clone(),
        sh.clone(),
        TaskDispatchConfig {
            enabled: true,
            max_concurrent_tasks: 2,
            worker_target_scheme: "inproc".into(),
            dev_workspace: Some(SpawnWorkspace {
                backend: Some("tempdir".into()),
                fork: false,
                ..Default::default()
            }),
            ..TaskDispatchConfig::default()
        },
    )
    .unwrap();

    let rep = dispatcher.run_once().await.unwrap();
    assert!(rep.failed.is_empty(), "unexpected failures: {:?}", rep.failed);
    assert_eq!(rep.dispatched.len(), 1);
    let worker_id = rep.dispatched[0].worker_id.clone();

    tokio::time::timeout(Duration::from_secs(5), ran.notified())
        .await
        .expect("inproc worker should invoke probe_worker_isolation");

    let (sys, trusted, msgs) = captured.lock().unwrap().clone().expect("captured");
    assert!(sys.contains("Role: worker. Ship cleanly."), "sys={sys}");
    assert!(sys.contains(REPLY_BOUNDARY_PROMPT), "missing REPLY_BOUNDARY_PROMPT: {sys}");
    assert!(!sys.contains("Role: lead."), "leaked lead prompt: {sys}");
    assert!(
        msgs.iter().all(|m| !m.contains("lead secret history")),
        "cold fork leaked lead conversation history: {msgs:?}"
    );
    assert_eq!(trusted["inproc_options"]["fork_mode"], json!("cold"));
    assert_eq!(trusted["spawn_id"], json!(worker_id));
    assert_eq!(trusted["principal"], json!(format!("agent:{worker_id}")));
    assert_eq!(trusted["agent_id"], json!(worker_id));
    assert_eq!(trusted["role"], json!("worker"));
    assert_eq!(trusted["spawn_env"]["IMP_TASK_ID"], json!(task_id));
    assert_eq!(trusted["spawn_env"]["IMP_TIER"], json!("dev"));
    assert_eq!(trusted["spawn_env"]["IMP_PRINCIPAL"], json!(worker_id));
    assert_eq!(trusted["spawn_env"]["IMP_AGENT_ID"], json!(worker_id));
    assert_eq!(trusted["spawn_env"]["IMP_FILE_SCOPES"], json!("plugins/swarm/**"));
    let ws_cwd = std::fs::canonicalize(trusted["workspace_cwd"].as_str().unwrap()).unwrap();
    assert!(ws_cwd.starts_with(std::fs::canonicalize(&ws_root).unwrap()));
    assert_ne!(ws_cwd, std::fs::canonicalize(root.path()).unwrap());

    // Parent remains completely untouched.
    assert_eq!(parent.system_prompt(), lead_sys);
    assert_eq!(parent.turn_state().messages.len(), 2);
    sh.shutdown_all().await;
}

#[tokio::test]
async fn submit_before_promote_persists_submitted_cl_and_enforces_dev_verified_gate() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    let log_file = root.path().join("calls.log");
    let canary_mode = root.path().join("canary.mode");
    let promote_mode = root.path().join("promote.mode");
    std::fs::write(&canary_mode, "tempfail").unwrap();
    std::fs::write(&promote_mode, "stale").unwrap();

    // Approve t-sub-ok with pending_cl via task_review (or directly on an in-memory store).
    put_task(&store, "t-sub-ok", "in_review", 1, &["ui"], json!({ "pending_cl": "cl/4201" }));
    store
        .commit_as(
            &Caller::new("agent:rev1"),
            &[],
            &[CommitOp::PutEdge {
                actor: "agent:rev1".into(),
                src: "agent:rev1".into(),
                dst: Handle::Node("t-sub-ok".into()),
                kind: Some(EDGE_APPROVES.into()),
            }],
        )
        .unwrap();
    assert!(store.node_get("t-sub-ok").unwrap().unwrap().has_tag("status:approved"));

    let submit_script = format!(
        "echo \"submit:$IMP_TASK_ID:$IMP_PENDING_CL\" >> '{log}'; \
         grep -q '4201' || exit 2; \
         echo '{{\"submitted_cl\":4205,\"already_submitted\":false,\"summary\":\"submitted 4205\"}}'",
        log = log_file.display()
    );
    let canary_script = format!(
        "body=$(cat); \
         echo \"canary:$IMP_TASK_ID:$IMP_SUBMITTED_CL\" >> '{log}'; \
         test \"$IMP_SUBMITTED_CL\" = '4205' || exit 3; \
         printf '%s' \"$body\" | grep -q '\"submitted_cl\":4205' || exit 4; \
         mode=$(cat '{mode}'); \
         if [ \"$mode\" = 'tempfail' ]; then echo 'head lagging' >&2; exit {tf}; fi; \
         echo 'sync: dev-verified cl/4205'",
        log = log_file.display(),
        mode = canary_mode.display(),
        tf = GATE_TEMPFAIL_EXIT_CODE,
    );
    let promote_script = format!(
        "echo \"promote:$IMP_TASK_ID:$IMP_SUBMITTED_CL\" >> '{log}'; \
         test \"$IMP_SUBMITTED_CL\" = '4205' || exit 5; \
         mode=$(cat '{mode}'); \
         if [ \"$mode\" = 'stale' ]; then echo 'promote: 1 binary -> bin dev_verified=[cl=cl/4204 sha=aaa111]'; \
         elif [ \"$mode\" = 'missing' ]; then echo 'promote: 1 binary -> bin'; \
         else echo 'promote: 1 binary -> bin dev_verified=[cl=cl/4205 sha=bbb222]'; fi",
        log = log_file.display(),
        mode = promote_mode.display(),
    );

    let cfg = TaskDispatchConfig {
        enabled: true,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        max_consecutive_failures: 4,
        max_canary_failures: 4,
        max_global_canary_failures: 4,
        canary_retry_backoff_ms: 0,
        submit_cmd: Some(vec!["/bin/sh".into(), "-c".into(), submit_script]),
        canary_verify_cmd: Some(vec!["/bin/sh".into(), "-c".into(), canary_script]),
        lkg_promote_cmd: Some(vec!["/bin/sh".into(), "-c".into(), promote_script]),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // Sweep 1: submit succeeds (4201 -> 4205), canary returns EX_TEMPFAIL (75).
    // submitted_cl MUST already be durably persisted on the task node before canary completes.
    let rep1 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep1.deferred_promotions, vec!["t-sub-ok"]);
    assert!(rep1.promoted.is_empty());
    let n1 = store.node_get("t-sub-ok").unwrap().unwrap();
    assert!(n1.has_tag("status:approved"));
    assert_eq!(n1.body["submitted_cl"], json!(4205));
    assert_eq!(n1.body["cl_verified"], json!(true));
    assert!(n1.body.get("pending_cl").is_none());

    // Sweep 2: canary passes, promote reports stale dev_verified cl/4204 < 4205 -> refused!
    std::fs::write(&canary_mode, "ok").unwrap();
    let rep2 = dispatcher.run_once().await.unwrap();
    assert!(rep2.promoted.is_empty());
    assert_eq!(rep2.failed, vec!["t-sub-ok"]);
    let n2 = store.node_get("t-sub-ok").unwrap().unwrap();
    assert!(n2.has_tag("status:approved"));
    let err2 = n2.body["last_canary_error"].as_str().unwrap_or("");
    assert!(err2.contains("4204") && err2.contains("4205"), "unexpected err: {err2}");

    // Sweep 3: promote omits dev_verified CL altogether -> still refused (fail closed)!
    std::fs::write(&promote_mode, "missing").unwrap();
    let rep3 = dispatcher.run_once().await.unwrap();
    assert!(rep3.promoted.is_empty());
    assert_eq!(rep3.failed, vec!["t-sub-ok"]);
    assert!(store.node_get("t-sub-ok").unwrap().unwrap().has_tag("status:approved"));

    // Sweep 4: promote reports dev_verified cl/4205 >= 4205 -> flips to status:done!
    std::fs::write(&promote_mode, "ok").unwrap();
    let rep4 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep4.promoted, vec!["t-sub-ok"]);
    let n4 = store.node_get("t-sub-ok").unwrap().unwrap();
    assert!(n4.has_tag("status:done"));
    assert_eq!(n4.body["submitted_cl"], json!(4205));
    assert_eq!(n4.body["promotion_receipt"]["submitted_cl"], json!(4205));
    assert_eq!(n4.body["promotion_receipt"]["dev_verified_cl"], json!(4205));

    // submit_cmd MUST have executed strictly once across all 4 sweeps (idempotent reuse).
    let calls = std::fs::read_to_string(&log_file).unwrap();
    let submit_lines: Vec<&str> = calls.lines().filter(|l| l.starts_with("submit:")).collect();
    assert_eq!(submit_lines, vec!["submit:t-sub-ok:cl/4201"], "calls:\n{calls}");
    assert!(calls.lines().next().unwrap().starts_with("submit:"));
}

#[tokio::test]
async fn submit_failure_returns_to_in_progress_preserves_pending_cl_and_parks_without_global_circuit()
{
    let root = TempDir::new().unwrap();
    let store = in_memory_store();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    let canary_marker = root.path().join("canary_ran");
    let submit_marker = root.path().join("submit_calls");
    put_task(
        &store,
        "t-conflict",
        "approved",
        1,
        &["ui"],
        json!({
            "pending_cl": "4301",
            "auto_dispatched": true,
            "dispatched_worker": "w-t-conflict-a1",
        }),
    );
    put_task(&store, "t-missing", "approved", 2, &["core"], json!({}));

    let cfg = TaskDispatchConfig {
        enabled: true,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        max_consecutive_failures: 2,
        max_global_canary_failures: 2,
        canary_retry_backoff_ms: 60_000,
        submit_cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            format!(
                "echo \"$IMP_TASK_ID\" >> '{}'; echo 'merge conflict in ui/app.ts' >&2; exit 1",
                submit_marker.display()
            ),
        ]),
        canary_verify_cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("touch '{}'", canary_marker.display()),
        ]),
        lkg_promote_cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            format!("touch '{}'", canary_marker.display()),
        ]),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    let rep1 = dispatcher.run_once().await.unwrap();
    assert!(rep1.promoted.is_empty());
    assert!(!rep1.global_circuit_open);
    assert!(!canary_marker.exists(), "canary/promote must not run after submit failure");

    let c1 = store.node_get("t-conflict").unwrap().unwrap();
    assert!(c1.has_tag("status:in_progress"), "tags={:?}", c1.tags);
    assert_eq!(c1.body["pending_cl"], json!("4301"));
    assert!(c1.body["last_submit_error"].as_str().unwrap().contains("merge conflict"));
    assert_eq!(c1.body["needs_redispatch"], json!(true));
    assert!(c1.body.get("dispatched_worker").is_none());
    assert_eq!(c1.body["consecutive_failures"], json!(1));

    let m1 = store.node_get("t-missing").unwrap().unwrap();
    assert!(m1.has_tag("status:in_progress"), "tags={:?}", m1.tags);
    assert!(m1.body["last_submit_error"].as_str().unwrap().contains("missing pending_cl"));
    // Missing pending_cl failed before even spawning submit_cmd.
    let submitted = std::fs::read_to_string(&submit_marker).unwrap();
    assert_eq!(submitted.lines().collect::<Vec<_>>(), vec!["t-conflict"]);

    // Immediate second sweep inside backoff must NOT double-count t-conflict as a stale worker.
    let rep2 = dispatcher.run_once().await.unwrap();
    assert!(rep2.failed.is_empty());
    assert!(rep2.circuit_opened.is_empty());
    assert_eq!(
        store.node_get("t-conflict").unwrap().unwrap().body["consecutive_failures"],
        json!(1)
    );

    // Clear backoff and re-approve t-conflict to verify 2nd submit failure parks the task without
    // opening the global canary circuit breaker.
    let sid = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    let mut ledger: DispatchLedger =
        serde_json::from_value(store.node_get(&sid).unwrap().unwrap().body).unwrap();
    ledger.tasks.get_mut("t-conflict").unwrap().next_retry_at_ms = None;
    store
        .node_put(
            &Caller::new("agent:lead"),
            NodePutReq {
                id: Some(sid.clone()),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ledger).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
    put_task(&store, "t-conflict", "approved", 1, &["ui"], json!({ "pending_cl": "4301" }));

    let rep3 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep3.circuit_opened, vec!["t-conflict"]);
    assert!(!rep3.global_circuit_open, "submit failure must not open global canary circuit");
    let c3 = store.node_get("t-conflict").unwrap().unwrap();
    assert!(c3.has_tag("status:blocked"));
    assert!(c3.has_tag("parked"));
    assert!(c3.has_tag("circuit-open"));
    assert_eq!(c3.body["parked_stage"], json!("submit"));
    assert_eq!(c3.body["pending_cl"], json!("4301"));

    let ledger_after: DispatchLedger =
        serde_json::from_value(store.node_get(&sid).unwrap().unwrap().body).unwrap();
    assert!(!ledger_after.circuit_open);
    assert_eq!(ledger_after.global_canary_failures, 0);
    assert!(store
        .events_since(0, Some(200))
        .unwrap()
        .iter()
        .any(|e| e.kind == EVENT_TASK_CIRCUIT_OPEN && e.payload["task_id"] == json!("t-conflict")));
}

#[tokio::test]
async fn zero_diff_already_shipped_skips_submit_and_promote_without_receipt_and_rejects_conflict() {
    let root = TempDir::new().unwrap();
    let store = in_memory_store();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    let ran_marker = root.path().join("gate_ran");
    let touch_cmd = vec![
        "/bin/sh".into(),
        "-c".into(),
        format!("touch '{}'; exit 99", ran_marker.display()),
    ];
    put_task(
        &store,
        "t-noop",
        "approved",
        1,
        &["ui"],
        json!({ "resolution": impromptu_swarm::RESOLUTION_ALREADY_SHIPPED }),
    );
    put_task(
        &store,
        "t-both",
        "approved",
        2,
        &["ui"],
        json!({
            "resolution": impromptu_swarm::RESOLUTION_ALREADY_SHIPPED,
            "pending_cl": "4401",
        }),
    );

    let cfg = TaskDispatchConfig {
        enabled: true,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        submit_cmd: Some(touch_cmd.clone()),
        canary_verify_cmd: Some(touch_cmd.clone()),
        lkg_promote_cmd: Some(touch_cmd),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let rep = dispatcher.run_once().await.unwrap();

    assert!(!ran_marker.exists(), "0-diff task must never invoke submit/canary/promote");
    assert_eq!(rep.skipped_already_shipped, vec!["t-noop"]);
    assert!(rep.promoted.is_empty());
    assert_eq!(rep.failed, vec!["t-both"]);

    let noop = store.node_get("t-noop").unwrap().unwrap();
    assert!(noop.has_tag("status:done"));
    assert_eq!(noop.body["resolution"], json!("already_shipped"));
    assert!(
        noop.body.get("promotion_receipt").is_none(),
        "must not fabricate promotion_receipt: {}",
        noop.body
    );

    let both = store.node_get("t-both").unwrap().unwrap();
    assert!(both.has_tag("status:in_progress"));
    assert_eq!(both.body["pending_cl"], json!("4401"));
    assert!(both.body["last_submit_error"].as_str().unwrap().contains("pending_cl"));
}

#[tokio::test]
async fn retry_carries_pending_cl_and_reuses_existing_workspace() {
    let root = TempDir::new().unwrap();
    let store = in_memory_store();
    let (spawn, _bridge, remote, _ctx) = build_supervisor(store.clone(), &root, true);

    put_task(&store, "t-retry", "todo", 1, &["ui"], json!({}));
    let cfg = TaskDispatchConfig {
        enabled: true,
        worker_target_scheme: "mock".into(),
        max_consecutive_failures: 3,
        dev_workspace: Some(SpawnWorkspace {
            backend: Some("tempdir".into()),
            fork: false,
            ..Default::default()
        }),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    let rep1 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep1.dispatched.len(), 1);
    let w1 = rep1.dispatched[0].worker_id.clone();
    let spec1 = remote.spawned.lock().unwrap()[0].clone();
    let ws1_path = spec1.cwd.clone().expect("attempt 1 gets provisioned workspace cwd");
    let ws1_id = spec1.meta["workspace_id"].as_str().unwrap().to_string();
    std::fs::write(ws1_path.join("wip.txt"), "keep-me").unwrap();

    let t1 = store.node_get("t-retry").unwrap().unwrap();
    assert_eq!(t1.body["workspace_id"], json!(ws1_id));
    assert_eq!(t1.body["workspace_path"], json!(ws1_path.display().to_string()));

    // Worker records pending_cl via task_update, then exits without reaching in_review.
    impromptu_swarm::edges::task_update(
        &store,
        &Caller::new(format!("agent:{w1}")),
        impromptu_swarm::edges::TaskUpdateReq {
            task_id: "t-retry".into(),
            pending_cl: Some("cl/4501".into()),
            ..Default::default()
        },
    )
    .unwrap();
    spawn
        .handle()
        .tool_stop(impromptu_swarm::AgentStopArgs {
            principal: w1,
            delete: Some(false),
            reason: Some("simulated exit".into()),
        })
        .await
        .unwrap();

    // Next sweep recovers the stale worker, preserves pending_cl + workspace, and re-dispatches a2
    // directly inside the existing workspace instead of allocating a fresh one.
    let rep2 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep2.dispatched.len(), 1);
    let spec2 = remote.spawned.lock().unwrap()[1].clone();
    assert_eq!(spec2.cwd.as_deref(), Some(ws1_path.as_path()));
    assert_eq!(std::fs::read_to_string(ws1_path.join("wip.txt")).unwrap(), "keep-me");
    assert_eq!(spec2.env.get("IMP_PENDING_CL").map(String::as_str), Some("cl/4501"));
    assert_eq!(spec2.meta["workspace_id"], json!(ws1_id));
    assert_eq!(spec2.meta["pending_cl"], json!("cl/4501"));
    let prompt2 = spec2.prompt.as_deref().unwrap_or("");
    assert!(prompt2.contains("Prior Attempt Context (attempt 2"), "{prompt2}");
    assert!(prompt2.contains("cl/4501"), "{prompt2}");
    assert!(prompt2.contains(&ws1_id), "{prompt2}");
    assert!(prompt2.contains("reused as your active `cwd`"), "{prompt2}");
    assert!(prompt2.contains("exited without completing review handoff"), "{prompt2}");

    // Even if pending_cl was temporarily dropped from task.body, ledger still carries it forward.
    let sid = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    let ledger: DispatchLedger =
        serde_json::from_value(store.node_get(&sid).unwrap().unwrap().body).unwrap();
    let rec = &ledger.tasks["t-retry"];
    assert_eq!(rec.pending_cl.as_deref(), Some("cl/4501"));
    assert_eq!(rec.prior_workspace_ids, vec![ws1_id]);
}

#[tokio::test]
async fn gc_stale_workspaces_only_removes_clean_terminal_or_superseded_and_never_forces() {
    use impromptu_core::{Func, Output};
    use impromptu_turn::{ContextToolExt, DoorClass, FuncToolExt};
    use impromptu_swarm::TaskDispatchRecord;

    let root = TempDir::new().unwrap();
    let store = in_memory_store();
    let (spawn, _bridge, _remote, mut ctx) = build_supervisor(store.clone(), &root, false);

    // Register a recording workspace_gc tool AFTER ActorBridge (matching real plugin install order)
    // and push it via SpawnHandle::sync_context.
    let gc_calls: Arc<Mutex<Vec<(String, bool)>>> = Arc::new(Mutex::new(Vec::new()));
    let dirty: Arc<HashSet<String>> =
        Arc::new(["dev-t-done-dirty-a1".to_string()].into_iter().collect());
    let gc_rec = Arc::clone(&gc_calls);
    let dirty_set = Arc::clone(&dirty);
    ctx.tool(
        Func::tool(
            json!({"name": "workspace_gc", "description": "gc", "parameters": {"type": "object"}}),
            move |inp| {
                let gc_rec = Arc::clone(&gc_rec);
                let dirty_set = Arc::clone(&dirty_set);
                async move {
                    let id = inp.event.payload["id"].as_str().unwrap_or("").to_string();
                    let force = inp.event.payload["force"].as_bool().unwrap_or(false);
                    gc_rec.lock().unwrap().push((id.clone(), force));
                    if dirty_set.contains(&id) {
                        return Ok(Output::text(
                            json!({"removed": [], "skipped_dirty": [id]}).to_string(),
                        ));
                    }
                    Ok(Output::text(json!({"removed": [id], "skipped_dirty": []}).to_string()))
                }
            },
        )
        .with_door(DoorClass::OneWay),
    );
    spawn.handle().sync_context(&ctx);

    // Start two live workers: one on an active task's a2, one still finishing on a done task.
    for principal in ["w-t-active-a2", "w-still-up"] {
        spawn
            .handle()
            .tool_spawn(impromptu_swarm::AgentSpawnArgs {
                target: Some(format!("mock://{principal}")),
                principal: Some(principal.into()),
                ..Default::default()
            })
            .await
            .unwrap();
    }

    put_task(&store, "t-done-clean", "done", 1, &[], json!({ "submitted_cl": 4601 }));
    put_task(&store, "t-cancelled-clean", "cancelled", 1, &[], json!({}));
    put_task(&store, "t-done-dirty", "done", 1, &[], json!({}));
    put_task(&store, "t-done-stranded", "done", 1, &[], json!({ "pending_cl": "4602" }));
    put_task(
        &store,
        "t-active",
        "in_progress",
        1,
        &[],
        json!({
            "auto_dispatched": true,
            "dispatched_worker": "w-t-active-a2",
            "workspace_id": "dev-t-active-a2",
        }),
    );
    put_task(
        &store,
        "t-done-running",
        "done",
        1,
        &[],
        json!({ "dispatched_worker": "w-still-up" }),
    );

    let mut ledger = DispatchLedger::default();
    ledger.tasks.insert(
        "t-done-clean".into(),
        TaskDispatchRecord {
            dispatch_attempts: 1,
            last_workspace_id: Some("dev-t-done-clean-a1".into()),
            prior_workspace_ids: vec!["dev-t-done-clean-a1".into()],
            submitted_cl: Some(4601),
            ..Default::default()
        },
    );
    ledger.tasks.insert(
        "t-cancelled-clean".into(),
        TaskDispatchRecord {
            dispatch_attempts: 1,
            last_workspace_id: Some("dev-t-cancelled-clean-a1".into()),
            prior_workspace_ids: vec!["dev-t-cancelled-clean-a1".into()],
            ..Default::default()
        },
    );
    ledger.tasks.insert(
        "t-done-dirty".into(),
        TaskDispatchRecord {
            dispatch_attempts: 1,
            last_workspace_id: Some("dev-t-done-dirty-a1".into()),
            prior_workspace_ids: vec!["dev-t-done-dirty-a1".into()],
            ..Default::default()
        },
    );
    ledger.tasks.insert(
        "t-done-stranded".into(),
        TaskDispatchRecord {
            dispatch_attempts: 1,
            last_workspace_id: Some("dev-t-done-stranded-a1".into()),
            prior_workspace_ids: vec!["dev-t-done-stranded-a1".into()],
            pending_cl: Some("4602".into()),
            ..Default::default()
        },
    );
    ledger.tasks.insert(
        "t-active".into(),
        TaskDispatchRecord {
            dispatch_attempts: 2,
            last_worker: Some("w-t-active-a2".into()),
            last_workspace_id: Some("dev-t-active-a2".into()),
            prior_workspace_ids: vec!["dev-t-active-a1".into(), "dev-t-active-a2".into()],
            ..Default::default()
        },
    );
    ledger.tasks.insert(
        "t-done-running".into(),
        TaskDispatchRecord {
            dispatch_attempts: 1,
            last_worker: Some("w-still-up".into()),
            last_workspace_id: Some("dev-t-done-running-a1".into()),
            prior_workspace_ids: vec!["dev-t-done-running-a1".into()],
            ..Default::default()
        },
    );
    let sid = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    store
        .node_put(
            &Caller::new("agent:lead"),
            NodePutReq {
                id: Some(sid.clone()),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ledger).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    let cfg = TaskDispatchConfig {
        enabled: true,
        worker_target_scheme: "mock".into(),
        dev_workspace: Some(SpawnWorkspace {
            backend: Some("tempdir".into()),
            fork: false,
            ..Default::default()
        }),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    let rep1 = dispatcher.run_once().await.unwrap();
    let mut removed = rep1.gc_removed_workspaces.clone();
    removed.sort();
    assert_eq!(
        removed,
        vec!["dev-t-active-a1", "dev-t-cancelled-clean-a1", "dev-t-done-clean-a1"]
    );
    assert_eq!(rep1.gc_skipped_dirty, vec!["dev-t-done-dirty-a1"]);

    let calls1 = gc_calls.lock().unwrap().clone();
    assert!(calls1.iter().all(|(_, force)| !force), "GC must never pass force=true: {calls1:?}");
    let called_ids: HashSet<&str> = calls1.iter().map(|(id, _)| id.as_str()).collect();
    assert!(!called_ids.contains("dev-t-done-stranded-a1"));
    assert!(!called_ids.contains("dev-t-active-a2"));
    assert!(!called_ids.contains("dev-t-done-running-a1"));

    // Second immediate sweep: cleaned IDs are persisted and dirty ID is on cooldown -> 0 new calls.
    let rep2 = dispatcher.run_once().await.unwrap();
    assert!(rep2.gc_removed_workspaces.is_empty());
    assert!(rep2.gc_skipped_dirty.is_empty());
    assert_eq!(gc_calls.lock().unwrap().len(), calls1.len());
    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn task_dispatcher_auto_reaps_done_cancelled_superseded_blocked_and_legacy_ephemeral_workers()
{
    use impromptu_swarm::actor_bridge::EVENT_AGENT_RETIRED;
    use impromptu_swarm::{
        actor_get, actor_upsert, actor_upsert_host_spawn, agent_list, mark_actor_offline,
        ActorUpsertReq, AgentStopArgs, TAG_USER_CREATED,
    };

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let sh = spawn.handle();

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        max_consecutive_failures: 3,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        require_review_approval: true,
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), sh.clone(), cfg)
        .unwrap()
        .with_canary_gate(StubCanaryGate::always_pass());

    // --- Case (1a) Promoted `done` + 0-diff `already_shipped` `done` + Case (1b) `cancelled` ---
    put_task(
        &store,
        "t-promote",
        "approved",
        1,
        &["scope:plugins/swarm"],
        json!({
            "auto_dispatched": true,
            "dispatched_worker": "w-t-promote-a1",
            "pending_cl": "90001",
        }),
    );
    put_task(
        &store,
        "t-shipped",
        "approved",
        1,
        &["scope:plugins/swarm"],
        json!({
            "auto_dispatched": true,
            "dispatched_worker": "w-t-shipped-a1",
            "resolution": "already_shipped",
        }),
    );
    put_task(
        &store,
        "t-cancelled",
        "cancelled",
        2,
        &[],
        json!({ "dispatched_worker": "w-t-cancelled-a1" }),
    );
    // --- Case (2b) Stopped `blocked` (`parked`, no `circuit-open`) ---
    put_task(
        &store,
        "t-blocked",
        "blocked",
        2,
        &["parked"],
        json!({ "dispatched_worker": "w-t-blocked-a1" }),
    );
    // --- Case (3) Legacy lingering offline ephemeral workers (meta.task_id-only & dirty done) ---
    put_task(
        &store,
        "t-legacy-done",
        "done",
        2,
        &[],
        json!({ "dispatched_worker": "w-t-legacy-done-a2", "submitted_cl": 88888 }),
    );

    // Seed offline exited ephemeral workers owned by `lead`.
    let seed_offline_ephemeral = |id: &str, handles: Vec<&str>, meta: Value| {
        actor_upsert(
            &store,
            &Caller::new(id),
            ActorUpsertReq {
                id: Some(id.into()),
                handles: handles.into_iter().map(str::to_string).collect(),
                meta: Some(meta),
                ..Default::default()
            },
        )
        .unwrap();
        mark_actor_offline(&store, id);
    };
    seed_offline_ephemeral(
        "w-t-promote-a1",
        vec!["ephemeral", "ephemeral_for:t-promote", "sandbox:dev"],
        json!({"parent_agent_id": "lead", "workspace_id": "dev-t-promote-a1", "workspace_dirty": true}),
    );
    seed_offline_ephemeral(
        "w-t-shipped-a1",
        vec!["ephemeral", "ephemeral_for:t-shipped", "sandbox:dev"],
        json!({"parent_agent_id": "lead"}),
    );
    seed_offline_ephemeral(
        "w-t-cancelled-a1",
        vec!["ephemeral", "ephemeral_for:t-cancelled", "sandbox:dev"],
        json!({"parent_agent_id": "lead"}),
    );
    seed_offline_ephemeral(
        "w-t-blocked-a1",
        vec!["ephemeral", "ephemeral_for:t-blocked", "sandbox:dev"],
        json!({"parent_agent_id": "lead"}),
    );
    // Legacy node without `ephemeral_for:*` tag, carrying only `ephemeral` + `meta.task_id`.
    seed_offline_ephemeral(
        "w-t-legacy-done-a2",
        vec!["ephemeral"],
        json!({"parent_agent_id": "lead", "task_id": "t-legacy-done"}),
    );
    // Unbound legacy offline ephemeral node with zero open work.
    seed_offline_ephemeral(
        "w-unbound-legacy",
        vec!["ephemeral"],
        json!({"parent_agent_id": "lead"}),
    );

    // Seed conversation transcript + trace event + state node for `w-t-promote-a1` to verify
    // state pruning without losing conversation/telemetry attribution.
    let state_id = format_state_node_id("agent:w-t-promote-a1", "turn").unwrap();
    store
        .commit_as(
            &Caller::new("w-t-promote-a1"),
            &[],
            &[CommitOp::PutNode {
                id: Some(state_id.clone()),
                tags: vec!["state".into()],
                owner: "agent:w-t-promote-a1".into(),
                body: json!({"step": 4}),
            }],
        )
        .unwrap();
    store
        .node_put(
            &Caller::new("w-t-promote-a1"),
            NodePutReq {
                id: Some("post-transcript-promote".into()),
                tags: vec!["post".into()],
                body: json!({"text": "Tests green, ready for review."}),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .emit_event(
            &Caller::new("w-t-promote-a1"),
            "trace.turn_done",
            "node:t-promote",
            Some(json!({"tokens": 420})),
        )
        .unwrap();

    // --- Case (4) Live in-flight ephemeral workers (`in_progress`, `in_review`, `approved`) ---
    for (tid, st_name, wid) in [
        ("t-live-prog", "in_progress", "w-t-live-prog-a1"),
        ("t-live-rev", "in_review", "w-t-live-rev-a1"),
        ("t-live-app", "approved", "w-t-live-app-a1"),
    ] {
        put_task(
            &store,
            tid,
            st_name,
            3,
            &["scope:docs"],
            json!({ "auto_dispatched": true, "dispatched_worker": wid }),
        );
        sh.tool_spawn(impromptu_swarm::AgentSpawnArgs {
            target: Some(format!("mock://{wid}")),
            principal: Some(wid.into()),
            role: Some("worker".into()),
            tags: Some(vec!["ephemeral".into(), format!("ephemeral_for:{tid}")]),
            keep_alive: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    }

    // --- Case (5) Standing offline agents (`lead`, `reviewer`, `chat`, `standing`, `user_created`) ---
    for (id, tags, keep_alive) in [
        ("reviewer", vec!["role:reviewer".to_string()], true),
        ("chat", vec!["role:chat".to_string()], true),
        ("standing-w", vec!["role:worker".to_string(), "standing".to_string()], true),
        (
            "user-w",
            vec!["role:worker".to_string(), TAG_USER_CREATED.to_string(), "ephemeral".to_string()],
            true,
        ),
    ] {
        actor_upsert_host_spawn(
            &store,
            &Caller::new(id),
            ActorUpsertReq {
                id: Some(id.into()),
                tags: tags.clone(),
                spec: Some(json!({ "role": "worker", "keep_alive": keep_alive })),
                meta: Some(json!({ "parent_agent_id": "lead" })),
                ..Default::default()
            },
            &tags,
        )
        .unwrap();
        mark_actor_offline(&store, id);
    }

    // --- Case (2a) Superseded retry attempt (`-a1` exited -> `-a2` dispatched on sweep) ---
    put_task(&store, "t-retry", "todo", 0, &["scope:core"], json!({}));
    seed_offline_ephemeral(
        "w-t-retry-a1",
        vec!["ephemeral", "ephemeral_for:t-retry", "sandbox:dev"],
        json!({"parent_agent_id": "lead"}),
    );
    let mut seed_ledger = DispatchLedger::default();
    seed_ledger.tasks.insert(
        "t-retry".into(),
        impromptu_swarm::TaskDispatchRecord {
            dispatch_attempts: 1,
            last_worker: Some("w-t-retry-a1".into()),
            ..Default::default()
        },
    );
    let ledger_sid = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    store
        .node_put(
            &Caller::new("agent:lead"),
            NodePutReq {
                id: Some(ledger_sid),
                tags: vec!["state".into()],
                body: serde_json::to_value(&seed_ledger).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    // Run a single startup/reconcile sweep (WITHOUT SwarmCapacityWatchdog running).
    // Note: `t-live-app` will also promote to `done`, while its mock worker `w-t-live-app-a1`
    // still has a live running process, so `w-t-live-app-a1` MUST NOT be reaped while running.
    let rep1 = dispatcher.run_once().await.unwrap();
    assert!(rep1.promoted.contains(&"t-promote".to_string()), "rep1={rep1:?}");
    assert!(rep1.skipped_already_shipped.contains(&"t-shipped".to_string()), "rep1={rep1:?}");
    assert!(
        rep1.dispatched.iter().any(|d| d.task_id == "t-retry"),
        "expected fresh attempt dispatched for t-retry: {rep1:?}"
    );
    let retry_worker = rep1
        .dispatched
        .iter()
        .find(|d| d.task_id == "t-retry")
        .unwrap()
        .worker_id
        .clone();
    assert_eq!(retry_worker, "w-t-retry-a2");

    let mut reaped = rep1.reaped_workers.clone();
    reaped.sort();
    assert_eq!(
        reaped,
        vec![
            "w-t-blocked-a1",
            "w-t-cancelled-a1",
            "w-t-legacy-done-a2",
            "w-t-promote-a1",
            "w-t-retry-a1",
            "w-t-shipped-a1",
            "w-unbound-legacy",
        ],
        "rep1={rep1:?}"
    );
    for w in &reaped {
        assert!(actor_get(&store, w).unwrap().is_none(), "{w} must be deleted");
    }
    // State node pruned; task metadata, conversation transcript, and trace attribution preserved!
    assert!(store.node_get(&state_id).unwrap().is_none_or(|n| n.deleted));
    let promoted_task = store.node_get("t-promote").unwrap().unwrap();
    assert_eq!(promoted_task.body["status"], "done");
    assert_eq!(promoted_task.body["dispatched_worker"], "w-t-promote-a1");
    let transcript = store.node_get("post-transcript-promote").unwrap().unwrap();
    assert!(!transcript.deleted);
    assert_eq!(transcript.owner, "agent:w-t-promote-a1");
    let evs = store.events_since(0, Some(500)).unwrap();
    assert!(
        evs.iter().any(|e| e.kind == "trace.turn_done" && e.actor == "agent:w-t-promote-a1"),
        "trace attribution must survive worker reap"
    );
    assert!(
        evs.iter().any(|e| e.kind == EVENT_AGENT_RETIRED && e.target == "agent:w-t-promote-a1"),
        "agent.retired event must be emitted"
    );

    // Live in-flight workers (including newly dispatched retry attempt and still-running
    // `w-t-live-app-a1`) MUST NOT be prematurely reaped.
    for live in ["w-t-live-prog-a1", "w-t-live-rev-a1", "w-t-live-app-a1", retry_worker.as_str()] {
        assert!(actor_get(&store, live).unwrap().is_some(), "live worker {live} must survive");
    }

    // Once `w-t-live-app-a1` exits (process stops), the next sweep reaps it immediately.
    sh.tool_stop(AgentStopArgs {
        principal: "w-t-live-app-a1".into(),
        delete: Some(false),
        reason: Some("turn_finished".into()),
    })
    .await
    .unwrap();
    let rep2 = dispatcher.run_once().await.unwrap();
    assert!(
        rep2.reaped_workers.contains(&"w-t-live-app-a1".to_string()),
        "exited worker on done task must reap on next sweep: {rep2:?}"
    );
    assert!(actor_get(&store, "w-t-live-app-a1").unwrap().is_none());

    // Offline standing agents MUST NEVER be auto-reaped and remain visible as `offline` in `agent_list`.
    let remaining = agent_list(&store, None, None).unwrap();
    for standing in ["reviewer", "chat", "standing-w", "user-w"] {
        let a = remaining
            .iter()
            .find(|a| a.short_id() == standing)
            .unwrap_or_else(|| panic!("standing agent {standing} must stay in agent_list"));
        assert!(a.offline, "standing agent {standing} must still show offline");
    }

    sh.shutdown_all().await;
}

#[tokio::test]
async fn supervisor_restart_recovery_retires_and_deletes_ephemeral_worker_with_task_edges() {
    use impromptu_swarm::{
        actor_get, actor_upsert_host_spawn, mark_actor_offline, ActorUpsertReq,
    };
    use impromptu_swarm::task_dispatch::{TAG_STATUS_IN_PROGRESS, TAG_TASK};

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let sh = spawn.handle();

    // Seed an `in_progress` task with an `assigned_to` + `mentions` edge pointing at `w-task-6243-a1`
    // (the exact condition that previously left `actor_active_node_ids` non-empty and stranded
    // `w-task-6243-a1` as a ghost actor after supervisor restart recovery).
    store
        .commit_as(
            &Caller::new("w-task-6243-a1"),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task-6243-edge".into()),
                    tags: vec![TAG_TASK.into(), TAG_STATUS_IN_PROGRESS.into()],
                    owner: "agent:w-task-6243-a1".into(),
                    body: json!({
                        "title": "Interrupted task with edges",
                        "status": "in_progress",
                        "auto_dispatched": true,
                        "dispatched_worker": "w-task-6243-a1",
                        "scope": ["plugins/swarm/src/actors.rs"],
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:w-task-6243-a1".into(),
                    src: "task-6243-edge".into(),
                    dst: Handle::Agent("w-task-6243-a1".into()),
                    kind: Some("assigned_to".into()),
                },
                CommitOp::PutEdge {
                    actor: "agent:w-task-6243-a1".into(),
                    src: "task-6243-edge".into(),
                    dst: Handle::Agent("w-task-6243-a1".into()),
                    kind: Some("mentions".into()),
                },
            ],
        )
        .unwrap();
    actor_upsert_host_spawn(
        &store,
        &Caller::new("w-task-6243-a1"),
        ActorUpsertReq {
            id: Some("w-task-6243-a1".into()),
            tags: vec!["ephemeral".into(), "ephemeral_for:task-6243-edge".into()],
            meta: Some(json!({
                "ephemeral": true,
                "ephemeral_for": "task-6243-edge",
                "parent_agent_id": "agent:lead",
            })),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
    mark_actor_offline(&store, "w-task-6243-a1");

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        max_consecutive_failures: 1,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), sh.clone(), cfg.clone()).unwrap();
    let rep = dispatcher.run_once().await.unwrap();

    // Task was recovered cleanly without tripping circuit (and immediately re-dispatched under a
    // new worker), AND `w-task-6243-a1` was retired/deleted despite the historical `assigned_to` /
    // `mentions` edges pointing to `agent:w-task-6243-a1`.
    assert!(rep.failed.is_empty(), "restart recovery must not count failure: {rep:?}");
    assert!(rep.circuit_opened.is_empty(), "restart recovery must not trip circuit: {rep:?}");
    assert_eq!(rep.dispatched.len(), 1, "recovered task must re-dispatch cleanly: {rep:?}");
    assert_ne!(rep.dispatched[0].worker_id, "w-task-6243-a1");
    let recovered = store.node_get("task-6243-edge").unwrap().unwrap();
    assert_ne!(
        recovered.body.get("dispatched_worker").and_then(Value::as_str),
        Some("w-task-6243-a1")
    );
    assert!(
        actor_get(&store, "w-task-6243-a1").unwrap().is_none(),
        "interrupted ephemeral worker must not linger as a ghost after restart recovery"
    );

    // Also verify that if `w-shared-a1` owns an `in_review` task alongside an interrupted
    // `in_progress` task (`task-shared-edge`), recovery marks `w-shared-a1` retired (`delete=false`)
    // instead of deleting its Actor node while `in_review` still references it.
    store
        .commit_as(
            &Caller::new("w-shared-a1"),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task-shared-rev".into()),
                    tags: vec![TAG_TASK.into(), "status:in_review".into()],
                    owner: "agent:w-shared-a1".into(),
                    body: json!({
                        "title": "Still in review",
                        "status": "in_review",
                        "auto_dispatched": true,
                        "dispatched_worker": "w-shared-a1",
                    }),
                },
                CommitOp::PutNode {
                    id: Some("task-shared-edge".into()),
                    tags: vec![TAG_TASK.into(), TAG_STATUS_IN_PROGRESS.into()],
                    owner: "agent:w-shared-a1".into(),
                    body: json!({
                        "title": "Interrupted second task",
                        "status": "in_progress",
                        "auto_dispatched": true,
                        "dispatched_worker": "agent:w-shared-a1",
                        "scope": ["plugins/swarm/src/task_dispatch.rs"],
                    }),
                },
            ],
        )
        .unwrap();
    actor_upsert_host_spawn(
        &store,
        &Caller::new("w-shared-a1"),
        ActorUpsertReq {
            id: Some("w-shared-a1".into()),
            tags: vec!["ephemeral".into()],
            meta: Some(json!({ "ephemeral": true, "parent_agent_id": "agent:lead" })),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
    mark_actor_offline(&store, "w-shared-a1");
    let dispatcher2 = TaskDispatcher::new(store.clone(), sh.clone(), cfg).unwrap();
    let _rep2 = dispatcher2.run_once().await.unwrap();
    let shared_task = store.node_get("task-shared-edge").unwrap().unwrap();
    assert_eq!(shared_task.body.get("status").and_then(Value::as_str), Some("todo"));
    let shared_actor = actor_get(&store, "w-shared-a1").unwrap().unwrap();
    assert!(impromptu_swarm::is_retired_actor(&shared_actor));
    assert!(!impromptu_swarm::is_roster_visible_actor(&shared_actor, 120, store.now_ms()));

    sh.shutdown_all().await;
}

#[tokio::test]
async fn dispatch_disambiguates_preexisting_workspaces_without_failure_or_clobber_and_preserves_pending_cl(
) {
    use impromptu_core::EventQueue;
    use impromptu_turn::{ContextToolExt, ToolCall};

    let root = TempDir::new().unwrap();
    let store = in_memory_store();
    let (spawn, _bridge, remote, ctx) = build_supervisor(store.clone(), &root, true);
    let shutdown = spawn.handle().config().shutdown;

    let precreate = |name: &str| {
        let mut c = ctx.clone();
        let sd = shutdown.clone();
        let name = name.to_string();
        async move {
            let res = c
                .invoke_tool_checked(
                    ToolCall {
                        id: format!("pre-{name}"),
                        name: "workspace_create".into(),
                        args: json!({ "backend": "tempdir", "name": name }),
                        signature: None,
                    },
                    0,
                    0,
                    &EventQueue::default(),
                    &sd,
                )
                .await
                .unwrap()
                .output
                .unwrap();
            let v: Value = serde_json::from_str(&res).unwrap();
            std::path::PathBuf::from(v["path"].as_str().unwrap())
        }
    };

    // Pre-create orphan/prior-epoch workspaces: dirty a1, clean a1-r1, and dirty a2.
    let pre_a1 = precreate("dev-task-7-a1").await;
    let pre_a1_r1 = precreate("dev-task-7-a1-r1").await;
    let pre_a2 = precreate("dev-task-7-a2").await;
    std::fs::write(pre_a1.join("sentinel.txt"), "do-not-touch-a1").unwrap();
    std::fs::write(pre_a2.join("sentinel.txt"), "do-not-touch-a2").unwrap();

    // Also keep a clean dev-task-8-a1 to prove legacy-name GC never deletes a collided clean ws.
    let pre_t8_a1 = precreate("dev-task-8-a1").await;

    put_task(&store, "task-7", "todo", 0, &["ui"], json!({}));
    put_task(&store, "task-8", "todo", 1, &["store"], json!({}));
    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        max_consecutive_failures: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: Some(SpawnWorkspace {
            backend: Some("tempdir".into()),
            fork: false,
            ..Default::default()
        }),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    let rep1 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep1.dispatched.len(), 2, "{rep1:?}");
    let ledger1 = dispatcher.load_ledger().unwrap();
    let rec7 = &ledger1.tasks["task-7"];
    assert_eq!(rec7.consecutive_failures, 0);
    assert_eq!(rec7.dispatch_attempts, 1);
    assert_eq!(rec7.last_worker.as_deref(), Some("w-task-7-a1"));
    assert_eq!(rec7.last_workspace_id.as_deref(), Some("dev-task-7-a1-r2"));
    assert!(rec7.collided_workspace_ids.contains("dev-task-7-a1"));
    assert!(rec7.collided_workspace_ids.contains("dev-task-7-a1-r1"));
    let t7 = store.node_get("task-7").unwrap().unwrap();
    assert_eq!(t7.body["workspace_id"], json!("dev-task-7-a1-r2"));
    assert!(t7.body.get("last_dispatch_error").is_none());

    let rec8 = &ledger1.tasks["task-8"];
    assert_eq!(rec8.consecutive_failures, 0);
    assert_eq!(rec8.last_workspace_id.as_deref(), Some("dev-task-8-a1-r1"));
    assert!(rec8.collided_workspace_ids.contains("dev-task-8-a1"));

    // Pre-existing workspaces were neither deleted nor mutated.
    assert_eq!(std::fs::read_to_string(pre_a1.join("sentinel.txt")).unwrap(), "do-not-touch-a1");
    assert!(pre_a1_r1.is_dir());
    assert_eq!(std::fs::read_to_string(pre_a2.join("sentinel.txt")).unwrap(), "do-not-touch-a2");
    assert!(pre_t8_a1.is_dir());

    // Record pending_cl on task-7, remove its attempt-1 workspace directory so attempt 2 must
    // allocate a fresh workspace (colliding with pre-existing dev-task-7-a2), and stop w-task-7-a1.
    let ws7_a1_path = std::path::PathBuf::from(rec7.last_workspace_path.as_deref().unwrap());
    impromptu_swarm::edges::task_update(
        &store,
        &Caller::new("agent:w-task-7-a1"),
        impromptu_swarm::edges::TaskUpdateReq {
            task_id: "task-7".into(),
            pending_cl: Some("cl/7707".into()),
            ..Default::default()
        },
    )
    .unwrap();
    std::fs::remove_dir_all(&ws7_a1_path).unwrap();
    spawn
        .handle()
        .tool_stop(impromptu_swarm::AgentStopArgs {
            principal: "w-task-7-a1".into(),
            delete: Some(false),
            reason: Some("simulated exit".into()),
        })
        .await
        .unwrap();

    // Mark task-8 done and stop its worker so workspace GC runs on task-8 in the same sweep.
    put_task(
        &store,
        "task-8",
        "done",
        1,
        &["store"],
        json!({ "submitted_cl": 8808, "workspace_id": "dev-task-8-a1-r1" }),
    );
    spawn
        .handle()
        .tool_stop(impromptu_swarm::AgentStopArgs {
            principal: "w-task-8-a1".into(),
            delete: Some(false),
            reason: Some("done".into()),
        })
        .await
        .unwrap();

    let rep2 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep2.dispatched.len(), 1, "{rep2:?}");
    assert_eq!(rep2.dispatched[0].worker_id, "w-task-7-a2");
    let ledger2 = dispatcher.load_ledger().unwrap();
    let rec7_2 = &ledger2.tasks["task-7"];
    // Only the worker exit counts (1), NOT the dev-task-7-a2 workspace collision (which would have
    // tripped max_consecutive_failures == 2 and parked task-7).
    assert_eq!(rec7_2.consecutive_failures, 1);
    assert!(!rec7_2.parked);
    assert_eq!(rec7_2.last_workspace_id.as_deref(), Some("dev-task-7-a2-r1"));
    assert_eq!(rec7_2.pending_cl.as_deref(), Some("cl/7707"));
    assert!(rec7_2.collided_workspace_ids.contains("dev-task-7-a2"));

    let spec_a2 = remote
        .spawned
        .lock()
        .unwrap()
        .iter()
        .find(|s| s.principal == "w-task-7-a2")
        .cloned()
        .unwrap();
    assert_eq!(spec_a2.env.get("IMP_PENDING_CL").map(String::as_str), Some("cl/7707"));
    assert_eq!(spec_a2.meta["pending_cl"], json!("cl/7707"));
    assert_eq!(spec_a2.meta["workspace_id"], json!("dev-task-7-a2-r1"));
    assert!(spec_a2.prompt.as_deref().unwrap_or("").contains("cl/7707"));

    // Clean collided dev-task-8-a1 and all pre-existing task-7 workspaces remain untouched, while
    // task-8's own workspace dev-task-8-a1-r1 is eligible for GC.
    assert!(pre_t8_a1.is_dir(), "GC must never delete a collided pre-existing workspace");
    assert!(!rep2.gc_removed_workspaces.contains(&"dev-task-8-a1".to_string()));
    assert!(rep2.gc_removed_workspaces.contains(&"dev-task-8-a1-r1".to_string()), "{rep2:?}");
    assert_eq!(std::fs::read_to_string(pre_a1.join("sentinel.txt")).unwrap(), "do-not-touch-a1");
    assert!(pre_a1_r1.is_dir());
    assert_eq!(std::fs::read_to_string(pre_a2.join("sentinel.txt")).unwrap(), "do-not-touch-a2");

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn dispatch_disambiguates_prefixed_backend_collision_for_long_task_id_and_fails_other_errors() {
    use impromptu_core::{Func, Output};
    use impromptu_turn::{ContextToolExt, DoorClass, FuncToolExt};

    let root = TempDir::new().unwrap();
    let store = in_memory_store();
    let (spawn, _bridge, _remote, mut ctx) = build_supervisor(store.clone(), &root, false);

    let ws_root = root.path().join("mock_ws");
    std::fs::create_dir_all(&ws_root).unwrap();
    let seen_names: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_c = Arc::clone(&seen_names);
    let ws_root_c = ws_root.clone();
    ctx.tool(
        Func::tool(
            json!({"name": "workspace_create", "description": "create", "parameters": {"type": "object"}}),
            move |inp| {
                let seen_c = Arc::clone(&seen_c);
                let ws_root_c = ws_root_c.clone();
                async move {
                    let name = inp.event.payload["name"].as_str().unwrap().to_string();
                    seen_c.lock().unwrap().push(name.clone());
                    if name.contains("t-perm") {
                        return Err("permission denied creating sandbox".into());
                    }
                    if name.contains("t-branch") {
                        return Err(
                            "tool 'workspace_create': fatal: a branch named 'fixed' already exists"
                                .into(),
                        );
                    }
                    if name.contains("t-post") {
                        return Err(format!(
                            "principal already exists (workspace '{name}' remains at '/tmp/{name}'; reuse via cwd or remove via workspace_gc)"
                        ));
                    }
                    if !name.ends_with("-r1") {
                        return Err(format!(
                            "plugin 'vcs' tool 'workspace_create': rpc error -32603: invalid workspace input: client 'imp_{name}' already exists at '/tmp/imp_{name}'"
                        ));
                    }
                    let path = ws_root_c.join(&name);
                    std::fs::create_dir_all(&path).unwrap();
                    Ok(Output::text(
                        json!({
                            "id": name,
                            "uri": format!("workspace://vcs/{name}"),
                            "backend": "vcs",
                            "path": path.display().to_string(),
                        })
                        .to_string(),
                    ))
                }
            },
        )
        .with_door(DoorClass::OneWay),
    );
    spawn.handle().sync_context(&ctx);

    let long_id = format!("task-{}", "very-long-segment-".repeat(5));
    put_task(&store, &long_id, "todo", 0, &["ui"], json!({}));
    put_task(&store, "t-perm", "todo", 1, &["store"], json!({}));
    put_task(&store, "t-branch", "todo", 2, &[], json!({ "file_scopes": ["branch.rs"] }));
    put_task(&store, "t-post", "todo", 3, &[], json!({ "file_scopes": ["post.rs"] }));

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        max_consecutive_failures: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: Some(SpawnWorkspace {
            backend: Some("vcs".into()),
            fork: false,
            ..Default::default()
        }),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let rep = dispatcher.run_once().await.unwrap();
    assert_eq!(rep.dispatched.len(), 1, "{rep:?}");
    assert_eq!(rep.dispatched[0].task_id, long_id);

    let ledger = dispatcher.load_ledger().unwrap();
    let long_rec = &ledger.tasks[&long_id];
    assert_eq!(long_rec.consecutive_failures, 0);
    let chosen = long_rec.last_workspace_id.as_deref().unwrap();
    assert!(chosen.ends_with("-r1"), "{chosen}");
    assert!(chosen.len() <= 64, "workspace id too long ({}): {chosen}", chosen.len());

    // Non-collision, fixed-branch, and post-provision launch errors are NOT retried as workspace
    // collisions and DO increment failures.
    for tid in ["t-perm", "t-branch", "t-post"] {
        let calls = seen_names.lock().unwrap().iter().filter(|n| n.contains(tid)).count();
        assert_eq!(calls, 1, "expected single attempt for {tid}");
        assert_eq!(ledger.tasks[tid].consecutive_failures, 1, "for {tid}");
    }

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn dispatch_surfaces_worker_last_turn_error_and_updates_last_dispatch_error_on_circuit_open() {
    let root = TempDir::new().unwrap();
    let store = in_memory_store();
    let (spawn, _bridge, remote, _ctx) = build_supervisor(store.clone(), &root, false);

    put_task(&store, "t-err", "todo", 0, &["ui"], json!({}));
    let cfg = TaskDispatchConfig {
        enabled: true,
        max_consecutive_failures: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    let set_turn_err = |principal: &str, msg: &str| {
        let aid = format!("agent:{principal}");
        let mut node = store.node_get(&aid).unwrap().unwrap();
        node.body["meta"]["last_turn_error"] = json!({
            "turn": 1,
            "status": "error",
            "error": msg,
        });
        store
            .node_put(
                &Caller::new(&aid),
                NodePutReq {
                    id: Some(aid),
                    tags: node.tags,
                    body: node.body,
                    expected_version: None,
                },
            )
            .unwrap();
    };

    let rep1 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep1.dispatched.len(), 1);
    set_turn_err("w-t-err-a1", "first failure detail");
    spawn
        .handle()
        .tool_stop(impromptu_swarm::AgentStopArgs {
            principal: "w-t-err-a1".into(),
            delete: Some(false),
            reason: Some("exit 1".into()),
        })
        .await
        .unwrap();

    let rep2 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep2.dispatched.len(), 1);
    let prompt2 = remote.spawned.lock().unwrap()[1].prompt.clone().unwrap_or_default();
    assert!(prompt2.contains("first failure detail"), "{prompt2}");

    let thrash =
        "[compaction thrash guard tripped: 3 compaction(s) without write progress in turn 1 (limit 3)]";
    set_turn_err("w-t-err-a2", thrash);
    spawn
        .handle()
        .tool_stop(impromptu_swarm::AgentStopArgs {
            principal: "w-t-err-a2".into(),
            delete: Some(false),
            reason: Some("exit 2".into()),
        })
        .await
        .unwrap();

    let _rep3 = dispatcher.run_once().await.unwrap();
    let task = store.node_get("t-err").unwrap().unwrap();
    assert_eq!(task.body["status"], json!("blocked"));
    assert_eq!(task.body["circuit_open"], json!(true));
    assert!(
        task.body["parked_reason"].as_str().unwrap_or("").contains(thrash),
        "parked_reason={}",
        task.body["parked_reason"]
    );
    assert!(
        task.body["last_dispatch_error"].as_str().unwrap_or("").contains(thrash),
        "last_dispatch_error={}",
        task.body["last_dispatch_error"]
    );
    let ledger = dispatcher.load_ledger().unwrap();
    assert!(
        ledger.tasks["t-err"].last_error.as_deref().unwrap_or("").contains(thrash),
        "{:?}",
        ledger.tasks["t-err"]
    );
    let events = store.events_since(0, Some(500)).unwrap();
    let circuit_ev = events
        .iter()
        .rev()
        .find(|e| e.kind == EVENT_TASK_CIRCUIT_OPEN)
        .expect("circuit_open event");
    assert!(
        circuit_ev.payload["reason"].as_str().unwrap_or("").contains(thrash),
        "{circuit_ev:?}"
    );

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn dispatch_hot_reloads_worker_model_and_retains_last_valid_on_malformed_edit() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("live_swarm.toml");
    std::fs::write(
        &cfg_path,
        r#"
[models]
default = "model-fallback-1"

[swarm.task_dispatch]
enabled = true
max_concurrent_tasks = 8
worker_target_scheme = "mock"
default_worker_model = "model-v1"
"#,
    )
    .unwrap();

    let store = open_memory_store_with_swarm();
    let remote = RecordingRemote::new();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        default_scheme: "mock".into(),
        config_path: None, // Exercise explicit with_config_path wiring (as used by ActorBridge).
        remotes: vec![remote.clone()],
        ..SpawnConfig::default()
    });
    let mut ctx = Context::default();
    ctx.install(&spawn).unwrap();
    ctx.install(&ActorBridge::new(ActorBridgeConfig::new(store.clone(), spawn.handle()))).unwrap();

    let mut initial_cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    initial_cfg.dev_workspace = None;
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), initial_cfg)
        .unwrap()
        .with_config_path(Some(cfg_path.clone()));

    let dispatch_one = |id: &str, idx: usize| {
        let store = store.clone();
        let dispatcher = dispatcher.clone();
        let remote = remote.clone();
        let id = id.to_string();
        async move {
            put_task(&store, &id, "todo", 1, &[], json!({ "file_scopes": [format!("f{idx}.rs")] }));
            let rep = dispatcher.run_once().await.unwrap();
            assert_eq!(rep.dispatched.len(), 1, "for {id}: {rep:?}");
            let spawned = remote.spawned.lock().unwrap();
            spawned[idx].model.clone()
        }
    };

    // 1. Initial model from startup config.
    assert_eq!(dispatch_one("t-1", 0).await.as_deref(), Some("model-v1"));

    // 2. Edit default_worker_model (same byte length, same tick) -> picked up on next sweep.
    std::fs::write(
        &cfg_path,
        r#"
[models]
default = "model-fallback-1"

[swarm.task_dispatch]
enabled = true
max_concurrent_tasks = 8
worker_target_scheme = "mock"
default_worker_model = "model-v2"
"#,
    )
    .unwrap();
    assert_eq!(dispatch_one("t-2", 1).await.as_deref(), Some("model-v2"));

    // 3. Malformed TOML -> warning logged, last valid ("model-v2") retained.
    std::fs::write(&cfg_path, "[swarm.task_dispatch\nbroken =").unwrap();
    assert_eq!(dispatch_one("t-3", 2).await.as_deref(), Some("model-v2"));

    // 4. Invalid [models].default type -> retained.
    std::fs::write(
        &cfg_path,
        r#"
[models]
default = 123

[swarm.task_dispatch]
enabled = true
worker_target_scheme = "mock"
"#,
    )
    .unwrap();
    assert_eq!(dispatch_one("t-4", 3).await.as_deref(), Some("model-v2"));

    // 5. Unknown field in [swarm.task_dispatch] -> retained.
    std::fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "mock"
default_worker_model = "model-bad"
unknown_key = true
"#,
    )
    .unwrap();
    assert_eq!(dispatch_one("t-5", 4).await.as_deref(), Some("model-v2"));

    // 6. Transient empty/truncated file -> retained.
    std::fs::write(&cfg_path, "   \n").unwrap();
    assert_eq!(dispatch_one("t-6", 5).await.as_deref(), Some("model-v2"));

    // 7. Removing default_worker_model falls back to updated [models].default.
    std::fs::write(
        &cfg_path,
        r#"
[models]
default = "model-fallback-2"

[swarm.task_dispatch]
enabled = true
max_concurrent_tasks = 8
worker_target_scheme = "mock"
"#,
    )
    .unwrap();
    assert_eq!(dispatch_one("t-7", 6).await.as_deref(), Some("model-fallback-2"));

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn post_submit_canary_failure_decoupled_from_presubmit_failures_retries_and_recovers() {
    let root = TempDir::new().unwrap();
    let store = in_memory_store();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let self_caller = Caller::new(&spawn.handle().config().self_principal);
    let state_id = format_state_node_id(&self_caller.principal, STATE_TASK_DISPATCH_STATE).unwrap();

    let submit_mode = root.path().join("submit_mode");
    let canary_mode = root.path().join("canary_mode");
    let log_file = root.path().join("calls.log");
    std::fs::write(&submit_mode, "fail").unwrap();
    std::fs::write(&canary_mode, "fail").unwrap();

    let submit_script = format!(
        "echo \"submit:$IMP_TASK_ID:$IMP_PENDING_CL\" >> '{log}'; \
         if [ \"$(cat '{mode}')\" = 'fail' ]; then echo 'CheckLint failed' >&2; exit 1; fi; \
         echo '{{\"submitted_cl\": 7005, \"summary\": \"submitted 7005\"}}'",
        log = log_file.display(),
        mode = submit_mode.display(),
    );
    let canary_script = format!(
        "echo \"canary:$IMP_TASK_ID:$IMP_SUBMITTED_CL\" >> '{log}'; \
         if [ \"$(cat '{mode}')\" = 'fail' ]; then echo 'transient forge flake' >&2; exit 1; fi; \
         echo 'canary ok'",
        log = log_file.display(),
        mode = canary_mode.display(),
    );
    let promote_script = format!(
        "echo \"promote:$IMP_TASK_ID:$IMP_SUBMITTED_CL\" >> '{log}'; \
         echo 'promote: 1 binary -> bin dev_verified=[cl=cl/7005 sha=abc123]'",
        log = log_file.display(),
    );

    put_task(&store, "t-flake", "approved", 1, &["ui"], json!({ "pending_cl": "7001" }));

    let cfg = TaskDispatchConfig {
        enabled: true,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        max_consecutive_failures: 2,
        max_canary_failures: 2,
        max_global_canary_failures: 2,
        canary_retry_backoff_ms: 60_000,
        submit_cmd: Some(vec!["/bin/sh".into(), "-c".into(), submit_script]),
        canary_verify_cmd: Some(vec!["/bin/sh".into(), "-c".into(), canary_script]),
        lkg_promote_cmd: Some(vec!["/bin/sh".into(), "-c".into(), promote_script]),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // 1. Pre-submit failure -> consecutive_failures = 1, canary_failures = 0, global = 0.
    let r1 = dispatcher.run_once().await.unwrap();
    assert_eq!(r1.failed, vec!["t-flake"]);
    assert!(r1.circuit_opened.is_empty());
    assert!(!r1.global_circuit_open);
    let l1 = dispatcher.load_ledger().unwrap();
    assert_eq!(l1.tasks["t-flake"].consecutive_failures, 1);
    assert_eq!(l1.tasks["t-flake"].canary_failures, 0);
    assert_eq!(l1.global_canary_failures, 0);

    // 2. Simulate worker fix + re-approval and clear submit backoff.
    let n1 = store.node_get("t-flake").unwrap().unwrap();
    assert!(n1.has_tag("status:in_progress"));
    assert_eq!(n1.body["pending_cl"], json!("7001"));
    let mut tags: Vec<String> = n1.tags.into_iter().filter(|t| !t.starts_with("status:")).collect();
    tags.push("status:approved".into());
    let mut body = n1.body.clone();
    body["status"] = json!("approved");
    store
        .node_put(
            &self_caller,
            NodePutReq {
                id: Some("t-flake".into()),
                tags,
                body,
                expected_version: Some(n1.version),
            },
        )
        .unwrap();
    let mut clear_backoff = dispatcher.load_ledger().unwrap();
    clear_backoff.tasks.get_mut("t-flake").unwrap().next_retry_at_ms = Some(0);
    store
        .node_put(
            &self_caller,
            NodePutReq {
                id: Some(state_id.clone()),
                tags: vec!["state".into()],
                body: serde_json::to_value(&clear_backoff).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    // 3. Submit succeeds (7005), 1st post-submit canary fails -> MUST NOT park or trip global breaker.
    std::fs::write(&submit_mode, "ok").unwrap();
    let seq_before = store.head_seq().unwrap();
    let r2 = dispatcher.run_once().await.unwrap();
    assert_eq!(r2.failed, vec!["t-flake"]);
    assert!(r2.circuit_opened.is_empty(), "must not park on 1st post-submit canary flake: {r2:?}");
    assert!(!r2.global_circuit_open, "global breaker must stay closed on 1st canary flake");
    let n2 = store.node_get("t-flake").unwrap().unwrap();
    assert!(n2.has_tag("status:approved"), "tags={:?}", n2.tags);
    assert!(!n2.has_tag("parked"));
    assert!(!n2.has_tag("circuit-open"));
    assert_eq!(n2.body["submitted_cl"], json!(7005));
    assert!(n2.body.get("pending_cl").is_none());
    assert_eq!(n2.body["consecutive_failures"], json!(1));
    assert_eq!(n2.body["canary_failures"], json!(1));
    assert!(n2.body["last_canary_error"].as_str().unwrap().contains("transient forge flake"));
    let next_retry = n2.body["next_canary_retry_at_ms"].as_i64().unwrap();
    assert!(next_retry >= r2.swept_at_ms + 60_000);

    let l2 = dispatcher.load_ledger().unwrap();
    assert_eq!(l2.tasks["t-flake"].consecutive_failures, 1);
    assert_eq!(l2.tasks["t-flake"].canary_failures, 1);
    assert!(!l2.tasks["t-flake"].parked);
    assert_eq!(l2.global_canary_failures, 1);
    assert!(!l2.circuit_open);
    let evs2 = store.events_since(seq_before, Some(100)).unwrap();
    assert!(!evs2.iter().any(|e| e.kind == EVENT_TASK_CIRCUIT_OPEN));

    // 4. Immediate sweep inside canary_retry_backoff_ms does not spin-retry.
    let r3 = dispatcher.run_once().await.unwrap();
    assert!(r3.failed.is_empty() && r3.promoted.is_empty());

    // 5. After backoff elapses, 2nd canary + promote succeed -> status:done & counters reset.
    let mut ready = dispatcher.load_ledger().unwrap();
    ready.tasks.get_mut("t-flake").unwrap().next_retry_at_ms = Some(0);
    store
        .node_put(
            &self_caller,
            NodePutReq {
                id: Some(state_id),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ready).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
    std::fs::write(&canary_mode, "ok").unwrap();
    let r4 = dispatcher.run_once().await.unwrap();
    assert_eq!(r4.promoted, vec!["t-flake"]);
    assert!(!r4.global_circuit_open);
    let n4 = store.node_get("t-flake").unwrap().unwrap();
    assert!(n4.has_tag("status:done"));
    assert_eq!(n4.body["submitted_cl"], json!(7005));
    assert_eq!(n4.body["canary_failures"], json!(0));
    assert!(n4.body.get("last_canary_error").is_none());
    let l4 = dispatcher.load_ledger().unwrap();
    assert_eq!(l4.tasks["t-flake"].consecutive_failures, 0);
    assert_eq!(l4.tasks["t-flake"].canary_failures, 0);
    assert_eq!(l4.global_canary_failures, 0);
    assert!(!l4.circuit_open);

    // submit_cmd ran once on pre-submit failure and once on success (never re-submitted on retry).
    let calls = std::fs::read_to_string(&log_file).unwrap();
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(
        lines,
        vec![
            "submit:t-flake:7001",
            "submit:t-flake:7001",
            "canary:t-flake:7005",
            "canary:t-flake:7005",
            "promote:t-flake:7005",
        ]
    );
}

#[tokio::test]
async fn post_submit_persistent_canary_failure_parks_opens_global_breaker_and_escalates_urgently() {
    // Config validation + rollback-safe default omission.
    let bad_cfg = TaskDispatchConfig { max_canary_failures: 0, ..TaskDispatchConfig::default() };
    assert!(bad_cfg.validate().is_err());
    let default_json = serde_json::to_value(TaskDispatchConfig::default()).unwrap();
    assert!(
        default_json.get("max_canary_failures").is_none(),
        "default max_canary_failures should be omitted for rollback compatibility"
    );
    let custom_cfg = TaskDispatchConfig { max_canary_failures: 3, ..TaskDispatchConfig::default() };
    let custom_json = serde_json::to_value(&custom_cfg).unwrap();
    assert_eq!(custom_json["max_canary_failures"], json!(3));
    let round_trip: TaskDispatchConfig = serde_json::from_value(custom_json).unwrap();
    assert_eq!(round_trip.max_canary_failures, 3);
    assert_eq!(impromptu_swarm::task_dispatch::DEFAULT_MAX_CANARY_FAILURES, 2);

    let root = TempDir::new().unwrap();
    let store = in_memory_store();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let self_caller = Caller::new(&spawn.handle().config().self_principal);
    let state_id = format_state_node_id(&self_caller.principal, STATE_TASK_DISPATCH_STATE).unwrap();

    // Seed pre-submit consecutive_failures = 1.
    let mut seeded = DispatchLedger::default();
    seeded.tasks.insert(
        "t-broken".into(),
        impromptu_swarm::TaskDispatchRecord { consecutive_failures: 1, ..Default::default() },
    );
    store
        .node_put(
            &self_caller,
            NodePutReq {
                id: Some(state_id.clone()),
                tags: vec!["state".into()],
                body: serde_json::to_value(&seeded).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
    put_task(&store, "t-broken", "approved", 1, &["swarm"], json!({ "pending_cl": "8001" }));

    let cfg = TaskDispatchConfig {
        enabled: true,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        max_consecutive_failures: 2,
        max_canary_failures: 2,
        max_global_canary_failures: 2,
        canary_retry_backoff_ms: 0,
        escalation_target: "role:lead".into(),
        auto_clear_circuit_on_upgrade: true,
        promotion_rev: Some("rev-1".into()),
        submit_cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            "echo '{\"submitted_cl\": 8005}'".into(),
        ]),
        canary_verify_cmd: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            "echo 'persistent canary breakage' >&2; exit 1".into(),
        ]),
        lkg_promote_cmd: Some(vec!["/bin/sh".into(), "-c".into(), "echo ok".into()]),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg.clone()).unwrap();

    // Strike 1: stays approved, global breaker closed.
    let r1 = dispatcher.run_once().await.unwrap();
    assert_eq!(r1.failed, vec!["t-broken"]);
    assert!(!r1.global_circuit_open);
    assert_eq!(dispatcher.load_ledger().unwrap().tasks["t-broken"].canary_failures, 1);

    // Strike 2: parks task status:blocked preserving submitted_cl, opens global breaker, escalates.
    let seq_before = store.head_seq().unwrap();
    let r2 = dispatcher.run_once().await.unwrap();
    assert_eq!(r2.circuit_opened, vec!["t-broken"]);
    assert!(r2.global_circuit_open);

    let parked = store.node_get("t-broken").unwrap().unwrap();
    assert!(parked.has_tag("status:blocked"));
    assert!(parked.has_tag("parked"));
    assert!(parked.has_tag("circuit-open"));
    assert_eq!(parked.body["submitted_cl"], json!(8005));
    assert!(parked.body.get("pending_cl").is_none());
    assert_eq!(parked.body["parked_stage"], json!("canary"));
    assert_eq!(parked.body["consecutive_failures"], json!(1));
    assert_eq!(parked.body["canary_failures"], json!(2));
    assert!(parked.body.get("next_canary_retry_at_ms").is_none());
    assert!(parked.body["last_canary_error"]
        .as_str()
        .unwrap()
        .contains("persistent canary breakage"));

    let evs = store.events_since(seq_before, Some(100)).unwrap();
    let esc = evs
        .iter()
        .find(|e| e.kind == EVENT_TASK_CIRCUIT_OPEN && e.payload["task_id"] == json!("t-broken"))
        .expect("expected urgent EVENT_TASK_CIRCUIT_OPEN escalation");
    assert_eq!(esc.target, "role:lead");
    assert_eq!(esc.payload["urgent"], json!(true));
    assert_eq!(esc.payload["severity"], json!("urgent"));
    assert_eq!(esc.payload["submitted_cl"], json!(8005));
    assert_eq!(esc.payload["canary_failures"], json!(2));
    assert_eq!(esc.payload["max_canary_failures"], json!(2));
    let retry_instr = esc.payload["retry_instruction"].as_str().unwrap();
    assert!(retry_instr.contains("IMP_TASK_ID=t-broken IMP_SUBMITTED_CL=8005"), "{retry_instr}");
    assert!(retry_instr.contains("reset_circuit"), "{retry_instr}");
    assert!(retry_instr.contains(STATE_TASK_DISPATCH_PAUSE), "{retry_instr}");
    assert!(retry_instr.contains(STATE_TASK_DISPATCH_STATE), "{retry_instr}");
    assert!(retry_instr.contains("status:approved"), "{retry_instr}");
    assert!(esc.payload["text"].as_str().unwrap().contains("[urgent][escalation]"));

    // Upgrade auto-clear resets canary_failures back to 0 and promotes once the gate is fixed.
    let mut cfg_v2 = cfg;
    cfg_v2.promotion_rev = Some("rev-2".into());
    cfg_v2.canary_verify_cmd = Some(vec!["/bin/sh".into(), "-c".into(), "echo ok".into()]);
    cfg_v2.lkg_promote_cmd = Some(vec![
        "/bin/sh".into(),
        "-c".into(),
        "echo 'dev_verified=[cl=cl/8005 sha=def456]'".into(),
    ]);
    let disp_v2 = TaskDispatcher::new(store.clone(), spawn.handle(), cfg_v2).unwrap();
    let r3 = disp_v2.run_once().await.unwrap();
    assert_eq!(r3.promoted, vec!["t-broken"]);
    assert!(!r3.global_circuit_open);
    let l3 = disp_v2.load_ledger().unwrap();
    assert_eq!(l3.tasks["t-broken"].canary_failures, 0);
    assert_eq!(l3.global_canary_failures, 0);

    // Per-task exhaustion with max_canary_failures=1 < max_global_canary_failures=2 parks the task
    // and escalates urgently WITHOUT opening the global breaker on the 1st canary failure.
    put_task(&store, "t-single", "approved", 1, &["core"], json!({ "submitted_cl": 8010 }));
    let cfg_single = TaskDispatchConfig {
        enabled: true,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        max_canary_failures: 1,
        max_global_canary_failures: 2,
        canary_retry_backoff_ms: 0,
        canary_verify_cmd: Some(vec!["/bin/sh".into(), "-c".into(), "exit 1".into()]),
        ..TaskDispatchConfig::default()
    };
    let disp_single = TaskDispatcher::new(store.clone(), spawn.handle(), cfg_single).unwrap();
    let r_single = disp_single.run_once().await.unwrap();
    assert_eq!(r_single.circuit_opened, vec!["t-single"]);
    assert!(!r_single.global_circuit_open);
    assert!(!disp_single.load_ledger().unwrap().circuit_open);
    assert_eq!(disp_single.load_ledger().unwrap().global_canary_failures, 1);
}

#[test]
fn extract_task_file_scopes_maps_plugins_verifiers_and_discovers_repo_layers() {
    use impromptu_swarm::task_dispatch::extract_task_file_scopes_in_repo;

    let sorted = |mut v: Vec<String>| {
        v.sort();
        v
    };

    let store = in_memory_store();
    put_task(&store, "t-wb", "todo", 1, &["swarm", "workbench", "ui"], json!({}));
    let wb = store.node_get("t-wb").unwrap().unwrap();
    assert_eq!(
        sorted(extract_task_file_scopes(&wb)),
        vec!["plugins/swarm/**", "plugins/workbench/**", "ui/**"]
    );

    put_task(&store, "t-fw", "todo", 1, &["flywheel", "verifiers"], json!({}));
    let fw = store.node_get("t-fw").unwrap().unwrap();
    assert_eq!(sorted(extract_task_file_scopes(&fw)), vec!["plugins/flywheel/**", "verifiers/**"]);

    put_task(
        &store,
        "t-misc",
        "todo",
        1,
        &["plugins/workbench", "plugins/registry.toml", "skills", "docs", "eval"],
        json!({}),
    );
    let misc = store.node_get("t-misc").unwrap().unwrap();
    assert_eq!(
        sorted(extract_task_file_scopes(&misc)),
        vec![
            "docs/**",
            "eval/**",
            "plugins/registry.toml",
            "plugins/skills/**",
            "plugins/workbench/**",
            "skills/**",
        ]
    );

    put_task(&store, "t-unscoped", "todo", 1, &["velocity", "p0"], json!({}));
    let unscoped = store.node_get("t-unscoped").unwrap().unwrap();
    assert_eq!(extract_task_file_scopes(&unscoped), vec!["**"]);

    // Dynamic OSS-pure discovery under a repo root with a downstream stack layer (`vendor/`).
    let repo = TempDir::new().unwrap();
    for rel in [
        "plugins/swarm",
        "plugins/custom_plug",
        "vendor/plugins/swarm",
        "vendor/plugins/chat_bridge",
        "vendor/swarm",
        "vendor/deploy",
        "todo",
        "target",
        ".hidden/plugins/secret",
    ] {
        std::fs::create_dir_all(repo.path().join(rel)).unwrap();
    }
    put_task(
        &store,
        "t-dyn",
        "todo",
        1,
        &[
            "swarm",
            "custom-plug",
            "chat-bridge",
            "deploy",
            "todo",
            "target",
            "secret",
            "../escape",
        ],
        json!({}),
    );
    let dyn_node = store.node_get("t-dyn").unwrap().unwrap();
    assert_eq!(
        sorted(extract_task_file_scopes_in_repo(&dyn_node, Some(repo.path()))),
        vec![
            "plugins/custom_plug/**",
            "plugins/swarm/**",
            "vendor/deploy/**",
            "vendor/plugins/chat_bridge/**",
            "vendor/plugins/swarm/**",
            "vendor/swarm/**",
        ]
    );

    // plan_dispatch_cycle feeds dev_workspace.source_cwd into dynamic scope extraction.
    let cfg = TaskDispatchConfig {
        enabled: true,
        dev_workspace: Some(SpawnWorkspace {
            backend: Some("tempdir".into()),
            source_cwd: Some(repo.path().to_path_buf()),
            fork: true,
            ..Default::default()
        }),
        ..TaskDispatchConfig::default()
    };
    let plan = plan_dispatch_cycle(
        1_000,
        &cfg,
        &[dyn_node],
        &LockIndex::default(),
        &[],
        &HashSet::new(),
        &DispatchLedger::default(),
    );
    assert_eq!(plan.dispatches.len(), 1);
    assert!(plan.dispatches[0].scopes.contains(&"vendor/deploy/**".to_string()));
    assert!(plan.dispatches[0].scopes.contains(&"plugins/custom_plug/**".to_string()));
}

#[test]
fn stage_cleanup_cmd_config_validation_and_omission() {
    let def = TaskDispatchConfig::default();
    assert!(def.stage_cleanup_cmd.is_empty());
    assert_eq!(impromptu_swarm::DEFAULT_STAGE_CLEANUP_TIMEOUT_SECS, 60);
    let ser = serde_json::to_value(&def).unwrap();
    assert!(ser.get("stage_cleanup_cmd").is_none(), "empty stage_cleanup_cmd must be omitted");

    let empty_prog = TaskDispatchConfig {
        stage_cleanup_cmd: vec!["   ".into(), "--if-task".into(), "{task_id}".into()],
        ..TaskDispatchConfig::default()
    };
    assert!(empty_prog.validate().is_err());

    let nul_arg = TaskDispatchConfig {
        stage_cleanup_cmd: vec!["/bin/true".into(), "bad\0arg".into()],
        ..TaskDispatchConfig::default()
    };
    assert!(nul_arg.validate().is_err());
}

#[tokio::test]
async fn stage_cleanup_cmd_runs_once_on_blocked_cancelled_and_circuit_open_only() {
    let root = TempDir::new().unwrap();
    let log_path = root.path().join("cleanup.log");
    let script_path = root.path().join("cleanup.sh");
    let script_tmp = root.path().join("cleanup.sh.tmp");
    std::fs::write(
        &script_tmp,
        format!(
            "#!/bin/sh\nprintf 'env=%s args=%s\\n' \"${{IMP_TASK_ID:-}}\" \"$*\" >> '{}'\n",
            log_path.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script_tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::rename(&script_tmp, &script_path).unwrap();

    let read_lines = || -> Vec<String> {
        std::fs::read_to_string(&log_path)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    };

    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    // Undispatched task already in `blocked` must never trigger cleanup.
    put_task(&store, "t-never", "blocked", 1, &["docs"], json!({}));
    put_task(&store, "t-block", "todo", 1, &["ui"], json!({}));
    put_task(&store, "t-cancel", "todo", 1, &["store"], json!({}));
    put_task(&store, "t-ok", "todo", 1, &["tape"], json!({ "required_approvals": 0 }));

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        max_consecutive_failures: 2,
        canary_retry_backoff_ms: 0,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        stage_cleanup_cmd: vec![
            script_path.to_string_lossy().into_owned(),
            "reset-dev".into(),
            "--if-task".into(),
            "{task_id}".into(),
            "--json".into(),
        ],
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg.clone())
        .unwrap()
        .with_canary_gate(StubCanaryGate::always_pass());

    let r1 = dispatcher.run_once().await.unwrap();
    assert_eq!(r1.dispatched.len(), 3);
    assert!(read_lines().is_empty(), "active dispatches must not trigger stage_cleanup_cmd");

    // Move t-block -> blocked, t-cancel -> cancelled, t-ok -> approved (promotes to done).
    put_task(&store, "t-block", "blocked", 1, &["ui"], json!({}));
    put_task(&store, "t-cancel", "cancelled", 1, &["store"], json!({}));
    put_task(&store, "t-ok", "approved", 1, &["tape"], json!({ "required_approvals": 0 }));

    let r2 = dispatcher.run_once().await.unwrap();
    assert_eq!(r2.promoted, vec!["t-ok"]);
    assert_eq!(
        read_lines(),
        vec![
            "env=t-block args=reset-dev --if-task t-block --json",
            "env=t-cancel args=reset-dev --if-task t-cancel --json",
        ],
        "cleanup must run for blocked/cancelled only (never approved/done or undispatched)"
    );

    // Subsequent sweep must not re-run cleanup for already-cleaned tasks.
    let _ = dispatcher.run_once().await.unwrap();
    assert_eq!(read_lines().len(), 2, "stage_cleanup_cmd must be once per abandonment");

    // Requeueing t-block -> todo -> dispatched -> blocked again triggers cleanup a second time.
    put_task(&store, "t-block", "todo", 1, &["ui"], json!({}));
    let r_re = dispatcher.run_once().await.unwrap();
    assert_eq!(
        r_re.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-block"]
    );
    assert_eq!(read_lines().len(), 2);
    put_task(&store, "t-block", "blocked", 1, &["ui"], json!({}));
    let _ = dispatcher.run_once().await.unwrap();
    assert_eq!(read_lines().len(), 3);
    assert_eq!(read_lines()[2], "env=t-block args=reset-dev --if-task t-block --json");

    // Tripping circuit-open on an approved task invokes stage_cleanup_cmd once (and NOT on the
    // first non-tripping failure while the task remains `approved`).
    let fail_dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg)
        .unwrap()
        .with_canary_gate(StubCanaryGate::fail_first_n(10));
    put_task(&store, "t-circuit", "approved", 1, &["core"], json!({ "required_approvals": 0 }));
    let rf1 = fail_dispatcher.run_once().await.unwrap();
    assert_eq!(rf1.failed, vec!["t-circuit"]);
    assert!(rf1.circuit_opened.is_empty());
    assert_eq!(read_lines().len(), 3, "non-tripping approved retry must not clean stage");

    let rf2 = fail_dispatcher.run_once().await.unwrap();
    assert_eq!(rf2.circuit_opened, vec!["t-circuit"]);
    assert_eq!(read_lines().len(), 4);
    assert_eq!(read_lines()[3], "env=t-circuit args=reset-dev --if-task t-circuit --json");

    let _ = fail_dispatcher.run_once().await.unwrap();
    assert_eq!(read_lines().len(), 4);
}

#[tokio::test]
async fn stage_cleanup_cmd_nonzero_exit_and_timeout_are_non_fatal_and_bounded() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    // Non-zero exit code must not fail or panic the sweep.
    put_task(&store, "t-err", "todo", 1, &["ui"], json!({}));
    let fail_cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        stage_cleanup_cmd: vec!["/bin/sh".into(), "-c".into(), "echo boom >&2; exit 42".into()],
        ..TaskDispatchConfig::default()
    };
    let d_fail = TaskDispatcher::new(store.clone(), spawn.handle(), fail_cfg).unwrap();
    assert_eq!(
        d_fail
            .run_once()
            .await
            .unwrap()
            .dispatched
            .iter()
            .map(|d| d.task_id.as_str())
            .collect::<Vec<_>>(),
        vec!["t-err"]
    );
    put_task(&store, "t-err", "blocked", 1, &["ui"], json!({}));
    d_fail.run_once().await.expect("non-zero stage_cleanup_cmd must be non-fatal");

    // Hung command must be terminated within bounded timeout (`gate_cmd_timeout_secs.clamp(1, 60)`).
    put_task(&store, "t-hang", "todo", 1, &["store"], json!({}));
    let hang_cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        gate_cmd_timeout_secs: 1,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        stage_cleanup_cmd: vec!["/bin/sleep".into(), "15".into()],
        ..TaskDispatchConfig::default()
    };
    let d_hang = TaskDispatcher::new(store.clone(), spawn.handle(), hang_cfg).unwrap();
    assert_eq!(
        d_hang
            .run_once()
            .await
            .unwrap()
            .dispatched
            .iter()
            .map(|d| d.task_id.as_str())
            .collect::<Vec<_>>(),
        vec!["t-hang"]
    );
    put_task(&store, "t-hang", "cancelled", 1, &["store"], json!({}));
    let started = std::time::Instant::now();
    d_hang.run_once().await.expect("timed-out stage_cleanup_cmd must be non-fatal");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "stage_cleanup_cmd exceeded bounded timeout: {:?}",
        started.elapsed()
    );
}
