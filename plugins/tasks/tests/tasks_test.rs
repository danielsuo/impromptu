//! Comprehensive unit and Store-hook integration tests for `impromptu_tasks`.

use impromptu_core::{Context, Event, Input};
use impromptu_turn::FuncToolExt;
use impromptu_tasks::{
    evaluate_badge, has_tag, is_container_node, now_unix_ms, read_dag_epoch_state,
    read_seq_state, resolve_group_flags, status_of_node, BadgePreset, BadgeScope, BadgeTone,
    BlockedKind, DecisionKind, TaskBadgeConfig, TaskCreateReq, TaskDag, TaskDecideAction,
    TaskDecideReq, TaskDefaultTab, TaskEngine, TaskFreshness, TaskFreshnessConfig, TaskGetReq,
    TaskLinkReq, TaskListReq, TaskListView, TaskMigrateReq, TaskMigrator, TaskOrganizeAction,
    TaskOrganizeApplier, TaskOrganizeConfig, TaskOrganizePlanner, TaskOrganizeReq, TaskReadinessReq,
    TaskStatus, TaskUpdateReq, TasksConfig, Tasks, OrganizeMode, EDGE_KIND_DEPENDS_ON,
    EDGE_KIND_DERIVED_FROM, EDGE_KIND_RELATES_TO, EDGE_KIND_SUBTASK_OF, EDGE_KIND_SUPERSEDED_BY,
    EVENT_CRON_TICK, EVENT_TASK_DECIDED, EVENT_TASK_DONE, EVENT_TASK_FORCE_OVERRIDE,
    EVENT_TASK_GROUPED, EVENT_TASK_NEEDS_DECISION, EVENT_TASK_PROPOSAL_CREATED,
    EVENT_TASK_REOPENED, EVENT_TASK_UNBLOCKED, EVENT_TRACE_TASK_NUDGE, TASKS_DAG_EPOCH_NODE_ID,
    TASKS_MIGRATION_V1_NODE_ID, TASKS_SEQ_NODE_ID, TAG_CANCELLED, TAG_CIRCUIT_OPEN, TAG_MANUAL,
    TAG_PARKED, TAG_SUPERSEDED, TAG_TASK, TAG_TASK_CONTAINER, TAG_TASK_PROPOSAL,
};
use impromptu_store::{
    Caller, CommitError, CommitOp, Handle, MemoryBackend, NodePutReq, Precondition, Store,
    StoreBackend, StoreHooks, TagPredicate,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

fn open_hooked_store_with_roles(
    override_roles: Vec<String>,
) -> (Arc<Store>, Arc<dyn StoreBackend>, Arc<StoreHooks>) {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mut ctx = Context::new();
    ctx.install(&TaskDag::with_override_roles(override_roles))
        .unwrap();
    let hooks = StoreHooks::new("default", backend.clone(), ctx).unwrap();
    let store = Arc::new(Store::from_backend_unhooked(backend.clone()).with_hooks(hooks.clone()));
    (store, backend, hooks)
}

fn open_engine_with_hooks_and_roles(
    override_roles: Vec<String>,
) -> (TaskEngine, Arc<Store>, Arc<dyn StoreBackend>, Arc<StoreHooks>) {
    let (store, backend, hooks) = open_hooked_store_with_roles(override_roles);
    let eng = TaskEngine::new(Arc::clone(&store));
    (eng, store, backend, hooks)
}

fn open_engine_with_hooks() -> (TaskEngine, Arc<Store>, Arc<dyn StoreBackend>, Arc<StoreHooks>) {
    open_engine_with_hooks_and_roles(Vec::new())
}

async fn flush_hooks(hooks: &Arc<StoreHooks>, backend: &Arc<dyn StoreBackend>) {
    hooks.replay_after_cursor(backend).await.unwrap();
}

fn put_edge(store: &Store, caller: &Caller, src: &str, dst: &str, kind: &str) -> Result<(), String> {
    store
        .commit_as(
            caller,
            &[],
            &[CommitOp::PutEdge {
                actor: caller.principal.clone(),
                src: src.to_string(),
                dst: Handle::Node(dst.to_string()),
                kind: Some(kind.to_string()),
            }],
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tokio::test]
async fn task_create_get_list_update_and_derived_from_provenance() {
    let (eng, store, backend, hooks) = open_engine_with_hooks();
    let alice = Caller::human("alice").unwrap();
    let cfg = TasksConfig::default();
    let msg_id = "msg-origin-001";
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some(msg_id.into()),
                tags: vec!["chat_message".into()],
                body: json!({ "text": "Please track tasks" }),
                expected_version: None,
            },
        )
        .unwrap();

    let created = eng
        .create(
            &alice,
            TaskCreateReq {
                id: Some("task-root".into()),
                title: "Ship tasks".into(),
                summary: Some("Full recursive tasks plugin".into()),
                status: Some(TaskStatus::Todo),
                priority: Some(1),
                owner: Some("alice".into()),
                origin_message_id: Some(msg_id.into()),
                acceptance: vec!["DAG tests pass".into()],
                steps: vec!["[~] Implement crate".into(), "[ ] Verify".into()],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(created.task.id, "task-root");
    assert_eq!(created.task.status, TaskStatus::Todo);
    assert_eq!(created.task.priority, 1);

    // Check derived_from edge was written cleanly.
    let origins = store
        .edge_list_kind(Some("task-root"), None, Some(EDGE_KIND_DERIVED_FROM))
        .unwrap();
    assert_eq!(origins.len(), 1);
    assert_eq!(origins[0].dst, format!("node:{msg_id}"));

    // Update status, active_form, and check task_get + task_list.
    let updated = eng
        .update(
            &alice,
            &cfg,
            TaskUpdateReq {
                task_id: "task-root".into(),
                status: Some(TaskStatus::InProgress),
                active_form: Some("Writing tests".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(updated.task.status, TaskStatus::InProgress);
    assert_eq!(updated.task.active_form.as_deref(), Some("Writing tests"));

    let fetched = eng
        .get(TaskGetReq {
            task_id: "task-root".into(),
            include_timeline: Some(true),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(fetched.task.id, "task-root");
    assert_eq!(fetched.derived_from, vec![format!("node:{msg_id}")]);
    assert!(!fetched.timeline.is_empty());

    let listed = eng
        .list(TaskListReq {
            view: Some(TaskListView::Global),
            q: Some("Ship".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(listed.tasks.len(), 1);
    assert_eq!(listed.tasks[0].id, "task-root");
    flush_hooks(&hooks, &backend).await;
}

#[tokio::test]
async fn task_dag_vetoes_subtask_and_depends_on_cycles_and_cross_axis_deadlock() {
    let (eng, store, backend, hooks) = open_engine_with_hooks();
    let caller = Caller::human("alice").unwrap();

    // Create A -> B -> C via subtask_of (C subtask_of B, B subtask_of A).
    eng.create(
        &caller,
        TaskCreateReq {
            id: Some("g-a".into()),
            title: "A".into(),
            ..Default::default()
        },
    )
    .unwrap();
    eng.create(
        &caller,
        TaskCreateReq {
            id: Some("g-b".into()),
            title: "B".into(),
            parent_id: Some("g-a".into()),
            ..Default::default()
        },
    )
    .unwrap();
    eng.create(
        &caller,
        TaskCreateReq {
            id: Some("g-c".into()),
            title: "C".into(),
            parent_id: Some("g-b".into()),
            ..Default::default()
        },
    )
    .unwrap();

    // 1. Subtask cycle: making g-a a subtask_of g-c must fail closed!
    let err = put_edge(&store, &caller, "g-a", "g-c", EDGE_KIND_SUBTASK_OF).unwrap_err();
    assert!(err.contains("cycle") || err.contains("veto") || err.contains("subtask"), "expected cycle veto, got {err}");

    // 2. Cross-axis deadlock: g-c is inside g-a's subtree, so `g-c depends_on g-a` deadlocks!
    let cross_err = put_edge(&store, &caller, "g-c", "g-a", EDGE_KIND_DEPENDS_ON).unwrap_err();
    assert!(
        cross_err.contains("deadlock") || cross_err.contains("ancestor") || cross_err.contains("veto"),
        "expected cross-axis deadlock veto, got {cross_err}"
    );

    // 3. Direct depends_on cycle across siblings.
    eng.create(
        &caller,
        TaskCreateReq {
            id: Some("g-d".into()),
            title: "D".into(),
            ..Default::default()
        },
    )
    .unwrap();
    eng.create(
        &caller,
        TaskCreateReq {
            id: Some("g-e".into()),
            title: "E".into(),
            depends_on: vec!["g-d".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let dep_cycle = put_edge(&store, &caller, "g-d", "g-e", EDGE_KIND_DEPENDS_ON).unwrap_err();
    assert!(dep_cycle.contains("cycle") || dep_cycle.contains("veto"), "{dep_cycle}");
    flush_hooks(&hooks, &backend).await;
}

#[tokio::test]
async fn task_dag_premature_start_and_override_role_force_gate() {
    let (eng, store, backend, hooks) =
        open_engine_with_hooks_and_roles(vec!["role:lead".into()]);
    let human = Caller::human("alice").unwrap();
    let worker = Caller::new("agent:worker1");
    let lead = Caller::new("agent:lead1");
    // Give `agent:lead1` a profile node carrying `role:lead` tag.
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("agent:lead1".into()),
                tags: vec!["agent".into(), "role:lead".into()],
                body: json!({ "role": "lead" }),
                expected_version: None,
            },
        )
        .unwrap();

    eng.create(
        &human,
        TaskCreateReq {
            id: Some("g-dep".into()),
            title: "Prereq".into(),
            ..Default::default()
        },
    )
    .unwrap();
    eng.create(
        &human,
        TaskCreateReq {
            id: Some("g-main".into()),
            title: "Main".into(),
            depends_on: vec!["g-dep".into()],
            ..Default::default()
        },
    )
    .unwrap();

    let cfg = TasksConfig {
        override_roles: vec!["role:lead".into()],
        ..Default::default()
    };

    // Starting g-main without force while g-dep is todo must fail closed!
    let err = eng
        .update(
            &worker,
            &cfg,
            TaskUpdateReq {
                task_id: "g-main".into(),
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(
        err.contains("incomplete") || err.contains("prerequisite") || err.contains("veto") || err.contains("depends_on"),
        "{err}"
    );

    // Worker WITHOUT override_roles passing force=true must ALSO be rejected!
    let force_denied = eng
        .update(
            &worker,
            &cfg,
            TaskUpdateReq {
                task_id: "g-main".into(),
                status: Some(TaskStatus::InProgress),
                force: Some(true),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(
        force_denied.contains("force=true") || force_denied.contains("PermissionDenied"),
        "{force_denied}"
    );

    // Worker forging raw `task.force_override` directly at the Store layer must ALSO be vetoed by TaskDag!
    let forged_err = store
        .commit_as(
            &worker,
            &[],
            &[
                CommitOp::EmitEvent {
                    kind: EVENT_TASK_FORCE_OVERRIDE.into(),
                    target: "g-main".into(),
                    payload: json!({ "task_id": "g-main" }),
                    actor: "agent:worker1".into(),
                },
                CommitOp::PutNode {
                    id: Some("g-main".into()),
                    tags: vec![TAG_TASK.into(), "status:in_progress".into()],
                    owner: "alice".into(),
                    body: json!({ "title": "Main", "status": "in_progress" }),
                },
            ],
        )
        .unwrap_err();
    let forged_msg = format!("{forged_err:?}");
    assert!(
        forged_msg.contains("prerequisite") || forged_msg.contains("veto"),
        "{forged_msg}"
    );

    // Lead WITH role:lead in override_roles may force=true.
    let forced = eng
        .update(
            &lead,
            &cfg,
            TaskUpdateReq {
                task_id: "g-main".into(),
                status: Some(TaskStatus::InProgress),
                force: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(forced.task.status, TaskStatus::InProgress);

    // Verify readiness endpoint accurately reflects dependencies and unblocks_count.
    let rd = eng
        .readiness(TaskReadinessReq {
            task_id: "g-dep".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rd.unblocks_count, 1);

    let rd_main = eng
        .readiness(TaskReadinessReq {
            task_id: "g-main".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(!rd_main.ready);
    assert_eq!(rd_main.blocking.len(), 1);
    assert_eq!(rd_main.blocking[0].node_id, "g-dep");

    flush_hooks(&hooks, &backend).await;
}

#[tokio::test]
async fn task_dag_batched_rollup_and_container_spoof_veto_and_dag_epoch() {
    let (eng, store, backend, hooks) = open_engine_with_hooks();
    let human = Caller::human("alice").unwrap();
    let cfg = TasksConfig::default();

    eng.create(
        &human,
        TaskCreateReq {
            id: Some("g-parent".into()),
            title: "Parent".into(),
            ..Default::default()
        },
    )
    .unwrap();
    eng.create(
        &human,
        TaskCreateReq {
            id: Some("g-c1".into()),
            title: "Child 1".into(),
            parent_id: Some("g-parent".into()),
            ..Default::default()
        },
    )
    .unwrap();
    eng.create(
        &human,
        TaskCreateReq {
            id: Some("g-c2".into()),
            title: "Child 2".into(),
            parent_id: Some("g-parent".into()),
            ..Default::default()
        },
    )
    .unwrap();
    flush_hooks(&hooks, &backend).await;

    // Parent must now be marked as container (`task_container` tag) and dag_epoch bumped!
    let pnode = store.node_get("g-parent").unwrap().unwrap();
    assert!(is_container_node(&pnode));
    let (epoch, _, _) = read_dag_epoch_state(store.node_get(TASKS_DAG_EPOCH_NODE_ID).unwrap().as_ref());
    assert!(epoch >= 1);

    // Container-spoof veto: trying to mark g-parent done while g-c1 & g-c2 are todo must fail closed!
    let spoof_err = eng
        .update(
            &human,
            &cfg,
            TaskUpdateReq {
                task_id: "g-parent".into(),
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(
        spoof_err.contains("child") || spoof_err.contains("container") || spoof_err.contains("non-terminal"),
        "expected container spoof veto, got: {spoof_err}"
    );

    // Complete g-c1 -> parent becomes in_progress (1/2 done).
    eng.update(
        &human,
        &cfg,
        TaskUpdateReq {
            task_id: "g-c1".into(),
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    flush_hooks(&hooks, &backend).await;
    let mid = eng
        .get(TaskGetReq {
            task_id: "g-parent".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(mid.task.status, TaskStatus::InProgress);
    assert_eq!(mid.task.rollup.as_ref().unwrap().leaf_done, 1);
    assert_eq!(mid.task.rollup.as_ref().unwrap().leaf_total, 2);

    // Complete g-c2 -> parent rolls up automatically to done (2/2 done)!
    eng.update(
        &human,
        &cfg,
        TaskUpdateReq {
            task_id: "g-c2".into(),
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    flush_hooks(&hooks, &backend).await;
    let done_parent = eng
        .get(TaskGetReq {
            task_id: "g-parent".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(done_parent.task.status, TaskStatus::Done);
    assert_eq!(done_parent.task.rollup.as_ref().unwrap().leaf_done, 2);

    // Reopening g-c1 automatically reopens g-parent!
    eng.update(
        &human,
        &cfg,
        TaskUpdateReq {
            task_id: "g-c1".into(),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    flush_hooks(&hooks, &backend).await;
    let reopened = eng
        .get(TaskGetReq {
            task_id: "g-parent".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(reopened.task.status, TaskStatus::InProgress);
}

#[tokio::test]
async fn task_decide_open_and_resolve_and_parent_rollup() {
    let (eng, _store, backend, hooks) = open_engine_with_hooks();
    let human = Caller::human("alice").unwrap();

    eng.create(
        &human,
        TaskCreateReq {
            id: Some("g-p".into()),
            title: "Container".into(),
            ..Default::default()
        },
    )
    .unwrap();
    eng.create(
        &human,
        TaskCreateReq {
            id: Some("g-leaf".into()),
            title: "Leaf".into(),
            parent_id: Some("g-p".into()),
            ..Default::default()
        },
    )
    .unwrap();
    flush_hooks(&hooks, &backend).await;

    let opened = eng
        .decide(
            &human,
            TaskDecideReq {
                store: None,
                task_id: "g-leaf".into(),
                action: TaskDecideAction::Open,
                kind: Some(DecisionKind::Choice),
                question: Some("Ship A or B?".into()),
                options: vec!["A".into(), "B".into()],
                decision_id: None,
                answer: None,
                resume_status: None,
                inbox_id: None,
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(opened.task.status, TaskStatus::NeedsDecision);
    assert!(opened.task.decision.is_some());
    flush_hooks(&hooks, &backend).await;

    let parent_after_open = eng
        .get(TaskGetReq {
            task_id: "g-p".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(parent_after_open.task.status, TaskStatus::NeedsDecision);

    let resolved = eng
        .decide(
            &human,
            TaskDecideReq {
                store: None,
                task_id: "g-leaf".into(),
                action: TaskDecideAction::Resolve,
                kind: None,
                question: None,
                options: Vec::new(),
                decision_id: None,
                answer: Some("Go with A".into()),
                resume_status: Some(TaskStatus::InProgress),
                inbox_id: None,
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(resolved.task.status, TaskStatus::InProgress);
    assert!(resolved.task.decision.is_none());
    assert_eq!(resolved.task.decision_history.len(), 1);
    assert_eq!(resolved.task.decision_history[0].answer, "Go with A");
    flush_hooks(&hooks, &backend).await;

    let parent_after_resolve = eng
        .get(TaskGetReq {
            task_id: "g-p".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(parent_after_resolve.task.status, TaskStatus::InProgress);
}

#[tokio::test]
async fn task_link_cas_version_conflict_and_sticky_parent_lock() {
    let (eng, _store, backend, hooks) = open_engine_with_hooks();
    let human = Caller::human("alice").unwrap();

    eng.create(
        &human,
        TaskCreateReq {
            id: Some("g-box".into()),
            title: "Box".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let leaf = eng
        .create(
            &human,
            TaskCreateReq {
                id: Some("g-item".into()),
                title: "Item".into(),
                ..Default::default()
            },
        )
        .unwrap();
    flush_hooks(&hooks, &backend).await;

    // Stale expected_version must fail.
    let conflict = eng
        .link(
            &human,
            TaskLinkReq {
                task_id: "g-item".into(),
                parent_id: Some("g-box".into()),
                expected_version: Some(leaf.task.version + 99),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(
        conflict.contains("version") || conflict.contains("PreconditionFailed"),
        "{conflict}"
    );

    // Matching version + pin_parent sets parent_lock = true.
    let linked = eng
        .link(
            &human,
            TaskLinkReq {
                task_id: "g-item".into(),
                parent_id: Some("g-box".into()),
                pin_parent: Some(true),
                expected_version: Some(leaf.task.version),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(linked.task.parent_lock.is_some());
    flush_hooks(&hooks, &backend).await;
    let item_got = eng
        .get(TaskGetReq {
            task_id: "g-item".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(item_got.ancestors.len(), 1);
    assert_eq!(item_got.ancestors[0].id, "g-box");
}

#[tokio::test]
async fn task_organize_hybrid_clustering_respects_parent_lock_dry_run_and_accept_dismiss() {
    let (eng, store, backend, hooks) = open_engine_with_hooks();
    let human = Caller::human("alice").unwrap();

    // Create 3 closely related standalone tasks sharing tags & scope prefix.
    for idx in 1..=3 {
        eng.create(
            &human,
            TaskCreateReq {
                id: Some(format!("g-cl-{idx}")),
                title: format!("Migrate auth endpoint {idx}"),
                tags: vec!["area:auth".into(), "rust".into()],
                file_scopes: vec!["plugins/auth/src/lib.rs".into()],
                ..Default::default()
            },
        )
        .unwrap();
    }
    // Create 1 pinned standalone task with same tags — must NOT be moved!
    eng.create(
        &human,
        TaskCreateReq {
            id: Some("g-pinned".into()),
            title: "Migrate auth endpoint pinned".into(),
            tags: vec!["area:auth".into(), "rust".into()],
            file_scopes: vec!["plugins/auth/src/lib.rs".into()],
            pin_parent: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    flush_hooks(&hooks, &backend).await;

    // 1. Dry-run must make zero mutations.
    let cfg = TaskOrganizeConfig {
        mode: OrganizeMode::ProposeOnly,
        min_cluster_size: 3,
        propose_threshold: 0.30,
        auto_group_threshold: 0.95,
        ..Default::default()
    };

    let dry = TaskOrganizePlanner::plan(&store, &cfg, now_unix_ms()).unwrap();
    assert!(!dry.clusters.is_empty(), "expected at least one candidate cluster");
    assert!(
        !dry.clusters[0].member_ids.contains(&"g-pinned".to_string()),
        "parent_lock leaf must be excluded from clustering"
    );

    // 2. ProposeOnly apply creates a `task_proposal` node; then accept it!
    let res = TaskOrganizeApplier::handle_tool(
        &store,
        &human,
        &cfg,
        TaskOrganizeReq {
            action: Some(TaskOrganizeAction::Run),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res.created_proposals.len(), 1);
    let prop_id = &res.created_proposals[0];
    let prop_node = store.node_get(prop_id).unwrap().unwrap();
    assert!(prop_node.tags.iter().any(|t| t == TAG_TASK_PROPOSAL));

    let accepted = TaskOrganizeApplier::handle_tool(
        &store,
        &human,
        &cfg,
        TaskOrganizeReq {
            action: Some(TaskOrganizeAction::Accept),
            proposal_id: Some(prop_id.clone()),
            title: Some("Auth migration".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let container_id = accepted.created_containers[0].clone();
    flush_hooks(&hooks, &backend).await;

    // Verify all 3 cluster members now have `ancestors[0].id == container_id`, while `g-pinned` stays standalone!
    for idx in 1..=3 {
        let g = eng
            .get(TaskGetReq {
                task_id: format!("g-cl-{idx}"),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(g.ancestors.len(), 1);
        assert_eq!(g.ancestors[0].id, container_id);
    }
    let pinned = eng
        .get(TaskGetReq {
            task_id: "g-pinned".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(pinned.ancestors.is_empty());

    // 3. Hybrid auto-grouping threshold creates container directly without proposal.
    for idx in 1..=3 {
        eng.create(
            &human,
            TaskCreateReq {
                id: Some(format!("g-auto-{idx}")),
                title: format!("Fix cache bug {idx}"),
                tags: vec!["area:cache".into(), "perf".into()],
                file_scopes: vec!["plugins/store/src/cache.rs".into()],
                ..Default::default()
            },
        )
        .unwrap();
    }
    flush_hooks(&hooks, &backend).await;
    let hybrid_cfg = TaskOrganizeConfig {
        mode: OrganizeMode::Hybrid,
        min_cluster_size: 3,
        auto_group_threshold: 0.30,
        propose_threshold: 0.20,
        ..Default::default()
    };
    let hres = TaskOrganizeApplier::handle_tool(
        &store,
        &human,
        &hybrid_cfg,
        TaskOrganizeReq {
            action: Some(TaskOrganizeAction::Run),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(hres.created_containers.len(), 1);
}

#[tokio::test]
async fn task_badge_presets_scopes_tag_predicates_and_cap() {
    let (eng, store, backend, hooks) = open_engine_with_hooks();
    let human = Caller::human("alice").unwrap();

    eng.create(
        &human,
        TaskCreateReq {
            id: Some("gb-1".into()),
            title: "Need decision 1".into(),
            status: Some(TaskStatus::NeedsDecision),
            tags: vec!["area:ui".into()],
            ..Default::default()
        },
    )
    .unwrap();
    eng.create(
        &human,
        TaskCreateReq {
            id: Some("gb-2".into()),
            title: "Owner blocked".into(),
            status: Some(TaskStatus::Blocked),
            blocked_kind: Some(BlockedKind::Owner),
            tags: vec!["area:ui".into()],
            ..Default::default()
        },
    )
    .unwrap();
    eng.create(
        &human,
        TaskCreateReq {
            id: Some("gb-3".into()),
            title: "Superseded active".into(),
            status: Some(TaskStatus::InProgress),
            tags: vec!["superseded".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let mut gb3 = store.node_get("gb-3").unwrap().unwrap();
    gb3.tags.push("superseded".into());
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("gb-3".into()),
                tags: gb3.tags,
                body: gb3.body,
                expected_version: Some(gb3.version),
            },
        )
        .unwrap();
    // Proposal node
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("gp-1".into()),
                tags: vec![TAG_TASK_PROPOSAL.into(), "status:pending".into()],
                body: json!({
                    "kind": "task_proposal",
                    "proposed_title": "Group UI work",
                    "member_ids": ["gb-1"],
                    "score": 0.7,
                    "status": "pending",
                    "created_at_ms": now_unix_ms()
                }),
                expected_version: None,
            },
        )
        .unwrap();
    flush_hooks(&hooks, &backend).await;

    // Default InProgress badge: gb-3 is superseded -> count = 0 (accent), gb-2 is active blocked -> blocked_count = 1.
    let b_def = evaluate_badge(&store, &TaskBadgeConfig::default()).unwrap();
    assert_eq!(b_def.preset, BadgePreset::InProgress);
    assert_eq!(b_def.count, 0);
    assert_eq!(b_def.in_progress_count, 0);
    assert_eq!(b_def.blocked_count, 1);
    assert!(b_def.hidden);
    assert_eq!(b_def.tone, BadgeTone::Accent);
    assert_eq!(b_def.aria_label, "Tasks");

    // NeedsDecision badge: counts gb-1 (needs_decision) + gb-2 (owner-blocked) + gp-1 (pending proposal) = 3.
    let nd_cfg = TaskBadgeConfig { preset: BadgePreset::NeedsDecision, ..Default::default() };
    let b_nd = evaluate_badge(&store, &nd_cfg).unwrap();
    assert_eq!(b_nd.count, 3);
    assert_eq!(b_nd.display, "3");
    assert_eq!(b_nd.tone, BadgeTone::Warn);

    // Without owner_blocked -> counts gb-1 + gp-1 = 2.
    let cfg_no_ob = TaskBadgeConfig {
        preset: BadgePreset::NeedsDecision,
        include_owner_blocked: false,
        ..Default::default()
    };
    assert_eq!(evaluate_badge(&store, &cfg_no_ob).unwrap().count, 2);

    // Active preset excludes `superseded` by default -> count = 0; with none cleared -> count = 1.
    let mut cfg_act = TaskBadgeConfig {
        preset: BadgePreset::Active,
        ..Default::default()
    };
    assert_eq!(evaluate_badge(&store, &cfg_act).unwrap().count, 0);
    cfg_act.tags = TagPredicate::default();
    assert_eq!(evaluate_badge(&store, &cfg_act).unwrap().count, 1);

    // Cap = 2 formats display as "2+".
    let mut cfg_cap = TaskBadgeConfig {
        preset: BadgePreset::NeedsDecision,
        cap: 2,
        ..Default::default()
    };
    let b_cap = evaluate_badge(&store, &cfg_cap).unwrap();
    assert_eq!(b_cap.count, 3);
    assert_eq!(b_cap.display, "2+");

    // Preset None always yields 0.
    cfg_cap.preset = BadgePreset::None;
    assert_eq!(evaluate_badge(&store, &cfg_cap).unwrap().count, 0);

    // Default InProgress + blocked_count exclude in_review/approved, parked, cancelled, deleted,
    // superseded, and container parents (zero double-counting).
    eng.create(&human, TaskCreateReq { id: Some("gb-ip-parent".into()), title: "IP Parent".into(), ..Default::default() }).unwrap();
    eng.create(&human, TaskCreateReq {
        id: Some("gb-ip-1".into()),
        title: "IP 1".into(),
        parent_id: Some("gb-ip-parent".into()),
        status: Some(TaskStatus::InProgress),
        ..Default::default()
    }).unwrap();
    eng.create(&human, TaskCreateReq { id: Some("gb-blk-parent".into()), title: "Blk Parent".into(), ..Default::default() }).unwrap();
    eng.create(&human, TaskCreateReq {
        id: Some("gb-blk-real".into()),
        title: "Blk Real".into(),
        parent_id: Some("gb-blk-parent".into()),
        status: Some(TaskStatus::Blocked),
        tags: vec![TAG_CIRCUIT_OPEN.into()],
        ..Default::default()
    }).unwrap();
    flush_hooks(&hooks, &backend).await;
    for (id, tags, body) in [
        ("gb-ip-parked", vec![TAG_TASK, "status:in_progress", TAG_PARKED], json!({ "title": "IP Parked", "status": "in_progress" })),
        ("gb-ip-cancel", vec![TAG_TASK, "status:in_progress", TAG_CANCELLED], json!({ "title": "IP Cancel", "status": "in_progress" })),
        ("gb-rev", vec![TAG_TASK, "status:in_review"], json!({ "title": "Rev", "status": "in_review" })),
        ("gb-app", vec![TAG_TASK, "status:approved"], json!({ "title": "App", "status": "approved" })),
        ("gb-blk-parked-tag", vec![TAG_TASK, "status:blocked", TAG_PARKED], json!({ "title": "Blk Parked", "status": "blocked" })),
        ("gb-blk-parked-kind", vec![TAG_TASK, "status:blocked"], json!({ "title": "Blk Parked Kind", "status": "blocked", "blocked_kind": "parked" })),
        ("gb-blk-cancelled", vec![TAG_TASK, "status:blocked", TAG_CANCELLED], json!({ "title": "Blk Cancelled", "status": "blocked" })),
        ("gb-blk-canceled", vec![TAG_TASK, "status:blocked", "canceled"], json!({ "title": "Blk Canceled", "status": "blocked" })),
        ("gb-blk-res-cancel", vec![TAG_TASK, "status:blocked"], json!({ "title": "Blk Res Cancel", "status": "blocked", "resolution": "cancelled" })),
        ("gb-blk-sup", vec![TAG_TASK, "status:blocked", TAG_SUPERSEDED], json!({ "title": "Blk Sup", "status": "blocked" })),
        ("gb-blk-del", vec![TAG_TASK, "status:blocked"], json!({ "title": "Blk Del", "status": "blocked" })),
    ] {
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.into_iter().map(String::from).collect(),
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    }
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::DeleteNode { id: "gb-blk-del".into(), actor: "human:alice".into() }],
        )
        .unwrap();
    let b_filtered = evaluate_badge(&store, &TaskBadgeConfig::default()).unwrap();
    assert_eq!(b_filtered.count, 1, "only gb-ip-1 counts as active in_progress");
    assert_eq!(b_filtered.in_progress_count, 1);
    assert_eq!(b_filtered.display, "1");
    assert!(!b_filtered.hidden);
    assert_eq!(b_filtered.tone, BadgeTone::Accent);
    assert_eq!(b_filtered.aria_label, "Tasks · 1 in progress");
    assert_eq!(b_filtered.blocked_count, 2, "only gb-2 and gb-blk-real count as active blocked");

    // Verify helper exports resolve cleanly.
    assert_eq!(
        status_of_node(&store.node_get("gb-1").unwrap().unwrap()),
        TaskStatus::NeedsDecision
    );
    let _ = (TaskDefaultTab::Auto, BadgeScope::All, TAG_TASK);
}

#[tokio::test]
async fn task_freshness_emits_bounded_nudges_and_respects_cooldown() {
    let (eng, store, backend, hooks) = open_engine_with_hooks();
    let human = Caller::human("alice").unwrap();

    for i in 1..=4 {
        eng.create(
            &human,
            TaskCreateReq {
                id: Some(format!("gf-{i}")),
                title: format!("Stale task {i}"),
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
    }
    flush_hooks(&hooks, &backend).await;

    let freshness_fresh_window = TaskFreshness::new(
        TaskFreshnessConfig {
            enabled: true,
            stale_after_ms: 60_000,
            cooldown_ms: 3_600_000,
            max_nudges_per_sweep: 2,
        },
        Some(Arc::clone(&store)),
    );
    let mut ctx_fresh = Context::new();
    ctx_fresh.install(&freshness_fresh_window).unwrap();
    let out_fresh = ctx_fresh.funcs[0]
        .invoke(
            Input::new(
                "task_freshness",
                Event::new(EVENT_CRON_TICK, json!({ "now_ms": now_unix_ms() + 100 })),
                0,
            ),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        out_fresh
            .emit
            .iter()
            .filter(|e| e.kind == EVENT_TRACE_TASK_NUDGE)
            .count(),
        0,
        "fresh tasks within stale_after_ms must not emit nudges"
    );

    let freshness = TaskFreshness::new(
        TaskFreshnessConfig {
            enabled: true,
            stale_after_ms: 1,
            cooldown_ms: 3_600_000,
            max_nudges_per_sweep: 2,
        },
        Some(Arc::clone(&store)),
    );
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;

    let mut ctx1 = Context::new();
    ctx1.install(&freshness).unwrap();
    let out1 = ctx1.funcs[0]
        .invoke(
            Input::new(
                "task_freshness",
                Event::new(EVENT_CRON_TICK, json!({ "now_ms": now_unix_ms() + 100 })),
                0,
            ),
            None,
        )
        .await
        .unwrap();
    // Strictly bounded to max_nudges_per_sweep = 2!
    let nudges1: Vec<_> = out1
        .emit
        .iter()
        .filter(|e| e.kind == EVENT_TRACE_TASK_NUDGE)
        .collect();
    assert_eq!(nudges1.len(), 2);

    // Also verify Tools & group flags resolve cleanly (matching plugin.toml M1.3 default_enabled=true on task_dag/task_organize).
    let flags = resolve_group_flags(&BTreeMap::new());
    assert!(
        flags.tasks_enabled
            && flags.dag_enabled
            && flags.organize_enabled
            && !flags.freshness_enabled
            && !flags.pulse_enabled
    );
    // Single-owner M3 default: `expose_task_crud == true` exposes all 10 canonical `task_*` tools;
    // explicit `expose_task_crud = false` gates the 5 CRUD/review tools when bridged to an external board.
    let default_plugin = Tasks::with_store(Arc::clone(&store), human.clone(), TasksConfig::default());
    let mut default_ctx = impromptu_core::Context::new();
    default_ctx.install(&default_plugin).unwrap();
    assert_eq!(default_ctx.funcs.iter().filter(|f| f.is_tool()).count(), 10);
    assert!(!default_ctx.funcs.iter().any(|f| f.name == "pulse.collect.tasks"));
    assert!(default_ctx.funcs.iter().any(|f| f.name == "task_create"));
    assert!(default_ctx.funcs.iter().any(|f| f.name == "task_update"));
    assert!(default_ctx.funcs.iter().any(|f| f.name == "task_review"));

    let gated_plugin = Tasks::with_store(
        store,
        human,
        TasksConfig { expose_task_crud: false, ..Default::default() },
    )
    .with_pulse(true);
    let mut gated_ctx = impromptu_core::Context::new();
    gated_ctx.install(&gated_plugin).unwrap();
    assert_eq!(gated_ctx.funcs.iter().filter(|f| f.is_tool()).count(), 5);
    assert!(
        !gated_ctx
            .funcs
            .iter()
            .any(|f| matches!(f.name.as_str(), "task_create" | "task_update" | "task_review"))
    );
    assert!(gated_ctx.funcs.iter().any(|f| f.name == "pulse.collect.tasks" && !f.is_tool()));
    let _ = (
        EVENT_TASK_UNBLOCKED,
        EVENT_TASK_DONE,
        EVENT_TASK_REOPENED,
        EVENT_TASK_NEEDS_DECISION,
        EVENT_TASK_DECIDED,
        EVENT_TASK_GROUPED,
        EVENT_TASK_PROPOSAL_CREATED,
    );
}

#[tokio::test]
async fn task_dag_depth8_last_child_removal_sibling_rollup_and_depends_on_guards() {
    let (eng, store, backend, hooks) = open_engine_with_hooks();
    let human = Caller::human("alice").unwrap();
    let cfg = TasksConfig::default();

    // 1. Depth-8 chain (d1..=d9, 8 subtask_of hops) succeeds; d10 (depth 9 > MAX_TASK_DEPTH = 8) is vetoed.
    for i in 1..=9 {
        let parent = (i > 1).then(|| format!("d{}", i - 1));
        eng.create(
            &human,
            TaskCreateReq {
                id: Some(format!("d{i}")),
                title: format!("Depth {i}"),
                parent_id: parent,
                ..Default::default()
            },
        )
        .unwrap();
    }
    flush_hooks(&hooks, &backend).await;

    let too_deep = eng
        .create(
            &human,
            TaskCreateReq {
                id: Some("d10".into()),
                title: "Depth 10".into(),
                parent_id: Some("d9".into()),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(too_deep.contains("MAX_TASK_DEPTH") || too_deep.contains("depth"), "{too_deep}");

    // Single-commit batched rollup across all 8 ancestors when d9 completes.
    eng.update(
        &human,
        &cfg,
        TaskUpdateReq {
            task_id: "d9".into(),
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    flush_hooks(&hooks, &backend).await;
    let d1 = eng
        .get(TaskGetReq {
            task_id: "d1".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(d1.task.status, TaskStatus::Done);
    assert_eq!(d1.task.rollup.as_ref().unwrap().leaf_done, 1);

    // 2. Last-child removal: unlink d2 from d1 -> d1 reverts from container!
    eng.link(
        &human,
        TaskLinkReq {
            task_id: "d2".into(),
            parent_id: Some(String::new()),
            ..Default::default()
        },
    )
    .unwrap();
    flush_hooks(&hooks, &backend).await;
    let d1_after = eng
        .get(TaskGetReq {
            task_id: "d1".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(!d1_after.task.is_container);
    assert!(d1_after.task.rollup.is_none());

    // 3. needs_decision child + in_progress sibling -> parent rolls up to needs_decision with
    //    rollup.live == true and active_leaves >= 1; badge counts ONLY the leaf child (1, never 2).
    eng.create(
        &human,
        TaskCreateReq {
            id: Some("sib-p".into()),
            title: "Sibling Parent".into(),
            ..Default::default()
        },
    )
    .unwrap();
    eng.create(
        &human,
        TaskCreateReq {
            id: Some("sib-nd".into()),
            title: "Needs Decision Child".into(),
            parent_id: Some("sib-p".into()),
            status: Some(TaskStatus::NeedsDecision),
            ..Default::default()
        },
    )
    .unwrap();
    eng.create(
        &human,
        TaskCreateReq {
            id: Some("sib-ip".into()),
            title: "In Progress Sibling".into(),
            parent_id: Some("sib-p".into()),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    flush_hooks(&hooks, &backend).await;

    let sib_p = eng
        .get(TaskGetReq {
            task_id: "sib-p".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(sib_p.task.status, TaskStatus::NeedsDecision);
    let r = sib_p.task.rollup.as_ref().unwrap();
    assert!(r.live);
    assert!(r.active_leaves >= 1);
    assert_eq!(r.leaf_counts.get("needs_decision").copied().unwrap_or(0), 1);

    let nd_cfg = TaskBadgeConfig {
        include_proposals: false,
        tags: TagPredicate {
            none: vec!["superseded".into()],
            ..Default::default()
        },
        ..Default::default()
    };
    let badge_sib = evaluate_badge(&store, &nd_cfg).unwrap();
    assert_eq!(badge_sib.count, 1, "parent + child must never double-count");

    // 4. depends_on completion preserves needs_decision and parked dependents, while
    //    blocked_kind=dependency without parked/circuit-open auto-transitions to todo.
    eng.create(
        &human,
        TaskCreateReq {
            id: Some("dep-src".into()),
            title: "Prereq".into(),
            ..Default::default()
        },
    )
    .unwrap();
    eng.create(
        &human,
        TaskCreateReq {
            id: Some("dep-auto".into()),
            title: "Auto Unblock".into(),
            status: Some(TaskStatus::Blocked),
            blocked_kind: Some(BlockedKind::Dependency),
            depends_on: vec!["dep-src".into()],
            ..Default::default()
        },
    )
    .unwrap();
    eng.create(
        &human,
        TaskCreateReq {
            id: Some("dep-nd".into()),
            title: "Preserve NeedsDecision".into(),
            status: Some(TaskStatus::NeedsDecision),
            depends_on: vec!["dep-src".into()],
            ..Default::default()
        },
    )
    .unwrap();
    eng.create(
        &human,
        TaskCreateReq {
            id: Some("dep-parked".into()),
            title: "Preserve Parked".into(),
            status: Some(TaskStatus::Blocked),
            blocked_kind: Some(BlockedKind::Dependency),
            depends_on: vec!["dep-src".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let mut parked_node = store.node_get("dep-parked").unwrap().unwrap();
    parked_node.tags.push("parked".into());
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("dep-parked".into()),
                tags: parked_node.tags,
                body: parked_node.body,
                expected_version: Some(parked_node.version),
            },
        )
        .unwrap();
    flush_hooks(&hooks, &backend).await;

    eng.update(
        &human,
        &cfg,
        TaskUpdateReq {
            task_id: "dep-src".into(),
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    flush_hooks(&hooks, &backend).await;

    assert_eq!(
        eng.get(TaskGetReq { task_id: "dep-auto".into(), ..Default::default() })
            .unwrap()
            .task
            .status,
        TaskStatus::Todo
    );
    assert_eq!(
        eng.get(TaskGetReq { task_id: "dep-nd".into(), ..Default::default() })
            .unwrap()
            .task
            .status,
        TaskStatus::NeedsDecision
    );
    assert_eq!(
        eng.get(TaskGetReq { task_id: "dep-parked".into(), ..Default::default() })
            .unwrap()
            .task
            .status,
        TaskStatus::Blocked
    );

    // 5. pending_cl / submitted_cl serde aliases deserialize into pending_change / submitted_change.
    let aliased_create: TaskCreateReq = serde_json::from_value(json!({
        "title": "Aliased",
        "pending_cl": 12345,
        "submitted_cl": 67890
    }))
    .unwrap();
    assert_eq!(aliased_create.pending_change, Some(json!(12345)));
    assert_eq!(aliased_create.submitted_change, Some(json!(67890)));

    let aliased_update: TaskUpdateReq = serde_json::from_value(json!({
        "task_id": "dep-auto",
        "pending_cl": "cl/111",
        "submitted_cl": "cl/222"
    }))
    .unwrap();
    assert_eq!(aliased_update.pending_change, Some(json!("cl/111")));
    assert_eq!(aliased_update.submitted_change, Some(json!("cl/222")));
}

#[tokio::test]
async fn task_concurrent_cas_and_over_500_tasks_cursor_scan() {
    let (eng, store, backend, hooks) = open_engine_with_hooks();
    let human = Caller::human("alice").unwrap();

    // 1. Seed 505 tasks (> 500 StoreRead::Nodes clamp) via batched Store commits.
    let mut ops = Vec::new();
    for i in 1..=505 {
        let (status, tags) = if i <= 2 {
            ("needs_decision", vec![TAG_TASK.to_string(), "status:needs_decision".to_string()])
        } else if i == 3 {
            ("done", vec![TAG_TASK.to_string(), "status:done".to_string()])
        } else {
            ("todo", vec![TAG_TASK.to_string(), "status:todo".to_string()])
        };
        ops.push(CommitOp::PutNode {
            id: Some(format!("bulk-{i:04}")),
            tags,
            owner: "human:alice".into(),
            body: json!({ "title": format!("Bulk {i}"), "status": status, "priority": 2 }),
        });
    }
    store.commit_as(&human, &[], &ops).unwrap();

    // Evaluate badge & list over > 500 tasks without truncation.
    let b_nd = evaluate_badge(
        &store,
        &TaskBadgeConfig { preset: BadgePreset::NeedsDecision, ..Default::default() },
    )
    .unwrap();
    assert_eq!(b_nd.count, 2);

    let b_open_cfg = TaskBadgeConfig {
        preset: BadgePreset::Open,
        ..Default::default()
    };
    assert_eq!(evaluate_badge(&store, &b_open_cfg).unwrap().count, 504);

    let b_custom_cfg = TaskBadgeConfig {
        preset: BadgePreset::Custom,
        statuses: vec![TaskStatus::Done],
        ..Default::default()
    };
    assert_eq!(evaluate_badge(&store, &b_custom_cfg).unwrap().count, 1);

    let b_attn_cfg = TaskBadgeConfig {
        preset: BadgePreset::Attention,
        ..Default::default()
    };
    assert_eq!(evaluate_badge(&store, &b_attn_cfg).unwrap().count, 2);

    let listed = eng
        .list(TaskListReq {
            view: Some(TaskListView::Global),
            limit: Some(600),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(listed.total, 504);

    // 2. Concurrent dag_epoch CAS race + cycle veto:
    //    Two threads attempt A -> B and B -> A simultaneously; one must succeed and the loser
    //    must hit CAS retry + cycle veto!
    eng.create(&human, TaskCreateReq { id: Some("race-a".into()), title: "Race A".into(), ..Default::default() }).unwrap();
    eng.create(&human, TaskCreateReq { id: Some("race-b".into()), title: "Race B".into(), ..Default::default() }).unwrap();

    // Explicit stale dag_epoch precondition check fails with PreconditionFailed.
    let cur_epoch_ver = store
        .node_get(TASKS_DAG_EPOCH_NODE_ID)
        .unwrap()
        .map_or(0, |n| n.version);
    let stale_res = store.commit_as(
        &human,
        &[Precondition::NodeVersion {
            id: TASKS_DAG_EPOCH_NODE_ID.into(),
            expected: cur_epoch_ver + 99,
        }],
        &[CommitOp::PutNode {
            id: Some("race-stale".into()),
            tags: vec![TAG_TASK.into(), "status:todo".into()],
            owner: "human:alice".into(),
            body: json!({ "title": "Stale", "status": "todo" }),
        }],
    );
    assert!(matches!(stale_res, Err(CommitError::PreconditionFailed(_))));

    let e1 = eng.clone();
    let e2 = eng.clone();
    let h1 = human.clone();
    let h2 = human.clone();
    let t1 = std::thread::spawn(move || {
        e1.link(
            &h1,
            TaskLinkReq {
                task_id: "race-a".into(),
                add_depends_on: vec!["race-b".into()],
                ..Default::default()
            },
        )
    });
    let t2 = std::thread::spawn(move || {
        e2.link(
            &h2,
            TaskLinkReq {
                task_id: "race-b".into(),
                add_depends_on: vec!["race-a".into()],
                ..Default::default()
            },
        )
    });
    let r1 = t1.join().unwrap();
    let r2 = t2.join().unwrap();
    assert!(
        (r1.is_ok() && r2.is_err()) || (r1.is_err() && r2.is_ok()),
        "exactly one racing edge must succeed and the other must fail cycle veto: r1={r1:?}, r2={r2:?}"
    );
    flush_hooks(&hooks, &backend).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r1_regression_container_decide_rollup_guards_and_unparent_unblock() {
    let (store, backend, hooks) = open_hooked_store_with_roles(Vec::new());
    let human = Caller::human("alice").unwrap();
    let agent = Caller::agent("w1").unwrap();
    let cfg = TasksConfig::default();
    let eng = TaskEngine::new(Arc::clone(&store));

    // 1. Container task_decide(Open/Resolve) refreshes container rollup.own_decision & status,
    //    descendant_decisions excludes own decision, and all-Archived children resolve to Archived.
    eng.create(&human, TaskCreateReq { id: Some("cp".into()), title: "Container".into(), ..Default::default() }).unwrap();
    eng.create(&human, TaskCreateReq { id: Some("cc".into()), title: "Child".into(), parent_id: Some("cp".into()), ..Default::default() }).unwrap();
    flush_hooks(&hooks, &backend).await;

    let open_p = eng.decide(&human, TaskDecideReq {
        store: None,
        task_id: "cp".into(),
        action: TaskDecideAction::Open,
        kind: None,
        question: Some("Approve container?".into()),
        options: Vec::new(),
        decision_id: None,
        answer: None,
        resume_status: None,
        expected_version: None,
        inbox_id: None,
    }).unwrap();
    assert_eq!(open_p.task.status, TaskStatus::NeedsDecision);
    flush_hooks(&hooks, &backend).await;

    let got_p = eng.get(TaskGetReq { task_id: "cp".into(), ..Default::default() }).unwrap();
    let r = got_p.task.rollup.as_ref().expect("container rollup");
    assert!(r.own_decision);
    assert_eq!(r.descendant_decisions, 0, "own_decision must not be counted in descendant_decisions");

    // Archive child while container has own decision, then resolve container decision -> Archived.
    eng.update(&human, &cfg, TaskUpdateReq { task_id: "cc".into(), status: Some(TaskStatus::Archived), ..Default::default() }).unwrap();
    flush_hooks(&hooks, &backend).await;
    let res_p = eng.decide(&human, TaskDecideReq {
        store: None,
        task_id: "cp".into(),
        action: TaskDecideAction::Resolve,
        kind: None,
        question: None,
        options: Vec::new(),
        decision_id: None,
        answer: Some("Ship".into()),
        resume_status: Some(TaskStatus::InProgress),
        expected_version: None,
        inbox_id: None,
    }).unwrap();
    assert_eq!(res_p.task.status, TaskStatus::Archived);
    flush_hooks(&hooks, &backend).await;
    let got_p2 = eng.get(TaskGetReq { task_id: "cp".into(), ..Default::default() }).unwrap();
    assert!(!got_p2.task.rollup.as_ref().unwrap().own_decision);

    // 2. Leaf task_decide(Resolve) with unresolved depends_on prerequisite moves to Blocked(Dependency).
    eng.create(&human, TaskCreateReq { id: Some("pre".into()), title: "Pre".into(), ..Default::default() }).unwrap();
    eng.create(&human, TaskCreateReq { id: Some("leaf".into()), title: "Leaf".into(), depends_on: vec!["pre".into()], ..Default::default() }).unwrap();
    eng.decide(&human, TaskDecideReq {
        store: None,
        task_id: "leaf".into(),
        action: TaskDecideAction::Open,
        kind: None,
        question: Some("Which impl?".into()),
        options: Vec::new(),
        decision_id: None,
        answer: None,
        resume_status: Some(TaskStatus::InProgress),
        expected_version: None,
        inbox_id: None,
    }).unwrap();
    let res_leaf = eng.decide(&human, TaskDecideReq {
        store: None,
        task_id: "leaf".into(),
        action: TaskDecideAction::Resolve,
        kind: None,
        question: None,
        options: Vec::new(),
        decision_id: None,
        answer: Some("A".into()),
        resume_status: None,
        expected_version: None,
        inbox_id: None,
    }).unwrap();
    assert_eq!(res_leaf.task.status, TaskStatus::Blocked);
    assert_eq!(res_leaf.task.blocked_kind, Some(BlockedKind::Dependency));

    // 3. Open-decision bypass guards on task_update & tag/body mismatch veto & full-tags preservation.
    eng.create(&human, TaskCreateReq {
        id: Some("dec-g".into()),
        title: "Dec Guard".into(),
        priority: Some(1),
        channel: Some("impromptu".into()),
        tags: vec!["rust".into()],
        ..Default::default()
    }).unwrap();
    // Preserve managed tags across full tags replacement.
    let tagged = eng.update(&human, &cfg, TaskUpdateReq {
        task_id: "dec-g".into(),
        tags: Some(vec!["ui".into()]),
        ..Default::default()
    }).unwrap();
    assert!(tagged.task.tags.contains(&"priority:1".to_string()));
    assert!(tagged.task.tags.contains(&"channel:impromptu".to_string()));
    assert!(tagged.task.tags.contains(&"ui".to_string()));
    assert!(!tagged.task.tags.contains(&"rust".to_string()));

    eng.decide(&human, TaskDecideReq {
        store: None,
        task_id: "dec-g".into(),
        action: TaskDecideAction::Open,
        kind: None,
        question: Some("Pick one?".into()),
        options: Vec::new(),
        decision_id: None,
        answer: None,
        resume_status: None,
        expected_version: None,
        inbox_id: None,
    }).unwrap();
    assert!(eng.update(&human, &cfg, TaskUpdateReq {
        task_id: "dec-g".into(),
        status: Some(TaskStatus::InProgress),
        ..Default::default()
    }).is_err());
    assert!(eng.update(&agent, &cfg, TaskUpdateReq {
        task_id: "dec-g".into(),
        claim_if_unassigned: Some(true),
        ..Default::default()
    }).is_err());
    // Archiving clears open decision cleanly.
    let arch = eng.update(&human, &cfg, TaskUpdateReq {
        task_id: "dec-g".into(),
        status: Some(TaskStatus::Archived),
        ..Default::default()
    }).unwrap();
    assert!(arch.task.decision.is_none());

    // Raw tag/body status mismatch veto & non-store body.rollup mutation veto.
    assert!(store.node_put(&human, NodePutReq {
        id: Some("mismatch".into()),
        tags: vec![TAG_TASK.into(), "status:todo".into()],
        body: json!({ "title": "Mismatch", "status": "done" }),
        expected_version: None,
    }).is_err());
    assert!(store.node_put(&human, NodePutReq {
        id: Some("spoof-r".into()),
        tags: vec![TAG_TASK.into(), "status:todo".into()],
        body: json!({ "title": "Spoof", "status": "todo", "rollup": { "live": true } }),
        expected_version: None,
    }).is_err());

    // 4. Leaf blocked(owner) gains child blocked(owner) -> container clears blocked_kind, badge = 1,
    //    and detaching child from blocked parent auto-unblocks child when its own prereqs are done.
    eng.create(&human, TaskCreateReq {
        id: Some("own-p".into()),
        title: "Owner P".into(),
        status: Some(TaskStatus::Blocked),
        blocked_kind: Some(BlockedKind::Owner),
        blocked_reason: Some("waiting".into()),
        ..Default::default()
    }).unwrap();
    eng.create(&human, TaskCreateReq {
        id: Some("own-c".into()),
        title: "Owner C".into(),
        parent_id: Some("own-p".into()),
        status: Some(TaskStatus::Blocked),
        blocked_kind: Some(BlockedKind::Owner),
        ..Default::default()
    }).unwrap();
    flush_hooks(&hooks, &backend).await;
    let p_after = eng.get(TaskGetReq { task_id: "own-p".into(), ..Default::default() }).unwrap();
    assert_eq!(p_after.task.blocked_kind, None);
    assert_eq!(p_after.task.blocked_reason, None);
    let badge_now = evaluate_badge(
        &store,
        &TaskBadgeConfig { preset: BadgePreset::NeedsDecision, ..Default::default() },
    )
    .unwrap();
    assert_eq!(badge_now.count, 1);
    assert_eq!(badge_now.blocked_count, 2, "leaf (dependency) + own-c (owner); own-p container excluded");

    // Ancestor unblock + detach auto-unblock:
    eng.create(&human, TaskCreateReq { id: Some("blk-pre".into()), title: "Blk Pre".into(), ..Default::default() }).unwrap();
    eng.create(&human, TaskCreateReq { id: Some("anc-p".into()), title: "Anc P".into(), depends_on: vec!["blk-pre".into()], ..Default::default() }).unwrap();
    eng.create(&human, TaskCreateReq {
        id: Some("anc-c".into()),
        title: "Anc C".into(),
        parent_id: Some("anc-p".into()),
        status: Some(TaskStatus::Blocked),
        blocked_kind: Some(BlockedKind::Dependency),
        ..Default::default()
    }).unwrap();
    flush_hooks(&hooks, &backend).await;
    assert!(eng.readiness(TaskReadinessReq { task_id: "blk-pre".into(), ..Default::default() }).unwrap().unblocks_count >= 2);
    // Detach anc-c from anc-p (`parent_id: Some("")`) -> anc-c auto-unblocks to Todo.
    eng.link(&human, TaskLinkReq { task_id: "anc-c".into(), parent_id: Some(String::new()), ..Default::default() }).unwrap();
    flush_hooks(&hooks, &backend).await;
    let anc_c = eng.get(TaskGetReq { task_id: "anc-c".into(), ..Default::default() }).unwrap();
    assert_eq!(anc_c.task.status, TaskStatus::Todo);

    // 5. UTF-8 safe status_tags_in + TaskFreshnessConfig validation.
    assert!(impromptu_tasks::status_tags_in(&["🚀emoji".to_string()]).is_empty());
    assert!(TaskFreshnessConfig::from_value(&json!({ "stale_after_ms": 1 })).is_err());

    flush_hooks(&hooks, &backend).await;
}

#[test]
fn r1_regression_organize_proposal_id_collision_and_empty_accept_and_legacy_cl_alias() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let store = Arc::new(Store::from_backend_unhooked(backend));
    let human = Caller::human("alice").unwrap();
    let cfg = TasksConfig::default();
    let eng = TaskEngine::new(Arc::clone(&store));

    // Create 2 medium-similarity clusters to form 2 proposals, dismiss #1, create another -> no ID collision.
    for (id, title, area) in [
        ("m1", "Alpha parser token error", "area:parser"),
        ("m2", "Alpha parser lexer drift", "area:parser"),
        ("m3", "Zeta socket timeout spike", "area:net"),
        ("m4", "Zeta socket backlog issue", "area:net"),
    ] {
        eng.create(&human, TaskCreateReq {
            id: Some(id.into()),
            title: title.into(),
            tags: vec![area.into()],
            ..Default::default()
        }).unwrap();
    }
    let ocfg = TaskOrganizeConfig {
        mode: OrganizeMode::ProposeOnly,
        min_cluster_size: 2,
        propose_threshold: 0.35,
        auto_group_threshold: 0.99,
        max_open_proposals: 10,
        ..Default::default()
    };
    let plan = TaskOrganizePlanner::plan(&store, &ocfg, 1_000_000).unwrap();
    let resp1 = TaskOrganizeApplier::apply(&store, &human, &ocfg, &plan, 1_000_000).unwrap();
    assert_eq!(resp1.created_proposals.len(), 2);
    // Dismiss proposal #1, then run again at same timestamp -> must not overwrite proposal #2.
    TaskOrganizeApplier::handle_tool(&store, &human, &ocfg, TaskOrganizeReq {
        action: Some(TaskOrganizeAction::Dismiss),
        proposal_id: Some(resp1.created_proposals[0].clone()),
        ..Default::default()
    }).unwrap();
    let plan2 = TaskOrganizePlanner::plan(&store, &ocfg, 1_000_000).unwrap();
    let resp2 = TaskOrganizeApplier::apply(&store, &human, &ocfg, &plan2, 1_000_000).unwrap();
    assert!(!resp2.created_proposals.contains(&resp1.created_proposals[1]));
    assert!(store.node_get(&resp1.created_proposals[1]).unwrap().is_some());

    // Parent m1 & m2 manually -> accepting proposal #1 (Wait: pick remaining proposal on m3/m4 after parenting m3/m4) errors instead of creating orphan container.
    eng.create(&human, TaskCreateReq { id: Some("par".into()), title: "Parent".into(), ..Default::default() }).unwrap();
    eng.link(&human, TaskLinkReq { task_id: "m3".into(), parent_id: Some("par".into()), ..Default::default() }).unwrap();
    eng.link(&human, TaskLinkReq { task_id: "m4".into(), parent_id: Some("par".into()), ..Default::default() }).unwrap();
    let err = TaskOrganizeApplier::handle_tool(&store, &human, &ocfg, TaskOrganizeReq {
        action: Some(TaskOrganizeAction::Accept),
        proposal_id: Some(resp1.created_proposals[1].clone()),
        ..Default::default()
    }).unwrap_err();
    assert!(err.contains("no eligible unparented tasks remain"), "{err}");

    // Legacy pending_cl / submitted_cl fallback + clear via update.
    store.node_put(&human, NodePutReq {
        id: Some("leg-cl".into()),
        tags: vec![TAG_TASK.into(), "status:todo".into(), TAG_CIRCUIT_OPEN.into()],
        body: json!({
            "title": "Legacy CL",
            "status": "todo",
            "pending_cl": 123456,
            "submitted_cl": 789012,
        }),
        expected_version: None,
    }).unwrap();
    let got_cl = eng.get(TaskGetReq { task_id: "leg-cl".into(), ..Default::default() }).unwrap();
    assert_eq!(got_cl.task.pending_change, Some(json!(123456)));
    assert_eq!(got_cl.task.submitted_change, Some(json!(789012)));
    let cleared = eng.update(&human, &cfg, TaskUpdateReq {
        task_id: "leg-cl".into(),
        pending_change: Some(Value::Null),
        submitted_change: Some(Value::Null),
        ..Default::default()
    }).unwrap();
    assert!(cleared.task.pending_change.is_none());
    assert!(cleared.task.submitted_change.is_none());
}

#[tokio::test]
async fn task_pulse_collect_and_signal_cooperation_zero_pulse_dep() {
    let (eng, store, _backend, _hooks) = open_engine_with_hooks();
    let human = Caller::human("alice").unwrap();
    let cfg = TasksConfig::default();

    // P0 needs_decision task -> tier "urgent", P1 needs_decision -> tier "digest", stale active -> "digest".
    eng.create(&human, TaskCreateReq {
        id: Some("p0-dec".into()),
        title: "P0 Decision".into(),
        priority: Some(0),
        status: Some(TaskStatus::InProgress),
        ..Default::default()
    }).unwrap();
    let p0_open = eng.decide(&human, TaskDecideReq {
        store: None,
        task_id: "p0-dec".into(),
        action: TaskDecideAction::Open,
        kind: Some(DecisionKind::Approval),
        question: Some("Approve prod deploy?".into()),
        options: vec!["yes".into(), "no".into()],
        decision_id: None,
        answer: None,
        resume_status: Some(TaskStatus::InProgress),
        inbox_id: None,
        expected_version: None,
    }).unwrap();
    let p0_dec_id = p0_open.task.decision.as_ref().unwrap().id.clone();

    std::thread::sleep(std::time::Duration::from_millis(2));
    eng.create(&human, TaskCreateReq {
        id: Some("p1-dec".into()),
        title: "P1 Decision".into(),
        priority: Some(1),
        ..Default::default()
    }).unwrap();
    let p1_open = eng.decide(&human, TaskDecideReq {
        store: None,
        task_id: "p1-dec".into(),
        action: TaskDecideAction::Open,
        kind: Some(DecisionKind::Choice),
        question: Some("Pick cache?".into()),
        options: vec![],
        decision_id: None,
        answer: None,
        resume_status: Some(TaskStatus::Todo),
        inbox_id: None,
        expected_version: None,
    }).unwrap();
    let p1_dec = p1_open.task.decision.as_ref().unwrap().clone();
    let stale_t = eng.create(&human, TaskCreateReq {
        id: Some("stale-t".into()),
        title: "Stale active task".into(),
        status: Some(TaskStatus::InProgress),
        ..Default::default()
    }).unwrap();

    // Invoke registered `pulse.collect.tasks` Func directly through Context.
    let plugin = Tasks::with_store(Arc::clone(&store), human.clone(), cfg.clone()).with_pulse(true);
    let mut ctx = Context::new();
    ctx.install(&plugin).unwrap();
    let collect_fn = ctx.funcs.iter().find(|f| f.name == "pulse.collect.tasks").expect("pulse.collect.tasks");
    let out = collect_fn.invoke(
        Input::new("pulse", Event::new("pulse.collect.tasks", json!({
            "since_ms": 0,
            "config": {
                "stale_after_ms": 1,
                "now_ms": stale_t.task.updated_at + 10_000
            }
        })), 1),
        None,
    ).await.unwrap();
    let items = out.value["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "expected p0-dec + p1-dec + stale-t: {items:?}");
    let p0_item = items
        .iter()
        .find(|i| {
            i["dedup_key"]
                .as_str()
                .is_some_and(|k| k.starts_with(&format!("decision:p0-dec:{p0_dec_id}:")))
        })
        .unwrap();
    assert_eq!(p0_item["tier"], "urgent");
    assert_eq!(p0_item["url"], "/?view=tasks&task=p0-dec");
    let p1_item = items
        .iter()
        .find(|i| {
            i["dedup_key"]
                .as_str()
                .is_some_and(|k| k.starts_with(&format!("decision:p1-dec:{}:", p1_dec.id)))
        })
        .unwrap();
    assert_eq!(p1_item["tier"], "digest");
    let stale_item = items.iter().find(|i| i["dedup_key"] == "stale:stale-t").unwrap();
    assert_eq!(stale_item["tier"], "digest");

    // Verify `since_ms` watermark filtering suppresses older items.
    let out_since = collect_fn.invoke(
        Input::new("pulse", Event::new("pulse.collect.tasks", json!({
            "since_ms": p1_dec.requested_at_ms,
            "config": { "stale_after_ms": 1_000_000_000 }
        })), 2),
        None,
    ).await.unwrap();
    let since_items = out_since.value["items"].as_array().unwrap();
    assert!(since_items.iter().all(|i| i["timestamp_ms"].as_i64().unwrap() >= p1_dec.requested_at_ms));
    assert!(!since_items.iter().any(|i| {
        i["dedup_key"]
            .as_str()
            .is_some_and(|k| k.starts_with(&format!("decision:p0-dec:{p0_dec_id}:")))
    }));

    // Verify TaskFreshness sweep emits `pulse.signal` alongside `trace.task_nudge`.
    let fr = TaskFreshness::new(TaskFreshnessConfig {
        enabled: true,
        stale_after_ms: 100,
        cooldown_ms: 10_000,
        max_nudges_per_sweep: 2,
    }, Some(Arc::clone(&store)));
    let evs = fr.sweep_with_now(&store, stale_t.task.updated_at + 500).unwrap();
    assert!(evs.iter().any(|e| e.kind == EVENT_TRACE_TASK_NUDGE));
    assert!(evs.iter().any(|e| e.kind == "pulse.signal" && e.payload["source"] == "tasks" && e.payload["dedup_key"] == "stale:stale-t"));
}

#[tokio::test]
async fn task_migrate_idempotent_wrappers_multi_parent_blocks_cursor_and_cas_retry() {
    // 1. Snapshot with legacy goals, auto-wrappers (0/1/>=2 children), multi-parent step_of,
    //    blocks edges (valid + cyclic), flywheel/audit threads, prose IDs, and >500 nodes.
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let store = Arc::new(Store::from_backend_unhooked(backend.clone()));
    let human = Caller::human("alice").unwrap();
    let lead = Caller::agent("lead").unwrap();

    // Legacy swarm:task_seq HWM = 700
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("swarm:task_seq".into()),
                tags: vec!["state".into()],
                body: json!({ "max_seq": 700 }),
                expected_version: None,
            },
        )
        .unwrap();

    // Verified message node + flywheel activity thread node
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("msg-55".into()),
                tags: vec!["message".into()],
                body: json!({ "text": "Please fix this bug" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("fly-thread-1".into()),
                tags: vec!["message".into(), "flywheel".into()],
                body: json!({ "channel": "imp::flywheel", "text": "flywheel exec" }),
                expected_version: None,
            },
        )
        .unwrap();

    // 0-child goal-auto-orphan -> archived with orphan_wrapper + superseded
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("goal-auto-orphan".into()),
                tags: vec!["goal".into(), "status:active".into()],
                body: json!({ "title": "Orphan auto", "status": "active", "origin_task_id": "task-missing" }),
                expected_version: None,
            },
        )
        .unwrap();

    // 1-child goal-autoh-deadbeef -> collapsed onto surviving task-10
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("task-10".into()),
                tags: vec!["task".into(), "status:todo".into()],
                body: json!({
                    "title": "Single child task",
                    "description": "See msg-55 for context",
                    "status": "todo",
                    "thread_id": "fly-thread-1",
                    "origin_thread_id": "msg-55",
                    "goal_id": "goal-autoh-deadbeef"
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("goal-autoh-deadbeef".into()),
                tags: vec!["goal".into(), "status:active".into(), "area:ui".into()],
                body: json!({
                    "title": "Single wrapper",
                    "summary": "Clean full summary from wrapper",
                    "status": "active",
                    "origin_task_id": "task-10"
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .edge_put_kind(&lead, "task-10", &Handle::Node("goal-autoh-deadbeef".into()), "step_of")
        .unwrap();
    store
        .edge_put_kind(&lead, "goal-autoh-deadbeef", &Handle::Node("msg-55".into()), "derived_from")
        .unwrap();

    // >=2-child goal-auto-arc -> promoted to real container task with rollup (both children done -> done)
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("goal-auto-arc".into()),
                tags: vec!["goal".into(), "status:active".into()],
                body: json!({ "title": "Multi-step arc", "status": "active" }),
                expected_version: None,
            },
        )
        .unwrap();
    for tid in ["task-20", "task-21"] {
        store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some(tid.into()),
                    tags: vec!["task".into(), "status:done".into()],
                    body: json!({ "title": tid, "status": "done" }),
                    expected_version: None,
                },
            )
            .unwrap();
        store
            .edge_put_kind(&lead, tid, &Handle::Node("goal-auto-arc".into()), "step_of")
            .unwrap();
    }

    // Named manual goals: waiting_on_human -> needs_decision, shipped -> done, childless active -> todo + manual,
    // plus multi-parent step_of & blocks edges.
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("goal-human-dec".into()),
                tags: vec!["goal".into(), "status:waiting_on_human".into()],
                body: json!({ "title": "Pick database?", "status": "waiting_on_human" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("goal-shipped".into()),
                tags: vec!["goal".into(), "status:shipped".into()],
                body: json!({ "title": "Shipped goal", "status": "shipped" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("goal-manual-leaf".into()),
                tags: vec!["goal".into(), "status:active".into()],
                body: json!({ "title": "Standalone personal goal", "status": "active" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("goal-p1".into()),
                tags: vec!["goal".into(), "status:active".into()],
                body: json!({ "title": "Primary parent", "status": "active" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("goal-p2".into()),
                tags: vec!["goal".into(), "status:active".into()],
                body: json!({ "title": "Secondary parent", "status": "active" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("task-30".into()),
                tags: vec!["task".into(), "status:todo".into()],
                body: json!({ "title": "Multi-parent child", "status": "todo", "goal_id": "goal-p2" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .edge_put_kind(&lead, "task-30", &Handle::Node("goal-p1".into()), "step_of")
        .unwrap();
    store
        .edge_put_kind(&lead, "task-30", &Handle::Node("goal-p2".into()), "step_of")
        .unwrap();
    // Valid blocks: task-20 blocks task-30 -> task-30 depends_on task-20
    store
        .edge_put_kind(&lead, "task-20", &Handle::Node("task-30".into()), "blocks")
        .unwrap();
    // Cyclic blocks: task-30 blocks task-20 -> converted to relates_to + conflict
    store
        .edge_put_kind(&lead, "task-30", &Handle::Node("task-20".into()), "blocks")
        .unwrap();

    // > 500 nodes to test cursor pagination past StoreRead::Nodes's 500 clamp.
    for i in 100..625 {
        store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some(format!("task-{i}")),
                    tags: vec!["task".into(), "status:done".into()],
                    body: json!({ "title": format!("Bulk {i}"), "status": "done" }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    // Dry-run makes 0 mutations while reporting scanned > 500.
    let dry = TaskMigrator::migrate(
        &store,
        &lead,
        TaskMigrateReq { dry_run: Some(true), ..Default::default() },
    )
    .unwrap();
    assert!(dry.dry_run);
    assert!(dry.scanned_nodes >= 530, "scanned={}", dry.scanned_nodes);
    assert!(dry.writes > 0);
    assert!(store.node_get(TASKS_MIGRATION_V1_NODE_ID).unwrap().is_none());

    // Live migration with backfill_prose_origins = true.
    let mig1 = TaskMigrator::migrate(
        &store,
        &lead,
        TaskMigrateReq { dry_run: Some(false), backfill_prose_origins: Some(true), ..Default::default() },
    )
    .unwrap();
    assert!(!mig1.dry_run);
    assert!(!mig1.already_converged);
    assert!(mig1.scanned_nodes >= 530);
    assert!(mig1.max_seq >= 700);
    assert!(mig1.wrappers_archived >= 2);
    assert_eq!(mig1.wrappers_promoted, 1);
    assert!(mig1.conflicts.iter().any(|c| c.kind == "multi_parent_step_of"));
    assert!(mig1.conflicts.iter().any(|c| c.kind == "blocks_cycle_or_cross_axis"));

    // Verify 0-child orphan archived
    let orphan = store.node_get("goal-auto-orphan").unwrap().unwrap();
    assert!(has_tag(&orphan.tags, TAG_SUPERSEDED));
    assert_eq!(status_of_node(&orphan), TaskStatus::Archived);
    assert_eq!(orphan.body["resolution"], json!("orphan_wrapper"));

    // Verify 1-child collapsed onto task-10 + thread_id moved to activity_thread_id + msg-55 provenance copied
    let collapsed = store.node_get("goal-autoh-deadbeef").unwrap().unwrap();
    assert!(has_tag(&collapsed.tags, TAG_SUPERSEDED));
    assert_eq!(collapsed.body["resolution"], json!("superseded"));
    assert!(
        !store
            .edge_list_kind(Some("goal-autoh-deadbeef"), Some("node:task-10"), Some(EDGE_KIND_SUPERSEDED_BY))
            .unwrap()
            .is_empty()
    );
    let t10 = store.node_get("task-10").unwrap().unwrap();
    assert!(has_tag(&t10.tags, "area:ui"));
    assert_eq!(t10.body["summary"], json!("Clean full summary from wrapper"));
    assert_eq!(t10.body["activity_thread_id"], json!("fly-thread-1"));
    assert!(t10.body.get("thread_id").is_none());
    assert_eq!(t10.body["discussion_thread_id"], json!("msg-55"));
    assert!(
        !store
            .edge_list_kind(Some("task-10"), Some("node:msg-55"), Some(EDGE_KIND_DERIVED_FROM))
            .unwrap()
            .is_empty()
    );

    // Verify >=2-child goal-auto-arc promoted to container task and rolled up to done
    let arc = store.node_get("goal-auto-arc").unwrap().unwrap();
    assert!(has_tag(&arc.tags, TAG_TASK));
    assert!(has_tag(&arc.tags, TAG_TASK_CONTAINER));
    assert!(!has_tag(&arc.tags, "goal"));
    assert_eq!(status_of_node(&arc), TaskStatus::Done);
    assert_eq!(arc.body["rollup"]["leaf_done"], json!(2));

    // Verify manual goals converted cleanly
    let dec = store.node_get("goal-human-dec").unwrap().unwrap();
    assert_eq!(status_of_node(&dec), TaskStatus::NeedsDecision);
    assert!(dec.body.get("decision").is_some());
    let shipped = store.node_get("goal-shipped").unwrap().unwrap();
    assert_eq!(status_of_node(&shipped), TaskStatus::Done);
    let manual_leaf = store.node_get("goal-manual-leaf").unwrap().unwrap();
    assert_eq!(status_of_node(&manual_leaf), TaskStatus::Todo);
    assert!(has_tag(&manual_leaf.tags, TAG_MANUAL));

    // Verify multi-parent task-30 kept pinned goal-p2 as subtask_of and preserved goal-p1 as relates_to
    assert!(
        !store
            .edge_list_kind(Some("task-30"), Some("node:goal-p2"), Some(EDGE_KIND_SUBTASK_OF))
            .unwrap()
            .is_empty()
    );
    assert!(
        !store
            .edge_list_kind(Some("task-30"), Some("node:goal-p1"), Some(EDGE_KIND_RELATES_TO))
            .unwrap()
            .is_empty()
    );
    // Verify blocks conversion (task-30 depends_on task-20, cyclic blocks -> task-20 relates_to task-30)
    assert!(
        !store
            .edge_list_kind(Some("task-30"), Some("node:task-20"), Some(EDGE_KIND_DEPENDS_ON))
            .unwrap()
            .is_empty()
    );
    assert!(
        !store
            .edge_list_kind(Some("task-20"), Some("node:task-30"), Some(EDGE_KIND_RELATES_TO))
            .unwrap()
            .is_empty()
    );
    assert!(store.edge_list_kind(None, None, Some("step_of")).unwrap().is_empty());
    assert!(store.edge_list_kind(None, None, Some("blocks")).unwrap().is_empty());

    // Verify tasks:seq >= 700 & tasks:dag_epoch >= 1 & tasks:migration_v1 written
    let seq_node = store.node_get(TASKS_SEQ_NODE_ID).unwrap();
    assert!(read_seq_state(seq_node.as_ref()).0 >= 700);
    let ep_node = store.node_get(TASKS_DAG_EPOCH_NODE_ID).unwrap();
    assert!(read_dag_epoch_state(ep_node.as_ref()).0 >= 1);
    assert!(store.node_get(TASKS_MIGRATION_V1_NODE_ID).unwrap().is_some());

    // 2nd run is 0-diff idempotent!
    let mig2 = TaskMigrator::migrate(&store, &lead, TaskMigrateReq::default()).unwrap();
    assert!(mig2.already_converged);
    assert_eq!(mig2.writes, 0);

    // Install TaskDag hooks & verify CAS retry / clean convergence when run concurrently
    let (_hooked_st, _hb, hooks) = open_hooked_store_with_roles(vec!["role:lead".into()]);
    let _ = hooks;
    let store_conc = Arc::new(Store::from_backend_unhooked(backend));
    let s1 = Arc::clone(&store_conc);
    let s2 = Arc::clone(&store_conc);
    let lead2 = lead.clone();
    // Create a fresh legacy goal and concurrently update another node while migrating
    store_conc
        .node_put(
            &lead,
            NodePutReq {
                id: Some("goal-conc".into()),
                tags: vec!["goal".into(), "status:active".into()],
                body: json!({ "title": "Concurrent", "status": "active" }),
                expected_version: None,
            },
        )
        .unwrap();
    let h1 = tokio::task::spawn_blocking(move || {
        TaskMigrator::migrate(&s1, &lead2, TaskMigrateReq::default())
    });
    let h2 = tokio::task::spawn_blocking(move || {
        for i in 0..5 {
            if let Some(n) = s2.node_get("goal-conc").unwrap() {
                let mut body = n.body.clone();
                body["summary"] = json!(format!("concurrent edit {i}"));
                let _ = s2.commit_as(
                    &human,
                    &[Precondition::NodeVersion { id: "goal-conc".into(), expected: n.version }],
                    &[CommitOp::PutNode {
                        id: Some("goal-conc".into()),
                        tags: n.tags,
                        owner: n.owner,
                        body,
                    }],
                );
            }
        }
    });
    let r1 = h1.await.unwrap().unwrap();
    h2.await.unwrap();
    assert!(!r1.dry_run);
    let final_conc = store_conc.node_get("goal-conc").unwrap().unwrap();
    assert!(has_tag(&final_conc.tags, TAG_TASK));
}

#[test]
fn r1_p1_engine_dag_epoch_decide_container_and_blocked_kind_regressions() {
    let (eng, store, _backend, _hooks) = open_engine_with_hooks_and_roles(vec!["role:lead".into()]);
    let cfg = TasksConfig::default();
    let lead = Caller::agent("lead").unwrap();
    let human = Caller::human("alice").unwrap();

    let ep0 = read_dag_epoch_state(store.node_get(TASKS_DAG_EPOCH_NODE_ID).unwrap().as_ref()).0;

    // 1. create with parent_id and depends_on bumps tasks:dag_epoch monotonically.
    let parent = eng
        .create(
            &lead,
            TaskCreateReq {
                title: "Parent".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    let c_done = eng
        .create(
            &lead,
            TaskCreateReq {
                title: "Done child".into(),
                parent_id: Some(parent.id.clone()),
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    let ep1 = read_dag_epoch_state(store.node_get(TASKS_DAG_EPOCH_NODE_ID).unwrap().as_ref()).0;
    assert!(ep1 > ep0, "parent_id on create must bump dag_epoch: {ep0} -> {ep1}");

    let c_ip = eng
        .create(
            &lead,
            TaskCreateReq {
                title: "Active child".into(),
                parent_id: Some(parent.id.clone()),
                status: Some(TaskStatus::InProgress),
                depends_on: vec![c_done.id.clone()],
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    let ep2 = read_dag_epoch_state(store.node_get(TASKS_DAG_EPOCH_NODE_ID).unwrap().as_ref()).0;
    assert!(ep2 > ep1, "depends_on on create must bump dag_epoch: {ep1} -> {ep2}");

    // 2. task_decide on a container clears blocked_kind/reason & recomputes from children (not resume_status).
    eng.update(
        &lead,
        &cfg,
        TaskUpdateReq {
            task_id: parent.id.clone(),
            blocked_kind: Some(BlockedKind::Owner),
            blocked_reason: Some("awaiting owner".into()),
            ..Default::default()
        },
    )
    .unwrap();
    eng.decide(
        &lead,
        TaskDecideReq {
            store: None,
            task_id: parent.id.clone(),
            action: TaskDecideAction::Open,
            kind: Some(DecisionKind::Approval),
            question: Some("Approve container?".into()),
            options: vec!["yes".into(), "no".into()],
            decision_id: None,
            answer: None,
            resume_status: Some(TaskStatus::Done),
            inbox_id: None,
            expected_version: None,
        },
    )
    .unwrap();
    let decided_parent = eng
        .decide(
            &human,
            TaskDecideReq {
                store: None,
                task_id: parent.id.clone(),
                action: TaskDecideAction::Resolve,
                kind: None,
                question: None,
                options: vec![],
                decision_id: None,
                answer: Some("approved".into()),
                resume_status: Some(TaskStatus::Done),
                inbox_id: None,
                expected_version: None,
            },
        )
        .unwrap()
        .task;
    assert_eq!(decided_parent.status, TaskStatus::InProgress);
    assert!(decided_parent.blocked_kind.is_none());
    assert!(decided_parent.blocked_reason.is_none());

    // 3. Unparenting c_ip via task_link(parent_id="") bumps dag_epoch & recomputes parent back to Done.
    eng.link(
        &lead,
        TaskLinkReq {
            task_id: c_ip.id.clone(),
            parent_id: Some(String::new()),
            ..Default::default()
        },
    )
    .unwrap();
    let ep3 = read_dag_epoch_state(store.node_get(TASKS_DAG_EPOCH_NODE_ID).unwrap().as_ref()).0;
    assert!(ep3 > ep2, "unparent link must bump dag_epoch: {ep2} -> {ep3}");
    let parent_after = eng
        .get(TaskGetReq {
            task_id: parent.id.clone(),
            ..Default::default()
        })
        .unwrap()
        .task;
    assert_eq!(parent_after.status, TaskStatus::Done);

    // 4. Leaf task_decide with unfinished prereq & resume_status=in_progress clamps to blocked(dependency).
    let prereq = eng
        .create(
            &lead,
            TaskCreateReq {
                title: "Prereq todo".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    let leaf = eng
        .create(
            &lead,
            TaskCreateReq {
                title: "Blocked leaf".into(),
                depends_on: vec![prereq.id.clone()],
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    eng.decide(
        &lead,
        TaskDecideReq {
            store: None,
            task_id: leaf.id.clone(),
            action: TaskDecideAction::Open,
            kind: Some(DecisionKind::Question),
            question: Some("Proceed when ready?".into()),
            options: vec![],
            decision_id: None,
            answer: None,
            resume_status: Some(TaskStatus::InProgress),
            inbox_id: None,
            expected_version: None,
        },
    )
    .unwrap();
    let leaf_decided = eng
        .decide(
            &human,
            TaskDecideReq {
                store: None,
                task_id: leaf.id.clone(),
                action: TaskDecideAction::Resolve,
                kind: None,
                question: None,
                options: vec![],
                decision_id: None,
                answer: Some("yes".into()),
                resume_status: Some(TaskStatus::InProgress),
                inbox_id: None,
                expected_version: None,
            },
        )
        .unwrap()
        .task;
    assert_eq!(leaf_decided.status, TaskStatus::Blocked);
    assert_eq!(leaf_decided.blocked_kind, Some(BlockedKind::Dependency));

    // 5. Leaf task_update blocked -> blocked preserves blocked_kind; blocked -> todo clears it.
    let owner_blk = eng
        .update(
            &lead,
            &cfg,
            TaskUpdateReq {
                task_id: prereq.id.clone(),
                status: Some(TaskStatus::Blocked),
                blocked_kind: Some(BlockedKind::Owner),
                blocked_reason: Some("waiting on external".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    assert_eq!(owner_blk.blocked_kind, Some(BlockedKind::Owner));
    let still_blk = eng
        .update(
            &lead,
            &cfg,
            TaskUpdateReq {
                task_id: prereq.id.clone(),
                title: Some("Prereq still blocked".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    assert_eq!(still_blk.blocked_kind, Some(BlockedKind::Owner));
    let unblocked = eng
        .update(
            &lead,
            &cfg,
            TaskUpdateReq {
                task_id: prereq.id.clone(),
                status: Some(TaskStatus::Todo),
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    assert_eq!(unblocked.status, TaskStatus::Todo);
    assert!(unblocked.blocked_kind.is_none());
    assert!(unblocked.blocked_reason.is_none());
}

#[test]
fn r1_p1_migrate_hooked_store_wrapper_edges_resolved_cancelled_and_dry_run_regressions() {
    let (store, backend, _hooks) = open_hooked_store_with_roles(vec!["role:lead".into()]);
    let legacy = Store::from_backend_unhooked(backend);
    let lead = Caller::agent("lead").unwrap();
    let human = Caller::human("alice").unwrap();

    // Thread tagged `channel:imp::flywheel` (without `flywheel` tag or body.channel) must be skipped.
    legacy
        .node_put(
            &lead,
            NodePutReq {
                id: Some("fly-tag-thread".into()),
                tags: vec!["message".into(), "channel:imp::flywheel".into()],
                body: json!({ "text": "audit log" }),
                expected_version: None,
            },
        )
        .unwrap();

    // Manual goal with `origin_task_id` in body MUST NOT be classified as auto-wrapper.
    legacy
        .node_put(
            &human,
            NodePutReq {
                id: Some("goal-manual-origin".into()),
                tags: vec!["goal".into(), "status:active".into()],
                body: json!({ "title": "Manual goal", "status": "active", "origin_task_id": "task-1" }),
                expected_version: None,
            },
        )
        .unwrap();
    legacy
        .node_put(
            &lead,
            NodePutReq {
                id: Some("task-1".into()),
                tags: vec!["task".into(), "status:todo".into()],
                body: json!({ "title": "Manual child", "status": "todo", "goal_id": "goal-manual-origin" }),
                expected_version: None,
            },
        )
        .unwrap();
    legacy
        .edge_put_kind(&lead, "task-1", &Handle::Node("goal-manual-origin".into()), "step_of")
        .unwrap();

    // 1-child auto-wrapper with incoming depends_on, outgoing blocks (safe + unsafe active), and orphan dep.
    legacy
        .node_put(
            &lead,
            NodePutReq {
                id: Some("goal-auto-single".into()),
                tags: vec!["goal".into(), "status:active".into()],
                body: json!({ "title": "Single auto", "status": "active", "origin_task_id": "task-2" }),
                expected_version: None,
            },
        )
        .unwrap();
    for (id, st, desc) in [
        ("task-2", "todo", "Mention fly-tag-thread only"),
        ("task-3", "todo", ""),
        ("task-4", "todo", ""),
        ("task-5", "in_progress", ""),
        ("task-6", "todo", ""),
    ] {
        legacy
            .node_put(
                &lead,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), format!("status:{st}")],
                    body: json!({ "title": id, "status": st, "description": desc }),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    legacy
        .edge_put_kind(&lead, "task-2", &Handle::Node("goal-auto-single".into()), "step_of")
        .unwrap();
    legacy
        .edge_put_kind(&lead, "task-3", &Handle::Node("goal-auto-single".into()), EDGE_KIND_DEPENDS_ON)
        .unwrap();
    legacy
        .edge_put_kind(&lead, "goal-auto-single", &Handle::Node("task-4".into()), "blocks")
        .unwrap();
    legacy
        .edge_put_kind(&lead, "goal-auto-single", &Handle::Node("task-5".into()), "blocks")
        .unwrap();

    // 0-child orphan wrapper with incoming depends_on.
    legacy
        .node_put(
            &lead,
            NodePutReq {
                id: Some("goal-auto-orphan".into()),
                tags: vec!["goal".into(), "status:active".into()],
                body: json!({ "title": "Orphan", "status": "active" }),
                expected_version: None,
            },
        )
        .unwrap();
    legacy
        .edge_put_kind(&lead, "task-6", &Handle::Node("goal-auto-orphan".into()), EDGE_KIND_DEPENDS_ON)
        .unwrap();

    // Legacy resolved/cancelled statuses + active in_progress task blocked by resolved vs active goal.
    legacy
        .node_put(
            &human,
            NodePutReq {
                id: Some("goal-resolved".into()),
                tags: vec!["goal".into(), "status:resolved".into()],
                body: json!({ "title": "Resolved", "status": "resolved" }),
                expected_version: None,
            },
        )
        .unwrap();
    legacy
        .node_put(
            &human,
            NodePutReq {
                id: Some("goal-cancelled".into()),
                tags: vec!["goal".into(), "status:cancelled".into()],
                body: json!({ "title": "Cancelled", "status": "cancelled" }),
                expected_version: None,
            },
        )
        .unwrap();
    legacy
        .node_put(
            &lead,
            NodePutReq {
                id: Some("task-ip".into()),
                tags: vec!["task".into(), "status:in_progress".into()],
                body: json!({ "title": "Running task", "status": "in_progress" }),
                expected_version: None,
            },
        )
        .unwrap();
    legacy
        .edge_put_kind(&lead, "goal-resolved", &Handle::Node("task-ip".into()), "blocks")
        .unwrap();
    legacy
        .edge_put_kind(&lead, "goal-manual-origin", &Handle::Node("task-ip".into()), "blocks")
        .unwrap();

    // Dry-run must count legacy step_of container rollups without mutating Store.
    let dry = TaskMigrator::migrate(
        &store,
        &lead,
        TaskMigrateReq {
            dry_run: Some(true),
            backfill_prose_origins: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(dry.dry_run);
    assert!(dry.rollups_updated >= 1, "dry_run must estimate container rollups: {dry:?}");
    assert_eq!(dry.wrappers_archived, 2);
    assert!(store.node_get(TASKS_MIGRATION_V1_NODE_ID).unwrap().is_none());

    // Live migration under active TaskDag hook must succeed cleanly.
    let mig = TaskMigrator::migrate(
        &store,
        &lead,
        TaskMigrateReq {
            dry_run: Some(false),
            backfill_prose_origins: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!mig.already_converged);
    assert_eq!(mig.wrappers_archived, 2);
    assert!(mig.conflicts.iter().any(|c| c.kind == "orphan_wrapper_dep"));
    assert!(mig.conflicts.iter().any(|c| c.kind == "wrapper_dep_downgraded"));
    assert!(mig.conflicts.iter().any(|c| c.kind == "active_task_unfinished_prereq"));

    // Manual goal with origin_task_id was preserved as a real container task.
    let manual_g = store.node_get("goal-manual-origin").unwrap().unwrap();
    assert!(has_tag(&manual_g.tags, TAG_TASK));
    assert!(has_tag(&manual_g.tags, TAG_TASK_CONTAINER));
    assert!(!has_tag(&manual_g.tags, TAG_SUPERSEDED));
    assert!(
        !store
            .edge_list_kind(Some("task-1"), Some("node:goal-manual-origin"), Some(EDGE_KIND_SUBTASK_OF))
            .unwrap()
            .is_empty()
    );

    // 1-child wrapper migrated incoming/outgoing deps safely.
    assert!(
        !store
            .edge_list_kind(Some("task-3"), Some("node:task-2"), Some(EDGE_KIND_DEPENDS_ON))
            .unwrap()
            .is_empty()
    );
    assert!(
        !store
            .edge_list_kind(Some("task-4"), Some("node:task-2"), Some(EDGE_KIND_DEPENDS_ON))
            .unwrap()
            .is_empty()
    );
    assert!(
        !store
            .edge_list_kind(Some("task-5"), Some("node:task-2"), Some(EDGE_KIND_RELATES_TO))
            .unwrap()
            .is_empty()
    );

    // Orphan wrapper deps removed.
    assert!(store.edge_list_kind(Some("task-6"), None, Some(EDGE_KIND_DEPENDS_ON)).unwrap().is_empty());

    // resolved -> done (kept depends_on), cancelled -> archived(cancelled), unfinished blocks -> relates_to.
    let res_g = store.node_get("goal-resolved").unwrap().unwrap();
    assert_eq!(status_of_node(&res_g), TaskStatus::Done);
    let can_g = store.node_get("goal-cancelled").unwrap().unwrap();
    assert_eq!(status_of_node(&can_g), TaskStatus::Archived);
    assert_eq!(can_g.body["resolution"], json!("cancelled"));
    assert!(
        !store
            .edge_list_kind(Some("task-ip"), Some("node:goal-resolved"), Some(EDGE_KIND_DEPENDS_ON))
            .unwrap()
            .is_empty()
    );
    assert!(
        !store
            .edge_list_kind(Some("task-ip"), Some("node:goal-manual-origin"), Some(EDGE_KIND_RELATES_TO))
            .unwrap()
            .is_empty()
    );

    // channel:imp::flywheel tag thread was NOT extracted into origin_thread_id.
    let t2 = store.node_get("task-2").unwrap().unwrap();
    assert!(t2.body.get("origin_thread_id").is_none());

    // 2nd run is 0-diff idempotent.
    let mig2 = TaskMigrator::migrate(&store, &lead, TaskMigrateReq::default()).unwrap();
    assert!(mig2.already_converged);
    assert_eq!(mig2.writes, 0);
}

#[test]
fn typed_graph_schemas_validate_in_o1_and_preserve_legacy_read_compat() {
    use impromptu_store::{GraphSchemaRegistry, TypedNode};
    use impromptu_tasks::{
        configure_tasks_store, create_task_in_store, link_task_in_store,
        register_tasks_graph_schemas, review_task_in_store, update_task_in_store,
        ReviewVerdict, TaskLinkReq, TaskProposalGraphNode, TaskReviewReq, EDGE_KIND_ABOUT,
        EDGE_KIND_APPROVES, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_REVIEW_BY, EDGE_KIND_WORKING_ON,
    };

    // Seed pre-backfill legacy rows on an unhooked store to simulate live `:7700` read compat.
    let store = impromptu_store::in_memory_store();
    let lead = Caller::new("agent:lead");
    let w1 = Caller::new("agent:w1");
    let rev = Caller::new("agent:rev1");
    store
        .commit_as(
            &lead,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-root".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "root ask" }),
                },
                CommitOp::PutNode {
                    id: Some("msg-legacy-reply".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "body": "legacy reply" }),
                },
                // Pre-backfill legacy `"reply_to"` and `""` edges plus legacy prose `parked_reason`.
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "msg-legacy-reply".into(),
                    dst: Handle::Node("msg-root".into()),
                    kind: Some("reply_to".into()),
                },
                CommitOp::PutEdge {
                    actor: "agent:lead".into(),
                    src: "msg-legacy-reply".into(),
                    dst: Handle::Node("msg-root".into()),
                    kind: None,
                },
                CommitOp::PutNode {
                    id: Some("task-legacy-parked".into()),
                    tags: vec!["task".into(), "status:todo".into(), "parked".into()],
                    owner: "agent:lead".into(),
                    body: json!({
                        "title": "Legacy pre-backfill parked task",
                        "status": "todo",
                        "priority": 2,
                        "parked_reason": "waiting on task-9999 pre-backfill",
                    }),
                },
            ],
        )
        .unwrap();

    // Activate strict typed schema enforcement + TaskDag (0 extra store.commit.before hooks).
    let mut reg = GraphSchemaRegistry::new();
    register_tasks_graph_schemas(&mut reg).unwrap();
    for nk in ["task", "review", "task_proposal"] {
        assert!(reg.node_schema(nk).is_some(), "missing node schema {nk}");
    }
    for ek in [
        EDGE_KIND_DEPENDS_ON,
        EDGE_KIND_SUBTASK_OF,
        EDGE_KIND_ASSIGNED_TO,
        EDGE_KIND_REVIEW_BY,
        EDGE_KIND_WORKING_ON,
        EDGE_KIND_APPROVES,
        EDGE_KIND_ABOUT,
    ] {
        assert!(reg.edge_schema(ek).is_some(), "missing edge schema {ek}");
    }

    configure_tasks_store(&store).unwrap();
    store
        .register_graph_schemas(|r| {
            *r = GraphSchemaRegistry::strict();
            register_tasks_graph_schemas(r)
        })
        .unwrap();
    store.install_hook_plugin(&TaskDag::default()).unwrap();

    // 1. Pre-backfill legacy rows still read & update unrelated fields cleanly; legacy `reply_to`
    //    threads still resolve `origin_thread_id` back to `msg-root`.
    let cfg = TasksConfig::default();
    let legacy_upd = update_task_in_store(
        &store,
        &lead,
        &cfg,
        TaskUpdateReq {
            task_id: "task-legacy-parked".into(),
            active_form: Some("Reading legacy row cleanly".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        legacy_upd.task.parked_reason.as_deref(),
        Some("waiting on task-9999 pre-backfill")
    );

    // 2. Malformed typed nodes & edges fail closed at the Store boundary.
    assert!(
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutNode {
                    id: Some("bad-task-no-title".into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "title": "   ", "status": "todo" }),
                }],
            )
            .is_err(),
        "TaskGraphNode with blank title must be rejected"
    );
    assert!(
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutNode {
                    id: Some("bad-task-priority".into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    owner: "agent:lead".into(),
                    body: json!({ "title": "Valid", "priority": "not-an-int" }),
                }],
            )
            .is_err(),
        "TaskGraphNode with non-integer priority must be rejected"
    );
    assert!(
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutNode {
                    id: Some("bad-review".into()),
                    tags: vec!["review".into()],
                    owner: "agent:rev1".into(),
                    body: json!({ "task_id": "task-1" }), // missing verdict
                }],
            )
            .is_err(),
        "ReviewGraphNode without verdict must be rejected"
    );
    // Strict mode rejects empty `kind: ""` and unregistered `"reply_to"` edges on NEW writes.
    assert!(store.edge_put(&lead, "task-legacy-parked", &Handle::Node("msg-root".into())).is_err());
    assert!(
        store
            .edge_put_kind(
                &lead,
                "task-legacy-parked",
                &Handle::Node("msg-root".into()),
                "reply_to",
            )
            .is_err()
    );
    // `assigned_to` rejects non-actor `node:*` targets; `depends_on` rejects `agent:*` targets.
    assert!(
        store
            .edge_put_kind(
                &lead,
                "task-legacy-parked",
                &Handle::Node("msg-root".into()),
                EDGE_KIND_ASSIGNED_TO,
            )
            .is_err()
    );
    assert!(
        store
            .edge_put_kind(
                &lead,
                "task-legacy-parked",
                &Handle::Agent("w1".into()),
                EDGE_KIND_DEPENDS_ON,
            )
            .is_err()
    );

    // 3. Valid typed task lifecycle + proposal emit ONLY canonical typed edges (zero "" or "reply_to").
    let proposal = TaskProposalGraphNode {
        title: "Cluster related tasks".into(),
        rule: "shared_origin".into(),
        fingerprint: "fp-1".into(),
        score: 0.9,
        member_ids: vec!["task-1".into()],
        created_at_ms: Some(1_000),
        resolved_at_ms: None,
        resolved_by: None,
        container_id: None,
    };
    assert_eq!(TaskProposalGraphNode::KIND, "task_proposal");
    store
        .commit_as(
            &lead,
            &[],
            &[CommitOp::put_typed_node(Some("prop-1".into()), "agent:lead", &proposal).unwrap()],
        )
        .unwrap();

    let prereq = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            title: "Prereq step".into(),
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    let child = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            title: "Child step".into(),
            owner: Some("agent:w1".into()),
            reviewers: vec!["agent:rev1".into()],
            origin_message_id: Some("msg-legacy-reply".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(child.task.origin_thread_id.as_deref(), Some("msg-root"));
    link_task_in_store(
        &store,
        &lead,
        TaskLinkReq {
            task_id: child.task.id.clone(),
            add_depends_on: vec![prereq.task.id.clone()],
            ..Default::default()
        },
    )
    .unwrap();
    update_task_in_store(
        &store,
        &w1,
        &cfg,
        TaskUpdateReq {
            task_id: child.task.id.clone(),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    update_task_in_store(
        &store,
        &w1,
        &cfg,
        TaskUpdateReq {
            task_id: child.task.id.clone(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    let rev_out = review_task_in_store(
        &store,
        &rev,
        TaskReviewReq {
            store: None,
            task_id: child.task.id.clone(),
            verdict: ReviewVerdict::Approve,
            comment: Some("ship it".into()),
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(rev_out.task.status, TaskStatus::Approved);
    assert!(rev_out.quorum_met);

    // Inspect every edge written after legacy seed: zero `""` and zero `"reply_to"`.
    for e in store.edge_list(None, None).unwrap() {
        if e.src == "msg-legacy-reply" {
            continue;
        }
        assert!(!e.kind.is_empty(), "unexpected untyped edge: {e:?}");
        assert_ne!(e.kind, "reply_to", "unexpected legacy reply_to edge: {e:?}");
    }
    let child_dst = Handle::Node(child.task.id.clone()).as_str();
    assert_eq!(
        store.edge_list_kind(Some(&child.task.id), None, Some(EDGE_KIND_ASSIGNED_TO)).unwrap().len(),
        1
    );
    assert_eq!(
        store.edge_list_kind(Some(&child.task.id), None, Some(EDGE_KIND_REVIEW_BY)).unwrap().len(),
        1
    );
    assert_eq!(
        store.edge_list_kind(Some("agent:w1"), Some(&child_dst), Some(EDGE_KIND_WORKING_ON)).unwrap().len(),
        1
    );
    assert_eq!(
        store.edge_list_kind(Some("agent:rev1"), Some(&child_dst), Some(EDGE_KIND_APPROVES)).unwrap().len(),
        1
    );
    assert_eq!(
        store.edge_list_kind(Some(&rev_out.review.id), Some(&child_dst), Some(EDGE_KIND_ABOUT)).unwrap().len(),
        1
    );
}

#[test]
fn prose_only_parked_and_blocked_reasons_require_typed_depends_on_edges() {
    use impromptu_tasks::{
        compute_task_readiness, configure_tasks_store, create_task_in_store, link_task_in_store,
        update_task_in_store, BlockedKind, TaskLinkReq, EVENT_TASK_UNBLOCKED,
    };

    let store = impromptu_store::in_memory_store();
    configure_tasks_store(&store).unwrap();
    store.install_hook_plugin(&TaskDag::default()).unwrap();
    let cfg = TasksConfig::default();
    let lead = Caller::new("agent:lead");

    let t1 = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("task-0042".into()),
            title: "Wave 1 foundation".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(t1.task.id, "task-0042");

    // 1. Prose-only `parked_reason` citing `task-0042` without `depends_on` fails closed on create.
    let err_create = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("task-0099".into()),
            title: "Wave 2 consumer".into(),
            parked_reason: Some("parked waiting on task-0042 to submit".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(
        err_create.contains("task-0042") && err_create.contains("depends_on"),
        "expected depends_on violation for task-0042, got: {err_create}"
    );
    assert!(store.node_get("task-0099").unwrap().is_none());

    // 2. Same task with explicit `depends_on: ["task-0042"]` in the SAME commit succeeds!
    let t2 = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("task-0099".into()),
            title: "Wave 2 consumer".into(),
            status: Some(TaskStatus::Blocked),
            blocked_kind: Some(BlockedKind::Dependency),
            depends_on: vec!["task-0042".into()],
            blocked_reason: Some("blocked on task-0042".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!compute_task_readiness(&store, &t2.task.id).unwrap().ready);

    // 3. Updating `parked_reason` with a second unlinked `task-0100` fails closed; removing
    //    `depends_on: ["task-0042"]` while `blocked_reason` still cites `task-0042` fails closed.
    let err_upd = update_task_in_store(
        &store,
        &lead,
        &cfg,
        TaskUpdateReq {
            task_id: "task-0099".into(),
            parked_reason: Some("also waiting on task-0100".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err_upd.contains("task-0100") && err_upd.contains("depends_on"), "{err_upd}");

    let err_unlink = link_task_in_store(
        &store,
        &lead,
        TaskLinkReq {
            task_id: "task-0099".into(),
            remove_depends_on: vec!["task-0042".into()],
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err_unlink.contains("task-0042") && err_unlink.contains("depends_on"), "{err_unlink}");

    // 4. Raw `CommitOp::PutNode` bypassing `task_update` is ALSO vetoed by `TaskDag::on_before`.
    let raw_err = store
        .commit_as(
            &lead,
            &[],
            &[CommitOp::PutNode {
                id: Some("task-raw".into()),
                tags: vec!["task".into(), "status:todo".into(), "parked".into()],
                owner: "agent:lead".into(),
                body: json!({
                    "title": "Bypass attempt",
                    "status": "todo",
                    "parked_reason": "blocked by task-0042",
                }),
            }],
        )
        .unwrap_err();
    assert!(format!("{raw_err:?}").contains("task-0042"), "{raw_err:?}");

    // 5. Non-task external/human reasons and hyphenated English words ("task-force") succeed cleanly.
    for ok_reason in [
        "waiting on human:owner sign-off",
        "external:ci-rate-limit until 10:58Z",
        "task-force sync tomorrow",
    ] {
        let ext = create_task_in_store(
            &store,
            &lead,
            TaskCreateReq {
                title: "External wait".into(),
                parked_reason: Some(ok_reason.into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(ext.task.parked_reason.as_deref(), Some(ok_reason));
    }

    // 6. DAG self-loop and 2-hop cycle fail closed; completing `task-0042` auto-unblocks `task-0099`
    //    and emits `task.unblocked`.
    assert!(
        link_task_in_store(
            &store,
            &lead,
            TaskLinkReq {
                task_id: "task-0042".into(),
                add_depends_on: vec!["task-0042".into()],
                ..Default::default()
            },
        )
        .is_err()
    );
    assert!(
        link_task_in_store(
            &store,
            &lead,
            TaskLinkReq {
                task_id: "task-0042".into(),
                add_depends_on: vec!["task-0099".into()],
                ..Default::default()
            },
        )
        .is_err()
    );

    let seq_before = store.head_seq().unwrap();
    update_task_in_store(
        &store,
        &lead,
        &cfg,
        TaskUpdateReq {
            task_id: "task-0042".into(),
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    let t99_after = store.node_get("task-0099").unwrap().unwrap();
    assert_eq!(status_of_node(&t99_after), TaskStatus::Todo);
    assert!(compute_task_readiness(&store, "task-0099").unwrap().ready);
    assert!(
        store
            .events_since(seq_before, None)
            .unwrap()
            .iter()
            .any(|e| e.kind == EVENT_TASK_UNBLOCKED && e.target == "task-0099")
    );
}

#[test]
fn single_owner_task_review_self_approval_and_shift_left_defect_rollup() {
    use impromptu_tasks::{
        configure_tasks_store, create_task_in_store, review_task_in_store, update_task_in_store,
        DefectClass, ReviewVerdict, TaskReviewReq, EVENT_REVIEW_SHIFT_LEFT,
    };

    let store = impromptu_store::in_memory_store();
    configure_tasks_store(&store).unwrap();
    let cfg = TasksConfig::default();
    let lead = Caller::new("agent:lead");
    let w1 = Caller::new("agent:w1");
    let rev = Caller::new("agent:rev1");

    let mk_in_review = |title: &str| {
        let t = create_task_in_store(
            &store,
            &lead,
            TaskCreateReq {
                title: title.into(),
                owner: Some("agent:w1".into()),
                reviewers: vec!["agent:rev1".into()],
                ..Default::default()
            },
        )
        .unwrap();
        update_task_in_store(
            &store,
            &w1,
            &cfg,
            TaskUpdateReq {
                task_id: t.task.id.clone(),
                status: Some(TaskStatus::InReview),
                ..Default::default()
            },
        )
        .unwrap();
        t.task.id
    };

    let t1 = mk_in_review("Slice 1");
    let t2 = mk_in_review("Slice 2");

    // Reserved `"store"`, creator `lead`, and implementer `w1` (even after clearing owner in `in_review`)
    // are all blocked from self-approving; `defect_class` on `approve` is rejected.
    update_task_in_store(
        &store,
        &w1,
        &cfg,
        TaskUpdateReq {
            task_id: t1.clone(),
            owner: Some(String::new()),
            ..Default::default()
        },
    )
    .unwrap();
    for forbidden in ["store", "agent:lead", "agent:w1"] {
        assert!(
            review_task_in_store(
                &store,
                &Caller::new(forbidden),
                TaskReviewReq {
                    store: None,
                    task_id: t1.clone(),
                    verdict: ReviewVerdict::Approve,
                    comment: None,
                    defect_class: None,
                },
            )
            .is_err(),
            "{forbidden} must not approve {t1}"
        );
    }
    assert!(
        review_task_in_store(
            &store,
            &rev,
            TaskReviewReq {
                store: None,
                task_id: t1.clone(),
                verdict: ReviewVerdict::Approve,
                comment: None,
                defect_class: Some(DefectClass::Boundary),
            },
        )
        .is_err()
    );

    // 1st Boundary defect records tag + bounces to in_progress; duplicate does not trigger shift_left;
    // 2nd distinct task triggers `review.shift_left` (count == 2); subsequent approve retracts changes.
    let c1 = review_task_in_store(
        &store,
        &rev,
        TaskReviewReq {
            store: None,
            task_id: t1.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("validate edge boundary".into()),
            defect_class: Some(DefectClass::Boundary),
        },
    )
    .unwrap();
    assert_eq!(c1.task.status, TaskStatus::InProgress);
    assert!(c1.review.has_tag("defect:boundary"));
    assert!(c1.shift_left.is_none());

    let c1_dup = review_task_in_store(
        &store,
        &rev,
        TaskReviewReq {
            store: None,
            task_id: t1.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("same revision note".into()),
            defect_class: Some(DefectClass::Boundary),
        },
    )
    .unwrap();
    assert!(c1_dup.shift_left.is_none());

    let c2 = review_task_in_store(
        &store,
        &rev,
        TaskReviewReq {
            store: None,
            task_id: t2.clone(),
            verdict: ReviewVerdict::Changes,
            comment: Some("second boundary catch".into()),
            defect_class: Some(DefectClass::Boundary),
        },
    )
    .unwrap();
    assert_eq!(c2.shift_left.as_ref().map(|s| s.count), Some(2));
    assert!(
        store
            .events_since(0, None)
            .unwrap()
            .iter()
            .any(|e| e.kind == EVENT_REVIEW_SHIFT_LEFT)
    );

    update_task_in_store(
        &store,
        &lead,
        &cfg,
        TaskUpdateReq {
            task_id: t2.clone(),
            status: Some(TaskStatus::InReview),
            ..Default::default()
        },
    )
    .unwrap();
    let app = review_task_in_store(
        &store,
        &rev,
        TaskReviewReq {
            store: None,
            task_id: t2,
            verdict: ReviewVerdict::Approve,
            comment: Some("LGTM 1/1".into()),
            defect_class: None,
        },
    )
    .unwrap();
    assert_eq!(app.retracted_verdict, Some(ReviewVerdict::Changes));
    assert_eq!(app.task.status, TaskStatus::Approved);
    assert_eq!(app.outstanding_changes, 0);
    assert_eq!(app.approvals, 1);
}


