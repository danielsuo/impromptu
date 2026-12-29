//! Integration tests for `packages/swarm`'s idempotent `store_migrate` graph audit & legacy
//! edge/node cleanup migration, coordinated with `packages/tasks::TaskMigrator` against live
//! `Swarm` (`store.commit.before` + `WakeRouter` + `ReviewGate` + `AttentionCap`) and `TaskDag`
//! hooks.

mod support;
#[allow(unused_imports)]
use support::configure_swarm_store;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
use impromptu_core::{Context, Event, Input};
use impromptu_store::{
    in_memory_store, Caller, CommitOp, Handle, NodePutReq, Store, StoreRouter,
};
use impromptu_swarm::{
    actor_upsert, is_migration_client_op_id, migrate_store_graph,
    migrate_store_graph_with_registry, query_conversation, register_swarm_domain_tools,
    ActorUpsertReq, AttentionCap, ConversationQuery, StoreMigrateReq, StoreMigrateResp, Swarm,
    WakeRouter, EDGE_KIND_ABOUT, EDGE_KIND_APPROVES, EDGE_KIND_DEPENDS_ON, EDGE_KIND_REPLIES_TO,
    EVENT_WAKE_DELIVER, EVENT_WAKE_DISPATCH,
};
use impromptu_tasks::{
    register_tasks_graph_schemas, TaskDag, TaskMigrateReq, TaskMigrator, EDGE_KIND_SUBTASK_OF,
};
use serde_json::{json, Value};

fn put(store: &Store, caller: &Caller, id: &str, tags: &[&str], body: Value) {
    store
        .node_put(
            caller,
            NodePutReq {
                id: Some(id.to_string()),
                tags: tags.iter().map(|s| (*s).to_string()).collect(),
                body,
                expected_version: None,
            },
        )
        .unwrap_or_else(|e| panic!("put {id}: {e}"));
}

fn put_empty_edge(store: &Store, caller: &Caller, src: &str, dst: Handle) {
    store
        .commit_as(
            caller,
            &[],
            &[CommitOp::PutEdge {
                actor: caller.principal.clone(),
                src: src.to_string(),
                dst,
                kind: None,
            }],
        )
        .unwrap_or_else(|e| panic!("put empty edge {src}: {e}"));
}

fn put_edge(store: &Store, caller: &Caller, src: &str, dst: Handle, kind: &str) {
    store
        .edge_put_kind(caller, src, &dst, kind)
        .unwrap_or_else(|e| panic!("put edge {src} --{kind}--> {dst}: {e}"));
}

fn install_live_hooks(store: &Store) {
    configure_swarm_store(store);
    store.install_hook_plugin(&TaskDag::default()).unwrap();
    let mut wake_router = WakeRouter::default();
    wake_router.enabled = true;
    let swarm = Swarm {
        wake_router,
        attention_cap: AttentionCap {
            enabled: true,
            window_ms: 0,
            deliver_leading_edge: true,
        },
        ..Swarm::default()
    };
    store.install_hook_plugin(&swarm).unwrap();
}

fn has_edge(store: &Store, src: &str, dst: &str, kind: &str) -> bool {
    !store
        .edge_list_kind(Some(src), Some(dst), Some(kind))
        .unwrap()
        .is_empty()
}

fn full_audit_registry(store: &Store) -> impromptu_store::GraphSchemaRegistry {
    let mut reg = store.graph_schema_registry();
    register_tasks_graph_schemas(&mut reg).unwrap();
    reg
}

#[test]
fn store_migrate_and_task_migrate_converge_all_live_anomaly_classes_without_wakes() {
    let store = in_memory_store();
    let human = Caller::new("human:owner");
    let lead = Caller::new("agent:lead");
    let worker = Caller::new("agent:worker1");
    let reviewer = Caller::new("agent:reviewer-ephem");
    let sys = Caller::store();

    // Register live actors so WakeRouter would fire if any migration write leaked a wake.
    actor_upsert(
        &store,
        &human,
        ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["agent:lead".into(), "role:lead".into()],
            tags: vec!["role:lead".into()],
            ..Default::default()
        },
    )
    .unwrap();
    actor_upsert(
        &store,
        &human,
        ActorUpsertReq {
            id: Some("worker1".into()),
            handles: vec!["agent:worker1".into(), "role:worker".into()],
            tags: vec!["role:worker".into()],
            ..Default::default()
        },
    )
    .unwrap();
    actor_upsert(
        &store,
        &human,
        ActorUpsertReq {
            id: Some("reviewer-ephem".into()),
            handles: vec!["agent:reviewer-ephem".into(), "role:reviewer".into()],
            tags: vec!["role:reviewer".into()],
            ..Default::default()
        },
    )
    .unwrap();
    put(
        &store,
        &human,
        "human:owner",
        &["actor", "human", "role:owner"],
        json!({ "id": "owner" }),
    );

    // --- Seed pre-migration legacy rows BEFORE installing Swarm/TaskDag hooks ---

    // Root thread message + feedback message root.
    put(
        &store,
        &human,
        "msg-root",
        &["message", "channel:main"],
        json!({ "body": "Root question @lead", "channel": "main", "created_at": 1_000 }),
    );
    put(
        &store,
        &human,
        "msg-fb",
        &["message", "feedback", "channel:main"],
        json!({ "text": "Feedback root", "channel": "main", "created_at": 1_100 }),
    );

    // Tasks & legacy goals (including @lead mention to prove zero wake storms).
    put(
        &store,
        &lead,
        "fw-t-1",
        &["message", "channel:imp::flywheel"],
        json!({ "body": "[task] task-1", "channel": "imp::flywheel", "created_at": 1_200 }),
    );
    put(
        &store,
        &lead,
        "task-1",
        &["task", "status:done", "parked", "circuit-open"],
        json!({
            "title": "Done task @lead",
            "status": "done",
            "submitted_cl": 1001,
            "thread_id": "fw-t-1",
            "activity_thread_id": "fw-t-1",
        }),
    );
    put(
        &store,
        &lead,
        "task-2",
        &["task", "status:done", "superseded", "parked", "circuit-open"],
        json!({ "title": "Superseded done", "status": "done" }),
    );
    put(
        &store,
        &lead,
        "task-3",
        &["task", "status:done", "review"],
        json!({ "title": "Done with colliding topic tag", "status": "done", "submitted_cl": 1003 }),
    );
    put(
        &store,
        &lead,
        "task-4",
        &["task", "status:approved"],
        json!({
            "title": "Approved task with reaped reviewer",
            "status": "approved",
            "pending_cl": "2001",
            "pending_change": "2002",
        }),
    );
    put(
        &store,
        &lead,
        "task-5",
        &["task", "status:blocked", "parked"],
        json!({ "title": "Active blocked stays parked", "status": "blocked" }),
    );
    put(
        &store,
        &lead,
        "task-6",
        &["task", "status:todo"],
        json!({ "title": "Blocked by task-5 via legacy blocks", "status": "todo" }),
    );
    put(
        &store,
        &lead,
        "task-7",
        &["task", "status:archived", "parked", "circuit-open"],
        json!({ "title": "Archived task", "status": "archived" }),
    );
    // Legacy store-owned shipped multi-child auto-wrapper + 1-child auto-wrapper + 0-child orphan wrapper.
    put(
        &store,
        &sys,
        "goal-auto-task-1",
        &["goal", "status:shipped"],
        json!({ "title": "Shipped parent", "status": "shipped", "origin_task_id": "task-1" }),
    );
    put_edge(&store, &lead, "task-1", Handle::Node("goal-auto-task-1".into()), "step_of");
    put_edge(&store, &lead, "task-3", Handle::Node("goal-auto-task-1".into()), "step_of");
    put(
        &store,
        &sys,
        "goal-auto-task-4",
        &["goal", "status:active"],
        json!({ "title": "Single wrapper", "status": "active", "origin_task_id": "task-4" }),
    );
    put_edge(&store, &lead, "task-4", Handle::Node("goal-auto-task-4".into()), "step_of");
    put(
        &store,
        &sys,
        "goal-auto-empty",
        &["goal", "status:shipped"],
        json!({ "title": "Orphan wrapper", "status": "shipped" }),
    );
    // Legacy blocks edge: task-5 --blocks--> task-6 => task-6 --depends_on--> task-5.
    put_edge(&store, &lead, "task-5", Handle::Node("task-6".into()), "blocks");

    // Empty-kind message edges covering every disambiguation class:
    // 1. thread_id -> message (replies_to) + node_id -> task (about) + role/agent/human handles (about)
    put(
        &store,
        &lead,
        "msg-r1",
        &["message", "channel:main"],
        json!({
            "body": "Reply 1",
            "channel": "main",
            "thread_id": "msg-root",
            "node_id": "task-1",
            "to": ["role:lead", "agent:lead", "human:owner"],
            "created_at": 2_000,
        }),
    );
    put_empty_edge(&store, &lead, "msg-r1", Handle::Node("msg-root".into()));
    put_empty_edge(&store, &lead, "msg-r1", Handle::Node("task-1".into()));
    put_empty_edge(&store, &lead, "msg-r1", Handle::Role("lead".into()));
    put_empty_edge(&store, &lead, "msg-r1", Handle::Agent("lead".into()));
    put_empty_edge(&store, &lead, "msg-r1", Handle::Human("owner".into()));

    // 2. thread_id == node_id -> feedback+message (replies_to)
    put(
        &store,
        &lead,
        "msg-r2",
        &["message", "channel:main"],
        json!({
            "body": "Reply to feedback",
            "channel": "main",
            "thread_id": "msg-fb",
            "node_id": "msg-fb",
            "created_at": 2_100,
        }),
    );
    put_empty_edge(&store, &lead, "msg-r2", Handle::Node("msg-fb".into()));

    // 3. node_id -> message (no thread_id match) -> about
    put(
        &store,
        &lead,
        "msg-subj",
        &["message", "channel:main"],
        json!({
            "body": "Subject note",
            "channel": "main",
            "thread_id": "msg-root",
            "node_id": "msg-r1",
            "created_at": 2_200,
        }),
    );
    put_empty_edge(&store, &lead, "msg-subj", Handle::Node("msg-r1".into()));

    // 4. Edge-only legacy reply (no body refs) -> replies_to
    put(
        &store,
        &lead,
        "msg-edge-only",
        &["message", "channel:main"],
        json!({ "body": "Edge-only reply", "channel": "main", "created_at": 2_300 }),
    );
    put_empty_edge(&store, &lead, "msg-edge-only", Handle::Node("msg-root".into()));

    // 5. Retired reply_to + reply + parent + colliding pairs (reply_to + replies_to, "" + reply_to, "" + about)
    put(
        &store,
        &lead,
        "msg-legacy-rt",
        &["message", "channel:main"],
        json!({ "body": "Legacy rt", "channel": "main", "thread_id": "msg-root", "created_at": 2_400 }),
    );
    put_edge(&store, &lead, "msg-legacy-rt", Handle::Node("msg-root".into()), "reply_to");

    put(
        &store,
        &lead,
        "msg-collide-1",
        &["message", "channel:main"],
        json!({
            "body": "Collide canonical",
            "channel": "main",
            "thread_id": "msg-root",
            "node_id": "task-1",
            "created_at": 2_500,
        }),
    );
    put_edge(&store, &lead, "msg-collide-1", Handle::Node("msg-root".into()), "replies_to");
    put_edge(&store, &lead, "msg-collide-1", Handle::Node("msg-root".into()), "reply_to");
    put_edge(&store, &lead, "msg-collide-1", Handle::Node("task-1".into()), "about");
    put_empty_edge(&store, &lead, "msg-collide-1", Handle::Node("task-1".into()));

    put(
        &store,
        &lead,
        "msg-collide-2",
        &["message", "channel:main"],
        json!({ "body": "Collide double legacy", "channel": "main", "thread_id": "msg-root", "created_at": 2_600 }),
    );
    put_empty_edge(&store, &lead, "msg-collide-2", Handle::Node("msg-root".into()));
    put_edge(&store, &lead, "msg-collide-2", Handle::Node("msg-root".into()), "reply_to");

    put(
        &store,
        &lead,
        "msg-alias",
        &["message", "channel:main"],
        json!({ "body": "Alias parent", "channel": "main", "thread_id": "msg-root", "created_at": 2_700 }),
    );
    put_edge(&store, &lead, "msg-alias", Handle::Node("msg-root".into()), "parent");
    put_edge(&store, &lead, "msg-alias", Handle::Node("msg-fb".into()), "reply");

    // 6. Lossless integer-valued float created_at on message + orphan attention:* tag.
    put(
        &store,
        &lead,
        "msg-float",
        &["message", "channel:main", "attention:triage"],
        json!({
            "body": "Float ts @lead",
            "channel": "main",
            "thread_id": "msg-root",
            "created_at": 1_797_988_641_501.0,
        }),
    );

    // 7. Reaped-actor edges:
    //    - approves -> live task-4 (MUST BE PRESERVED for ReviewGate quorum!)
    //    - approves -> deleted task-dead (MUST BE PRUNED)
    //    - working_on -> live task-4 from deleted worker1 (MUST BE PRUNED)
    //    - subscribes -> live msg-root from deleted worker1 (MUST BE PRUNED)
    put(&store, &lead, "task-dead", &["task", "status:todo"], json!({ "title": "Dead", "status": "todo" }));
    put(&store, &lead, "msg-dead", &["message"], json!({ "body": "Dead msg", "created_at": 900 }));
    put_edge(&store, &reviewer, "agent:reviewer-ephem", Handle::Node("task-4".into()), "approves");
    put_edge(&store, &reviewer, "agent:reviewer-ephem", Handle::Node("task-dead".into()), "approves");
    put_edge(&store, &worker, "agent:worker1", Handle::Node("task-4".into()), "working_on");
    put_edge(&store, &worker, "agent:worker1", Handle::Node("msg-root".into()), "subscribes");
    // Non-actor orphan src & dst edges (both soft-deleted and never-existed).
    put_edge(&store, &lead, "task-dead", Handle::Node("msg-fb".into()), "addresses");
    put_edge(&store, &lead, "msg-fb", Handle::Node("task-dead".into()), "promotes");
    put_empty_edge(&store, &lead, "msg-dead", Handle::Node("msg-root".into()));
    put_empty_edge(&store, &lead, "msg-r1", Handle::Node("task-dead".into()));
    put_edge(&store, &lead, "ghost-src", Handle::Node("msg-root".into()), "about");
    put_edge(&store, &lead, "msg-r1", Handle::Node("ghost-dst".into()), "about");
    // Soft-delete dead nodes and ephemeral actors.
    store.node_delete(&human, "task-dead", None).unwrap();
    store.node_delete(&human, "msg-dead", None).unwrap();
    store.node_delete(&human, "agent:worker1", None).unwrap();
    store.node_delete(&human, "agent:reviewer-ephem", None).unwrap();

    // 8. Active first-party non-swarm edges (mentions, flywheel_binding) stay untouched & valid.
    put(&store, &sys, "flywheel_binding:1", &["flywheel_binding"], json!({ "id": "1" }));
    put_edge(&store, &lead, "flywheel_binding:1", Handle::Node("task-4".into()), "flywheel_binding");
    put_edge(&store, &lead, "msg-r1", Handle::Agent("lead".into()), "mentions");

    // 9. Multi-status & status mismatch on a task (seeded pre-hook).
    put(
        &store,
        &lead,
        "task-8",
        &["task", "status:todo"],
        json!({ "title": "Status drift", "status": "in_progress" }),
    );

    // Install live Swarm + TaskDag hooks and snapshot thread conversation before migration.
    install_live_hooks(&store);
    let conv_before = query_conversation(
        &store,
        ConversationQuery {
            thread_id: Some("msg-root".into()),
            limit: Some(100),
            ..Default::default()
        },
    )
    .unwrap();
    let msg_r1_before = store.node_get("msg-r1").unwrap().unwrap();
    let reg = full_audit_registry(&store);

    // --- 1. Default dry_run (None => true) mutates zero rows and emits zero events ---
    let head_0 = store.head_seq().unwrap();
    let (dry, dry_ts) =
        migrate_store_graph_with_registry(&store, &human, StoreMigrateReq::default(), &reg)
            .unwrap();
    assert!(dry.dry_run);
    assert!(!dry.already_converged);
    assert_eq!(dry.writes, 0);
    assert!(dry.planned_ops > 0);
    assert!(dry_ts.is_empty());
    assert_eq!(store.head_seq().unwrap(), head_0);
    assert_eq!(dry.before, dry.after);
    assert_eq!(dry.before.preserved_retired_actor_verdict_edges, 1);
    assert_eq!(dry.before.orphan_edges_total, 9);
    assert_eq!(dry.before.node_anomalies.stale_terminal_parked, 3);
    assert_eq!(dry.before.node_anomalies.stale_terminal_circuit_open, 3);
    assert_eq!(dry.before.node_anomalies.bad_attention_without_human_wait, 1);
    assert_eq!(dry.before.node_anomalies.task_status_mismatch, 1);
    assert_eq!(dry.before.node_anomalies.legacy_goal_nodes, 3);
    assert_eq!(dry.before.node_anomalies.legacy_pending_cl, 1);
    assert_eq!(dry.before.node_anomalies.legacy_submitted_cl, 2);
    assert_eq!(dry.before.node_anomalies.colliding_task_kind_tags, 1);
    assert!(dry.preconditions.task_migrate_required);

    // --- 2. Run task_migrate + store_migrate (apply) ---
    let tm = TaskMigrator::migrate(
        &store,
        &human,
        TaskMigrateReq {
            dry_run: Some(false),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!tm.already_converged);
    assert_eq!(tm.wrappers_archived, 2);
    assert_eq!(tm.wrappers_promoted, 1);

    let head_pre_swarm = store.head_seq().unwrap();
    let (applied, rewritten_ts) = migrate_store_graph_with_registry(
        &store,
        &human,
        StoreMigrateReq {
            dry_run: Some(false),
            ..Default::default()
        },
        &reg,
    )
    .unwrap();
    assert!(!applied.dry_run);
    assert!(applied.writes > 0);
    assert_eq!(
        applied.remaining_violations, 0,
        "unexpected remaining violations: {:?}",
        applied.violations
    );
    assert!(!applied.preconditions.task_migrate_required);
    assert_eq!(applied.actions.edges_deduplicated, 3);
    assert_eq!(applied.actions.orphan_edges_pruned, 9);
    assert_eq!(applied.actions.float_timestamps_normalized, 1);
    assert_eq!(applied.actions.colliding_kind_tags_normalized, 1);
    assert!(!rewritten_ts.is_empty());

    // Zero retired edges remain anywhere.
    for retired in ["", "reply_to", "reply", "parent", "step_of", "blocks", "addresses", "promotes"]
    {
        assert!(
            store.edge_list_kind(None, None, Some(retired)).unwrap().is_empty(),
            "retired edge kind '{retired}' still exists"
        );
    }

    // Exact disambiguation & canonicalization.
    assert!(has_edge(&store, "msg-r1", "node:msg-root", EDGE_KIND_REPLIES_TO));
    assert!(has_edge(&store, "msg-r1", "node:task-1", EDGE_KIND_ABOUT));
    assert!(has_edge(&store, "msg-r1", "role:lead", EDGE_KIND_ABOUT));
    assert!(has_edge(&store, "msg-r1", "agent:lead", EDGE_KIND_ABOUT));
    assert!(has_edge(&store, "msg-r1", "human:owner", EDGE_KIND_ABOUT));
    assert!(has_edge(&store, "msg-r1", "agent:lead", "mentions"));
    assert!(has_edge(&store, "msg-r2", "node:msg-fb", EDGE_KIND_REPLIES_TO));
    assert!(has_edge(&store, "msg-subj", "node:msg-r1", EDGE_KIND_ABOUT));
    assert!(!has_edge(&store, "msg-subj", "node:msg-r1", EDGE_KIND_REPLIES_TO));
    assert!(has_edge(&store, "msg-edge-only", "node:msg-root", EDGE_KIND_REPLIES_TO));
    assert!(has_edge(&store, "msg-legacy-rt", "node:msg-root", EDGE_KIND_REPLIES_TO));
    assert!(has_edge(&store, "msg-collide-1", "node:msg-root", EDGE_KIND_REPLIES_TO));
    assert!(has_edge(&store, "msg-collide-1", "node:task-1", EDGE_KIND_ABOUT));
    assert!(has_edge(&store, "msg-collide-2", "node:msg-root", EDGE_KIND_REPLIES_TO));
    assert!(has_edge(&store, "msg-alias", "node:msg-root", EDGE_KIND_REPLIES_TO));
    assert!(has_edge(&store, "msg-alias", "node:msg-fb", EDGE_KIND_REPLIES_TO));
    assert!(has_edge(&store, "task-1", "node:goal-auto-task-1", EDGE_KIND_SUBTASK_OF));
    assert!(has_edge(&store, "task-3", "node:goal-auto-task-1", EDGE_KIND_SUBTASK_OF));
    assert!(has_edge(&store, "task-6", "node:task-5", EDGE_KIND_DEPENDS_ON));

    // Durable approval from reaped ephemeral reviewer is preserved on live task-4.
    assert!(has_edge(&store, "agent:reviewer-ephem", "node:task-4", EDGE_KIND_APPROVES));
    assert!(!has_edge(&store, "agent:reviewer-ephem", "node:task-dead", EDGE_KIND_APPROVES));
    assert!(!has_edge(&store, "agent:worker1", "node:task-4", "working_on"));
    assert!(!has_edge(&store, "agent:worker1", "node:msg-root", "subscribes"));

    // Terminal parked/circuit-open cleared; blocked task-5 stays parked.
    for id in ["task-1", "task-2", "task-7"] {
        let n = store.node_get(id).unwrap().unwrap();
        assert!(!n.has_tag("parked"), "{id} still parked");
        assert!(!n.has_tag("circuit-open"), "{id} still circuit-open");
    }
    assert!(store.node_get("task-5").unwrap().unwrap().has_tag("parked"));

    // Change fields, goal rollup, colliding topic tag, float timestamp, status drift.
    let t1 = store.node_get("task-1").unwrap().unwrap();
    assert_eq!(t1.body["submitted_change"], json!(1001));
    assert!(t1.body.get("submitted_cl").is_none());
    let t3 = store.node_get("task-3").unwrap().unwrap();
    assert!(!t3.has_tag("review"));
    assert!(t3.has_tag("topic:review"));
    let t4 = store.node_get("task-4").unwrap().unwrap();
    assert_eq!(t4.body["pending_change"], json!("2002"));
    assert!(t4.body.get("pending_cl").is_none());
    let g1 = store.node_get("goal-auto-task-1").unwrap().unwrap();
    assert!(g1.has_tag("task") && g1.has_tag("status:done") && !g1.has_tag("goal"));
    let t8 = store.node_get("task-8").unwrap().unwrap();
    assert_eq!(t8.body["status"], json!("todo"));
    let mf = store.node_get("msg-float").unwrap().unwrap();
    assert_eq!(mf.body["created_at"].as_i64(), Some(1_797_988_641_501));
    assert!(!mf.has_tag("attention:triage"));

    // Regular message node is untouched (same version, updated_at, created_at).
    let msg_r1_after = store.node_get("msg-r1").unwrap().unwrap();
    assert_eq!(msg_r1_after, msg_r1_before);

    // Thread conversation preserves identical message set & bodies (and ordering).
    let conv_after = query_conversation(
        &store,
        ConversationQuery {
            thread_id: Some("msg-root".into()),
            limit: Some(100),
            ..Default::default()
        },
    )
    .unwrap();
    let ids_before: Vec<(&str, &str)> =
        conv_before.iter().map(|m| (m.id.as_str(), m.body.as_str())).collect();
    let ids_after: Vec<(&str, &str)> =
        conv_after.iter().map(|m| (m.id.as_str(), m.body.as_str())).collect();
    assert_eq!(ids_before, ids_after);

    // Zero WakeRouter wakes across both task_migrate and store_migrate; zero retired edge.put!
    let all_events = store.events_since(head_0, Some(5000)).unwrap();
    let wakes: Vec<_> = all_events
        .iter()
        .filter(|e| e.kind == EVENT_WAKE_DISPATCH || e.kind == EVENT_WAKE_DELIVER)
        .collect();
    assert!(wakes.is_empty(), "spurious wakes emitted: {wakes:?}");
    for ev in &all_events {
        if ev.kind == "edge.put" {
            let k = ev.payload.get("kind").and_then(Value::as_str).unwrap_or("");
            assert!(
                !matches!(k, "" | "reply_to" | "step_of" | "blocks" | "reply" | "parent"),
                "migration wrote retired edge kind '{k}': {ev:?}"
            );
        }
    }
    let swarm_events = store.events_since(head_pre_swarm, Some(5000)).unwrap();
    for ev in swarm_events.iter().filter(|e| e.kind == "edge.put" || e.kind == "edge.deleted") {
        assert!(
            is_migration_client_op_id(ev.client_op_id.as_deref()),
            "store_migrate edge event missing migration client_op_id: {ev:?}"
        );
    }

    // --- 3. Second run is a strict 0-write, 0-event no-op ---
    let head_1 = store.head_seq().unwrap();
    let tm2 = TaskMigrator::migrate(&store, &human, TaskMigrateReq::default()).unwrap();
    assert!(tm2.already_converged);
    assert_eq!(tm2.writes, 0);
    let (second, second_ts) = migrate_store_graph_with_registry(
        &store,
        &human,
        StoreMigrateReq {
            dry_run: Some(false),
            ..Default::default()
        },
        &reg,
    )
    .unwrap();
    assert!(second.already_converged);
    assert_eq!(second.writes, 0);
    assert_eq!(second.planned_ops, 0);
    assert_eq!(second.remaining_violations, 0);
    assert!(second_ts.is_empty());
    assert_eq!(store.head_seq().unwrap(), head_1);
}

#[test]
fn store_migrate_paginates_past_500_nodes_and_handles_malformed_tags_and_backup_check() {
    let store = in_memory_store();
    let lead = Caller::new("agent:lead");
    let human = Caller::new("human:owner");
    let sys = Caller::store();

    put(&store, &lead, "root", &["message"], json!({ "body": "root", "created_at": 1 }));
    for i in 0..550 {
        let id = format!("m-{i:04}");
        put(
            &store,
            &lead,
            &id,
            &["message"],
            json!({ "body": format!("msg {i}"), "thread_id": "root", "created_at": 10 + i }),
        );
        put_empty_edge(&store, &lead, &id, Handle::Node("root".into()));
    }
    // Seed malformed waiting:* and attention:* tags plus a non-canonical child_of edge.
    put(
        &store,
        &lead,
        "bad-wait",
        &["message", "waiting:bogus", "attention:bogus"],
        json!({ "body": "bad wait", "created_at": 999 }),
    );
    // Multi-status + status mismatch fixed directly by store_migrate.
    put(
        &store,
        &lead,
        "task-ms",
        &["task", "status:in_progress", "status:todo"],
        json!({ "title": "Multi status", "status": "todo" }),
    );
    put_edge(&store, &lead, "m-0001", Handle::Node("root".into()), "child_of");

    install_live_hooks(&store);

    // Missing backup_path fails closed on apply.
    let err = migrate_store_graph(
        &store,
        &human,
        StoreMigrateReq {
            dry_run: Some(false),
            backup_path: Some("/nonexistent/path/store.db.bak".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err.contains("backup_path"), "unexpected err: {err}");

    // Valid non-empty backup file passes and is recorded in preconditions.
    let tmp = tempfile::tempdir().unwrap();
    let bak = tmp.path().join("store.db.bak");
    std::fs::write(&bak, b"snapshot-bytes").unwrap();

    // As human:owner, all 550 edges + task-ms migrate; malformed waiting/attention require store caller.
    let as_human = migrate_store_graph(
        &store,
        &human,
        StoreMigrateReq {
            dry_run: Some(false),
            backup_path: Some(bak.to_string_lossy().into_owned()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(as_human.before.scanned_nodes, 553);
    assert_eq!(as_human.actions.empty_to_replies_to, 550);
    assert!(as_human.preconditions.backup_verified);
    assert_eq!(as_human.preconditions.backup_bytes, Some(14));
    assert_eq!(as_human.after.node_anomalies.multi_status, 0);
    assert_eq!(as_human.after.node_anomalies.malformed_waiting_tags, 1);
    assert_eq!(as_human.after.node_anomalies.malformed_attention_tags, 1);
    assert_eq!(as_human.after.non_canonical_edge_kinds.get("child_of"), Some(&1));

    // As Caller::store(), malformed waiting:* and attention:* are stripped cleanly.
    let as_store = migrate_store_graph(
        &store,
        &sys,
        StoreMigrateReq {
            dry_run: Some(false),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(as_store.after.node_anomalies.malformed_waiting_tags, 0);
    assert_eq!(as_store.after.node_anomalies.malformed_attention_tags, 0);
    // Only the un-rewritten child_of edge remains flagged.
    assert_eq!(as_store.remaining_violations, 1);
    assert!(!as_store.already_converged);
}

#[tokio::test]
async fn store_migrate_tool_defaults_to_dry_run_and_honors_preserve_legacy_change_fields() {
    let store = in_memory_store();
    let human = Caller::new("human:owner");
    put(
        &store,
        &human,
        "task-1",
        &["task", "status:approved"],
        json!({
            "title": "Rolling upgrade",
            "status": "approved",
            "pending_change": "42",
            "pending_cl": "42",
        }),
    );
    install_live_hooks(&store);

    let mut ctx = Context::new();
    register_swarm_domain_tools(&mut ctx, &StoreRouter::new(store.clone(), human));
    let func = ctx
        .funcs
        .iter()
        .find(|f| f.name == "store_migrate")
        .expect("store_migrate tool registered");

    let head = store.head_seq().unwrap();
    let out = func
        .invoke(
            Input::new(
                "store_migrate",
                Event::new("tool.call", json!({ "preserve_legacy_change_fields": true })),
                1,
            ),
            None,
        )
        .await
        .unwrap();
    let resp: StoreMigrateResp =
        serde_json::from_str(out.as_text().expect("store_migrate tool text")).unwrap();
    assert!(resp.dry_run);
    assert!(resp.already_converged);
    assert_eq!(resp.remaining_violations, 0);
    assert_eq!(resp.before.node_anomalies.legacy_pending_cl, 1);
    assert_eq!(store.head_seq().unwrap(), head);

    // Without preserve_legacy_change_fields, legacy pending_cl is reported for task_migrate.
    let strict = migrate_store_graph(&store, &Caller::new("human:owner"), StoreMigrateReq::default()).unwrap();
    assert!(!strict.already_converged);
    assert_eq!(strict.remaining_violations, 1);
    assert!(strict.preconditions.task_migrate_required);

    // Even with preserve_legacy_change_fields = true, a missing canonical counterpart is flagged.
    put(
        &store,
        &Caller::new("human:owner"),
        "task-2",
        &["task", "status:todo"],
        json!({ "title": "Missing canonical", "status": "todo", "pending_cl": "99" }),
    );
    let missing = migrate_store_graph(
        &store,
        &Caller::new("human:owner"),
        StoreMigrateReq {
            preserve_legacy_change_fields: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!missing.already_converged);
    assert_eq!(missing.remaining_violations, 1);
    assert!(missing.preconditions.task_migrate_required);
}

#[test]
fn store_migrate_edge_cases_quiet_filter_cli_and_hook_blocked_kind_tag() {
    use impromptu_store::StoreEvent;
    use impromptu_swarm::{
        is_quiet_migration_edge_event, run_store_migrate_cli, MIGRATION_CLIENT_OP_PREFIX,
    };

    let mk = |kind: &str, actor: &str, edge_kind: &str, mig: bool| StoreEvent {
        seq: 1,
        kind: kind.into(),
        actor: actor.into(),
        target: "role:lead".into(),
        payload: json!({ "src": "m-1", "dst": "role:lead", "kind": edge_kind }),
        created_at: 1,
        client_op_id: mig.then(|| format!("{MIGRATION_CLIENT_OP_PREFIX}r:1")),
    };
    assert!(is_quiet_migration_edge_event(&mk("edge.put", "human:owner", "about", true)));
    assert!(is_quiet_migration_edge_event(&mk("edge.put", "agent:lead", "replies_to", true)));
    assert!(is_quiet_migration_edge_event(&mk("edge.deleted", "agent:lead", "", true)));
    assert!(is_quiet_migration_edge_event(&mk("edge.deleted", "agent:worker1", "working_on", true)));
    assert!(is_quiet_migration_edge_event(&mk("edge.deleted", "human:owner", "approves", true)));
    // Fail-closed: never suppress assignment/review puts, non-privileged verdict deletes, or messages.
    assert!(!is_quiet_migration_edge_event(&mk("edge.put", "human:owner", "assigned_to", true)));
    assert!(!is_quiet_migration_edge_event(&mk("edge.put", "human:owner", "review_by", true)));
    assert!(!is_quiet_migration_edge_event(&mk("edge.deleted", "agent:rev", "approves", true)));
    assert!(!is_quiet_migration_edge_event(&mk("message", "human:owner", "about", true)));
    assert!(!is_quiet_migration_edge_event(&mk("edge.put", "human:owner", "about", false)));

    // CLI help and unknown-flag rejection.
    assert!(run_store_migrate_cli(&["--help".into()]).unwrap().contains("--edge-timestamps-out"));
    assert!(run_store_migrate_cli(&["--bogus".into()]).is_err());

    // Task carrying `message` topic tag: empty edge to it still becomes `about` (not `replies_to`),
    // node_id-only message (no thread_id) -> `about`, and under `configure_swarm_store` (matching
    // the live OOP store server) the colliding `message` tag is renamed to `topic:message`.
    let store = in_memory_store();
    let human = Caller::new("human:owner");
    let lead = Caller::new("agent:lead");
    put(
        &store,
        &lead,
        "task-msg-tag",
        &["task", "status:done", "message"],
        json!({ "title": "Task about messages", "status": "done" }),
    );
    put(&store, &lead, "m-root", &["message"], json!({ "body": "root", "created_at": 10 }));
    put(
        &store,
        &lead,
        "m-to-task",
        &["message"],
        json!({ "body": "note", "node_id": "task-msg-tag", "created_at": 20 }),
    );
    put(
        &store,
        &lead,
        "m-node-only",
        &["message"],
        json!({ "body": "alert", "node_id": "m-root", "created_at": 30 }),
    );
    put_empty_edge(&store, &lead, "m-to-task", Handle::Node("task-msg-tag".into()));
    put_empty_edge(&store, &lead, "m-node-only", Handle::Node("m-root".into()));

    install_live_hooks(&store);
    store.register_graph_schemas(register_tasks_graph_schemas).unwrap();
    let resp = migrate_store_graph(
        &store,
        &human,
        StoreMigrateReq {
            dry_run: Some(false),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(has_edge(&store, "m-to-task", "node:task-msg-tag", EDGE_KIND_ABOUT));
    assert!(!has_edge(&store, "m-to-task", "node:task-msg-tag", EDGE_KIND_REPLIES_TO));
    assert!(has_edge(&store, "m-node-only", "node:m-root", EDGE_KIND_ABOUT));
    assert!(!has_edge(&store, "m-node-only", "node:m-root", EDGE_KIND_REPLIES_TO));
    assert_eq!(resp.actions.colliding_kind_tags_normalized, 1);
    assert_eq!(resp.remaining_violations, 0);
    let tmt = store.node_get("task-msg-tag").unwrap().unwrap();
    assert!(!tmt.has_tag("message") && tmt.has_tag("topic:message"));

    // On a store whose active `ProtectedWrites` shares the registered Swarm schema handle directly:
    // - `MessageGraphNode` kind-lock blocks removing `message` -> recorded as skipped_hook_blocked;
    // - float `created_at` + orphan `attention:triage` still converge (patch runs before RemoveTags);
    // - legacy `goal` -> `task` via `TaskMigrator` still succeeds (GoalGraphNode is not locked).
    let locked = in_memory_store();
    put(
        &locked,
        &lead,
        "task-locked",
        &["task", "status:done", "message"],
        json!({ "title": "Locked kind tag", "status": "done" }),
    );
    put(
        &locked,
        &lead,
        "msg-float-locked",
        &["message", "attention:triage"],
        json!({ "body": "float", "created_at": 1_700_000_000_000.0 }),
    );
    put(
        &locked,
        &Caller::store(),
        "goal-auto-locked",
        &["goal", "status:shipped"],
        json!({ "title": "Legacy orphan goal", "status": "shipped" }),
    );
    support::register_swarm_schemas_on_store(&locked).unwrap();
    locked.install_hook_plugin(&TaskDag::default()).unwrap();
    locked.install_hook_plugin(&Swarm::default()).unwrap();

    let tm = TaskMigrator::migrate(&locked, &human, TaskMigrateReq::default()).unwrap();
    assert_eq!(tm.wrappers_archived, 1);
    let gl = locked.node_get("goal-auto-locked").unwrap().unwrap();
    assert!(gl.has_tag("task") && !gl.has_tag("goal"));

    let lresp = migrate_store_graph(
        &locked,
        &human,
        StoreMigrateReq {
            dry_run: Some(false),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(lresp.actions.float_timestamps_normalized, 1);
    assert_eq!(lresp.actions.attention_tags_removed, 1);
    assert_eq!(lresp.actions.skipped_hook_blocked, 1);
    assert_eq!(lresp.remaining_violations, 1);
    assert!(!lresp.warnings.is_empty());
    let mfl = locked.node_get("msg-float-locked").unwrap().unwrap();
    assert_eq!(mfl.body["created_at"].as_i64(), Some(1_700_000_000_000));
    assert!(!mfl.has_tag("attention:triage"));
}

#[test]
fn m0_2_multi_user_swarm_migrations_conversation_read_markers_and_pause_zero_owner_artifacts() {
    use impromptu_store::{
        CommitError, NodeQuery, SqlVal, DEFAULT_HUMAN_PRINCIPAL,
    };
    use impromptu_swarm::read_markers::validate_read_marker_before_commit_with_mode;
    use impromptu_swarm::task_dispatch::{
        external_pause_state_ids_with_mode, POLICY_TASK_DISPATCH_PAUSE,
    };
    use impromptu_swarm::{
        commit_with_monotonic_read_markers, consolidate_main_channel, ensure_read_marker_table,
        read_marker_row_pk, reply_in_store, run_store_migrate_cli, ReplyReq,
        STATE_TASK_DISPATCH_PAUSE, TABLE_UI_READ_MARKERS,
    };

    let tmp = tempfile::tempdir().unwrap();
    let cfg_mu = tmp.path().join("mu_config.toml");
    std::fs::write(
        &cfg_mu,
        r#"[plugins.rbac]
enabled = true

[plugins.rbac.tenancy]
mode = "multi_user"
owners = ["human:alice"]

[plugins.rbac.tenancy.members]
"human:bob" = "member"
"#,
    )
    .unwrap();

    // 1. CLI migration requires --principal or [identity].principal on MultiUser config and rejects human:owner.
    let err_missing = run_store_migrate_cli(&[
        "--store".into(),
        "memory".into(),
        "--config".into(),
        cfg_mu.display().to_string(),
    ])
    .unwrap_err();
    assert!(
        err_missing.contains("--principal") && err_missing.contains("permission denied"),
        "expected missing --principal rejection, got: {err_missing}"
    );
    let err_owner = run_store_migrate_cli(&[
        "--store".into(),
        "memory".into(),
        "--config".into(),
        cfg_mu.display().to_string(),
        "--principal".into(),
        DEFAULT_HUMAN_PRINCIPAL.into(),
    ])
    .unwrap_err();
    assert!(
        err_owner.contains("permission denied") && err_owner.contains(DEFAULT_HUMAN_PRINCIPAL),
        "expected human:owner rejection, got: {err_owner}"
    );

    let err_mixed_human = run_store_migrate_cli(&[
        "--store".into(),
        "memory".into(),
        "--config".into(),
        cfg_mu.display().to_string(),
        "--principal".into(),
        "Human".into(),
    ])
    .unwrap_err();
    assert!(
        err_mixed_human.contains("permission denied") && err_mixed_human.contains("bare 'human'"),
        "expected bare 'Human' rejection, got: {err_mixed_human}"
    );

    // Explicit --principal human:alice succeeds (use hermetic in-process `noop` target for sandboxed/hermetic test runners).
    let ok_cli = run_store_migrate_cli(&[
        "--store".into(),
        "noop".into(),
        "--config".into(),
        cfg_mu.display().to_string(),
        "--principal".into(),
        "human:alice".into(),
    ])
    .expect("explicit --principal human:alice should succeed");
    assert!(ok_cli.contains("\"dry_run\": true"), "{ok_cli}");

    // [identity].principal in config.toml satisfies the requirement without --principal.
    let cfg_ident = tmp.path().join("mu_identity.toml");
    std::fs::write(
        &cfg_ident,
        r#"[identity]
principal = "human:alice"

[plugins.rbac]
enabled = true

[plugins.rbac.tenancy]
mode = "multi_user"
owners = ["human:alice"]
"#,
    )
    .unwrap();
    let ok_ident = run_store_migrate_cli(&[
        "--store".into(),
        "noop".into(),
        "--config".into(),
        cfg_ident.display().to_string(),
    ])
    .expect("[identity].principal should satisfy MultiUser migrate CLI");
    assert!(ok_ident.contains("\"dry_run\": true"), "{ok_ident}");

    // 2. MultiUser Store: consolidate_main_channel, reply_in_store, read_markers, and pause IDs.
    let store = in_memory_store().with_multi_user(true).unwrap();
    let alice = Caller::human("alice").unwrap();
    let bob = Caller::human("bob").unwrap();

    // Unbound MultiUser store rejects consolidate_main_channel without explicit caller.
    let cons_err = consolidate_main_channel(&store).unwrap_err();
    assert!(matches!(cons_err, CommitError::PermissionDenied(_)), "{cons_err:?}");

    put(
        &store,
        &alice,
        "post-mu-1",
        &["message", "channel:general"],
        json!({ "body": "hello from alice", "channel": "general", "created_at": 1_700_000_000_000i64 }),
    );
    let rep = consolidate_main_channel(&store.clone().with_caller(alice.clone())).unwrap();
    assert!(rep.migrated_messages >= 1);

    // reply_in_store with no explicit `to` must NOT emit event target "human:owner" on MultiUser.
    let r_alice = reply_in_store(
        &store,
        &alice,
        ReplyReq {
            body: "Alice thread reply".into(),
            thread_id: Some("post-mu-1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let r_bob = reply_in_store(
        &store,
        &bob,
        ReplyReq {
            body: "Bob thread reply".into(),
            thread_id: Some("post-mu-1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_ne!(r_alice.message.id, r_bob.message.id);
    // reply_in_store rejects human:owner on MultiUser store.
    assert!(reply_in_store(
        &store,
        &Caller::raw(DEFAULT_HUMAN_PRINCIPAL),
        ReplyReq { body: "forbidden".into(), ..Default::default() },
    )
    .is_err());

    // Read markers in MultiUser mode reject human:owner widening and accept canonical alice/bob.
    let mk_rm_op = |principal: &str, actor: &str, seq: i64| {
        let mut values = std::collections::BTreeMap::new();
        values.insert("id".into(), SqlVal::Text(read_marker_row_pk(principal, "ch:main")));
        values.insert("principal".into(), SqlVal::Text(principal.into()));
        values.insert("scope_key".into(), SqlVal::Text("ch:main".into()));
        values.insert("last_read_seq".into(), SqlVal::Int(seq));
        CommitOp::TablePut {
            table: TABLE_UI_READ_MARKERS.into(),
            pk: SqlVal::Text(read_marker_row_pk(principal, "ch:main")),
            values,
            actor: actor.into(),
            silent: true,
        }
    };
    let owner_rm_err = validate_read_marker_before_commit_with_mode(
        DEFAULT_HUMAN_PRINCIPAL,
        &[mk_rm_op("human:alice", DEFAULT_HUMAN_PRINCIPAL, 5)],
        true,
    )
    .unwrap_err();
    assert!(matches!(owner_rm_err, CommitError::PermissionDenied(_)), "{owner_rm_err:?}");
    let spoof_rm_err = validate_read_marker_before_commit_with_mode(
        "human:alice",
        &[mk_rm_op("human:bob", "human:alice", 5)],
        true,
    )
    .unwrap_err();
    assert!(matches!(spoof_rm_err, CommitError::PermissionDenied(_)), "{spoof_rm_err:?}");
    ensure_read_marker_table(&store).unwrap();
    commit_with_monotonic_read_markers(
        &store,
        &alice,
        &[],
        &[mk_rm_op("human:alice", "human:alice", 10)],
        impromptu_store::CommitMeta::default(),
    )
    .unwrap();
    commit_with_monotonic_read_markers(
        &store,
        &bob,
        &[],
        &[mk_rm_op("human:bob", "human:bob", 12)],
        impromptu_store::CommitMeta::default(),
    )
    .unwrap();

    // Pause control IDs prioritize policy:swarm.task_dispatch.pause and omit state:human:owner:* in MultiUser.
    let mu_pause_ids = external_pause_state_ids_with_mode("agent:lead", true);
    assert_eq!(mu_pause_ids[0], POLICY_TASK_DISPATCH_PAUSE);
    assert!(
        !mu_pause_ids.iter().any(|id| id.contains(DEFAULT_HUMAN_PRINCIPAL)),
        "MultiUser pause IDs must omit state:human:owner:*: {mu_pause_ids:?}"
    );
    let su_pause_ids = external_pause_state_ids_with_mode("agent:lead", false);
    assert_eq!(su_pause_ids[0], POLICY_TASK_DISPATCH_PAUSE);
    assert!(
        su_pause_ids
            .iter()
            .any(|id| id == &format!("state:{DEFAULT_HUMAN_PRINCIPAL}:{STATE_TASK_DISPATCH_PAUSE}")),
        "SingleUser pause IDs must keep legacy fallback: {su_pause_ids:?}"
    );

    // Full zero-human:owner artifact audit across nodes, tags, edges, and events.
    for n in store.node_query(NodeQuery::default()).unwrap() {
        assert!(
            !n.id.contains(DEFAULT_HUMAN_PRINCIPAL) && n.owner != DEFAULT_HUMAN_PRINCIPAL,
            "unexpected human:owner node: {n:?}"
        );
        assert!(
            !n.tags.iter().any(|t| t.contains(DEFAULT_HUMAN_PRINCIPAL)),
            "unexpected human:owner tag on {}",
            n.id
        );
    }
    for e in store.edge_list(None, None).unwrap() {
        assert!(
            !e.src.contains(DEFAULT_HUMAN_PRINCIPAL)
                && !e.dst.as_str().contains(DEFAULT_HUMAN_PRINCIPAL),
            "unexpected human:owner edge: {e:?}"
        );
    }
    for ev in store.events_since(0, None).unwrap() {
        assert!(
            ev.actor != DEFAULT_HUMAN_PRINCIPAL && ev.target != DEFAULT_HUMAN_PRINCIPAL,
            "unexpected human:owner event: {ev:?}"
        );
    }
}

mod effective_tenancy_support {
    use impromptu_store::backend::{StoreBackend, StoreRead, StoreReadResult};
    use impromptu_store::orm::{ColSpec, ColType, TableSchema, TableSpec};
    use impromptu_store::policy::STORE_META_NODE_ID;
    use impromptu_store::{
        CommitError, CommitMeta, CommitOp, CommitResult, Handle, MemoryBackend, Precondition,
        SqlVal, Store, StoreSubscription,
    };
    use impromptu_swarm::{read_marker_row_pk, TABLE_UI_READ_MARKERS};
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    pub struct ProbeState {
        pub store_meta_reads: usize,
        pub store_members_queries: usize,
        pub store_members_gets: usize,
        pub ddl_tables: Vec<String>,
        pub query_err: Option<String>,
        pub get_err: Option<String>,
    }

    impl ProbeState {
        pub fn reset_counts(&mut self) {
            self.store_meta_reads = 0;
            self.store_members_queries = 0;
            self.store_members_gets = 0;
            self.ddl_tables.clear();
        }

        pub fn store_members_reads(&self) -> usize {
            self.store_members_queries + self.store_members_gets
        }

        pub fn has_store_members_ddl(&self) -> bool {
            self.ddl_tables.iter().any(|t| t == "store_members")
        }
    }

    pub struct TenancyProbeBackend {
        inner: MemoryBackend,
        pub state: Mutex<ProbeState>,
    }

    impl TenancyProbeBackend {
        pub fn new(hooked: bool) -> (Arc<Self>, Store) {
            let probe = Arc::new(Self {
                inner: MemoryBackend::new(),
                state: Mutex::new(ProbeState::default()),
            });
            let backend: Arc<dyn StoreBackend> = probe.clone();
            let store = if hooked {
                Store::from_backend(backend)
            } else {
                Store::from_backend_unhooked(backend)
            };
            (probe, store)
        }

        pub fn ensure_empty_store_members(&self) {
            self.inner
                .ensure_table_spec(&TableSpec {
                    name: "store_members".into(),
                    primary_key: "principal".into(),
                    columns: vec![
                        ColSpec::new("principal", ColType::Text),
                        ColSpec::new("role", ColType::Text),
                        ColSpec::new("status", ColType::Text),
                    ],
                    indexes: Vec::new(),
                    versioned: true,
                })
                .expect("ensure store_members");
        }

        pub fn seed_member(&self, principal: &str, role: &str, status: &str) {
            self.ensure_empty_store_members();
            self.inner
                .commit(
                    &[],
                    &[CommitOp::TablePut {
                        actor: "store".into(),
                        table: "store_members".into(),
                        pk: SqlVal::Text(principal.into()),
                        values: BTreeMap::from([
                            ("principal".into(), SqlVal::Text(principal.into())),
                            ("role".into(), SqlVal::Text(role.into())),
                            ("status".into(), SqlVal::Text(status.into())),
                        ]),
                        silent: false,
                    }],
                )
                .expect("seed store_members row");
        }

        pub fn set_err(&self, query_err: Option<&str>, get_err: Option<&str>) {
            let mut st = self.state.lock().unwrap();
            st.query_err = query_err.map(str::to_string);
            st.get_err = get_err.map(str::to_string);
        }

        pub fn reset_counts(&self) {
            self.state.lock().unwrap().reset_counts();
        }

        fn inspect_read(&self, req: &StoreRead) -> Result<(), String> {
            match req {
                StoreRead::Node { id } if id == STORE_META_NODE_ID => {
                    self.state.lock().unwrap().store_meta_reads += 1;
                }
                StoreRead::TableQuery { table, .. } if table == "store_members" => {
                    let mut st = self.state.lock().unwrap();
                    st.store_members_queries += 1;
                    if let Some(ref err) = st.query_err {
                        return Err(err.clone());
                    }
                }
                StoreRead::TableGet { table, .. } if table == "store_members" => {
                    let mut st = self.state.lock().unwrap();
                    st.store_members_gets += 1;
                    if let Some(ref err) = st.get_err {
                        return Err(err.clone());
                    }
                }
                StoreRead::Snapshot { reads } => {
                    for sub in reads {
                        self.inspect_read(sub)?;
                    }
                }
                _ => {}
            }
            Ok(())
        }
    }

    impl StoreBackend for TenancyProbeBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.state.lock().unwrap().ddl_tables.push(schema.name.to_string());
            self.inner.ensure_table(schema)
        }

        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.state.lock().unwrap().ddl_tables.push(spec.name.clone());
            self.inner.ensure_table_spec(spec)
        }

        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }

        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit_with_meta(caller, pre, ops, meta)
        }

        fn commit_as_caller(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            delegated_tags: &[String],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit_as_caller(caller, pre, ops, delegated_tags)
        }

        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.inspect_read(&req)?;
            self.inner.read(req)
        }

        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inspect_read(&req)?;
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

        fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
            self.inner.advance_after_cursor(seq)
        }
    }

    pub fn rm_op(principal: &str, actor: &str, seq: i64) -> CommitOp {
        let pk = read_marker_row_pk(principal, "ch:main");
        CommitOp::TablePut {
            table: TABLE_UI_READ_MARKERS.into(),
            pk: SqlVal::Text(pk.clone()),
            values: BTreeMap::from([
                ("id".into(), SqlVal::Text(pk)),
                ("principal".into(), SqlVal::Text(principal.into())),
                ("scope_key".into(), SqlVal::Text("ch:main".into())),
                ("last_read_seq".into(), SqlVal::Int(seq)),
            ]),
            actor: actor.into(),
            silent: true,
        }
    }
}

#[test]
fn store_members_only_multi_user_enforced_across_swarm_helpers() {
    use effective_tenancy_support::{rm_op, TenancyProbeBackend};
    use impromptu_store::{CommitError, CommitMeta, DEFAULT_HUMAN_PRINCIPAL};
    use impromptu_swarm::{
        commit_with_monotonic_read_markers, consolidate_main_channel, fork_conversation,
        reply_in_store, ForkReq, ReplyReq,
    };

    let alice = Caller::human("alice").unwrap();
    let owner = Caller::raw(DEFAULT_HUMAN_PRINCIPAL);

    for hooked in [false, true] {
        let (probe, store) = TenancyProbeBackend::new(hooked);
        probe.seed_member("human:alice", "owner", "active");
        assert!(!store.is_multi_user().unwrap(), "store:meta must stay unset");

        // Unbound and human:owner consolidate_main_channel fail with PermissionDenied.
        let unbound_err = consolidate_main_channel(&store).unwrap_err();
        assert!(
            matches!(unbound_err, CommitError::PermissionDenied(_)),
            "hooked={hooked}: {unbound_err:?}"
        );
        let owner_cons_err =
            consolidate_main_channel(&store.clone().with_caller(owner.clone())).unwrap_err();
        assert!(
            matches!(owner_cons_err, CommitError::PermissionDenied(_)),
            "hooked={hooked}: {owner_cons_err:?}"
        );

        put(
            &store,
            &alice,
            "post-sm-1",
            &["message", "channel:general"],
            json!({ "body": "hello", "channel": "general", "created_at": 1_700_000_000_000i64 }),
        );
        put(
            &store,
            &alice,
            "item-sm-1",
            &["task", "status:in_progress"],
            json!({ "title": "work item", "status": "in_progress" }),
        );
        let rep = consolidate_main_channel(&store.clone().with_caller(alice.clone())).unwrap();
        assert_eq!(rep.migrated_messages, 1, "hooked={hooked}");

        // reply_in_store and fork_conversation reject human:owner and bare human/Human.
        for bad in [DEFAULT_HUMAN_PRINCIPAL, "human", "Human"] {
            let r_err = reply_in_store(
                &store,
                &Caller::raw(bad),
                ReplyReq { body: "forbidden".into(), ..Default::default() },
            )
            .unwrap_err();
            assert!(
                matches!(&r_err, impromptu_swarm::StoreError::BadRequest(msg) if msg.contains("permission denied")),
                "hooked={hooked} bad={bad}: {r_err:?}"
            );
            let f_err = fork_conversation(
                &store,
                &Caller::raw(bad),
                ForkReq { parent_id: "post-sm-1".into(), ..Default::default() },
            )
            .unwrap_err();
            assert!(
                matches!(&f_err, impromptu_swarm::StoreError::BadRequest(msg) if msg.contains("permission denied")),
                "hooked={hooked} bad={bad}: {f_err:?}"
            );
        }
        fork_conversation(
            &store,
            &alice,
            ForkReq { parent_id: "post-sm-1".into(), ..Default::default() },
        )
        .unwrap();

        // reply_in_store with empty `to` targets node:<thread_id>, node:<node_id>, or actor.
        let r_thread = reply_in_store(
            &store,
            &alice,
            ReplyReq {
                body: "on thread".into(),
                thread_id: Some("post-sm-1".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r_thread.event.target, "node:post-sm-1", "hooked={hooked}");

        let r_node = reply_in_store(
            &store,
            &alice,
            ReplyReq {
                body: "on node".into(),
                node_id: Some("item-sm-1".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r_node.event.target, "node:item-sm-1", "hooked={hooked}");

        let r_root = reply_in_store(
            &store,
            &alice,
            ReplyReq { body: "root".into(), ..Default::default() },
        )
        .unwrap();
        assert_eq!(r_root.event.target, "human:alice", "hooked={hooked}");

        // migrate_store_graph_with_registry rejects human:owner and bare human/Human.
        let reg = full_audit_registry(&store);
        for bad in [DEFAULT_HUMAN_PRINCIPAL, "human", "Human"] {
            let m_err = migrate_store_graph_with_registry(
                &store,
                &Caller::raw(bad),
                StoreMigrateReq::default(),
                &reg,
            )
            .unwrap_err();
            assert!(
                m_err.contains("permission denied"),
                "hooked={hooked} bad={bad}: {m_err}"
            );
        }
        let (m_ok, _) = migrate_store_graph_with_registry(
            &store,
            &alice,
            StoreMigrateReq::default(),
            &reg,
        )
        .unwrap();
        assert!(m_ok.dry_run);

        // commit_with_monotonic_read_markers rejects human:owner widening and accepts own-row write.
        probe.reset_counts();
        for (caller, target) in [
            (&owner, "human:alice"),
            (&owner, DEFAULT_HUMAN_PRINCIPAL),
            (&Caller::store(), DEFAULT_HUMAN_PRINCIPAL),
        ] {
            let rm_err = commit_with_monotonic_read_markers(
                &store,
                caller,
                &[],
                &[rm_op(target, &caller.principal, 5)],
                CommitMeta::default(),
            )
            .unwrap_err();
            assert!(
                matches!(rm_err, CommitError::PermissionDenied(_)),
                "hooked={hooked} caller={} target={target}: {rm_err:?}",
                caller.principal
            );
        }
        assert!(
            probe.state.lock().unwrap().ddl_tables.is_empty(),
            "rejected read-marker writes must not run DDL"
        );
        commit_with_monotonic_read_markers(
            &store,
            &alice,
            &[],
            &[rm_op("human:alice", "human:alice", 10)],
            CommitMeta::default(),
        )
        .unwrap();
        assert!(!probe.state.lock().unwrap().has_store_members_ddl());

        for ev in store.events_since(0, None).unwrap() {
            assert_ne!(ev.actor, DEFAULT_HUMAN_PRINCIPAL, "hooked={hooked}: {ev:?}");
            assert_ne!(ev.target, DEFAULT_HUMAN_PRINCIPAL, "hooked={hooked}: {ev:?}");
        }
    }
}

#[test]
fn effective_tenancy_probe_errors_short_circuits_counts_and_single_user_parity() {
    use effective_tenancy_support::{rm_op, TenancyProbeBackend};
    use impromptu_store::{CommitError, CommitMeta, DEFAULT_HUMAN_PRINCIPAL};
    use impromptu_swarm::{
        commit_with_monotonic_read_markers, consolidate_main_channel, fork_conversation,
        reply_in_store, ForkReq, ReplyReq,
    };

    let alice = Caller::human("alice").unwrap();
    let owner = Caller::raw(DEFAULT_HUMAN_PRINCIPAL);

    // 1. Absent and empty store_members SingleUser preserve behavior, probe <= 1, and run 0 DDL.
    for with_empty_table in [false, true] {
        let (probe, store) = TenancyProbeBackend::new(false);
        if with_empty_table {
            probe.ensure_empty_store_members();
        }
        put(
            &store,
            &owner,
            "post-su-1",
            &["message", "channel:general"],
            json!({ "body": "legacy", "channel": "general", "created_at": 1_700_000_000_000i64 }),
        );

        probe.reset_counts();
        let rep = consolidate_main_channel(&store).unwrap();
        assert_eq!(rep.migrated_messages, 1);
        {
            let st = probe.state.lock().unwrap();
            assert_eq!(st.store_members_reads(), 1, "empty={with_empty_table}");
            assert!(st.ddl_tables.is_empty(), "{:?}", st.ddl_tables);
        }

        // SingleUser human:owner reply_in_store with empty `to` memoizes to 1 probe.
        probe.reset_counts();
        let r_owner = reply_in_store(
            &store,
            &owner,
            ReplyReq { body: "solo".into(), ..Default::default() },
        )
        .unwrap();
        assert_eq!(r_owner.event.target, DEFAULT_HUMAN_PRINCIPAL);
        {
            let st = probe.state.lock().unwrap();
            assert_eq!(st.store_members_reads(), 1, "empty={with_empty_table}");
            assert!(st.ddl_tables.is_empty(), "{:?}", st.ddl_tables);
        }

        // Canonical reply_in_store with explicit `to` probes 0 times.
        probe.reset_counts();
        let r_to = reply_in_store(
            &store,
            &alice,
            ReplyReq {
                body: "direct".into(),
                to: vec!["human:bob".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r_to.event.target, "human:bob");
        {
            let st = probe.state.lock().unwrap();
            assert_eq!(st.store_meta_reads, 0);
            assert_eq!(st.store_members_reads(), 0);
            assert!(st.ddl_tables.is_empty(), "{:?}", st.ddl_tables);
        }

        // SingleUser fork_conversation and migrate_store_graph_with_registry accept human:owner.
        probe.reset_counts();
        fork_conversation(
            &store,
            &owner,
            ForkReq { parent_id: "post-su-1".into(), ..Default::default() },
        )
        .unwrap();
        let reg = full_audit_registry(&store);
        migrate_store_graph_with_registry(&store, &owner, StoreMigrateReq::default(), &reg)
            .unwrap();
        assert!(probe.state.lock().unwrap().ddl_tables.is_empty());

        // Valid canonical read-marker write probes 0 times; SingleUser owner widening still works.
        probe.reset_counts();
        commit_with_monotonic_read_markers(
            &store,
            &alice,
            &[],
            &[rm_op("human:alice", "human:alice", 3)],
            CommitMeta::default(),
        )
        .unwrap();
        {
            let st = probe.state.lock().unwrap();
            assert_eq!(st.store_meta_reads, 0);
            assert_eq!(st.store_members_reads(), 0);
            assert!(!st.has_store_members_ddl(), "{:?}", st.ddl_tables);
        }

        probe.reset_counts();
        commit_with_monotonic_read_markers(
            &store,
            &owner,
            &[],
            &[rm_op("human:alice", DEFAULT_HUMAN_PRINCIPAL, 7)],
            CommitMeta::default(),
        )
        .unwrap();
        {
            let st = probe.state.lock().unwrap();
            assert_eq!(st.store_members_reads(), 1);
            assert!(!st.has_store_members_ddl(), "{:?}", st.ddl_tables);
        }
    }

    // 2. Unreadable store_members with store:meta unset fails closed across every fallback path.
    let (probe, store) = TenancyProbeBackend::new(false);
    put(
        &store,
        &alice,
        "post-err-1",
        &["message", "channel:main"],
        json!({ "body": "root", "channel": "main", "created_at": 1_700_000_000_000i64 }),
    );
    let reg = full_audit_registry(&store);
    let seq_before = store.head_seq().unwrap();

    for fault in ["permission denied: store_members restricted", "backend storage unavailable"] {
        probe.set_err(Some(fault), Some(fault));
        probe.reset_counts();

        let c_err = consolidate_main_channel(&store).unwrap_err();
        assert!(
            matches!(&c_err, CommitError::Backend(msg) if msg.contains(fault)),
            "{c_err:?}"
        );
        for caller in [&owner, &alice] {
            let r_err = reply_in_store(
                &store,
                caller,
                ReplyReq { body: "must fail".into(), ..Default::default() },
            )
            .unwrap_err();
            assert!(
                matches!(&r_err, impromptu_swarm::StoreError::Internal(msg) if msg.contains(fault)),
                "caller={}: {r_err:?}",
                caller.principal
            );
        }
        let f_err = fork_conversation(
            &store,
            &owner,
            ForkReq { parent_id: "post-err-1".into(), ..Default::default() },
        )
        .unwrap_err();
        assert!(
            matches!(&f_err, impromptu_swarm::StoreError::Internal(msg) if msg.contains(fault)),
            "{f_err:?}"
        );
        let m_err =
            migrate_store_graph_with_registry(&store, &owner, StoreMigrateReq::default(), &reg)
                .unwrap_err();
        assert!(m_err.contains(fault), "{m_err}");
        let rm_err = commit_with_monotonic_read_markers(
            &store,
            &owner,
            &[],
            &[rm_op("human:alice", DEFAULT_HUMAN_PRINCIPAL, 9)],
            CommitMeta::default(),
        )
        .unwrap_err();
        assert!(
            matches!(&rm_err, CommitError::Backend(msg) if msg.contains(fault)),
            "{rm_err:?}"
        );
        assert!(probe.state.lock().unwrap().ddl_tables.is_empty());
        assert_eq!(store.head_seq().unwrap(), seq_before, "no fallback writes allowed");
    }

    // Strict-first fast paths still succeed with 0 probes even when store_members is denied.
    probe.reset_counts();
    reply_in_store(
        &store,
        &alice,
        ReplyReq {
            body: "explicit target".into(),
            to: vec!["human:bob".into()],
            ..Default::default()
        },
    )
    .unwrap();
    commit_with_monotonic_read_markers(
        &store,
        &alice,
        &[],
        &[rm_op("human:alice", "human:alice", 11)],
        CommitMeta::default(),
    )
    .unwrap();
    assert_eq!(probe.state.lock().unwrap().store_members_reads(), 0);

    // 3. store:meta multi_user short-circuits with 0 store_members reads when denied.
    store.set_multi_user(true).unwrap();
    probe.reset_counts();
    let r_meta = reply_in_store(
        &store,
        &alice,
        ReplyReq { body: "meta shared".into(), ..Default::default() },
    )
    .unwrap();
    assert_eq!(r_meta.event.target, "human:alice");
    fork_conversation(
        &store,
        &alice,
        ForkReq { parent_id: "post-err-1".into(), ..Default::default() },
    )
    .unwrap();
    consolidate_main_channel(&store.clone().with_caller(alice.clone())).unwrap();
    migrate_store_graph_with_registry(&store, &alice, StoreMigrateReq::default(), &reg).unwrap();
    assert!(matches!(
        reply_in_store(
            &store,
            &owner,
            ReplyReq { body: "denied".into(), ..Default::default() },
        ),
        Err(impromptu_swarm::StoreError::BadRequest(_))
    ));
    assert!(matches!(
        fork_conversation(
            &store,
            &owner,
            ForkReq { parent_id: "post-err-1".into(), ..Default::default() },
        ),
        Err(impromptu_swarm::StoreError::BadRequest(_))
    ));
    assert!(
        migrate_store_graph_with_registry(&store, &owner, StoreMigrateReq::default(), &reg)
            .unwrap_err()
            .contains("permission denied")
    );
    assert!(matches!(
        commit_with_monotonic_read_markers(
            &store,
            &owner,
            &[],
            &[rm_op("human:alice", DEFAULT_HUMAN_PRINCIPAL, 12)],
            CommitMeta::default(),
        ),
        Err(CommitError::PermissionDenied(_))
    ));
    assert_eq!(probe.state.lock().unwrap().store_members_reads(), 0);

    // Hooked store with store:meta multi_user also issues 0 store_members TableQuery probes when
    // TableQuery is denied (allowing canonical caller point-lookups).
    let (h_probe, h_store) = TenancyProbeBackend::new(true);
    h_probe.seed_member("human:alice", "owner", "active");
    h_store.set_multi_user(true).unwrap();
    put(
        &h_store,
        &alice,
        "post-h-1",
        &["message", "channel:main"],
        json!({ "body": "root", "channel": "main", "created_at": 1_700_000_000_000i64 }),
    );
    let h_reg = full_audit_registry(&h_store);
    h_probe.set_err(Some("permission denied: store_members TableQuery denied"), None);
    h_probe.reset_counts();
    let r_h = reply_in_store(
        &h_store,
        &alice,
        ReplyReq {
            body: "threaded".into(),
            thread_id: Some("post-h-1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r_h.event.target, "node:post-h-1");
    consolidate_main_channel(&h_store.clone().with_caller(alice.clone())).unwrap();
    migrate_store_graph_with_registry(&h_store, &alice, StoreMigrateReq::default(), &h_reg)
        .unwrap();
    assert_eq!(h_probe.state.lock().unwrap().store_members_queries, 0);
}
