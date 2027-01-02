//! Behavioral unit & integration tests for [`TaskDispatcher`]:
//! - disjoint file-scope lock serialization (`PathLocks::patterns_overlap`)
//! - bounded WIP capacity enforcement
//! - isolated `dev` sandbox spawning (`SpawnWorkspace` + `IMP_TIER=dev`)
//! - `>=2` consecutive failure circuit-breaker & parking
//! - `ReviewGate` -> `:7701` canary verification -> LKG promotion -> `status:done` + lock release.

mod support;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
use async_trait::async_trait;
use impromptu_core::{Context, Event, Plugin};
use impromptu_store::{
    format_state_node_id, in_memory_store, Caller, CommitOp, Handle, NodePutReq, Store,
    STORE_PRINCIPAL,
};
use impromptu_swarm::{
    extract_task_file_scopes, lock_node_id_for_task, plan_dispatch_cycle, ActorBridge,
    ActorBridgeConfig, ChildSpec, DispatchLedger, LockIndex, LockLease, LockMode, RemoteHandle,
    RemoteTransport, Spawn, SpawnConfig, SpawnWorkspace, Swarm, TaskDispatchConfig,
    TaskDispatcher, EDGE_APPROVES, EDGE_KIND_DEPENDS_ON, EVENT_TASK_CIRCUIT_OPEN,
    STATE_LOCKS_INDEX, STATE_TASK_DISPATCH_STATE,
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

fn open_memory_store_with_path_locks() -> Store {
    let store = in_memory_store();
    store
        .install_hook_plugin(&Swarm {
            path_locks: impromptu_swarm::PathLocks {
                enabled: true,
                ..impromptu_swarm::PathLocks::default()
            },
            ..Swarm::default()
        })
        .expect("install Swarm store rules with opt-in path_locks");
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
    if matches!(status, "approved" | "done") && body.get("required_approvals").is_none() {
        body["required_approvals"] = json!(0);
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
    delivered: Mutex<Vec<(String, Event)>>,
}

impl RecordingRemote {
    fn new() -> Arc<Self> {
        Arc::new(Self { spawned: Mutex::new(Vec::new()), delivered: Mutex::new(Vec::new()) })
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
        principal: &str,
        _handle: &RemoteHandle,
        event: Event,
    ) -> Result<(), String> {
        self.delivered.lock().unwrap().push((principal.to_string(), event));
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
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store), spawn.handle()).with_store_host(support::test_swarm_store_host()));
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
    put_task(&store, "t-ui-1", "todo", 1, &["scope:ui"], json!({}));
    put_task(&store, "t-ui-2", "todo", 1, &[], json!({ "file_scopes": ["clients/web/src/**"] }));
    put_task(&store, "t-demo", "todo", 2, &["scope:impromptu_demo_tools"], json!({}));
    put_task(&store, "t-host", "todo", 3, &["scope:host"], json!({}));
    put_task(&store, "t-dep", "todo", 0, &["scope:core"], json!({}));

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
    // t-dep blocked by t-host, t-ui-1 dispatched (clients/web/**), t-ui-2 overlaps t-ui-1, t-demo dispatched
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
            paths: vec!["clients/web/**".into()],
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
    let store = open_memory_store_with_path_locks();
    let (spawn, _bridge, remote, _ctx) = build_supervisor(store.clone(), &root, true);

    put_task(&store, "t1", "todo", 1, &["scope:ui"], json!({}));
    put_task(&store, "t2", "todo", 1, &[], json!({ "file_scopes": ["clients/web/widgets/**"] }));
    put_task(&store, "t3", "todo", 2, &["scope:impromptu_demo_tools"], json!({}));
    put_task(&store, "t4", "todo", 3, &["scope:host"], json!({}));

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
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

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

    put_task(&store, "t-ui-a", "todo", 1, &["scope:ui"], json!({ "required_approvals": 1 }));
    put_task(&store, "t-ui-b", "todo", 2, &[], json!({ "file_scopes": ["clients/web/src/**"] }));

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // 1. Dispatches t-ui-a and holds lock on clients/web/**, deferring t-ui-b.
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

    // 3. Dispatcher runs canary + LKG promotion, moves t-ui-a -> status:done, releases clients/web/**
    //    lock, AND immediately dispatches t-ui-b in the same sweep!
    let r2 = dispatcher.run_once().await.unwrap();
    assert_eq!(r2.promoted, vec!["t-ui-a"]);
    assert_eq!(
        r2.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-ui-b"]
    );

    let done_node = store.node_get("t-ui-a").unwrap().unwrap();
    assert!(done_node.tags.contains(&"status:done".to_string()));
    assert!(done_node.body.get("promoted_at_ms").and_then(Value::as_i64).is_some());
    assert!(done_node.body.get("promotion_receipt").is_none());
    assert!(store.node_get(&lock_node_id_for_task("t-ui-a")).unwrap().is_none());
    assert!(store.node_get(&lock_node_id_for_task("t-ui-b")).unwrap().is_some());
}


#[tokio::test]
async fn stale_worker_exit_retries_once_then_parks() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    put_task(&store, "t-crash", "todo", 1, &["scope:core"], json!({}));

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

#[tokio::test]
async fn sweep_clears_stale_parked_state_on_terminal_tasks_and_keeps_blocked_intact() {
    use impromptu_swarm::{
        role_slot_key, PoolBinding, RoleLifecycle, RoleSlotState, RunOutcome, TaskDispatchRecord,
    };

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    store.seed_owner("human:owner").unwrap();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        max_consecutive_failures: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg.clone()).unwrap();

    // 1. Drive a real task into auto-parked state via two consecutive worker crashes.
    put_task(&store, "t-auto-land", "todo", 1, &["core"], json!({}));
    for idx in 1..=2 {
        let rep = dispatcher.run_once().await.unwrap();
        assert_eq!(rep.dispatched.len(), 1);
        spawn
            .handle()
            .tool_stop(impromptu_swarm::AgentStopArgs {
                principal: rep.dispatched[0].worker_id.clone(),
                delete: Some(true),
                reason: Some(format!("simulated_crash_{idx}")),
            })
            .await
            .unwrap();
    }
    let trip = dispatcher.run_once().await.unwrap();
    assert_eq!(trip.circuit_opened, vec!["t-auto-land"]);
    let mut ledger = dispatcher.load_ledger().unwrap();
    let auto_before = ledger.tasks["t-auto-land"].clone();
    assert!(auto_before.parked);
    assert_eq!(auto_before.consecutive_failures, 2);
    assert_eq!(auto_before.dispatch_attempts, 2);

    // Move the auto-parked task to `status:done` (normal landing) while leaving stale
    // `parked`/`circuit-open` node tags in place, matching older live closeouts.
    let auto_node = store.node_get("t-auto-land").unwrap().unwrap();
    let mut auto_tags: Vec<String> =
        auto_node.tags.into_iter().filter(|t| !t.starts_with("status:")).collect();
    auto_tags.push("status:done".into());
    let mut auto_body = auto_node.body.clone();
    auto_body["status"] = json!("done");
    auto_body["required_approvals"] = json!(0);
    auto_body["submitted_cl"] = json!(9001);
    store.seed_owner("human:owner").unwrap();
    store
        .commit_as(
            &Caller::new("human:owner"),
            &[],
            &[CommitOp::PatchNode {
                id: "t-auto-land".into(),
                patch: json!({ "required_approvals": 0 }),
                actor: "human:owner".into(),
            }],
        )
        .unwrap();
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("t-auto-land".into()),
                tags: auto_tags,
                body: auto_body,
                expected_version: Some(auto_node.version + 1),
            },
        )
        .unwrap();

    // 2. Seed historical parked terminal, deleted/missing, and still-active parked tasks.
    let make_parked_slot = |principal: &str, attempt: u32, round: u32, retired: bool| RoleSlotState {
        role: "worker".into(),
        seat: 1,
        binding: PoolBinding::TaskClaim,
        lifecycle: RoleLifecycle::Scoped,
        principal: principal.into(),
        attempt,
        round,
        retired,
        parked: true,
        consecutive_failures: 2,
        next_retry_at_ms: Some(999_999_999),
        last_outcome: Some(RunOutcome::Failed),
        last_error: Some("context_length_exceeded".into()),
        ..Default::default()
    };

    put_task(&store, "t-legacy-done", "done", 1, &["parked"], json!({ "submitted_cl": 1001 }));
    ledger.tasks.insert(
        "t-legacy-done".into(),
        TaskDispatchRecord {
            parked: true,
            consecutive_failures: 2,
            dispatch_attempts: 2,
            last_worker: Some("w-t-legacy-done".into()),
            last_dispatched_ms: Some(12_345),
            next_retry_at_ms: Some(999_999_999),
            last_error: Some("old crash".into()),
            last_workspace_id: Some("dev-t-legacy-done-a2".into()),
            prior_workspace_ids: vec![
                "dev-t-legacy-done-a1".into(),
                "dev-t-legacy-done-a2".into(),
            ],
            submitted_cl: Some(1001),
            stage_cleaned: true,
            ..Default::default()
        },
    );

    put_task(&store, "t-canary-done", "done", 1, &[], json!({ "submitted_cl": 1002 }));
    let mut canary_rec = TaskDispatchRecord {
        parked: true,
        canary_failures: 2,
        dispatch_attempts: 3,
        last_error: Some("canary failed".into()),
        submitted_cl: Some(1002),
        ..Default::default()
    };
    canary_rec
        .role_slots
        .insert(role_slot_key("worker", 1), make_parked_slot("worker-t-canary-done", 3, 4, true));
    ledger.tasks.insert("t-canary-done".into(), canary_rec);

    for (id, resolution, pending_cl) in [
        ("t-shipped", "already_shipped", Some("4001")),
        ("t-superseded", "superseded", None),
        ("t-duplicate", "duplicate", None),
    ] {
        put_task(
            &store,
            id,
            "done",
            1,
            &["parked", "circuit-open"],
            json!({ "resolution": resolution }),
        );
        ledger.tasks.insert(
            id.into(),
            TaskDispatchRecord {
                parked: true,
                consecutive_failures: 2,
                dispatch_attempts: 1,
                next_retry_at_ms: Some(999_999_999),
                last_error: Some("prior dispatch error".into()),
                pending_cl: pending_cl.map(str::to_string),
                ..Default::default()
            },
        );
    }

    put_task(&store, "t-archived", "archived", 1, &["parked"], json!({}));
    ledger.tasks.insert(
        "t-archived".into(),
        TaskDispatchRecord {
            parked: true,
            consecutive_failures: 1,
            canary_failures: 2,
            dispatch_attempts: 2,
            next_retry_at_ms: Some(999_999_999),
            last_error: Some("archived after failure".into()),
            ..Default::default()
        },
    );

    put_task(&store, "t-deleted", "blocked", 1, &["parked"], json!({}));
    store.node_delete(&Caller::new("human:owner"), "t-deleted", None).unwrap();
    for id in ["t-deleted", "t-missing"] {
        ledger.tasks.insert(
            id.into(),
            TaskDispatchRecord {
                parked: true,
                consecutive_failures: 2,
                dispatch_attempts: 1,
                last_error: Some("gone".into()),
                ..Default::default()
            },
        );
    }

    // Genuine non-terminal parked entries must remain intact (including `blocked` with an
    // unclosed `already_shipped` + `pending_cl` conflict and `approved`, which is scope-terminal
    // for role pools but NOT hard-terminal for the task).
    put_task(
        &store,
        "t-blocked-active",
        "blocked",
        1,
        &["parked", "circuit-open"],
        json!({ "circuit_open": true, "parked_reason": "still failing" }),
    );
    let mut blocked_rec = TaskDispatchRecord {
        parked: true,
        consecutive_failures: 2,
        canary_failures: 1,
        dispatch_attempts: 2,
        next_retry_at_ms: Some(999_999_999),
        last_error: Some("still failing".into()),
        ..Default::default()
    };
    blocked_rec
        .role_slots
        .insert(role_slot_key("worker", 1), make_parked_slot("worker-t-blocked-active", 2, 2, true));
    ledger.tasks.insert("t-blocked-active".into(), blocked_rec);

    put_task(
        &store,
        "t-blocked-conflict",
        "blocked",
        1,
        &["parked", "circuit-open"],
        json!({ "resolution": "already_shipped", "pending_cl": "4401" }),
    );
    ledger.tasks.insert(
        "t-blocked-conflict".into(),
        TaskDispatchRecord {
            parked: true,
            consecutive_failures: 2,
            last_error: Some("pending_cl conflict".into()),
            ..Default::default()
        },
    );

    put_task(&store, "t-approved-parked", "approved", 1, &["parked", "circuit-open"], json!({}));
    ledger.tasks.insert(
        "t-approved-parked".into(),
        TaskDispatchRecord {
            parked: true,
            canary_failures: 2,
            last_error: Some("canary hold".into()),
            ..Default::default()
        },
    );

    seed_ledger(&store, "lead", &ledger);

    // 3. Startup/reconcile sweep with a fresh dispatcher clears only terminal/missing entries.
    let restarted = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let rep = restarted.run_once().await.unwrap();
    assert!(rep.dispatched.is_empty());
    assert!(rep.promoted.is_empty());

    let after = restarted.load_ledger().unwrap();
    for id in [
        "t-auto-land",
        "t-legacy-done",
        "t-canary-done",
        "t-shipped",
        "t-superseded",
        "t-duplicate",
        "t-archived",
        "t-deleted",
        "t-missing",
    ] {
        let rec = &after.tasks[id];
        assert!(!rec.parked, "{id} must clear parked");
        assert_eq!(rec.consecutive_failures, 0, "{id} must reset consecutive_failures");
        assert_eq!(rec.canary_failures, 0, "{id} must reset canary_failures");
        assert_eq!(rec.next_retry_at_ms, None, "{id} must clear next_retry_at_ms");
        assert_eq!(rec.last_error, None, "{id} must clear last_error");
        for (slot_key, slot) in &rec.role_slots {
            assert!(!slot.parked, "{id}/{slot_key} must clear slot.parked");
            assert_eq!(slot.consecutive_failures, 0, "{id}/{slot_key} must reset slot failures");
            assert_eq!(slot.next_retry_at_ms, None, "{id}/{slot_key} must clear slot backoff");
        }
    }

    // Historical telemetry, workspace, CL, and slot history remain intact.
    assert_eq!(after.tasks["t-auto-land"].dispatch_attempts, auto_before.dispatch_attempts);
    assert_eq!(after.tasks["t-auto-land"].runs.len(), auto_before.runs.len());
    let legacy = &after.tasks["t-legacy-done"];
    assert_eq!(legacy.dispatch_attempts, 2);
    assert_eq!(legacy.last_worker.as_deref(), Some("w-t-legacy-done"));
    assert_eq!(legacy.last_dispatched_ms, Some(12_345));
    assert_eq!(legacy.last_workspace_id.as_deref(), Some("dev-t-legacy-done-a2"));
    assert_eq!(
        legacy.prior_workspace_ids,
        vec!["dev-t-legacy-done-a1", "dev-t-legacy-done-a2"]
    );
    assert_eq!(legacy.submitted_cl, Some(1001));
    assert!(legacy.stage_cleaned);
    let canary_slot = &after.tasks["t-canary-done"].role_slots[&role_slot_key("worker", 1)];
    assert_eq!(canary_slot.attempt, 3);
    assert_eq!(canary_slot.round, 4);
    assert!(canary_slot.retired);
    assert_eq!(canary_slot.last_outcome, Some(RunOutcome::Failed));
    assert_eq!(canary_slot.last_error.as_deref(), Some("context_length_exceeded"));
    assert_eq!(after.tasks["t-shipped"].pending_cl.as_deref(), Some("4001"));

    // Active parked tasks remain parked with failure counters intact.
    let blocked = &after.tasks["t-blocked-active"];
    assert!(blocked.parked);
    assert_eq!(blocked.consecutive_failures, 2);
    assert_eq!(blocked.canary_failures, 1);
    assert_eq!(blocked.next_retry_at_ms, Some(999_999_999));
    assert_eq!(blocked.last_error.as_deref(), Some("still failing"));
    let blocked_slot = &blocked.role_slots[&role_slot_key("worker", 1)];
    assert!(blocked_slot.parked);
    assert_eq!(blocked_slot.consecutive_failures, 2);
    assert_eq!(blocked_slot.next_retry_at_ms, Some(999_999_999));

    let conflict = &after.tasks["t-blocked-conflict"];
    assert!(conflict.parked);
    assert_eq!(conflict.consecutive_failures, 2);
    assert_eq!(conflict.last_error.as_deref(), Some("pending_cl conflict"));

    let approved = &after.tasks["t-approved-parked"];
    assert!(approved.parked);
    assert_eq!(approved.canary_failures, 2);
    assert_eq!(approved.last_error.as_deref(), Some("canary hold"));

    // 4. Repeat sweep is a strict 0-write no-op on the ledger node.
    let sid = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    let v_after = store.node_get(&sid).unwrap().unwrap().version;
    restarted.run_once().await.unwrap();
    assert_eq!(store.node_get(&sid).unwrap().unwrap().version, v_after);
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
    store.seed_owner("human:owner").unwrap();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    put_task(&store, "t1", "todo", 1, &["scope:ui"], json!({}));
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
    body_done["required_approvals"] = json!(0);
    body_done["resolution"] = json!("already_shipped");
    store.seed_owner("human:owner").unwrap();
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("t1".into()),
                tags: tags_done,
                body: body_done,
                expected_version: Some(n.version),
            },
        )
        .unwrap();

    // 3. Add overlapping t2 (`scope:ui`): dispatcher must NOT deadlock on leftover `lock-t1`; it
    //    must GC `lock-t1` and immediately dispatch `t2`!
    put_task(&store, "t2", "todo", 2, &["scope:ui"], json!({}));
    let r2 = dispatcher.run_once().await.unwrap();
    assert_eq!(r2.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(), vec!["t2"]);
    assert!(r2.deferred_lock_conflicts.is_empty());
    assert!(store.node_get(&lock_node_id_for_task("t1")).unwrap().is_none());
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
async fn external_pause_override_node_opens_circuit_breaker_and_halts_dispatch() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, remote, _ctx) = build_supervisor(store.clone(), &root, false);

    put_task(&store, "t-todo", "todo", 1, &["scope:ui"], json!({}));
    put_task(&store, "t-approved", "approved", 0, &["scope:host"], json!({}));

    store.seed_owner("human:owner").unwrap();
    let pause_id = "policy:swarm.task_dispatch.pause".to_string();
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
    store.seed_owner("human:owner").unwrap();
    let pause_id = "policy:swarm.task_dispatch.pause".to_string();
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
    store.seed_owner("human:owner").unwrap();
    let owner_pause_id = "policy:swarm.task_dispatch.pause".to_string();
    let self_pause_id =
        format_state_node_id(&self_caller.principal, impromptu_swarm::STATE_TASK_DISPATCH_PAUSE)
            .unwrap();

    // Seed a todo task carrying stale park/error metadata from an earlier unparked failure.
    put_task(
        &store,
        "t-stale-meta",
        "todo",
        1,
        &["scope:ui"],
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
    put_task(&store, "t-after-retrip", "todo", 1, &["scope:host"], json!({}));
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
    let store = open_memory_store_with_path_locks();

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
        .install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), sh.clone()).with_store_host(support::test_swarm_store_host())))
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
                                    "scope:core".into(),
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
    put_task(&store, "t-first", "todo", 0, &["scope:ui"], json!({}));
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("t-race".into()),
                tags: vec!["task".into(), "status:todo".into(), "scope:core".into()],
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
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), spawn.handle()).with_store_host(support::test_swarm_store_host()));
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
                            tags: vec!["task".into(), "status:todo".into(), "scope:host".into()],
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
    put_task(&store2, "t-trigger", "todo", 0, &["scope:ui"], json!({}));
    store2
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("t-cas-only".into()),
                tags: vec!["task".into(), "status:todo".into(), "scope:host".into()],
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
    let bridge2 = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store2.clone()), spawn2.handle()).with_store_host(support::test_swarm_store_host()));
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
    put_task(&store, "t-stall", "todo", 0, &["scope:ui"], json!({ "required_approvals": 1 }));
    put_task(&store, "t-next", "todo", 1, &["scope:core"], json!({ "required_approvals": 1 }));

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
        .install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), sh.clone()).with_store_host(support::test_swarm_store_host())))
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
        .install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), sh.clone()).with_store_host(support::test_swarm_store_host())))
        .expect("install ActorBridge");
    sh.sync_context(&parent);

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
    let dispatcher = TaskDispatcher::new(store.clone(), sh.clone(), cfg).unwrap();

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
    assert!(store.node_get(task_id).unwrap().unwrap().tags.contains(&"status:done".to_string()));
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
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), spawn.handle()).with_store_host(support::test_swarm_store_host()));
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
                    tags: vec!["state".into(), "quota_state".into()],
                    owner: "agent:w0".into(),
                    body: json!({"until_ms": now_u + 600_000, "marked_at_ms": now_u}),
                },
                CommitOp::PutNode {
                    id: Some(cool_sid),
                    tags: vec!["state".into(), "quota_state".into()],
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
                tags: vec!["state".into(), "quota_state".into()],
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
    ctx.install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), spawn.handle()).with_store_host(support::test_swarm_store_host()))).unwrap();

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
                tags: vec!["state".into(), "quota_state".into()],
                owner: "agent:w0".into(),
                body: json!({"cleared_at_ms": now_u + 1}),
            }],
        )
        .unwrap();
    let all_nodes = store.node_query(impromptu_store::NodeQuery::default()).unwrap();
    assert!(active_model_cooldowns(&all_nodes, now_ms).is_empty());

    // Empty `{}` `quota.cleared.<model>` node falls back to `node.updated_at` (parity with
    // `packages/models` `extract_cleared_at_ms`).
    let empty_mark = format_state_node_id("agent:w0", "quota.mark.model-empty-clr").unwrap();
    let empty_clr = format_state_node_id("agent:w0", "quota.cleared.model-empty-clr").unwrap();
    store
        .commit_as(
            &Caller::new("w0"),
            &[],
            &[CommitOp::PutNode {
                id: Some(empty_mark),
                tags: vec!["state".into(), "quota_state".into()],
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
                tags: vec!["state".into(), "quota_state".into()],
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
    ctx2.install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store2.clone()), spawn2.handle()).with_store_host(support::test_swarm_store_host())))
        .unwrap();
    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        max_consecutive_failures: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        poll_interval_secs: 60,
        ..TaskDispatchConfig::default()
    };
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

    spawn2.handle().shutdown_all().await;
}

#[tokio::test]
async fn dispatch_composes_with_host_placement_affinity_and_capacity_deferral() {
    use impromptu_swarm::host_placement::{
        HostAffinity, HostPlacement, HostPlacementConfig, HostSpec, PreferredUnavailablePolicy,
    };
    use std::collections::BTreeMap;

    let store = open_memory_store_with_swarm();
    store.seed_owner("human:alice").unwrap();
    // Seed tasks using `channel:gpu` tag (no `body.channel`), typed `scope:cuda-*` affinity tags,
    // freeform `cuda` topic tag (still honored by explicit `model_by_tag` but never copied onto
    // the worker), and reserved tags (`standing`, `role:lead`) that must NOT leak.
    let human = Caller::human("alice").unwrap();
    for (id, prio, scope, scope_tag) in [
        ("t-gpu-1", 0, "g1.rs", "scope:cuda-1"),
        ("t-gpu-2", 1, "g2.rs", "scope:cuda-2"),
    ] {
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec![
                        "task".into(),
                        "status:todo".into(),
                        "channel:gpu".into(),
                        scope_tag.into(),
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
        affinity: vec![
            HostAffinity {
                channel: Some("gpu".into()),
                tag: Some("scope:cuda-1".into()),
                model: Some("model-gpu".into()),
                hosts: vec!["host-a".into()],
            },
            HostAffinity {
                channel: Some("gpu".into()),
                tag: Some("scope:cuda-2".into()),
                model: Some("model-gpu".into()),
                hosts: vec!["host-a".into()],
            },
        ],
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
    ctx.install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), spawn.handle()).with_store_host(support::test_swarm_store_host()))).unwrap();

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
    assert!(spawned[0].tags.contains(&"scope:cuda-1".to_string()));
    assert!(!spawned[0].tags.contains(&"cuda".to_string()));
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
    ctx.install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), spawn.handle()).with_store_host(support::test_swarm_store_host()))).unwrap();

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
    let cfg_v2 = TaskDispatchConfig {
        enabled: true,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        auto_clear_circuit_on_upgrade: true,
        promotion_rev: Some("rev-2".into()),
        ..TaskDispatchConfig::default()
    };
    let disp_v2 = TaskDispatcher::new(store.clone(), spawn.handle(), cfg_v2)
.unwrap();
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
    .unwrap();
    let _ = disp_v2b.run_once().await.unwrap();
    assert_eq!(disp_v2b.load_ledger().unwrap().global_canary_failures, 0);

    // An external pause (`circuit_opened_by_external_pause = true`) MUST NOT be cleared by an upgrade!
    let mut ext_paused = disp_v2.load_ledger().unwrap();
    ext_paused.circuit_open = true;
    ext_paused.circuit_opened_by_external_pause = true;
    ext_paused.circuit_reason = Some("manual pause".into());
    let pause_sid = "policy:swarm.task_dispatch.pause".to_string();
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
    let disp_v3 = TaskDispatcher::new(store.clone(), spawn.handle(), cfg_v3).unwrap();
    let rep_paused = disp_v3.run_once().await.unwrap();
    assert!(rep_paused.global_circuit_open, "external pause must stay open across upgrade");

}

#[tokio::test]
async fn persisted_keep_alive_worker_revives_on_supervisor_restart_while_stopped_stays_offline() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    store.seed_owner("human:owner").unwrap();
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
        let mut ab_cfg = ActorBridgeConfig::new(support::wrap_test_store(st), spawn.handle()).with_store_host(support::test_swarm_store_host());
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
async fn isolated_dev_workspace_dispatches_overlapping_scopes_in_parallel_disjoint_first() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_path_locks();
    store.seed_owner("human:owner").unwrap();
    let (spawn, _bridge, remote, _ctx) = build_supervisor(store.clone(), &root, true);

    // With explicit `ScopeHoldPolicy::Soft`, an in_review viewport card does NOT hard-block
    // overlapping viewport todo tasks when each worker receives an isolated dev_workspace;
    // disjoint t-ui-1 still dispatches ahead of overlapping higher-priority viewport cards, and
    // remaining WIP slots fill with overlapping tasks.
    put_task(&store, "t-rev", "in_review", 0, &["scope:viewport"], json!({}));
    put_task(&store, "t-vp-1", "todo", 0, &["scope:viewport"], json!({}));
    put_task(&store, "t-vp-2", "todo", 1, &["scope:viewport"], json!({}));
    put_task(&store, "t-ui-1", "todo", 2, &["scope:ui"], json!({}));
    put_task(&store, "t-ui-2", "todo", 2, &[], json!({ "file_scopes": ["clients/web/src/**"] }));
    put_task(&store, "t-vp-3", "todo", 3, &["scope:viewport"], json!({}));

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        worker_target_scheme: "mock".into(),
        scope_hold_policy: impromptu_swarm::ScopeHoldPolicy::Soft,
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
    done_body["required_approvals"] = json!(0);
    store.seed_owner("human:owner").unwrap();
    store
        .commit_as(
            &Caller::new("human:owner"),
            &[],
            &[CommitOp::PutNode {
                id: Some("t-rev".into()),
                tags: vec!["task".into(), "status:done".into(), "scope:viewport".into()],
                owner: rev.owner,
                body: { done_body["resolution"] = json!("already_shipped"); done_body },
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

}

#[tokio::test]
async fn shared_tree_without_dev_workspace_strictly_serializes_overlapping_scopes() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_path_locks();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    put_task(&store, "t-rev", "in_review", 0, &["scope:viewport"], json!({}));
    put_task(&store, "t-vp-1", "todo", 0, &["scope:viewport"], json!({}));
    put_task(&store, "t-ui-1", "todo", 1, &["scope:ui"], json!({}));
    put_task(&store, "t-ui-2", "todo", 2, &[], json!({ "file_scopes": ["clients/web/src/**"] }));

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
            paths: vec!["clients/web/**".into()],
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

    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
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

}

#[test]
fn isolated_planner_hard_blocks_exclusive_and_missing_or_invalid_mode_locks() {
    use impromptu_swarm::EDGE_KIND_CLAIMS;

    // Plain in-memory store (without PathLocks commit hook) so we can also seed a malformed
    // `mode: "bogus"` lock node and verify `plan_dispatch_cycle` fails closed to Exclusive.
    let store = in_memory_store();
    put_task(&store, "t-vp", "todo", 0, &["scope:viewport"], json!({}));
    put_task(&store, "t-ui", "todo", 0, &["scope:ui"], json!({}));
    put_task(&store, "t-shell", "todo", 0, &[], json!({ "file_scopes": ["packages/shell/**"] }));
    put_task(&store, "t-host", "todo", 1, &["scope:host"], json!({}));
    put_task(&store, "t-docs", "todo", 2, &[], json!({ "file_scopes": ["docs/**"] }));
    put_task(&store, "t-core", "todo", 3, &["scope:core"], json!({}));

    let caller = Caller::new("other");
    let lock_specs = [
        ("ext-lock-omitted", json!({ "paths": ["clients/web/**"], "expires_at_ms": 90_000 })),
        (
            "ext-lock-bogus",
            json!({ "paths": ["packages/shell/**"], "mode": "bogus", "expires_at_ms": 90_000 }),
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
    let bridge = ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), spawn.handle()).with_store_host(support::test_swarm_store_host()));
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
        scope_hold_policy: impromptu_swarm::ScopeHoldPolicy::Soft,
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
        assert_eq!(args.first().copied(), Some("run"), "expected leading `run`: {args:?}");
        let p_idx = args.iter().position(|&a| a == "-p").expect("missing `-p` flag");
        let prompt = args.get(p_idx + 1).copied().expect("missing prompt arg");
        assert!(prompt.contains(&format!("Worker principal: {}", item.worker_id)));
    }

    std::fs::write(&release_flag, b"ok").unwrap();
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
        json!({ "file_scopes": ["packages/swarm/**"] }),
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
        .install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), sh.clone()).with_store_host(support::test_swarm_store_host())))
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
    assert_eq!(trusted["spawn_env"]["IMP_FILE_SCOPES"], json!("packages/swarm/**"));
    let ws_cwd = std::fs::canonicalize(trusted["workspace_cwd"].as_str().unwrap()).unwrap();
    assert!(ws_cwd.starts_with(std::fs::canonicalize(&ws_root).unwrap()));
    assert_ne!(ws_cwd, std::fs::canonicalize(root.path()).unwrap());

    // Parent remains completely untouched.
    assert_eq!(parent.system_prompt(), lead_sys);
    assert_eq!(parent.turn_state().messages.len(), 2);
    sh.shutdown_all().await;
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
async fn superseded_and_duplicate_approved_tasks_skip_submit_and_promote_and_leave_unapproved_alone() {
    use impromptu_swarm::{TAG_CIRCUIT_OPEN, TAG_PARKED};
    let root = TempDir::new().unwrap();
    let store = in_memory_store();
    support::configure_swarm_store(&store);
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    let ran_marker = root.path().join("gate_ran");
    let touch_cmd = vec![
        "/bin/sh".into(),
        "-c".into(),
        format!("touch '{}'; exit 99", ran_marker.display()),
    ];
    let wait_tag = impromptu_swarm::WaitTarget::parse("human:owner").unwrap().to_tag();
    let attn_tag = impromptu_swarm::AttentionReason::Decision.to_tag();
    put_task(
        &store,
        "t-sup",
        "approved",
        1,
        &["ui", TAG_PARKED, TAG_CIRCUIT_OPEN, &wait_tag, &attn_tag],
        json!({
            "resolution": impromptu_swarm::RESOLUTION_SUPERSEDED,
            "superseded_by": "t-repl",
            "pending_cl": "4402",
            "parked_reason": "stale conflict",
            "parked_stage": "submit",
            "circuit_open": true,
        }),
    );
    put_task(
        &store,
        "t-dup",
        "approved",
        2,
        &["ui"],
        json!({
            "resolution": impromptu_swarm::RESOLUTION_DUPLICATE,
            "pending_cl": "4403",
        }),
    );
    put_task(
        &store,
        "t-ship-repl",
        "approved",
        3,
        &["ui"],
        json!({
            "resolution": impromptu_swarm::RESOLUTION_ALREADY_SHIPPED,
            "superseded_by": "t-repl",
            "pending_cl": "4404",
        }),
    );
    // Unapproved tasks must NEVER be auto-closed by TaskDispatcher (no confused deputy).
    put_task(
        &store,
        "t-in-rev",
        "in_review",
        1,
        &["ui"],
        json!({ "resolution": impromptu_swarm::RESOLUTION_ALREADY_SHIPPED }),
    );
    put_task(
        &store,
        "t-blk",
        "blocked",
        1,
        &["ui"],
        json!({ "resolution": impromptu_swarm::RESOLUTION_SUPERSEDED }),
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

    assert!(!ran_marker.exists(), "terminal-done resolutions must never invoke submit/canary/promote");
    assert_eq!(rep.skipped_terminal_resolution, vec!["t-sup", "t-dup"]);
    assert_eq!(rep.skipped_already_shipped, vec!["t-ship-repl"]);
    assert!(rep.promoted.is_empty() && rep.failed.is_empty(), "rep={rep:?}");

    let sup = store.node_get("t-sup").unwrap().unwrap();
    assert!(sup.has_tag("status:done") && sup.has_tag("superseded"));
    assert!(!sup.has_tag(TAG_PARKED) && !sup.has_tag(TAG_CIRCUIT_OPEN));
    assert!(impromptu_swarm::collect_waiting_tags(&sup.tags).is_empty());
    assert!(!sup.tags.iter().any(|t| impromptu_swarm::is_attention_tag(t)));
    assert_eq!(sup.body["resolution"], json!("superseded"));
    assert_eq!(sup.body["superseded_by"], json!("t-repl"));
    assert!(sup.body.get("promotion_receipt").is_none());
    assert!(sup.body.get("parked_reason").is_none() && sup.body.get("circuit_open").is_none());
    assert!(store
        .events_since(0, None)
        .unwrap()
        .iter()
        .any(|e| e.kind == impromptu_swarm::EVENT_WAIT_RESOLVED
            && e.payload["node_id"] == json!("t-sup")));

    let dup = store.node_get("t-dup").unwrap().unwrap();
    assert!(dup.has_tag("status:done") && !dup.has_tag("superseded"));
    assert_eq!(dup.body["resolution"], json!("duplicate"));

    let ship_repl = store.node_get("t-ship-repl").unwrap().unwrap();
    assert!(ship_repl.has_tag("status:done") && ship_repl.has_tag("superseded"));
    assert_eq!(ship_repl.body["resolution"], json!("already_shipped"));

    assert!(store.node_get("t-in-rev").unwrap().unwrap().has_tag("status:in_review"));
    assert!(store.node_get("t-blk").unwrap().unwrap().has_tag("status:blocked"));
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
    impromptu_tasks::update_task_in_store(
        &store,
        &Caller::new(format!("agent:{w1}")),
        &impromptu_tasks::TasksConfig::default(), impromptu_tasks::TaskUpdateReq { task_id: "t-retry".into(),
            pending_change: Some(json!("cl/4501")),
            ..Default::default()
        }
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
    let state_node = store.node_get(&sid).unwrap().unwrap();
    assert!(
        serde_json::to_vec(&state_node.body).unwrap().len()
            <= impromptu_swarm::MAX_DISPATCH_STATE_NODE_BYTES
    );
    let ledger = dispatcher.load_ledger().unwrap();
    let rec = &ledger.tasks["t-retry"];
    assert_eq!(rec.pending_cl.as_deref(), Some("cl/4501"));
    assert_eq!(rec.prior_workspace_ids, vec![ws1_id]);
    let t2 = store.node_get("t-retry").unwrap().unwrap();
    assert_eq!(t2.body.get("pending_change"), Some(&json!("cl/4501")));
    assert!(t2.body.get("pending_cl").is_none());
}

#[tokio::test]
async fn task_dispatch_prefers_canonical_change_fields_and_clears_both_pending_keys() {
    let root = TempDir::new().unwrap();
    let store = in_memory_store();
    let (spawn, _bridge, remote, _ctx) = build_supervisor(store.clone(), &root, false);

    // Dual-key todo task: canonical pending_change wins over stale legacy pending_cl and
    // dispatch strips legacy pending_cl while preserving structured pending_change.
    put_task(
        &store,
        "t-dual",
        "todo",
        1,
        &["ui"],
        json!({
            "pending_change": { "id": "cl/4510", "url": "https://example.invalid/4510" },
            "pending_cl": "111",
        }),
    );
    // Approved task with canonical submitted_change + stale pending_change & pending_cl.
    put_task(
        &store,
        "t-done-sub",
        "approved",
        1,
        &["docs"],
        json!({
            "pending_change": "4509",
            "pending_cl": "110",
            "submitted_change": "cl/4520",
            "submitted_cl": 100,
        }),
    );
    let cfg = TaskDispatchConfig {
        enabled: true,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let rep = dispatcher.run_once().await.unwrap();
    assert_eq!(rep.dispatched.len(), 1, "rep={rep:?}");
    assert_eq!(rep.promoted, vec!["t-done-sub"], "rep={rep:?}");

    let spec = remote.spawned.lock().unwrap()[0].clone();
    assert_eq!(spec.env.get("IMP_PENDING_CL").map(String::as_str), Some("cl/4510"));
    assert!(spec.prompt.as_deref().unwrap_or("").contains("pending_change="));
    let dual = store.node_get("t-dual").unwrap().unwrap();
    assert_eq!(dual.body["pending_change"]["id"], json!("cl/4510"));
    assert!(dual.body.get("pending_cl").is_none());

    let done = store.node_get("t-done-sub").unwrap().unwrap();
    assert_eq!(done.body.get("submitted_change"), Some(&json!(4520)));
    assert!(done.body.get("submitted_cl").is_none());
    assert!(done.body.get("pending_change").is_none());
    assert!(done.body.get("pending_cl").is_none());

    // Approved task updated via task_update with non-numeric OSS submitted_change clears pending keys.
    put_task(&store, "t-oss-done", "approved", 1, &["eval"], json!({ "pending_cl": "112" }));
    impromptu_tasks::update_task_in_store(
        &store,
        &Caller::new("lead"),
        &impromptu_tasks::TasksConfig::default(),
        impromptu_tasks::TaskUpdateReq {
            task_id: "t-oss-done".into(),
            pending_change: Some(json!("ssyqwrsx")),
            submitted_change: Some(json!("deadbeef12")),
            ..Default::default()
        },
    )
    .unwrap();
    let rep2 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep2.promoted, vec!["t-oss-done"], "rep2={rep2:?}");
    let oss_done = store.node_get("t-oss-done").unwrap().unwrap();
    assert_eq!(oss_done.body.get("submitted_change"), Some(&json!("deadbeef12")));
    assert!(oss_done.body.get("pending_change").is_none());
    assert!(oss_done.body.get("pending_cl").is_none());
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
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg.clone()).unwrap();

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

    // Second immediate sweep: cleaned IDs and dirty quarantine are persisted -> 0 new calls.
    let rep2 = dispatcher.run_once().await.unwrap();
    assert!(rep2.gc_removed_workspaces.is_empty());
    assert!(rep2.gc_skipped_dirty.is_empty());
    assert_eq!(gc_calls.lock().unwrap().len(), calls1.len());

    // Simulated restart well past the 24h max cooldown: dirty workspace remains quarantined.
    let restarted = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let rep3 = restarted
        .run_once_at(store.now_ms().saturating_add(200_000_000))
        .await
        .unwrap();
    assert!(rep3.gc_removed_workspaces.is_empty());
    assert!(rep3.gc_skipped_dirty.is_empty());
    assert_eq!(gc_calls.lock().unwrap().len(), calls1.len());
}

#[tokio::test]
async fn workspace_gc_quarantines_dirty_err_backs_off_transient_and_pauses_while_host_busy() {
    use impromptu_core::{Func, Output};
    use impromptu_swarm::{
        actor_upsert, record_turn_end, ActorUpsertReq, TaskDispatchRecord, META_ACTIVE_TURN,
    };
    use impromptu_turn::{ContextToolExt, DoorClass, FuncToolExt};

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, mut ctx) = build_supervisor(store.clone(), &root, false);

    let gc_calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let gc_calls_c = Arc::clone(&gc_calls);
    ctx.tool(
        Func::tool(
            json!({"name": "workspace_gc", "description": "gc", "parameters": {"type": "object"}}),
            move |inp| {
                let gc_calls = Arc::clone(&gc_calls_c);
                async move {
                    let id = inp.event.payload["id"].as_str().unwrap_or("").to_string();
                    assert_eq!(inp.event.payload["force"], json!(false));
                    gc_calls.lock().unwrap().push(id.clone());
                    if id == "dev-t-dirty-err-a1" {
                        return Err(format!("workspace '{id}' is dirty; pass force: true"));
                    }
                    if id == "dev-t-transient-a1" {
                        return Err("rpc temporarily unavailable".into());
                    }
                    Ok(Output::text(json!({"removed": [id], "skipped_dirty": []}).to_string()))
                }
            },
        )
        .with_door(DoorClass::OneWay),
    );
    spawn.handle().sync_context(&ctx);

    put_task(&store, "t-dirty-err", "done", 1, &["ui"], json!({}));
    put_task(&store, "t-transient", "done", 1, &["ui"], json!({}));
    let mut ledger = DispatchLedger::default();
    ledger.tasks.insert(
        "t-dirty-err".into(),
        TaskDispatchRecord {
            last_workspace_id: Some("dev-t-dirty-err-a1".into()),
            ..Default::default()
        },
    );
    ledger.tasks.insert(
        "t-transient".into(),
        TaskDispatchRecord {
            last_workspace_id: Some("dev-t-transient-a1".into()),
            ..Default::default()
        },
    );
    let ledger_id = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some(ledger_id.clone()),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ledger).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    let cfg = TaskDispatchConfig {
        enabled: true,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        poll_interval_secs: 1,
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg.clone()).unwrap();
    let t0 = 1_700_000_000_000_i64;
    let r0 = dispatcher.run_once_at(t0).await.unwrap();
    assert_eq!(r0.gc_skipped_dirty, vec!["dev-t-dirty-err-a1"]);
    assert_eq!(gc_calls.lock().unwrap().len(), 2);

    // Transient error backs off exponentially: 10m -> 20m -> 40m; dirty error is never retried.
    let count_for = |target: &str| {
        gc_calls.lock().unwrap().iter().filter(|s| s.as_str() == target).count()
    };
    dispatcher.run_once_at(t0 + 599_999).await.unwrap();
    assert_eq!(count_for("dev-t-transient-a1"), 1);
    let t1 = t0 + 600_000;
    dispatcher.run_once_at(t1).await.unwrap();
    assert_eq!(count_for("dev-t-transient-a1"), 2);
    dispatcher.run_once_at(t1 + 1_199_999).await.unwrap();
    assert_eq!(count_for("dev-t-transient-a1"), 2);
    let t2 = t1 + 1_200_000;
    dispatcher.run_once_at(t2).await.unwrap();
    assert_eq!(count_for("dev-t-transient-a1"), 3);
    dispatcher.run_once_at(t2 + 2_399_999).await.unwrap();
    assert_eq!(count_for("dev-t-transient-a1"), 3);
    dispatcher.run_once_at(t2 + 2_400_000).await.unwrap();
    assert_eq!(count_for("dev-t-transient-a1"), 4);
    assert_eq!(count_for("dev-t-dirty-err-a1"), 1);

    // Fresh dispatcher after restart (48h later) still skips the quarantined dirty workspace.
    let restarted = TaskDispatcher::new(store.clone(), spawn.handle(), cfg.clone()).unwrap();
    restarted.run_once_at(t2 + 172_800_000).await.unwrap();
    assert_eq!(count_for("dev-t-dirty-err-a1"), 1);

    // Background `run_loop` pauses GC while `lead` has an active turn, then runs newest-first
    // capped at 2 workspaces per sweep once `lead` goes idle.
    let root2 = TempDir::new().unwrap();
    let store2 = open_memory_store_with_swarm();
    store2.seed_owner("human:admin").unwrap();
    let (spawn2, _bridge2, _remote2, mut ctx2) = build_supervisor(store2.clone(), &root2, false);
    let bg_calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let bg_calls_c = Arc::clone(&bg_calls);
    ctx2.tool(
        Func::tool(
            json!({"name": "workspace_gc", "description": "gc", "parameters": {"type": "object"}}),
            move |inp| {
                let bg_calls = Arc::clone(&bg_calls_c);
                async move {
                    let id = inp.event.payload["id"].as_str().unwrap_or("").to_string();
                    bg_calls.lock().unwrap().push(id.clone());
                    Ok(Output::text(json!({"removed": [id], "skipped_dirty": []}).to_string()))
                }
            },
        )
        .with_door(DoorClass::OneWay),
    );
    spawn2.handle().sync_context(&ctx2);

    actor_upsert(
        &store2,
        &Caller::raw("human:admin"),
        ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["agent:lead".into(), "role:lead".into()],
            meta: Some(json!({ META_ACTIVE_TURN: true })),
            ..Default::default()
        },
    )
    .unwrap();

    let mut ledger2 = DispatchLedger::default();
    for (tid, ws, ts) in [
        ("t-old", "dev-t-old-a1", 100_i64),
        ("t-mid", "dev-t-mid-a1", 200_i64),
        ("t-new", "dev-t-new-a1", 300_i64),
    ] {
        put_task(&store2, tid, "done", 1, &["ui"], json!({}));
        ledger2.tasks.insert(
            tid.into(),
            TaskDispatchRecord {
                last_workspace_id: Some(ws.into()),
                last_dispatched_ms: Some(ts),
                ..Default::default()
            },
        );
    }
    store2
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some(ledger_id),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ledger2).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    let d2 = TaskDispatcher::new(store2.clone(), spawn2.handle(), cfg).unwrap();
    let stop = impromptu_core::CancellationToken::new();
    let d2_loop = d2.clone();
    let stop_loop = stop.clone();
    let handle = tokio::spawn(async move { d2_loop.run_loop(stop_loop).await });

    // Confirm a full sweep ran while `lead` is busy (a `todo` task dispatches), yet 0 GC calls ran.
    put_task(&store2, "t-probe", "todo", 1, &["store"], json!({}));
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if store2.node_get("t-probe").unwrap().unwrap().body["status"] == json!("in_progress") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "probe task did not dispatch");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        bg_calls.lock().unwrap().is_empty(),
        "background workspace_gc must pause while lead is mid-turn: {:?}",
        bg_calls.lock().unwrap()
    );

    // Once `lead` finishes its turn, background GC cleans the 2 newest workspaces and stops.
    record_turn_end(&store2, "lead", None).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if bg_calls.lock().unwrap().len() >= 2 {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "background GC did not resume after idle");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        *bg_calls.lock().unwrap(),
        vec!["dev-t-new-a1".to_string(), "dev-t-mid-a1".to_string()]
    );

    stop.cancel();
    tokio::time::timeout(Duration::from_secs(5), handle).await.unwrap().unwrap();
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
    let dispatcher = TaskDispatcher::new(store.clone(), sh.clone(), cfg).unwrap();

    // --- Case (1a) Promoted `done` + 0-diff `already_shipped` `done` + Case (1b) `cancelled` ---
    put_task(
        &store,
        "t-promote",
        "approved",
        1,
        &["scope:packages/swarm"],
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
        &["scope:packages/swarm"],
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
                        "scope": ["packages/swarm/src/actors.rs"],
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
                        "scope": ["packages/swarm/src/task_dispatch.rs"],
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

    put_task(&store, "task-7", "todo", 0, &["scope:ui"], json!({}));
    put_task(&store, "task-8", "todo", 1, &["scope:state/store"], json!({}));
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
    impromptu_tasks::update_task_in_store(
        &store,
        &Caller::new("agent:w-task-7-a1"),
        &impromptu_tasks::TasksConfig::default(), impromptu_tasks::TaskUpdateReq { task_id: "task-7".into(),
            pending_change: Some(json!("cl/7707")),
            ..Default::default()
        }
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
    put_task(&store, &long_id, "todo", 0, &["scope:ui"], json!({}));
    put_task(&store, "t-perm", "todo", 1, &["scope:state/store"], json!({}));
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
    ctx.install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), spawn.handle()).with_store_host(support::test_swarm_store_host()))).unwrap();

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

}



#[test]
fn extract_task_file_scopes_uses_only_explicit_fields_and_typed_scope_tags() {
    use impromptu_swarm::task_dispatch::extract_task_file_scopes_in_repo;

    let sorted = |mut v: Vec<String>| {
        v.sort();
        v
    };

    let store = in_memory_store();
    put_task(
        &store,
        "t-wb",
        "todo",
        1,
        &["scope:packages/swarm", "scope:packages/workbench", "scope:ui", "docs", "verifiers"],
        json!({}),
    );
    let wb = store.node_get("t-wb").unwrap().unwrap();
    assert_eq!(
        sorted(extract_task_file_scopes(&wb)),
        vec!["clients/web/**", "packages/swarm/**", "packages/workbench/**"]
    );

    put_task(
        &store,
        "t-body",
        "todo",
        1,
        &["flywheel", "ui", "swarm"],
        json!({
            "paths": ["packages/flywheel/**"],
            "scopes": "eval, packages/registry.toml",
            "component": "verifiers",
        }),
    );
    let body_node = store.node_get("t-body").unwrap().unwrap();
    assert_eq!(
        sorted(extract_task_file_scopes(&body_node)),
        vec!["packages/flywheel/**", "packages/registry.toml", "tools/eval/**", "tools/verify/**"]
    );

    put_task(
        &store,
        "t-misc",
        "todo",
        1,
        &[
            "scope:packages/workbench",
            "scope:packages/registry.toml",
            "scope:skills",
            "scope:docs",
            "scope:eval",
            "scope:viewport",
            "scope:../escape",
        ],
        json!({}),
    );
    let misc = store.node_get("t-misc").unwrap().unwrap();
    assert_eq!(
        sorted(extract_task_file_scopes(&misc)),
        vec![
            "docs/**",
            "packages/registry.toml",
            "packages/workbench/**",
            "skills/**",
            "tools/eval/**",
            "viewport",
        ]
    );

    put_task(&store, "t-unscoped", "todo", 1, &["velocity", "p0", "ui", "packages/swarm"], json!({}));
    let unscoped = store.node_get("t-unscoped").unwrap().unwrap();
    assert_eq!(extract_task_file_scopes(&unscoped), vec!["**"]);

    // Even when matching repo and downstream stack-layer directories exist, bare freeform tags
    // never synthesize file-lock scopes in `extract_task_file_scopes_in_repo` or planning.
    let repo = TempDir::new().unwrap();
    for rel in [
        "packages/swarm",
        "packages/custom_plug",
        "vendor/packages/swarm",
        "vendor/packages/chat_bridge",
        "vendor/swarm",
        "vendor/deploy",
        "todo",
        "target",
        ".hidden/packages/secret",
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
    assert_eq!(extract_task_file_scopes_in_repo(&dyn_node, Some(repo.path())), vec!["**"]);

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
    assert_eq!(plan.dispatches[0].scopes, vec!["**"]);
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
    put_task(&store, "t-never", "blocked", 1, &["scope:docs"], json!({}));
    put_task(&store, "t-block", "todo", 1, &["scope:ui"], json!({}));
    put_task(&store, "t-cancel", "todo", 1, &["scope:state/store"], json!({}));
    put_task(&store, "t-ok", "todo", 1, &["scope:packages/tape"], json!({ "required_approvals": 0 }));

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
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg.clone()).unwrap();

    let r1 = dispatcher.run_once().await.unwrap();
    assert_eq!(r1.dispatched.len(), 3);
    assert!(read_lines().is_empty(), "active dispatches must not trigger stage_cleanup_cmd");

    // Move t-block -> blocked, t-cancel -> cancelled, t-ok -> approved (promotes to done).
    put_task(&store, "t-block", "blocked", 1, &["scope:ui"], json!({}));
    put_task(&store, "t-cancel", "cancelled", 1, &["scope:state/store"], json!({}));
    put_task(&store, "t-ok", "approved", 1, &["scope:packages/tape"], json!({ "required_approvals": 0 }));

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
    put_task(&store, "t-block", "todo", 1, &["scope:ui"], json!({}));
    let r_re = dispatcher.run_once().await.unwrap();
    assert_eq!(
        r_re.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-block"]
    );
    assert_eq!(read_lines().len(), 2);
    put_task(&store, "t-block", "blocked", 1, &["scope:ui"], json!({}));
    let _ = dispatcher.run_once().await.unwrap();
    assert_eq!(read_lines().len(), 3);
    assert_eq!(read_lines()[2], "env=t-block args=reset-dev --if-task t-block --json");

    // Tripping circuit-open on an approved task with conflicting `already_shipped` + `pending_cl`
    // invokes stage_cleanup_cmd once (and NOT on the first non-tripping failure).
    let fail_dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    put_task(
        &store,
        "t-circuit",
        "approved",
        1,
        &["core"],
        json!({
            "required_approvals": 0,
            "resolution": "already_shipped",
            "pending_cl": "cl/999",
        }),
    );
    let rf1 = fail_dispatcher.run_once().await.unwrap();
    assert_eq!(rf1.failed, vec!["t-circuit"]);
    assert!(rf1.circuit_opened.is_empty());
    assert_eq!(read_lines().len(), 3, "non-tripping failure must not clean stage");

    // Re-enter approved with the same unresolved conflict -> trips per-task circuit-open.
    put_task(
        &store,
        "t-circuit",
        "approved",
        1,
        &["core"],
        json!({
            "required_approvals": 0,
            "resolution": "already_shipped",
            "pending_cl": "cl/999",
        }),
    );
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






fn seed_ledger(store: &Store, principal: &str, ledger: &DispatchLedger) {
    let caller = Caller::new(principal);
    let sid = format_state_node_id(&caller.principal, STATE_TASK_DISPATCH_STATE).unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some(sid),
                tags: vec!["state".into()],
                body: serde_json::to_value(ledger).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
}



#[test]
fn published_role_pools_follow_the_config_and_hide_command_arguments() {
    use impromptu_swarm::publish_role_pools;
    let root = TempDir::new().unwrap();
    let cfg = root.path().join("swarm.toml");
    let write = |enabled: bool, pools: &str| {
        std::fs::write(&cfg, format!("[swarm.task_dispatch]\nenabled = {enabled}\n{pools}")).unwrap()
    };
    let auditor = "[swarm.pools.auditor]\nlifecycle = \"oneshot\"\nscope = \"thread\"\ncommand = [\"/bin/audit\", \"--token\", \"s3cret\"]\n";
    let store = open_memory_store_with_swarm();
    let lead = Caller::new("agent:lead");
    let publish = || publish_role_pools(&store, &lead, Some(&cfg), Some("agent:lead"), 20_000).unwrap();
    let read = || store.node_get("state:agent:lead:swarm.role_pools").unwrap();
    let roles = || -> Vec<String> {
        let node = read().unwrap();
        let pools = node.body["pools"].as_array().unwrap().clone();
        pools.iter().map(|p| p["role"].as_str().unwrap().to_string()).collect()
    };

    write(false, auditor);
    assert!(!publish(), "nothing to publish while dispatch is off");
    assert!(read().is_none());

    write(true, auditor);
    assert!(publish());
    assert!(!publish(), "an unchanged snapshot is not written again");
    assert!(roles().contains(&"auditor".to_string()));
    let node = read().unwrap();
    assert_eq!(node.body["enabled"], json!(true));
    assert!(node.tags.contains(&"role_pools".to_string()));
    let text = node.body.to_string();
    assert!(text.contains("/bin/audit") && !text.contains("s3cret"), "{text}");

    write(true, "[swarm.pools.worker]\nlifecycle = \"scoped\"\n");
    assert!(publish());
    assert!(!roles().contains(&"auditor".to_string()), "a removed pool leaves no row");

    write(false, auditor);
    assert!(publish(), "turning dispatch off clears the earlier pools");
    assert_eq!(read().unwrap().body["enabled"], json!(false));
    assert!(roles().is_empty());
}

#[tokio::test]
async fn external_pause_hard_stops_all_lanes_including_layered_over_canary_circuit_and_snapshot() {
    use impromptu_swarm::{read_role_pools_snapshot, RolePoolsSnapshot};

    // Rollback-safety: default serialized structs omit new false booleans.
    let def_ledger = serde_json::to_value(DispatchLedger::default()).unwrap();
    assert!(def_ledger.get("external_pause_active").is_none());
    let def_snap = serde_json::to_value(RolePoolsSnapshot::default()).unwrap();
    assert!(def_snap.get("canary_circuit_open").is_none());

    let root = TempDir::new().unwrap();
    let cfg_path = root.path().join("swarm.toml");
    std::fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
max_concurrent_tasks = 6
worker_target_scheme = "mock"
canary_retry_backoff_ms = 30000

[swarm.pools.worker]
lifecycle = "scoped"
binding = "task_claim"
max_concurrent = 6
workspace_mode = "none"

[swarm.pools.reviewer]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 4
workspace_mode = "none"

[swarm.pools.auditor]
lifecycle = "oneshot"
scope = "thread"
command = ["/usr/bin/env", "auditor"]
"#,
    )
    .unwrap();

    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);
    seed_ledger(
        &store,
        "lead",
        &DispatchLedger {
            circuit_open: true,
            circuit_opened_by_external_pause: false,
            global_canary_failures: 2,
            circuit_reason: Some("canary boom".into()),
            circuit_opened_at_ms: Some(10_000),
            last_promotion_rev: Some("rev-1".into()),
            ..DispatchLedger::default()
        },
    );

    // Canary-only snapshot: reviewer/auditor stay unpaused; worker signals non-P0 hold.
    let s_canary =
        read_role_pools_snapshot(&store, Some(&cfg_path), &[], Some("lead"), 120, 20_000).unwrap();
    assert!(!s_canary.paused);
    assert!(!s_canary.paused_by_external_override);
    assert!(s_canary.canary_circuit_open);
    assert_eq!(s_canary.pause_reason.as_deref(), Some("canary boom"));
    assert!(s_canary.pools["worker"].paused);
    assert!(s_canary.pools["worker"]
        .pause_reason
        .as_deref()
        .is_some_and(|r| r.contains("P0 repair")));
    assert!(!s_canary.pools["reviewer"].paused);
    assert!(!s_canary.pools["auditor"].paused);

    // Layer explicit external pause over the already-open canary breaker.
    let pause_id = "policy:swarm.task_dispatch.pause".to_string();
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some(pause_id.clone()),
                tags: vec!["state".into()],
                body: json!({ "paused": true, "reason": "operator freeze" }),
                expected_version: None,
            },
        )
        .unwrap();

    let s_paused =
        read_role_pools_snapshot(&store, Some(&cfg_path), &[], Some("lead"), 120, 21_000).unwrap();
    assert!(s_paused.paused && s_paused.paused_by_external_override);
    assert!(!s_paused.canary_circuit_open);
    assert_eq!(s_paused.pause_reason.as_deref(), Some("operator freeze"));
    assert!(s_paused.pools.values().all(|p| p.paused));

    put_task(&store, "t-p0-todo", "todo", 0, &[], json!({ "file_scopes": ["p1/**"] }));
    put_task(&store, "t-p0-rev", "in_review", 0, &[], json!({ "file_scopes": ["p2/**"] }));
    put_task(
        &store,
        "t-p0-app",
        "approved",
        0,
        &[],
        json!({ "file_scopes": ["p3/**"], "pending_cl": "701" }),
    );
    put_task(
        &store,
        "t-p1-app",
        "approved",
        1,
        &[],
        json!({ "file_scopes": ["p4/**"], "pending_cl": "702" }),
    );
    put_task(
        &store,
        "t-p1-sub",
        "approved",
        1,
        &[],
        json!({ "file_scopes": ["p5/**"], "submitted_cl": 1703, "cl_verified": true }),
    );

    let mut cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    cfg.auto_clear_circuit_on_upgrade = true;
    cfg.promotion_rev = Some("rev-2".into());
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg.clone()).unwrap();

    // Full hard stop across P0 worker dispatch, reviewer dispatch, promote, and upgrade clear.
    let held = dispatcher.run_once_at(22_000).await.unwrap();
    assert!(held.global_circuit_open);
    assert!(held.dispatched.is_empty());
    assert!(held.role_dispatched.is_empty());
    assert!(held.promoted.is_empty());
    let l_held = dispatcher.load_ledger().unwrap();
    assert!(l_held.is_externally_paused());
    assert!(!l_held.circuit_opened_by_external_pause);
    assert_eq!(l_held.global_canary_failures, 2);
    assert_eq!(l_held.circuit_opened_at_ms, Some(10_000));

    // Unpausing WITHOUT reset_circuit preserves the underlying canary breaker.
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some(pause_id.clone()),
                tags: vec!["state".into()],
                body: json!({ "paused": false }),
                expected_version: None,
            },
        )
        .unwrap();
    let s_unpaused =
        read_role_pools_snapshot(&store, Some(&cfg_path), &[], Some("lead"), 120, 23_000).unwrap();
    assert!(!s_unpaused.paused && !s_unpaused.paused_by_external_override);
    assert!(s_unpaused.canary_circuit_open);
    assert_eq!(s_unpaused.pause_reason.as_deref(), Some("canary boom"));
    assert!(!s_unpaused.pools["reviewer"].paused);

    let mut hold_cfg = cfg.clone();
    hold_cfg.auto_promote_approved = false;
    let hold_dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), hold_cfg).unwrap();
    let after_unpause = hold_dispatcher.run_once_at(24_000).await.unwrap();
    assert!(after_unpause.global_circuit_open);
    assert_eq!(
        after_unpause.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-p0-todo"]
    );
    assert_eq!(
        after_unpause.role_dispatched.iter().map(|d| d.scope_id.as_str()).collect::<Vec<_>>(),
        vec!["t-p0-rev"]
    );
    assert!(store.node_get("t-p1-sub").unwrap().unwrap().has_tag("status:approved"));
    assert!(store.node_get("t-p1-app").unwrap().unwrap().has_tag("status:approved"));

    // One-shot reset_circuit clears the canary breaker and drains all queued approved tasks once.
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some(pause_id),
                tags: vec!["state".into()],
                body: json!({ "paused": false, "reset_circuit": true }),
                expected_version: None,
            },
        )
        .unwrap();
    let after_reset = dispatcher.run_once_at(25_000).await.unwrap();
    assert!(!after_reset.global_circuit_open);
    let mut promoted = after_reset.promoted.clone();
    promoted.sort();
    assert_eq!(promoted, vec!["t-p0-app", "t-p1-app", "t-p1-sub"], "after_reset={after_reset:?}");
    let s_closed =
        read_role_pools_snapshot(&store, Some(&cfg_path), &[], Some("lead"), 120, 26_000).unwrap();
    assert!(!s_closed.paused && !s_closed.canary_circuit_open);
    assert!(s_closed.pools.values().all(|p| !p.paused));

    // Standalone external pause from a closed circuit also stops P0 dispatch, review, submit, promote.
    let pause_id2 = "policy:swarm.task_dispatch.pause".to_string();
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some(pause_id2.clone()),
                tags: vec!["state".into()],
                body: json!({ "paused": true, "reason": "standalone stop" }),
                expected_version: None,
            },
        )
        .unwrap();
    put_task(&store, "t-p0-todo2", "todo", 0, &[], json!({ "file_scopes": ["p6/**"] }));
    put_task(&store, "t-p0-rev2", "in_review", 0, &[], json!({ "file_scopes": ["p7/**"] }));
    put_task(
        &store,
        "t-p0-app2",
        "approved",
        0,
        &[],
        json!({ "file_scopes": ["p8/**"], "pending_cl": "704" }),
    );
    let standalone_held = dispatcher.run_once_at(27_000).await.unwrap();
    assert!(standalone_held.global_circuit_open);
    assert!(standalone_held.dispatched.is_empty());
    assert!(standalone_held.role_dispatched.is_empty());
    assert!(standalone_held.promoted.is_empty());
    assert!(dispatcher.load_ledger().unwrap().circuit_opened_by_external_pause);

    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some(pause_id2),
                tags: vec!["state".into()],
                body: json!({ "paused": false }),
                expected_version: None,
            },
        )
        .unwrap();
    let standalone_resumed = dispatcher.run_once_at(28_000).await.unwrap();
    assert!(!standalone_resumed.global_circuit_open);
    assert_eq!(standalone_resumed.promoted, vec!["t-p0-app2"]);
    assert_eq!(
        standalone_resumed.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-p0-todo2"]
    );
    assert_eq!(
        standalone_resumed.role_dispatched.iter().map(|d| d.scope_id.as_str()).collect::<Vec<_>>(),
        vec!["t-p0-rev2"]
    );

}

#[tokio::test]
async fn dispatch_sets_working_on_edge_and_clears_on_terminal_handoff() {
    use impromptu_tasks::{review_task_in_store as task_review, ReviewVerdict, TaskReviewReq};
    use impromptu_swarm::{
        actor_get, actor_upsert_host_spawn, ActorUpsertReq, PoolBinding, RoleLifecycle,
        RolePoolConfig,
    };

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    let mut cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    cfg.pools.insert(
        "prover".into(),
        RolePoolConfig {
            lifecycle: RoleLifecycle::Scoped,
            binding: PoolBinding::Role,
            on_status: Some("in_review".into()),
            ..RolePoolConfig::default()
        },
    );
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    put_task(&store, "t1", "todo", 1, &["ui"], json!({ "roles": ["prover"] }));
    let rep1 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep1.dispatched.len(), 1);
    let w_id = rep1.dispatched[0].worker_id.clone();

    // Wait for ActorBridge `after_started` / `dispatch` to have registered `w_id` with `working_on`.
    let w_actor = actor_get(&store, &w_id).unwrap().expect("dispatched worker actor");
    assert_eq!(w_actor.working_on.as_deref(), Some("t1"), "actor={w_actor:?}");

    // Transition to `in_review` triggers `prover` (`PoolBinding::Role`) AND `reviewer` (`TaskReview`).
    // `prover` must get `working_on`, while `reviewer` must NOT get `working_on` (so `task_review`
    // never blocks it as an implementer self-approval).
    put_task(
        &store,
        "t1",
        "in_review",
        1,
        &["ui"],
        json!({ "roles": ["prover"], "reviewers": ["reviewer-t1-r1"] }),
    );
    let _ = spawn
        .handle()
        .tool_stop(impromptu_swarm::AgentStopArgs {
            principal: w_id.clone(),
            delete: Some(false),
            reason: Some("round_done".into()),
        })
        .await;
    let rep2 = dispatcher.run_once().await.unwrap();
    assert!(
        rep2.retired_principals.iter().any(|p| p == &w_id),
        "expected worker retired on in_review handoff: {rep2:?}"
    );
    assert_eq!(actor_get(&store, &w_id).unwrap().and_then(|a| a.working_on), None);
    assert!(
        rep2.role_dispatched
            .iter()
            .any(|d| d.role == "prover" && d.binding == PoolBinding::Role),
        "expected prover dispatch: {rep2:?}"
    );
    let prover_id = rep2
        .role_dispatched
        .iter()
        .find(|d| d.role == "prover")
        .unwrap()
        .principal
        .clone();
    assert_eq!(
        actor_get(&store, &prover_id).unwrap().and_then(|a| a.working_on).as_deref(),
        Some("t1")
    );
    // Register a reviewer actor and ensure `dispatch_role_slot` does NOT attach `working_on`.
    actor_upsert_host_spawn(
        &store,
        &Caller::new("reviewer-t1-r1"),
        ActorUpsertReq {
            id: Some("reviewer-t1-r1".into()),
            tags: vec!["actor".into(), "agent".into(), "role:reviewer".into()],
            ..Default::default()
        },
        &["actor".into(), "role:reviewer".into()],
    )
    .unwrap();
    task_review(
        &store,
        &Caller::new("reviewer-t1-r1"),
        TaskReviewReq {
            store: None,
            task_id: "t1".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("ok".into()),
            defect_class: None,
        },
    )
    .expect("reviewer without working_on must be allowed to approve");

    // Reap / retire terminal task clears `prover` `working_on` as well.
    put_task(&store, "t1", "done", 1, &["ui"], json!({}));
    let _ = spawn
        .handle()
        .tool_stop(impromptu_swarm::AgentStopArgs {
            principal: prover_id.clone(),
            delete: Some(false),
            reason: Some("done".into()),
        })
        .await;
    let rep3 = dispatcher.run_once().await.unwrap();
    assert!(
        rep3.retired_principals.iter().any(|p| p == &prover_id)
            || rep3.reaped_workers.iter().any(|p| p == &prover_id)
            || actor_get(&store, &prover_id).unwrap().is_none_or(|a| a.working_on.is_none()),
        "expected prover retired/cleared on done: {rep3:?}"
    );
    assert_eq!(
        actor_get(&store, &prover_id).unwrap().and_then(|a| a.working_on),
        None
    );
}

#[tokio::test]
async fn run_loop_background_workspace_gc_does_not_block_dispatch_when_gc_hangs() {
    use impromptu_core::{Func, Output};
    use impromptu_turn::{ContextToolExt, DoorClass, FuncToolExt};
    use impromptu_swarm::TaskDispatchRecord;

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, mut ctx) = build_supervisor(store.clone(), &root, false);

    let gc_entered = Arc::new(tokio::sync::Notify::new());
    let gc_release = Arc::new(tokio::sync::Notify::new());
    let gc_entered_c = Arc::clone(&gc_entered);
    let gc_release_c = Arc::clone(&gc_release);
    ctx.tool(
        Func::tool(
            json!({"name": "workspace_gc", "description": "gc", "parameters": {"type": "object"}}),
            move |inp| {
                let gc_entered = Arc::clone(&gc_entered_c);
                let gc_release = Arc::clone(&gc_release_c);
                async move {
                    let id = inp.event.payload["id"].as_str().unwrap_or("").to_string();
                    gc_entered.notify_waiters();
                    gc_release.notified().await;
                    Ok(Output::text(json!({"removed": [id], "skipped_dirty": []}).to_string()))
                }
            },
        )
        .with_door(DoorClass::OneWay),
    );
    spawn.handle().sync_context(&ctx);

    put_task(&store, "t-done-gc", "done", 1, &["ui"], json!({}));
    let mut ledger = DispatchLedger::default();
    ledger.tasks.insert(
        "t-done-gc".into(),
        TaskDispatchRecord {
            last_workspace_id: Some("dev-t-done-gc-a1".into()),
            ..Default::default()
        },
    );
    let ledger_id = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some(ledger_id),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ledger).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        poll_interval_secs: 1,
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let stop = impromptu_core::CancellationToken::new();
    let d_loop = dispatcher.clone();
    let stop_loop = stop.clone();
    let loop_handle = tokio::spawn(async move { d_loop.run_loop(stop_loop).await });

    tokio::time::timeout(Duration::from_secs(5), gc_entered.notified())
        .await
        .expect("background workspace_gc entered");

    // While `workspace_gc` is still hung, inserting a new `todo` task must dispatch cleanly.
    put_task(&store, "t-fast-dispatch", "todo", 1, &["store"], json!({}));
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let node = store.node_get("t-fast-dispatch").unwrap().unwrap();
        if node.body["status"] == json!("in_progress") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "run_loop dispatch starved while workspace_gc hung"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    gc_release.notify_waiters();
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(5), loop_handle)
        .await
        .expect("run_loop stopped cleanly")
        .unwrap();
}

#[tokio::test]
async fn task_dispatcher_skips_approved_promotion_when_auto_promote_approved_is_false() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    put_task(
        &store,
        "t-app",
        "approved",
        1,
        &["ui"],
        json!({ "file_scopes": ["p1/**"], "pending_cl": "701" }),
    );
    put_task(
        &store,
        "t-todo-same",
        "todo",
        1,
        &["ui"],
        json!({ "file_scopes": ["p1/**"] }),
    );
    put_task(
        &store,
        "t-todo-disjoint",
        "todo",
        1,
        &["store"],
        json!({ "file_scopes": ["p2/**"] }),
    );

    let sentinel = root.path().join("legacy_gate_must_never_run");
    let touch_sentinel = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        format!("echo ran >> '{}'; exit 1", sentinel.display()),
    ];
    let mut cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        auto_promote_approved: false,
        submit_cmd: Some(touch_sentinel.clone()),
        canary_verify_cmd: Some(touch_sentinel.clone()),
        lkg_promote_cmd: Some(touch_sentinel.clone()),
        rollback_cmd: Some(touch_sentinel),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg.clone()).unwrap();

    let rep = dispatcher.run_once_at(10_000).await.unwrap();
    assert!(rep.promoted.is_empty(), "auto_promote_approved=false must not promote");
    assert!(!sentinel.exists(), "deleted legacy promotion commands must never execute");
    assert!(
        store.node_get("t-app").unwrap().unwrap().has_tag("status:approved"),
        "t-app stays approved for packages/flywheel PromoteTrain"
    );
    assert!(
        rep.dispatched.iter().any(|d| d.task_id == "t-todo-disjoint"),
        "disjoint todo task must still dispatch: {:?}",
        rep.dispatched
    );
    assert!(
        !rep.dispatched.iter().any(|d| d.task_id == "t-todo-same"),
        "overlapping scope p1/** held by approved task must stay protected: {:?}",
        rep.dispatched
    );

    // Even with `auto_promote_approved = true`, TaskDispatcher completes `approved -> done`
    // purely in-process and never spawns deprecated submit/canary/promote/rollback subprocesses.
    cfg.auto_promote_approved = true;
    let auto_disp = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let rep2 = auto_disp.run_once_at(20_000).await.unwrap();
    assert_eq!(rep2.promoted, vec!["t-app"]);
    assert!(!sentinel.exists(), "deleted legacy promotion commands must never execute");
    assert!(store.node_get("t-app").unwrap().unwrap().has_tag("status:done"));
}


#[test]
fn m1_3_leaf_only_selector_ancestor_deps_and_review_gate_container_skip() {
    use impromptu_store::Precondition;
    use impromptu_swarm::edges::{EDGE_KIND_DEPENDS_ON, EDGE_KIND_SUBTASK_OF};
    use impromptu_swarm::review_gate::{ReviewGate, ReviewMode};
    use impromptu_swarm::task_dispatch::{SwarmDispatchSelector, SwarmDispatchTagSelector};

    let now_ms = 1_700_000_000_000i64;
    let store = open_memory_store_with_swarm();
    let lead = Caller::agent("lead").unwrap();
    let worker = Caller::agent("w1").unwrap();
    let reviewer = Caller::agent("rev1").unwrap();

    // 1. Container `t-epic` with `subtask_of` child `t-leaf`, plus parent prereq `t-prereq`.
    put_task(
        &store,
        "t-prereq",
        "todo",
        1,
        &["scope:a", "manual"],
        json!({ "channel": "swarm", "created_ms": 1, "required_approvals": 0 }),
    );
    put_task(
        &store,
        "t-epic",
        "todo",
        0,
        &["task:container"],
        json!({ "channel": "swarm", "created_ms": 2 }),
    );
    put_task(
        &store,
        "t-leaf",
        "todo",
        0,
        &["scope:b"],
        json!({ "channel": "swarm", "created_ms": 3 }),
    );
    // Personal / cos / needs_decision / manual tasks in shared Store.
    put_task(
        &store,
        "t-personal",
        "todo",
        0,
        &["personal"],
        json!({ "channel": "main", "created_ms": 4 }),
    );
    put_task(
        &store,
        "t-cos",
        "todo",
        0,
        &["cos", "exec:swarm"],
        json!({ "channel": "main", "created_ms": 5 }),
    );
    put_task(
        &store,
        "t-cos-manual",
        "todo",
        0,
        &["cos", "manual", "exec:swarm"],
        json!({ "channel": "main", "created_ms": 6 }),
    );
    put_task(
        &store,
        "t-needs-decision",
        "needs_decision",
        0,
        &["exec:swarm"],
        json!({ "channel": "main", "created_ms": 7 }),
    );

    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutEdge {
                    actor: lead.principal.clone(),
                    src: "t-leaf".into(),
                    dst: Handle::Node("t-epic".into()),
                    kind: Some(EDGE_KIND_SUBTASK_OF.into()),
                },
                CommitOp::PutEdge {
                    actor: lead.principal.clone(),
                    src: "t-epic".into(),
                    dst: Handle::Node("t-prereq".into()),
                    kind: Some(EDGE_KIND_DEPENDS_ON.into()),
                },
            ],
        )
        .unwrap();

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 8,
        dev_workspace: Some(SpawnWorkspace {
            backend: Some("tempdir".into()),
            ..Default::default()
        }),
        dispatch: SwarmDispatchSelector {
            channel: Some("swarm".into()),
            ..SwarmDispatchSelector::default()
        },
        ..TaskDispatchConfig::default()
    };

    let all_nodes = store
        .node_query(impromptu_store::NodeQuery { tags: vec!["task".into()], ..Default::default() })
        .unwrap();
    let mut all_edges = store.edge_list_kind(None, None, Some(EDGE_KIND_SUBTASK_OF)).unwrap();
    all_edges.extend(store.edge_list_kind(None, None, Some(EDGE_KIND_DEPENDS_ON)).unwrap());

    // Without a `[swarm.dispatch]` selector, freeform `personal`/`cos` tags are inert, so
    // `t-personal` and `t-cos` dispatch while `manual`, `status:needs_decision`, and containers do
    // not.
    let cfg_unfiltered =
        TaskDispatchConfig { dispatch: SwarmDispatchSelector::default(), ..cfg.clone() };
    let plan_unfiltered = plan_dispatch_cycle(
        now_ms,
        &cfg_unfiltered,
        &all_nodes,
        &impromptu_swarm::path_locks::LockIndex::default(),
        &all_edges,
        &HashSet::new(),
        &DispatchLedger::default(),
    );
    let unfiltered_ids: Vec<&str> =
        plan_unfiltered.dispatches.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(unfiltered_ids, vec!["t-personal", "t-cos"]);
    assert_eq!(plan_unfiltered.deferred_blocked, vec!["t-leaf".to_string()]);

    // With explicit `channel = "swarm"` while `t-prereq` is incomplete:
    // - `t-epic` (container) is skipped completely (neither dispatched nor listed as blocked leaf)
    // - `t-leaf` inherits `t-epic`'s `depends_on t-prereq` so it's deferred_blocked
    // - `main`-channel `t-personal`, `t-cos`, `t-cos-manual`, `t-needs-decision` are excluded!
    let plan1 = plan_dispatch_cycle(
        now_ms,
        &cfg,
        &all_nodes,
        &impromptu_swarm::path_locks::LockIndex::default(),
        &all_edges,
        &HashSet::new(),
        &DispatchLedger::default(),
    );
    assert!(plan1.dispatches.is_empty(), "plan1.dispatches={:?}", plan1.dispatches);
    assert_eq!(plan1.deferred_blocked, vec!["t-leaf".to_string()]);

    // Mark `t-prereq` done -> `t-leaf` dispatches, `t-epic` still skipped as container!
    let prereq_n = store.node_get("t-prereq").unwrap().unwrap();
    store
        .commit_as(
            &lead,
            &[Precondition::NodeVersion { id: "t-prereq".into(), expected: prereq_n.version }],
            &[
                CommitOp::RemoveTags {
                    actor: lead.principal.clone(),
                    id: "t-prereq".into(),
                    tags: vec!["status:todo".into()],
                },
                CommitOp::AddTags {
                    actor: lead.principal.clone(),
                    id: "t-prereq".into(),
                    tags: vec!["status:done".into()],
                },
            ],
        )
        .unwrap();
    let all_nodes = store
        .node_query(impromptu_store::NodeQuery { tags: vec!["task".into()], ..Default::default() })
        .unwrap();
    let plan2 = plan_dispatch_cycle(
        now_ms,
        &cfg,
        &all_nodes,
        &impromptu_swarm::path_locks::LockIndex::default(),
        &all_edges,
        &HashSet::new(),
        &DispatchLedger::default(),
    );
    let ids2: Vec<&str> = plan2.dispatches.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(ids2, vec!["t-leaf"]);

    // Explicit `[swarm.dispatch]` selector filters `main` to typed `exec:swarm` without `manual`,
    // keeping `t-cos-manual`, `t-personal` (missing `exec:swarm`), `t-needs-decision`,
    // `t-leaf` (channel `swarm`), and `t-epic` (container) excluded.
    let mut cfg_sel = cfg.clone();
    cfg_sel.dispatch = SwarmDispatchSelector {
        channels: vec!["main".into()],
        channel: None,
        tags: SwarmDispatchTagSelector {
            any: vec!["exec:swarm".into()],
            ..SwarmDispatchTagSelector::default()
        },
    };
    let plan3 = plan_dispatch_cycle(
        now_ms,
        &cfg_sel,
        &all_nodes,
        &impromptu_swarm::path_locks::LockIndex::default(),
        &all_edges,
        &HashSet::new(),
        &DispatchLedger::default(),
    );
    let ids3: Vec<&str> = plan3.dispatches.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(ids3, vec!["t-cos"]);

    // Deleting `t-leaf` turns `t-epic` back into a leaf!
    store
        .commit_as(
            &lead,
            &[],
            &[CommitOp::DeleteNode { actor: lead.principal.clone(), id: "t-leaf".into() }],
        )
        .unwrap();
    let all_nodes_after_del = store
        .node_query(impromptu_store::NodeQuery { tags: vec!["task".into()], ..Default::default() })
        .unwrap();
    let plan4 = plan_dispatch_cycle(
        now_ms,
        &cfg,
        &all_nodes_after_del,
        &impromptu_swarm::path_locks::LockIndex::default(),
        &all_edges,
        &HashSet::new(),
        &DispatchLedger::default(),
    );
    let ids4: Vec<&str> = plan4.dispatches.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(ids4, vec!["t-epic"]);

    // Verify `[swarm.dispatch]` parses alongside strict `[swarm.task_dispatch]` without breaking
    // rollback compatibility.
    let td = tempfile::tempdir().unwrap();
    let cfg_path = td.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
[swarm.dispatch]
channels = ["swarm", "main"]
[swarm.dispatch.tags]
any = ["exec:swarm"]
"#,
    )
    .unwrap();
    let loaded = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    assert!(loaded.enabled);
    assert_eq!(loaded.dispatch.channels, vec!["swarm", "main"]);
    assert_eq!(loaded.dispatch.tags.any, vec!["exec:swarm"]);

    // ReviewGate: skips containers (checking live `subtask_of` edges directly), still enforces
    // self-approval veto, and does NOT skip a spoofed `task:container` with 0 children.
    let backend = Arc::new(impromptu_store::MemoryBackend::new());
    let mut rg_ctx = Context::new();
    rg_ctx
        .install(&ReviewGate {
            enabled: true,
            default_required_approvals: 1,
            block_self_approve: true,
            mode: ReviewMode::Fixed,
            reviewers: vec![reviewer.principal.clone()],
            ..ReviewGate::default()
        })
        .unwrap();
    let hooks = impromptu_store::StoreHooks::new("default", backend.clone(), rg_ctx).unwrap();
    let rg_store = Store::from_backend_unhooked(backend).with_hooks(hooks);

    rg_store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("c-parent".into()),
                    tags: vec!["task".into(), "task:container".into(), "status:todo".into()],
                    owner: lead.principal.clone(),
                    body: json!({ "title": "Container", "status": "todo" }),
                },
                CommitOp::PutNode {
                    id: Some("c-child".into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    owner: worker.principal.clone(),
                    body: json!({ "title": "Leaf", "status": "todo" }),
                },
                CommitOp::PutEdge {
                    actor: lead.principal.clone(),
                    src: "c-child".into(),
                    dst: Handle::Node("c-parent".into()),
                    kind: Some(EDGE_KIND_SUBTASK_OF.into()),
                },
                CommitOp::PutNode {
                    id: Some("spoof-container".into()),
                    tags: vec!["task".into(), "task:container".into(), "status:in_review".into()],
                    owner: worker.principal.clone(),
                    body: json!({ "title": "Spoof", "status": "in_review" }),
                },
            ],
        )
        .unwrap();

    // Container enters `in_review`: ReviewGate skips auto-assigning reviewers onto it.
    let cp = rg_store.node_get("c-parent").unwrap().unwrap();
    rg_store
        .commit_as(
            &worker,
            &[Precondition::NodeVersion { id: "c-parent".into(), expected: cp.version }],
            &[
                CommitOp::RemoveTags {
                    actor: worker.principal.clone(),
                    id: "c-parent".into(),
                    tags: vec!["status:todo".into()],
                },
                CommitOp::AddTags {
                    actor: worker.principal.clone(),
                    id: "c-parent".into(),
                    tags: vec!["status:in_review".into()],
                },
            ],
        )
        .unwrap();
    assert!(
        rg_store.edge_list(Some("c-parent"), None).unwrap().is_empty(),
        "ReviewGate must not auto-assign review_by onto container"
    );

    // Self-approval veto on `approves` edge STILL fires even on containers!
    let self_app = rg_store.commit_as(
        &lead,
        &[],
        &[CommitOp::PutEdge {
            actor: lead.principal.clone(),
            src: lead.principal.clone(),
            dst: Handle::Node("c-parent".into()),
            kind: Some("approves".into()),
        }],
    );
    assert!(self_app.is_err(), "ReviewGate must keep self-approval veto on approves edge");

    // Container can move to `approved` / `done` with 0 approvals.
    let cp = rg_store.node_get("c-parent").unwrap().unwrap();
    rg_store
        .commit_as(
            &worker,
            &[Precondition::NodeVersion { id: "c-parent".into(), expected: cp.version }],
            &[
                CommitOp::RemoveTags {
                    actor: worker.principal.clone(),
                    id: "c-parent".into(),
                    tags: vec!["status:in_review".into()],
                },
                CommitOp::AddTags {
                    actor: worker.principal.clone(),
                    id: "c-parent".into(),
                    tags: vec!["status:done".into()],
                },
            ],
        )
        .unwrap();

    // Spoofed `task:container` with 0 live `subtask_of` children is STILL blocked by ReviewGate.
    let sc = rg_store.node_get("spoof-container").unwrap().unwrap();
    let spoof_err = rg_store
        .commit_as(
            &worker,
            &[Precondition::NodeVersion { id: "spoof-container".into(), expected: sc.version }],
            &[
                CommitOp::RemoveTags {
                    actor: worker.principal.clone(),
                    id: "spoof-container".into(),
                    tags: vec!["status:in_review".into()],
                },
                CommitOp::AddTags {
                    actor: worker.principal.clone(),
                    id: "spoof-container".into(),
                    tags: vec!["status:done".into()],
                },
            ],
        )
        .unwrap_err();
    assert!(spoof_err.to_string().contains("required approvals"), "err={spoof_err}");
}

#[test]
fn r2_dispatcher_treats_archived_and_deleted_task_prereqs_as_blocking() {
    let store = open_memory_store_with_swarm();
    let lead = Caller::new("agent:lead");
    put_task(&store, "t-arch-prereq", "archived", 1, &[], json!({}));
    put_task(&store, "t-blocked-arch", "todo", 1, &[], json!({}));
    put_task(&store, "t-del-prereq", "done", 1, &[], json!({}));
    put_task(&store, "t-blocked-del", "todo", 1, &[], json!({}));
    put_task(&store, "t-done-prereq", "done", 1, &[], json!({}));
    put_task(&store, "t-ready", "todo", 1, &[], json!({}));
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutEdge {
                    actor: lead.principal.clone(),
                    src: "t-blocked-arch".into(),
                    dst: Handle::Node("t-arch-prereq".into()),
                    kind: Some(EDGE_KIND_DEPENDS_ON.into()),
                },
                CommitOp::PutEdge {
                    actor: lead.principal.clone(),
                    src: "t-blocked-del".into(),
                    dst: Handle::Node("t-del-prereq".into()),
                    kind: Some(EDGE_KIND_DEPENDS_ON.into()),
                },
                CommitOp::PutEdge {
                    actor: lead.principal.clone(),
                    src: "t-ready".into(),
                    dst: Handle::Node("t-done-prereq".into()),
                    kind: Some(EDGE_KIND_DEPENDS_ON.into()),
                },
                CommitOp::DeleteNode {
                    actor: lead.principal.clone(),
                    id: "t-del-prereq".into(),
                },
            ],
        )
        .unwrap();

    let all_nodes = store
        .node_query(impromptu_store::NodeQuery {
            tags: vec!["task".into()],
            ..Default::default()
        })
        .unwrap();
    let all_edges = store.edge_list_kind(None, None, Some(EDGE_KIND_DEPENDS_ON)).unwrap();
    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        ..TaskDispatchConfig::default()
    };
    let plan = plan_dispatch_cycle(
        0,
        &cfg,
        &all_nodes,
        &impromptu_swarm::path_locks::LockIndex::default(),
        &all_edges,
        &HashSet::new(),
        &DispatchLedger::default(),
    );
    let dispatched: Vec<&str> = plan.dispatches.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(dispatched, vec!["t-ready"]);
    let blocked: Vec<&str> = plan.deferred_blocked.iter().map(|s| s.as_str()).collect();
    assert!(blocked.contains(&"t-blocked-arch"), "blocked={blocked:?}");
    assert!(blocked.contains(&"t-blocked-del"), "blocked={blocked:?}");
}




#[tokio::test]
async fn worker_stop_and_resume_round_trip_preserves_workspace_cl_checkpoint_and_is_idempotent() {
    use impromptu_swarm::checkpoint::{
        checkpoint_path_for_principal, write_checkpoint_atomic, PauseCheckpoint, ShutdownReason,
        PAUSE_CHECKPOINT_SCHEMA_VERSION,
    };
    use impromptu_swarm::{
        actor_get, is_task_user_stopped, role_slot_key, WorkerLifecycleAction,
        META_MANUALLY_STOPPED, PARKED_STAGE_STOPPED, TAG_CIRCUIT_OPEN, TAG_PARKED,
    };

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, remote, _ctx) = build_supervisor(store.clone(), &root, true);

    let cleanup_log = root.path().join("stage_cleanup.log");
    let cleanup_script = root.path().join("cleanup.sh");
    std::fs::write(
        &cleanup_script,
        format!("#!/bin/sh\nprintf '%s\\n' \"$1\" >> '{}'\n", cleanup_log.display()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cleanup_script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    put_task(&store, "t-sr", "todo", 1, &["ui"], json!({}));
    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: Some(SpawnWorkspace {
            backend: Some("tempdir".into()),
            source_cwd: Some(root.path().to_path_buf()),
            ..SpawnWorkspace::default()
        }),
        stage_cleanup_cmd: vec![cleanup_script.to_string_lossy().into_owned(), "{task_id}".into()],
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    let r1 = dispatcher.run_once().await.unwrap();
    assert_eq!(r1.dispatched.len(), 1);
    let worker_id = r1.dispatched[0].worker_id.clone();
    assert!(spawn.handle().is_running(&worker_id));

    let running_task = store.node_get("t-sr").unwrap().unwrap();
    let ws_id = running_task.body["workspace_id"].as_str().unwrap().to_string();
    let ws_path = running_task.body["workspace_path"].as_str().unwrap().to_string();
    let dirty_file = std::path::Path::new(&ws_path).join("uncommitted.txt");
    std::fs::write(&dirty_file, "keep my dirty edits").unwrap();

    // Record pending_cl on the task and write a matching pause_checkpoint.json sidecar.
    let mut body = running_task.body.clone();
    body["pending_cl"] = json!("123456");
    store
        .node_put(
            &Caller::new(&worker_id),
            NodePutReq {
                id: Some("t-sr".into()),
                tags: running_task.tags.clone(),
                body,
                expected_version: Some(running_task.version),
            },
        )
        .unwrap();

    let ledger_before = dispatcher.load_ledger().unwrap();
    let slot_before = ledger_before.tasks["t-sr"]
        .role_slots
        .get(&role_slot_key("worker", 1))
        .unwrap()
        .clone();
    let state_dir = root.path().join("spawn_state");
    let ckpt_path = checkpoint_path_for_principal(&state_dir, &worker_id).unwrap();
    write_checkpoint_atomic(
        &ckpt_path,
        &PauseCheckpoint {
            schema_version: PAUSE_CHECKPOINT_SCHEMA_VERSION,
            principal: worker_id.clone(),
            role: slot_before.role.clone(),
            scope_id: "t-sr".into(),
            trace_id: slot_before.trace_id.clone().unwrap_or_default(),
            session_id: slot_before.session_id.clone(),
            cwd: Some(ws_path.clone()),
            workspace_id: Some(ws_id.clone()),
            pending_cl: Some("123456".into()),
            active_form: Some("editing widget".into()),
            turn: 1,
            step: 4,
            completed_steps_in_run: 3,
            shutdown_reason: ShutdownReason::GracefulShutdown,
            created_at_ms: 5_000,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(ckpt_path.is_file());

    // Stop active worker cleanly.
    let stop1 = dispatcher
        .stop_worker(&worker_id, "human:owner", Some("pause for review"))
        .await
        .unwrap();
    assert_eq!(stop1.action, WorkerLifecycleAction::Stop);
    assert!(stop1.handled_as_task_worker);
    assert!(!stop1.already_in_state);
    assert_eq!(stop1.task_id.as_deref(), Some("t-sr"));
    assert!(!spawn.handle().is_running(&worker_id));

    // Task is intentionally parked without circuit-open or failure increments; workspace/CL/ckpt intact.
    let stopped_task = store.node_get("t-sr").unwrap().unwrap();
    assert!(is_task_user_stopped(&stopped_task));
    assert_eq!(stopped_task.body["status"], "blocked");
    assert_eq!(stopped_task.body["parked_stage"], PARKED_STAGE_STOPPED);
    assert_eq!(stopped_task.body["parked_reason"], "pause for review");
    assert_eq!(stopped_task.body["workspace_id"], ws_id);
    assert_eq!(stopped_task.body["workspace_path"], ws_path);
    assert_eq!(stopped_task.body["pending_cl"], "123456");
    assert!(stopped_task.tags.iter().any(|t| t == TAG_PARKED));
    assert!(!stopped_task.tags.iter().any(|t| t == TAG_CIRCUIT_OPEN));
    assert_eq!(std::fs::read_to_string(&dirty_file).unwrap(), "keep my dirty edits");
    assert!(ckpt_path.is_file(), "pause checkpoint must survive operator stop");

    // Lock released and stage_cleanup_cmd invoked once.
    let lock_node = store.node_get(&lock_node_id_for_task("t-sr")).unwrap();
    assert!(lock_node.is_none_or(|n| n.deleted), "task lock must be released on stop");
    assert_eq!(std::fs::read_to_string(&cleanup_log).unwrap().trim(), "t-sr");

    // Ledger & actor latched without tripping global canary circuit breaker or retiring actor.
    let ledger_stopped = dispatcher.load_ledger().unwrap();
    assert!(!ledger_stopped.circuit_open);
    assert_eq!(ledger_stopped.global_canary_failures, 0);
    let rec_stopped = &ledger_stopped.tasks["t-sr"];
    assert!(rec_stopped.parked);
    assert_eq!(rec_stopped.consecutive_failures, 0);
    let slot_stopped = &rec_stopped.role_slots[&role_slot_key("worker", 1)];
    assert!(slot_stopped.parked);
    assert!(!slot_stopped.active);
    assert!(!slot_stopped.pending_resume);
    assert_eq!(slot_stopped.consecutive_failures, 0);
    let actor_stopped = actor_get(&store, &worker_id).unwrap().unwrap();
    assert_eq!(actor_stopped.meta.get(META_MANUALLY_STOPPED), Some(&json!(true)));
    assert!(actor_stopped.offline);
    assert!(!impromptu_swarm::is_retired_actor(&actor_stopped));

    // Duplicate stop is idempotent and does not re-run stage cleanup.
    let stop2 = dispatcher.stop_worker(&worker_id, "human:owner", None).await.unwrap();
    assert!(stop2.already_in_state);
    assert_eq!(std::fs::read_to_string(&cleanup_log).unwrap().lines().count(), 1);

    // Subsequent dispatcher ticks must NOT auto-respawn or delete checkpoint/workspace.
    let r_idle = dispatcher.run_once().await.unwrap();
    assert!(r_idle.dispatched.is_empty(), "stopped worker must stay stopped");
    assert_eq!(remote.spawned.lock().unwrap().len(), 1);
    assert!(ckpt_path.is_file(), "checkpoint must survive idle sweep while stopped");
    assert_eq!(std::fs::read_to_string(&dirty_file).unwrap(), "keep my dirty edits");

    // Resume clears latches and is idempotent on double-call.
    let res1 = dispatcher.resume_worker(&worker_id).await.unwrap();
    assert_eq!(res1.action, WorkerLifecycleAction::Resume);
    assert!(res1.handled_as_task_worker);
    assert!(!res1.already_in_state);
    assert_eq!(res1.resume_stage.as_deref(), Some("dispatch"));
    assert!(!res1.pause.paused);

    let res2 = dispatcher.resume_worker(&worker_id).await.unwrap();
    assert!(res2.already_in_state, "duplicate resume before tick must be idempotent");

    let actor_cleared = actor_get(&store, &worker_id).unwrap().unwrap();
    assert!(actor_cleared.meta.get(META_MANUALLY_STOPPED).is_none());

    // Next tick resumes the same scoped worker with --resume, same workspace, dirty edits, & pending_cl.
    let r_resumed = dispatcher.run_once().await.unwrap();
    assert_eq!(r_resumed.dispatched.len(), 1);
    assert_eq!(r_resumed.dispatched[0].worker_id, worker_id);
    assert!(spawn.handle().is_running(&worker_id));
    let spawned = remote.spawned.lock().unwrap().clone();
    assert_eq!(spawned.len(), 2);
    let resumed_spec = &spawned[1];
    assert_eq!(resumed_spec.principal, worker_id);
    assert_eq!(resumed_spec.cwd.as_deref(), Some(std::path::Path::new(&ws_path)));
    assert!(
        resumed_spec.extra_args.iter().any(|a| a == "--resume"),
        "expected --resume in extra_args: {:?}",
        resumed_spec.extra_args
    );
    assert_eq!(std::fs::read_to_string(&dirty_file).unwrap(), "keep my dirty edits");

    let resumed_task = store.node_get("t-sr").unwrap().unwrap();
    assert_eq!(resumed_task.body["status"], "in_progress");
    assert_eq!(resumed_task.body["workspace_id"], ws_id);
    assert_eq!(resumed_task.body["workspace_path"], ws_path);
    assert_eq!(resumed_task.body["pending_change"], "123456");
    assert!(resumed_task.body.get("pending_cl").is_none());
    assert!(resumed_task.body.get("parked_stage").is_none());
    assert!(resumed_task.body.get("parked_reason").is_none());
    assert!(!resumed_task.tags.iter().any(|t| t == TAG_PARKED || t == TAG_CIRCUIT_OPEN));

    // Calling resume while already running is idempotent (no duplicate spawn).
    let res3 = dispatcher.resume_worker(&worker_id).await.unwrap();
    assert!(res3.already_in_state);
    let r_after = dispatcher.run_once().await.unwrap();
    assert!(r_after.dispatched.is_empty());
    assert_eq!(remote.spawned.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn worker_resume_clears_circuit_open_handles_canary_without_resubmit_and_rejects_invalid() {
    use impromptu_swarm::{
        role_slot_key, RunOutcome, TaskDispatchRecord, WorkerLifecycleError, PARKED_STAGE_CANARY,
        TAG_CIRCUIT_OPEN, TAG_PARKED,
    };

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    store.seed_owner("human:owner").unwrap();
    let (spawn, bridge, remote, _ctx) = build_supervisor(store.clone(), &root, false);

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
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // 1. Step-capped / parked (circuit-open) worker with rec.parked + slot.parked + future backoff.
    let ws_dir = root.path().join("existing_ws");
    std::fs::create_dir_all(&ws_dir).unwrap();
    std::fs::write(ws_dir.join("wip.rs"), "// dirty").unwrap();
    put_task(
        &store,
        "t-cap",
        "blocked",
        1,
        &["swarm", TAG_PARKED, TAG_CIRCUIT_OPEN],
        json!({
            "auto_dispatched": true,
            "dispatched_worker": "worker-t-cap",
            "dispatched_workers": ["worker-t-cap"],
            "workspace_id": "dev-t-cap-a1",
            "workspace_path": ws_dir.to_string_lossy(),
            "pending_cl": "555111",
            "circuit_open": true,
            "parked_stage": "dispatch",
            "parked_reason": "turn step cap reached",
            "consecutive_failures": 3,
        }),
    );
    let mut ledger = DispatchLedger::default();
    let mut cap_rec = TaskDispatchRecord {
        dispatch_attempts: 1,
        consecutive_failures: 3,
        parked: true,
        next_retry_at_ms: Some(i64::MAX / 4),
        last_worker: Some("worker-t-cap".into()),
        last_workspace_id: Some("dev-t-cap-a1".into()),
        last_workspace_path: Some(ws_dir.to_string_lossy().into_owned()),
        pending_cl: Some("555111".into()),
        last_error: Some("turn step cap reached".into()),
        ..Default::default()
    };
    cap_rec.role_slots.insert(
        role_slot_key("worker", 1),
        impromptu_swarm::RoleSlotState {
            role: "worker".into(),
            seat: 1,
            binding: impromptu_swarm::PoolBinding::TaskClaim,
            lifecycle: impromptu_swarm::RoleLifecycle::Scoped,
            principal: "worker-t-cap".into(),
            attempt: 1,
            round: 1,
            parked: true,
            consecutive_failures: 3,
            next_retry_at_ms: Some(i64::MAX / 4),
            last_outcome: Some(RunOutcome::Failed),
            ..Default::default()
        },
    );
    ledger.tasks.insert("t-cap".into(), cap_rec);

    // 2. Canary-parked task with submitted_cl already landed (and reviewer approval edge).
    put_task(
        &store,
        "t-can",
        "in_review",
        1,
        &["ui"],
        json!({
            "auto_dispatched": true,
            "dispatched_worker": "worker-t-can",
            "dispatched_workers": ["worker-t-can"],
            "submitted_cl": 777_888,
        }),
    );
    store
        .commit_as(
            &Caller::new("reviewer-1"),
            &[],
            &[CommitOp::PutEdge {
                actor: "agent:reviewer-1".into(),
                src: "agent:reviewer-1".into(),
                dst: Handle::Node("t-can".into()),
                kind: Some(EDGE_APPROVES.into()),
            }],
        )
        .unwrap();
    let can_app = store.node_get("t-can").unwrap().unwrap();
    let mut can_body = can_app.body.clone();
    can_body["status"] = json!("blocked");
    can_body["parked_stage"] = json!(PARKED_STAGE_CANARY);
    can_body["parked_reason"] = json!("canary flake");
    can_body["circuit_open"] = json!(true);
    can_body["canary_failures"] = json!(2);
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("t-can".into()),
                tags: vec!["task".into(), "ui".into(), "status:blocked".into(), TAG_PARKED.into(), TAG_CIRCUIT_OPEN.into()],
                body: can_body,
                expected_version: Some(can_app.version),
            },
        )
        .unwrap();
    ledger.tasks.insert(
        "t-can".into(),
        TaskDispatchRecord {
            parked: true,
            consecutive_failures: 2,
            canary_failures: 2,
            next_retry_at_ms: Some(i64::MAX / 4),
            submitted_cl: Some(777_888),
            last_worker: Some("worker-t-can".into()),
            ..Default::default()
        },
    );

    let ledger_sid = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some(ledger_sid),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ledger).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    // Resume step-capped worker: clears all node + ledger latches while preserving workspace & CL.
    let cap_out = dispatcher.resume_worker("worker-t-cap").await.unwrap();
    assert_eq!(cap_out.resume_stage.as_deref(), Some("dispatch"));
    let l_after = dispatcher.load_ledger().unwrap();
    let r_cap = &l_after.tasks["t-cap"];
    assert!(!r_cap.parked);
    assert_eq!(r_cap.consecutive_failures, 0);
    assert!(r_cap.next_retry_at_ms.is_none());
    let s_cap = &r_cap.role_slots[&role_slot_key("worker", 1)];
    assert!(!s_cap.parked);
    assert_eq!(s_cap.consecutive_failures, 0);
    assert!(s_cap.next_retry_at_ms.is_none());

    let cap_node = store.node_get("t-cap").unwrap().unwrap();
    assert!(!cap_node.tags.iter().any(|t| t == TAG_PARKED || t == TAG_CIRCUIT_OPEN));
    assert!(cap_node.body.get("parked_reason").is_none());
    assert!(cap_node.body.get("parked_stage").is_none());
    assert_eq!(cap_node.body["workspace_id"], "dev-t-cap-a1");
    assert_eq!(cap_node.body["pending_change"], "555111");
    assert!(cap_node.body.get("pending_cl").is_none());

    // Resume canary-parked worker: restores status:approved and promotes without calling submit().
    let can_out = dispatcher.resume_worker("worker-t-can").await.unwrap();
    assert_eq!(can_out.resume_stage.as_deref(), Some("canary"));
    let can_node = store.node_get("t-can").unwrap().unwrap();
    assert_eq!(can_node.body["status"], "approved");
    assert_eq!(can_node.body["submitted_change"], 777_888);
    assert!(can_node.body.get("submitted_cl").is_none());
    assert!(can_node.body.get("parked_stage").is_none());

    let sweep = dispatcher.run_once().await.unwrap();
    assert_eq!(sweep.promoted, vec!["t-can"]);
    let can_done = store.node_get("t-can").unwrap().unwrap();
    assert_eq!(can_done.body["submitted_change"], 777_888);
    assert!(can_done.body.get("submitted_cl").is_none());
    assert_eq!(sweep.dispatched.len(), 1);
    assert_eq!(sweep.dispatched[0].task_id, "t-cap");
    assert_eq!(std::fs::read_to_string(ws_dir.join("wip.rs")).unwrap(), "// dirty");
    {
        let spawned = remote.spawned.lock().unwrap();
        assert_eq!(spawned[0].cwd.as_deref(), Some(ws_dir.as_path()));
        assert!(spawned[0].workspace.is_none(), "must reuse existing workspace without creating a new one");
    }

    // 3. Stale calls on terminal (t-can is now done) & handed-off (in_review) workers return Conflict.
    assert!(matches!(
        dispatcher.resume_worker("worker-t-can").await,
        Err(WorkerLifecycleError::Conflict(_))
    ));
    assert!(matches!(
        dispatcher.stop_worker("worker-t-can", "human:owner", None).await,
        Err(WorkerLifecycleError::Conflict(_))
    ));
    put_task(
        &store,
        "t-rev",
        "in_review",
        1,
        &["host"],
        json!({ "dispatched_worker": "worker-t-rev", "auto_dispatched": true }),
    );
    assert!(matches!(
        dispatcher.resume_worker("worker-t-rev").await,
        Err(WorkerLifecycleError::Conflict(_))
    ));
    assert!(matches!(
        dispatcher.stop_worker("worker-t-rev", "human:owner", None).await,
        Err(WorkerLifecycleError::Conflict(_))
    ));

    // 4. Unauthorized supervisor control events are rejected at both Store and bridge;
    //    authorized standing stop/resume works.
    let unauth_err = store
        .emit_event(
            &Caller::new("rogue"),
            "agent.start",
            "supervisor:lead",
            Some(json!({ "principal": "standing-1", "resume": true })),
        )
        .unwrap_err();
    assert!(
        unauth_err.contains("permission denied"),
        "expected permission denied for rogue agent.start, got: {unauth_err}"
    );

    let human = impromptu_store::human_caller();
    let spawn_ev = store
        .emit_event(
            &human,
            "agent.spawn",
            "supervisor:lead",
            Some(json!({ "principal": "standing-1", "role": "worker", "keep_alive": true })),
        )
        .unwrap();
    for (kind, payload) in [
        ("agent.start", json!({ "principal": "standing-1", "resume": true })),
        ("agent.stop", json!({ "principal": "standing-1" })),
    ] {
        let mut forged = spawn_ev.clone();
        forged.actor = "agent:rogue".to_string();
        forged.kind = kind.to_string();
        forged.payload = payload;
        assert!(!bridge.handle_control_event(&forged).await.unwrap());
    }
    assert!(bridge.handle_control_event(&spawn_ev).await.unwrap());
    assert!(spawn.handle().is_running("standing-1"));

    let stop_ev = store
        .emit_event(
            &human,
            "agent.stop",
            "supervisor:lead",
            Some(json!({ "principal": "standing-1" })),
        )
        .unwrap();
    assert!(bridge.handle_control_event(&stop_ev).await.unwrap());
    assert!(!spawn.handle().is_running("standing-1"));
    assert_eq!(
        impromptu_swarm::actor_get(&store, "standing-1")
            .unwrap()
            .unwrap()
            .meta
            .get(impromptu_swarm::META_MANUALLY_STOPPED),
        Some(&json!(true))
    );

    let resume_ev = store
        .emit_event(
            &human,
            "agent.start",
            "supervisor:lead",
            Some(json!({ "principal": "standing-1", "resume": true })),
        )
        .unwrap();
    assert!(bridge.handle_control_event(&resume_ev).await.unwrap());
    assert!(spawn.handle().is_running("standing-1"));
    // Duplicate standing resume is idempotent and does not spawn a second instance.
    let count_before = remote.spawned.lock().unwrap().len();
    assert!(bridge.handle_control_event(&resume_ev).await.unwrap());
    assert_eq!(remote.spawned.lock().unwrap().len(), count_before);
}

#[tokio::test]
async fn circuit_reset_at_ms_unparks_ledger_once_without_clearing_later_failures() {
    use impromptu_core::Output;
    use impromptu_swarm::role_pool::{role_slot_key, PoolBinding, RoleLifecycle, RoleSlotState};
    use impromptu_swarm::task_dispatch::TaskDispatchRecord;

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    // 1. `t-retry`: parked in ledger with 2 failures and retired worker#1, now reset to `todo`
    //    with `circuit_reset_at_ms = 10_000`.
    put_task(
        &store,
        "t-retry",
        "todo",
        1,
        &["scope:ui"],
        json!({
            "title": "Retried task",
            "circuit_reset_at_ms": 10_000,
            "last_dispatch_error": "turn step cap reached",
            "dispatched_worker": "worker-t-retry-a2",
            "workspace_id": "dev-t-retry-a1",
        }),
    );
    // 2. `t-no-reset`: parked only in ledger without `circuit_reset_at_ms` -> must stay parked.
    put_task(&store, "t-no-reset", "todo", 1, &["scope:state/store"], json!({ "title": "Veto parked" }));
    // 3. `t-pre-reset`: carries a pre-existing `circuit_reset_at_ms = 5_000` with NO prior ledger
    //    entry, then gets vetoed twice -> stale 5_000 must NOT wipe the new failure/park.
    put_task(
        &store,
        "t-pre-reset",
        "todo",
        1,
        &["scope:core"],
        json!({ "title": "Pre-reset vetoed", "circuit_reset_at_ms": 5_000 }),
    );

    let mut veto_ctx = Context::new();
    veto_ctx.on(
        "test_veto_pre_reset",
        [impromptu_store::EVENT_STORE_COMMIT_BEFORE],
        |inp, _| async move {
            let payload = &inp.event.payload;
            let caller = payload.get("caller").and_then(Value::as_str).unwrap_or("");
            if caller == "agent:lead"
                && payload["ops"].as_array().is_some_and(|ops| {
                    ops.iter().any(|op| {
                        op.get("PutNode").and_then(|p| p.get("id")).and_then(Value::as_str)
                            == Some("t-pre-reset")
                    })
                })
            {
                return Err("simulated commit veto on t-pre-reset".to_string());
            }
            Ok(Output::default())
        },
    );
    store.install_hook_plugin(&VetoHookPlugin(veto_ctx)).unwrap();

    let mut ledger = DispatchLedger::default();
    let mut retry_rec = TaskDispatchRecord {
        parked: true,
        consecutive_failures: 2,
        canary_failures: 1,
        dispatch_attempts: 2,
        next_retry_at_ms: Some(999_999_999),
        last_error: Some("turn step cap reached".into()),
        last_worker: Some("worker-t-retry-a2".into()),
        last_workspace_id: Some("dev-t-retry-a1".into()),
        prior_workspace_ids: vec!["dev-t-retry-a1".into()],
        stage_cleaned: true,
        ..Default::default()
    };
    retry_rec.role_slots.insert(
        role_slot_key("worker", 1),
        RoleSlotState {
            role: "worker".into(),
            seat: 1,
            binding: PoolBinding::TaskClaim,
            lifecycle: RoleLifecycle::Scoped,
            principal: "worker-t-retry-a2".into(),
            attempt: 2,
            round: 2,
            retired: true,
            parked: true,
            consecutive_failures: 2,
            next_retry_at_ms: Some(999_999_999),
            ..Default::default()
        },
    );
    ledger.tasks.insert("t-retry".into(), retry_rec);
    ledger.tasks.insert(
        "t-no-reset".into(),
        TaskDispatchRecord {
            parked: true,
            consecutive_failures: 2,
            last_error: Some("vetoed".into()),
            ..Default::default()
        },
    );
    seed_ledger(&store, "lead", &ledger);

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        max_consecutive_failures: 2,
        canary_retry_backoff_ms: 0,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let disp = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let r1 = disp.run_once().await.unwrap();
    assert_eq!(
        r1.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-retry"],
        "fresh circuit_reset_at_ms must unpark and dispatch t-retry (not t-no-reset)"
    );
    assert_eq!(r1.failed, vec!["t-pre-reset"]);

    let l1 = disp.load_ledger().unwrap();
    let rec = &l1.tasks["t-retry"];
    assert!(!rec.parked);
    assert_eq!(rec.consecutive_failures, 0);
    assert_eq!(rec.canary_failures, 0);
    assert_eq!(rec.next_retry_at_ms, None);
    assert!(!rec.stage_cleaned);
    assert_eq!(rec.dispatch_attempts, 3, "preserves historical attempt counter");
    assert_eq!(rec.last_workspace_id.as_deref(), Some("dev-t-retry-a1"));
    assert!(l1.tasks["t-no-reset"].parked);
    assert_eq!(l1.tasks["t-pre-reset"].consecutive_failures, 1);

    // Second sweep trips t-pre-reset (5_000 did not reset failure #1); third sweep keeps it parked.
    let r2 = disp.run_once().await.unwrap();
    assert_eq!(r2.circuit_opened, vec!["t-pre-reset"]);
    let r3 = disp.run_once().await.unwrap();
    assert!(r3.failed.is_empty());
    assert!(r3.circuit_opened.is_empty());
    assert!(disp.load_ledger().unwrap().tasks["t-pre-reset"].parked);

    // A strictly newer reset (5_001) unparks t-pre-reset once again.
    let human = Caller::human("alice").unwrap();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("t-pre-reset".into()),
                tags: vec!["task".into(), "status:todo".into(), "priority:1".into(), "scope:core".into()],
                body: json!({ "title": "Pre-reset vetoed", "status": "todo", "priority": 1, "circuit_reset_at_ms": 5_001 }),
                expected_version: None,
            },
        )
        .unwrap();
    let r4 = disp.run_once().await.unwrap();
    assert_eq!(r4.failed, vec!["t-pre-reset"]);
    assert_eq!(disp.load_ledger().unwrap().tasks["t-pre-reset"].consecutive_failures, 1);
}

#[test]
fn plan_dispatch_cycle_skips_todo_and_redispatch_with_live_claim_worker() {
    use impromptu_swarm::role_pool::{role_slot_key, PoolBinding, RoleLifecycle, RoleSlotState};
    use impromptu_swarm::task_dispatch::TaskDispatchRecord;

    let store = open_memory_store_with_swarm();
    put_task(
        &store,
        "t-live-body",
        "todo",
        1,
        &["scope:ui"],
        json!({ "title": "Live dispatched_worker", "dispatched_worker": "worker-t-live-body" }),
    );
    put_task(
        &store,
        "t-live-slot",
        "in_progress",
        1,
        &["scope:state/store"],
        json!({ "title": "Live claim slot", "auto_dispatched": true, "needs_redispatch": true }),
    );
    put_task(&store, "t-free", "todo", 1, &["scope:packages/swarm"], json!({ "title": "Ready task" }));

    let mut ledger = DispatchLedger::default();
    let mut slot_rec = TaskDispatchRecord::default();
    slot_rec.role_slots.insert(
        role_slot_key("worker", 1),
        RoleSlotState {
            role: "worker".into(),
            seat: 1,
            binding: PoolBinding::TaskClaim,
            lifecycle: RoleLifecycle::Scoped,
            principal: "worker-t-live-slot".into(),
            active: true,
            ..Default::default()
        },
    );
    ledger.tasks.insert("t-live-slot".into(), slot_rec);

    let nodes = store.node_query(Default::default()).unwrap();
    let edges = store.edge_list(None, None).unwrap();
    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        ..TaskDispatchConfig::default()
    };
    let running: HashSet<String> =
        ["worker-t-live-body".to_string(), "worker-t-live-slot".to_string()].into_iter().collect();
    let plan_live = plan_dispatch_cycle(
        10_000,
        &cfg,
        &nodes,
        &LockIndex::default(),
        &edges,
        &running,
        &ledger,
    );
    assert_eq!(
        plan_live.dispatches.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-free"],
        "must not spawn a duplicate worker while a claim worker is still running"
    );

    // Once both workers exit, both tasks become dispatchable again.
    let plan_after = plan_dispatch_cycle(
        20_000,
        &cfg,
        &nodes,
        &LockIndex::default(),
        &edges,
        &HashSet::new(),
        &ledger,
    );
    let mut ids: Vec<&str> = plan_after.dispatches.iter().map(|d| d.task_id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, vec!["t-free", "t-live-body", "t-live-slot"]);
}

#[tokio::test]
async fn operator_retry_and_direct_todo_unpark_circuit_and_stopped_tasks_then_rearm_breaker() {
    use impromptu_tasks::{TaskStatus, TaskUpdateReq, TasksConfig};

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let human = Caller::human("owner").unwrap();
    let tasks_cfg = TasksConfig::default();

    put_task(&store, "t-ui-retry", "todo", 1, &["scope:ui"], json!({ "title": "UI Retry task" }));

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        max_consecutive_failures: 2,
        canary_retry_backoff_ms: 120_000,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let disp = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // Crash twice to trip the real per-task circuit breaker (`status:blocked` + `parked` +
    // `circuit-open` + `ledger.tasks["t-ui-retry"].parked == true`).
    for crash_no in 1..=2 {
        let r = disp.run_once().await.unwrap();
        let wid = r.dispatched[0].worker_id.clone();
        spawn
            .handle()
            .tool_stop(impromptu_swarm::AgentStopArgs {
                principal: wid,
                delete: Some(true),
                reason: Some(format!("crash_{crash_no}")),
            })
            .await
            .unwrap();
    }
    let tripped = disp.run_once().await.unwrap();
    assert_eq!(tripped.circuit_opened, vec!["t-ui-retry"]);
    assert!(tripped.dispatched.is_empty());
    let parked_node = store.node_get("t-ui-retry").unwrap().unwrap();
    assert!(parked_node.has_tag("status:blocked"));
    assert!(parked_node.has_tag("parked"));
    assert!(parked_node.has_tag("circuit-open"));
    assert_eq!(parked_node.body["circuit_open"], json!(true));
    assert_eq!(parked_node.body["parked_stage"], json!("dispatch"));
    let parked_ledger = disp.load_ledger().unwrap();
    assert!(parked_ledger.tasks["t-ui-retry"].parked);
    assert_eq!(parked_ledger.tasks["t-ui-retry"].consecutive_failures, 2);
    assert_eq!(
        parked_ledger.tasks.values().filter(|r| r.parked).count(),
        1,
        "partial breaker has 1 parked task before Retry"
    );

    // 1. Canonical UI Retry payload clears tags, body fields, and ledger.parked -> dispatches now.
    impromptu_tasks::update_task_in_store(
        &store,
        &human,
        &tasks_cfg,
        TaskUpdateReq {
            task_id: "t-ui-retry".into(),
            expected_version: Some(parked_node.version),
            status: Some(TaskStatus::Todo),
            parked_reason: Some(String::new()),
            remove_tags: vec!["parked".into(), "circuit-open".into()],
            comment: Some("Retry requested".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let after_ui_retry = disp.run_once().await.unwrap();
    assert_eq!(after_ui_retry.dispatched.len(), 1);
    assert_eq!(after_ui_retry.dispatched[0].task_id, "t-ui-retry");
    let healthy_ledger = disp.load_ledger().unwrap();
    assert_eq!(
        healthy_ledger.tasks.values().filter(|r| r.parked).count(),
        0,
        "Breaker must return to healthy (0 parked) immediately after UI Retry"
    );
    let rec1 = &healthy_ledger.tasks["t-ui-retry"];
    assert!(!rec1.parked);
    assert_eq!(rec1.consecutive_failures, 0);
    assert_eq!(rec1.next_retry_at_ms, None);
    let live_node = store.node_get("t-ui-retry").unwrap().unwrap();
    assert!(!live_node.has_tag("parked") && !live_node.has_tag("circuit-open"));
    assert!(live_node.body.get("circuit_open").is_none());
    assert!(live_node.body.get("parked_stage").is_none());
    assert!(live_node.body.get("parked_reason").is_none());

    // 2. Automatic circuit-breaking on fresh repeated failures is NOT weakened after Retry.
    let w_retry1 = after_ui_retry.dispatched[0].worker_id.clone();
    spawn
        .handle()
        .tool_stop(impromptu_swarm::AgentStopArgs {
            principal: w_retry1,
            delete: Some(true),
            reason: Some("fresh_crash_1".into()),
        })
        .await
        .unwrap();
    let re_f1 = disp.run_once().await.unwrap();
    assert_eq!(re_f1.failed, vec!["t-ui-retry"]);
    assert_eq!(disp.load_ledger().unwrap().tasks["t-ui-retry"].consecutive_failures, 1);
    let w_retry2 = re_f1.dispatched[0].worker_id.clone();
    spawn
        .handle()
        .tool_stop(impromptu_swarm::AgentStopArgs {
            principal: w_retry2,
            delete: Some(true),
            reason: Some("fresh_crash_2".into()),
        })
        .await
        .unwrap();
    let re_trip = disp.run_once().await.unwrap();
    assert_eq!(re_trip.circuit_opened, vec!["t-ui-retry"]);
    assert!(disp.load_ledger().unwrap().tasks["t-ui-retry"].parked);

    // 3. Direct `task_update(status: 'todo')` (without remove_tags/parked_reason) ALSO unparks
    //    and dispatches immediately.
    impromptu_tasks::update_task_in_store(
        &store,
        &human,
        &tasks_cfg,
        TaskUpdateReq {
            task_id: "t-ui-retry".into(),
            status: Some(TaskStatus::Todo),
            ..Default::default()
        },
    )
    .unwrap();
    let after_direct = disp.run_once().await.unwrap();
    assert_eq!(after_direct.dispatched.len(), 1);
    assert_eq!(after_direct.dispatched[0].task_id, "t-ui-retry");
    assert!(!disp.load_ledger().unwrap().tasks["t-ui-retry"].parked);

    // 4. Operator stop (`manually_stopped` worker + `last_exit.stopped_by_parent` + queued
    //    `shutdown` event + `parked_stage: "stopped"`) followed by Retry OR Unblock releases
    //    `manually_stopped`, clears `last_exit.stopped_by_parent`, advances the watcher cursor
    //    past the stale `shutdown` event, and re-dispatches without re-parking on `user_stopped`.
    let w_stopped = after_direct.dispatched[0].worker_id.clone();
    disp.stop_worker(&w_stopped, "human:owner", Some("paused by operator"))
        .await
        .unwrap();
    let shutdown_seq = store
        .emit_event(
            &Caller::new("agent:lead"),
            impromptu_swarm::EVENT_KIND_SHUTDOWN,
            &format!("agent:{w_stopped}"),
            Some(json!({ "reason": "paused by operator" })),
        )
        .unwrap()
        .seq;
    assert!(
        impromptu_swarm::watcher_cursor_get(&store, &w_stopped)
            .unwrap()
            .unwrap_or(0)
            < shutdown_seq
    );
    assert!(disp.load_ledger().unwrap().tasks["t-ui-retry"].parked);
    let stopped_node = store.node_get("t-ui-retry").unwrap().unwrap();
    assert!(stopped_node.has_tag("parked"));
    assert_eq!(stopped_node.body["parked_stage"], json!("stopped"));

    impromptu_tasks::update_task_in_store(
        &store,
        &human,
        &tasks_cfg,
        TaskUpdateReq {
            task_id: "t-ui-retry".into(),
            status: Some(TaskStatus::Todo),
            comment: Some("Retry requested".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let after_stop_retry = disp.run_once().await.unwrap();
    assert_eq!(after_stop_retry.dispatched.len(), 1);
    assert_eq!(after_stop_retry.dispatched[0].task_id, "t-ui-retry");
    assert!(!disp.load_ledger().unwrap().tasks["t-ui-retry"].parked);
    if let Some(actor) = impromptu_swarm::actor_get(&store, &w_stopped).unwrap() {
        assert_ne!(
            actor.meta.get(impromptu_swarm::META_MANUALLY_STOPPED),
            Some(&json!(true)),
            "Retry must clear manually_stopped on retained worker actor"
        );
        assert!(
            impromptu_swarm::watcher_cursor_get(&store, &w_stopped)
                .unwrap()
                .unwrap_or(0)
                >= shutdown_seq,
            "Retry must advance retained worker watcher cursor past queued shutdown event"
        );
    }

    // 4b. Operator stop on a worker with a live pause checkpoint + queued `shutdown` event,
    //     followed by UI Unblock (`buildTaskUnblockUpdate` -> `status: in_progress`,
    //     `parked_reason: ""`, `remove_tags: ["parked", "circuit-open"]`), clears
    //     `last_exit.stopped_by_parent` and `manually_stopped` before `reconcile_role_slots`
    //     runs (so checkpoint resume succeeds on the SAME worker principal) AND advances the
    //     watcher cursor past the queued `shutdown` event.
    use impromptu_swarm::checkpoint::{
        checkpoint_path_for_principal, write_checkpoint_atomic, PauseCheckpoint, ShutdownReason,
        PAUSE_CHECKPOINT_SCHEMA_VERSION,
    };
    let w_unblock = after_stop_retry.dispatched[0].worker_id.clone();
    let slot_before = disp.load_ledger().unwrap().tasks["t-ui-retry"]
        .role_slots
        .get(&impromptu_swarm::role_slot_key("worker", 1))
        .unwrap()
        .clone();
    let state_dir = root.path().join("spawn_state");
    let ckpt_path = checkpoint_path_for_principal(&state_dir, &w_unblock).unwrap();
    write_checkpoint_atomic(
        &ckpt_path,
        &PauseCheckpoint {
            schema_version: PAUSE_CHECKPOINT_SCHEMA_VERSION,
            principal: w_unblock.clone(),
            role: slot_before.role.clone(),
            scope_id: "t-ui-retry".into(),
            trace_id: slot_before.trace_id.clone().unwrap_or_default(),
            session_id: slot_before.session_id.clone(),
            active_form: Some("resumable work".into()),
            turn: 1,
            step: 3,
            completed_steps_in_run: 2,
            shutdown_reason: ShutdownReason::GracefulShutdown,
            created_at_ms: 5_000,
            ..Default::default()
        },
    )
    .unwrap();
    disp.stop_worker(&w_unblock, "human:owner", Some("pause before unblock"))
        .await
        .unwrap();
    let shutdown_seq_2 = store
        .emit_event(
            &Caller::new("agent:lead"),
            impromptu_swarm::EVENT_KIND_SHUTDOWN,
            &format!("agent:{w_unblock}"),
            Some(json!({ "reason": "pause before unblock" })),
        )
        .unwrap()
        .seq;
    impromptu_tasks::update_task_in_store(
        &store,
        &human,
        &tasks_cfg,
        TaskUpdateReq {
            task_id: "t-ui-retry".into(),
            status: Some(TaskStatus::InProgress),
            parked_reason: Some(String::new()),
            remove_tags: vec!["parked".into(), "circuit-open".into()],
            comment: Some("Unblocked".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let after_stop_unblock = disp.run_once().await.unwrap();
    assert!(
        !disp.load_ledger().unwrap().tasks["t-ui-retry"].parked,
        "UI Unblock must consume circuit_reset_at_ms and keep task unparked: {after_stop_unblock:?}"
    );
    assert_eq!(
        after_stop_unblock.dispatched.len(),
        1,
        "UI Unblock must clear last_exit.stopped_by_parent so checkpoint resume fires: {after_stop_unblock:?}"
    );
    assert_eq!(after_stop_unblock.dispatched[0].worker_id, w_unblock);
    assert!(spawn.handle().is_running(&w_unblock));
    assert!(
        impromptu_swarm::watcher_cursor_get(&store, &w_unblock)
            .unwrap()
            .unwrap_or(0)
            >= shutdown_seq_2,
        "UI Unblock must advance watcher cursor past queued shutdown event"
    );
    assert!(
        impromptu_swarm::actor_get(&store, &w_unblock).unwrap().is_none_or(|a| {
            a.meta.get(impromptu_swarm::META_MANUALLY_STOPPED) != Some(&json!(true))
        }),
        "UI Unblock must clear manually_stopped on the stopped worker actor"
    );

    // 5. Non-tripping retry backoff (`consecutive_failures = 1`, `next_retry_at_ms` 120s in the
    //    future) stays held on automatic sweep, then dispatches immediately on operator Retry.
    put_task(&store, "t-backoff", "todo", 1, &["scope:core"], json!({ "title": "Backoff retry" }));
    let mut b_ledger = disp.load_ledger().unwrap();
    b_ledger.tasks.insert(
        "t-backoff".into(),
        impromptu_swarm::TaskDispatchRecord {
            consecutive_failures: 1,
            next_retry_at_ms: Some(i64::MAX / 2),
            last_error: Some("transient failure".into()),
            ..Default::default()
        },
    );
    seed_ledger(&store, "lead", &b_ledger);
    let held = disp.run_once().await.unwrap();
    assert!(
        !held.dispatched.iter().any(|d| d.task_id == "t-backoff"),
        "automatic sweep must honor active next_retry_at_ms"
    );
    impromptu_tasks::update_task_in_store(
        &store,
        &human,
        &tasks_cfg,
        TaskUpdateReq {
            task_id: "t-backoff".into(),
            status: Some(TaskStatus::Todo),
            comment: Some("Retry requested".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let released = disp.run_once().await.unwrap();
    assert!(
        released.dispatched.iter().any(|d| d.task_id == "t-backoff"),
        "operator Retry must clear next_retry_at_ms and dispatch immediately"
    );
    let b_rec = &disp.load_ledger().unwrap().tasks["t-backoff"];
    assert_eq!(b_rec.next_retry_at_ms, None);
    assert_eq!(b_rec.consecutive_failures, 0);
}

#[test]
fn backfill_typed_graph_migrates_prose_only_parked_reasons_idempotently() {
    use impromptu_store::{CommitOp, GraphSchemaRegistry};
    use impromptu_swarm::{
        backfill_typed_graph, register_swarm_graph_schemas, EDGE_KIND_DEPENDS_ON,
        EVENT_TASK_UNBLOCKED, TAG_PARKED,
    };

    let store = open_memory_store_with_swarm();
    let lead = Caller::agent("lead").unwrap();
    let human = Caller::human("owner").unwrap();
    let mut registry = GraphSchemaRegistry::strict();
    register_swarm_graph_schemas(&mut registry).unwrap();
    impromptu_tasks::register_tasks_graph_schemas(&mut registry).unwrap();

    // Seed completed prerequisites + active prerequisite graph mirroring the 7 live pre-W2 tasks.
    for done_id in [
        "task-81", "task-83", "task-87", "task-95", "task-110", "task-112", "task-121",
        "task-143", "task-148", "task-165", "task-182", "task-183", "task-184",
    ] {
        put_task(&store, done_id, "done", 1, &[], json!({ "title": done_id }));
    }
    let seed_blocked_prose = |id: &str, actor: &Caller, extra_tags: &[&str], body: Value| {
        let mut tags = vec!["task".to_string(), "status:blocked".to_string(), TAG_PARKED.into()];
        tags.extend(extra_tags.iter().map(|t| (*t).to_string()));
        store
            .commit_as(
                actor,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags,
                    owner: actor.principal.clone(),
                    body,
                }],
            )
            .unwrap();
    };

    for (id, reason) in [
        (
            "task-88",
            "Sequenced directly behind parallel CL-1 (task-83) and CL-2 (task-87); move to status:todo as soon as both land at @HEAD.",
        ),
        (
            "task-122",
            "Sequenced behind task-81 (Offline M1 TS changes) and task-121 (R2 doctor.sh); flip to status:todo once both land at @HEAD.",
        ),
        (
            "task-123",
            "Sequenced behind task-81 (Offline M1 ui/core/{sw,idb,state}.ts) and task-110 (specs/{offline,mobile-native}.md); flip to status:todo once both land at @HEAD.",
        ),
        (
            "task-124",
            "Sequenced behind task-81 (Offline M1 ui/core/{sw,idb,state}.ts); flip to status:todo as soon as task-81 lands at @HEAD.",
        ),
        (
            "task-125",
            "Sequenced behind P0 task-95/task-112 and task-88 (packages/flywheel tree-digest/promote hoist); flip to status:todo once they land at @HEAD.",
        ),
        (
            "task-185",
            "Sequenced behind task-148 (WaitTarget sole ownership) and task-182/183/184 (Tasks Global | Explore | Pipeline); flip to status:todo once they land at @HEAD.",
        ),
        (
            "task-186",
            "Sequenced behind task-148, task-143, task-165, and task-182/183/184/185 (Tasks M2.3); flip to status:todo once they land at @HEAD.",
        ),
    ] {
        seed_blocked_prose(
            id,
            &lead,
            &[],
            json!({ "title": id, "status": "blocked", "parked_reason": reason }),
        );
    }

    // Must-preserve edge cases: human-parked, external wait, non-task prose, superseded note,
    // failure-stage card, missing task target, and cycle rejection.
    seed_blocked_prose(
        "task-human-park",
        &human,
        &[],
        json!({ "title": "human", "status": "blocked", "parked_reason": "Waiting on task-81" }),
    );
    seed_blocked_prose(
        "task-ext-wait",
        &lead,
        &[],
        json!({
            "title": "ext",
            "status": "blocked",
            "parked_reason": "Waiting on task-81 and external:vendor approval",
        }),
    );
    seed_blocked_prose(
        "task-plain-hold",
        &lead,
        &[],
        json!({ "title": "hold", "status": "blocked", "parked_reason": "Hold for release cut" }),
    );
    seed_blocked_prose(
        "task-superseded-note",
        &lead,
        &[],
        json!({
            "title": "sup",
            "status": "blocked",
            "parked_reason": "Superseded by continuation task-81",
        }),
    );
    seed_blocked_prose(
        "task-stage-fail",
        &lead,
        &["circuit-open"],
        json!({
            "title": "fail",
            "status": "blocked",
            "parked_stage": "dispatch",
            "parked_reason": "Waiting on task-81",
        }),
    );
    seed_blocked_prose(
        "task-missing-ref",
        &lead,
        &[],
        json!({ "title": "missing", "status": "blocked", "parked_reason": "Waiting on task-9999" }),
    );

    let deps_of = |id: &str| -> Vec<String> {
        let mut out: Vec<String> = store
            .edge_list_kind(Some(id), None, Some(EDGE_KIND_DEPENDS_ON))
            .unwrap()
            .into_iter()
            .filter_map(|e| e.dst.strip_prefix("node:").map(str::to_string))
            .collect();
        out.sort();
        out
    };

    let r1 = backfill_typed_graph(&store, &Caller::store(), &registry).unwrap();
    assert_eq!(r1.task_prose_parked_cleared, 7);
    assert_eq!(r1.task_dependency_unblocked, 5);
    assert_eq!(r1.task_depends_on_added, 23);

    // 5 tasks with all prereqs `done` unpark and auto-transition to `status:todo`.
    for ready_id in ["task-88", "task-122", "task-123", "task-124", "task-185"] {
        let n = store.node_get(ready_id).unwrap().unwrap();
        assert!(n.has_tag("status:todo"), "{ready_id} should be todo: {:?}", n.tags);
        assert!(!n.has_tag(TAG_PARKED), "{ready_id} should be unparked");
        assert!(n.body.get("parked_reason").is_none(), "{ready_id} parked_reason left");
        assert!(n.body.get("blocked_kind").is_none());
    }
    // 2 tasks with still-incomplete prereqs (`task-88`, `task-185`) stay `blocked` with
    // `blocked_kind: "dependency"`, unparked, and full slash-chained `depends_on` edges.
    assert_eq!(deps_of("task-125"), vec!["task-112", "task-88", "task-95"]);
    assert_eq!(
        deps_of("task-186"),
        vec![
            "task-143", "task-148", "task-165", "task-182", "task-183", "task-184", "task-185"
        ]
    );
    for gated_id in ["task-125", "task-186"] {
        let n = store.node_get(gated_id).unwrap().unwrap();
        assert!(n.has_tag("status:blocked"));
        assert!(!n.has_tag(TAG_PARKED));
        assert!(n.body.get("parked_reason").is_none());
        assert_eq!(n.body["blocked_kind"], json!("dependency"));
    }

    // `task.unblocked` emitted for all 5 auto-unblocked tasks.
    let unblocked_targets: std::collections::BTreeSet<String> = store
        .events_since(0, Some(256))
        .unwrap()
        .into_iter()
        .filter(|ev| ev.kind == EVENT_TASK_UNBLOCKED)
        .map(|ev| ev.target)
        .collect();
    for ready_id in ["task-88", "task-122", "task-123", "task-124", "task-185"] {
        assert!(unblocked_targets.contains(ready_id), "missing task.unblocked for {ready_id}");
    }

    // Guard cases preserve valid human/external/non-task/superseded/failure/unresolved holds.
    assert_eq!(deps_of("task-human-park"), vec!["task-81"]);
    let hp = store.node_get("task-human-park").unwrap().unwrap();
    assert!(hp.has_tag(TAG_PARKED) && hp.has_tag("status:blocked"));
    assert_eq!(hp.body["parked_reason"], json!("Waiting on task-81"));

    assert_eq!(deps_of("task-ext-wait"), vec!["task-81"]);
    let ew = store.node_get("task-ext-wait").unwrap().unwrap();
    assert!(ew.has_tag(TAG_PARKED) && ew.has_tag("status:blocked"));
    assert_eq!(ew.body["parked_reason"], json!("Waiting on task-81 and external:vendor approval"));

    for untouched in ["task-plain-hold", "task-superseded-note", "task-stage-fail", "task-missing-ref"] {
        assert!(deps_of(untouched).is_empty(), "{untouched} should have 0 backfilled deps");
        let n = store.node_get(untouched).unwrap().unwrap();
        assert!(n.has_tag(TAG_PARKED) && n.has_tag("status:blocked"));
        assert!(n.body["parked_reason"].as_str().is_some_and(|s| !s.is_empty()));
    }

    // Strict idempotency: second run performs 0 mutations.
    let r2 = backfill_typed_graph(&store, &Caller::store(), &registry).unwrap();
    assert_eq!(r2.task_depends_on_added, 0);
    assert_eq!(r2.task_prose_parked_cleared, 0);
    assert_eq!(r2.task_dependency_unblocked, 0);
    assert_eq!(r2.total_mutations(), 0);
}

#[tokio::test]
async fn pending_change_precedence_and_diff_amend_closeout_and_owner_pause() {
    use impromptu_swarm::{
        task_pending_cl, EDGE_KIND_RELATES_TO, EVENT_TASK_PROMOTED, TAG_HOLD_PENDING,
    };

    // 1. `task_pending_cl` reads canonical `pending_change` before legacy `pending_cl`,
    //    skipping null/empty values.
    assert_eq!(
        task_pending_cl(&json!({ "pending_change": "git:abc123", "pending_cl": "111" })).as_deref(),
        Some("git:abc123")
    );
    assert_eq!(
        task_pending_cl(&json!({ "pending_change": null, "pending_cl": "222" })).as_deref(),
        Some("222")
    );
    assert_eq!(
        task_pending_cl(&json!({ "pending_change": "  ", "pending_cl": 333 })).as_deref(),
        Some("333")
    );
    assert_eq!(task_pending_cl(&json!({ "pending_change": 444 })).as_deref(), Some("444"));
    assert_eq!(task_pending_cl(&json!({ "pending_change": 0, "pending_cl": "" })), None);

    // 2. `TaskDispatcher` enforces `hold_pending` + changed `diff_result.result_snapshot_hash`,
    //    rejects duplicate `pending_change`, and rejects worker-self-added `hold_pending`.
    let root = TempDir::new().unwrap();
    let store = in_memory_store();
    support::configure_swarm_store(&store);
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    let ran_marker = root.path().join("gate_ran");
    let touch_cmd = vec![
        "/bin/sh".into(),
        "-c".into(),
        format!("touch '{}'; exit 99", ran_marker.display()),
    ];

    put_task(
        &store,
        "t-amend-ok",
        "approved",
        1,
        &[TAG_HOLD_PENDING],
        json!({
            "diff_context": {
                "mode": "amend",
                "change_ref": "git:@head",
                "base_snapshot_hash": "sha256:aaa",
                "reviewed_task_id": "t-owner",
            },
            "diff_result": { "result_snapshot_hash": "sha256:bbb" },
        }),
    );
    put_task(
        &store,
        "t-amend-same",
        "approved",
        2,
        &[TAG_HOLD_PENDING],
        json!({
            "diff_context": { "mode": "amend", "base_snapshot_hash": "sha256:aaa" },
            "diff_result": { "result_snapshot_hash": "sha256:aaa" },
        }),
    );
    put_task(
        &store,
        "t-amend-missing-hash",
        "approved",
        3,
        &[TAG_HOLD_PENDING],
        json!({
            "diff_context": { "mode": "amend", "base_snapshot_hash": "sha256:aaa" },
        }),
    );
    put_task(
        &store,
        "t-amend-no-hold",
        "approved",
        4,
        &[],
        json!({
            "hold_pending": true,
            "diff_context": { "mode": "amend", "base_snapshot_hash": "sha256:aaa" },
            "diff_result": { "result_snapshot_hash": "sha256:bbb" },
        }),
    );
    put_task(
        &store,
        "t-amend-dup-pending",
        "approved",
        5,
        &[TAG_HOLD_PENDING],
        json!({
            "pending_change": "git:dup",
            "diff_context": { "mode": "amend", "base_snapshot_hash": "sha256:aaa" },
            "diff_result": { "result_snapshot_hash": "sha256:bbb" },
        }),
    );
    put_task(
        &store,
        "t-amend-self-tag",
        "approved",
        6,
        &[],
        json!({
            "dispatched_worker": "worker-1",
            "diff_context": { "mode": "amend", "base_snapshot_hash": "sha256:aaa" },
            "diff_result": { "result_snapshot_hash": "sha256:bbb" },
        }),
    );
    store
        .commit_as(
            &Caller::new("agent:worker-1"),
            &[],
            &[CommitOp::AddTags {
                id: "t-amend-self-tag".into(),
                tags: vec![TAG_HOLD_PENDING.into()],
                actor: "agent:worker-1".into(),
            }],
        )
        .unwrap();

    // Owning task paused while an active `amend` fix task (`t-amend-active`) links via `relates_to`.
    put_task(
        &store,
        "t-owner-paused",
        "in_progress",
        1,
        &[],
        json!({
            "auto_dispatched": true,
            "needs_redispatch": true,
            "pending_change": "git:owner-1",
        }),
    );
    put_task(
        &store,
        "t-amend-active",
        "in_review",
        2,
        &[TAG_HOLD_PENDING],
        json!({
            "diff_context": { "mode": "amend", "base_snapshot_hash": "sha256:111" },
        }),
    );
    store
        .commit_as(
            &Caller::new("lead"),
            &[],
            &[CommitOp::PutEdge {
                actor: "agent:lead".into(),
                src: "t-amend-active".into(),
                dst: Handle::Node("t-owner-paused".into()),
                kind: Some(EDGE_KIND_RELATES_TO.into()),
            }],
        )
        .unwrap();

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

    assert!(!ran_marker.exists(), "amend closeout must never invoke submit/canary/promote");
    assert_eq!(rep.skipped_amend_closeout, vec!["t-amend-ok"]);
    assert!(rep.promoted.is_empty());
    assert_eq!(
        rep.failed,
        vec![
            "t-amend-same",
            "t-amend-missing-hash",
            "t-amend-no-hold",
            "t-amend-dup-pending",
            "t-amend-self-tag",
        ]
    );
    assert!(
        rep.deferred_blocked.contains(&"t-owner-paused".to_string()),
        "owning task must pause while linked amend fix task is active: {rep:?}"
    );
    assert!(rep.dispatched.iter().all(|d| d.task_id != "t-owner-paused"));

    let ok_node = store.node_get("t-amend-ok").unwrap().unwrap();
    assert!(ok_node.has_tag("status:done"));
    assert!(ok_node.has_tag(TAG_HOLD_PENDING));
    assert!(ok_node.body.get("promotion_receipt").is_none());
    let evs = store.events_since(0, None).unwrap();
    assert!(evs.iter().all(|e| e.kind != EVENT_TASK_PROMOTED));
    let self_tag = store.node_get("t-amend-self-tag").unwrap().unwrap();
    assert!(self_tag.body["last_submit_error"].as_str().unwrap().contains("self-added"));

    // 3. `Swarm` (`ReviewGate`) vetoes worker self-exemption and `base_snapshot_hash` tampering
    //    on existing tasks (zero new `store.commit.before` hooks).
    let gated = open_memory_store_with_swarm();
    let owner = Caller::human("alice").unwrap();
    let worker = Caller::new("agent:w1");
    gated
        .node_put(
            &owner,
            NodePutReq {
                id: Some("t-reg".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                body: json!({ "title": "regular", "status": "in_progress" }),
                expected_version: None,
            },
        )
        .unwrap();
    let err = gated
        .node_put(
            &worker,
            NodePutReq {
                id: Some("t-reg".into()),
                tags: vec!["task".into(), "status:in_progress".into(), TAG_HOLD_PENDING.into()],
                body: json!({
                    "title": "regular",
                    "status": "in_progress",
                    "diff_context": { "mode": "amend", "base_snapshot_hash": "h1" },
                }),
                expected_version: None,
            },
        )
        .unwrap_err();
    assert!(err.contains("self-exempt"), "{err}");

    gated
        .node_put(
            &owner,
            NodePutReq {
                id: Some("t-fix".into()),
                tags: vec!["task".into(), "status:in_progress".into(), TAG_HOLD_PENDING.into()],
                body: json!({
                    "title": "fix",
                    "status": "in_progress",
                    "diff_context": { "mode": "amend", "base_snapshot_hash": "h1" },
                }),
                expected_version: None,
            },
        )
        .unwrap();
    // Worker cannot rewrite `base_snapshot_hash` or strip `amend` mode, but may record `diff_result`.
    assert!(gated
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PatchNode {
                id: "t-fix".into(),
                patch: json!({ "diff_context": { "mode": "amend", "base_snapshot_hash": "h0" } }),
                actor: worker.principal.clone(),
            }],
        )
        .is_err());
    assert!(gated
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PatchNode {
                id: "t-fix".into(),
                patch: json!({ "diff_context": { "mode": "follow_up", "base_snapshot_hash": "h1" } }),
                actor: worker.principal.clone(),
            }],
        )
        .is_err());
    gated
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PatchNode {
                id: "t-fix".into(),
                patch: json!({ "diff_result": { "result_snapshot_hash": "h2" } }),
                actor: worker.principal.clone(),
            }],
        )
        .unwrap();
}

#[test]
fn step_cap_retry_falls_back_from_pinned_model_to_pool_default_with_recovery_guidance() {
    use impromptu_swarm::role_pool::{PoolScope, RunOutcome};
    use impromptu_swarm::{RoleRunReceipt, TaskDispatchRecord};

    let store = in_memory_store();
    let lead = Caller::agent("lead").unwrap();
    let cfg = TaskDispatchConfig {
        enabled: true,
        default_worker_model: Some("pool-default-fast".into()),
        max_concurrent_tasks: 4,
        max_consecutive_failures: 3,
        ..TaskDispatchConfig::default()
    };
    let make_pinned = |id: &str, wl: &str| {
        store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "status:todo".into(), format!("wl:model:{wl}")],
                    body: json!({"title": format!("Slice {id}"), "status": "todo", "model": wl}),
                    expected_version: None,
                },
            )
            .unwrap()
    };
    let task = make_pinned("task-256", "pinned-spiral");

    // 1. Fresh attempt 1 honors the task's pinned `wl:model:`.
    let p1 = plan_dispatch_cycle(
        10_000,
        &cfg,
        std::slice::from_ref(&task),
        &LockIndex::default(),
        &[],
        &HashSet::new(),
        &DispatchLedger::default(),
    );
    assert_eq!(p1.dispatches.len(), 1);
    assert_eq!(p1.dispatches[0].model.as_deref(), Some("pinned-spiral"));

    // 2. After a step-cap failure on `pinned-spiral` (including after operator `circuit_reset_at_ms`
    //    clears `consecutive_failures` and `last_error`, leaving only the `RoleRunReceipt`), retry
    //    automatically switches to the pool default model (`pool-default-fast`).
    let step_cap_receipt = RoleRunReceipt {
        role: "worker".into(),
        scope_kind: PoolScope::Task,
        scope_id: "task-256".into(),
        scope_title: Some("Slice task-256".into()),
        thread_id: None,
        seat: 1,
        principal: "worker-task-256".into(),
        round: 1,
        attempt: 1,
        resumed: false,
        resumed_from: None,
        session_id: None,
        tape_path: None,
        trace_id: "tr-1".into(),
        model: Some("pinned-spiral".into()),
        started_at_ms: 1_000,
        finished_at_ms: Some(9_000),
        outcome: RunOutcome::Failed,
        summary: Some("[turn step cap reached: step 101 exceeds max_steps_per_turn 100]".into()),
    };
    let mut ledger = DispatchLedger::default();
    ledger.tasks.insert(
        "task-256".into(),
        TaskDispatchRecord {
            dispatch_attempts: 1,
            runs: vec![step_cap_receipt],
            ..TaskDispatchRecord::default()
        },
    );
    let p2 = plan_dispatch_cycle(
        10_000,
        &cfg,
        std::slice::from_ref(&task),
        &LockIndex::default(),
        &[],
        &HashSet::new(),
        &ledger,
    );
    assert_eq!(p2.dispatches.len(), 1);
    assert_eq!(p2.dispatches[0].model.as_deref(), Some("pool-default-fast"));

    // 3. Explicit operator re-pin to a new model is honored; active cooldown on `pool-default-fast`
    //    falls back to `pinned-spiral`; non-budget failures keep `pinned-spiral`.
    let repinned = make_pinned("task-256", "operator-picked");
    let p3 = plan_dispatch_cycle(
        10_000,
        &cfg,
        std::slice::from_ref(&repinned),
        &LockIndex::default(),
        &[],
        &HashSet::new(),
        &ledger,
    );
    assert_eq!(p3.dispatches[0].model.as_deref(), Some("operator-picked"));

    let cool_sid = format_state_node_id("agent:lead", "quota.mark.pool-default-fast").unwrap();
    let cooldown_node = store
        .node_put(
            &lead,
            NodePutReq {
                id: Some(cool_sid),
                tags: vec!["state".into(), "quota_state".into()],
                body: json!({"until_ms": 70_000_u64, "marked_at_ms": 9_000_u64}),
                expected_version: None,
            },
        )
        .unwrap();
    let p4 = plan_dispatch_cycle(
        10_000,
        &cfg,
        &[task.clone(), cooldown_node],
        &LockIndex::default(),
        &[],
        &HashSet::new(),
        &ledger,
    );
    assert_eq!(p4.dispatches[0].model.as_deref(), Some("pinned-spiral"));

    let mut non_budget_ledger = DispatchLedger::default();
    non_budget_ledger.tasks.insert(
        "task-256".into(),
        TaskDispatchRecord {
            consecutive_failures: 1,
            dispatch_attempts: 1,
            last_error: Some("compile failed: exit status 101".into()),
            ..TaskDispatchRecord::default()
        },
    );
    let p5 = plan_dispatch_cycle(
        10_000,
        &cfg,
        std::slice::from_ref(&task),
        &LockIndex::default(),
        &[],
        &HashSet::new(),
        &non_budget_ledger,
    );
    assert_eq!(p5.dispatches[0].model.as_deref(), Some("pinned-spiral"));
}

#[test]
fn backfill_demotes_pure_dependency_sequencing_park_on_already_linked_blocked_tasks() {
    use impromptu_store::GraphSchemaRegistry;
    use impromptu_swarm::{
        backfill_typed_graph, EDGE_KIND_DEPENDS_ON, TAG_PARKED,
    };

    let store = in_memory_store();
    let registry = GraphSchemaRegistry::default();
    let lead = Caller::agent("lead").unwrap();
    store
        .node_put(
            &Caller::store(),
            NodePutReq {
                id: Some("lead".into()),
                tags: vec!["actor".into(), "agent".into(), "role:lead".into()],
                body: json!({}),
                expected_version: None,
            },
        )
        .unwrap();

    for (id, st) in [("task-256", "in_progress"), ("task-250", "done")] {
        store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), format!("status:{st}")],
                    body: json!({"title": id, "status": st}),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    // Live `task-254` shape: typed `depends_on` already present + generic sequencing `parked_reason`.
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task-254".into()),
                    tags: vec!["task".into(), "status:blocked".into(), TAG_PARKED.into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "title": "Diff Mode M2b",
                        "status": "blocked",
                        "blocked_kind": "dependency",
                        "parked_reason": "Sequenced immediately after prerequisite wave-1/M2a slices land at @HEAD; sync with [[ui.pages]] contract on start.",
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "task-254".into(),
                    dst: Handle::Node("task-256".into()),
                    kind: Some(EDGE_KIND_DEPENDS_ON.into()),
                },
                // Live `task-255` shape: typed `depends_on` already matches the `task-*` ref in `parked_reason`.
                CommitOp::PutNode {
                    id: Some("task-255".into()),
                    tags: vec!["task".into(), "status:blocked".into(), TAG_PARKED.into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "title": "Diff Mode M3",
                        "status": "blocked",
                        "parked_reason": "Sequenced immediately after task-254 (packages/diff/ui + /?view=diff route) and all prior Diff Mode slices are submitted.",
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "task-255".into(),
                    dst: Handle::Node("task-254".into()),
                    kind: Some(EDGE_KIND_DEPENDS_ON.into()),
                },
                // Already-satisfied prerequisite with stale sequencing park auto-unblocks to `todo`.
                CommitOp::PutNode {
                    id: Some("task-ready".into()),
                    tags: vec!["task".into(), "status:blocked".into(), TAG_PARKED.into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "title": "Ready consumer",
                        "status": "blocked",
                        "parked_reason": "Sequenced immediately after task-250 lands.",
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "task-ready".into(),
                    dst: Handle::Node("task-250".into()),
                    kind: Some(EDGE_KIND_DEPENDS_ON.into()),
                },
                // Mixed hold (`blocked_reason` carries non-dependency hold) stays parked.
                CommitOp::PutNode {
                    id: Some("task-mixed-hold".into()),
                    tags: vec!["task".into(), "status:blocked".into(), TAG_PARKED.into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "title": "Mixed hold",
                        "status": "blocked",
                        "parked_reason": "Sequenced immediately after task-250 lands.",
                        "blocked_reason": "Hold for release window sign-off",
                    }),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "task-mixed-hold".into(),
                    dst: Handle::Node("task-250".into()),
                    kind: Some(EDGE_KIND_DEPENDS_ON.into()),
                },
            ],
        )
        .unwrap();

    let r1 = backfill_typed_graph(&store, &Caller::store(), &registry).unwrap();
    assert_eq!(r1.task_depends_on_added, 0);
    assert_eq!(r1.task_prose_parked_cleared, 3);
    assert_eq!(r1.task_dependency_unblocked, 1);

    for id in ["task-254", "task-255"] {
        let n = store.node_get(id).unwrap().unwrap();
        assert!(!n.has_tag(TAG_PARKED), "{id} must drop TAG_PARKED: {:?}", n.tags);
        assert!(n.has_tag("status:blocked"));
        assert!(n.body.get("parked_reason").is_none());
        assert_eq!(n.body["blocked_kind"], json!("dependency"));
        assert!(n.body["blocked_reason"].as_str().unwrap().starts_with("Sequenced immediately"));
    }
    let ready = store.node_get("task-ready").unwrap().unwrap();
    assert!(!ready.has_tag(TAG_PARKED) && ready.has_tag("status:todo"));
    assert_eq!(ready.body["status"], json!("todo"));

    let mixed = store.node_get("task-mixed-hold").unwrap().unwrap();
    assert!(mixed.has_tag(TAG_PARKED) && mixed.has_tag("status:blocked"));

    let r2 = backfill_typed_graph(&store, &Caller::store(), &registry).unwrap();
    assert_eq!(r2.total_mutations(), 0);
}

#[tokio::test]
async fn task_shepherd_resolves_legacy_goal_id_children_without_retired_step_of_edge() {
    use impromptu_swarm::task_shepherd::parent_child_ids;
    use impromptu_swarm::{resolve_active_pm_for_task_state, resolve_active_pm_for_task_sync};

    let store = Arc::new(in_memory_store());
    let sc = Caller::store();
    store
        .node_put(
            &sc,
            NodePutReq {
                id: Some("agent:pm-task-247".into()),
                tags: vec!["actor".into(), "agent".into(), "role:pm".into()],
                body: json!({"goal_id": "task-247"}),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &sc,
            NodePutReq {
                id: Some("task-247".into()),
                tags: vec!["goal".into(), "status:active".into()],
                body: json!({
                    "title": "Build Diff Mode",
                    "status": "active",
                    "owner": "agent:pm-task-247",
                    "pm_assigned_ms": 1_700_000_000_000_i64,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    // Re-sliced M2a children created after `step_of` write retirement: carry `body.goal_id` only.
    for id in ["task-300", "task-301"] {
        store
            .node_put(
                &sc,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "status:in_progress".into()],
                    body: json!({"title": format!("Diff Mode {id}"), "status": "in_progress", "goal_id": "task-247"}),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    // Explicitly unbound task (`goal_id: "none"`) must not bind to any PM.
    store
        .node_put(
            &sc,
            NodePutReq {
                id: Some("task-302".into()),
                tags: vec!["task".into(), "status:todo".into()],
                body: json!({"title": "Unbound", "status": "todo", "goal_id": "none"}),
                expected_version: None,
            },
        )
        .unwrap();

    assert_eq!(
        parent_child_ids(&*store, "task-247").unwrap(),
        vec!["task-300".to_string(), "task-301".to_string()]
    );
    let sync_pm = resolve_active_pm_for_task_sync(&*store, "task-300").unwrap().unwrap();
    assert_eq!(sync_pm.goal_id, "task-247");
    assert_eq!(sync_pm.pm_id, "agent:pm-task-247");
    assert!(resolve_active_pm_for_task_sync(&*store, "task-302").unwrap().is_none());

    let sf = store.scoped_state_fn("agent:lead");
    let state_pm = resolve_active_pm_for_task_state("task-300", &sf).await.unwrap().unwrap();
    assert_eq!(state_pm, sync_pm);
    assert!(resolve_active_pm_for_task_state("task-302", &sf).await.unwrap().is_none());
}

#[tokio::test]
async fn legacy_megabyte_dispatch_ledger_migrates_idempotently_bounds_history_and_caps_header_under_2kib(
) {
    use impromptu_swarm::{
        load_dispatch_parked_tasks, PoolScope, RoleRunReceipt, RoleSlotState, RunOutcome,
        ScopeDispatchRecord, TaskDispatchRecord, MAX_DISPATCH_STATE_NODE_BYTES,
        MAX_DISPATCH_TASK_RECORDS, TABLE_TASK_DISPATCH_ENTRIES,
    };
    use std::collections::{BTreeMap, BTreeSet};

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let lead = Caller::new("agent:lead");
    let sid = format_state_node_id(&lead.principal, STATE_TASK_DISPATCH_STATE).unwrap();

    let mk_receipt = |scope_kind: PoolScope, id: &str, role: &str, ts: i64| RoleRunReceipt {
        role: role.into(),
        scope_kind,
        scope_id: id.into(),
        scope_title: Some(format!("Completed {id} with full verification receipts")),
        thread_id: Some(format!("msg-{id}")),
        seat: 1,
        principal: format!("agent:{role}-{id}"),
        round: 1,
        attempt: 1,
        resumed: false,
        resumed_from: None,
        session_id: Some(format!("sess-{role}-{id}-abcdef0123456789")),
        tape_path: Some(format!("/var/lib/impromptu/state/{role}-{id}/tapes/session.jsonl")),
        trace_id: format!("trace-{role}-{id}-0001"),
        model: Some("provider/flagship-model".into()),
        started_at_ms: ts,
        finished_at_ms: Some(ts + 12_000),
        outcome: RunOutcome::Completed,
        summary: Some("x".repeat(420)),
    };
    let mk_record = |idx: usize| -> TaskDispatchRecord {
        let tid = format!("task-{idx:04}");
        let ts = 1_700_000_000_000i64 + (idx as i64) * 1_000;
        let mut role_slots = BTreeMap::new();
        let active = idx == 399;
        let parked = idx == 12 || idx == 77;
        role_slots.insert(
            "worker#1".into(),
            RoleSlotState {
                role: "worker".into(),
                seat: 1,
                principal: format!("agent:worker-{tid}"),
                active,
                parked,
                pending_resume: idx == 398,
                round: 2,
                attempt: 1,
                session_id: Some(format!("sess-worker-{tid}-0123456789abcdef")),
                tape_path: Some(format!("/var/lib/impromptu/state/worker-{tid}/tape.jsonl")),
                trace_id: Some(format!("trace-{tid}-w1")),
                dispatched_at_ms: Some(ts),
                ..RoleSlotState::default()
            },
        );
        let mut gc_cleaned = BTreeSet::new();
        gc_cleaned.insert(format!("ws-{tid}-r1"));
        TaskDispatchRecord {
            consecutive_failures: u32::from(parked) * 2,
            canary_failures: 0,
            dispatch_attempts: 2,
            last_worker: Some(format!("worker-{tid}")),
            last_dispatched_ms: Some(ts),
            next_retry_at_ms: if idx == 50 { Some(ts + 60_000) } else { None },
            last_error: if parked { Some(format!("failed twice on {tid}: {}", "e".repeat(240))) } else { None },
            last_workspace_id: Some(format!("ws-{tid}-r2")),
            last_workspace_path: Some(format!("/tmp/impromptu/workspaces/ws-{tid}-r2")),
            prior_workspace_ids: vec![format!("ws-{tid}-r1"), format!("ws-{tid}-r2")],
            gc_cleaned_workspaces: gc_cleaned,
            gc_dirty_workspaces: BTreeSet::new(),
            collided_workspace_ids: BTreeSet::new(),
            pending_cl: if active { Some(format!("cl/{idx}")) } else { None },
            submitted_cl: if !active && !parked { Some(900_000 + idx as u64) } else { None },
            parked,
            consumed_circuit_reset_ms: if idx.is_multiple_of(16) || parked { Some(ts - 500) } else { None },
            last_unpark_epoch: 0,
            stage_cleaned: false,
            role_slots,
            runs: vec![
                mk_receipt(PoolScope::Task, &tid, "worker", ts),
                mk_receipt(PoolScope::Task, &tid, "reviewer", ts + 20_000),
                mk_receipt(PoolScope::Task, &tid, "submitter", ts + 40_000),
            ],
        }
    };

    // 1. Seed a realistic >1.5 MiB legacy v1 `state:agent:lead:swarm.task_dispatch.state`
    //    (400 tasks + 10 goal_scopes [>10 KiB] + 4 thread_scopes + 3 latest_runs + wakes).
    let mut legacy = DispatchLedger {
        global_canary_failures: 1,
        circuit_open: false,
        circuit_opened_by_external_pause: false,
        external_pause_active: false,
        circuit_reason: None,
        circuit_opened_at_ms: None,
        active_boot_token: Some("boot-live-7700-1".into()),
        last_promotion_rev: Some("rev-1ebc7471a1f8c9be".into()),
        role_event_cursor: 147_349,
        ..DispatchLedger::default()
    };
    legacy
        .consumed_circuit_resets
        .insert("state:human:owner:swarm.task_dispatch.pause".into(), (1_700_000_050_000, 3));
    legacy
        .pending_role_wakes
        .insert("reviewer\ntask\ntask-0399".into(), 147_340);
    for i in 0..400 {
        legacy.tasks.insert(format!("task-{i:04}"), mk_record(i));
    }
    for g in 0..10 {
        let gid = format!("goal-{g:03}");
        legacy.goal_scopes.insert(
            gid.clone(),
            ScopeDispatchRecord {
                role_slots: BTreeMap::new(),
                runs: vec![
                    mk_receipt(PoolScope::Goal, &gid, "pm", 1_700_001_000_000 + g * 100),
                    mk_receipt(PoolScope::Goal, &gid, "pm", 1_700_002_000_000 + g * 100),
                ],
                receipt_emitted: true,
            },
        );
    }
    for t in 0..4 {
        let th = format!("thread-{t:03}");
        legacy.thread_scopes.insert(
            th.clone(),
            ScopeDispatchRecord {
                role_slots: BTreeMap::new(),
                runs: vec![mk_receipt(PoolScope::Thread, &th, "critic", 1_700_003_000_000 + t)],
                receipt_emitted: false,
            },
        );
    }
    for role in ["worker", "reviewer", "pm"] {
        legacy
            .latest_runs
            .insert(role.into(), mk_receipt(PoolScope::Task, "task-0399", role, 1_700_004_000_000));
    }

    let legacy_val = serde_json::to_value(&legacy).unwrap();
    let legacy_bytes = serde_json::to_vec(&legacy_val).unwrap().len();
    assert!(
        legacy_bytes > 1_400_000,
        "expected >1.4 MB legacy state node fixture, got {legacy_bytes} B"
    );
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some(sid.clone()),
                tags: vec!["state".into()],
                body: legacy_val,
                expected_version: None,
            },
        )
        .unwrap();
    let seq_pre_migrate = store.head_seq().unwrap();

    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let cfg = TaskDispatchConfig {
        enabled: true,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let disp = TaskDispatcher::new(store.clone(), spawn.handle(), cfg.clone()).unwrap();

    // First read migrates seamlessly with ZERO data loss and shrinks node to <= 2 KiB.
    let migrated = disp.load_ledger().unwrap();
    assert_eq!(migrated, legacy, "live v1 -> v2 migration must preserve all 400 tasks & metadata");

    let node_after = store.node_get(&sid).unwrap().unwrap();
    let header_bytes = serde_json::to_vec(&node_after.body).unwrap().len();
    assert!(
        header_bytes <= MAX_DISPATCH_STATE_NODE_BYTES,
        "expected header <= {MAX_DISPATCH_STATE_NODE_BYTES} B, got {header_bytes} B: {}",
        node_after.body
    );
    assert_eq!(node_after.body["ledger_format"], json!(2));
    assert_eq!(node_after.body["task_count"], json!(400));
    assert_eq!(node_after.body["parked_count"], json!(2));

    // Per-task entries must write silently (zero table.* SSE spam).
    let migrate_events = store.events_since(seq_pre_migrate, Some(500)).unwrap();
    assert!(
        migrate_events.iter().all(|e| !e.kind.starts_with("table.")),
        "expected zero non-silent {TABLE_TASK_DISPATCH_ENTRIES} events, got {migrate_events:?}"
    );

    // Parked-task projection stays exact for flywheel/UI readers.
    let parked = load_dispatch_parked_tasks(&store, &node_after);
    assert_eq!(parked.len(), 2);
    assert_eq!(parked.get("task-0012").copied().flatten(), legacy.tasks["task-0012"].consumed_circuit_reset_ms);
    assert_eq!(parked.get("task-0077").copied().flatten(), legacy.tasks["task-0077"].consumed_circuit_reset_ms);

    // Idempotency: repeat `load_ledger()` performs zero writes.
    let ver_after = node_after.version;
    let seq_after = store.head_seq().unwrap();
    assert_eq!(disp.load_ledger().unwrap(), legacy);
    assert_eq!(store.node_get(&sid).unwrap().unwrap().version, ver_after);
    assert_eq!(store.head_seq().unwrap(), seq_after);

    // Restart durability: construct a fresh TaskDispatcher over the persisted Store.
    drop(disp);
    drop(spawn);
    let reopened = store;
    let (spawn2, _b2, _r2, _c2) = build_supervisor(reopened.clone(), &root, false);
    let disp2 = TaskDispatcher::new(reopened.clone(), spawn2.handle(), cfg).unwrap();
    assert_eq!(disp2.load_ledger().unwrap(), legacy);

    // 2. Bounded retention & overflow: 1,250 tasks (oldest 5 active/parked/pending/resumable/failing,
    //    60 parked tasks, 20 circuit resets, 3 KiB multi-byte UTF-8 reason) stay <= 2 KiB header and
    //    bounded to MAX_DISPATCH_TASK_RECORDS without dropping any protected entry.
    let mut big = DispatchLedger {
        global_canary_failures: 3,
        circuit_open: true,
        circuit_reason: Some("🔥canary-failure-".repeat(200)),
        circuit_opened_at_ms: Some(1_700_099_000_000),
        active_boot_token: Some("boot-2".into()),
        last_promotion_rev: Some("rev-2".into()),
        role_event_cursor: 999_999,
        ..DispatchLedger::default()
    };
    for r in 0..20 {
        big.consumed_circuit_resets.insert(
            format!("state:agent:lead-{r:02}:swarm.task_dispatch.pause"),
            (1_700_010_000_000 + r * 1_000, (r + 1) as u64),
        );
    }
    for i in 0..1_250 {
        let tid = format!("task-{i:04}");
        let ts = 1_700_000_000_000i64 + (i as i64) * 100;
        let mut rec = TaskDispatchRecord {
            dispatch_attempts: 1,
            last_dispatched_ms: Some(ts),
            submitted_cl: Some(1_000_000 + i as u64),
            ..TaskDispatchRecord::default()
        };
        match i {
            0 => {
                rec.parked = true;
                rec.submitted_cl = None;
                rec.consumed_circuit_reset_ms = Some(ts);
            }
            1 => {
                rec.submitted_cl = None;
                rec.role_slots.insert(
                    "worker#1".into(),
                    RoleSlotState {
                        role: "worker".into(),
                        seat: 1,
                        principal: "agent:w1".into(),
                        active: true,
                        ..RoleSlotState::default()
                    },
                );
            }
            2 => {
                rec.pending_cl = Some("cl/1002".into());
                rec.submitted_cl = None;
            }
            3 => {
                rec.submitted_cl = None;
                rec.role_slots.insert(
                    "worker#1".into(),
                    RoleSlotState {
                        role: "worker".into(),
                        seat: 1,
                        principal: "agent:w3".into(),
                        pending_resume: true,
                        ..RoleSlotState::default()
                    },
                );
            }
            4 => {
                rec.consecutive_failures = 1;
                rec.submitted_cl = None;
            }
            100..=159 => {
                rec.parked = true;
                rec.submitted_cl = None;
            }
            _ => {}
        }
        big.tasks.insert(tid, rec);
    }
    reopened
        .node_put(
            &lead,
            NodePutReq {
                id: Some(sid.clone()),
                tags: vec!["state".into()],
                body: serde_json::to_value(&big).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    let bounded = disp2.load_ledger().unwrap();
    let big_node = reopened.node_get(&sid).unwrap().unwrap();
    let big_header_bytes = serde_json::to_vec(&big_node.body).unwrap().len();
    assert!(
        big_header_bytes <= MAX_DISPATCH_STATE_NODE_BYTES,
        "overflow header must stay <= {MAX_DISPATCH_STATE_NODE_BYTES} B, got {big_header_bytes} B"
    );
    assert_eq!(bounded.tasks.len(), MAX_DISPATCH_TASK_RECORDS);
    for keep in ["task-0000", "task-0001", "task-0002", "task-0003", "task-0004", "task-1249"] {
        assert!(bounded.tasks.contains_key(keep), "protected/newest {keep} must be retained");
    }
    assert!(!bounded.tasks.contains_key("task-0005"), "oldest quiescent task must be evicted");
    assert_eq!(bounded.circuit_reason, big.circuit_reason);
    assert_eq!(bounded.consumed_circuit_resets, big.consumed_circuit_resets);
    assert_eq!(load_dispatch_parked_tasks(&reopened, &big_node).len(), 61);

    // 3. UI/flywheel read-first migration: even before `TaskDispatcher::load_ledger()` runs,
    //    `load_dispatch_parked_tasks` shrinks a legacy inline `v1` state node in place with zero
    //    data loss and stays idempotent on repeat reads.
    reopened
        .node_put(
            &lead,
            NodePutReq {
                id: Some(sid.clone()),
                tags: vec!["state".into()],
                body: serde_json::to_value(&legacy).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
    let v1_node = reopened.node_get(&sid).unwrap().unwrap();
    assert_eq!(load_dispatch_parked_tasks(&reopened, &v1_node).len(), 2);
    let ui_migrated = reopened.node_get(&sid).unwrap().unwrap();
    assert!(serde_json::to_vec(&ui_migrated.body).unwrap().len() <= MAX_DISPATCH_STATE_NODE_BYTES);
    assert_eq!(ui_migrated.body["ledger_format"], json!(2));
    let ui_ver = ui_migrated.version;
    assert_eq!(load_dispatch_parked_tasks(&reopened, &ui_migrated).len(), 2);
    assert_eq!(reopened.node_get(&sid).unwrap().unwrap().version, ui_ver);
    assert_eq!(disp2.load_ledger().unwrap(), legacy);

    // 4. R2 P1-4 + P2-2 regressions:
    //    (a) Admin-seeded `state:agent:lead:swarm.task_dispatch.state` (`owner = "store"`, >200 tasks)
    //        migrates atomically under `"agent:lead"` (zero orphaned `"store"` rows).
    //    (b) A stale concurrent migrator holding `v1_stale` (version before a live `v2` update to early
    //        tasks `task-0001` / `task-0050`) never overwrites a single `v2` row in `task_dispatch_entries`.
    //    (c) `last_unpark_epoch` is preserved on compact `v2` header stubs for flywheel control readers,
    //        and 0-parked `v2` headers (omitted `parked_count`) fast-path `load_dispatch_parked_tasks`.
    let mut legacy_admin = DispatchLedger::default();
    for i in 0..320usize {
        let mut r = TaskDispatchRecord {
            dispatch_attempts: 1,
            ..TaskDispatchRecord::default()
        };
        if i == 1 {
            r.parked = true;
            r.last_error = Some("v1_park".into());
            r.consumed_circuit_reset_ms = Some(500);
            r.last_unpark_epoch = 7;
        }
        legacy_admin.tasks.insert(format!("task-{i:04}"), r);
    }
    let store_admin = Caller::store();
    reopened
        .commit_as(
            &store_admin,
            &[],
            &[
                CommitOp::DeleteNode { id: sid.clone(), actor: "store".into() },
                CommitOp::PutNode {
                    id: Some(sid.clone()),
                    tags: vec!["state".into()],
                    owner: "store".into(),
                    body: serde_json::to_value(&legacy_admin).unwrap(),
                },
            ],
        )
        .unwrap();
    let v1_stale = reopened.node_get(&sid).unwrap().unwrap();
    assert_eq!(v1_stale.owner, "store");
    // Migrate via `load_dispatch_parked_tasks` -> must attribute rows to `agent:lead`, not `store`.
    assert_eq!(load_dispatch_parked_tasks(&reopened, &v1_stale).len(), 1);
    let impromptu_store::StoreReadResult::TableRows(store_rows) = reopened
        .read(impromptu_store::StoreRead::TableQuery {
            table: TABLE_TASK_DISPATCH_ENTRIES.into(),
            query: impromptu_store::TableQuery::new()
                .filter(impromptu_store::Filter::eq("owner", "store"))
                .limit(10),
        })
        .unwrap()
    else {
        panic!("expected TableRows");
    };
    assert!(store_rows.is_empty(), "expected 0 orphaned owner='store' rows, got {}", store_rows.len());
    let after_admin = reopened.node_get(&sid).unwrap().unwrap();
    assert_eq!(after_admin.owner, "store", "creator owner stays 'store' while v2 rows key on state-node principal 'agent:lead'");
    assert_eq!(after_admin.body["ledger_format"], json!(2));
    assert_eq!(after_admin.body["tasks"]["task-0001"]["last_unpark_epoch"], json!(7));
    assert_eq!(load_dispatch_parked_tasks(&reopened, &after_admin).len(), 1);
    assert!(serde_json::to_vec(&after_admin.body).unwrap().len() <= MAX_DISPATCH_STATE_NODE_BYTES);

    // Live `v2` writer unparks `task-0001` (keeps `last_unpark_epoch = 9`) and mutates `task-0050` (both < 200).
    let mut live_v2 = disp2.load_ledger().unwrap();
    assert_eq!(live_v2.tasks.len(), 320);
    assert_eq!(live_v2.tasks["task-0001"].last_unpark_epoch, 7);
    {
        let t1 = live_v2.tasks.get_mut("task-0001").unwrap();
        t1.parked = false;
        t1.last_error = None;
        t1.last_unpark_epoch = 9;
        let t50 = live_v2.tasks.get_mut("task-0050").unwrap();
        t50.dispatch_attempts = 99;
        t50.last_worker = Some("agent:worker-live".into());
    }
    reopened
        .node_put(
            &store_admin,
            NodePutReq {
                id: Some(sid.clone()),
                tags: vec!["state".into()],
                body: serde_json::to_value(&live_v2).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
    let _ = disp2.load_ledger().unwrap();
    let v2_live_node = reopened.node_get(&sid).unwrap().unwrap();
    assert!(v2_live_node.body.get("parked_count").is_none(), "zero parked_count stays omitted");
    assert_eq!(v2_live_node.body["tasks"]["task-0001"]["last_unpark_epoch"], json!(9));
    assert!(load_dispatch_parked_tasks(&reopened, &v2_live_node).is_empty());

    // Now invoke a stale migrator holding the old >200-task `v1_stale` snapshot (old version):
    // its single atomic CAS fails and MUST NOT clobber `task-0001` or `task-0050` in `task_dispatch_entries`.
    let _ = load_dispatch_parked_tasks(&reopened, &v1_stale);
    let post_stale = disp2.load_ledger().unwrap();
    assert!(!post_stale.tasks["task-0001"].parked, "stale migrator must not re-park task-0001");
    assert_eq!(post_stale.tasks["task-0001"].last_unpark_epoch, 9);
    assert_eq!(post_stale.tasks["task-0050"].dispatch_attempts, 99, "stale migrator must not clobber task-0050");
    assert_eq!(post_stale.tasks["task-0050"].last_worker.as_deref(), Some("agent:worker-live"));
}

#[test]
fn typed_tags_only_freeform_tags_never_block_or_alter_dispatch_and_selector_validates() {
    use impromptu_swarm::edges::EDGE_KIND_SUBTASK_OF;
    use impromptu_swarm::task_dispatch::{SwarmDispatchSelector, SwarmDispatchTagSelector};

    let freeform_tags = [
        "personal",
        "cos",
        "brief",
        "urgent",
        "p0",
        "interactive",
        "stalled",
        "escalated",
        "needs_decision",
        "ui",
        "swarm",
        "docs",
        "skills",
    ];
    let store = open_memory_store_with_swarm();
    put_task(&store, "t-untagged", "todo", 2, &[], json!({ "created_ms": 1 }));
    put_task(&store, "t-freeform", "todo", 2, &freeform_tags, json!({ "created_ms": 2 }));
    put_task(&store, "t-cos-ch", "todo", 2, &["personal"], json!({ "channel": "cos", "created_ms": 3 }));
    // Structural & explicit lifecycle holds remain excluded.
    put_task(&store, "t-nd-status", "needs_decision", 0, &[], json!({ "created_ms": 4 }));
    put_task(&store, "t-manual", "todo", 0, &["manual"], json!({ "created_ms": 5 }));
    put_task(&store, "t-parked", "todo", 0, &["parked"], json!({ "created_ms": 6 }));
    put_task(&store, "t-circuit", "todo", 0, &["circuit-open"], json!({ "created_ms": 7 }));
    put_task(&store, "t-superseded", "todo", 0, &["superseded"], json!({ "created_ms": 8 }));
    put_task(&store, "t-pm", "todo", 0, &[], json!({ "owner": "agent:pm-epic", "created_ms": 9 }));
    put_task(&store, "t-parent", "todo", 0, &["task:container"], json!({ "created_ms": 10 }));
    put_task(&store, "t-child", "todo", 2, &["manual"], json!({ "created_ms": 11 }));
    store
        .commit_as(
            &Caller::new("lead"),
            &[],
            &[CommitOp::PutEdge {
                actor: "agent:lead".into(),
                src: "t-child".into(),
                dst: Handle::Node("t-parent".into()),
                kind: Some(EDGE_KIND_SUBTASK_OF.into()),
            }],
        )
        .unwrap();

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 16,
        dev_workspace: Some(SpawnWorkspace { backend: Some("tempdir".into()), ..Default::default() }),
        ..TaskDispatchConfig::default()
    };
    let nodes = store
        .node_query(impromptu_store::NodeQuery { tags: vec!["task".into()], ..Default::default() })
        .unwrap();
    let edges = store.edge_list_kind(None, None, Some(EDGE_KIND_SUBTASK_OF)).unwrap();
    let plan = plan_dispatch_cycle(
        10_000,
        &cfg,
        &nodes,
        &LockIndex::default(),
        &edges,
        &HashSet::new(),
        &DispatchLedger::default(),
    );
    let ids: Vec<&str> = plan.dispatches.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(ids, vec!["t-untagged", "t-freeform", "t-cos-ch"]);
    for d in &plan.dispatches {
        assert_eq!(d.scopes, vec!["**"], "task {} scopes must match untagged", d.task_id);
        assert_eq!(d.model, plan.dispatches[0].model);
        assert_eq!(d.role, plan.dispatches[0].role);
    }

    // Explicit `[swarm.dispatch]` channel and typed `namespace:value` / `namespace:` selectors pass.
    let valid_sel = SwarmDispatchSelector {
        channel: Some("cos".into()),
        channels: vec!["imp::flywheel".into()],
        tags: SwarmDispatchTagSelector {
            all: vec!["exec:swarm".into()],
            any: vec!["channel:cos".into(), "scope:packages/swarm".into()],
            none: vec!["exec:hold".into()],
            prefix: vec!["scope:".into(), "channel:imp::".into()],
        },
    };
    assert!(valid_sel.validate().is_ok(), "{:?}", valid_sel.validate());

    // Bare freeform or malformed tags in `[swarm.dispatch.tags]` fail closed with guidance,
    // including through `TaskDispatchConfig::validate()` and TOML loading.
    for bad in [
        SwarmDispatchTagSelector { all: vec!["personal".into()], ..Default::default() },
        SwarmDispatchTagSelector { any: vec!["cos".into()], ..Default::default() },
        SwarmDispatchTagSelector { none: vec!["urgent".into()], ..Default::default() },
        SwarmDispatchTagSelector { any: vec!["exec:".into()], ..Default::default() },
        SwarmDispatchTagSelector { any: vec![":swarm".into()], ..Default::default() },
        SwarmDispatchTagSelector { any: vec!["exec:bad val".into()], ..Default::default() },
        SwarmDispatchTagSelector { any: vec!["http://example".into()], ..Default::default() },
        SwarmDispatchTagSelector { prefix: vec!["ui".into()], ..Default::default() },
        SwarmDispatchTagSelector { prefix: vec![":foo".into()], ..Default::default() },
    ] {
        let mut bad_cfg = TaskDispatchConfig::default();
        bad_cfg.dispatch.tags = bad.clone();
        let err = bad_cfg.validate().expect_err(&format!("expected error for {bad:?}"));
        assert!(err.contains("swarm.dispatch.tags"), "err={err}");
        assert!(err.contains("exec:") || err.contains("exec:swarm"), "err={err}");
        assert!(err.contains("scope:"), "err={err}");
    }
    let td = TempDir::new().unwrap();
    let cfg_path = td.path().join("bad.toml");
    std::fs::write(
        &cfg_path,
        "[swarm.task_dispatch]\nenabled = true\n[swarm.dispatch.tags]\nany = [\"personal\"]\n",
    )
    .unwrap();
    let toml_err = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap_err();
    assert!(toml_err.contains("namespace:value") && toml_err.contains("exec:swarm"), "{toml_err}");
}

#[tokio::test]
async fn typed_tags_only_scope_locking_and_worker_actor_forwarding_ignore_freeform_tags() {
    use impromptu_swarm::task_dispatch::extract_task_file_scopes_in_repo;

    let repo = TempDir::new().unwrap();
    for rel in ["packages/swarm", "tools/verify", "ui", "vendor/packages/swarm", "vendor/cos"] {
        std::fs::create_dir_all(repo.path().join(rel)).unwrap();
    }
    let store = open_memory_store_with_swarm();
    put_task(
        &store,
        "t-explicit",
        "todo",
        1,
        &["swarm", "ui", "verifiers", "cos", "personal", "docs", "skills"],
        json!({ "file_scopes": ["clients/web/src/brief_rpc.rs"] }),
    );
    let explicit = store.node_get("t-explicit").unwrap().unwrap();
    assert_eq!(extract_task_file_scopes(&explicit), vec!["clients/web/src/brief_rpc.rs"]);
    assert_eq!(
        extract_task_file_scopes_in_repo(&explicit, Some(repo.path())),
        vec!["clients/web/src/brief_rpc.rs"]
    );

    // Direct `Node` carrying glob `scope:packages/swarm/**` locks strictly `["packages/swarm/**"]`.
    let glob_node = impromptu_store::Node {
        id: "t-glob".into(),
        version: 1,
        tags: vec![
            "task".into(),
            "status:todo".into(),
            "scope:packages/swarm/**".into(),
            "ui".into(),
            "verifiers".into(),
        ],
        owner: "agent:lead".into(),
        body: json!({ "status": "todo" }),
        updated_at: 1,
        deleted: false,
    };
    assert_eq!(extract_task_file_scopes(&glob_node), vec!["packages/swarm/**"]);

    // Freeform-only task falls back conservatively to `["**"]`.
    put_task(&store, "t-free-only", "todo", 2, &["ui", "swarm", "cos", "personal"], json!({}));
    let free_only = store.node_get("t-free-only").unwrap().unwrap();
    assert_eq!(extract_task_file_scopes(&free_only), vec!["**"]);
    assert_eq!(extract_task_file_scopes_in_repo(&free_only, Some(repo.path())), vec!["**"]);

    // Spawned worker actor node carries zero copied freeform task tags, preserving typed `scope:*`.
    let spawn_store = open_memory_store_with_swarm();
    let (spawn, _bridge, remote, _ctx) = build_supervisor(spawn_store.clone(), &repo, false);
    put_task(
        &spawn_store,
        "t-fwd",
        "todo",
        1,
        &[
            "scope:packages/swarm",
            "scope:viewport",
            "ui",
            "swarm",
            "personal",
            "cos",
            "urgent",
            "source:human_feedback",
        ],
        json!({ "file_scopes": ["packages/swarm/src/task_dispatch.rs"] }),
    );
    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 1,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(spawn_store.clone(), spawn.handle(), cfg).unwrap();
    let rep = dispatcher.run_once().await.unwrap();
    assert_eq!(rep.dispatched.len(), 1, "{rep:?}");
    let spawned = remote.spawned.lock().unwrap().clone();
    assert!(spawned[0].tags.contains(&"scope:packages/swarm".to_string()), "{:?}", spawned[0].tags);
    assert!(spawned[0].tags.contains(&"scope:viewport".to_string()), "{:?}", spawned[0].tags);
    let actor = spawn_store
        .node_get(&format!("agent:{}", rep.dispatched[0].worker_id))
        .unwrap()
        .expect("spawned worker actor node");
    assert!(actor.has_tag("scope:packages/swarm"), "{:?}", actor.tags);
    assert!(actor.has_tag("scope:viewport"), "{:?}", actor.tags);
    for forbidden in ["ui", "swarm", "personal", "cos", "urgent", "source:human_feedback"] {
        assert!(!spawned[0].tags.iter().any(|t| t == forbidden), "spec leaked {forbidden}: {:?}", spawned[0].tags);
        assert!(!actor.has_tag(forbidden), "actor leaked {forbidden}: {:?}", actor.tags);
    }
}

#[tokio::test]
async fn submitted_change_unlock_requires_promoted_and_human_wait_gating() {
    use impromptu_swarm::{node_readiness, status_of, PARKED_STAGE_STOPPED, TAG_PARKED};

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let lead = Caller::new("lead");
    let add_dep = |dep: &str, prereq: &str| {
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutEdge {
                    actor: lead.principal.clone(),
                    src: dep.into(),
                    dst: Handle::Node(prereq.into()),
                    kind: Some(EDGE_KIND_DEPENDS_ON.into()),
                }],
            )
            .unwrap();
    };

    put_task(&store, "t-a", "approved", 1, &[], json!({ "file_scopes": ["packages/a/**"] }));
    put_task(&store, "t-b", "todo", 1, &[], json!({ "file_scopes": ["packages/b/**"] }));
    put_task(
        &store,
        "t-c",
        "todo",
        1,
        &["requires:promoted"],
        json!({ "file_scopes": ["packages/c/**"] }),
    );
    put_task(
        &store,
        "t-b-wait",
        "todo",
        1,
        &["waiting:human:alice"],
        json!({ "file_scopes": ["packages/d/**"] }),
    );
    put_task(
        &store,
        "t-b-manual",
        "todo",
        1,
        &["manual"],
        json!({ "file_scopes": ["packages/e/**"] }),
    );
    put_task(
        &store,
        "t-b-overlap",
        "todo",
        1,
        &[],
        json!({ "file_scopes": ["packages/a/sub.rs"] }),
    );
    put_task(
        &store,
        "t-b-blk",
        "blocked",
        2,
        &[],
        json!({
            "blocked_kind": "dependency",
            "blocked_reason": "waiting on t-a",
            "file_scopes": ["packages/f/**"],
        }),
    );
    put_task(
        &store,
        "t-c-blk",
        "blocked",
        2,
        &["requires:promoted"],
        json!({
            "blocked_kind": "dependency",
            "blocked_reason": "waiting on t-a",
            "file_scopes": ["packages/g/**"],
        }),
    );
    put_task(
        &store,
        "t-b-blk-wait",
        "blocked",
        2,
        &["waiting:human:alice"],
        json!({
            "blocked_kind": "dependency",
            "blocked_reason": "waiting on t-a",
            "file_scopes": ["packages/h/**"],
        }),
    );
    put_task(
        &store,
        "t-b-stopped",
        "blocked",
        2,
        &[],
        json!({
            "blocked_kind": "dependency",
            "parked_stage": PARKED_STAGE_STOPPED,
            "file_scopes": ["packages/i/**"],
        }),
    );
    for dep in [
        "t-b",
        "t-c",
        "t-b-wait",
        "t-b-manual",
        "t-b-overlap",
        "t-b-blk",
        "t-c-blk",
        "t-b-blk-wait",
        "t-b-stopped",
    ] {
        add_dep(dep, "t-a");
    }

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 8,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        auto_promote_approved: false,
        ..TaskDispatchConfig::default()
    };
    let plan_now = || {
        let nodes = store
            .node_query(impromptu_store::NodeQuery {
                tags: vec!["task".into()],
                ..Default::default()
            })
            .unwrap();
        let edges = store.edge_list_kind(None, None, Some(EDGE_KIND_DEPENDS_ON)).unwrap();
        plan_dispatch_cycle(
            10_000,
            &cfg,
            &nodes,
            &LockIndex::default(),
            &edges,
            &HashSet::new(),
            &DispatchLedger::default(),
        )
    };

    // Approved without submitted_change blocks both t-b and t-c.
    assert!(!node_readiness(&store, "t-b").unwrap().ready);
    assert!(!node_readiness(&store, "t-c").unwrap().ready);
    let p0 = plan_now();
    assert!(p0.dispatches.is_empty(), "{p0:?}");
    assert!(p0.deferred_blocked.contains(&"t-b".to_string()));
    assert!(p0.deferred_blocked.contains(&"t-c".to_string()));

    // Record submitted_change on approved t-a.
    put_task(
        &store,
        "t-a",
        "approved",
        1,
        &[],
        json!({ "file_scopes": ["packages/a/**"], "submitted_change": 9001 }),
    );
    assert!(node_readiness(&store, "t-b").unwrap().ready);
    assert!(!node_readiness(&store, "t-c").unwrap().ready);
    let p1 = plan_now();
    let ids1: Vec<&str> = p1.dispatches.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(ids1, vec!["t-b"], "only t-b should plan (skipping human wait/manual/promoted/lock)");
    assert_eq!(p1.deferred_blocked, vec!["t-c".to_string()]);
    assert_eq!(p1.deferred_lock_conflicts, vec!["t-b-overlap".to_string()]);

    // Parked or blocked rollback re-blocks t-b cleanly.
    put_task(
        &store,
        "t-a",
        "approved",
        1,
        &[TAG_PARKED],
        json!({ "file_scopes": ["packages/a/**"], "submitted_change": 9001 }),
    );
    assert!(!node_readiness(&store, "t-b").unwrap().ready);
    assert!(plan_now().dispatches.is_empty());
    put_task(
        &store,
        "t-a",
        "blocked",
        1,
        &[],
        json!({
            "file_scopes": ["packages/a/**"],
            "submitted_change": 9001,
            "required_approvals": 0,
        }),
    );
    assert!(!node_readiness(&store, "t-b").unwrap().ready);
    assert!(plan_now().dispatches.is_empty());

    // Restore approved + submitted_change and run boot sweep: auto-unblocks t-b-blk & dispatches
    // t-b + t-b-blk, retains waiting:human:alice without dispatching t-b-blk-wait, holds t-c-blk
    // and user-stopped t-b-stopped in blocked.
    put_task(
        &store,
        "t-a",
        "approved",
        1,
        &[],
        json!({ "file_scopes": ["packages/a/**"], "submitted_change": 9001 }),
    );
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();
    let rep = dispatcher.run_once_at(10_000).await.unwrap();
    let mut got: Vec<&str> = rep.dispatched.iter().map(|d| d.task_id.as_str()).collect();
    got.sort();
    assert_eq!(got, vec!["t-b", "t-b-blk"], "rep={rep:?}");
    let c_blk = store.node_get("t-c-blk").unwrap().unwrap();
    assert_eq!(status_of(&c_blk.tags, &c_blk.body).as_deref(), Some("blocked"));
    let stopped = store.node_get("t-b-stopped").unwrap().unwrap();
    assert_eq!(status_of(&stopped.tags, &stopped.body).as_deref(), Some("blocked"));
    let blk_wait = store.node_get("t-b-blk-wait").unwrap().unwrap();
    assert_eq!(status_of(&blk_wait.tags, &blk_wait.body).as_deref(), Some("todo"));
    assert!(blk_wait.has_tag("waiting:human:alice"));
    // Valid depends_on edges are never deleted when auto-unblocking.
    assert_eq!(
        store.edge_list_kind(Some("t-b-blk"), None, Some(EDGE_KIND_DEPENDS_ON)).unwrap().len(),
        1
    );
    // Strict task-prereq predicate rejects archived tasks even for code dependents.
    put_task(&store, "t-arch", "archived", 1, &[], json!({ "submitted_change": 9002 }));
    let arch_node = store.node_get("t-arch").unwrap().unwrap();
    assert!(!impromptu_swarm::is_task_prereq_resolved(&arch_node, false));
    spawn.handle().shutdown_all().await;
}

struct MutableResourceProbe {
    snap: Mutex<impromptu_swarm::ResourceSnapshot>,
}

impl MutableResourceProbe {
    fn healthy() -> Arc<Self> {
        let gib = 1_024 * 1_024 * 1_024;
        Arc::new(Self {
            snap: Mutex::new(impromptu_swarm::ResourceSnapshot {
                free_disk_bytes: Some(8 * gib),
                free_mem_bytes: Some(8 * gib),
                probe_error: None,
            }),
        })
    }

    fn set(&self, disk_mib: Option<u64>, mem_mib: Option<u64>, probe_error: Option<&str>) {
        let mib = 1_024 * 1_024;
        *self.snap.lock().unwrap() = impromptu_swarm::ResourceSnapshot {
            free_disk_bytes: disk_mib.map(|v| v * mib),
            free_mem_bytes: mem_mib.map(|v| v * mib),
            probe_error: probe_error.map(str::to_string),
        };
    }
}

impl impromptu_swarm::ResourceProbe for MutableResourceProbe {
    fn sample(&self, _state_dir: Option<&std::path::Path>) -> impromptu_swarm::ResourceSnapshot {
        self.snap.lock().unwrap().clone()
    }
}

fn add_depends_on_edge(store: &Store, caller: &Caller, dep: &str, prereq: &str) {
    store
        .commit_as(
            caller,
            &[],
            &[CommitOp::PutEdge {
                actor: caller.principal.clone(),
                src: dep.into(),
                dst: Handle::Node(prereq.into()),
                kind: Some(EDGE_KIND_DEPENDS_ON.into()),
            }],
        )
        .unwrap();
}

fn dag_reconcile_events(store: &Store) -> Vec<impromptu_store::StoreEvent> {
    let mut out = Vec::new();
    let mut cursor = 0u64;
    loop {
        let batch = store.events_since(cursor, Some(512)).unwrap();
        if batch.is_empty() {
            break;
        }
        for ev in &batch {
            cursor = cursor.max(ev.seq);
            if ev.kind == impromptu_swarm::EVENT_DAG_RECONCILE {
                out.push(ev.clone());
            }
        }
        if batch.len() < 512 {
            break;
        }
    }
    out
}

#[tokio::test]
async fn dag_reconcile_boot_restart_recovers_orphans_and_waits_for_persisted_children() {
    use impromptu_swarm::{
        actor_upsert_host_spawn, status_of, ActorUpsertReq, DagReconcileConfig,
        DagReconcileReason, PoolBinding, RoleLifecycle, RolePoolConfig,
    };

    // Part A: Fresh supervisor restart recovers interrupted + workerless `in_progress` and
    // orphaned `in_review` tasks, auto-unblocks satisfied `blocked_kind == "dependency"` leaves,
    // and leaves external/owner/needs_decision holds untouched.
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let lead = Caller::new("lead");
    let probe = MutableResourceProbe::healthy();
    let mut cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 8,
        max_consecutive_failures: 1,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        auto_promote_approved: false,
        ..TaskDispatchConfig::default()
    };
    cfg.pools.insert(
        "reviewer".into(),
        RolePoolConfig {
            lifecycle: RoleLifecycle::Scoped,
            binding: PoolBinding::TaskReview,
            max_concurrent: Some(4),
            ..RolePoolConfig::default()
        },
    );

    put_task(&store, "t-ip", "todo", 1, &[], json!({ "file_scopes": ["packages/ip/**"] }));
    put_task(
        &store,
        "t-ir-active",
        "in_review",
        1,
        &[],
        json!({ "file_scopes": ["packages/ir1/**"], "pending_change": "101" }),
    );
    let (spawn1, _bridge1, _remote1, _ctx1) = build_supervisor(store.clone(), &root, false);
    let d1 = TaskDispatcher::new(store.clone(), spawn1.handle(), cfg.clone())
        .unwrap()
        .with_resource_probe(probe.clone());
    let r1 = d1.run_once_at(1_000).await.unwrap();
    assert_eq!(r1.dispatched.len(), 1);
    assert!(r1.role_dispatched.iter().any(|d| d.scope_id == "t-ir-active"));
    spawn1.handle().shutdown_all().await;

    // Seed offline-created workerless orphan, unassigned in_review, satisfied dep-blocked leaf,
    // and non-dependency holds before restarting.
    put_task(
        &store,
        "t-ip-workerless",
        "in_progress",
        1,
        &[],
        json!({ "auto_dispatched": true, "file_scopes": ["packages/ip2/**"] }),
    );
    put_task(
        &store,
        "t-ir-new",
        "in_review",
        1,
        &[],
        json!({ "file_scopes": ["packages/ir2/**"], "pending_change": "102" }),
    );
    put_task(
        &store,
        "t-up",
        "approved",
        1,
        &[],
        json!({ "file_scopes": ["packages/up/**"], "submitted_change": "abc123" }),
    );
    put_task(
        &store,
        "t-dep-ok",
        "blocked",
        1,
        &[],
        json!({ "blocked_kind": "dependency", "file_scopes": ["packages/dep/**"] }),
    );
    add_depends_on_edge(&store, &lead, "t-dep-ok", "t-up");
    put_task(
        &store,
        "t-ext",
        "blocked",
        1,
        &[],
        json!({ "blocked_kind": "external", "file_scopes": ["packages/ext/**"] }),
    );
    put_task(
        &store,
        "t-owner",
        "blocked",
        1,
        &[],
        json!({ "blocked_kind": "owner", "file_scopes": ["packages/own/**"] }),
    );
    put_task(
        &store,
        "t-dec",
        "needs_decision",
        1,
        &[],
        json!({ "file_scopes": ["packages/dec/**"] }),
    );

    let (spawn2, _bridge2, _remote2, _ctx2) = build_supervisor(store.clone(), &root, false);
    let d2 = TaskDispatcher::new(store.clone(), spawn2.handle(), cfg)
        .unwrap()
        .with_resource_probe(probe);
    let r2 = d2.run_once_at(2_000).await.unwrap();
    assert!(r2.failed.is_empty() && r2.circuit_opened.is_empty(), "r2={r2:?}");
    let mut disp_ids: Vec<&str> = r2.dispatched.iter().map(|d| d.task_id.as_str()).collect();
    disp_ids.sort();
    assert_eq!(disp_ids, vec!["t-dep-ok", "t-ip", "t-ip-workerless"], "r2={r2:?}");
    let sum = r2.dag_reconcile.clone().expect("boot reconcile summary");
    assert_eq!(sum.trigger, DagReconcileReason::Boot);
    assert_eq!(sum.unblocked, vec!["t-dep-ok"]);
    assert_eq!(sum.recovered_in_progress, vec!["t-ip", "t-ip-workerless"]);
    assert_eq!(sum.recovered_in_review, vec!["t-ir-active", "t-ir-new"]);
    assert!(!sum.wake_emitted, "clean DAG must not wake lead: {sum:?}");
    assert_eq!(d2.last_dag_reconcile_summary(), Some(sum));
    for (id, want) in [("t-ext", "blocked"), ("t-owner", "blocked"), ("t-dec", "needs_decision")] {
        let n = store.node_get(id).unwrap().unwrap();
        assert_eq!(status_of(&n.tags, &n.body).as_deref(), Some(want), "{id}");
    }
    spawn2.handle().shutdown_all().await;

    // Part B: ActorBridge waits for `reconcile_persisted_children_on_boot` before launching
    // `TaskDispatcher`'s immediate boot sweep.
    struct GatedStandingRemote {
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
        order: Mutex<Vec<String>>,
    }
    #[async_trait]
    impl RemoteTransport for GatedStandingRemote {
        fn schemes(&self) -> &[&str] {
            &["mock"]
        }
        async fn spawn(&self, _parent: &str, spec: &ChildSpec) -> Result<RemoteHandle, String> {
            if spec.principal == "perm-keeper" {
                self.entered.notify_one();
                self.release.notified().await;
            }
            self.order.lock().unwrap().push(spec.principal.clone());
            Ok(RemoteHandle { endpoint: format!("mock://{}", spec.principal), metadata: json!({}) })
        }
        async fn send(&self, _: &str, _: &RemoteHandle, _: Event) -> Result<(), String> {
            Ok(())
        }
        async fn stop(&self, _: &str, _: &RemoteHandle, _: Duration) -> Result<(), String> {
            Ok(())
        }
    }

    let root_b = TempDir::new().unwrap();
    let store_b = open_memory_store_with_swarm();
    actor_upsert_host_spawn(
        &store_b,
        &Caller::new("perm-keeper"),
        ActorUpsertReq {
            id: Some("perm-keeper".into()),
            tags: vec!["standing".into()],
            spec: Some(json!({ "role": "worker", "keep_alive": true, "target_scheme": "mock" })),
            meta: Some(json!({ "parent_agent_id": "agent:lead" })),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
    put_task(&store_b, "t-boot-up", "done", 1, &[], json!({ "file_scopes": ["a.rs"] }));
    put_task(
        &store_b,
        "t-boot-blk",
        "blocked",
        1,
        &[],
        json!({ "blocked_kind": "dependency", "file_scopes": ["b.rs"] }),
    );
    add_depends_on_edge(&store_b, &lead, "t-boot-blk", "t-boot-up");

    let gated = Arc::new(GatedStandingRemote {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
        order: Mutex::new(Vec::new()),
    });
    let entered_fut = gated.entered.notified();
    let spawn_b = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: true,
        cwd: root_b.path().to_path_buf(),
        default_scheme: "mock".into(),
        state_dir: Some(root_b.path().join("spawn_state")),
        remotes: vec![gated.clone()],
        ..SpawnConfig::default()
    });
    let mut ab_cfg = ActorBridgeConfig::new(support::wrap_test_store(store_b.clone()), spawn_b.handle()).with_store_host(support::test_swarm_store_host());
    ab_cfg.poll_control_events = true;
    let td_cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 2,
        poll_interval_secs: 60,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        auto_promote_approved: false,
        dag_reconcile: DagReconcileConfig {
            interval_secs: 300,
            min_free_disk_mib: 0,
            min_free_mem_mib: 0,
            ..DagReconcileConfig::default()
        },
        ..TaskDispatchConfig::default()
    };
    let bridge_b = ActorBridge::new(ab_cfg).with_task_dispatcher(td_cfg);
    let mut ctx_b = Context::default();
    ctx_b.install(&spawn_b).unwrap();
    ctx_b.install(&bridge_b).unwrap();
    let stop_b = ctx_b.cancel.child_token();
    let inbox_b = impromptu_core::EventQueue::default();
    let mut bg_b = tokio::task::JoinSet::new();
    ctx_b.spawn_sources(&inbox_b, &stop_b, &mut bg_b);

    tokio::time::timeout(Duration::from_secs(5), entered_fut)
        .await
        .expect("persisted standing child restart started");
    tokio::time::sleep(Duration::from_millis(120)).await;
    let mid = store_b.node_get("t-boot-blk").unwrap().unwrap();
    assert_eq!(
        status_of(&mid.tags, &mid.body).as_deref(),
        Some("blocked"),
        "dispatcher boot sweep must wait for persisted-child reconcile"
    );
    gated.release.notify_one();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let cur = store_b.node_get("t-boot-blk").unwrap().unwrap();
        // The claim commit marks `t-boot-blk` `in_progress` before `RemoteTransport::spawn` runs,
        // so wait for both the claim and the worker spawn call before inspecting `order`.
        if status_of(&cur.tags, &cur.body).as_deref() == Some("in_progress")
            && gated.order.lock().unwrap().len() >= 2
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out awaiting boot DAG dispatch: status={:?} order={:?}",
            status_of(&cur.tags, &cur.body),
            gated.order.lock().unwrap().clone(),
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let order = gated.order.lock().unwrap().clone();
    assert_eq!(order.first().map(String::as_str), Some("perm-keeper"), "order={order:?}");
    assert_eq!(order.len(), 2, "order={order:?}");
    stop_b.cancel();
    bg_b.abort_all();
    spawn_b.handle().shutdown_all().await;
}

#[tokio::test]
async fn dag_reconcile_pause_circuit_pool_and_multi_user_recovery() {
    use impromptu_store::{NodeQuery, DEFAULT_HUMAN_PRINCIPAL};
    use impromptu_swarm::role_pool::{
        RolePoolControlState, RolePoolStopEntry, STATE_ROLE_POOL_STOPPED_NODE_ID,
    };
    use impromptu_swarm::task_dispatch::{POLICY_TASK_DISPATCH_PAUSE, TAG_KIND_POLICY};
    use impromptu_swarm::{status_of, DagReconcileReason};
    use std::collections::BTreeMap;

    // MultiUser Store: pause via policy:swarm.task_dispatch.pause, resume, canary circuit trip +
    // reset, and full zero-`human:owner` audit.
    let root = TempDir::new().unwrap();
    let store = in_memory_store();
    store.install_hook_plugin(&Swarm::default()).unwrap();
    let alice = Caller::human("alice").unwrap();
    let lead = Caller::new("agent:lead");
    let probe = MutableResourceProbe::healthy();
    let set_pause = |body: Value| {
        store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some(POLICY_TASK_DISPATCH_PAUSE.into()),
                    tags: vec![TAG_KIND_POLICY.into()],
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    };

    put_task(&store, "t-up", "done", 1, &[], json!({ "file_scopes": ["up.rs"] }));
    put_task(
        &store,
        "t-blk",
        "blocked",
        1,
        &[],
        json!({ "blocked_kind": "dependency", "file_scopes": ["b1.rs"] }),
    );
    add_depends_on_edge(&store, &lead, "t-blk", "t-up");
    // Already-submitted blocked card must NOT be bounced to todo; it surfaces as a bottleneck.
    put_task(
        &store,
        "t-landed",
        "blocked",
        1,
        &[],
        json!({
            "blocked_kind": "dependency",
            "submitted_change": 777,
            "file_scopes": ["landed.rs"],
        }),
    );
    put_task(
        &store,
        "t-alice-wait",
        "todo",
        1,
        &["waiting:human:alice"],
        json!({ "file_scopes": ["wait.rs"] }),
    );
    set_pause(json!({ "paused": true, "reason": "maintenance" }));

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        auto_promote_approved: false,
        ..TaskDispatchConfig::default()
    };
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let disp = TaskDispatcher::new(store.clone(), spawn.handle(), cfg.clone())
        .unwrap()
        .with_resource_probe(probe.clone());

    // 1. Boot while paused: 0 unblocks, 0 dispatches, 0 wakes.
    let r_paused = disp.run_once_at(1_000).await.unwrap();
    assert!(r_paused.dispatched.is_empty());
    let s_paused = r_paused.dag_reconcile.unwrap();
    assert_eq!(s_paused.trigger, DagReconcileReason::Boot);
    assert!(s_paused.unblocked.is_empty());
    assert!(!s_paused.wake_emitted);
    assert_eq!(s_paused.wake_suppressed_reason.as_deref(), Some("paused"));
    assert_eq!(
        status_of(&store.node_get("t-blk").unwrap().unwrap().tags, &json!({})).as_deref(),
        Some("blocked")
    );

    // 2. Clear pause 500ms later (well before 300s interval): immediate PauseRecovery.
    set_pause(json!({ "paused": false }));
    let r_resume = disp.run_once_at(1_500).await.unwrap();
    let s_resume = r_resume.dag_reconcile.unwrap();
    assert_eq!(s_resume.trigger, DagReconcileReason::PauseRecovery);
    assert_eq!(s_resume.unblocked, vec!["t-blk"]);
    assert_eq!(r_resume.dispatched.len(), 1);
    assert_eq!(r_resume.dispatched[0].task_id, "t-blk");
    assert!(s_resume.wake_emitted);
    assert_eq!(s_resume.bottlenecks_by_kind.get("blocked_submitted"), Some(&1));
    assert_eq!(
        status_of(&store.node_get("t-landed").unwrap().unwrap().tags, &json!({})).as_deref(),
        Some("blocked")
    );
    assert_eq!(dag_reconcile_events(&store).len(), 1);

    // 3. Open internal canary circuit breaker: holds non-P0 t-p1 and suppresses wakes.
    let sid = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    let mut led = disp.load_ledger().unwrap();
    led.circuit_open = true;
    led.circuit_opened_by_external_pause = false;
    led.external_pause_active = false;
    led.circuit_reason = Some("canary failed".into());
    led.circuit_opened_at_ms = Some(2_000);
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some(sid),
                tags: vec!["state".into()],
                body: serde_json::to_value(&led).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
    put_task(
        &store,
        "t-p1",
        "blocked",
        1,
        &[],
        json!({ "blocked_kind": "dependency", "file_scopes": ["p1.rs"] }),
    );
    add_depends_on_edge(&store, &lead, "t-p1", "t-up");
    let r_open = disp.run_once_at(302_000).await.unwrap();
    assert!(r_open.dispatched.is_empty());
    let s_open = r_open.dag_reconcile.unwrap();
    assert!(s_open.unblocked.is_empty());
    assert!(!s_open.wake_emitted);
    assert_eq!(s_open.wake_suppressed_reason.as_deref(), Some("circuit_open"));

    // 4. Reset circuit breaker: immediate CircuitRecovery (even inside 3600s cooldown).
    set_pause(json!({ "paused": false, "reset_circuit": true }));
    let r_closed = disp.run_once_at(303_000).await.unwrap();
    let s_closed = r_closed.dag_reconcile.unwrap();
    assert_eq!(s_closed.trigger, DagReconcileReason::CircuitRecovery);
    assert_eq!(s_closed.unblocked, vec!["t-p1"]);
    assert_eq!(r_closed.dispatched.len(), 1);
    assert_eq!(r_closed.dispatched[0].task_id, "t-p1");
    assert!(s_closed.wake_emitted);
    assert_eq!(dag_reconcile_events(&store).len(), 2);

    // Zero `human:owner` artifacts on the MultiUser Store.
    for n in store.node_query(NodeQuery::default()).unwrap() {
        assert!(!n.id.contains(DEFAULT_HUMAN_PRINCIPAL) && n.owner != DEFAULT_HUMAN_PRINCIPAL, "{n:?}");
        assert!(!n.tags.iter().any(|t| t.contains(DEFAULT_HUMAN_PRINCIPAL)), "{n:?}");
    }
    for e in store.edge_list(None, None).unwrap() {
        assert!(!e.src.contains(DEFAULT_HUMAN_PRINCIPAL) && !e.dst.contains(DEFAULT_HUMAN_PRINCIPAL));
    }
    for ev in store.events_since(0, Some(512)).unwrap() {
        assert_ne!(ev.actor, DEFAULT_HUMAN_PRINCIPAL, "{ev:?}");
        assert!(!ev.target.contains(DEFAULT_HUMAN_PRINCIPAL), "{ev:?}");
    }
    spawn.handle().shutdown_all().await;

    // 5. Pool stop -> resume triggers PoolRecovery on SingleUser Store.
    let root_p = TempDir::new().unwrap();
    let store_p = open_memory_store_with_swarm();
    let owner = Caller::human("owner").unwrap();
    let ctrl = RolePoolControlState {
        stopped: BTreeMap::from([(
            "worker".into(),
            RolePoolStopEntry { reason: Some("drain".into()), stopped_at_ms: 100, stopped_by: None },
        )]),
        ..Default::default()
    };
    store_p
        .node_put(
            &owner,
            NodePutReq {
                id: Some(STATE_ROLE_POOL_STOPPED_NODE_ID.into()),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ctrl).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
    put_task(&store_p, "t-pool", "todo", 1, &[], json!({ "file_scopes": ["pool.rs"] }));
    let (spawn_p, _bp, _rp, _cp) = build_supervisor(store_p.clone(), &root_p, false);
    let dp = TaskDispatcher::new(store_p.clone(), spawn_p.handle(), cfg)
        .unwrap()
        .with_resource_probe(probe);
    let rp1 = dp.run_once_at(1_000).await.unwrap();
    assert!(rp1.dispatched.is_empty());
    assert_eq!(rp1.dag_reconcile.unwrap().wake_suppressed_reason.as_deref(), Some("saturated"));
    store_p.node_delete(&owner, STATE_ROLE_POOL_STOPPED_NODE_ID, None).unwrap();
    let rp2 = dp.run_once_at(2_000).await.unwrap();
    assert_eq!(rp2.dag_reconcile.unwrap().trigger, DagReconcileReason::PoolRecovery);
    assert_eq!(rp2.dispatched.len(), 1);
    spawn_p.handle().shutdown_all().await;
}

#[tokio::test]
async fn dag_reconcile_enospc_memory_and_quota_recovery_and_admission_caps() {
    use impromptu_swarm::{
        status_of, BucketScaleEntry, DagReconcileReason, PoolBinding, QuotaScalePhase,
        QuotaScaleState, RoleLifecycle, RolePoolConfig,
    };
    use std::collections::BTreeMap;

    // 1. Low disk/memory probe blocks admission; run_loop wakes immediately once headroom returns.
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let lead = Caller::new("lead");
    let probe = MutableResourceProbe::healthy();
    probe.set(Some(64), Some(128), None);
    put_task(&store, "t-done", "done", 1, &[], json!({ "file_scopes": ["d.rs"] }));
    put_task(&store, "t-ready", "todo", 1, &[], json!({ "file_scopes": ["r.rs"] }));
    put_task(
        &store,
        "t-blk",
        "blocked",
        1,
        &[],
        json!({ "blocked_kind": "dependency", "file_scopes": ["b.rs"] }),
    );
    add_depends_on_edge(&store, &lead, "t-blk", "t-done");
    put_task(
        &store,
        "t-stuck",
        "blocked",
        2,
        &[],
        json!({ "blocked_kind": "external", "submitted_change": 555, "file_scopes": ["s.rs"] }),
    );

    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        poll_interval_secs: 60,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        auto_promote_approved: false,
        ..TaskDispatchConfig::default()
    };
    let disp = TaskDispatcher::new(store.clone(), spawn.handle(), cfg)
        .unwrap()
        .with_resource_probe(probe.clone());
    let stop = tokio_util::sync::CancellationToken::new();
    let d_bg = disp.clone();
    let stop_bg = stop.clone();
    let loop_h = tokio::spawn(async move { d_bg.run_loop(stop_bg).await });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while disp.last_dag_reconcile_summary().is_none() {
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for boot sweep");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let boot_sum = disp.last_dag_reconcile_summary().unwrap();
    assert_eq!(boot_sum.wake_suppressed_reason.as_deref(), Some("resource_blocked"));
    assert!(boot_sum.unblocked.is_empty() && boot_sum.dispatched_count == 0);
    assert!(dag_reconcile_events(&store).is_empty());
    assert_eq!(
        status_of(&store.node_get("t-blk").unwrap().unwrap().tags, &json!({})).as_deref(),
        Some("blocked")
    );

    // Restore disk & memory: run_loop recovers immediately without waiting 60s poll_interval_secs.
    probe.set(Some(4_096), Some(4_096), None);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if disp
            .last_dag_reconcile_summary()
            .is_some_and(|s| s.trigger == DagReconcileReason::ResourceRecovery)
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for ResourceRecovery");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    stop.cancel();
    loop_h.await.unwrap();
    let rec_sum = disp.last_dag_reconcile_summary().unwrap();
    assert_eq!(rec_sum.unblocked, vec!["t-blk"]);
    assert_eq!(rec_sum.dispatched_count, 2);
    assert!(rec_sum.wake_emitted);
    assert_eq!(dag_reconcile_events(&store).len(), 1);
    spawn.handle().shutdown_all().await;

    // 2. Spawn-time ENOSPC defers without failure/circuit/spin and triggers ResourceRecovery.
    let store2 = open_memory_store_with_swarm();
    put_task(&store2, "t-eno", "todo", 1, &[], json!({ "file_scopes": ["eno.rs"] }));
    put_task(
        &store2,
        "t-eno-hold",
        "blocked",
        2,
        &[],
        json!({ "blocked_kind": "external", "submitted_change": 556, "file_scopes": ["h.rs"] }),
    );
    let remote2 = Arc::new(VetoingRemote {
        fail_err: Mutex::new(Some("No space left on device (os error 28)".into())),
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
    ctx2.install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store2.clone()), spawn2.handle()).with_store_host(support::test_swarm_store_host())))
        .unwrap();
    let d2 = TaskDispatcher::new(
        store2.clone(),
        spawn2.handle(),
        TaskDispatchConfig {
            enabled: true,
            max_concurrent_tasks: 3,
            max_consecutive_failures: 1,
            poll_interval_secs: 60,
            worker_target_scheme: "mock".into(),
            dev_workspace: None,
            auto_promote_approved: false,
            ..TaskDispatchConfig::default()
        },
    )
    .unwrap()
    .with_resource_probe(MutableResourceProbe::healthy());
    let stop2 = tokio_util::sync::CancellationToken::new();
    let d2_bg = d2.clone();
    let stop2_bg = stop2.clone();
    let h2 = tokio::spawn(async move { d2_bg.run_loop(stop2_bg).await });
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(5);
    while remote2.spawn_calls.load(Ordering::SeqCst) == 0 {
        assert!(tokio::time::Instant::now() < deadline2, "timed out waiting for ENOSPC spawn");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(350)).await;
    stop2.cancel();
    h2.await.unwrap();
    assert_eq!(remote2.spawn_calls.load(Ordering::SeqCst), 1, "no ENOSPC rollback spin");
    assert_eq!(
        d2.load_ledger().unwrap().tasks.get("t-eno").map_or(0, |r| r.consecutive_failures),
        0
    );
    assert!(dag_reconcile_events(&store2).is_empty());

    *remote2.fail_err.lock().unwrap() = None;
    let r_eno_ok = d2.run_once().await.unwrap();
    assert_eq!(r_eno_ok.dispatched.len(), 1);
    assert_eq!(r_eno_ok.dispatched[0].task_id, "t-eno");
    let s_eno = r_eno_ok.dag_reconcile.unwrap();
    assert_eq!(s_eno.trigger, DagReconcileReason::ResourceRecovery);
    assert!(s_eno.wake_emitted);
    spawn2.handle().shutdown_all().await;

    // 2b. Non-claim Role pool stops after the first ENOSPC/ENOMEM spawn veto in a sweep.
    let store2b = open_memory_store_with_swarm();
    put_task(&store2b, "t-r1", "in_progress", 1, &[], json!({ "roles": ["prover"] }));
    put_task(&store2b, "t-r2", "in_progress", 2, &[], json!({ "roles": ["prover"] }));
    let remote2b = Arc::new(VetoingRemote {
        fail_err: Mutex::new(Some("fork failed: ENOMEM".into())),
        spawn_calls: AtomicUsize::new(0),
    });
    let spawn2b = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        default_scheme: "mock".into(),
        remotes: vec![remote2b.clone()],
        ..SpawnConfig::default()
    });
    let mut ctx2b = Context::default();
    ctx2b.install(&spawn2b).unwrap();
    ctx2b
        .install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store2b.clone()), spawn2b.handle()).with_store_host(support::test_swarm_store_host())))
        .unwrap();
    let mut cfg2b = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        auto_promote_approved: false,
        ..TaskDispatchConfig::default()
    };
    cfg2b.pools.insert(
        "prover".into(),
        RolePoolConfig {
            lifecycle: RoleLifecycle::Scoped,
            binding: PoolBinding::Role,
            on_status: Some("in_progress".into()),
            max_concurrent: Some(4),
            ..RolePoolConfig::default()
        },
    );
    let d2b = TaskDispatcher::new(store2b.clone(), spawn2b.handle(), cfg2b)
        .unwrap()
        .with_resource_probe(MutableResourceProbe::healthy());
    let r2b = d2b.run_once_at(50_000).await.unwrap();
    assert_eq!(remote2b.spawn_calls.load(Ordering::SeqCst), 1, "stop after first ENOMEM veto");
    assert_eq!(r2b.deferred_resource.len(), 1);
    assert_eq!(
        r2b.dag_reconcile.unwrap().wake_suppressed_reason.as_deref(),
        Some("resource_blocked")
    );
    spawn2b.handle().shutdown_all().await;

    // 3. Quota cooldown, quota-scale overlay (even with quota_scale_disabled), pool max_concurrent,
    //    and file_scopes overlap locks.
    let root3 = TempDir::new().unwrap();
    let store3 = open_memory_store_with_swarm();
    let now_ms = 1_000_000i64;
    let mark_sid = format_state_node_id("agent:lead", "quota.mark.model-q").unwrap();
    let clr_sid = format_state_node_id("agent:lead", "quota.cleared.model-q").unwrap();
    store3
        .node_put(
            &lead,
            NodePutReq {
                id: Some(mark_sid),
                tags: vec!["state".into(), "quota_state".into()],
                body: json!({ "until_ms": now_ms + 600_000, "marked_at_ms": now_ms }),
                expected_version: None,
            },
        )
        .unwrap();
    put_task(&store3, "t-q1", "todo", 1, &[], json!({ "file_scopes": ["packages/q1/**"] }));
    put_task(&store3, "t-q2", "todo", 2, &[], json!({ "file_scopes": ["packages/q2/**"] }));
    put_task(&store3, "t-q-ov", "todo", 3, &[], json!({ "file_scopes": ["packages/q1/a.rs"] }));
    put_task(
        &store3,
        "t-q-hold",
        "blocked",
        3,
        &[],
        json!({ "blocked_kind": "external", "submitted_change": 557, "file_scopes": ["qh.rs"] }),
    );
    let mut cfg3 = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 6,
        default_worker_model: Some("model-q".into()),
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        auto_promote_approved: false,
        quota_scale_disabled: true,
        ..TaskDispatchConfig::default()
    };
    cfg3.pools.insert(
        "worker".into(),
        RolePoolConfig {
            lifecycle: RoleLifecycle::Scoped,
            binding: PoolBinding::TaskClaim,
            max_concurrent: Some(3),
            ..RolePoolConfig::default()
        },
    );
    let (spawn3, _b3, _r3, _c3) = build_supervisor(store3.clone(), &root3, false);
    let d3 = TaskDispatcher::new(store3.clone(), spawn3.handle(), cfg3)
        .unwrap()
        .with_resource_probe(MutableResourceProbe::healthy());

    // Cooldown active -> 0 dispatches, 0 wakes.
    let rq1 = d3.run_once_at(now_ms).await.unwrap();
    assert!(rq1.dispatched.is_empty());
    assert_eq!(rq1.deferred_cooldown.len(), 3);
    assert_eq!(rq1.dag_reconcile.unwrap().wake_suppressed_reason.as_deref(), Some("quota_cooldown"));

    // Clear cooldown while installing a strict quota-scale overlay capping pool (3) down to 1.
    store3
        .node_put(
            &lead,
            NodePutReq {
                id: Some(clr_sid),
                tags: vec!["state".into(), "quota_state".into()],
                body: json!({ "cleared_at_ms": now_ms + 1_000 }),
                expected_version: None,
            },
        )
        .unwrap();
    let overlay_id = format!("{}ext_cap", QuotaScaleState::OVERLAY_NODE_ID_PREFIX);
    let overlay = QuotaScaleState {
        updated_at_ms: now_ms + 1_000,
        buckets: BTreeMap::from([(
            "bucket:q".into(),
            BucketScaleEntry {
                bucket_key: "bucket:q".into(),
                bucket_id: "q".into(),
                models: vec!["model-q".into()],
                phase: QuotaScalePhase::ScaledDown,
                step: 1,
                steps: 5,
                scale_bps: 2_000,
                min_concurrent: 1,
                headroom_bps: 8_000,
                signal: "ext.q".into(),
                reason: "slot cap".into(),
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    store3
        .node_put(
            &Caller::store(),
            NodePutReq {
                id: Some(overlay_id.clone()),
                tags: vec!["state".into()],
                body: serde_json::to_value(&overlay).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
    let rq2 = d3.run_once_at(now_ms + 2_000).await.unwrap();
    assert_eq!(rq2.dispatched.len(), 1);
    assert_eq!(rq2.dispatched[0].task_id, "t-q1");
    assert_eq!(rq2.deferred_wip_cap, vec!["t-q2"]);
    assert_eq!(rq2.deferred_lock_conflicts, vec!["t-q-ov"]);
    let sq2 = rq2.dag_reconcile.unwrap();
    assert_eq!(sq2.trigger, DagReconcileReason::QuotaRecovery);
    assert_eq!(sq2.effective_claim_cap, 1);
    assert_eq!(sq2.idle_claim_slots, 0);
    assert!(!sq2.wake_emitted);
    assert_eq!(sq2.wake_suppressed_reason.as_deref(), Some("saturated"));

    // Remove overlay -> immediate QuotaRecovery restores pool cap 3, dispatches t-q2, still holds
    // overlapping t-q-ov, and emits 1 wake with 1/3 idle slot.
    store3.node_delete(&Caller::store(), &overlay_id, None).unwrap();
    let rq3 = d3.run_once_at(now_ms + 3_000).await.unwrap();
    assert_eq!(rq3.dispatched.len(), 1);
    assert_eq!(rq3.dispatched[0].task_id, "t-q2");
    assert_eq!(rq3.deferred_lock_conflicts, vec!["t-q-ov"]);
    let sq3 = rq3.dag_reconcile.unwrap();
    assert_eq!(sq3.trigger, DagReconcileReason::QuotaRecovery);
    assert_eq!(sq3.effective_claim_cap, 3);
    assert_eq!(sq3.idle_claim_slots, 1);
    assert!(sq3.wake_emitted);
    assert_eq!(dag_reconcile_events(&store3).len(), 1);
    spawn3.handle().shutdown_all().await;
}

#[tokio::test]
async fn dag_reconcile_bottleneck_digest_dedupe_cooldown_saturation_and_wake_router() {
    use impromptu_swarm::{
        actor_upsert, ActorUpsertReq, AttentionCap, DagReconcileConfig, DagReconcileReason,
        EVENT_WAKE_DELIVER, PARKED_STAGE_STOPPED, TAG_CIRCUIT_OPEN, TAG_PARKED,
    };

    let root = TempDir::new().unwrap();
    let store = in_memory_store();
    store.seed_owner("human:alice").unwrap();
    store
        .install_hook_plugin(&Swarm {
            attention_cap: AttentionCap {
                enabled: true,
                window_ms: 0,
                deliver_leading_edge: true,
            },
            ..Swarm::default()
        })
        .unwrap();
    let lead = Caller::new("agent:lead");
    actor_upsert(
        &store,
        &Caller::human("alice").unwrap(),
        ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["agent:lead".into(), "role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();

    // Active upstream task (manual owner, no auto_dispatched) plus all 4 bottleneck classes.
    put_task(&store, "t-up", "in_progress", 1, &[], json!({ "file_scopes": ["packages/up/**"] }));
    put_task(
        &store,
        "t-sub",
        "blocked",
        1,
        &[],
        json!({ "blocked_kind": "external", "submitted_change": 888, "file_scopes": ["sub.rs"] }),
    );
    put_task(
        &store,
        "t-err",
        "blocked",
        1,
        &[TAG_PARKED, TAG_CIRCUIT_OPEN],
        json!({
            "blocked_kind": "parked",
            "parked_stage": "dispatch",
            "last_dispatch_error": "ENOSPC: disk full",
            "file_scopes": ["err.rs"],
        }),
    );
    put_task(
        &store,
        "t-peel",
        "in_progress",
        1,
        &[],
        json!({ "file_scopes": ["peel.rs"], "conflict_files": ["peel.rs"] }),
    );
    for _ in 0..2 {
        store
            .emit_event(
                &Caller::store(),
                "flywheel.batch.peeled",
                "node:t-peel",
                Some(json!({ "task_id": "t-peel" })),
            )
            .unwrap();
    }
    put_task(
        &store,
        "t-xl",
        "blocked",
        2,
        &["size:xl", TAG_PARKED],
        json!({ "blocked_kind": "parked", "file_scopes": ["xl.rs"] }),
    );
    put_task(
        &store,
        "t-disjoint",
        "todo",
        2,
        &[],
        json!({ "file_scopes": ["packages/other/**"] }),
    );
    add_depends_on_edge(&store, &lead, "t-disjoint", "t-up");

    // Negative controls (must NOT appear in the bottleneck digest).
    put_task(
        &store,
        "t-overlap",
        "todo",
        2,
        &[],
        json!({ "file_scopes": ["packages/up/x.rs"] }),
    );
    add_depends_on_edge(&store, &lead, "t-overlap", "t-up");
    put_task(
        &store,
        "t-prom",
        "todo",
        2,
        &["requires:promoted"],
        json!({ "file_scopes": ["packages/prom/**"] }),
    );
    add_depends_on_edge(&store, &lead, "t-prom", "t-up");
    put_task(&store, "t-unscoped", "todo", 2, &[], json!({}));
    add_depends_on_edge(&store, &lead, "t-unscoped", "t-up");
    put_task(
        &store,
        "t-one-peel",
        "in_progress",
        2,
        &[],
        json!({ "peel_count": 1, "conflict_files": ["one.rs"], "file_scopes": ["one.rs"] }),
    );
    put_task(
        &store,
        "t-manual",
        "blocked",
        2,
        &["manual"],
        json!({ "submitted_change": 991 }),
    );
    put_task(
        &store,
        "t-wait",
        "blocked",
        2,
        &["waiting:human:alice"],
        json!({ "submitted_change": 992 }),
    );
    put_task(
        &store,
        "t-owner",
        "blocked",
        2,
        &[],
        json!({ "blocked_kind": "owner", "submitted_change": 993 }),
    );
    put_task(
        &store,
        "t-stopped",
        "blocked",
        2,
        &[TAG_PARKED],
        json!({ "parked_stage": PARKED_STAGE_STOPPED, "last_dispatch_error": "ENOSPC" }),
    );
    put_task(
        &store,
        "t-dec",
        "needs_decision",
        2,
        &[],
        json!({ "last_dispatch_error": "ENOSPC" }),
    );
    put_task(
        &store,
        "t-app-sub-peel",
        "approved",
        1,
        &["size:xl"],
        json!({
            "submitted_change": 994,
            "peel_count": 3,
            "conflict_files": ["landed.rs"],
            "dispatch_attempts": 3,
            "last_submit_error": "prior merge conflict",
            "file_scopes": ["landed.rs"],
        }),
    );

    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let probe = MutableResourceProbe::healthy();

    // Saturated (3 in_progress, max_concurrent_tasks = 3) -> 0 wakes.
    let d_sat = TaskDispatcher::new(
        store.clone(),
        spawn.handle(),
        TaskDispatchConfig {
            enabled: true,
            max_concurrent_tasks: 3,
            worker_target_scheme: "mock".into(),
            dev_workspace: None,
            auto_promote_approved: false,
            ..TaskDispatchConfig::default()
        },
    )
    .unwrap()
    .with_resource_probe(probe.clone());
    let r_sat = d_sat.run_once_at(10_000).await.unwrap();
    let s_sat = r_sat.dag_reconcile.unwrap();
    assert!(!s_sat.wake_emitted);
    assert_eq!(s_sat.wake_suppressed_reason.as_deref(), Some("saturated"));
    assert!(dag_reconcile_events(&store).is_empty());

    // Idle capacity (3/6 used): boot emits 1 consolidated wake, delivered to agent:lead.
    let cfg_path = root.path().join("dispatch.toml");
    std::fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
max_concurrent_tasks = 6
worker_target_scheme = "mock"
auto_promote_approved = false

[swarm.task_dispatch.dag_reconcile]
enabled = true
interval_secs = 60
wake_cooldown_secs = 600
min_free_disk_mib = 256
min_free_mem_mib = 256
"#,
    )
    .unwrap();
    let mut cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    cfg.dev_workspace = None;
    assert_eq!(
        cfg.dag_reconcile,
        DagReconcileConfig {
            enabled: true,
            interval_secs: 60,
            wake_cooldown_secs: 600,
            min_free_disk_mib: 256,
            min_free_mem_mib: 256,
        }
    );
    let d = TaskDispatcher::new(store.clone(), spawn.handle(), cfg)
        .unwrap()
        .with_config_path(Some(cfg_path.clone()))
        .with_resource_probe(probe.clone());

    let seq_before = store.head_seq().unwrap();
    let r1 = d.run_once_at(100_000).await.unwrap();
    let s1 = r1.dag_reconcile.unwrap();
    assert_eq!(s1.trigger, DagReconcileReason::Boot);
    assert!(s1.wake_emitted);
    assert_eq!(s1.wake_target.as_deref(), Some("role:lead"));
    assert_eq!(s1.bottleneck_count, 5);
    assert_eq!(s1.bottlenecks_by_kind.get("blocked_submitted"), Some(&1));
    assert_eq!(s1.bottlenecks_by_kind.get("error_hold"), Some(&1));
    assert_eq!(s1.bottlenecks_by_kind.get("conflict_or_oversized"), Some(&2));
    assert_eq!(s1.bottlenecks_by_kind.get("disjoint_serial_dep"), Some(&1));
    let fp1 = s1.fingerprint.clone().unwrap();

    let evs = dag_reconcile_events(&store);
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].actor, STORE_PRINCIPAL);
    assert_eq!(evs[0].target, "role:lead");
    assert!(evs[0].payload.get("task_id").is_none());
    let mut listed: Vec<&str> = evs[0].payload["task_ids"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    listed.sort();
    assert_eq!(listed, vec!["t-disjoint", "t-err", "t-peel", "t-sub", "t-xl"]);
    let delivered = store.events_since(seq_before, Some(256)).unwrap().into_iter().any(|ev| {
        ev.kind == EVENT_WAKE_DELIVER
            && (ev.target == "agent:lead" || ev.payload["target"] == "agent:lead")
    });
    assert!(delivered, "WakeRouter must deliver dag_reconcile to agent:lead without self-drop");

    // Before interval_secs: skipped completely, zero Store writes.
    let seq_idle = store.head_seq().unwrap();
    let r_skip = d.run_once_at(130_000).await.unwrap();
    assert!(r_skip.dag_reconcile.is_none());
    assert_eq!(store.head_seq().unwrap(), seq_idle);

    // At +60s (unchanged, inside 600s cooldown): suppressed, zero Store writes.
    let r_same = d.run_once_at(160_000).await.unwrap();
    let s_same = r_same.dag_reconcile.unwrap();
    assert_eq!(s_same.trigger, DagReconcileReason::Periodic);
    assert!(!s_same.wake_emitted);
    assert_eq!(s_same.wake_suppressed_reason.as_deref(), Some("unchanged_cooldown"));
    assert_eq!(s_same.fingerprint.as_deref(), Some(fp1.as_str()));
    assert_eq!(store.head_seq().unwrap(), seq_idle);

    // At +120s (state changed: cancel t-xl): emits immediately with a new fingerprint.
    put_task(&store, "t-xl", "cancelled", 2, &[], json!({}));
    let r_chg = d.run_once_at(220_000).await.unwrap();
    let s_chg = r_chg.dag_reconcile.unwrap();
    assert!(s_chg.wake_emitted);
    let fp2 = s_chg.fingerprint.clone().unwrap();
    assert_ne!(fp2, fp1);
    assert_eq!(dag_reconcile_events(&store).len(), 2);

    // At +720s (600s cooldown elapsed since 220_000, unchanged): emits again.
    let r_cd = d.run_once_at(820_000).await.unwrap();
    let s_cd = r_cd.dag_reconcile.unwrap();
    assert!(s_cd.wake_emitted);
    assert_eq!(s_cd.fingerprint.as_deref(), Some(fp2.as_str()));
    assert_eq!(dag_reconcile_events(&store).len(), 3);

    // Clear remaining bottlenecks -> clean, zero new wakes/writes.
    for id in ["t-sub", "t-err", "t-peel", "t-disjoint"] {
        put_task(&store, id, "cancelled", 2, &[], json!({}));
    }
    let seq_clean = store.head_seq().unwrap();
    let r_clean = d.run_once_at(880_000).await.unwrap();
    let s_clean = r_clean.dag_reconcile.unwrap();
    assert!(!s_clean.wake_emitted);
    assert_eq!(s_clean.wake_suppressed_reason.as_deref(), Some("clean"));
    assert_eq!(store.head_seq().unwrap(), seq_clean);

    // Hot-reload `dag_reconcile.enabled = false`: skips reconcile and ignores low-disk probe.
    std::fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
max_concurrent_tasks = 6
worker_target_scheme = "mock"
auto_promote_approved = false

[swarm.task_dispatch.dag_reconcile]
enabled = false
"#,
    )
    .unwrap();
    probe.set(Some(0), Some(0), Some("ENOSPC"));
    put_task(&store, "t-free", "todo", 1, &[], json!({ "file_scopes": ["free.rs"] }));
    let r_off = d.run_once_at(1_000_000).await.unwrap();
    assert!(r_off.dag_reconcile.is_none());
    assert_eq!(r_off.dispatched.len(), 1);
    assert_eq!(r_off.dispatched[0].task_id, "t-free");
    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn isolated_default_serializes_overlapping_file_scopes_and_unlocks_on_release() {
    use impromptu_swarm::{ScopeHoldPolicy, EVENT_DISPATCH_DEFERRED_SCOPE_CONFLICT};

    // Rollback safety: default `scope_hold_policy` is omitted from serialized config.
    let def_json = serde_json::to_value(TaskDispatchConfig::default()).unwrap();
    assert!(def_json.get("scope_hold_policy").is_none(), "{def_json}");
    let soft_json = serde_json::to_value(TaskDispatchConfig {
        scope_hold_policy: ScopeHoldPolicy::Soft,
        ..TaskDispatchConfig::default()
    })
    .unwrap();
    assert_eq!(soft_json["scope_hold_policy"], json!("soft"));

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_path_locks();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, true);

    put_task(
        &store,
        "t-a",
        "todo",
        0,
        &[],
        json!({ "file_scopes": ["packages/workbench/ui/shell.ts"] }),
    );
    store.seed_owner("human:owner").unwrap();
    put_task(
        &store,
        "t-b",
        "todo",
        0,
        &[],
        json!({ "file_scopes": ["./packages/workbench/ui/shell.ts"] }),
    );
    put_task(
        &store,
        "t-b-dir",
        "todo",
        1,
        &[],
        json!({ "file_scopes": ["packages/workbench/ui/"] }),
    );
    put_task(&store, "t-c", "todo", 2, &[], json!({ "file_scopes": ["packages/tasks/"] }));
    put_task(
        &store,
        "t-d",
        "todo",
        2,
        &[],
        json!({ "file_scopes": ["packages/workbench/ui/shell_test.ts"] }),
    );
    put_task(
        &store,
        "t-e",
        "todo",
        2,
        &[],
        json!({ "file_scopes": ["packages/workbench/ui_extra/"] }),
    );
    put_task(&store, "t-unscoped", "todo", 3, &[], json!({ "file_scopes": [] }));

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 10,
        worker_target_scheme: "mock".into(),
        auto_promote_approved: false,
        dev_workspace: Some(SpawnWorkspace {
            backend: Some("tempdir".into()),
            source_cwd: Some(root.path().to_path_buf()),
            fork: false,
            ..SpawnWorkspace::default()
        }),
        ..TaskDispatchConfig::default()
    };
    assert_eq!(cfg.scope_hold_policy, ScopeHoldPolicy::InReview);
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // Sweep 1: t-a holds shell.ts; disjoint t-c/t-d/t-e and unscoped t-unscoped bypass the hold;
    // overlapping t-b and t-b-dir are deferred despite 5 spare WIP slots.
    let r1 = dispatcher.run_once().await.unwrap();
    assert!(r1.failed.is_empty(), "{r1:?}");
    let d1: Vec<&str> = r1.dispatched.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(d1, vec!["t-a", "t-c", "t-d", "t-e", "t-unscoped"]);
    assert_eq!(r1.deferred_lock_conflicts, vec!["t-b", "t-b-dir"]);
    assert_eq!(r1.deferred_scope_conflicts.len(), 2);
    assert_eq!(r1.deferred_scope_conflicts[0].holder_task_id, "t-a");
    assert_eq!(r1.deferred_scope_conflicts[0].holder_status, "in_progress");
    assert_eq!(r1.deferred_scope_conflicts[1].holder_task_id, "t-a");

    let tb_reason = store.node_get("t-b").unwrap().unwrap().body["last_dispatch_deferred"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        tb_reason.starts_with(&format!("{EVENT_DISPATCH_DEFERRED_SCOPE_CONFLICT}:")),
        "{tb_reason}"
    );
    assert!(tb_reason.contains("t-a (in_progress)"), "{tb_reason}");
    let count_conflict_events = || {
        store
            .events_since(0, Some(1000))
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == EVENT_DISPATCH_DEFERRED_SCOPE_CONFLICT)
            .count()
    };
    assert_eq!(count_conflict_events(), 2);

    // Sweep 2 (unchanged): still deferred, and zero duplicate events emitted.
    let r2 = dispatcher.run_once().await.unwrap();
    assert!(r2.dispatched.is_empty(), "{r2:?}");
    assert_eq!(r2.deferred_lock_conflicts, vec!["t-b", "t-b-dir"]);
    assert_eq!(count_conflict_events(), 2);

    // Transition t-a -> in_review: default InReview policy keeps holding and updates the reason.
    let set_status = |id: &str, status: &str, extra_tags: &[&str]| {
        let cur = store.node_get(id).unwrap().unwrap();
        let mut tags: Vec<String> =
            cur.tags.into_iter().filter(|t| !t.starts_with("status:")).collect();
        tags.push(format!("status:{status}"));
        for t in extra_tags {
            tags.push((*t).to_string());
        }
        let mut body = cur.body;
        body["status"] = json!(status);
        body["required_approvals"] = json!(0);
        if status == "done" { body["resolution"] = json!("already_shipped"); }
        store.seed_owner("human:owner").unwrap();
        store
            .commit_as(
                &Caller::new("human:owner"),
                &[],
                &[CommitOp::PutNode { id: Some(id.into()), tags, owner: cur.owner, body }],
            )
            .unwrap();
    };
    set_status("t-a", "in_review", &[]);
    let r3 = dispatcher.run_once().await.unwrap();
    assert!(r3.dispatched.is_empty(), "{r3:?}");
    assert_eq!(r3.deferred_lock_conflicts, vec!["t-b", "t-b-dir"]);
    assert!(store.node_get("t-b").unwrap().unwrap().body["last_dispatch_deferred"]
        .as_str()
        .unwrap()
        .contains("t-a (in_review)"));
    assert_eq!(count_conflict_events(), 4);

    // Finish t-d (which also sits under packages/workbench/ui/) and transition t-a -> approved:
    // releases hold on the very next tick! Both t-b and t-b-dir now softly overlap approved t-a,
    // so t-b dispatches (clearing last_dispatch_deferred) while t-b-dir stays serialized behind
    // t-b inside the soft-overlap pass.
    set_status("t-d", "done", &[]);
    set_status("t-a", "approved", &[]);
    let r4 = dispatcher.run_once().await.unwrap();
    let d4: Vec<&str> = r4.dispatched.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(d4, vec!["t-b"], "{r4:?}");
    assert!(store.node_get("t-b").unwrap().unwrap().body.get("last_dispatch_deferred").is_none());
    assert_eq!(r4.deferred_lock_conflicts, vec!["t-b-dir"]);
    assert_eq!(r4.deferred_scope_conflicts[0].holder_task_id, "t-b");
    assert_eq!(r4.deferred_scope_conflicts[0].holder_status, "in_progress");

    // Parking t-b releases its hold immediately so t-b-dir dispatches on the very next tick.
    set_status("t-b", "in_progress", &["parked"]);
    let r5 = dispatcher.run_once().await.unwrap();
    let d5: Vec<&str> = r5.dispatched.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(d5, vec!["t-b-dir"], "{r5:?}");
    assert!(store
        .node_get("t-b-dir")
        .unwrap()
        .unwrap()
        .body
        .get("last_dispatch_deferred")
        .is_none());

    // Pure planner checks for remaining release transitions and ScopeHoldPolicy variants.
    let plan_with = |policy: ScopeHoldPolicy, status: &str, tags: &[&str], extra: Value| {
        let s = in_memory_store();
        let mut body = json!({ "file_scopes": ["packages/workbench/ui/shell.ts"] });
        if let (Some(dst), Some(src)) = (body.as_object_mut(), extra.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        put_task(&s, "holder", status, 0, tags, body);
        put_task(
            &s,
            "waiter",
            "todo",
            1,
            &[],
            json!({ "file_scopes": ["packages/workbench/ui/shell.ts"] }),
        );
        let nodes = s.node_query(Default::default()).unwrap();
        let edges = s.edge_list(None, None).unwrap();
        let pcfg = TaskDispatchConfig {
            enabled: true,
            max_concurrent_tasks: 4,
            scope_hold_policy: policy,
            ..TaskDispatchConfig::default()
        };
        plan_dispatch_cycle(
            1_000,
            &pcfg,
            &nodes,
            &LockIndex::default(),
            &edges,
            &HashSet::new(),
            &DispatchLedger::default(),
        )
    };
    for (status, tags) in [
        ("done", &[][..]),
        ("cancelled", &[][..]),
        ("failed", &[][..]),
        ("blocked", &[][..]),
        ("approved", &[][..]),
        ("in_progress", &["parked"][..]),
        ("in_review", &["parked"][..]),
        ("in_review", &["superseded"][..]),
    ] {
        let p = plan_with(ScopeHoldPolicy::InReview, status, tags, json!({}));
        assert_eq!(
            p.dispatches.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
            vec!["waiter"],
            "expected unlock for status={status} tags={tags:?}"
        );
        assert!(p.deferred_scope_conflicts.is_empty());
    }
    let p_in_prog_policy = plan_with(ScopeHoldPolicy::InProgress, "in_review", &[], json!({}));
    assert_eq!(p_in_prog_policy.dispatches.len(), 1);
    let p_until_sub_held = plan_with(ScopeHoldPolicy::UntilSubmitted, "approved", &[], json!({}));
    assert!(p_until_sub_held.dispatches.is_empty());
    assert_eq!(p_until_sub_held.deferred_scope_conflicts.len(), 1);
    let p_until_sub_free = plan_with(
        ScopeHoldPolicy::UntilSubmitted,
        "approved",
        &[],
        json!({ "submitted_change": "abc123" }),
    );
    assert_eq!(p_until_sub_free.dispatches.len(), 1);
}

type ReadRaceHook = Box<dyn FnMut(&impromptu_store::StoreRead, &Arc<dyn impromptu_store::StoreBackend>) -> bool + Send>;
type CommitRaceHook = Box<
    dyn FnMut(
            &[impromptu_store::Precondition],
            &[CommitOp],
            &Arc<dyn impromptu_store::StoreBackend>,
        ) -> bool
        + Send,
>;

struct RaceInjectingBackend {
    inner: Arc<dyn impromptu_store::StoreBackend>,
    on_read: Mutex<Option<ReadRaceHook>>,
    on_commit: Mutex<Option<CommitRaceHook>>,
}

impl RaceInjectingBackend {
    fn new() -> (Store, Arc<Self>) {
        let base = open_memory_store_with_swarm();
        let wrapper = Arc::new(Self {
            inner: Arc::clone(base.backend()),
            on_read: Mutex::new(None),
            on_commit: Mutex::new(None),
        });
        let store =
            Store::from_backend(Arc::clone(&wrapper) as Arc<dyn impromptu_store::StoreBackend>);
        store.install_hook_plugin(&Swarm::default()).expect("install Swarm store rules");
        (store, wrapper)
    }

    fn arm_on_read(
        &self,
        hook: impl FnMut(&impromptu_store::StoreRead, &Arc<dyn impromptu_store::StoreBackend>) -> bool
            + Send
            + 'static,
    ) {
        *self.on_read.lock().unwrap() = Some(Box::new(hook));
    }

    fn arm_on_commit(
        &self,
        hook: impl FnMut(
                &[impromptu_store::Precondition],
                &[CommitOp],
                &Arc<dyn impromptu_store::StoreBackend>,
            ) -> bool
            + Send
            + 'static,
    ) {
        *self.on_commit.lock().unwrap() = Some(Box::new(hook));
    }
}

impl impromptu_store::StoreBackend for RaceInjectingBackend {
    fn ensure_table(&self, schema: &impromptu_store::TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }
    fn ensure_table_spec(&self, spec: &impromptu_store::TableSpec) -> Result<(), String> {
        self.inner.ensure_table_spec(spec)
    }
    fn read(
        &self,
        req: impromptu_store::StoreRead,
    ) -> Result<impromptu_store::StoreReadResult, String> {
        let mut guard = self.on_read.lock().unwrap();
        if let Some(hook) = guard.as_mut() {
            if hook(&req, &self.inner) {
                *guard = None;
            }
        }
        drop(guard);
        self.inner.read(req)
    }
    fn commit(
        &self,
        preconditions: &[impromptu_store::Precondition],
        ops: &[CommitOp],
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        let mut guard = self.on_commit.lock().unwrap();
        if let Some(hook) = guard.as_mut() {
            if hook(preconditions, ops, &self.inner) {
                *guard = None;
            }
        }
        drop(guard);
        self.inner.commit(preconditions, ops)
    }
    fn subscribe(&self, handles: &[Handle]) -> impromptu_store::StoreSubscription {
        self.inner.subscribe(handles)
    }
    fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
        self.inner.subscribe_all()
    }
}

fn backend_transition_task(
    backend: &Arc<dyn impromptu_store::StoreBackend>,
    task_id: &str,
    next_status: &str,
    patch: impl FnOnce(&mut Value),
) {
    let cur = match backend.read(impromptu_store::StoreRead::Node { id: task_id.into() }).unwrap() {
        impromptu_store::StoreReadResult::Node(Some(n)) => n,
        other => panic!("expected node '{task_id}', got {other:?}"),
    };
    let mut tags: Vec<String> =
        cur.tags.into_iter().filter(|t| !t.starts_with("status:")).collect();
    tags.push(format!("status:{next_status}"));
    let mut body = cur.body.clone();
    body["status"] = json!(next_status);
    patch(&mut body);
    backend
        .commit(
            &[],
            &[CommitOp::PutNode { id: Some(task_id.into()), tags, owner: cur.owner, body }],
        )
        .unwrap();
}

fn reviewer_pool_config(max_consecutive_failures: u32) -> TaskDispatchConfig {
    use impromptu_swarm::{PoolBinding, PoolScope, RoleLifecycle, RolePoolConfig};
    let mut cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        max_consecutive_failures,
        default_required_approvals: 1,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        auto_promote_approved: false,
        ..TaskDispatchConfig::default()
    };
    cfg.pools.insert(
        "reviewer".into(),
        RolePoolConfig {
            lifecycle: RoleLifecycle::Scoped,
            scope: PoolScope::Task,
            binding: PoolBinding::TaskReview,
            max_concurrent: Some(2),
            target_scheme: Some("mock".into()),
            ..RolePoolConfig::default()
        },
    );
    cfg
}

fn count_failure_events(store: &Store, task_id: &str) -> usize {
    use impromptu_swarm::EVENT_TASK_DISPATCH_FAILED;
    store
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .filter(|ev| {
            (ev.kind == EVENT_TASK_DISPATCH_FAILED || ev.kind == EVENT_TASK_CIRCUIT_OPEN)
                && ev.payload.get("task_id").and_then(Value::as_str) == Some(task_id)
        })
        .count()
}

#[tokio::test]
async fn mid_sweep_handoff_to_in_review_preserves_status_and_dispatches_reviewer() {
    use impromptu_swarm::{
        role_slot_key, PoolBinding, RoleLifecycle, RoleSlotState, RunOutcome, TaskDispatchRecord,
    };

    let root = TempDir::new().unwrap();
    let (store, backend) = RaceInjectingBackend::new();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

    let tid = "t-mid-handoff";
    put_task(&store, tid, "todo", 1, &["scope:swarm"], json!({ "required_approvals": 1 }));
    let cfg = reviewer_pool_config(2);
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg.clone()).unwrap();

    // Sweep 1 dispatches worker `w1`.
    let r1 = dispatcher.run_once().await.unwrap();
    assert_eq!(r1.dispatched.len(), 1);
    let w1 = r1.dispatched[0].worker_id.clone();

    // Seed `consecutive_failures = 1` (with `max_consecutive_failures = 2`) so a spurious
    // stale-worker failure would otherwise immediately trip `circuit-open`.
    let cur = store.node_get(tid).unwrap().unwrap();
    let mut seeded_body = cur.body.clone();
    seeded_body["consecutive_failures"] = json!(1);
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some(tid.into()),
                tags: cur.tags,
                body: seeded_body,
                expected_version: Some(cur.version),
            },
        )
        .unwrap();
    let state_id = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    let mut ledger = dispatcher.load_ledger().unwrap();
    ledger.tasks.get_mut(tid).unwrap().consecutive_failures = 1;
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some(state_id),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ledger).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    // Worker exits cleanly while `t-mid-handoff` is still `in_progress` at `snapshot_graph()` time,
    // then commits `in_progress -> in_review` just before `reconcile_role_slots` reads it.
    spawn
        .handle()
        .tool_stop(impromptu_swarm::AgentStopArgs {
            principal: w1.clone(),
            delete: Some(false),
            reason: Some("clean_handoff".into()),
        })
        .await
        .unwrap();

    let fired = Arc::new(AtomicUsize::new(0));
    let fired_c = Arc::clone(&fired);
    backend.arm_on_read(move |req, inner| {
        if let impromptu_store::StoreRead::Snapshot { reads } = req {
            let queries_task = reads
                .iter()
                .any(|r| matches!(r, impromptu_store::StoreRead::Node { id } if id == tid));
            if queries_task {
                // Skip `reconcile_terminal_park_state`'s first snapshot if it only looks up parked;
                // once `reconcile_role_slots` reads `tid`, commit the handoff before returning.
                let n = fired_c.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    backend_transition_task(inner, tid, "in_review", |_| {});
                    return true;
                }
            }
        }
        false
    });

    let r2 = dispatcher.run_once().await.unwrap();
    assert_eq!(fired.load(Ordering::SeqCst), 1, "mid-sweep handoff hook must have fired");
    assert!(r2.failed.is_empty(), "must not record failure on handoff: {r2:?}");
    assert!(r2.circuit_opened.is_empty(), "must not trip circuit on handoff: {r2:?}");
    assert!(r2.dispatched.is_empty(), "must not re-dispatch worker after handoff: {r2:?}");
    assert_eq!(count_failure_events(&store, tid), 0);
    assert!(
        r2.role_dispatched.iter().any(|d| d.role == "reviewer" && d.scope_id == tid),
        "reviewer must dispatch in the same sweep after mid-sweep handoff: {r2:?}"
    );

    let after = store.node_get(tid).unwrap().unwrap();
    assert!(after.tags.contains(&"status:in_review".to_string()), "tags={:?}", after.tags);
    assert!(!after.tags.contains(&"parked".to_string()));
    assert!(!after.tags.contains(&"circuit-open".to_string()));
    let after_ledger = dispatcher.load_ledger().unwrap();
    assert_eq!(after_ledger.tasks[tid].consecutive_failures, 0);
    assert!(!after_ledger.tasks[tid].parked);

    // Pure planner check: a stale `in_progress` snapshot whose claim slot already recorded
    // `RunOutcome::HandedOff` must NOT emit a `plan.stale_failures` entry.
    let stale_store = open_memory_store_with_swarm();
    put_task(
        &stale_store,
        "t-plan-ho",
        "in_progress",
        1,
        &[],
        json!({ "auto_dispatched": true, "dispatched_worker": "worker-t-plan-ho" }),
    );
    let nodes = stale_store.node_query(Default::default()).unwrap();
    let mut ho_ledger = DispatchLedger::default();
    let mut ho_rec = TaskDispatchRecord::default();
    ho_rec.role_slots.insert(
        role_slot_key("worker", 1),
        RoleSlotState {
            role: "worker".into(),
            seat: 1,
            binding: PoolBinding::TaskClaim,
            lifecycle: RoleLifecycle::Scoped,
            principal: "worker-t-plan-ho".into(),
            attempt: 1,
            round: 1,
            active: false,
            last_outcome: Some(RunOutcome::HandedOff),
            ..Default::default()
        },
    );
    ho_ledger.tasks.insert("t-plan-ho".into(), ho_rec);
    let plan = plan_dispatch_cycle(
        10_000,
        &cfg,
        &nodes,
        &LockIndex::default(),
        &[],
        &HashSet::new(),
        &ho_ledger,
    );
    assert!(
        plan.stale_failures.is_empty(),
        "HandedOff claim slot must not emit stale_failures: {:?}",
        plan.stale_failures
    );

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn mid_sweep_late_status_transitions_skip_stale_failure_and_release_non_active_locks() {
    for target_status in ["in_review", "blocked", "needs_decision", "approved", "done"] {
        let root = TempDir::new().unwrap();
        let (store, backend) = RaceInjectingBackend::new();
        let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

        let tid = format!("t-late-{target_status}");
        let req_approvals = if matches!(target_status, "approved" | "done") { 0 } else { 1 };
        put_task(
            &store,
            &tid,
            "todo",
            1,
            &["scope:swarm"],
            json!({ "required_approvals": req_approvals }),
        );
        let cfg = reviewer_pool_config(2);
        let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

        let r1 = dispatcher.run_once().await.unwrap();
        assert_eq!(r1.dispatched.len(), 1);
        let w1 = r1.dispatched[0].worker_id.clone();

        // Seed `consecutive_failures = 1` so any false failure trips `circuit-open`.
        let cur = store.node_get(&tid).unwrap().unwrap();
        let mut body = cur.body.clone();
        body["consecutive_failures"] = json!(1);
        store
            .node_put(
                &Caller::new("lead"),
                NodePutReq {
                    id: Some(tid.clone()),
                    tags: cur.tags,
                    body,
                    expected_version: Some(cur.version),
                },
            )
            .unwrap();
        let state_id = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
        let mut ledger = dispatcher.load_ledger().unwrap();
        ledger.tasks.get_mut(&tid).unwrap().consecutive_failures = 1;
        store
            .node_put(
                &Caller::new("lead"),
                NodePutReq {
                    id: Some(state_id),
                    tags: vec!["state".into()],
                    body: serde_json::to_value(&ledger).unwrap(),
                    expected_version: None,
                },
            )
            .unwrap();

        spawn
            .handle()
            .tool_stop(impromptu_swarm::AgentStopArgs {
                principal: w1.clone(),
                delete: Some(false),
                reason: Some("late_exit".into()),
            })
            .await
            .unwrap();

        // Fire AFTER `snapshot_graph`, `reconcile_role_slots`, and `plan_dispatch_cycle`, right
        // when the `plan.stale_failures` loop performs `store.node_get(&stale.task_id)`.
        let fired = Arc::new(AtomicUsize::new(0));
        let fired_c = Arc::clone(&fired);
        let tid_c = tid.clone();
        let target_owned = target_status.to_string();
        backend.arm_on_read(move |req, inner| {
            if matches!(req, impromptu_store::StoreRead::Node { id } if id == &tid_c) {
                fired_c.fetch_add(1, Ordering::SeqCst);
                backend_transition_task(inner, &tid_c, &target_owned, |b| {
                    if target_owned == "blocked" {
                        b["blocked_kind"] = json!("external");
                        b["blocked_reason"] = json!("waiting on external service");
                    }
                });
                return true;
            }
            false
        });

        let r2 = dispatcher.run_once().await.unwrap();
        assert_eq!(
            fired.load(Ordering::SeqCst),
            1,
            "late hook must fire for status '{target_status}'"
        );
        assert!(r2.failed.is_empty(), "status '{target_status}' must not fail: {r2:?}");
        assert!(
            r2.circuit_opened.is_empty(),
            "status '{target_status}' must not trip circuit: {r2:?}"
        );
        assert!(
            r2.dispatched.is_empty(),
            "status '{target_status}' must not re-dispatch worker: {r2:?}"
        );
        assert_eq!(count_failure_events(&store, &tid), 0, "for '{target_status}'");

        let after = store.node_get(&tid).unwrap().unwrap();
        assert!(
            after.tags.contains(&format!("status:{target_status}")),
            "expected status:{target_status}, got {:?}",
            after.tags
        );
        assert!(!after.tags.contains(&"circuit-open".to_string()), "for '{target_status}'");

        let after_ledger = dispatcher.load_ledger().unwrap();
        let expected_failures = if target_status == "done" { 0 } else { 1 };
        assert_eq!(
            after_ledger.tasks[&tid].consecutive_failures, expected_failures,
            "consecutive_failures changed unexpectedly for '{target_status}'"
        );
        assert!(!after_ledger.tasks[&tid].parked, "must not park '{target_status}'");

        let lock = store.node_get(&lock_node_id_for_task(&tid)).unwrap();
        if matches!(target_status, "in_review" | "approved") {
            assert!(lock.is_some(), "active lock should remain for '{target_status}'");
        } else {
            assert!(
                lock.is_none_or(|n| n.deleted),
                "stale worker lock must be released for '{target_status}'"
            );
        }
        if target_status == "in_review" {
            assert!(
                r2.role_dispatched.iter().any(|d| d.role == "reviewer" && d.scope_id == tid),
                "reviewer must dispatch in same sweep for late in_review handoff: {r2:?}"
            );
        }

        spawn.handle().shutdown_all().await;
    }
}

#[tokio::test]
async fn stale_failure_cas_race_skips_concurrent_handoff_and_retries_quiet_in_progress_edit() {
    // Part A: `handle_task_failure` CAS race when worker transitions `in_progress -> in_review`
    // between `node_get` and the rollback `commit_as`.
    {
        let root = TempDir::new().unwrap();
        let (store, backend) = RaceInjectingBackend::new();
        let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

        let tid = "t-cas-handoff";
        put_task(&store, tid, "todo", 1, &["scope:swarm"], json!({ "required_approvals": 1 }));
        let cfg = reviewer_pool_config(2);
        let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

        let r1 = dispatcher.run_once().await.unwrap();
        let w1 = r1.dispatched[0].worker_id.clone();

        // Seed `consecutive_failures = 1` so rollback would otherwise trip `circuit-open`.
        let cur = store.node_get(tid).unwrap().unwrap();
        let mut body = cur.body.clone();
        body["consecutive_failures"] = json!(1);
        store
            .node_put(
                &Caller::new("lead"),
                NodePutReq {
                    id: Some(tid.into()),
                    tags: cur.tags,
                    body,
                    expected_version: Some(cur.version),
                },
            )
            .unwrap();
        let state_id = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
        let mut ledger = dispatcher.load_ledger().unwrap();
        ledger.tasks.get_mut(tid).unwrap().consecutive_failures = 1;
        store
            .node_put(
                &Caller::new("lead"),
                NodePutReq {
                    id: Some(state_id),
                    tags: vec!["state".into()],
                    body: serde_json::to_value(&ledger).unwrap(),
                    expected_version: None,
                },
            )
            .unwrap();

        spawn
            .handle()
            .tool_stop(impromptu_swarm::AgentStopArgs {
                principal: w1,
                delete: Some(false),
                reason: Some("race_exit".into()),
            })
            .await
            .unwrap();

        let raced = Arc::new(AtomicUsize::new(0));
        let raced_c = Arc::clone(&raced);
        backend.arm_on_commit(move |pre, ops, inner| {
            let targets_task = pre.iter().any(
                |p| matches!(p, impromptu_store::Precondition::NodeVersion { id, .. } if id == tid),
            ) && ops.iter().any(|op| {
                matches!(op, CommitOp::PutNode { id: Some(id), .. } if id == tid)
            });
            if targets_task {
                raced_c.fetch_add(1, Ordering::SeqCst);
                backend_transition_task(inner, tid, "in_review", |_| {});
                return true;
            }
            false
        });

        let r2 = dispatcher.run_once().await.unwrap();
        assert_eq!(raced.load(Ordering::SeqCst), 1, "CAS race hook must fire");
        assert!(r2.failed.is_empty(), "CAS-rejected handoff must not fail: {r2:?}");
        assert!(r2.circuit_opened.is_empty(), "CAS-rejected handoff must not trip circuit: {r2:?}");
        assert!(r2.dispatched.is_empty(), "CAS-rejected handoff must not re-dispatch: {r2:?}");
        assert_eq!(count_failure_events(&store, tid), 0);
        assert!(
            r2.role_dispatched.iter().any(|d| d.role == "reviewer" && d.scope_id == tid),
            "reviewer must still dispatch after CAS-skipped handoff: {r2:?}"
        );

        let after = store.node_get(tid).unwrap().unwrap();
        assert!(after.tags.contains(&"status:in_review".to_string()), "tags={:?}", after.tags);
        assert!(!after.tags.contains(&"circuit-open".to_string()));
        let after_ledger = dispatcher.load_ledger().unwrap();
        assert_eq!(after_ledger.tasks[tid].consecutive_failures, 1);
        assert!(!after_ledger.tasks[tid].parked);

        spawn.handle().shutdown_all().await;
    }

    // Part B: `handle_task_failure` CAS race with a quiet `in_progress` edit (`active_form`)
    // re-reads and still rolls back/fails the genuinely exited worker.
    {
        let root = TempDir::new().unwrap();
        let (store, backend) = RaceInjectingBackend::new();
        let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

        let tid = "t-cas-quiet";
        put_task(&store, tid, "todo", 1, &["scope:swarm"], json!({}));
        let cfg = reviewer_pool_config(2);
        let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

        let r1 = dispatcher.run_once().await.unwrap();
        let w1 = r1.dispatched[0].worker_id.clone();

        spawn
            .handle()
            .tool_stop(impromptu_swarm::AgentStopArgs {
                principal: w1,
                delete: Some(true),
                reason: Some("crash_after_quiet_edit".into()),
            })
            .await
            .unwrap();

        let raced = Arc::new(AtomicUsize::new(0));
        let raced_c = Arc::clone(&raced);
        backend.arm_on_commit(move |pre, ops, inner| {
            let targets_task = pre.iter().any(
                |p| matches!(p, impromptu_store::Precondition::NodeVersion { id, .. } if id == tid),
            ) && ops.iter().any(|op| {
                matches!(
                    op,
                    CommitOp::PutNode { id: Some(id), body, .. }
                        if id == tid && body.get("status").and_then(Value::as_str) == Some("todo")
                )
            });
            if targets_task {
                raced_c.fetch_add(1, Ordering::SeqCst);
                backend_transition_task(inner, tid, "in_progress", |b| {
                    b["active_form"] = json!("flushing final log line");
                });
                return true;
            }
            false
        });

        let r2 = dispatcher.run_once().await.unwrap();
        assert_eq!(raced.load(Ordering::SeqCst), 1, "quiet-edit CAS hook must fire");
        assert_eq!(r2.failed, vec![tid]);
        assert_eq!(r2.dispatched.len(), 1, "task must re-dispatch after CAS retry rollback: {r2:?}");
        assert_eq!(count_failure_events(&store, tid), 1);
        let after = store.node_get(tid).unwrap().unwrap();
        assert_eq!(after.body["consecutive_failures"], json!(1));
        assert_eq!(after.body["active_form"], json!("flushing final log line"));

        spawn.handle().shutdown_all().await;
    }

    // Part C: `recover_interrupted_worker_task` (`supervisor_restarted`) CAS race with both a
    // concurrent `in_progress -> in_review` handoff and a quiet `in_progress` edit.
    {
        let root = TempDir::new().unwrap();
        let (store, backend) = RaceInjectingBackend::new();
        let (spawn1, _b1, _r1, _c1) = build_supervisor(store.clone(), &root, false);

        put_task(&store, "t-rec-handoff", "todo", 1, &["scope:ui"], json!({ "required_approvals": 1 }));
        put_task(&store, "t-rec-quiet", "todo", 2, &["scope:core"], json!({}));
        let cfg = reviewer_pool_config(1);
        let disp1 = TaskDispatcher::new(store.clone(), spawn1.handle(), cfg.clone()).unwrap();
        let r1 = disp1.run_once().await.unwrap();
        assert_eq!(r1.dispatched.len(), 2);
        let w_handoff = r1
            .dispatched
            .iter()
            .find(|d| d.task_id == "t-rec-handoff")
            .unwrap()
            .worker_id
            .clone();
        let w_quiet = r1
            .dispatched
            .iter()
            .find(|d| d.task_id == "t-rec-quiet")
            .unwrap()
            .worker_id
            .clone();

        spawn1.handle().shutdown_all().await;

        let (spawn2, _b2, _r2, _c2) = build_supervisor(store.clone(), &root, false);
        let disp2 = TaskDispatcher::new(store.clone(), spawn2.handle(), cfg).unwrap();

        let handoff_fired = Arc::new(AtomicUsize::new(0));
        let quiet_fired = Arc::new(AtomicUsize::new(0));
        let hf_c = Arc::clone(&handoff_fired);
        let qf_c = Arc::clone(&quiet_fired);
        backend.arm_on_commit(move |pre, ops, inner| {
            let is_rollback = |tid: &str| {
                pre.iter().any(|p| {
                    matches!(p, impromptu_store::Precondition::NodeVersion { id, .. } if id == tid)
                }) && ops.iter().any(|op| {
                    matches!(
                        op,
                        CommitOp::PutNode { id: Some(id), body, .. }
                            if id == tid
                                && body.get("status").and_then(Value::as_str) == Some("todo")
                    )
                })
            };
            if hf_c.load(Ordering::SeqCst) == 0 && is_rollback("t-rec-handoff") {
                hf_c.fetch_add(1, Ordering::SeqCst);
                backend_transition_task(inner, "t-rec-handoff", "in_review", |_| {});
            } else if qf_c.load(Ordering::SeqCst) == 0 && is_rollback("t-rec-quiet") {
                qf_c.fetch_add(1, Ordering::SeqCst);
                backend_transition_task(inner, "t-rec-quiet", "in_progress", |b| {
                    b["active_form"] = json!("quiet progress bump");
                });
            }
            hf_c.load(Ordering::SeqCst) > 0 && qf_c.load(Ordering::SeqCst) > 0
        });

        let r2 = disp2.run_once().await.unwrap();
        assert_eq!(handoff_fired.load(Ordering::SeqCst), 1);
        assert_eq!(quiet_fired.load(Ordering::SeqCst), 1);
        assert!(r2.failed.is_empty(), "restart recovery must not fail: {r2:?}");
        assert!(r2.circuit_opened.is_empty(), "restart recovery must not trip circuit: {r2:?}");

        let ho_node = store.node_get("t-rec-handoff").unwrap().unwrap();
        assert!(
            ho_node.tags.contains(&"status:in_review".to_string()),
            "CAS-raced handoff must stay in_review: {:?}",
            ho_node.tags
        );
        assert!(
            !r2.dispatched.iter().any(|d| d.task_id == "t-rec-handoff"),
            "handed-off task must not re-dispatch worker: {r2:?}"
        );
        assert!(
            r2.role_dispatched.iter().any(|d| d.role == "reviewer" && d.scope_id == "t-rec-handoff"),
            "reviewer must dispatch for CAS-raced handoff: {r2:?}"
        );
        assert!(
            impromptu_swarm::actor_get(&store, &w_handoff).unwrap().is_some(),
            "handed-off worker actor must not be deleted by skipped restart recovery"
        );

        assert!(
            r2.dispatched.iter().any(|d| d.task_id == "t-rec-quiet" && d.worker_id != w_quiet),
            "quiet-edited interrupted task must recover and re-dispatch: {r2:?}"
        );
        let q_node = store.node_get("t-rec-quiet").unwrap().unwrap();
        assert_eq!(
            q_node.body.get("consecutive_failures").and_then(Value::as_u64).unwrap_or(0),
            0
        );

        spawn2.handle().shutdown_all().await;
    }
}

#[tokio::test]
async fn stale_failure_skips_reassigned_worker_and_preserves_supervisor_restart_handoff() {
    // Part A: task reassigned to a newer `dispatched_worker` mid-sweep must NOT be rolled back or
    // have the newer worker's lock released by the prior worker's stale entry.
    {
        let root = TempDir::new().unwrap();
        let (store, backend) = RaceInjectingBackend::new();
        let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);

        let tid = "t-reassigned";
        put_task(&store, tid, "todo", 1, &["scope:swarm"], json!({}));
        let cfg = reviewer_pool_config(2);
        let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

        let r1 = dispatcher.run_once().await.unwrap();
        let w1 = r1.dispatched[0].worker_id.clone();
        spawn
            .handle()
            .tool_stop(impromptu_swarm::AgentStopArgs {
                principal: w1.clone(),
                delete: Some(false),
                reason: Some("old_worker_exited".into()),
            })
            .await
            .unwrap();

        let reassigned = Arc::new(AtomicUsize::new(0));
        let reassigned_c = Arc::clone(&reassigned);
        let lock_id = lock_node_id_for_task(tid);
        backend.arm_on_read(move |req, inner| {
            if matches!(req, impromptu_store::StoreRead::Node { id } if id == tid) {
                reassigned_c.fetch_add(1, Ordering::SeqCst);
                backend_transition_task(inner, tid, "in_progress", |b| {
                    b["dispatched_worker"] = json!("worker-newer-a9");
                });
                if let impromptu_store::StoreReadResult::Node(Some(ln)) =
                    inner.read(impromptu_store::StoreRead::Node { id: lock_id.clone() }).unwrap()
                {
                    let mut lbody = ln.body.clone();
                    lbody["worker"] = json!("worker-newer-a9");
                    inner
                        .commit(
                            &[],
                            &[CommitOp::PutNode {
                                id: Some(lock_id.clone()),
                                tags: ln.tags,
                                owner: ln.owner,
                                body: lbody,
                            }],
                        )
                        .unwrap();
                }
                return true;
            }
            false
        });

        let r2 = dispatcher.run_once().await.unwrap();
        assert_eq!(reassigned.load(Ordering::SeqCst), 1);
        assert!(r2.failed.is_empty(), "reassigned task must not fail: {r2:?}");
        assert!(r2.circuit_opened.is_empty());
        assert!(r2.dispatched.is_empty(), "reassigned task must not re-dispatch: {r2:?}");
        assert_eq!(count_failure_events(&store, tid), 0);

        let after = store.node_get(tid).unwrap().unwrap();
        assert!(after.tags.contains(&"status:in_progress".to_string()));
        assert_eq!(
            after.body.get("dispatched_worker").and_then(Value::as_str),
            Some("worker-newer-a9")
        );
        let lock_after = store
            .node_get(&lock_node_id_for_task(tid))
            .unwrap()
            .expect("newer worker lock must remain intact");
        assert_eq!(lock_after.body["worker"], json!("worker-newer-a9"));

        spawn.handle().shutdown_all().await;
    }

    // Part B: `supervisor_restarted` with a mid-sweep handoff on one task and a genuine stale
    // `in_progress` exit on another task preserves the handoff and recovers the genuine task.
    {
        let root = TempDir::new().unwrap();
        let (store, backend) = RaceInjectingBackend::new();
        let (spawn1, _b1, _r1, _c1) = build_supervisor(store.clone(), &root, false);

        put_task(&store, "t-sr-handoff", "todo", 1, &["scope:ui"], json!({ "required_approvals": 1 }));
        put_task(&store, "t-sr-genuine", "todo", 2, &["scope:core"], json!({}));
        let cfg = reviewer_pool_config(1);
        let disp1 = TaskDispatcher::new(store.clone(), spawn1.handle(), cfg.clone()).unwrap();
        let r1 = disp1.run_once().await.unwrap();
        assert_eq!(r1.dispatched.len(), 2);
        let w_genuine = r1
            .dispatched
            .iter()
            .find(|d| d.task_id == "t-sr-genuine")
            .unwrap()
            .worker_id
            .clone();

        spawn1.handle().shutdown_all().await;

        let (spawn2, _b2, _r2, _c2) = build_supervisor(store.clone(), &root, false);
        let disp2 = TaskDispatcher::new(store.clone(), spawn2.handle(), cfg).unwrap();

        let fired = Arc::new(AtomicUsize::new(0));
        let fired_c = Arc::clone(&fired);
        backend.arm_on_read(move |req, inner| {
            if matches!(req, impromptu_store::StoreRead::Node { id } if id == "t-sr-handoff") {
                fired_c.fetch_add(1, Ordering::SeqCst);
                backend_transition_task(inner, "t-sr-handoff", "in_review", |_| {});
                return true;
            }
            false
        });

        let r2 = disp2.run_once().await.unwrap();
        assert_eq!(fired.load(Ordering::SeqCst), 1);
        assert!(r2.failed.is_empty());
        assert!(r2.circuit_opened.is_empty());

        let ho = store.node_get("t-sr-handoff").unwrap().unwrap();
        assert!(ho.tags.contains(&"status:in_review".to_string()), "tags={:?}", ho.tags);
        assert!(!r2.dispatched.iter().any(|d| d.task_id == "t-sr-handoff"));
        assert!(r2.role_dispatched.iter().any(|d| d.role == "reviewer" && d.scope_id == "t-sr-handoff"));

        assert!(
            r2.dispatched.iter().any(|d| d.task_id == "t-sr-genuine" && d.worker_id != w_genuine),
            "genuine interrupted task must still recover and re-dispatch: {r2:?}"
        );
        spawn2.handle().shutdown_all().await;
    }
}

#[tokio::test]
async fn reap_preserves_open_scopes_locks_owned_work_and_reaps_terminal_deleted_past_rank_100() {
    use impromptu_swarm::checkpoint::{
        checkpoint_path_for_principal, write_checkpoint_atomic, PauseCheckpoint, ShutdownReason,
        PAUSE_CHECKPOINT_SCHEMA_VERSION,
    };
    use impromptu_swarm::role_pool::{
        role_slot_key, PoolBinding, RoleSlotState, ScopeDispatchRecord,
    };
    use impromptu_swarm::{
        actor_get, actor_upsert, mark_actor_offline, ActorUpsertReq, TaskDispatchRecord,
        STATE_PRE_PROMOTE_CHECKPOINT,
    };

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    store.seed_owner("human:owner").unwrap();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let sh = spawn.handle();
    let state_dir = root.path().join("spawn_state");

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        require_review_approval: true,
        auto_promote_approved: false,
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), sh.clone(), cfg).unwrap();

    let seed_offline_worker = |id: &str, handles: Vec<String>| {
        actor_upsert(
            &store,
            &Caller::new(id),
            ActorUpsertReq {
                id: Some(id.into()),
                handles,
                meta: Some(json!({"parent_agent_id": "lead"})),
                ..Default::default()
            },
        )
        .unwrap();
        mark_actor_offline(&store, id);
    };
    let seed_state_and_ckpt = |id: &str, scope_id: &str| -> (String, std::path::PathBuf) {
        let sid = format_state_node_id(&format!("agent:{id}"), STATE_PRE_PROMOTE_CHECKPOINT)
            .unwrap();
        store
            .commit_as(
                &Caller::new(id),
                &[],
                &[CommitOp::PutNode {
                    id: Some(sid.clone()),
                    tags: vec!["state".into()],
                    owner: format!("agent:{id}"),
                    body: json!({"scope_id": scope_id}),
                }],
            )
            .unwrap();
        let ckpt = checkpoint_path_for_principal(&state_dir, id).unwrap();
        write_checkpoint_atomic(
            &ckpt,
            &PauseCheckpoint {
                schema_version: PAUSE_CHECKPOINT_SCHEMA_VERSION,
                principal: id.into(),
                role: "worker".into(),
                scope_id: scope_id.into(),
                trace_id: format!("tr-{id}"),
                shutdown_reason: ShutdownReason::GracefulShutdown,
                created_at_ms: 1_000,
                ..Default::default()
            },
        )
        .unwrap();
        (sid, ckpt)
    };

    // 1. Open tasks that will drop past rank 100.
    put_task(
        &store,
        "t-old-prog-resume",
        "in_progress",
        1,
        &[],
        json!({"auto_dispatched": true, "dispatched_worker": "w-old-prog-resume-a1"}),
    );
    put_task(
        &store,
        "t-old-prog-pending-only",
        "in_progress",
        1,
        &[],
        json!({"auto_dispatched": true, "dispatched_worker": "w-old-prog-pending-only-a1"}),
    );
    put_task(
        &store,
        "t-old-rev",
        "in_review",
        1,
        &[],
        json!({"auto_dispatched": true, "dispatched_worker": "w-old-rev-a1"}),
    );
    put_task(
        &store,
        "t-old-app",
        "approved",
        1,
        &[],
        json!({"auto_dispatched": true, "dispatched_worker": "w-old-app-a1", "pending_cl": "777"}),
    );
    // Open thread and goal scopes.
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("thread-open-old".into()),
                tags: vec!["post".into()],
                body: json!({"text": "open discussion"}),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("goal-open-old".into()),
                tags: vec!["goal".into(), "status:in_progress".into()],
                body: json!({
                    "title": "open goal",
                    "status": "in_progress",
                    "owner": "agent:pm-goal-open-1",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    for child_id in ["goal-child-1", "goal-child-2"] {
        put_task(&store, child_id, "in_review", 3, &[], json!({}));
        store
            .edge_put_kind(
                &Caller::new("human:owner"),
                child_id,
                &Handle::Node("goal-open-old".into()),
                impromptu_swarm::edges::EDGE_KIND_SUBTASK_OF,
            )
            .unwrap();
    }
    // Legacy TAG_LOCK node (older than 160 newer nodes) protecting an unbound offline worker.
    store
        .commit_as(
            &Caller::new("lead"),
            &[],
            &[CommitOp::PutNode {
                id: Some("legacy-lock-old".into()),
                tags: vec!["lock".into()],
                owner: "agent:lead".into(),
                body: json!({"holder": "agent:w-legacy-locked"}),
            }],
        )
        .unwrap();
    // Unbound offline workers owning older open nodes (both `agent:<bare>` and legacy `<bare>`).
    store
        .commit_as(
            &Caller::new("w-owned-agent"),
            &[],
            &[CommitOp::PutNode {
                id: Some("doc-open-agent".into()),
                tags: vec!["doc".into()],
                owner: "agent:w-owned-agent".into(),
                body: json!({"title": "active draft"}),
            }],
        )
        .unwrap();
    store
        .backend()
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("doc-open-bare".into()),
                tags: vec!["doc".into()],
                owner: "w-owned-bare".into(),
                body: json!({"title": "legacy bare owner draft"}),
            }],
        )
        .unwrap();
    // Bound worker whose bound task is `done`, but who owns another older open task.
    put_task(
        &store,
        "t-done-with-other",
        "done",
        2,
        &[],
        json!({"dispatched_worker": "w-done-has-other-a1"}),
    );
    store
        .commit_as(
            &Caller::new("w-done-has-other-a1"),
            &[],
            &[CommitOp::PutNode {
                id: Some("t-other-open-old".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                owner: "agent:w-done-has-other-a1".into(),
                body: json!({"title": "secondary open task", "status": "in_progress"}),
            }],
        )
        .unwrap();

    // 2. Terminal and truly deleted tasks past rank 100 (MUST still be reaped).
    put_task(
        &store,
        "t-old-done",
        "done",
        2,
        &[],
        json!({"dispatched_worker": "w-old-done-a1"}),
    );
    put_task(
        &store,
        "t-old-archived",
        "archived",
        2,
        &[],
        json!({"dispatched_worker": "w-old-archived-a1"}),
    );
    put_task(
        &store,
        "t-old-blocked",
        "blocked",
        2,
        &["parked"],
        json!({"dispatched_worker": "w-old-blocked-a1"}),
    );
    put_task(
        &store,
        "t-old-deleted",
        "in_progress",
        2,
        &[],
        json!({"dispatched_worker": "w-old-deleted-a1"}),
    );
    store
        .commit_as(
            &Caller::new("human:owner"),
            &[],
            &[CommitOp::DeleteNode { id: "t-old-deleted".into(), actor: "human:owner".into() }],
        )
        .unwrap();

    // 3. Seed offline ephemeral workers + ledger with > 64 tracked scope IDs (70 batch tasks).
    struct PreservedWorker {
        id: String,
        state_id: Option<String>,
        ckpt: Option<std::path::PathBuf>,
    }
    let mut ledger = DispatchLedger::default();
    let mut preserved: Vec<PreservedWorker> = Vec::new();

    for (wid, tid, resumable, pending_resume, expect_ckpt) in [
        ("w-old-prog-resume-a1", "t-old-prog-resume", true, true, true),
        ("w-old-prog-pending-only-a1", "t-old-prog-pending-only", false, true, true),
        ("w-old-rev-a1", "t-old-rev", true, false, true),
        ("w-old-app-a1", "t-old-app", false, false, false),
    ] {
        seed_offline_worker(wid, vec!["ephemeral".into(), format!("ephemeral_for:{tid}")]);
        let (sid, ckpt) = seed_state_and_ckpt(wid, tid);
        preserved.push(PreservedWorker {
            id: wid.into(),
            state_id: Some(sid),
            ckpt: expect_ckpt.then_some(ckpt),
        });
        let mut rec = TaskDispatchRecord {
            dispatch_attempts: 1,
            last_worker: Some(wid.into()),
            ..Default::default()
        };
        rec.role_slots.insert(
            role_slot_key("worker", 1),
            RoleSlotState {
                role: "worker".into(),
                binding: PoolBinding::TaskClaim,
                principal: wid.into(),
                resumable,
                pending_resume,
                ..Default::default()
            },
        );
        ledger.tasks.insert(tid.into(), rec);
    }
    seed_offline_worker(
        "r-old-rev-s1",
        vec!["ephemeral".into(), "ephemeral_for:t-old-rev".into()],
    );
    let (rev_sid, rev_ckpt) = seed_state_and_ckpt("r-old-rev-s1", "t-old-rev");
    preserved.push(PreservedWorker {
        id: "r-old-rev-s1".into(),
        state_id: Some(rev_sid),
        ckpt: Some(rev_ckpt),
    });
    ledger.tasks.get_mut("t-old-rev").unwrap().role_slots.insert(
        role_slot_key("reviewer", 1),
        RoleSlotState {
            role: "reviewer".into(),
            binding: PoolBinding::TaskReview,
            principal: "r-old-rev-s1".into(),
            ..Default::default()
        },
    );

    seed_offline_worker("w-thread-open-1", vec!["ephemeral".into()]);
    let (thr_sid, thr_ckpt) = seed_state_and_ckpt("w-thread-open-1", "thread-open-old");
    preserved.push(PreservedWorker {
        id: "w-thread-open-1".into(),
        state_id: Some(thr_sid),
        ckpt: Some(thr_ckpt),
    });
    let mut thr_rec = ScopeDispatchRecord::default();
    thr_rec.role_slots.insert(
        role_slot_key("chat", 1),
        RoleSlotState {
            role: "chat".into(),
            binding: PoolBinding::Role,
            principal: "w-thread-open-1".into(),
            ..Default::default()
        },
    );
    ledger.thread_scopes.insert("thread-open-old".into(), thr_rec);

    seed_offline_worker("pm-goal-open-1", vec!["ephemeral".into()]);
    let (goal_sid, goal_ckpt) = seed_state_and_ckpt("pm-goal-open-1", "goal-open-old");
    preserved.push(PreservedWorker {
        id: "pm-goal-open-1".into(),
        state_id: Some(goal_sid),
        ckpt: Some(goal_ckpt),
    });
    let mut goal_rec = ScopeDispatchRecord::default();
    goal_rec.role_slots.insert(
        role_slot_key("pm", 1),
        RoleSlotState {
            role: "pm".into(),
            binding: PoolBinding::GoalShepherd,
            principal: "pm-goal-open-1".into(),
            ..Default::default()
        },
    );
    ledger.goal_scopes.insert("goal-open-old".into(), goal_rec);

    for (wid, handles) in [
        ("w-legacy-locked", vec!["ephemeral".into()]),
        ("w-owned-agent", vec!["ephemeral".into()]),
        ("w-owned-bare", vec!["ephemeral".into()]),
        (
            "w-done-has-other-a1",
            vec!["ephemeral".into(), "ephemeral_for:t-done-with-other".into()],
        ),
    ] {
        seed_offline_worker(wid, handles);
        preserved.push(PreservedWorker { id: wid.into(), state_id: None, ckpt: None });
    }

    // 70 additional open tasks (> MAX_SNAPSHOT_READS = 64) to verify multi-batch snapshot lookups.
    for i in 0..70 {
        let tid = format!("t-batch-rev-{i:03}");
        let wid = format!("w-batch-rev-{i:03}-a1");
        put_task(
            &store,
            &tid,
            "in_review",
            3,
            &[],
            json!({"auto_dispatched": true, "dispatched_worker": wid}),
        );
        seed_offline_worker(&wid, vec!["ephemeral".into(), format!("ephemeral_for:{tid}")]);
        let mut rec = TaskDispatchRecord {
            dispatch_attempts: 1,
            last_worker: Some(wid.clone()),
            ..Default::default()
        };
        rec.role_slots.insert(
            role_slot_key("worker", 1),
            RoleSlotState {
                role: "worker".into(),
                binding: PoolBinding::TaskClaim,
                principal: wid.clone(),
                resumable: true,
                ..Default::default()
            },
        );
        ledger.tasks.insert(tid, rec);
        preserved.push(PreservedWorker { id: wid, state_id: None, ckpt: None });
    }

    // Terminal / deleted bound workers.
    let expected_reaped = [
        ("w-old-done-a1", "t-old-done"),
        ("w-old-archived-a1", "t-old-archived"),
        ("w-old-blocked-a1", "t-old-blocked"),
        ("w-old-deleted-a1", "t-old-deleted"),
        ("w-old-missing-a1", "t-never-existed"),
    ];
    for (wid, tid) in expected_reaped {
        seed_offline_worker(wid, vec!["ephemeral".into(), format!("ephemeral_for:{tid}")]);
    }
    seed_ledger(&store, "lead", &ledger);

    // 4. Flood > 500 newer unrelated nodes PLUS > 100 newer infra/terminal nodes owned by
    // `agent:w-owned-agent` so every open task/scope/lock/doc above sits well past rank 500.
    let human_flood: Vec<CommitOp> = (0..520)
        .map(|i| CommitOp::PutNode {
            id: Some(format!("msg-flood-{i:03}")),
            tags: vec!["message".into()],
            owner: "human:owner".into(),
            body: json!({"text": format!("unrelated message {i}")}),
        })
        .collect();
    store.commit_as(&Caller::new("human:owner"), &[], &human_flood).unwrap();
    let mut owned_flood = Vec::with_capacity(120);
    for i in 0..40 {
        owned_flood.push(CommitOp::PutNode {
            id: Some(format!("msg-owned-{i:03}")),
            tags: vec!["message".into()],
            owner: "agent:w-owned-agent".into(),
            body: json!({"text": format!("owned msg {i}")}),
        });
        owned_flood.push(CommitOp::PutNode {
            id: Some(format!("state:agent:w-owned-agent:k{i}")),
            tags: vec!["state".into()],
            owner: "agent:w-owned-agent".into(),
            body: json!({"i": i}),
        });
        owned_flood.push(CommitOp::PutNode {
            id: Some(format!("t-owned-done-{i:03}")),
            tags: vec!["task".into(), "status:done".into()],
            owner: "agent:w-owned-agent".into(),
            body: json!({"title": "closed", "status": "done"}),
        });
    }
    store.backend().commit(&[], &owned_flood).unwrap();

    // 5. Run sweep and verify zero false reaps and exact terminal/deleted reaps.
    let rep = dispatcher.run_once().await.unwrap();
    let mut reaped = rep.reaped_workers.clone();
    reaped.sort();
    let mut want_reaped: Vec<String> =
        expected_reaped.iter().map(|(w, _)| (*w).to_string()).collect();
    want_reaped.sort();
    assert_eq!(reaped, want_reaped, "unexpected reap set: {rep:?}");

    for (wid, _) in expected_reaped {
        assert!(actor_get(&store, wid).unwrap().is_none(), "{wid} must be reaped");
    }
    for pw in &preserved {
        assert!(
            actor_get(&store, &pw.id).unwrap().is_some(),
            "open/retained worker {} must NOT be reaped past rank 100",
            pw.id
        );
        if let Some(sid) = &pw.state_id {
            assert!(
                store.node_get(sid).unwrap().is_some_and(|n| !n.deleted),
                "state node {sid} for {} must survive",
                pw.id
            );
        }
        if let Some(ckpt) = &pw.ckpt {
            assert!(ckpt.is_file(), "checkpoint {} for {} must survive", ckpt.display(), pw.id);
        }
    }

    sh.shutdown_all().await;
}

#[test]
fn watchdog_sweep_preserves_open_workers_locks_owned_work_and_nudges_past_rank_100() {
    use impromptu_swarm::actor_bridge::WatchdogSkipReason;
    use impromptu_swarm::{
        actor_upsert, mark_actor_offline, ActorUpsertReq, CapacityWatchdogConfig, NudgeKind,
        SwarmCapacityWatchdog,
    };

    let store = open_memory_store_with_swarm();
    let lead = Caller::new("lead");

    // Seed open tasks, terminal task, legacy lock, and owned open node BEFORE flooding 160 nodes.
    put_task(
        &store,
        "t-wd-rev",
        "in_review",
        1,
        &[],
        json!({"dispatched_worker": "w-wd-rev"}),
    );
    put_task(
        &store,
        "t-wd-app",
        "approved",
        1,
        &[],
        json!({"dispatched_worker": "w-wd-app"}),
    );
    put_task(
        &store,
        "t-wd-stalled",
        "in_progress",
        1,
        &[],
        json!({"dispatched_worker": "w-wd-stalled"}),
    );
    put_task(&store, "t-wd-done", "done", 2, &[], json!({"dispatched_worker": "w-wd-done"}));
    store
        .commit_as(
            &lead,
            &[],
            &[CommitOp::PutNode {
                id: Some("lock-wd-old".into()),
                tags: vec!["lock".into()],
                owner: "agent:lead".into(),
                body: json!({"holder": "agent:w-wd-locked"}),
            }],
        )
        .unwrap();
    store
        .commit_as(
            &Caller::new("w-wd-owned"),
            &[],
            &[CommitOp::PutNode {
                id: Some("doc-wd-owned".into()),
                tags: vec!["doc".into()],
                owner: "agent:w-wd-owned".into(),
                body: json!({"title": "open owned doc"}),
            }],
        )
        .unwrap();

    for (id, handles, working_on, offline) in [
        ("w-wd-rev", vec!["ephemeral", "ephemeral_for:t-wd-rev"], None, true),
        ("w-wd-app", vec!["ephemeral", "ephemeral_for:t-wd-app"], None, true),
        (
            "w-wd-stalled",
            vec!["ephemeral", "ephemeral_for:t-wd-stalled"],
            Some("t-wd-stalled"),
            false,
        ),
        ("w-wd-locked", vec!["ephemeral"], None, true),
        ("w-wd-owned", vec!["ephemeral"], None, true),
        ("w-wd-done", vec!["ephemeral", "ephemeral_for:t-wd-done"], None, true),
        ("w-wd-missing", vec!["ephemeral", "ephemeral_for:t-wd-missing"], None, true),
    ] {
        actor_upsert(
            &store,
            &Caller::new(id),
            ActorUpsertReq {
                id: Some(id.into()),
                handles: handles.into_iter().map(str::to_string).collect(),
                working_on: working_on.map(str::to_string),
                meta: Some(json!({"parent_agent_id": "lead", "active_turn": !offline})),
                ..Default::default()
            },
        )
        .unwrap();
        if offline {
            mark_actor_offline(&store, id);
        }
    }

    let stalled_ts = store.node_get("t-wd-stalled").unwrap().unwrap().updated_at;

    // Flood 160 unrelated messages + 120 infra/terminal nodes owned by `w-wd-owned`.
    let human_flood: Vec<CommitOp> = (0..160)
        .map(|i| CommitOp::PutNode {
            id: Some(format!("wd-msg-{i:03}")),
            tags: vec!["message".into()],
            owner: "human:owner".into(),
            body: json!({"text": format!("msg {i}")}),
        })
        .collect();
    store.commit_as(&Caller::new("human:owner"), &[], &human_flood).unwrap();
    let mut owned_flood = Vec::with_capacity(120);
    for i in 0..60 {
        owned_flood.push(CommitOp::PutNode {
            id: Some(format!("wd-owned-msg-{i:03}")),
            tags: vec!["message".into()],
            owner: "agent:w-wd-owned".into(),
            body: json!({"text": format!("owned msg {i}")}),
        });
        owned_flood.push(CommitOp::PutNode {
            id: Some(format!("wd-owned-done-{i:03}")),
            tags: vec!["task".into(), "status:done".into()],
            owner: "agent:w-wd-owned".into(),
            body: json!({"title": "done", "status": "done"}),
        });
    }
    store.backend().commit(&[], &owned_flood).unwrap();

    let mut wd = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
        enabled: true,
        stall_checkpoint_secs: 60,
        stall_escalate_secs: 300,
        nudge_cooldown_secs: 60,
        ..Default::default()
    });
    let rep = wd.sweep(&store, &lead, stalled_ts + 90_000).unwrap();

    let mut retired = rep.retired_workers.clone();
    retired.sort();
    assert_eq!(retired, vec!["w-wd-done", "w-wd-missing"], "rep={rep:?}");

    for keep in ["w-wd-rev", "w-wd-app", "w-wd-stalled", "w-wd-locked", "w-wd-owned"] {
        assert!(!rep.retired_workers.contains(&keep.to_string()), "{keep} must not retire");
    }
    assert!(
        rep.skipped_workers
            .iter()
            .any(|s| s.principal == "w-wd-locked" && s.reason == WatchdogSkipReason::ActivePathLock),
        "legacy lock past rank 100 must skip with ActivePathLock: {:?}",
        rep.skipped_workers
    );
    let owned_entry = rep.agents.iter().find(|a| a.principal == "w-wd-owned").unwrap();
    assert_eq!(owned_entry.open_node_count, 1);
    assert!(
        rep.nudges
            .iter()
            .any(|n| n.node_id == "t-wd-stalled" && n.kind == NudgeKind::Checkpoint),
        "in_progress task past rank 100 must still emit stall checkpoint nudge: {:?}",
        rep.nudges
    );
}

#[test]
fn paused_in_progress_resumes_outrank_fresh_todo_and_reserve_scopes_while_deferred() {
    use impromptu_swarm::role_pool::{role_slot_key, PoolBinding, RoleLifecycle, RoleSlotState};
    use impromptu_swarm::task_dispatch::TaskDispatchRecord;
    use impromptu_swarm::{
        BucketScaleEntry, QuotaScalePhase, QuotaScaleState, RolePoolConfig, RolePoolControlState,
        RolePoolStopEntry, ScopeHoldPolicy, EDGE_KIND_RELATES_TO, STATE_ROLE_POOL_STOPPED_NODE_ID,
        TAG_HOLD_PENDING,
    };
    use std::collections::BTreeMap;

    let isolated_cfg = |policy: ScopeHoldPolicy, max_concurrent_tasks: usize| TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks,
        scope_hold_policy: policy,
        dev_workspace: Some(SpawnWorkspace {
            backend: Some("tempdir".into()),
            fork: false,
            ..SpawnWorkspace::default()
        }),
        ..TaskDispatchConfig::default()
    };

    let make_pending_resume_record = |principal: &str, next_retry_at_ms: Option<i64>| {
        let mut rec = TaskDispatchRecord {
            next_retry_at_ms,
            ..TaskDispatchRecord::default()
        };
        rec.role_slots.insert(
            role_slot_key("worker", 1),
            RoleSlotState {
                role: "worker".into(),
                seat: 1,
                binding: PoolBinding::TaskClaim,
                lifecycle: RoleLifecycle::Scoped,
                principal: principal.into(),
                active: false,
                pending_resume: true,
                resumable: true,
                ..Default::default()
            },
        );
        rec
    };

    // (a) Newer paused/review-returned `in_progress` P1 resumes (both `pending_resume` and
    // `needs_redispatch`) outrank older fresh `todo` P1 sharing a scope, without inflating
    // `plan.active_in_flight`.
    {
        let store = open_memory_store_with_swarm();
        put_task(
            &store,
            "t-todo-old",
            "todo",
            1,
            &[],
            json!({ "created_at": 1_000, "created_ms": Value::Null, "file_scopes": ["src/a.rs"] }),
        );
        put_task(
            &store,
            "t-resume-new",
            "in_progress",
            1,
            &[],
            json!({
                "created_at": 9_000,
                "created_ms": Value::Null,
                "auto_dispatched": true,
                "dispatched_worker": "worker-t-resume-new",
                "file_scopes": ["src/a.rs"],
            }),
        );
        put_task(
            &store,
            "t-todo-old-b",
            "todo",
            1,
            &[],
            json!({ "created_at": 1_000, "created_ms": Value::Null, "file_scopes": ["src/b.rs"] }),
        );
        put_task(
            &store,
            "t-redisp-new",
            "in_progress",
            1,
            &[],
            json!({
                "created_at": 9_500,
                "created_ms": Value::Null,
                "auto_dispatched": true,
                "needs_redispatch": true,
                "file_scopes": ["src/b.rs"],
            }),
        );
        let mut ledger = DispatchLedger::default();
        ledger.tasks.insert(
            "t-resume-new".into(),
            make_pending_resume_record("worker-t-resume-new", None),
        );
        let nodes = store.node_query(Default::default()).unwrap();
        let edges = store.edge_list(None, None).unwrap();
        let plan = plan_dispatch_cycle(
            20_000,
            &isolated_cfg(ScopeHoldPolicy::InReview, 4),
            &nodes,
            &LockIndex::default(),
            &edges,
            &HashSet::new(),
            &ledger,
        );
        assert_eq!(plan.active_in_flight, 0, "paused resumes must not consume active_in_flight");
        let dispatched: Vec<&str> = plan.dispatches.iter().map(|d| d.task_id.as_str()).collect();
        assert_eq!(dispatched, vec!["t-resume-new", "t-redisp-new"]);
        assert_eq!(plan.deferred_lock_conflicts, vec!["t-todo-old", "t-todo-old-b"]);
    }

    // (b) Paused P1 deferred on scope A (by an active task, or awaiting `!retry_ready` backoff,
    // or soft-overlapped against an approved task, or WIP-capped in another pool) holds scope B
    // against fresh `todo` P1/P2 in both main and soft-overlap passes, while `ScopeHoldPolicy::Soft`
    // and non-isolated dispatch still release scopes as before.
    {
        let store = open_memory_store_with_swarm();
        // Active task holds Cargo.lock.
        put_task(
            &store,
            "t-active",
            "in_progress",
            1,
            &[],
            json!({
                "auto_dispatched": true,
                "dispatched_worker": "worker-active",
                "file_scopes": ["Cargo.lock"],
            }),
        );
        // Paused P1 resume overlaps t-active on Cargo.lock and also owns config.rs.
        put_task(
            &store,
            "t-paused-conflict",
            "in_progress",
            1,
            &[],
            json!({
                "created_at": 5_000,
                "created_ms": Value::Null,
                "auto_dispatched": true,
                "file_scopes": ["Cargo.lock", "src/config.rs"],
            }),
        );
        // Paused P1 resume awaiting retry_ready backoff owns backoff.rs.
        put_task(
            &store,
            "t-paused-backoff",
            "in_progress",
            1,
            &[],
            json!({
                "created_at": 6_000,
                "created_ms": Value::Null,
                "auto_dispatched": true,
                "file_scopes": ["src/backoff.rs"],
            }),
        );
        // Approved task creates a soft-overlap hint on soft.rs (released under InReview policy).
        put_task(
            &store,
            "t-approved-soft",
            "approved",
            1,
            &[],
            json!({ "file_scopes": ["src/soft.rs"] }),
        );
        // Paused P1 resume on [soft.rs, soft_other.rs] goes to soft_overlap_candidates; fresh todo
        // on soft_other.rs must NOT steal soft_other.rs in the main pass before it resumes.
        put_task(
            &store,
            "t-paused-soft",
            "in_progress",
            1,
            &[],
            json!({
                "created_at": 7_000,
                "created_ms": Value::Null,
                "auto_dispatched": true,
                "needs_redispatch": true,
                "file_scopes": ["src/soft.rs", "src/soft_other.rs"],
            }),
        );
        // Fresh todo P1 and P2 tasks targeting those reserved secondary scopes.
        put_task(
            &store,
            "t-todo-p1-cfg",
            "todo",
            1,
            &[],
            json!({ "created_at": 1_000, "created_ms": Value::Null, "file_scopes": ["src/config.rs"] }),
        );
        put_task(
            &store,
            "t-todo-p2-cfg",
            "todo",
            2,
            &[],
            json!({ "created_at": 1_000, "created_ms": Value::Null, "file_scopes": ["src/config.rs"] }),
        );
        put_task(
            &store,
            "t-todo-p1-backoff",
            "todo",
            1,
            &[],
            json!({ "created_at": 1_000, "created_ms": Value::Null, "file_scopes": ["src/backoff.rs"] }),
        );
        put_task(
            &store,
            "t-todo-p2-backoff-soft",
            "todo",
            2,
            &[],
            json!({
                "created_at": 1_000,
                "created_ms": Value::Null,
                "file_scopes": ["src/soft.rs", "src/backoff.rs"],
            }),
        );
        put_task(
            &store,
            "t-todo-p1-soft-other",
            "todo",
            1,
            &[],
            json!({ "created_at": 1_000, "created_ms": Value::Null, "file_scopes": ["src/soft_other.rs"] }),
        );
        // Disjoint fresh todo still dispatches freely.
        put_task(
            &store,
            "t-todo-disjoint",
            "todo",
            2,
            &[],
            json!({ "created_at": 1_000, "created_ms": Value::Null, "file_scopes": ["src/free.rs"] }),
        );

        let mut ledger = DispatchLedger::default();
        ledger.tasks.insert(
            "t-paused-conflict".into(),
            make_pending_resume_record("worker-paused-conflict", None),
        );
        ledger.tasks.insert(
            "t-paused-backoff".into(),
            make_pending_resume_record("worker-paused-backoff", Some(50_000)),
        );
        let running: HashSet<String> = ["worker-active".to_string()].into_iter().collect();
        let nodes = store.node_query(Default::default()).unwrap();
        let edges = store.edge_list(None, None).unwrap();

        let plan = plan_dispatch_cycle(
            20_000,
            &isolated_cfg(ScopeHoldPolicy::InReview, 10),
            &nodes,
            &LockIndex::default(),
            &edges,
            &running,
            &ledger,
        );
        assert_eq!(plan.active_in_flight, 1, "only live t-active counts toward active_in_flight");
        let dispatched: Vec<&str> = plan.dispatches.iter().map(|d| d.task_id.as_str()).collect();
        assert_eq!(dispatched, vec!["t-todo-disjoint", "t-paused-soft"], "{plan:?}");

        let conflict_holder = |tid: &str| -> Option<&str> {
            plan.deferred_scope_conflicts
                .iter()
                .find(|c| c.task_id == tid)
                .map(|c| c.holder_task_id.as_str())
        };
        assert_eq!(conflict_holder("t-paused-conflict"), Some("t-active"));
        assert_eq!(conflict_holder("t-todo-p1-cfg"), Some("t-paused-conflict"));
        assert_eq!(conflict_holder("t-todo-p2-cfg"), Some("t-paused-conflict"));
        assert_eq!(conflict_holder("t-todo-p1-backoff"), Some("t-paused-backoff"));
        assert_eq!(conflict_holder("t-todo-p2-backoff-soft"), Some("t-paused-backoff"));
        assert_eq!(conflict_holder("t-todo-p1-soft-other"), Some("t-paused-soft"));

        // Under ScopeHoldPolicy::Soft, deferred resumes release their scopes as before.
        let plan_soft = plan_dispatch_cycle(
            20_000,
            &isolated_cfg(ScopeHoldPolicy::Soft, 10),
            &nodes,
            &LockIndex::default(),
            &edges,
            &running,
            &ledger,
        );
        assert!(plan_soft.deferred_scope_conflicts.is_empty(), "{plan_soft:?}");
        let soft_ids: HashSet<&str> =
            plan_soft.dispatches.iter().map(|d| d.task_id.as_str()).collect();
        assert!(soft_ids.contains("t-todo-p1-backoff"), "{soft_ids:?}");
        assert!(soft_ids.contains("t-todo-p1-cfg"), "{soft_ids:?}");

        // In non-isolated mode (dev_workspace: None), deferred backoff resumes do NOT hold scopes.
        let mut non_iso_cfg = isolated_cfg(ScopeHoldPolicy::InReview, 10);
        non_iso_cfg.dev_workspace = None;
        let plan_non_iso = plan_dispatch_cycle(
            20_000,
            &non_iso_cfg,
            &nodes,
            &LockIndex::default(),
            &edges,
            &running,
            &ledger,
        );
        assert!(plan_non_iso.deferred_scope_conflicts.is_empty(), "{plan_non_iso:?}");
        let non_iso_ids: HashSet<&str> =
            plan_non_iso.dispatches.iter().map(|d| d.task_id.as_str()).collect();
        assert!(non_iso_ids.contains("t-todo-p1-backoff"), "{non_iso_ids:?}");
    }

    // (c) Fresh `todo` P0, higher `QuotaAdmissionClass` when scaled, and upstream `depends_on`
    // tasks are never starved by a paused/deferred/backoff P1 resume.
    {
        let store = open_memory_store_with_swarm();
        put_task(
            &store,
            "t-p1-backoff",
            "in_progress",
            1,
            &[],
            json!({
                "auto_dispatched": true,
                "file_scopes": ["src/hot.rs", "src/interactive.rs"],
            }),
        );
        put_task(
            &store,
            "t-p0-todo",
            "todo",
            0,
            &[],
            json!({ "file_scopes": ["src/hot.rs"] }),
        );
        put_task(
            &store,
            "t-interactive-p2",
            "todo",
            2,
            &[],
            json!({ "interactive": true, "file_scopes": ["src/interactive.rs"] }),
        );
        // Paused P1 depends_on fresh todo P2 on shared dep.rs: P1 has incomplete deps so must NOT
        // block its upstream prerequisite.
        put_task(
            &store,
            "t-upstream-p2",
            "todo",
            2,
            &[],
            json!({ "file_scopes": ["src/dep.rs"] }),
        );
        put_task(
            &store,
            "t-downstream-p1-paused",
            "in_progress",
            1,
            &[],
            json!({
                "auto_dispatched": true,
                "needs_redispatch": true,
                "file_scopes": ["src/dep.rs"],
            }),
        );
        store
            .commit_as(
                &Caller::new("lead"),
                &[],
                &[CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "t-downstream-p1-paused".into(),
                    dst: Handle::Node("t-upstream-p2".into()),
                    kind: Some(EDGE_KIND_DEPENDS_ON.into()),
                }],
            )
            .unwrap();

        // Install a scaled quota overlay so `QuotaAdmissionClass` is active.
        let overlay_id = format!("{}prio", QuotaScaleState::OVERLAY_NODE_ID_PREFIX);
        let overlay = QuotaScaleState {
            updated_at_ms: 19_000,
            buckets: BTreeMap::from([(
                "bucket:q".into(),
                BucketScaleEntry {
                    bucket_key: "bucket:q".into(),
                    bucket_id: "q".into(),
                    models: vec!["model-q".into()],
                    phase: QuotaScalePhase::ScaledDown,
                    step: 1,
                    steps: 5,
                    scale_bps: 5_000,
                    min_concurrent: 4,
                    headroom_bps: 5_000,
                    signal: "ext.q".into(),
                    reason: "scaled".into(),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        };
        store
            .node_put(
                &Caller::store(),
                NodePutReq {
                    id: Some(overlay_id),
                    tags: vec!["state".into()],
                    body: serde_json::to_value(&overlay).unwrap(),
                    expected_version: None,
                },
            )
            .unwrap();

        let mut ledger = DispatchLedger::default();
        ledger.tasks.insert(
            "t-p1-backoff".into(),
            make_pending_resume_record("worker-p1-backoff", Some(50_000)),
        );
        let mut cfg = isolated_cfg(ScopeHoldPolicy::InReview, 6);
        cfg.default_worker_model = Some("model-q".into());
        let nodes = store.node_query(Default::default()).unwrap();
        let edges = store.edge_list(None, None).unwrap();
        let plan = plan_dispatch_cycle(
            20_000,
            &cfg,
            &nodes,
            &LockIndex::default(),
            &edges,
            &HashSet::new(),
            &ledger,
        );
        let dispatched: Vec<&str> = plan.dispatches.iter().map(|d| d.task_id.as_str()).collect();
        assert_eq!(
            dispatched,
            vec!["t-interactive-p2", "t-p0-todo", "t-upstream-p2"],
            "{plan:?}"
        );
        assert!(plan.deferred_blocked.contains(&"t-downstream-p1-paused".to_string()));
        assert!(plan.deferred_scope_conflicts.is_empty(), "{plan:?}");
    }

    // (d) Two overlapping paused P1 resumes never deadlock:
    //   d1: both retry_ready -> earlier-created one dispatches cleanly.
    //   d2: one in !retry_ready backoff, one retry_ready -> ready resume dispatches cleanly.
    //   d3: earlier paused blocked on scope A, later paused shares scope B -> later paused dispatches.
    {
        let store = open_memory_store_with_swarm();
        // d1:
        put_task(
            &store,
            "t-d1-a",
            "in_progress",
            1,
            &[],
            json!({
                "created_at": 1_000,
                "created_ms": Value::Null,
                "auto_dispatched": true,
                "needs_redispatch": true,
                "file_scopes": ["src/d1.rs"],
            }),
        );
        put_task(
            &store,
            "t-d1-b",
            "in_progress",
            1,
            &[],
            json!({
                "created_at": 2_000,
                "created_ms": Value::Null,
                "auto_dispatched": true,
                "needs_redispatch": true,
                "file_scopes": ["src/d1.rs"],
            }),
        );
        // d2:
        put_task(
            &store,
            "t-d2-backoff",
            "in_progress",
            1,
            &[],
            json!({
                "created_at": 1_000,
                "created_ms": Value::Null,
                "auto_dispatched": true,
                "file_scopes": ["src/d2.rs"],
            }),
        );
        put_task(
            &store,
            "t-d2-ready",
            "in_progress",
            1,
            &[],
            json!({
                "created_at": 2_000,
                "created_ms": Value::Null,
                "auto_dispatched": true,
                "needs_redispatch": true,
                "file_scopes": ["src/d2.rs"],
            }),
        );
        // d3:
        put_task(
            &store,
            "t-d3-active",
            "in_progress",
            1,
            &[],
            json!({
                "auto_dispatched": true,
                "dispatched_worker": "worker-d3-active",
                "file_scopes": ["src/d3_a.rs"],
            }),
        );
        put_task(
            &store,
            "t-d3-paused-1",
            "in_progress",
            1,
            &[],
            json!({
                "created_at": 1_000,
                "created_ms": Value::Null,
                "auto_dispatched": true,
                "needs_redispatch": true,
                "file_scopes": ["src/d3_a.rs", "src/d3_b.rs"],
            }),
        );
        put_task(
            &store,
            "t-d3-paused-2",
            "in_progress",
            1,
            &[],
            json!({
                "created_at": 2_000,
                "created_ms": Value::Null,
                "auto_dispatched": true,
                "needs_redispatch": true,
                "file_scopes": ["src/d3_b.rs"],
            }),
        );

        let mut ledger = DispatchLedger::default();
        ledger.tasks.insert(
            "t-d2-backoff".into(),
            make_pending_resume_record("worker-d2-backoff", Some(50_000)),
        );
        let running: HashSet<String> = ["worker-d3-active".to_string()].into_iter().collect();
        let nodes = store.node_query(Default::default()).unwrap();
        let edges = store.edge_list(None, None).unwrap();
        let plan = plan_dispatch_cycle(
            20_000,
            &isolated_cfg(ScopeHoldPolicy::InReview, 10),
            &nodes,
            &LockIndex::default(),
            &edges,
            &running,
            &ledger,
        );
        let dispatched: Vec<&str> = plan.dispatches.iter().map(|d| d.task_id.as_str()).collect();
        assert_eq!(dispatched, vec!["t-d1-a", "t-d2-ready", "t-d3-paused-2"], "{plan:?}");
    }

    // (e) Paused `in_progress` tasks that are parked, waiting:human:*, superseded,
    // paused_by_amend, model-cooled, blocked-pool, or have incomplete deps MUST NOT hold scopes
    // (both when retry_ready and when awaiting !retry_ready backoff).
    {
        let store = open_memory_store_with_swarm();
        store.seed_owner("human:owner").unwrap();
        let now_ms = 20_000i64;
        // Cooldown mark for `model-cooled`.
        let hot_sid = format_state_node_id("agent:w0", "quota.mark.model-cooled").unwrap();
        store
            .node_put(
                &Caller::new("w0"),
                NodePutReq {
                    id: Some(hot_sid),
                    tags: vec!["state".into(), "quota_state".into()],
                    body: json!({ "until_ms": (now_ms + 60_000) as u64, "marked_at_ms": now_ms as u64 }),
                    expected_version: None,
                },
            )
            .unwrap();
        // Stopped pool `stopped-role`.
        let ctrl = RolePoolControlState {
            stopped: BTreeMap::from([(
                "stopped-role".into(),
                RolePoolStopEntry {
                    reason: Some("drain".into()),
                    stopped_at_ms: 100,
                    stopped_by: None,
                },
            )]),
            ..Default::default()
        };
        store
            .node_put(
                &Caller::human("owner").unwrap(),
                NodePutReq {
                    id: Some(STATE_ROLE_POOL_STOPPED_NODE_ID.into()),
                    tags: vec!["state".into()],
                    body: serde_json::to_value(&ctrl).unwrap(),
                    expected_version: None,
                },
            )
            .unwrap();

        let mut ledger = DispatchLedger::default();
        // 1. parked
        put_task(
            &store,
            "t-e-parked",
            "in_progress",
            1,
            &["parked"],
            json!({ "auto_dispatched": true, "file_scopes": ["e/parked.rs"] }),
        );
        ledger.tasks.insert(
            "t-e-parked".into(),
            make_pending_resume_record("w-e-parked", Some(50_000)),
        );
        put_task(&store, "t-w-parked", "todo", 2, &[], json!({ "file_scopes": ["e/parked.rs"] }));

        // 2. waiting:human:*
        put_task(
            &store,
            "t-e-human",
            "in_progress",
            1,
            &["waiting:human:alice"],
            json!({ "auto_dispatched": true, "file_scopes": ["e/human.rs"] }),
        );
        ledger.tasks.insert(
            "t-e-human".into(),
            make_pending_resume_record("w-e-human", Some(50_000)),
        );
        put_task(&store, "t-w-human", "todo", 2, &[], json!({ "file_scopes": ["e/human.rs"] }));

        // 3. superseded
        put_task(
            &store,
            "t-e-superseded",
            "in_progress",
            1,
            &["superseded"],
            json!({ "auto_dispatched": true, "file_scopes": ["e/superseded.rs"] }),
        );
        ledger.tasks.insert(
            "t-e-superseded".into(),
            make_pending_resume_record("w-e-superseded", Some(50_000)),
        );
        put_task(
            &store,
            "t-w-superseded",
            "todo",
            2,
            &[],
            json!({ "file_scopes": ["e/superseded.rs"] }),
        );

        // 4. model-cooled (both retry_ready and !retry_ready)
        put_task(
            &store,
            "t-e-cooled",
            "in_progress",
            1,
            &[],
            json!({
                "auto_dispatched": true,
                "needs_redispatch": true,
                "model": "model-cooled",
                "file_scopes": ["e/cooled.rs"],
            }),
        );
        put_task(&store, "t-w-cooled", "todo", 2, &[], json!({ "file_scopes": ["e/cooled.rs"] }));
        put_task(
            &store,
            "t-e-cooled-backoff",
            "in_progress",
            1,
            &[],
            json!({
                "auto_dispatched": true,
                "model": "model-cooled",
                "file_scopes": ["e/cooled_backoff.rs"],
            }),
        );
        ledger.tasks.insert(
            "t-e-cooled-backoff".into(),
            make_pending_resume_record("w-e-cooled-backoff", Some(50_000)),
        );
        put_task(
            &store,
            "t-w-cooled-backoff",
            "todo",
            2,
            &[],
            json!({ "file_scopes": ["e/cooled_backoff.rs"] }),
        );

        // 5. paused_by_amend (in !retry_ready backoff too)
        put_task(
            &store,
            "t-e-amend-owner",
            "in_progress",
            1,
            &[],
            json!({ "auto_dispatched": true, "file_scopes": ["e/amend.rs"] }),
        );
        ledger.tasks.insert(
            "t-e-amend-owner".into(),
            make_pending_resume_record("w-e-amend-owner", Some(50_000)),
        );
        put_task(
            &store,
            "t-e-amend-fix",
            "todo",
            2,
            &[TAG_HOLD_PENDING],
            json!({
                "diff_context": { "mode": "amend", "base_snapshot_hash": "sha256:aaa" },
                "file_scopes": ["e/amend.rs"],
            }),
        );
        store
            .commit_as(
                &Caller::new("lead"),
                &[],
                &[CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "t-e-amend-fix".into(),
                    dst: Handle::Node("t-e-amend-owner".into()),
                    kind: Some(EDGE_KIND_RELATES_TO.into()),
                }],
            )
            .unwrap();

        // 6. incomplete deps in !retry_ready backoff
        put_task(
            &store,
            "t-e-dep-paused",
            "in_progress",
            1,
            &[],
            json!({ "auto_dispatched": true, "file_scopes": ["e/dep_backoff.rs"] }),
        );
        ledger.tasks.insert(
            "t-e-dep-paused".into(),
            make_pending_resume_record("w-e-dep-paused", Some(50_000)),
        );
        put_task(
            &store,
            "t-w-dep-prereq",
            "todo",
            2,
            &[],
            json!({ "file_scopes": ["e/dep_backoff.rs"] }),
        );
        store
            .commit_as(
                &Caller::new("lead"),
                &[],
                &[CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "t-e-dep-paused".into(),
                    dst: Handle::Node("t-w-dep-prereq".into()),
                    kind: Some(EDGE_KIND_DEPENDS_ON.into()),
                }],
            )
            .unwrap();

        // 7. blocked pool (stopped-role)
        store
            .node_put(
                &Caller::human("owner").unwrap(),
                NodePutReq {
                    id: Some("t-e-stopped-pool".into()),
                    tags: vec![
                        "task".into(),
                        "status:in_progress".into(),
                        "role:stopped-role".into(),
                    ],
                    body: json!({
                        "title": "Stopped pool resume",
                        "status": "in_progress",
                        "priority": 1,
                        "channel": "impromptu",
                        "auto_dispatched": true,
                        "file_scopes": ["e/pool.rs"],
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        ledger.tasks.insert(
            "t-e-stopped-pool".into(),
            make_pending_resume_record("w-e-stopped-pool", Some(50_000)),
        );
        put_task(&store, "t-w-stopped-pool", "todo", 2, &[], json!({ "file_scopes": ["e/pool.rs"] }));

        // 8. WIP-capped paused P1 in `capped-role` holds scope against fresh `todo` P2 in `worker`.
        store
            .node_put(
                &Caller::human("owner").unwrap(),
                NodePutReq {
                    id: Some("t-cap-active".into()),
                    tags: vec![
                        "task".into(),
                        "status:in_progress".into(),
                        "role:capped-role".into(),
                    ],
                    body: json!({
                        "title": "Active in capped-role",
                        "status": "in_progress",
                        "priority": 1,
                        "channel": "impromptu",
                        "auto_dispatched": true,
                        "dispatched_worker": "w-cap-active",
                        "file_scopes": ["e/cap_busy.rs"],
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        store
            .node_put(
                &Caller::human("owner").unwrap(),
                NodePutReq {
                    id: Some("t-cap-paused".into()),
                    tags: vec![
                        "task".into(),
                        "status:in_progress".into(),
                        "role:capped-role".into(),
                    ],
                    body: json!({
                        "title": "Paused in capped-role",
                        "status": "in_progress",
                        "priority": 1,
                        "channel": "impromptu",
                        "auto_dispatched": true,
                        "needs_redispatch": true,
                        "file_scopes": ["e/cap_reserved.rs"],
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        put_task(
            &store,
            "t-w-cap-steal",
            "todo",
            2,
            &[],
            json!({ "file_scopes": ["e/cap_reserved.rs"] }),
        );

        let mut cfg = isolated_cfg(ScopeHoldPolicy::InReview, 20);
        cfg.pools.insert(
            "worker".into(),
            RolePoolConfig {
                binding: PoolBinding::TaskClaim,
                lifecycle: RoleLifecycle::Scoped,
                max_concurrent: Some(20),
                workspace: cfg.dev_workspace.clone(),
                ..Default::default()
            },
        );
        cfg.pools.insert(
            "stopped-role".into(),
            RolePoolConfig {
                binding: PoolBinding::TaskClaim,
                lifecycle: RoleLifecycle::Scoped,
                max_concurrent: Some(4),
                workspace: cfg.dev_workspace.clone(),
                ..Default::default()
            },
        );
        cfg.pools.insert(
            "capped-role".into(),
            RolePoolConfig {
                binding: PoolBinding::TaskClaim,
                lifecycle: RoleLifecycle::Scoped,
                max_concurrent: Some(1),
                workspace: cfg.dev_workspace.clone(),
                ..Default::default()
            },
        );

        let running: HashSet<String> = ["w-cap-active".to_string()].into_iter().collect();
        let nodes = store.node_query(Default::default()).unwrap();
        let edges = store.edge_list(None, None).unwrap();
        let plan = plan_dispatch_cycle(
            now_ms,
            &cfg,
            &nodes,
            &LockIndex::default(),
            &edges,
            &running,
            &ledger,
        );
        let dispatched: HashSet<&str> =
            plan.dispatches.iter().map(|d| d.task_id.as_str()).collect();
        for expected in [
            "t-w-parked",
            "t-w-human",
            "t-w-superseded",
            "t-w-cooled",
            "t-w-cooled-backoff",
            "t-e-amend-fix",
            "t-w-dep-prereq",
            "t-w-stopped-pool",
        ] {
            assert!(
                dispatched.contains(expected),
                "expected {expected} to dispatch unblocked, got plan={plan:?}"
            );
        }
        assert!(plan.deferred_wip_cap.contains(&"t-cap-paused".to_string()), "{plan:?}");
        assert!(!dispatched.contains("t-w-cap-steal"), "{plan:?}");
        assert_eq!(plan.deferred_scope_conflicts.len(), 1, "{plan:?}");
        assert_eq!(plan.deferred_scope_conflicts[0].task_id, "t-w-cap-steal");
        assert_eq!(plan.deferred_scope_conflicts[0].holder_task_id, "t-cap-paused");
    }
}

#[tokio::test]
async fn task_created_ms_honors_created_at_aliases_and_resists_deferred_conflict_put_nodes() {
    use impromptu_swarm::ScopeHoldPolicy;

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, true);

    store.seed_owner("human:owner").unwrap();
    // 1. Direct planner check across all supported creation-timestamp keys + null/non-int masking
    //    + fallback to node.updated_at, verified on both `todo_candidates` and `promo_candidates`.
    let make_raw_task = |id: &str, status: &str, body: Value, updated_at: i64| {
        let mut node = impromptu_store::Node {
            id: id.into(),
            tags: vec!["task".into(), format!("status:{status}")],
            owner: "agent:lead".into(),
            body,
            version: 1,
            updated_at,
            deleted: false,
        };
        if status == "approved" {
            node.body["required_approvals"] = json!(0);
        }
        node
    };
    let nodes = vec![
        // null + non-integer earlier keys must NOT mask `created_at` = 100.
        make_raw_task(
            "t-null-masked",
            "todo",
            json!({
                "title": "null masked",
                "status": "todo",
                "priority": 1,
                "created_ms": Value::Null,
                "created_at_ms": "not-an-int",
                "created_at": 100,
                "file_scopes": ["s/1.rs"],
            }),
            999_999,
        ),
        make_raw_task(
            "t-created-at-ms",
            "todo",
            json!({
                "title": "created_at_ms",
                "status": "todo",
                "priority": 1,
                "created_at_ms": 200,
                "file_scopes": ["s/2.rs"],
            }),
            888_888,
        ),
        make_raw_task(
            "t-created-camel",
            "todo",
            json!({
                "title": "createdAt",
                "status": "todo",
                "priority": 1,
                "createdAt": 300,
                "file_scopes": ["s/3.rs"],
            }),
            777_777,
        ),
        make_raw_task(
            "t-created-ms-camel",
            "todo",
            json!({
                "title": "createdMs",
                "status": "todo",
                "priority": 1,
                "createdMs": 400,
                "file_scopes": ["s/4.rs"],
            }),
            666_666,
        ),
        make_raw_task(
            "t-fallback-updated",
            "todo",
            json!({
                "title": "fallback",
                "status": "todo",
                "priority": 1,
                "file_scopes": ["s/5.rs"],
            }),
            500,
        ),
        // Promotion FIFO check (`promo_candidates.sort_by`).
        make_raw_task(
            "p-older-bumped",
            "approved",
            json!({
                "title": "older approved with newer updated_at",
                "status": "approved",
                "priority": 1,
                "created_ms": Value::Null,
                "created_at": 100,
            }),
            999_999,
        ),
        make_raw_task(
            "p-newer-older-upd",
            "approved",
            json!({
                "title": "newer approved with older updated_at",
                "status": "approved",
                "priority": 1,
                "created_at": 200,
            }),
            150,
        ),
    ];
    let cfg_plan = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 10,
        auto_promote_approved: true,
        scope_hold_policy: ScopeHoldPolicy::InReview,
        ..TaskDispatchConfig::default()
    };
    let plan = plan_dispatch_cycle(
        1_000_000,
        &cfg_plan,
        &nodes,
        &LockIndex::default(),
        &[],
        &HashSet::new(),
        &DispatchLedger::default(),
    );
    let todo_order: Vec<&str> = plan.dispatches.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(
        todo_order,
        vec![
            "t-null-masked",
            "t-created-at-ms",
            "t-created-camel",
            "t-created-ms-camel",
            "t-fallback-updated",
        ]
    );
    let promo_order: Vec<&str> = plan.promotions.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(promo_order, vec!["p-older-bumped", "p-newer-older-upd"]);

    // 2. End-to-end `record_deferred_scope_conflicts` PutNode test: tasks storing `body.created_at`
    //    (without `created_ms`) preserve strict creation-time FIFO even after deferred scope
    //    conflict writes bump their `node.updated_at` in reverse order.
    let put_live_task = |id: &str, status: &str, created_at: i64, scopes: &[&str]| {
        store
            .node_put(
                &Caller::new("lead"),
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), format!("status:{status}")],
                    body: json!({
                        "title": format!("Task {id}"),
                        "status": status,
                        "priority": 1,
                        "channel": "impromptu",
                        "created_at": created_at,
                        "file_scopes": scopes,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    };
    put_live_task("t-holder", "in_progress", 1_000, &["src/shared.rs"]);
    put_live_task("t-fifo-old", "todo", 2_000, &["src/shared.rs"]);
    put_live_task("t-fifo-mid", "todo", 3_000, &["src/shared.rs"]);
    put_live_task("t-fifo-new", "todo", 4_000, &["src/shared.rs"]);

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        worker_target_scheme: "mock".into(),
        auto_promote_approved: false,
        scope_hold_policy: ScopeHoldPolicy::InReview,
        dev_workspace: Some(SpawnWorkspace {
            backend: Some("tempdir".into()),
            source_cwd: Some(root.path().to_path_buf()),
            fork: false,
            ..SpawnWorkspace::default()
        }),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // Sweep 1: all three waiting tasks get `last_dispatch_deferred` PutNodes.
    let r1 = dispatcher.run_once().await.unwrap();
    assert!(r1.dispatched.is_empty(), "{r1:?}");
    assert_eq!(r1.deferred_scope_conflicts.len(), 3);

    // Explicitly bump `t-fifo-old`'s `node.updated_at` past `t-fifo-new` (simulating task_update /
    // review / PutNode ordering drift).
    tokio::time::sleep(Duration::from_millis(5)).await;
    let old_node = store.node_get("t-fifo-old").unwrap().unwrap();
    let mut old_body = old_node.body.clone();
    old_body["title"] = json!("Task t-fifo-old (updated later)");
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("t-fifo-old".into()),
                tags: old_node.tags.clone(),
                body: old_body,
                expected_version: Some(old_node.version),
            },
        )
        .unwrap();
    let old_after = store.node_get("t-fifo-old").unwrap().unwrap();
    let new_after = store.node_get("t-fifo-new").unwrap().unwrap();
    assert!(old_after.updated_at > new_after.updated_at);

    // Release t-holder -> t-fifo-old MUST dispatch first by `created_at` despite highest updated_at.
    let holder = store.node_get("t-holder").unwrap().unwrap();
    let mut h_body = holder.body.clone();
    h_body["status"] = json!("done");
    h_body["required_approvals"] = json!(0);
    h_body["resolution"] = json!("already_shipped");
    store.seed_owner("human:owner").unwrap();
    store
        .commit_as(
            &Caller::human("owner").unwrap(),
            &[],
            &[CommitOp::PutNode {
                id: Some("t-holder".into()),
                tags: vec!["task".into(), "status:done".into()],
                owner: holder.owner,
                body: h_body,
            }],
        )
        .unwrap();

    let r2 = dispatcher.run_once().await.unwrap();
    let d2: Vec<&str> = r2.dispatched.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(d2, vec!["t-fifo-old"], "older created_at must win despite newer updated_at: {r2:?}");
    spawn.handle().shutdown_all().await;
}

#[test]
fn parent_arc_wip_cap_bounds_fresh_todos_and_exempts_resumes_p0_and_standalone() {
    use impromptu_swarm::edges::EDGE_KIND_SUBTASK_OF;
    use impromptu_swarm::task_dispatch::{DEFAULT_MAX_PARENT_ARC_WIP, TAG_PARKED};
    use impromptu_swarm::ScopeHoldPolicy;

    // Rollback safety: default is omitted from serialized config; 0 is rejected.
    let def = TaskDispatchConfig::default();
    assert_eq!(def.max_parent_arc_wip, DEFAULT_MAX_PARENT_ARC_WIP);
    let def_json = serde_json::to_value(&def).unwrap();
    assert!(def_json.get("max_parent_arc_wip").is_none(), "{def_json}");
    let custom = TaskDispatchConfig { max_parent_arc_wip: 2, ..def.clone() };
    assert_eq!(serde_json::to_value(&custom).unwrap()["max_parent_arc_wip"], json!(2));
    assert!(TaskDispatchConfig { max_parent_arc_wip: 0, ..def }.validate().is_err());

    let store = open_memory_store_with_swarm();
    let lead = Caller::agent("lead").unwrap();
    put_task(&store, "arc-root", "in_progress", 1, &["task:container"], json!({ "created_ms": 1 }));
    put_task(&store, "arc-sub", "in_progress", 1, &["task:container"], json!({ "created_ms": 2 }));
    // 1 active child + 1 parked in_progress child (parked must NOT count toward arc cap).
    put_task(
        &store,
        "c-active",
        "in_progress",
        1,
        &[],
        json!({ "created_ms": 10, "file_scopes": ["src/a.rs"] }),
    );
    put_task(
        &store,
        "c-parked",
        "in_progress",
        1,
        &[TAG_PARKED],
        json!({ "created_ms": 11, "file_scopes": ["src/parked.rs"] }),
    );
    // Paused resume (exempt, and counts toward planned WIP for subsequent fresh todos).
    put_task(
        &store,
        "c-resume",
        "in_progress",
        1,
        &[],
        json!({
            "created_ms": 50,
            "auto_dispatched": true,
            "needs_redispatch": true,
            "file_scopes": ["src/r.rs"],
        }),
    );
    // P0 child (exempt even when arc is at/above cap).
    put_task(
        &store,
        "c-p0",
        "todo",
        0,
        &[],
        json!({ "created_ms": 20, "file_scopes": ["src/p0.rs"] }),
    );
    // Fresh non-P0 todo children (one nested under arc-sub, one overlapping c-active, one DAG-gated).
    put_task(
        &store,
        "c-fresh-nested",
        "todo",
        1,
        &[],
        json!({ "created_ms": 12, "file_scopes": ["src/n.rs"] }),
    );
    put_task(
        &store,
        "c-fresh-overlap",
        "todo",
        1,
        &[],
        json!({ "created_ms": 13, "file_scopes": ["src/a.rs"] }),
    );
    put_task(
        &store,
        "c-dag-gated",
        "todo",
        1,
        &[],
        json!({ "created_ms": 14, "file_scopes": ["src/d.rs"] }),
    );
    // Standalone task remains unaffected by arc-root's cap.
    put_task(
        &store,
        "s-free",
        "todo",
        1,
        &[],
        json!({ "created_ms": 15, "file_scopes": ["src/s.rs"] }),
    );

    let mut edge_ops = vec![
        CommitOp::PutEdge {
            actor: lead.principal.clone(),
            src: "arc-sub".into(),
            dst: Handle::Node("arc-root".into()),
            kind: Some(EDGE_KIND_SUBTASK_OF.into()),
        },
        CommitOp::PutEdge {
            actor: lead.principal.clone(),
            src: "c-fresh-nested".into(),
            dst: Handle::Node("arc-sub".into()),
            kind: Some(EDGE_KIND_SUBTASK_OF.into()),
        },
        CommitOp::PutEdge {
            actor: lead.principal.clone(),
            src: "c-dag-gated".into(),
            dst: Handle::Node("c-active".into()),
            kind: Some(EDGE_KIND_DEPENDS_ON.into()),
        },
    ];
    for child in ["c-active", "c-parked", "c-resume", "c-p0", "c-fresh-overlap", "c-dag-gated"] {
        edge_ops.push(CommitOp::PutEdge {
            actor: lead.principal.clone(),
            src: child.into(),
            dst: Handle::Node("arc-root".into()),
            kind: Some(EDGE_KIND_SUBTASK_OF.into()),
        });
    }
    store.commit_as(&lead, &[], &edge_ops).unwrap();

    let nodes = store.node_query(Default::default()).unwrap();
    let edges = store.edge_list(None, None).unwrap();
    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 10,
        max_parent_arc_wip: 2,
        scope_hold_policy: ScopeHoldPolicy::InReview,
        dev_workspace: Some(SpawnWorkspace::default()),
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
    let dispatched: Vec<&str> = plan.dispatches.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(dispatched, vec!["c-p0", "c-resume", "s-free"], "{plan:?}");
    assert_eq!(plan.deferred_blocked, vec!["c-dag-gated"]);
    assert_eq!(plan.deferred_wip_cap, vec!["c-fresh-nested", "c-fresh-overlap"]);
    assert!(
        plan.deferred_scope_conflicts.is_empty(),
        "arc-capped child must not churn scope-conflict queue: {plan:?}"
    );

    // Under Soft scope policy with cap=2 and 1 active + 1 parked + 1 overlapping + 1 disjoint,
    // the disjoint child fills the arc slot in pass 1 and the soft-overlap child is capped in pass 2.
    let store2 = open_memory_store_with_swarm();
    put_task(&store2, "arc", "in_progress", 1, &["task:container"], json!({ "created_ms": 1 }));
    put_task(
        &store2,
        "a-act",
        "in_progress",
        1,
        &[],
        json!({ "created_ms": 2, "file_scopes": ["src/x.rs"] }),
    );
    put_task(
        &store2,
        "a-park",
        "in_progress",
        1,
        &[TAG_PARKED],
        json!({ "created_ms": 3, "file_scopes": ["src/p.rs"] }),
    );
    put_task(
        &store2,
        "a-ov",
        "todo",
        1,
        &[],
        json!({ "created_ms": 4, "file_scopes": ["src/x.rs"] }),
    );
    put_task(
        &store2,
        "a-disj",
        "todo",
        1,
        &[],
        json!({ "created_ms": 5, "file_scopes": ["src/y.rs"] }),
    );
    let ops2: Vec<CommitOp> = ["a-act", "a-park", "a-ov", "a-disj"]
        .into_iter()
        .map(|c| CommitOp::PutEdge {
            actor: lead.principal.clone(),
            src: c.into(),
            dst: Handle::Node("arc".into()),
            kind: Some(EDGE_KIND_SUBTASK_OF.into()),
        })
        .collect();
    store2.commit_as(&lead, &[], &ops2).unwrap();
    let cfg2 = TaskDispatchConfig { scope_hold_policy: ScopeHoldPolicy::Soft, ..cfg };
    let plan2 = plan_dispatch_cycle(
        10_000,
        &cfg2,
        &store2.node_query(Default::default()).unwrap(),
        &LockIndex::default(),
        &store2.edge_list(None, None).unwrap(),
        &HashSet::new(),
        &DispatchLedger::default(),
    );
    let d2: Vec<&str> = plan2.dispatches.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(d2, vec!["a-disj"], "{plan2:?}");
    assert_eq!(plan2.deferred_wip_cap, vec!["a-ov"], "{plan2:?}");
}

#[tokio::test]
async fn parent_arc_jit_unlock_releases_bounded_disjoint_children_and_preserves_timestamps() {
    use impromptu_swarm::edges::EDGE_KIND_SUBTASK_OF;
    use impromptu_swarm::ScopeHoldPolicy;

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, true);
    let lead = Caller::agent("lead").unwrap();

    store.seed_owner("human:owner").unwrap();
    put_task(&store, "arc", "in_progress", 1, &["task:container"], json!({ "created_ms": 100 }));
    put_task(
        &store,
        "prereq-done",
        "done",
        1,
        &[],
        json!({ "created_ms": 101, "required_approvals": 0 }),
    );
    // 3 DAG-gated todo siblings waiting on `c-4-cap` must NOT count toward the arc ready cap.
    for i in 0..3 {
        put_task(
            &store,
            &format!("c-gated-{i}"),
            "todo",
            2,
            &[],
            json!({ "created_ms": 150 + i, "file_scopes": [format!("src/g{i}.rs")] }),
        );
    }
    // 4 dependency-satisfied blocked children (cap = 2):
    //   c-1 (P1, created 200, src/a.rs) -> unblocks first
    //   c-2-ov (P1, created 210, src/a.rs) -> held (overlaps c-1)
    //   c-3-disj (P2, created 220, src/b.rs) -> unblocks second (disjoint, fills cap=2)
    //   c-4-cap (P2, created 230, src/c.rs) -> held (arc at cap=2)
    for (id, prio, created_ms, scope) in [
        ("c-1", 1, 200, "src/a.rs"),
        ("c-2-ov", 1, 210, "src/a.rs"),
        ("c-3-disj", 2, 220, "src/b.rs"),
        ("c-4-cap", 2, 230, "src/c.rs"),
    ] {
        put_task(
            &store,
            id,
            "blocked",
            prio,
            &[],
            json!({
                "created_ms": created_ms,
                "blocked_kind": "dependency",
                "blocked_reason": "waiting on prereq-done",
                "file_scopes": [scope],
            }),
        );
    }
    let mut edges = Vec::new();
    for id in ["c-1", "c-2-ov", "c-3-disj", "c-4-cap"] {
        edges.push(CommitOp::PutEdge {
            actor: lead.principal.clone(),
            src: id.into(),
            dst: Handle::Node("arc".into()),
            kind: Some(EDGE_KIND_SUBTASK_OF.into()),
        });
        edges.push(CommitOp::PutEdge {
            actor: lead.principal.clone(),
            src: id.into(),
            dst: Handle::Node("prereq-done".into()),
            kind: Some(EDGE_KIND_DEPENDS_ON.into()),
        });
    }
    for i in 0..3 {
        let id = format!("c-gated-{i}");
        edges.push(CommitOp::PutEdge {
            actor: lead.principal.clone(),
            src: id.clone(),
            dst: Handle::Node("arc".into()),
            kind: Some(EDGE_KIND_SUBTASK_OF.into()),
        });
        edges.push(CommitOp::PutEdge {
            actor: lead.principal.clone(),
            src: id,
            dst: Handle::Node("c-4-cap".into()),
            kind: Some(EDGE_KIND_DEPENDS_ON.into()),
        });
    }
    store.commit_as(&lead, &[], &edges).unwrap();

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 8,
        max_parent_arc_wip: 2,
        worker_target_scheme: "mock".into(),
        auto_promote_approved: false,
        scope_hold_policy: ScopeHoldPolicy::InReview,
        dev_workspace: Some(SpawnWorkspace {
            backend: Some("tempdir".into()),
            source_cwd: Some(root.path().to_path_buf()),
            fork: false,
            ..SpawnWorkspace::default()
        }),
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    let r1 = dispatcher.run_once().await.unwrap();
    let sum1 = r1.dag_reconcile.clone().expect("boot dag_reconcile");
    assert_eq!(sum1.unblocked, vec!["c-1", "c-3-disj"], "{sum1:?}");
    assert_eq!(sum1.deferred_jit_wip, vec!["c-2-ov", "c-4-cap"], "{sum1:?}");
    assert!(store.node_get("c-2-ov").unwrap().unwrap().has_tag("status:blocked"));
    assert!(store.node_get("c-4-cap").unwrap().unwrap().has_tag("status:blocked"));

    let c1 = store.node_get("c-1").unwrap().unwrap();
    assert_eq!(c1.body["created_ms"], json!(200), "created_ms must stay intact");
    assert!(c1.body["ready_at_ms"].as_i64().unwrap_or(0) > 0);
    let first_ip = c1.body["first_in_progress_at_ms"].as_i64().expect("first_in_progress_at_ms");
    assert!(first_ip > 0);

    // Completing c-1 frees both 1 arc slot and `src/a.rs`; next sweep immediately unblocks
    // higher-priority `c-2-ov` (without waiting for the 300s periodic interval).
    let mut c1_done = c1.body.clone();
    c1_done["status"] = json!("done");
    c1_done["required_approvals"] = json!(0);
    store.seed_owner("human:owner").unwrap();
    store
        .commit_as(
            &Caller::human("owner").unwrap(),
            &[],
            &[CommitOp::PutNode {
                id: Some("c-1".into()),
                tags: vec!["task".into(), "status:done".into()],
                owner: c1.owner,
                body: { c1_done["resolution"] = json!("already_shipped"); c1_done },
            }],
        )
        .unwrap();

    let r2 = dispatcher.run_once().await.unwrap();
    let sum2 = r2.dag_reconcile.clone().expect("immediate JIT dag_reconcile");
    assert_eq!(sum2.unblocked, vec!["c-2-ov"], "{sum2:?}");
    assert_eq!(sum2.deferred_jit_wip, vec!["c-4-cap"], "{sum2:?}");
    assert!(store.node_get("c-2-ov").unwrap().unwrap().has_tag("status:in_progress"));
    assert!(store.node_get("c-4-cap").unwrap().unwrap().has_tag("status:blocked"));

    // A task already carrying `first_in_progress_at_ms` keeps its original timestamp on claim.
    put_task(
        &store,
        "s-reclaim",
        "todo",
        1,
        &[],
        json!({
            "created_ms": 500,
            "first_in_progress_at_ms": 1_234_567,
            "file_scopes": ["src/reclaim.rs"],
        }),
    );
    let r3 = dispatcher.run_once().await.unwrap();
    assert!(r3.dispatched.iter().any(|d| d.task_id == "s-reclaim"), "{r3:?}");
    let reclaimed = store.node_get("s-reclaim").unwrap().unwrap();
    assert_eq!(reclaimed.body["first_in_progress_at_ms"], json!(1_234_567));

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn snapshot_graph_and_dispatch_ledger_avoid_state_scans_past_500_state_nodes() {
    use impromptu_store::{
        CommitError, CommitOp, CommitResult, Handle, MemoryBackend, Precondition, StoreBackend,
        StoreRead, StoreReadResult, StoreSubscription, TableSchema, TableSpec, STORE_PRINCIPAL,
    };
    use impromptu_swarm::{
        read_role_pools_snapshot, PoolBinding, RoleLifecycle, RolePoolConfig, RolePoolControlState,
        RolePoolStopEntry, STATE_ROLE_POOL_STOPPED_NODE_ID,
    };
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct StateScanSpy {
        inner: MemoryBackend,
        broad_state_queries: Arc<AtomicUsize>,
    }

    impl StoreBackend for StateScanSpy {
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
            self.inner.commit(pre, ops)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            match &req {
                StoreRead::Nodes { tags, .. }
                    if tags.iter().any(|t| t == "state")
                        && !tags.iter().any(|t| t == "quota_state") =>
                {
                    self.broad_state_queries.fetch_add(1, Ordering::SeqCst);
                }
                StoreRead::NodeTagEntries { tag: Some(tag), .. } if tag == "state" => {
                    self.broad_state_queries.fetch_add(1, Ordering::SeqCst);
                }
                _ => {}
            }
            self.inner.read(req)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn path(&self) -> Option<&Path> {
            None
        }
        fn active_nodes_page(
            &self,
            after_id: Option<&str>,
            limit: usize,
        ) -> Result<Vec<impromptu_store::Node>, String> {
            self.inner.active_nodes_page(after_id, limit)
        }
    }

    let broad_state_queries = Arc::new(AtomicUsize::new(0));
    let store = Store::from_backend(Arc::new(StateScanSpy {
        inner: MemoryBackend::new(),
        broad_state_queries: Arc::clone(&broad_state_queries),
    }))
    .ensure_hooks("td-state-spy")
    .unwrap();
    store.seed_owner("human:owner").unwrap();
    support::register_swarm_schemas_on_store(&store).unwrap();

    let now_ms = impromptu_store::epoch_now_ms();
    let now_u = now_ms as u64;
    let sc = Caller::store();

    // Seed target quota mark FIRST, then > 120 other `quota_state` nodes AND > 550 unrelated
    // `state` nodes, plus `STATE_ROLE_POOL_STOPPED_NODE_ID` and `STATE_TASK_DISPATCH_STATE`.
    let hot_sid = format_state_node_id("agent:w0", "quota.mark.model-hot-far").unwrap();
    store
        .commit_as(
            &Caller::new("w0"),
            &[],
            &[CommitOp::PutNode {
                id: Some(hot_sid),
                tags: vec!["state".into(), "quota_state".into()],
                owner: "agent:w0".into(),
                body: json!({ "until_ms": now_u + 600_000, "marked_at_ms": now_u }),
            }],
        )
        .unwrap();
    let extra_quota_ops: Vec<CommitOp> = (0..120)
        .map(|i| CommitOp::PutNode {
            id: Some(format!("state:store:quota.mark.other-model-{i:03}")),
            tags: vec!["state".into(), "quota_state".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({ "until_ms": now_u + 600_000, "marked_at_ms": now_u }),
        })
        .collect();
    store.commit_as(&sc, &[], &extra_quota_ops).unwrap();

    // Seed stopped pool latch BEFORE the 550 filler state nodes.
    let ctrl = RolePoolControlState {
        stopped: BTreeMap::from([(
            "stopped-pool".into(),
            RolePoolStopEntry {
                reason: Some("maintenance".into()),
                stopped_at_ms: now_ms,
                stopped_by: Some("human:owner".into()),
            },
        )]),
        ..Default::default()
    };
    store
        .node_put(
            &Caller::human("owner").unwrap(),
            NodePutReq {
                id: Some(STATE_ROLE_POOL_STOPPED_NODE_ID.into()),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ctrl).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    // Seed `agent:lead` dispatch ledger BEFORE the 550 filler state nodes.
    let paused_ledger = DispatchLedger {
        circuit_open: true,
        circuit_reason: Some("canary-open-past-500".into()),
        ..DispatchLedger::default()
    };
    seed_ledger(&store, "lead", &paused_ledger);

    let filler_ops: Vec<CommitOp> = (0..550)
        .map(|i| CommitOp::PutNode {
            id: Some(format!("state:store:swarm.filler.{i:04}")),
            tags: vec!["state".into()],
            owner: STORE_PRINCIPAL.into(),
            body: json!({ "i": i }),
        })
        .collect();
    store.commit_as(&sc, &[], &filler_ops).unwrap();

    // 1. `read_role_pools_snapshot` with `dispatcher_principal = None` must still find
    //    `state:agent:lead:swarm.task_dispatch.state` past 550 filler `state` nodes with 0 broad scans.
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("imp.toml");
    std::fs::write(
        &cfg_path,
        "[swarm.task_dispatch]\nenabled = true\nmax_concurrent_tasks = 2\n",
    )
    .unwrap();
    broad_state_queries.store(0, Ordering::SeqCst);
    let snap = read_role_pools_snapshot(&store, Some(&cfg_path), &[], None, 120, now_ms).unwrap();
    assert!(
        snap.canary_circuit_open,
        "read_latest_dispatch_ledger(None) must find agent:lead ledger past 550 filler state nodes: {snap:?}"
    );
    assert_eq!(snap.pause_reason.as_deref(), Some("canary-open-past-500"));
    assert_eq!(
        broad_state_queries.load(Ordering::SeqCst),
        0,
        "read_latest_dispatch_ledger(None) must issue 0 broad tags=['state'] scans"
    );

    // Writing a newer ledger under `store` (`state:store:swarm.task_dispatch.state`) wins the
    // `(updated_at, version, id)` tie-break under `None`, while explicit `Some("lead")` still
    // reads `agent:lead`'s exact ledger node.
    let store_ledger = DispatchLedger {
        circuit_open: true,
        circuit_reason: Some("store-newer-ledger".into()),
        ..DispatchLedger::default()
    };
    let store_sid = format_state_node_id(STORE_PRINCIPAL, STATE_TASK_DISPATCH_STATE).unwrap();
    store
        .commit_as(
            &sc,
            &[],
            &[CommitOp::PutNode {
                id: Some(store_sid.clone()),
                tags: vec!["state".into()],
                owner: STORE_PRINCIPAL.into(),
                body: serde_json::to_value(&store_ledger).unwrap(),
            }],
        )
        .unwrap();
    let snap_store =
        read_role_pools_snapshot(&store, Some(&cfg_path), &[], None, 120, now_ms).unwrap();
    assert_eq!(snap_store.pause_reason.as_deref(), Some("store-newer-ledger"));
    let snap_explicit =
        read_role_pools_snapshot(&store, Some(&cfg_path), &[], Some("lead"), 120, now_ms).unwrap();
    assert_eq!(snap_explicit.pause_reason.as_deref(), Some("canary-open-past-500"));
    store.node_delete(&sc, &store_sid, None).unwrap();
    assert_eq!(
        broad_state_queries.load(Ordering::SeqCst),
        0,
        "tie-break and explicit principal lookups must issue 0 broad tags=['state'] scans"
    );

    // 2. `TaskDispatcher::run_once` (`snapshot_graph`) must still see BOTH `model-hot-far`
    //    (past 120 other `quota_state` nodes and 550 filler `state` nodes) AND
    //    `STATE_ROLE_POOL_STOPPED_NODE_ID`, with 0 broad `tags: ["state"]` scans.
    let active_ledger = DispatchLedger {
        circuit_open: false,
        ..DispatchLedger::default()
    };
    seed_ledger(&store, "lead", &active_ledger);

    put_task(
        &store,
        "t-hot-far",
        "todo",
        0,
        &["wl:model:model-hot-far"],
        json!({ "file_scopes": ["hot_far.rs"] }),
    );
    store
        .node_put(
            &Caller::human("owner").unwrap(),
            NodePutReq {
                id: Some("t-stopped-pool".into()),
                tags: vec!["task".into(), "status:todo".into(), "role:stopped-pool".into()],
                body: json!({
                    "title": "Stopped pool task",
                    "status": "todo",
                    "priority": 1,
                    "channel": "impromptu",
                    "file_scopes": ["stopped_pool.rs"],
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let remote = RecordingRemote::new();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        default_scheme: "mock".into(),
        remotes: vec![remote],
        ..SpawnConfig::default()
    });
    let mut ctx = Context::default();
    ctx.install(&spawn).unwrap();
    ctx.install(&ActorBridge::new(ActorBridgeConfig::new(support::wrap_test_store(store.clone()), spawn.handle()).with_store_host(support::test_swarm_store_host()))).unwrap();

    let mut cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        ..Default::default()
    };
    cfg.pools.insert(
        "worker".into(),
        RolePoolConfig {
            lifecycle: RoleLifecycle::Scoped,
            binding: PoolBinding::TaskClaim,
            max_concurrent: Some(4),
            ..RolePoolConfig::default()
        },
    );
    cfg.pools.insert(
        "stopped-pool".into(),
        RolePoolConfig {
            lifecycle: RoleLifecycle::Scoped,
            binding: PoolBinding::TaskClaim,
            max_concurrent: Some(2),
            ..RolePoolConfig::default()
        },
    );
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    broad_state_queries.store(0, Ordering::SeqCst);
    let rep = dispatcher.run_once().await.unwrap();
    assert_eq!(
        rep.deferred_cooldown,
        vec!["t-hot-far".to_string()],
        "snapshot_graph must see quota_state mark past > 100 quota_state & > 500 state nodes: {rep:?}"
    );
    assert!(
        rep.dispatched.is_empty(),
        "snapshot_graph must see STATE_ROLE_POOL_STOPPED_NODE_ID past > 500 state nodes: {rep:?}"
    );
    assert_eq!(
        broad_state_queries.load(Ordering::SeqCst),
        0,
        "snapshot_graph must issue 0 broad tags=['state'] scans"
    );

    // Deleting `STATE_ROLE_POOL_STOPPED_NODE_ID` immediately unblocks `t-stopped-pool`, proving
    // the direct `node_get` latch was what held it back while `t-hot-far` remains cooled.
    store
        .node_delete(&Caller::human("owner").unwrap(), STATE_ROLE_POOL_STOPPED_NODE_ID, None)
        .unwrap();
    let rep2 = dispatcher.run_once().await.unwrap();
    assert_eq!(rep2.deferred_cooldown, vec!["t-hot-far".to_string()]);
    assert_eq!(
        rep2.dispatched.iter().map(|d| d.task_id.as_str()).collect::<Vec<_>>(),
        vec!["t-stopped-pool"]
    );
    assert_eq!(
        broad_state_queries.load(Ordering::SeqCst),
        0,
        "resumed sweep must issue 0 broad tags=['state'] scans"
    );
    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn status_submitted_unblocks_dependency_and_releases_isolated_scope_hold() {
    use impromptu_swarm::{node_readiness, status_of};

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let lead = Caller::new("lead");
    let add_dep = |dep: &str, prereq: &str| {
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutEdge {
                    actor: lead.principal.clone(),
                    src: dep.into(),
                    dst: Handle::Node(prereq.into()),
                    kind: Some(EDGE_KIND_DEPENDS_ON.into()),
                }],
            )
            .unwrap();
    };

    put_task(
        &store,
        "t-sub",
        "submitted",
        1,
        &[],
        json!({
            "file_scopes": ["packages/a/src/lib.rs"],
            "submitted_change": 9050,
            "submitted_cl": 9050,
        }),
    );
    put_task(
        &store,
        "t-dep",
        "blocked",
        1,
        &[],
        json!({
            "blocked_kind": "dependency",
            "blocked_reason": "waiting on t-sub",
            "file_scopes": ["packages/b/src/lib.rs"],
        }),
    );
    put_task(
        &store,
        "t-prom",
        "blocked",
        1,
        &["requires:promoted"],
        json!({
            "blocked_kind": "dependency",
            "blocked_reason": "waiting on t-sub promotion",
            "file_scopes": ["packages/c/src/lib.rs"],
        }),
    );
    put_task(
        &store,
        "t-overlap",
        "todo",
        1,
        &[],
        json!({ "file_scopes": ["packages/a/src/lib.rs"] }),
    );
    add_dep("t-dep", "t-sub");
    add_dep("t-prom", "t-sub");

    assert!(node_readiness(&store, "t-dep").unwrap().ready);
    assert!(!node_readiness(&store, "t-prom").unwrap().ready);

    // In isolated-workspace mode, status:submitted + submitted_change does not block overlapping
    // sibling todo claims either.
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, true);
    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 8,
        worker_target_scheme: "mock".into(),
        auto_promote_approved: false,
        scope_hold_policy: impromptu_swarm::ScopeHoldPolicy::UntilSubmitted,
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
    let sum = rep.dag_reconcile.clone().expect("boot dag_reconcile");
    assert_eq!(sum.unblocked, vec!["t-dep"], "{sum:?}");
    assert!(
        rep.dispatched.iter().any(|d| d.task_id == "t-dep"),
        "t-dep should unblock and dispatch before PromoteTrain: {rep:?}"
    );
    assert!(
        rep.dispatched.iter().any(|d| d.task_id == "t-overlap"),
        "t-overlap should dispatch immediately in isolated mode once t-sub submitted: {rep:?}"
    );
    let prom_node = store.node_get("t-prom").unwrap().unwrap();
    assert_eq!(status_of(&prom_node.tags, &prom_node.body).as_deref(), Some("blocked"));

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn standing_reviewer_prewarms_wakes_with_receipt_handoff_and_reuses_across_rounds() {
    use impromptu_swarm::{
        actor_upsert_host_spawn, status_of, ActorUpsertReq, PoolBinding, PoolScope, RoleLifecycle,
        RolePoolConfig, EDGE_REVIEW_BY, EVENT_WAKE_DELIVER, TAG_STANDING,
    };
    use impromptu_tasks::{review_task_in_store as task_review, ReviewVerdict, TaskReviewReq};

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let mut cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 8,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        auto_promote_approved: false,
        standing_reviewers: vec!["reviewer-warm-1".into(), "reviewer-warm-2".into()],
        ..TaskDispatchConfig::default()
    };
    cfg.pools.insert(
        "reviewer".into(),
        RolePoolConfig {
            lifecycle: RoleLifecycle::Scoped,
            binding: PoolBinding::TaskReview,
            max_concurrent: Some(4),
            ..RolePoolConfig::default()
        },
    );
    cfg.pools.insert(
        "reviewer-warm-1".into(),
        RolePoolConfig {
            lifecycle: RoleLifecycle::Standing,
            scope: PoolScope::Task,
            binding: PoolBinding::Role,
            agent_type: Some("reviewer".into()),
            max_concurrent: Some(1),
            ..RolePoolConfig::default()
        },
    );
    cfg.pools.insert(
        "reviewer-warm-2".into(),
        RolePoolConfig {
            lifecycle: RoleLifecycle::Standing,
            scope: PoolScope::Task,
            binding: PoolBinding::Role,
            agent_type: Some("reviewer".into()),
            max_concurrent: Some(1),
            ..RolePoolConfig::default()
        },
    );
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // Register reviewer-warm-1 and reviewer-warm-2 as offline standing actors initially so
    // prewarm_standing_reviewers brings them online before dispatch_standing_reviewers runs.
    for warm in ["reviewer-warm-1", "reviewer-warm-2"] {
        actor_upsert_host_spawn(
            &store,
            &Caller::new(warm),
            ActorUpsertReq {
                id: Some(warm.into()),
                tags: vec!["actor".into(), "agent".into(), "role:reviewer".into(), "standing".into(), "offline".into()],
                spec: Some(json!({ "role": "reviewer", "keep_alive": true })),
                ..Default::default()
            },
            &["role:reviewer".into()],
        )
        .unwrap();
    }

    put_task(
        &store,
        "t-warm-1",
        "in_review",
        1,
        &["rust"],
        json!({
            "owner": "worker-900",
            "pending_change": "991234567",
            "snapshot_hash": "snap-r1-abc",
            "verified_receipt": {
                "verified_receipt_sha": "deadbeef0001",
                "snapshot_hash": "snap-r1-abc",
                "changed_files": ["packages/swarm/src/task_dispatch.rs"],
                "passed": true
            }
        }),
    );

    let r1 = dispatcher.run_once_at(10_000).await.unwrap();
    let spawned = remote.spawned.lock().unwrap().clone();
    assert_eq!(
        spawned.iter().map(|s| s.principal.as_str()).collect::<Vec<_>>(),
        vec!["reviewer-warm-1", "reviewer-warm-2"],
        "must prewarm only standing reviewers and perform zero ephemeral reviewer cold spawns"
    );
    assert!(spawned.iter().all(|s| s.keep_alive == Some(true)));
    assert!(spawned.iter().all(|s| s.tags.iter().any(|t| t == TAG_STANDING)));

    // Bring actor nodes online (as live processes do after startup).
    for warm in ["reviewer-warm-1", "reviewer-warm-2"] {
        actor_upsert_host_spawn(
            &store,
            &Caller::new(warm),
            ActorUpsertReq {
                id: Some(warm.into()),
                tags: vec!["actor".into(), "agent".into(), "role:reviewer".into(), "standing".into()],
                spec: Some(json!({ "role": "reviewer", "keep_alive": true })),
                ..Default::default()
            },
            &["role:reviewer".into()],
        )
        .unwrap();
    }

    assert_eq!(r1.role_dispatched.len(), 1);
    assert_eq!(r1.role_dispatched[0].principal, "reviewer-warm-1");
    assert_eq!(r1.role_dispatched[0].binding, PoolBinding::TaskReview);
    assert_eq!(r1.role_dispatched[0].scope_id, "t-warm-1");
    assert!(!r1.role_dispatched[0].resumed);

    // Structured fast-path receipt fields must appear in both wake.deliver payload and prompt.
    let delivered = remote.delivered.lock().unwrap().clone();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].0, "reviewer-warm-1");
    assert_eq!(delivered[0].1.kind, EVENT_WAKE_DELIVER);
    assert_eq!(delivered[0].1.payload["pending_change"], json!("991234567"));
    assert_eq!(delivered[0].1.payload["snapshot_hash"], json!("snap-r1-abc"));
    assert_eq!(delivered[0].1.payload["verified_receipt_sha"], json!("deadbeef0001"));
    assert_eq!(
        delivered[0].1.payload["changed_files"],
        json!(["packages/swarm/src/task_dispatch.rs"])
    );
    let prompt = delivered[0].1.payload["prompt"].as_str().unwrap();
    assert!(prompt.contains("991234567"), "{prompt}");
    assert!(prompt.contains("snap-r1-abc"), "{prompt}");
    assert!(prompt.contains("deadbeef0001"), "{prompt}");
    assert!(prompt.contains("packages/swarm/src/task_dispatch.rs"), "{prompt}");

    // Review_by edge pins reviewer-warm-1.
    let rev_edges = store
        .edge_list_kind(Some("t-warm-1"), Some("agent:reviewer-warm-1"), Some(EDGE_REVIEW_BY))
        .unwrap();
    assert_eq!(rev_edges.len(), 1);

    // Re-sweeping while active must NOT double-wake or cold-spawn.
    let r2 = dispatcher.run_once_at(11_000).await.unwrap();
    assert!(r2.role_dispatched.is_empty(), "{:?}", r2.role_dispatched);
    assert_eq!(remote.spawned.lock().unwrap().len(), 2);

    // Round 1 requests changes -> worker updates receipt & re-enters in_review -> reviewer-warm-1
    // stays standing/alive and immediately receives round 2 follow-up wake.
    task_review(
        &store,
        &Caller::new("reviewer-warm-1"),
        TaskReviewReq {
            store: None,
            task_id: "t-warm-1".into(),
            verdict: ReviewVerdict::Changes,
            comment: Some("Add boundary test".into()),
            defect_class: None,
        },
    )
    .unwrap();
    let _ = dispatcher.run_once_at(12_000).await.unwrap();
    assert!(
        spawn.handle().is_running("reviewer-warm-1"),
        "standing reviewer must NOT be retired on changes verdict"
    );

    let n = store.node_get("t-warm-1").unwrap().unwrap();
    let mut tags_r2: Vec<String> =
        n.tags.into_iter().filter(|t| !t.starts_with("status:")).collect();
    tags_r2.push("status:in_review".into());
    let mut body_r2 = n.body;
    body_r2["status"] = json!("in_review");
    body_r2["snapshot_hash"] = json!("snap-r2-xyz");
    body_r2["verified_receipt"] = json!({
        "verified_receipt_sha": "deadbeef0002",
        "snapshot_hash": "snap-r2-xyz",
        "changed_files": ["packages/swarm/src/task_dispatch.rs", "packages/swarm/tests/task_dispatch_test.rs"],
        "passed": true
    });
    store
        .node_put(
            &Caller::new("worker-900"),
            NodePutReq {
                id: Some("t-warm-1".into()),
                tags: tags_r2,
                body: body_r2,
                expected_version: Some(n.version),
            },
        )
        .unwrap();

    let r3 = dispatcher.run_once_at(13_000).await.unwrap();
    assert_eq!(r3.role_dispatched.len(), 1);
    assert_eq!(r3.role_dispatched[0].principal, "reviewer-warm-1");
    assert_eq!(r3.role_dispatched[0].round, 2);
    assert!(r3.role_dispatched[0].resumed);
    let delivered_now = remote.delivered.lock().unwrap().clone();
    assert_eq!(delivered_now.len(), 2);
    assert_eq!(delivered_now[1].1.payload["verified_receipt_sha"], json!("deadbeef0002"));

    // Approval moves task to status:approved; standing reviewer remains online and becomes idle for
    // subsequent tasks!
    task_review(
        &store,
        &Caller::new("reviewer-warm-1"),
        TaskReviewReq {
            store: None,
            task_id: "t-warm-1".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("LGTM".into()),
            defect_class: None,
        },
    )
    .unwrap();
    let t_app = store.node_get("t-warm-1").unwrap().unwrap();
    assert_eq!(status_of(&t_app.tags, &t_app.body).as_deref(), Some("approved"));
    let _ = dispatcher.run_once_at(14_000).await.unwrap();
    assert!(spawn.handle().is_running("reviewer-warm-1"));

    // Subsequent task reuses reviewer-warm-1 immediately without cold spawn.
    put_task(
        &store,
        "t-warm-2",
        "in_review",
        1,
        &["rust"],
        json!({ "owner": "worker-900", "pending_change": "991234568" }),
    );
    let r4 = dispatcher.run_once_at(15_000).await.unwrap();
    assert_eq!(r4.role_dispatched.len(), 1);
    assert!(
        matches!(r4.role_dispatched[0].principal.as_str(), "reviewer-warm-1" | "reviewer-warm-2"),
        "{:?}",
        r4.role_dispatched
    );
    assert_eq!(remote.spawned.lock().unwrap().len(), 2, "still zero ephemeral cold spawns");

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn standing_reviewer_enforces_self_review_ban_and_ephemeral_overflow_fallback() {
    use impromptu_swarm::{
        actor_upsert_host_spawn, ActorUpsertReq, PoolBinding, RoleLifecycle, RolePoolConfig,
    };

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let mut cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 8,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        auto_promote_approved: false,
        standing_reviewers: vec!["reviewer-warm-1".into()],
        ..TaskDispatchConfig::default()
    };
    cfg.pools.insert(
        "reviewer".into(),
        RolePoolConfig {
            lifecycle: RoleLifecycle::Scoped,
            binding: PoolBinding::TaskReview,
            max_concurrent: Some(4),
            ..RolePoolConfig::default()
        },
    );
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    // Start standing reviewer-warm-1 via spawn so it is live in running_workers.
    actor_upsert_host_spawn(
        &store,
        &Caller::new("reviewer-warm-1"),
        ActorUpsertReq {
            id: Some("reviewer-warm-1".into()),
            tags: vec!["actor".into(), "agent".into(), "role:reviewer".into(), "standing".into()],
            spec: Some(json!({ "role": "reviewer", "keep_alive": true })),
            ..Default::default()
        },
        &["role:reviewer".into()],
    )
    .unwrap();
    spawn
        .handle()
        .tool_spawn(impromptu_swarm::AgentSpawnArgs {
            target: Some("mock://reviewer-warm-1".into()),
            principal: Some("reviewer-warm-1".into()),
            role: Some("reviewer".into()),
            keep_alive: Some(true),
            tags: Some(vec!["role:reviewer".into(), "standing".into()]),
            ..Default::default()
        })
        .await
        .unwrap();

    // Case A: t-self authored by reviewer-warm-1 -> self-review ban MUST exclude reviewer-warm-1
    // and fall back cleanly to spawning an ephemeral reviewer!
    put_task(
        &store,
        "t-self",
        "in_review",
        1,
        &[],
        json!({ "owner": "reviewer-warm-1", "pending_change": "991234900" }),
    );
    let r1 = dispatcher.run_once_at(10_000).await.unwrap();
    assert_eq!(r1.role_dispatched.len(), 1);
    assert_ne!(r1.role_dispatched[0].principal, "reviewer-warm-1");
    assert!(
        r1.role_dispatched[0].principal.starts_with("reviewer-t-self"),
        "expected ephemeral overflow reviewer for self-authored card, got {:?}",
        r1.role_dispatched[0]
    );

    // Case B: two normal cards enter in_review concurrently; t-norm-1 takes idle reviewer-warm-1,
    // and t-norm-2 falls back cleanly to an ephemeral overflow reviewer because the sole warm
    // reviewer is busy on t-norm-1.
    put_task(
        &store,
        "t-norm-1",
        "in_review",
        1,
        &[],
        json!({ "owner": "worker-1", "pending_change": "991234901" }),
    );
    put_task(
        &store,
        "t-norm-2",
        "in_review",
        2,
        &[],
        json!({ "owner": "worker-2", "pending_change": "991234902" }),
    );
    let r2 = dispatcher.run_once_at(11_000).await.unwrap();
    let d1 = r2.role_dispatched.iter().find(|d| d.scope_id == "t-norm-1").unwrap();
    let d2 = r2.role_dispatched.iter().find(|d| d.scope_id == "t-norm-2").unwrap();
    assert_eq!(d1.principal, "reviewer-warm-1");
    assert_ne!(d2.principal, "reviewer-warm-1");
    assert!(d2.principal.starts_with("reviewer-t-norm-2"));
    assert_eq!(remote.delivered.lock().unwrap().len(), 1);

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn standing_reviewer_retains_r1_affinity_on_stale_approves_and_enforces_fresh_and_multi_seat_safety()
{
    use impromptu_store::Handle;
    use impromptu_swarm::{
        actor_upsert_host_spawn, ActorUpsertReq, PoolBinding, PoolScope, RoleLifecycle,
        RolePoolConfig, EDGE_REVIEW_BY,
    };
    use impromptu_tasks::{review_task_in_store as task_review, ReviewVerdict, TaskReviewReq};

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let mut cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 8,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        auto_promote_approved: false,
        standing_reviewers: vec!["reviewer-warm-1".into(), "reviewer-warm-2".into()],
        ..TaskDispatchConfig::default()
    };
    cfg.pools.insert(
        "reviewer".into(),
        RolePoolConfig {
            lifecycle: RoleLifecycle::Scoped,
            binding: PoolBinding::TaskReview,
            max_concurrent: Some(4),
            ..RolePoolConfig::default()
        },
    );
    for warm in ["reviewer-warm-1", "reviewer-warm-2"] {
        cfg.pools.insert(
            warm.into(),
            RolePoolConfig {
                lifecycle: RoleLifecycle::Standing,
                scope: PoolScope::Task,
                binding: PoolBinding::Role,
                agent_type: Some("reviewer".into()),
                max_concurrent: Some(1),
                ..RolePoolConfig::default()
            },
        );
    }
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg).unwrap();

    for warm in ["reviewer-warm-1", "reviewer-warm-2"] {
        actor_upsert_host_spawn(
            &store,
            &Caller::new(warm),
            ActorUpsertReq {
                id: Some(warm.into()),
                tags: vec![
                    "actor".into(),
                    "agent".into(),
                    "role:reviewer".into(),
                    "standing".into(),
                ],
                spec: Some(json!({ "role": "reviewer", "keep_alive": true })),
                ..Default::default()
            },
            &["role:reviewer".into()],
        )
        .unwrap();
    }

    // Helper to transition an existing task node to a target status with an optional `updated_at_ms`
    // bump and body overrides.
    let update_task_status = |id: &str, status: &str, extra: Value| {
        let n = store.node_get(id).unwrap().unwrap();
        let mut tags: Vec<String> =
            n.tags.into_iter().filter(|t| !t.starts_with("status:")).collect();
        tags.push(format!("status:{status}"));
        let mut body = n.body;
        body["status"] = json!(status);
        if let Some(obj) = extra.as_object() {
            for (k, v) in obj {
                body[k] = v.clone();
            }
        }
        store
            .node_put(
                &Caller::new("worker-900"),
                NodePutReq { id: Some(id.into()), tags, body, expected_version: Some(n.version) },
            )
            .unwrap()
    };

    // EC1: Reproduce live R2 affinity loss when R1 reviewer is index 1 (`reviewer-warm-2`).
    // Occupy `reviewer-warm-1` on `t-busy-r1` first so `t-r2-affinity` gets `reviewer-warm-2`.
    put_task(
        &store,
        "t-busy-r1",
        "in_review",
        0,
        &["rust"],
        json!({ "owner": "worker-900", "pending_change": "991000001" }),
    );
    put_task(
        &store,
        "t-r2-affinity",
        "in_review",
        1,
        &["rust"],
        json!({ "owner": "worker-900", "pending_change": "991000002" }),
    );
    let r1 = dispatcher.run_once_at(10_000).await.unwrap();
    let d_busy = r1.role_dispatched.iter().find(|d| d.scope_id == "t-busy-r1").unwrap();
    let d_aff = r1.role_dispatched.iter().find(|d| d.scope_id == "t-r2-affinity").unwrap();
    assert_eq!(d_busy.principal, "reviewer-warm-1");
    assert_eq!(d_aff.principal, "reviewer-warm-2");

    // Both reviewers approve in R1, freeing both standing reviewers.
    for (tid, rev) in [("t-busy-r1", "reviewer-warm-1"), ("t-r2-affinity", "reviewer-warm-2")] {
        task_review(
            &store,
            &Caller::new(rev),
            TaskReviewReq {
                store: None,
                task_id: tid.into(),
                verdict: ReviewVerdict::Approve,
                comment: Some("R1 LGTM".into()),
                defect_class: None,
            },
        )
        .unwrap();
    }
    let _ = dispatcher.run_once_at(11_000).await.unwrap();
    let r1_approves = store
        .edge_list_kind(
            Some("agent:reviewer-warm-2"),
            Some("node:t-r2-affinity"),
            Some(EDGE_APPROVES),
        )
        .unwrap();
    assert_eq!(r1_approves.len(), 1, "R1 approves edge must exist before peel");
    let stale_approved_at = r1_approves[0].created_at;

    // Peel `t-r2-affinity` back to `in_progress` (keeping stale R1 `approves` edge), reconcile,
    // then re-enter `in_review` with `updated_at_ms > stale_approved_at`.
    update_task_status("t-r2-affinity", "in_progress", json!({}));
    let _ = dispatcher.run_once_at(12_000).await.unwrap();
    update_task_status(
        "t-r2-affinity",
        "in_review",
        json!({ "updated_at_ms": stale_approved_at + 10_000, "snapshot_hash": "snap-r2" }),
    );
    let r2 = dispatcher.run_once_at(13_000).await.unwrap();
    let d_r2 = r2
        .role_dispatched
        .iter()
        .find(|d| d.scope_id == "t-r2-affinity")
        .expect("t-r2-affinity must dispatch on R2");
    assert_eq!(
        d_r2.principal, "reviewer-warm-2",
        "idle R1 standing reviewer holding seat slot with stale approves must be retained via prior_affinity"
    );
    assert_eq!(d_r2.round, 2);
    assert!(d_r2.resumed);
    assert!(
        store
            .edge_list_kind(
                Some("agent:reviewer-warm-2"),
                Some("node:t-r2-affinity"),
                Some(EDGE_APPROVES),
            )
            .unwrap()
            .is_empty(),
        "stale R1 approves edge must be retracted on R2 dispatch so it cannot count toward quorum"
    );
    let r2_review_by = store
        .edge_list_kind(Some("t-r2-affinity"), None, Some(EDGE_REVIEW_BY))
        .unwrap();
    assert_eq!(r2_review_by.len(), 1);
    assert_eq!(r2_review_by[0].dst, "agent:reviewer-warm-2");

    // Complete `t-r2-affinity` so both standing reviewers are idle again for EC3 checks.
    task_review(
        &store,
        &Caller::new("reviewer-warm-2"),
        TaskReviewReq {
            store: None,
            task_id: "t-r2-affinity".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("R2 LGTM".into()),
            defect_class: None,
        },
    )
    .unwrap();
    let _ = dispatcher.run_once_at(14_000).await.unwrap();

    // EC3a: Multi-seat 2/2 retains two distinct reviewers across post-peel R2 and retracts both
    // stale R1 approvals.
    put_task(
        &store,
        "t-2of2",
        "in_review",
        1,
        &["rust"],
        json!({ "owner": "worker-900", "required_approvals": 2, "pending_change": "991000003" }),
    );
    let r_2of2_r1 = dispatcher.run_once_at(15_000).await.unwrap();
    let seats_r1: Vec<&str> = r_2of2_r1
        .role_dispatched
        .iter()
        .filter(|d| d.scope_id == "t-2of2")
        .map(|d| d.principal.as_str())
        .collect();
    assert_eq!(seats_r1, vec!["reviewer-warm-1", "reviewer-warm-2"]);
    for rev in ["reviewer-warm-1", "reviewer-warm-2"] {
        task_review(
            &store,
            &Caller::new(rev),
            TaskReviewReq {
                store: None,
                task_id: "t-2of2".into(),
                verdict: ReviewVerdict::Approve,
                comment: Some("2/2 R1 LGTM".into()),
                defect_class: None,
            },
        )
        .unwrap();
    }
    let _ = dispatcher.run_once_at(16_000).await.unwrap();
    let max_2of2_app = store
        .edge_list_kind(None, Some("node:t-2of2"), Some(EDGE_APPROVES))
        .unwrap()
        .iter()
        .map(|e| e.created_at)
        .max()
        .unwrap();
    update_task_status("t-2of2", "in_progress", json!({}));
    let _ = dispatcher.run_once_at(17_000).await.unwrap();
    update_task_status(
        "t-2of2",
        "in_review",
        json!({ "updated_at_ms": max_2of2_app + 10_000 }),
    );
    let r_2of2_r2 = dispatcher.run_once_at(18_000).await.unwrap();
    let seats_r2: Vec<(u32, &str)> = r_2of2_r2
        .role_dispatched
        .iter()
        .filter(|d| d.scope_id == "t-2of2")
        .map(|d| (d.seat, d.principal.as_str()))
        .collect();
    assert_eq!(
        seats_r2,
        vec![(1, "reviewer-warm-1"), (2, "reviewer-warm-2")],
        "2/2 R2 must retain each seat's own standing reviewer distinctly"
    );
    assert!(
        store.edge_list_kind(None, Some("node:t-2of2"), Some(EDGE_APPROVES)).unwrap().is_empty(),
        "both stale 2/2 R1 approves edges must be retracted on R2 dispatch"
    );
    for rev in ["reviewer-warm-1", "reviewer-warm-2"] {
        task_review(
            &store,
            &Caller::new(rev),
            TaskReviewReq {
                store: None,
                task_id: "t-2of2".into(),
                verdict: ReviewVerdict::Approve,
                comment: Some("2/2 R2 LGTM".into()),
                defect_class: None,
            },
        )
        .unwrap();
    }
    let _ = dispatcher.run_once_at(19_000).await.unwrap();

    // EC3b: Candidate holding a stale `approves` when `slot_opt` is None (different/unowned seat)
    // is still excluded so a multi-seat or manually-approved actor is never double-assigned.
    put_task(
        &store,
        "t-diff-seat",
        "in_review",
        1,
        &["rust"],
        json!({ "owner": "worker-900", "pending_change": "991000004" }),
    );
    let stale_edge = store
        .commit_as(
            &Caller::new("reviewer-warm-1"),
            &[],
            &[CommitOp::PutEdge {
                actor: "agent:reviewer-warm-1".into(),
                src: "agent:reviewer-warm-1".into(),
                dst: Handle::Node("t-diff-seat".into()),
                kind: Some(EDGE_APPROVES.into()),
            }],
        )
        .unwrap()
        .edges
        .remove(0);
    update_task_status(
        "t-diff-seat",
        "in_review",
        json!({ "updated_at_ms": stale_edge.created_at + 10_000 }),
    );
    let r_diff = dispatcher.run_once_at(20_000).await.unwrap();
    let d_diff = r_diff
        .role_dispatched
        .iter()
        .find(|d| d.scope_id == "t-diff-seat")
        .expect("t-diff-seat must dispatch");
    assert_eq!(
        d_diff.principal, "reviewer-warm-2",
        "candidate with stale approves for a non-matching seat (slot_opt=None) must be excluded"
    );
    task_review(
        &store,
        &Caller::new("reviewer-warm-2"),
        TaskReviewReq {
            store: None,
            task_id: "t-diff-seat".into(),
            verdict: ReviewVerdict::Approve,
            comment: Some("LGTM".into()),
            defect_class: None,
        },
    )
    .unwrap();
    let _ = dispatcher.run_once_at(21_000).await.unwrap();

    // EC3c: Fresh `approves` (`>= updated_ms`) still excludes even the seat's own prior reviewer.
    put_task(
        &store,
        "t-fresh-own",
        "in_review",
        1,
        &["rust"],
        json!({ "owner": "worker-900", "required_approvals": 2, "pending_change": "991000005" }),
    );
    let r_fresh_1 = dispatcher.run_once_at(22_000).await.unwrap();
    assert_eq!(
        r_fresh_1
            .role_dispatched
            .iter()
            .filter(|d| d.scope_id == "t-fresh-own")
            .count(),
        2
    );
    for rev in ["reviewer-warm-1", "reviewer-warm-2"] {
        task_review(
            &store,
            &Caller::new(rev),
            TaskReviewReq {
                store: None,
                task_id: "t-fresh-own".into(),
                verdict: ReviewVerdict::Approve,
                comment: Some("R1".into()),
                defect_class: None,
            },
        )
        .unwrap();
    }
    let _ = dispatcher.run_once_at(23_000).await.unwrap();
    update_task_status("t-fresh-own", "in_progress", json!({}));
    let _ = dispatcher.run_once_at(24_000).await.unwrap();
    // Re-enter `in_review` and then commit a fresh `approves` for `reviewer-warm-1` (`created_at >=
    // updated_ms`) while `reviewer-warm-2`'s approval remains stale (`< updated_ms`).
    let t_fresh_node = update_task_status("t-fresh-own", "in_review", json!({}));
    store
        .commit_as(
            &Caller::new("reviewer-warm-1"),
            &[],
            &[CommitOp::PutEdge {
                actor: "agent:reviewer-warm-1".into(),
                src: "agent:reviewer-warm-1".into(),
                dst: Handle::Node("t-fresh-own".into()),
                kind: Some(EDGE_APPROVES.into()),
            }],
        )
        .unwrap();
    let fresh_edges = store
        .edge_list_kind(
            Some("agent:reviewer-warm-1"),
            Some("node:t-fresh-own"),
            Some(EDGE_APPROVES),
        )
        .unwrap();
    assert!(fresh_edges[0].created_at >= t_fresh_node.updated_at);
    // Reconcile marks both slots `pending_resume = true`, but seat 1 MUST exclude `reviewer-warm-1`
    // because its `approves` is fresh (`>= updated_ms`).
    let r_fresh_2 = dispatcher.run_once_at(25_000).await.unwrap();
    let dispatched_fresh: Vec<&str> = r_fresh_2
        .role_dispatched
        .iter()
        .filter(|d| d.scope_id == "t-fresh-own")
        .map(|d| d.principal.as_str())
        .collect();
    assert!(
        !dispatched_fresh.contains(&"reviewer-warm-1"),
        "fresh approves (>= updated_ms) must never re-dispatch reviewer-warm-1: {dispatched_fresh:?}"
    );
    assert!(
        store
            .edge_list_kind(
                Some("agent:reviewer-warm-1"),
                Some("node:t-fresh-own"),
                Some(EDGE_APPROVES),
            )
            .unwrap()
            .len()
            == 1,
        "fresh approves edge must not be retracted"
    );

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn dag_reconcile_skips_actively_snoozed_tasks_and_preserves_expiry_and_critical_holds() {
    use impromptu_swarm::{
        actor_upsert, ActorUpsertReq, AttentionCap, DagReconcileConfig, DagReconcileReason,
        TAG_CIRCUIT_OPEN, TAG_PARKED,
    };

    let root = TempDir::new().unwrap();
    let store = in_memory_store();
    store.seed_owner("human:alice").unwrap();
    store
        .install_hook_plugin(&Swarm {
            attention_cap: AttentionCap {
                enabled: true,
                window_ms: 0,
                deliver_leading_edge: true,
            },
            ..Swarm::default()
        })
        .unwrap();
    let lead = Caller::new("agent:lead");
    actor_upsert(
        &store,
        &Caller::human("alice").unwrap(),
        ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["agent:lead".into(), "role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();

    let t0 = 1_000_000i64;
    let t1 = t0 + 60_000;
    let oversized_scopes: Vec<String> = (0..20).map(|i| format!("packages/big/f{i}.rs")).collect();

    // Active upstream task for DisjointSerialDep candidate.
    put_task(&store, "t-up", "in_progress", 1, &[], json!({ "file_scopes": ["packages/up/**"] }));
    // 1a. Parked oversized task (scopes >= 20, waiting:external:*) snoozed for 24h.
    put_task(
        &store,
        "t-snoozed-oversized",
        "blocked",
        2,
        &[TAG_PARKED, "waiting:external:vendor"],
        json!({
            "blocked_kind": "parked",
            "file_scopes": oversized_scopes,
            "deferred_until_ms": t0 + 86_400_000,
        }),
    );
    // 1b. Non-circuit-open ErrorHold snoozed until 1ms past the periodic sweep.
    put_task(
        &store,
        "t-snoozed-err",
        "blocked",
        2,
        &[TAG_PARKED],
        json!({
            "blocked_kind": "parked",
            "parked_stage": "dispatch",
            "last_dispatch_error": "transient quota timeout",
            "file_scopes": ["packages/err/a.rs"],
            "deferred_until_ms": t1 + 1,
        }),
    );
    // 1c. DisjointSerialDep snoozed until 1ms past the periodic sweep.
    put_task(
        &store,
        "t-snoozed-disjoint",
        "todo",
        2,
        &[],
        json!({
            "file_scopes": ["packages/disjoint/a.rs"],
            "deferred_until_ms": t1 + 1,
        }),
    );
    add_depends_on_edge(&store, &lead, "t-snoozed-disjoint", "t-up");

    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let d = TaskDispatcher::new(
        store.clone(),
        spawn.handle(),
        TaskDispatchConfig {
            enabled: true,
            max_concurrent_tasks: 6,
            worker_target_scheme: "mock".into(),
            dev_workspace: None,
            auto_promote_approved: false,
            dag_reconcile: DagReconcileConfig {
                enabled: true,
                interval_secs: 60,
                wake_cooldown_secs: 600,
                min_free_disk_mib: 256,
                min_free_mem_mib: 256,
            },
            ..TaskDispatchConfig::default()
        },
    )
    .unwrap()
    .with_resource_probe(MutableResourceProbe::healthy());

    // Boot sweep: all 3 candidates are actively snoozed -> 0 bottlenecks, None fp, 0 wakes.
    let r_boot = d.run_once_at(t0).await.unwrap();
    let s_boot = r_boot.dag_reconcile.expect("boot reconcile summary");
    assert_eq!(s_boot.trigger, DagReconcileReason::Boot);
    assert_eq!(s_boot.bottleneck_count, 0, "boot should skip snoozed tasks: {s_boot:?}");
    assert_eq!(s_boot.fingerprint, None);
    assert!(!s_boot.wake_emitted);
    assert_eq!(s_boot.wake_suppressed_reason.as_deref(), Some("clean"));
    assert!(dag_reconcile_events(&store).is_empty());

    // Periodic sweep at t1 (still 1ms before t1 + 1 expiry): still 0 bottlenecks and 0 wakes.
    let r_per = d.run_once_at(t1).await.unwrap();
    let s_per = r_per.dag_reconcile.expect("periodic reconcile summary");
    assert_eq!(s_per.trigger, DagReconcileReason::Periodic);
    assert_eq!(s_per.bottleneck_count, 0, "periodic should skip snoozed tasks: {s_per:?}");
    assert_eq!(s_per.fingerprint, None);
    assert!(!s_per.wake_emitted);
    assert_eq!(s_per.wake_suppressed_reason.as_deref(), Some("clean"));
    assert!(dag_reconcile_events(&store).is_empty());

    // Periodic sweep after t1 + 1 expires: t-snoozed-err and t-snoozed-disjoint surface,
    // while t-snoozed-oversized (24h snooze) stays omitted.
    let r_exp = d.run_once_at(t1 + 60_000).await.unwrap();
    let s_exp = r_exp.dag_reconcile.expect("post-expiry periodic reconcile");
    assert_eq!(s_exp.trigger, DagReconcileReason::Periodic);
    assert_eq!(s_exp.bottleneck_count, 2, "expired tasks must surface: {s_exp:?}");
    assert!(s_exp.fingerprint.is_some());
    assert!(s_exp.wake_emitted);
    let evs = dag_reconcile_events(&store);
    assert_eq!(evs.len(), 1);
    let mut ids: Vec<&str> = evs[0].payload["task_ids"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    ids.sort();
    assert_eq!(ids, vec!["t-snoozed-disjoint", "t-snoozed-err"]);

    // BlockedSubmitted & circuit_open stay visible even when actively snoozed.
    put_task(
        &store,
        "t-snoozed-sub",
        "blocked",
        1,
        &[],
        json!({
            "blocked_kind": "external",
            "submitted_change": 777,
            "file_scopes": ["packages/sub/a.rs"],
            "deferred_until_ms": t0 + 86_400_000,
        }),
    );
    put_task(
        &store,
        "t-snoozed-co-tag",
        "blocked",
        1,
        &[TAG_PARKED, TAG_CIRCUIT_OPEN],
        json!({
            "blocked_kind": "parked",
            "parked_stage": "dispatch",
            "last_dispatch_error": "boom",
            "file_scopes": ["packages/co1/a.rs"],
            "deferred_until_ms": t0 + 86_400_000,
        }),
    );
    put_task(
        &store,
        "t-snoozed-co-body",
        "blocked",
        1,
        &[TAG_PARKED],
        json!({
            "blocked_kind": "parked",
            "circuit_open": true,
            "last_dispatch_error": "boom2",
            "file_scopes": ["packages/co2/a.rs"],
            "deferred_until_ms": t0 + 86_400_000,
        }),
    );
    // Re-snooze the two expired tasks so only critical exceptions should surface.
    for (id, status, tags, extra) in [
        (
            "t-snoozed-err",
            "blocked",
            vec![TAG_PARKED],
            json!({
                "blocked_kind": "parked",
                "parked_stage": "dispatch",
                "last_dispatch_error": "transient quota timeout",
                "file_scopes": ["packages/err/a.rs"],
                "deferred_until_ms": t0 + 86_400_000,
            }),
        ),
        (
            "t-snoozed-disjoint",
            "todo",
            vec![],
            json!({
                "file_scopes": ["packages/disjoint/a.rs"],
                "deferred_until_ms": t0 + 86_400_000,
            }),
        ),
    ] {
        put_task(&store, id, status, 2, &tags, extra);
    }
    let r_crit = d.run_once_at(t1 + 120_000).await.unwrap();
    let s_crit = r_crit.dag_reconcile.expect("critical exceptions reconcile");
    assert_eq!(s_crit.bottleneck_count, 3, "critical holds must stay visible: {s_crit:?}");
    assert!(s_crit.wake_emitted);
    let evs2 = dag_reconcile_events(&store);
    assert_eq!(evs2.len(), 2);
    let mut crit_ids: Vec<&str> = evs2[1].payload["task_ids"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    crit_ids.sort();
    assert_eq!(crit_ids, vec!["t-snoozed-co-body", "t-snoozed-co-tag", "t-snoozed-sub"]);

    // Direct boundary oracle: exact expiry, cleared, malformed, absent, unsnoozed external-wait,
    // and now_ms <= 0 with deferred_until_ms <= 0 all surface normally.
    use impromptu_swarm::{collect_residual_bottlenecks, BottleneckKind};
    use std::collections::HashMap;

    let bstore = open_memory_store_with_swarm();
    let now_b = 5_000_000i64;
    let oversized_b: Vec<String> = (0..20).map(|i| format!("packages/b/f{i}.rs")).collect();
    let boundary_cases: &[(&str, Value)] = &[
        ("b-exact", json!(now_b)),
        ("b-past", json!(now_b - 1)),
        ("b-zero", json!(0)),
        ("b-neg", json!(-1)),
        ("b-null", Value::Null),
        ("b-str", json!("9999999999999")),
        ("b-bool", json!(true)),
        ("b-float", json!(9_999_999.5)),
    ];
    for (id, val) in boundary_cases {
        put_task(
            &bstore,
            id,
            "blocked",
            2,
            &[TAG_PARKED, "waiting:external:vendor"],
            json!({
                "blocked_kind": "parked",
                "file_scopes": oversized_b,
                "deferred_until_ms": val,
            }),
        );
    }
    put_task(
        &bstore,
        "b-absent",
        "blocked",
        2,
        &[TAG_PARKED, "waiting:external:vendor"],
        json!({
            "blocked_kind": "parked",
            "file_scopes": oversized_b,
        }),
    );
    put_task(
        &bstore,
        "b-active-plus-one",
        "blocked",
        2,
        &[TAG_PARKED, "waiting:external:vendor"],
        json!({
            "blocked_kind": "parked",
            "file_scopes": oversized_b,
            "deferred_until_ms": now_b + 1,
        }),
    );

    let bnodes = bstore.node_query(impromptu_store::NodeQuery::default()).unwrap();
    let bedges = Vec::new();
    let empty_ledger = DispatchLedger::default();
    let empty_running = HashSet::new();
    let empty_peels = HashMap::new();
    let bcfg = TaskDispatchConfig::default();

    let got = collect_residual_bottlenecks(
        &bcfg,
        &bnodes,
        &bedges,
        &empty_ledger,
        &empty_running,
        &empty_peels,
        now_b,
    );
    let mut got_ids: Vec<&str> = got.iter().map(|b| b.task_id.as_str()).collect();
    got_ids.sort();
    assert_eq!(
        got_ids,
        vec![
            "b-absent", "b-bool", "b-exact", "b-float", "b-neg", "b-null", "b-past", "b-str",
            "b-zero",
        ]
    );
    assert!(got.iter().all(|b| b.kind == BottleneckKind::ConflictOrOversized));

    // With now_ms <= 0, cleared snoozes (0 and -1) still surface, while positive future values hide.
    for clock in [0i64, -100i64] {
        let got_neg = collect_residual_bottlenecks(
            &bcfg,
            &bnodes,
            &bedges,
            &empty_ledger,
            &empty_running,
            &empty_peels,
            clock,
        );
        let neg_ids: HashSet<&str> = got_neg.iter().map(|b| b.task_id.as_str()).collect();
        for must_surface in ["b-zero", "b-neg", "b-null", "b-str", "b-bool", "b-float", "b-absent"]
        {
            assert!(
                neg_ids.contains(must_surface),
                "clock={clock} must still surface {must_surface}: {neg_ids:?}"
            );
        }
        assert!(
            !neg_ids.contains("b-active-plus-one"),
            "clock={clock} must omit positive future snooze"
        );
    }

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn dag_reconcile_holds_non_human_waits_and_unblocks_on_clear() {
    use impromptu_swarm::{status_of, DagReconcileReason, EVENT_TASK_UNBLOCKED};

    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let lead = Caller::new("lead");
    let probe = MutableResourceProbe::healthy();

    // Satisfied prerequisites: one approved+submitted_change, one done.
    put_task(
        &store,
        "t-pre-sub",
        "approved",
        1,
        &[],
        json!({ "file_scopes": ["packages/pre1/**"], "submitted_change": "chg-101" }),
    );
    put_task(
        &store,
        "t-pre-done",
        "done",
        1,
        &[],
        json!({ "file_scopes": ["packages/pre2/**"], "submitted_change": "chg-102" }),
    );

    // Zero-edge dependency-blocked tasks carrying non-human waits (must stay blocked).
    let held_cases: &[(&str, &[&str], Option<&str>, Value)] = &[
        ("t-zero-role-lead", &["waiting:role:lead"], None, json!({})),
        (
            "t-zero-agent-lead",
            &["waiting:agent:lead"],
            None,
            json!({ "dispatched_worker": "worker-1" }),
        ),
        ("t-zero-role-pm", &["waiting:role:pm"], None, json!({})),
        ("t-zero-agent-pm", &["waiting:agent:pm-7"], None, json!({})),
        ("t-zero-role-rev", &["waiting:role:reviewer"], None, json!({})),
        ("t-zero-ext", &["waiting:external:foo"], None, json!({})),
        ("t-zero-combo", &["waiting:human:alice", "waiting:role:lead"], None, json!({})),
        // Satisfied-edge dependency-blocked tasks carrying non-human waits (must stay blocked).
        ("t-dep-role-lead", &["waiting:role:lead"], Some("t-pre-sub"), json!({})),
        (
            "t-dep-agent-lead",
            &["waiting:agent:lead"],
            Some("t-pre-done"),
            json!({ "dispatched_worker": "worker-1" }),
        ),
        ("t-dep-ext", &["waiting:external:vendor"], Some("t-pre-sub"), json!({})),
        (
            "t-dep-combo",
            &["waiting:human:alice", "waiting:role:lead"],
            Some("t-pre-done"),
            json!({}),
        ),
    ];

    for (id, wait_tags, prereq, extra) in held_cases {
        let mut body = json!({
            "blocked_kind": "dependency",
            "blocked_reason": format!("hold-{id}"),
            "file_scopes": [format!("packages/{id}/**")],
        });
        if let (Some(dst), Some(src)) = (body.as_object_mut(), extra.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        put_task(&store, id, "blocked", 2, wait_tags, body);
        if let Some(p) = prereq {
            add_depends_on_edge(&store, &lead, id, p);
        }
    }

    // Tasks that MUST still unblock once prerequisites complete:
    // - human-only wait unblocks to todo, keeps waiting:human:alice, stays undispatched.
    // - worker-handoff waits (waiting:role:worker and waiting:agent:<dispatched_worker>) unblock
    //   and dispatch normally.
    put_task(
        &store,
        "t-human-only",
        "blocked",
        2,
        &["waiting:human:alice"],
        json!({
            "blocked_kind": "dependency",
            "blocked_reason": "waiting on t-pre-sub",
            "file_scopes": ["packages/human-only/**"],
        }),
    );
    add_depends_on_edge(&store, &lead, "t-human-only", "t-pre-sub");

    put_task(
        &store,
        "t-worker-role",
        "blocked",
        2,
        &["waiting:role:worker"],
        json!({
            "blocked_kind": "dependency",
            "blocked_reason": "waiting on t-pre-sub",
            "file_scopes": ["packages/worker-role/**"],
        }),
    );
    add_depends_on_edge(&store, &lead, "t-worker-role", "t-pre-sub");

    put_task(
        &store,
        "t-worker-agent-bare",
        "blocked",
        2,
        &["waiting:agent:worker-handoff-1"],
        json!({
            "blocked_kind": "dependency",
            "blocked_reason": "waiting on t-pre-done",
            "dispatched_worker": "worker-handoff-1",
            "file_scopes": ["packages/worker-bare/**"],
        }),
    );
    add_depends_on_edge(&store, &lead, "t-worker-agent-bare", "t-pre-done");

    put_task(
        &store,
        "t-worker-agent-prefixed",
        "blocked",
        2,
        &["waiting:agent:worker-handoff-2"],
        json!({
            "blocked_kind": "dependency",
            "blocked_reason": "waiting on t-pre-done",
            "dispatched_worker": "agent:worker-handoff-2",
            "file_scopes": ["packages/worker-prefixed/**"],
        }),
    );
    add_depends_on_edge(&store, &lead, "t-worker-agent-prefixed", "t-pre-done");

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 16,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        auto_promote_approved: false,
        ..TaskDispatchConfig::default()
    };
    let (spawn, _bridge, _remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let dispatcher = TaskDispatcher::new(store.clone(), spawn.handle(), cfg)
        .unwrap()
        .with_resource_probe(probe);

    // 1. Boot sweep: unblocks human-only and worker-handoff waits, holds every non-human wait.
    let rep1 = dispatcher.run_once_at(10_000).await.unwrap();
    let sum1 = rep1.dag_reconcile.clone().expect("boot reconcile summary");
    assert_eq!(sum1.trigger, DagReconcileReason::Boot);
    assert_eq!(
        sum1.unblocked,
        vec![
            "t-human-only",
            "t-worker-agent-bare",
            "t-worker-agent-prefixed",
            "t-worker-role",
        ]
    );
    let mut disp1: Vec<&str> = rep1.dispatched.iter().map(|d| d.task_id.as_str()).collect();
    disp1.sort();
    assert_eq!(
        disp1,
        vec!["t-worker-agent-bare", "t-worker-agent-prefixed", "t-worker-role"]
    );

    let human_only = store.node_get("t-human-only").unwrap().unwrap();
    assert_eq!(status_of(&human_only.tags, &human_only.body).as_deref(), Some("todo"));
    assert!(human_only.has_tag("waiting:human:alice"));

    for (id, wait_tags, _, _) in held_cases {
        let n = store.node_get(id).unwrap().unwrap();
        assert_eq!(status_of(&n.tags, &n.body).as_deref(), Some("blocked"), "{id}");
        assert_eq!(
            n.body.get("blocked_kind").and_then(Value::as_str),
            Some("dependency"),
            "{id}"
        );
        assert_eq!(
            n.body.get("blocked_reason").and_then(Value::as_str),
            Some(format!("hold-{id}").as_str()),
            "{id}"
        );
        for wt in *wait_tags {
            assert!(n.has_tag(wt), "{id} missing wait tag {wt}: {:?}", n.tags);
        }
    }

    let unblocked_targets_1: HashSet<String> = store
        .events_since(0, Some(512))
        .unwrap()
        .into_iter()
        .filter(|ev| ev.kind == EVENT_TASK_UNBLOCKED)
        .map(|ev| ev.target)
        .collect();
    for (id, _, _, _) in held_cases {
        assert!(
            !unblocked_targets_1.contains(*id),
            "held task {id} must not emit task.unblocked"
        );
    }

    // 2. Subsequent tick before interval_secs must NOT spin a spurious Periodic reconcile sweep.
    let rep2 = dispatcher.run_once_at(15_000).await.unwrap();
    assert!(
        rep2.dag_reconcile.is_none(),
        "held non-human waits must not trigger empty Periodic sweeps: {:?}",
        rep2.dag_reconcile
    );
    assert!(rep2.dispatched.is_empty());

    // 3. Clearing the non-human wait tag wakes reconcile immediately and unblocks both tasks:
    //    - t-dep-role-lead unblocks and dispatches.
    //    - t-dep-combo unblocks to todo, retains waiting:human:alice, and stays undispatched.
    for id in ["t-dep-role-lead", "t-dep-combo"] {
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::RemoveTags {
                    id: id.into(),
                    tags: vec!["waiting:role:lead".into()],
                    actor: lead.principal.clone(),
                }],
            )
            .unwrap();
    }
    let rep3 = dispatcher.run_once_at(20_000).await.unwrap();
    let sum3 = rep3.dag_reconcile.clone().expect("clearing non-human wait triggers reconcile");
    assert_eq!(sum3.trigger, DagReconcileReason::Periodic);
    assert_eq!(sum3.unblocked, vec!["t-dep-combo", "t-dep-role-lead"]);
    let disp3: Vec<&str> = rep3.dispatched.iter().map(|d| d.task_id.as_str()).collect();
    assert_eq!(disp3, vec!["t-dep-role-lead"]);

    let combo_after = store.node_get("t-dep-combo").unwrap().unwrap();
    assert_eq!(status_of(&combo_after.tags, &combo_after.body).as_deref(), Some("todo"));
    assert!(combo_after.has_tag("waiting:human:alice"));
    assert!(!combo_after.has_tag("waiting:role:lead"));

    // Remaining held tasks stay blocked with blocked_reason preserved.
    let still_held = store.node_get("t-zero-agent-lead").unwrap().unwrap();
    assert_eq!(status_of(&still_held.tags, &still_held.body).as_deref(), Some("blocked"));
    assert_eq!(
        still_held.body.get("blocked_reason").and_then(Value::as_str),
        Some("hold-t-zero-agent-lead")
    );

    spawn.handle().shutdown_all().await;
}

/// Regression tests for `preserve_node_owner` emitting `OMITTED_ACTOR` on foreign/`"store"`-owned
/// live node updates across `StoreSessionAuth` / RPC store auth + `ProtectedWrites`:
/// - `store`-owned & `human:*`-owned task claim, failure annotation/parking, `dag_reconcile` unblock,
///   worker stop/resume, approved-task close (`status:done`), and `task_leases` overlay/claim/release
///   all succeed for `agent:lead` with zero `ops_claim_reserved_store` or owner-takeover rejections,
///   preserve persisted `node.owner`, and stamp `node.put` event `actor = "agent:lead"`.
#[tokio::test]
async fn store_and_human_owned_tasks_dispatch_park_unblock_stop_resume_and_close_over_rpc_auth() {
    use impromptu_core::state::{
        CommitError, Precondition, OMITTED_ACTOR, POLICY_TABLE_RULES, POLICY_TAG_RULES,
    };
    use impromptu_store::rpc_server::{
        build_store_registry_with_auth, OpenedStore, StoreServerAuth, StoreServerOpener,
        StoreSessionAuth,
    };
    use impromptu_store::{
        mint_store_auth_token, ProtectedWrites, RpcStoreBackend, StoreOpenParams,
    };
    use impromptu_swarm::dag_reconcile::{DagReconcileConfig, DagReconcileReason};
    use impromptu_swarm::host_placement::RunnerExecutionProfile;
    use impromptu_swarm::task_dispatch::{
        acquire_task_lease_atomic, install_task_leases_policy_overlay, reap_expired_task_leases,
        AcquireTaskLeaseReq,
    };
    use impromptu_swarm::{swarm_protected_writes_rules, TAG_CIRCUIT_OPEN, TAG_PARKED};

    struct SharedStoreOpener(Store);
    impl StoreServerOpener for SharedStoreOpener {
        fn open(
            &self,
            _params: &StoreOpenParams,
        ) -> Result<OpenedStore, impromptu_core::rpc::RpcError> {
            Ok(OpenedStore {
                backend: self.0.backend().clone(),
                backend_name: "memory".into(),
                path: None,
                shared_hooks: self.0.hooks().cloned(),
            })
        }
    }

    let root = TempDir::new().unwrap();
    let base_store = in_memory_store();
    base_store.seed_owner("human:alice").unwrap();
    let mut pw = ProtectedWrites::default().with_rules(swarm_protected_writes_rules());
    pw.mutable_tag_prefixes.push("status:".into());
    pw.mutable_tag_prefixes.push("parked".into());
    pw.mutable_tag_prefixes.push("circuit_open".into());
    base_store.install_hook_plugin(&pw).expect("install ProtectedWrites");
    base_store.install_hook_plugin(&Swarm::default()).expect("install Swarm");

    let secret = [0x42u8; 32];
    // 64-hex admin token matches the real OOP supervisor `StoreSessionAuth::Admin` session
    // (required for `ActorBridge` worker-actor `delegated_tags`, while still enforcing
    // `ops_claim_reserved_store` on every external commit); we also open a strict
    // principal-bound `agent:lead` RPC client below to verify non-admin RPC calls too.
    let admin_token: String = secret.iter().map(|b| format!("{b:02x}")).collect();
    let lead_token = mint_store_auth_token(&secret, Some("rpc-owner-preserve"), "agent:lead")
        .expect("mint agent:lead token");
    let alice_token = mint_store_auth_token(&secret, Some("rpc-owner-preserve"), "human:alice")
        .expect("mint human:alice token");

    let connect_rpc = |base: &Store, token: String, caller: &str, _multi_user: bool| -> Store {
        let opener: Arc<dyn StoreServerOpener> = Arc::new(SharedStoreOpener(base.clone()));
        let mut srv_auth =
            StoreServerAuth::with_secret(secret, Some("rpc-owner-preserve".into()))
                .with_primary_target(":inproc:");
        if let Some(h) = base.hooks() {
            srv_auth = srv_auth.with_preinstalled_hooks(Arc::clone(h));
        }
        let rpc_be = RpcStoreBackend::connect_in_process_registry_with_token(
            move |sd| {
                build_store_registry_with_auth("store-test", Some("0.1.0"), opener, srv_auth, sd)
            },
            Some(token),
            StoreOpenParams { target: ":inproc:".into(), ..Default::default() },
        )
        .expect("connect rpc store");
        Store::from_backend_unhooked(Arc::new(rpc_be)).with_caller(Caller::raw(caller))
    };

    let seed_task = |id: &str, owner: &Caller, status: &str, extra_tags: &[&str], extra: Value| {
        let mut tags = vec!["task".to_string(), format!("status:{status}")];
        tags.extend(extra_tags.iter().map(|t| (*t).to_string()));
        let mut body = json!({
            "title": format!("Task {id}"),
            "description": format!("Execute {id}"),
            "status": status,
            "priority": 1,
            "channel": "impromptu",
            "file_scopes": [format!("src/{id}.rs")],
        });
        if let (Some(dst), Some(src)) = (body.as_object_mut(), extra.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        base_store
            .node_put(
                owner,
                NodePutReq { id: Some(id.into()), tags, body, expected_version: None },
            )
            .expect("seed task");
    };

    // Edge case 1 & 3: live `status:todo` tasks owned by `"store"` (with `"store"`-sourced
    // `status:todo` tag) and `"human:alice"`, plus a `"store"`-owned dependency-blocked task and
    // a `"store"`-owned approved task ready to close.
    seed_task("t-store-claim", &Caller::store(), "todo", &[], json!({}));
    seed_task("t-human-claim", &Caller::new("human:alice"), "todo", &[], json!({}));
    seed_task("t-store-dep-done", &Caller::store(), "done", &[], json!({}));
    seed_task(
        "t-store-unblock",
        &Caller::store(),
        "blocked",
        &[],
        json!({ "blocked_kind": "dependency", "blocked_reason": "waiting on dep" }),
    );
    base_store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutEdge {
                actor: STORE_PRINCIPAL.into(),
                src: "t-store-unblock".into(),
                dst: Handle::Node("t-store-dep-done".into()),
                kind: Some(EDGE_KIND_DEPENDS_ON.into()),
            }],
        )
        .unwrap();
    seed_task(
        "t-store-approved",
        &Caller::store(),
        "approved",
        &[],
        json!({ "required_approvals": 0 }),
    );
    // Pre-seed policy nodes as `"store"` so `install_task_leases_policy_overlay` updates live
    // `"store"`-owned nodes over RPC auth.
    for pid in [POLICY_TAG_RULES, POLICY_TABLE_RULES] {
        base_store
            .node_put(
                &Caller::store(),
                NodePutReq {
                    id: Some(pid.into()),
                    tags: vec!["kind:policy".into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    let rpc_store = connect_rpc(&base_store, admin_token, "agent:lead", false);
    let lead_principal_rpc = connect_rpc(&base_store, lead_token, "agent:lead", false);
    let alice_principal_rpc = connect_rpc(&base_store, alice_token, "human:alice", false);
    let remote = Arc::new(VetoingRemote {
        fail_err: Mutex::new(None),
        spawn_calls: AtomicUsize::new(0),
    });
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
    let bridge = ActorBridge::new(
        ActorBridgeConfig::new(support::wrap_test_store(rpc_store.clone()), spawn.handle())
            .with_store_host(support::test_swarm_store_host()),
    );
    let mut ctx = Context::new();
    spawn.register(&mut ctx).expect("register Spawn");
    bridge.register(&mut ctx).expect("register ActorBridge");

    let cfg = TaskDispatchConfig {
        enabled: true,
        max_concurrent_tasks: 4,
        max_consecutive_failures: 2,
        worker_target_scheme: "mock".into(),
        dev_workspace: None,
        dag_reconcile: DagReconcileConfig {
            enabled: true,
            interval_secs: 1,
            ..DagReconcileConfig::default()
        },
        ..TaskDispatchConfig::default()
    };
    let dispatcher = TaskDispatcher::new(rpc_store.clone(), spawn.handle(), cfg).unwrap();

    // Sweep 1: unblocks `t-store-unblock`, claims `t-store-claim`, `t-human-claim`,
    // `t-store-unblock`, and closes `t-store-approved` to `status:done`, all over RPC auth.
    let rep1 = dispatcher.run_once_at(10_000).await.unwrap();
    assert!(rep1.failed.is_empty(), "unexpected RPC dispatch failures: {:?}", rep1.failed);
    let sum1 = rep1.dag_reconcile.as_ref().expect("boot dag_reconcile ran");
    assert_eq!(sum1.trigger, DagReconcileReason::Boot);
    assert!(
        sum1.unblocked.contains(&"t-store-unblock".to_string()),
        "store-owned dependency leaf must unblock via dag_reconcile: {:?}",
        sum1.unblocked
    );
    let disp_ids: HashSet<&str> = rep1.dispatched.iter().map(|d| d.task_id.as_str()).collect();
    for expected in ["t-store-claim", "t-human-claim", "t-store-unblock"] {
        assert!(disp_ids.contains(expected), "missing dispatched task {expected}: {disp_ids:?}");
    }
    assert!(
        rep1.promoted.contains(&"t-store-approved".to_string()),
        "store-owned approved task must close to done: {:?}",
        rep1.promoted
    );

    let store_claimed = base_store.node_get("t-store-claim").unwrap().unwrap();
    assert_eq!(store_claimed.owner, STORE_PRINCIPAL);
    assert!(store_claimed.has_tag("status:in_progress"));
    let human_claimed = base_store.node_get("t-human-claim").unwrap().unwrap();
    assert_eq!(human_claimed.owner, "human:alice");
    assert!(human_claimed.has_tag("status:in_progress"));
    let store_unblocked = base_store.node_get("t-store-unblock").unwrap().unwrap();
    assert_eq!(store_unblocked.owner, STORE_PRINCIPAL);
    assert!(store_unblocked.has_tag("status:in_progress"));
    let store_done = base_store.node_get("t-store-approved").unwrap().unwrap();
    assert_eq!(store_done.owner, STORE_PRINCIPAL);
    assert!(store_done.has_tag("status:done"));

    // Hooked store stamps `node.put` event `actor = "agent:lead"` for all updated foreign nodes.
    let evs = base_store.events_since(0, Some(512)).unwrap();
    for tid in ["t-store-claim", "t-human-claim", "t-store-unblock", "t-store-approved"] {
        let last_put = evs
            .iter()
            .rev()
            .find(|ev| ev.kind == "node.put" && ev.target == tid)
            .unwrap_or_else(|| panic!("missing node.put event for {tid}"));
        assert_eq!(
            last_put.actor, "agent:lead",
            "hooked store must stamp agent:lead as node.put actor for {tid}"
        );
    }

    // Stop and resume the `store`-owned worker over RPC auth (exercises stop/resume call sites).
    let store_worker = rep1
        .dispatched
        .iter()
        .find(|d| d.task_id == "t-store-claim")
        .unwrap()
        .worker_id
        .clone();
    let stopped = dispatcher
        .stop_worker(&store_worker, "human:alice", Some("pause check"))
        .await
        .expect("stop store-owned worker over RPC auth");
    assert_eq!(stopped.task_id.as_deref(), Some("t-store-claim"));
    let after_stop = base_store.node_get("t-store-claim").unwrap().unwrap();
    assert_eq!(after_stop.owner, STORE_PRINCIPAL);
    assert!(after_stop.has_tag(TAG_PARKED));
    let resumed = dispatcher
        .resume_worker(&store_worker)
        .await
        .expect("resume store-owned worker over RPC auth");
    assert_eq!(resumed.task_id.as_deref(), Some("t-store-claim"));
    let after_resume = base_store.node_get("t-store-claim").unwrap().unwrap();
    assert_eq!(after_resume.owner, STORE_PRINCIPAL);
    assert!(!after_resume.has_tag(TAG_PARKED));

    // Edge case 1 (failure annotation + circuit_open): force spawn failure on a `store`-owned task
    // and prove both failure annotation and `parked` + `circuit_open` tags land on the task node.
    seed_task("t-store-fail", &Caller::store(), "todo", &[], json!({}));
    *remote.fail_err.lock().unwrap() = Some("forced spawn failure".into());
    let f1 = dispatcher.run_once_at(20_000).await.unwrap();
    assert!(
        f1.failed.iter().any(|id| id == "t-store-fail"),
        "expected failure on t-store-fail: {:?}",
        f1.failed
    );
    let after_f1 = base_store.node_get("t-store-fail").unwrap().unwrap();
    assert_eq!(after_f1.owner, STORE_PRINCIPAL);
    assert_eq!(after_f1.body["consecutive_failures"], json!(1));
    assert_eq!(
        after_f1.body["last_dispatch_error"].as_str(),
        Some("worker spawn failed: forced spawn failure")
    );

    let f2 = dispatcher.run_once_at(100_000).await.unwrap();
    assert!(
        f2.circuit_opened.contains(&"t-store-fail".to_string()),
        "expected circuit_open on t-store-fail: {:?}",
        f2.circuit_opened
    );
    let after_f2 = base_store.node_get("t-store-fail").unwrap().unwrap();
    assert_eq!(after_f2.owner, STORE_PRINCIPAL);
    assert!(after_f2.has_tag(TAG_PARKED), "parked tag must land on store-owned task: {:?}", after_f2.tags);
    assert!(
        after_f2.has_tag(TAG_CIRCUIT_OPEN),
        "circuit_open tag must land on store-owned task: {:?}",
        after_f2.tags
    );
    assert_eq!(after_f2.body["circuit_open"], json!(true));
    assert_eq!(after_f2.body["status"], json!("blocked"));
    *remote.fail_err.lock().unwrap() = None;

    // Edge case 2: `install_task_leases_policy_overlay` (as human admin over strict principal-bound
    // RPC auth, since `policy:*` is protected against agents), plus `acquire_task_lease_atomic` and
    // `reap_expired_task_leases` (as `agent:lead` over strict principal-bound RPC auth) on
    // `"store"`-owned nodes.
    let alice = Caller::raw("human:alice");
    install_task_leases_policy_overlay(&alice_principal_rpc, &alice)
        .expect("install_task_leases_policy_overlay on store-owned policy nodes over RPC auth");
    for pid in [POLICY_TAG_RULES, POLICY_TABLE_RULES] {
        let pnode = base_store.node_get(pid).unwrap().unwrap();
        assert_eq!(pnode.owner, STORE_PRINCIPAL, "policy node {pid} owner must remain store");
    }

    let lead = Caller::raw("agent:lead");
    seed_task("t-store-lease", &Caller::store(), "todo", &[], json!({}));
    let profile = RunnerExecutionProfile::shared("runner-rpc-1").unwrap();
    let lease = acquire_task_lease_atomic(
        &lead_principal_rpc,
        &lead,
        AcquireTaskLeaseReq {
            profile: &profile,
            receipt_verifier: None,
            is_remote_shared_store: false,
            task_id: "t-store-lease",
            worker_principal: "agent:worker-rpc-1",
            lease_ttl_ms: 5_000,
            now_ms: 40_000,
            extra_ops: Vec::new(),
        },
    )
    .expect("acquire_task_lease_atomic on store-owned task over RPC auth");
    assert_eq!(lease.task_id, "t-store-lease");
    let leased_node = base_store.node_get("t-store-lease").unwrap().unwrap();
    assert_eq!(leased_node.owner, STORE_PRINCIPAL);
    assert!(leased_node.has_tag("status:in_progress"));

    let reaped = reap_expired_task_leases(&lead_principal_rpc, &lead, 50_000)
        .expect("reap_expired_task_leases on store-owned task over RPC auth");
    assert_eq!(reaped, vec!["t-store-lease".to_string()]);
    let reaped_node = base_store.node_get("t-store-lease").unwrap().unwrap();
    assert_eq!(reaped_node.owner, STORE_PRINCIPAL);
    assert!(reaped_node.has_tag("status:todo"));

    // Edge case 4: MultiUser `StoreSessionAuth::authorize_commit_with_mode(..., true)` accepts the
    // `OMITTED_ACTOR` update for explicit `agent:lead` while still rejecting raw `owner: "store"`.
    let mu_srv = StoreServerAuth::with_secret(secret, Some("mu-owner-preserve".into()));
    let mu_sess =
        StoreSessionAuth::for_principal(mu_srv, "agent:lead").expect("multi-user session");
    let ok_ops = [CommitOp::PutNode {
        id: Some("t-store-lease".into()),
        tags: vec!["task".into(), "status:in_progress".into()],
        owner: OMITTED_ACTOR.into(),
        body: json!({ "status": "in_progress" }),
    }];
    let (auth_caller, _) = mu_sess
        .authorize_commit(Some("agent:lead"), &ok_ops, &[])
        .expect("multi-user auth must accept OMITTED_ACTOR update for agent:lead");
    assert_eq!(auth_caller.principal, "agent:lead");

    let bad_ops = [CommitOp::PutNode {
        id: Some("t-store-lease".into()),
        tags: vec!["task".into(), "status:in_progress".into()],
        owner: STORE_PRINCIPAL.into(),
        body: json!({ "status": "in_progress" }),
    }];
    let bad_err = mu_sess
        .authorize_commit(Some("agent:lead"), &bad_ops, &[])
        .expect_err("multi-user auth must still reject raw owner='store'");
    assert!(
        matches!(bad_err, CommitError::PermissionDenied(ref m) if m.contains("reserved principal 'store'")),
        "unexpected error for raw owner='store': {bad_err:?}"
    );

    // Also verify `scoped_store` with `StoreSessionAuth::for_principal` preserves `owner = "store"`
    // when committing an `OMITTED_ACTOR` CAS update.
    let scoped = mu_sess.scoped_store(base_store.clone());
    let cur = base_store.node_get("t-store-lease").unwrap().unwrap();
    scoped
        .commit_as(
            &lead,
            &[Precondition::NodeVersion { id: cur.id.clone(), expected: cur.version }],
            &[CommitOp::PutNode {
                id: Some(cur.id.clone()),
                tags: cur.tags.clone(),
                owner: OMITTED_ACTOR.into(),
                body: cur.body.clone(),
            }],
        )
        .expect("scoped_store OMITTED_ACTOR update must succeed");
    assert_eq!(base_store.node_get("t-store-lease").unwrap().unwrap().owner, STORE_PRINCIPAL);

    spawn.handle().shutdown_all().await;
}

fn put_message(store: &Store, author: &str, id: &str, body: Value) {
    store
        .node_put(
            &Caller::new(author),
            NodePutReq {
                id: Some(id.into()),
                tags: vec!["message".into()],
                body,
                expected_version: None,
            },
        )
        .unwrap();
}

fn move_task(store: &Store, caller: &str, id: &str, status: &str) {
    let n = store.node_get(id).unwrap().unwrap();
    let mut tags: Vec<String> =
        n.tags.iter().filter(|t| !t.starts_with("status:")).cloned().collect();
    tags.push(format!("status:{status}"));
    let mut body = n.body.clone();
    body["status"] = json!(status);
    store
        .node_put(
            &Caller::new(caller),
            NodePutReq { id: Some(id.into()), tags, body, expected_version: None },
        )
        .unwrap();
}

fn honest_loop_cfg(workspace: Option<SpawnWorkspace>) -> TaskDispatchConfig {
    let mut cfg = TaskDispatchConfig {
        enabled: true,
        worker_target_scheme: "mock".into(),
        dev_workspace: workspace,
        ..TaskDispatchConfig::default()
    };
    cfg.pools.insert(
        "reviewer".into(),
        impromptu_swarm::RolePoolConfig {
            binding: impromptu_swarm::PoolBinding::TaskReview,
            target_scheme: Some("mock".into()),
            ..Default::default()
        },
    );
    cfg
}

/// The worker and the reviewer both see what the person wrote, unedited and in full, and never
/// another agent's message passed off as the person's.
#[tokio::test]
async fn original_request_reaches_worker_and_reviewer_verbatim() {
    let root = TempDir::new().unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, remote, _ctx) = build_supervisor(store.clone(), &root, false);
    let ask = "the login thing  feels slow\n  on my phone, not the laptop";
    put_message(&store, "human:owner", "msg-root", json!({ "body": ask }));
    put_message(
        &store,
        "human:owner",
        "msg-yes",
        json!({ "body": "yes, do that", "thread_id": "msg-root", "parent_id": "msg-root" }),
    );
    put_message(
        &store,
        "agent:lead",
        "msg-agent",
        json!({ "body": "AGENT_TEXT", "author": "human:owner" }),
    );
    put_task(&store, "t-a", "todo", 1, &[], json!({ "origin_message_id": "msg-yes", "file_scopes": ["a/**"] }));
    put_task(&store, "t-b", "todo", 2, &[], json!({ "origin_message_id": "msg-agent", "file_scopes": ["b/**"] }));

    let dispatcher =
        TaskDispatcher::new(store.clone(), spawn.handle(), honest_loop_cfg(None)).unwrap();
    let rep = dispatcher.run_once().await.unwrap();
    assert!(!rep.dispatched.is_empty(), "{rep:?}");
    let prompt_for = |needle: &str| {
        remote
            .spawned
            .lock()
            .unwrap()
            .iter()
            .filter_map(|s| s.prompt.clone())
            .find(|p| p.contains(needle))
    };
    let worker = prompt_for("Execute Impromptu task `t-a`").expect("t-a worker");
    assert!(worker.contains(ask), "{worker}");
    assert!(worker.contains("yes, do that"), "{worker}");
    assert!(worker.find(ask) < worker.find("Execute t-a"), "the person's words come first");

    move_task(&store, "lead", "t-a", "in_review");
    dispatcher.run_once().await.unwrap();
    let review = prompt_for("for task `t-a`").expect("t-a reviewer");
    assert!(review.contains(ask) && review.contains("yes, do that"), "{review}");

    let other = prompt_for("Execute Impromptu task `t-b`").expect("t-b worker");
    assert!(!other.contains("AGENT_TEXT"), "an agent's message is not the person's: {other}");
}

fn write_body(store: &Store, caller: &str, id: &str, edit: impl FnOnce(&mut Value)) -> Result<(), String> {
    let n = store.node_get(id).unwrap().unwrap();
    let mut body = n.body.clone();
    edit(&mut body);
    store
        .node_put(
            &Caller::new(caller),
            NodePutReq { id: Some(id.into()), tags: n.tags, body, expected_version: None },
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn approve(store: &Store, who: &str, id: &str) {
    store
        .commit_as(
            &Caller::new(who),
            &[],
            &[CommitOp::PutEdge {
                actor: who.into(),
                src: who.into(),
                dst: Handle::Node(id.into()),
                kind: Some("approves".into()),
            }],
        )
        .unwrap();
}

fn status(store: &Store, id: &str) -> String {
    store.node_get(id).unwrap().unwrap().body["status"].as_str().unwrap().to_string()
}

/// The dispatched worker moves its task to review and exits.
async fn hand_off(store: &Store, spawn: &Spawn, id: &str) {
    let body = store.node_get(id).unwrap().unwrap().body;
    let worker = body["dispatched_worker"].as_str().unwrap().to_string();
    move_task(store, &worker, id, "in_review");
    let args = impromptu_swarm::AgentStopArgs { principal: worker, delete: None, reason: None };
    let _ = spawn.handle().tool_stop(args).await;
}

/// Sweeps until the system's run number `n` is on record, and returns it.
async fn sweep_until_run(d: &TaskDispatcher, store: &Store, id: &str, n: u64) -> Value {
    let node_id = format!("state:agent:lead:swarm.check_run.{id}");
    for _ in 0..200 {
        d.run_once().await.unwrap();
        if let Some(rec) = store.node_get(&node_id).unwrap().filter(|r| r.body["run"] == json!(n)) {
            return rec.body;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("no run {n} recorded for {id}");
}

/// A worker's word never finishes a task that declares checks. Only the system's own run does.
#[tokio::test]
async fn system_runs_checks_and_only_a_real_pass_finishes_the_task() {
    use impromptu_core::tool::ContextToolExt;

    let root = TempDir::new().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let store = open_memory_store_with_swarm();
    let (spawn, _bridge, remote, mut ctx) = build_supervisor(store.clone(), &root, false);
    impromptu_shell::Shell::default().register(&mut ctx);
    ctx.set_trusted("workspace_cwd", json!(work.to_string_lossy()));
    spawn.handle().sync_context(&ctx);

    let id = "t-real";
    let check = "grep -qx good answer.txt";
    put_task(&store, id, "todo", 1, &[], json!({ "checks": [check] }));
    let d = TaskDispatcher::new(store.clone(), spawn.handle(), honest_loop_cfg(None)).unwrap();
    d.run_once().await.unwrap();
    let worker = store.node_get(id).unwrap().unwrap().body["dispatched_worker"]
        .as_str()
        .unwrap()
        .to_string();
    let worker = format!("agent:{}", worker.trim_start_matches("agent:"));
    let reviews = || {
        let spawned = remote.spawned.lock().unwrap();
        spawned.iter().filter_map(|s| s.prompt.clone()).filter(|p| p.contains("Review round")).count()
    };
    let remote_prompts = || {
        let spawned = remote.spawned.lock().unwrap();
        spawned.iter().filter_map(|s| s.prompt.clone()).collect::<Vec<_>>()
    };
    assert!(remote_prompts()[0].contains(check) && !remote_prompts()[0].contains("<64-hex>"));

    // The worker can't loosen the checks, move them elsewhere, or write the record.
    for (key, value) in [("checks", json!(["true"])), ("checks", Value::Null), ("workspace_path", json!("/tmp"))] {
        let err = write_body(&store, &worker, id, |b| b[key] = value).unwrap_err();
        assert!(err.contains("cannot change"), "{err}");
    }
    let forged = store.node_put(
        &Caller::new(&worker),
        NodePutReq {
            id: Some(format!("state:agent:lead:swarm.check_run.{id}")),
            tags: vec!["state".into(), "check_run".into()],
            body: json!({ "task_id": id, "passed": true }),
            expected_version: None,
        },
    );
    assert!(forged.is_err());

    // A made-up receipt, and even a reviewer's approval, get it nowhere.
    write_body(&store, &worker, id, |b| {
        b["verified_receipt"] =
            json!({ "verified_receipt_sha": "0".repeat(64), "base_rev": 1, "passed": true });
    })
    .unwrap();
    hand_off(&store, &spawn, id).await;
    approve(&store, "agent:early", id);
    assert_eq!(status(&store, id), "in_review");
    let n = store.node_get(id).unwrap().unwrap();
    for st in ["approved", "done"] {
        let mut body = n.body.clone();
        body["status"] = json!(st);
        let tags = vec!["task".into(), format!("status:{st}")];
        let err = store
            .node_put(
                &Caller::new("lead"),
                NodePutReq { id: Some(id.into()), tags, body, expected_version: None },
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("has not run its checks"), "{err}");
    }

    // The file is missing, so the real check fails and the worker hears why.
    let run = sweep_until_run(&d, &store, id, 1).await;
    assert_eq!(run["passed"], json!(false));
    assert_eq!(run["checks"][0]["outcome"], json!("failed"));
    assert_eq!(reviews(), 0, "no reviewer before the checks pass");
    d.run_once().await.unwrap();
    assert_eq!(status(&store, id), "in_progress");
    let retry = remote_prompts().pop().unwrap();
    assert!(retry.contains("did not pass") && retry.contains(check), "{retry}");

    // Done properly, it passes, reaches a reviewer with the evidence, and can be approved.
    std::fs::write(work.join("answer.txt"), "good\n").unwrap();
    hand_off(&store, &spawn, id).await;
    let run = sweep_until_run(&d, &store, id, 2).await;
    assert_eq!((&run["passed"], &run["checks"][0]["exit_code"]), (&json!(true), &json!(0)));
    assert_eq!(run["previous"][0]["passed"], json!(false));
    d.run_once().await.unwrap();
    let review = remote_prompts().into_iter().find(|p| p.contains("Review round")).expect("review");
    assert!(review.contains("System-run checks (run 2") && review.contains("passed (exit 0)"));

    // Files edited after the pass: the approval does not carry over and the checks run again.
    std::fs::write(work.join("answer.txt"), "bad\n").unwrap();
    approve(&store, "agent:rev", id);
    assert_eq!(status(&store, id), "approved");
    d.run_once().await.unwrap();
    assert_ne!(status(&store, id), "done");
    let run = sweep_until_run(&d, &store, id, 3).await;
    assert_eq!(run["passed"], json!(false));

    std::fs::write(work.join("answer.txt"), "good\n").unwrap();
    d.run_once().await.unwrap();
    hand_off(&store, &spawn, id).await;
    assert_eq!(sweep_until_run(&d, &store, id, 4).await["passed"], json!(true));
    assert_eq!(status(&store, id), "in_review", "the earlier approval was for other files");
    approve(&store, "agent:rev", id);
    d.run_once().await.unwrap();
    assert_eq!(status(&store, id), "done");
}
