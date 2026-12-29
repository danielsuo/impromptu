mod support;
#[allow(unused_imports)]
use support::register_swarm_schemas_on_store;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
use impromptu_core::state::{AfterCommitContext, AfterCommitRegistry};
use impromptu_store::{register_agent_command_graph_schema, StoreCommandLeaseBackend};
use impromptu_store::{
    in_memory_store, Caller, CommitOp, EdgeKind, EdgeSchema, EventFilter, EventQuery, Handle,
    NodeKind, NodeSchema, ProtectedWrites, Store, StoreEvent,
};
use impromptu_swarm::path_locks::{
    register_path_locks_after_commit_with_ttl, EVENT_TRACE_LOCK_EXPIRED,
    EVENT_TRACE_LOCK_RELEASED, HANDLER_SWARM_PATH_LOCKS, TAG_LOCK_EXPIRED, TAG_LOCK_RELEASED,
};
use serde_json::json;
use std::sync::Arc;

const SWEEPER: &str = "agent:sweeper";
const WORKER_1: &str = "agent:worker-1";
const WORKER_2: &str = "agent:worker-2";

fn setup_store() -> Store {
    let store = in_memory_store();
    store
        .install_hook_plugin(&ProtectedWrites::default())
        .expect("install ProtectedWrites");
    store
        .register_graph_schemas(register_agent_command_graph_schema)
        .expect("register agent schemas");
    register_swarm_schemas_on_store(&store).expect("register swarm schemas");
    for extra in ["task", "working_on"] {
        if extra == "task" && store.graph_schema_registry().node_schema(extra).is_none() {
            store
                .register_node_schema(NodeSchema::new(NodeKind::new(extra).unwrap()))
                .expect("register task schema");
        } else if extra == "working_on"
            && store.graph_schema_registry().edge_schema(extra).is_none()
        {
            store
                .register_edge_schema(EdgeSchema::any(EdgeKind::new(extra).unwrap()))
                .expect("register working_on edge schema");
        }
    }
    store
        .set_enforce_registered_schemas(true)
        .expect("enable strict schemas");
    store
}

fn make_ctx(store: &Store, principal: &str, now_ms: i64) -> AfterCommitContext {
    let backend = Arc::new(StoreCommandLeaseBackend::new(store.clone(), principal));
    AfterCommitContext {
        store_id: "primary".into(),
        backend,
        agent_principal: principal.to_string(),
        boot_id: "boot-sweeper-1".into(),
        now_ms,
    }
}

fn latest_event_for(store: &Store, target: &str, kind: &str) -> StoreEvent {
    let events = store
        .events_query(EventQuery {
            since_seq: 0,
            any_of: vec![EventFilter {
                targets: vec![target.to_string()],
                kinds: vec![kind.to_string()],
                ..Default::default()
            }],
            limit: Some(100),
            ..Default::default()
        })
        .expect("query events");
    events.into_iter().last().expect("expected matching event")
}

fn is_lock_active(store: &Store, lock_id: &str, now_ms: i64) -> bool {
    let Some(node) = store.node_get(lock_id).expect("node_get") else {
        return false;
    };
    if node.deleted
        || node.has_tag(TAG_LOCK_RELEASED)
        || node.has_tag(TAG_LOCK_EXPIRED)
    {
        return false;
    }
    match node.body.get("expires_at_ms").and_then(|v| v.as_i64()) {
        Some(exp) if exp > 0 => exp > now_ms,
        _ => true,
    }
}

#[tokio::test]
async fn path_locks_after_commit_releases_on_task_done_actor_offline_and_ttl_tick() {
    let store = setup_store();
    let reg = AfterCommitRegistry::new();
    register_path_locks_after_commit_with_ttl(&reg, 5_000).expect("register sweeper");
    assert_eq!(reg.handler_names(), vec![HANDLER_SWARM_PATH_LOCKS]);

    let t0 = store.now_ms().max(1_800_000_000_000);

    // Seed actors, tasks, working_on edge, and lock nodes + claims edges.
    store
        .commit_as(
            &Caller::new(WORKER_1),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(WORKER_1.into()),
                    tags: vec!["actor".into(), "agent".into()],
                    owner: WORKER_1.into(),
                    body: json!({ "name": "worker-1" }),
                },
                CommitOp::PutNode {
                    id: Some("task-explicit".into()),
                    tags: vec!["task".into(), "status:in_progress".into()],
                    owner: WORKER_1.into(),
                    body: json!({ "title": "Explicit task", "status": "in_progress" }),
                },
                CommitOp::PutNode {
                    id: Some("task-implicit".into()),
                    tags: vec!["task".into(), "status:in_progress".into()],
                    owner: WORKER_1.into(),
                    body: json!({ "title": "Implicit task", "status": "in_progress" }),
                },
                CommitOp::PutNode {
                    id: Some("task-keep".into()),
                    tags: vec!["task".into(), "status:in_progress".into()],
                    owner: WORKER_1.into(),
                    body: json!({ "title": "Keep active", "status": "in_progress" }),
                },
                CommitOp::PutEdge {
                    src: WORKER_1.into(),
                    dst: Handle::Node("task-implicit".into()),
                    kind: Some("working_on".into()),
                    actor: WORKER_1.into(),
                },
                CommitOp::PutNode {
                    id: Some("lock:explicit-task".into()),
                    tags: vec!["lock".into()],
                    owner: WORKER_1.into(),
                    body: json!({
                        "paths": ["packages/flywheel/**"],
                        "mode": "exclusive",
                        "task_id": "task-explicit",
                        "expires_at_ms": t0 + 60_000,
                    }),
                },
                CommitOp::PutEdge {
                    src: WORKER_1.into(),
                    dst: Handle::Node("lock:explicit-task".into()),
                    kind: Some("claims".into()),
                    actor: WORKER_1.into(),
                },
                CommitOp::PutNode {
                    id: Some("lock:implicit-worker".into()),
                    tags: vec!["lock".into()],
                    owner: WORKER_1.into(),
                    body: json!({
                        "paths": ["packages/swarm/src/path_locks.rs"],
                        "mode": "exclusive",
                        "expires_at_ms": t0 + 60_000,
                    }),
                },
                CommitOp::PutEdge {
                    src: WORKER_1.into(),
                    dst: Handle::Node("lock:implicit-worker".into()),
                    kind: Some("claims".into()),
                    actor: WORKER_1.into(),
                },
                CommitOp::PutNode {
                    id: Some("lock:short-ttl".into()),
                    tags: vec!["lock".into()],
                    owner: WORKER_1.into(),
                    body: json!({
                        "paths": ["Cargo.toml"],
                        "mode": "exclusive",
                        "task_id": "task-keep",
                        "claimed_at_ms": t0,
                        "ttl_ms": 2_000,
                        "expires_at_ms": t0 + 2_000,
                    }),
                },
                CommitOp::PutEdge {
                    src: WORKER_1.into(),
                    dst: Handle::Node("lock:short-ttl".into()),
                    kind: Some("claims".into()),
                    actor: WORKER_1.into(),
                },
            ],
        )
        .expect("seed worker-1 state");

    store
        .commit_as(
            &Caller::new(WORKER_2),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(WORKER_2.into()),
                    tags: vec!["actor".into(), "agent".into()],
                    owner: WORKER_2.into(),
                    body: json!({ "name": "worker-2" }),
                },
                CommitOp::PutNode {
                    id: Some("lock:worker2-live".into()),
                    tags: vec!["lock".into()],
                    owner: WORKER_2.into(),
                    body: json!({
                        "paths": ["core/**"],
                        "mode": "exclusive",
                        "task_id": "task-keep",
                        "expires_at_ms": t0 + 60_000,
                    }),
                },
                CommitOp::PutEdge {
                    src: WORKER_2.into(),
                    dst: Handle::Node("lock:worker2-live".into()),
                    kind: Some("claims".into()),
                    actor: WORKER_2.into(),
                },
            ],
        )
        .expect("seed worker-2 state");

    // 1. Transition `task-explicit` to `status:done` and dispatch SSE event to `agent:sweeper`.
    store
        .commit_as(
            &Caller::new(WORKER_1),
            &[],
            &[
                CommitOp::RemoveTags {
                    id: "task-explicit".into(),
                    tags: vec!["status:in_progress".into()],
                    actor: WORKER_1.into(),
                },
                CommitOp::AddTags {
                    id: "task-explicit".into(),
                    tags: vec!["status:done".into()],
                    actor: WORKER_1.into(),
                },
            ],
        )
        .expect("mark task-explicit done");
    let ev_done_explicit = latest_event_for(&store, "task-explicit", "node.tags_added");
    let results = reg
        .dispatch_event(&make_ctx(&store, SWEEPER, t0 + 100), &ev_done_explicit)
        .await;
    assert_eq!(results.len(), 1);
    assert!(results[0].1.is_ok(), "unexpected error: {:?}", results[0].1);
    assert!(!is_lock_active(&store, "lock:explicit-task", t0 + 100));
    assert!(is_lock_active(&store, "lock:implicit-worker", t0 + 100));
    assert!(is_lock_active(&store, "lock:short-ttl", t0 + 100));
    assert!(is_lock_active(&store, "lock:worker2-live", t0 + 100));
    let trace_rel = latest_event_for(&store, "lock:explicit-task", EVENT_TRACE_LOCK_RELEASED);
    assert_eq!(trace_rel.payload["reason"], json!("task_done"));

    // 2. Transition `task-implicit` to `status:done` -> releases `lock:implicit-worker` via `working_on`!
    store
        .commit_as(
            &Caller::new(WORKER_1),
            &[],
            &[
                CommitOp::RemoveTags {
                    id: "task-implicit".into(),
                    tags: vec!["status:in_progress".into()],
                    actor: WORKER_1.into(),
                },
                CommitOp::AddTags {
                    id: "task-implicit".into(),
                    tags: vec!["status:done".into()],
                    actor: WORKER_1.into(),
                },
            ],
        )
        .expect("mark task-implicit done");
    let ev_done_implicit = latest_event_for(&store, "task-implicit", "node.tags_added");
    let results = reg
        .dispatch_event(&make_ctx(&store, SWEEPER, t0 + 200), &ev_done_implicit)
        .await;
    assert!(results[0].1.is_ok(), "unexpected error: {:?}", results[0].1);
    assert!(!is_lock_active(&store, "lock:implicit-worker", t0 + 200));
    assert!(is_lock_active(&store, "lock:short-ttl", t0 + 200));
    assert!(is_lock_active(&store, "lock:worker2-live", t0 + 200));

    // 3. Before TTL (`t0 + 1_999`), `on_tick` does NOT expire `lock:short-ttl`.
    let tick_early = reg.dispatch_tick(&make_ctx(&store, SWEEPER, t0 + 1_999)).await;
    assert!(tick_early[0].1.is_ok());
    assert!(is_lock_active(&store, "lock:short-ttl", t0 + 1_999));

    // 4. At TTL (`t0 + 2_000`), `on_tick` expires `lock:short-ttl` and emits `trace.lock_expired`,
    //    while keeping `lock:worker2-live` active.
    let tick_due = reg.dispatch_tick(&make_ctx(&store, SWEEPER, t0 + 2_000)).await;
    assert!(tick_due[0].1.is_ok(), "tick error: {:?}", tick_due[0].1);
    assert!(!is_lock_active(&store, "lock:short-ttl", t0 + 2_000));
    assert!(is_lock_active(&store, "lock:worker2-live", t0 + 2_000));
    let trace_exp = latest_event_for(&store, "lock:short-ttl", EVENT_TRACE_LOCK_EXPIRED);
    assert_eq!(trace_exp.payload["reason"], json!("ttl_expired"));

    // Idempotent second tick does not error or emit duplicate events.
    let exp_count_before = store
        .events_query(EventQuery {
            since_seq: 0,
            any_of: vec![EventFilter {
                targets: vec!["lock:short-ttl".into()],
                kinds: vec![EVENT_TRACE_LOCK_EXPIRED.into()],
                ..Default::default()
            }],
            limit: Some(50),
            ..Default::default()
        })
        .unwrap()
        .len();
    let tick_repeat = reg.dispatch_tick(&make_ctx(&store, SWEEPER, t0 + 2_500)).await;
    assert!(tick_repeat[0].1.is_ok());
    let exp_count_after = store
        .events_query(EventQuery {
            since_seq: 0,
            any_of: vec![EventFilter {
                targets: vec!["lock:short-ttl".into()],
                kinds: vec![EVENT_TRACE_LOCK_EXPIRED.into()],
                ..Default::default()
            }],
            limit: Some(50),
            ..Default::default()
        })
        .unwrap()
        .len();
    assert_eq!(exp_count_before, exp_count_after);

    // 5. Actor `agent:worker-2` goes `offline` -> releases `lock:worker2-live`!
    store
        .commit_as(
            &Caller::new(WORKER_2),
            &[],
            &[CommitOp::AddTags {
                id: WORKER_2.into(),
                tags: vec!["offline".into()],
                actor: WORKER_2.into(),
            }],
        )
        .expect("mark worker-2 offline");
    let ev_offline = latest_event_for(&store, WORKER_2, "node.tags_added");
    let results = reg
        .dispatch_event(&make_ctx(&store, SWEEPER, t0 + 3_000), &ev_offline)
        .await;
    assert!(results[0].1.is_ok(), "offline error: {:?}", results[0].1);
    assert!(!is_lock_active(&store, "lock:worker2-live", t0 + 3_000));
    let trace_off = latest_event_for(&store, "lock:worker2-live", EVENT_TRACE_LOCK_RELEASED);
    assert_eq!(trace_off.payload["reason"], json!("holder_offline"));
}

#[tokio::test]
async fn path_locks_after_commit_deletes_self_owned_locks_and_handles_deleted_actor() {
    let store = setup_store();
    let reg = AfterCommitRegistry::new();
    register_path_locks_after_commit_with_ttl(&reg, 5_000).expect("register sweeper");
    let t0 = store.now_ms().max(1_800_000_000_000);

    // Lock owned by WORKER_1 itself (`ctx.agent_principal == WORKER_1`), deleted directly on actor deletion!
    store
        .commit_as(
            &Caller::new(WORKER_1),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some(WORKER_1.into()),
                    tags: vec!["actor".into(), "agent".into()],
                    owner: WORKER_1.into(),
                    body: json!({ "name": "worker-1" }),
                },
                CommitOp::PutNode {
                    id: Some("lock:self-owned".into()),
                    tags: vec!["lock".into()],
                    owner: WORKER_1.into(),
                    body: json!({
                        "paths": ["core/src/lib.rs"],
                        "mode": "exclusive",
                        "expires_at_ms": t0 + 60_000,
                    }),
                },
                CommitOp::PutEdge {
                    src: WORKER_1.into(),
                    dst: Handle::Node("lock:self-owned".into()),
                    kind: Some("claims".into()),
                    actor: WORKER_1.into(),
                },
            ],
        )
        .expect("seed self-owned lock");

    store
        .commit_as(
            &Caller::new(WORKER_1),
            &[],
            &[CommitOp::DeleteNode {
                id: WORKER_1.into(),
                actor: WORKER_1.into(),
            }],
        )
        .expect("delete worker-1");
    let ev_del = latest_event_for(&store, WORKER_1, "node.deleted");
    let results = reg
        .dispatch_event(&make_ctx(&store, WORKER_1, t0 + 500), &ev_del)
        .await;
    assert!(results[0].1.is_ok(), "delete error: {:?}", results[0].1);
    assert!(store.node_get("lock:self-owned").unwrap().is_none());
    let trace_del = latest_event_for(&store, "lock:self-owned", EVENT_TRACE_LOCK_RELEASED);
    assert_eq!(trace_del.payload["reason"], json!("holder_deleted"));
}
