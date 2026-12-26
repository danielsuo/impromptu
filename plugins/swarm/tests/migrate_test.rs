//! Integration tests for `plugins/swarm`'s idempotent `store_migrate` graph audit & legacy
//! edge/node cleanup migration, coordinated with `plugins/tasks::TaskMigrator` against live
//! `Swarm` (`store.commit.before` + `WakeRouter` + `ReviewGate` + `AttentionCap`) and `TaskDag`
//! hooks.

use impromptu_core::{Context, Event, Input};
use impromptu_store::{
    in_memory_store, Caller, CommitOp, Handle, NodePutReq, Store, StoreRouter,
};
use impromptu_swarm::{
    actor_upsert, configure_swarm_store, is_migration_client_op_id, migrate_store_graph,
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
    impromptu_swarm::register_swarm_schemas_on_store(&locked).unwrap();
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
