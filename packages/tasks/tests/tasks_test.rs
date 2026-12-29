//! Comprehensive unit and Store-hook integration tests for `impromptu_tasks`.

use impromptu_core::state::{
    Caller, CommitError, CommitOp, Handle, NodePutReq, Precondition, StoreBackend,
};
use impromptu_core::tool::FuncToolExt;
use impromptu_core::{Context, Event, Input};
use impromptu_tasks::{
    evaluate_badge, has_tag, is_container_node, now_unix_ms, read_dag_epoch_state,
    read_seq_state, resolve_group_flags, status_of_node, BadgePreset, BadgeScope, BadgeTone,
    BlockedKind, DecisionKind, TaskBadgeConfig, TaskCreateReq, TaskDag, TaskDecideAction,
    TaskDecideReq, TaskDefaultTab, TaskEngine, TaskFreshness, TaskFreshnessConfig, TaskGetReq,
    TaskLinkReq, TaskListReq, TaskListView, TaskMigrateReq, TaskMigrator, TaskOrganizeAction,
    TaskOrganizeApplier, TaskOrganizeConfig, TaskOrganizePlanner, TaskOrganizeReq, TaskReadinessReq,
    TaskResolution, TaskStatus, TaskUpdateReq, TasksConfig, Tasks, OrganizeMode, EDGE_KIND_DEPENDS_ON,
    EDGE_KIND_DERIVED_FROM, EDGE_KIND_RELATES_TO, EDGE_KIND_SUBTASK_OF, EDGE_KIND_SUPERSEDED_BY,
    EVENT_CRON_TICK, EVENT_TASK_DECIDED, EVENT_TASK_DONE, EVENT_TASK_FORCE_OVERRIDE,
    EVENT_TASK_GROUPED, EVENT_TASK_NEEDS_DECISION, EVENT_TASK_PROPOSAL_CREATED,
    EVENT_TASK_REOPENED, EVENT_TASK_UNBLOCKED, EVENT_TRACE_TASK_NUDGE, TASKS_DAG_EPOCH_NODE_ID,
    TASKS_MIGRATION_V1_NODE_ID, TASKS_SEQ_NODE_ID, TAG_CANCELLED, TAG_CIRCUIT_OPEN, TAG_MANUAL,
    TAG_PARKED, TAG_SUPERSEDED, TAG_TASK, TAG_TASK_CONTAINER, TAG_TASK_PROPOSAL,
};
use impromptu_store::{in_memory_store, MemoryBackend, Store, StoreHooks, TagPredicate};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

fn configure_tasks_store(store: &Store) -> Result<(), String> {
    if store.hooks().is_some() {
        store.register_graph_schemas(impromptu_tasks::register_tasks_graph_schemas)?;
    }
    store.mutate_hook_context(|ctx| {
        if !ctx.funcs.iter().any(|f| f.name == impromptu_tasks::TASK_DAG_NAME) {
            ctx.install(&TaskDag::default())?;
        }
        Ok(())
    })
}

fn open_hooked_store_with_roles(
    override_roles: Vec<String>,
) -> (Store, Arc<dyn StoreBackend>, Arc<StoreHooks>) {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mut ctx = Context::new();
    ctx.install(&TaskDag::with_override_roles(override_roles))
        .unwrap();
    let hooks = StoreHooks::new("default", backend.clone(), ctx).unwrap();
    let store = Store::from_backend_unhooked(backend.clone()).with_hooks(hooks.clone());
    (store, backend, hooks)
}

fn open_engine_with_hooks_and_roles(
    override_roles: Vec<String>,
) -> (TaskEngine, Store, Arc<dyn StoreBackend>, Arc<StoreHooks>) {
    let (store, backend, hooks) = open_hooked_store_with_roles(override_roles);
    let eng = TaskEngine::new(Arc::new(store.clone()));
    (eng, store, backend, hooks)
}

fn open_engine_with_hooks() -> (TaskEngine, Store, Arc<dyn StoreBackend>, Arc<StoreHooks>) {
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
                ..Default::default()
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
                ..Default::default()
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
                file_scopes: vec!["packages/store/src/cache.rs".into()],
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
    let gb2_dec = seed_open_canonical_decision(&store, &human, "inbox_decision_gb2");
    eng.create(
        &human,
        TaskCreateReq {
            id: Some("gb-2".into()),
            title: "Owner blocked".into(),
            status: Some(TaskStatus::Blocked),
            blocked_kind: Some(BlockedKind::Owner),
            decision_id: Some(gb2_dec),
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
        Some(Arc::new(store.clone())),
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
        Some(Arc::new(store.clone())),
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
    let default_plugin = Tasks::with_store(Arc::new(store.clone()), human.clone(), TasksConfig::default());
    let mut default_ctx = impromptu_core::Context::new();
    default_ctx.install(&default_plugin).unwrap();
    assert_eq!(default_ctx.funcs.iter().filter(|f| f.is_tool()).count(), 10);
    assert!(!default_ctx.funcs.iter().any(|f| f.name == "pulse.collect.tasks"));
    assert!(default_ctx.funcs.iter().any(|f| f.name == "task_create"));
    assert!(default_ctx.funcs.iter().any(|f| f.name == "task_update"));
    assert!(default_ctx.funcs.iter().any(|f| f.name == "task_review"));

    let gated_plugin = Tasks::with_store(
        Arc::new(store),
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
    let eng = TaskEngine::new(Arc::new(store.clone()));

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
        ..Default::default()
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
        ..Default::default()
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
        ..Default::default()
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
        ..Default::default()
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
        ..Default::default()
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
    let own_p_dec = seed_open_canonical_decision(&store, &human, "inbox_decision_own_p");
    eng.create(&human, TaskCreateReq {
        id: Some("own-p".into()),
        title: "Owner P".into(),
        status: Some(TaskStatus::Blocked),
        blocked_kind: Some(BlockedKind::Owner),
        blocked_reason: Some("waiting".into()),
        decision_id: Some(own_p_dec),
        ..Default::default()
    }).unwrap();
    let own_c_dec = seed_open_canonical_decision(&store, &human, "inbox_decision_own_c");
    eng.create(&human, TaskCreateReq {
        id: Some("own-c".into()),
        title: "Owner C".into(),
        parent_id: Some("own-p".into()),
        status: Some(TaskStatus::Blocked),
        blocked_kind: Some(BlockedKind::Owner),
        decision_id: Some(own_c_dec),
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
    assert_eq!(
        badge_now.blocked_count, 1,
        "own-c (owner) only; leaf (calm dependency wait) and own-p container excluded"
    );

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
    let store = Store::from_backend_unhooked(backend);
    let human = Caller::human("alice").unwrap();
    let cfg = TasksConfig::default();
    let eng = TaskEngine::new(Arc::new(store.clone()));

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
        ..Default::default()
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
        ..Default::default()
    }).unwrap();
    let p1_dec = p1_open.task.decision.as_ref().unwrap().clone();
    let stale_t = eng.create(&human, TaskCreateReq {
        id: Some("stale-t".into()),
        title: "Stale active task".into(),
        status: Some(TaskStatus::InProgress),
        ..Default::default()
    }).unwrap();

    // Invoke registered `pulse.collect.tasks` Func directly through Context.
    let plugin = Tasks::with_store(Arc::new(store.clone()), human.clone(), cfg.clone()).with_pulse(true);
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
    }, Some(Arc::new(store.clone())));
    let evs = fr.sweep_with_now(&store, stale_t.task.updated_at + 500).unwrap();
    assert!(evs.iter().any(|e| e.kind == EVENT_TRACE_TASK_NUDGE));
    assert!(evs.iter().any(|e| e.kind == "pulse.signal" && e.payload["source"] == "tasks" && e.payload["dedup_key"] == "stale:stale-t"));
}

#[tokio::test]
async fn task_migrate_idempotent_wrappers_multi_parent_blocks_cursor_and_cas_retry() {
    // 1. Snapshot with legacy goals, auto-wrappers (0/1/>=2 children), multi-parent step_of,
    //    blocks edges (valid + cyclic), flywheel/audit threads, prose IDs, and >500 nodes.
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let store = Store::from_backend_unhooked(backend.clone());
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
    let store_conc = Store::from_backend_unhooked(backend);
    let s1 = store_conc.clone();
    let s2 = store_conc.clone();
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
            ..Default::default()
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
                ..Default::default()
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
            ..Default::default()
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
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    assert_eq!(leaf_decided.status, TaskStatus::Blocked);
    assert_eq!(leaf_decided.blocked_kind, Some(BlockedKind::Dependency));

    // 5. Leaf task_update blocked -> blocked preserves blocked_kind; blocked -> todo clears it.
    let prereq_dec = seed_open_canonical_decision(&store, &lead, "inbox_decision_prereq");
    let owner_blk = eng
        .update(
            &lead,
            &cfg,
            TaskUpdateReq {
                task_id: prereq.id.clone(),
                status: Some(TaskStatus::Blocked),
                blocked_kind: Some(BlockedKind::Owner),
                blocked_reason: Some("waiting on external".into()),
                decision_id: Some(prereq_dec),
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
    use impromptu_core::state::TypedNode;
    use impromptu_store::GraphSchemaRegistry;
    use impromptu_tasks::{
        create_task_in_store, link_task_in_store,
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
        compute_task_readiness, create_task_in_store, link_task_in_store,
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
fn extract_task_id_refs_and_dag_guard_cover_slash_chains_and_boundaries() {
    use impromptu_tasks::{
        create_task_in_store, extract_task_id_refs, link_task_in_store,
        TaskCreateReq, TaskDag, TaskLinkReq, TaskStatus,
    };

    let cases: &[(&str, &[&str])] = &[
        (
            "Sequenced behind P0 task-95/task-112 and task-88 (packages/flywheel);",
            &["task-95", "task-112", "task-88"],
        ),
        (
            "Sequenced behind task-148 and task-182/183/184 (Tasks UI).",
            &["task-148", "task-182", "task-183", "task-184"],
        ),
        (
            "Sequenced behind task-148, task-143, task-165, and task-182/183/184/185.",
            &[
                "task-148", "task-143", "task-165", "task-182", "task-183", "task-184", "task-185",
            ],
        ),
        ("waiting on task-fw-1/task-fw-2 and task-0042/0043. Next", &["task-fw-1", "task-fw-2", "task-0042", "task-0043"]),
        ("waiting on task-95/task-112/113 and task-182/183/task-190", &["task-95", "task-112", "task-113", "task-182", "task-183", "task-190"]),
        ("dedup task-95/task-95 task-182/182 task-FW-1 task-fw-1", &["task-95", "task-182", "task-FW-1"]),
        ("handle (node:task-42) and node:task-10/task-11", &["task-42", "task-10", "task-11"]),
        // Ignored paths, compounds, flags, and non-task schemes.
        (
            "/task-123 tasks/task-95/task-112 tasks/task-1078/held_out.patch worker-task-17/18 --task-7",
            &[],
        ),
        (
            "external:task-1 human:task-1 agent:task-1 role:task-1 foo.task-1 .task-2 foo:node:task-1 /node:task-3 a.node:task-4",
            &[],
        ),
        // Non-numeric prefix or path/decimal/extension continuations keep the root without
        // inventing spurious chained task IDs.
        ("task-fw-1/2", &["task-fw-1"]),
        ("task-1/2/out.log", &["task-1"]),
        ("task-1/2/", &["task-1"]),
        ("task-1/2.5", &["task-1"]),
        ("task-1/2a task-3/4_x task-5/6-y", &["task-1", "task-3", "task-5"]),
        ("task-95/task-112.md", &["task-95"]),
        ("task-95/task-112/out.log task-88", &["task-95", "task-88"]),
        ("task-95/foo/task-112", &["task-95"]),
        ("task-1078/held_out.patch", &["task-1078"]),
    ];
    for (input, expected) in cases {
        let got = extract_task_id_refs(input);
        let want: Vec<String> = expected.iter().map(|s| (*s).to_string()).collect();
        assert_eq!(got, want, "input: {input:?}");
    }

    let store = in_memory_store();
    configure_tasks_store(&store).unwrap();
    store.install_hook_plugin(&TaskDag::default()).unwrap();
    let lead = Caller::new("agent:lead");
    for id in ["task-95", "task-112", "task-182", "task-183", "task-184"] {
        create_task_in_store(
            &store,
            &lead,
            TaskCreateReq {
                id: Some(id.into()),
                title: format!("Prereq {id}"),
                ..Default::default()
            },
        )
        .unwrap();
    }

    // Creating with only the first ref of a slash-chain fails closed.
    let err_pair = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("task-125".into()),
            title: "Consumer".into(),
            status: Some(TaskStatus::Blocked),
            depends_on: vec!["task-95".into()],
            parked_reason: Some("task-95/task-112".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err_pair.contains("task-112") && err_pair.contains("depends_on"), "{err_pair}");

    let err_num = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("task-185".into()),
            title: "Numeric chain consumer".into(),
            status: Some(TaskStatus::Blocked),
            depends_on: vec!["task-182".into()],
            parked_reason: Some("Sequenced behind task-182/183/184".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err_num.contains("task-183") && err_num.contains("task-184"), "{err_num}");

    // Supplying all chained prerequisites succeeds; unlinking the second fails closed via TaskDag.
    create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("task-125".into()),
            title: "Consumer".into(),
            status: Some(TaskStatus::Blocked),
            depends_on: vec!["task-95".into(), "task-112".into()],
            parked_reason: Some("task-95/task-112".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let err_unlink = link_task_in_store(
        &store,
        &lead,
        TaskLinkReq {
            task_id: "task-125".into(),
            remove_depends_on: vec!["task-112".into()],
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err_unlink.contains("task-112") && err_unlink.contains("depends_on"), "{err_unlink}");
}

#[test]
fn single_owner_task_review_self_approval_and_shift_left_defect_rollup() {
    use impromptu_tasks::{
        create_task_in_store, review_task_in_store, update_task_in_store,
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

#[tokio::test]
async fn terminal_done_resolutions_close_to_done_clear_stale_state_and_stay_visible_in_done_list() {
    let (eng, store, backend, hooks) = open_engine_with_hooks();
    let human = Caller::human("alice").unwrap();
    let lead = Caller::agent("lead").unwrap();
    let cfg = TasksConfig::default();

    eng.create(
        &lead,
        TaskCreateReq {
            id: Some("t-repl".into()),
            title: "Replacement task".into(),
            ..Default::default()
        },
    )
    .unwrap();

    // Seed a blocked, parked, circuit-open task with an abandoned draft pending_cl.
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("t-old".into()),
                tags: vec![
                    TAG_TASK.into(),
                    "status:blocked".into(),
                    TAG_PARKED.into(),
                    TAG_CIRCUIT_OPEN.into(),
                ],
                body: json!({
                    "title": "Old draft",
                    "status": "blocked",
                    "blocked_kind": "owner",
                    "blocked_reason": "stale",
                    "parked_reason": "step cap",
                    "parked_stage": "dispatch",
                    "circuit_open": true,
                    "needs_redispatch": true,
                    "active_form": "Running",
                    "pending_cl": "cl/9001",
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // Reject parking in status:blocked with a terminal resolution or superseded_by, self-link, and missing target.
    for bad in [
        TaskUpdateReq {
            task_id: "t-old".into(),
            status: Some(TaskStatus::Blocked),
            resolution: Some(TaskResolution::Superseded),
            ..Default::default()
        },
        TaskUpdateReq {
            task_id: "t-old".into(),
            status: Some(TaskStatus::Blocked),
            superseded_by: Some("t-repl".into()),
            ..Default::default()
        },
        TaskUpdateReq {
            task_id: "t-old".into(),
            resolution: Some(TaskResolution::Superseded),
            superseded_by: Some("t-old".into()),
            ..Default::default()
        },
        TaskUpdateReq {
            task_id: "t-old".into(),
            resolution: Some(TaskResolution::Superseded),
            superseded_by: Some("t-missing".into()),
            ..Default::default()
        },
        TaskUpdateReq {
            task_id: "t-old".into(),
            status: Some(TaskStatus::Done),
            resolution: Some(TaskResolution::Superseded),
            parked_reason: Some("still parked".into()),
            ..Default::default()
        },
    ] {
        assert!(eng.update(&lead, &cfg, bad).is_err());
    }

    // Omitting status with resolution=superseded transitions directly to status:done, records
    // superseded_by edge + superseded tag, and clears stale parked/circuit-open state.
    let closed = eng
        .update(
            &lead,
            &cfg,
            TaskUpdateReq {
                task_id: "t-old".into(),
                resolution: Some(TaskResolution::Superseded),
                superseded_by: Some("node:t-repl".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(closed.task.status, TaskStatus::Done);
    assert_eq!(closed.task.resolution, Some(TaskResolution::Superseded));
    assert_eq!(closed.task.superseded_by.as_deref(), Some("t-repl"));
    assert!(has_tag(&closed.node.tags, TAG_SUPERSEDED));
    assert!(!has_tag(&closed.node.tags, TAG_PARKED));
    assert!(!has_tag(&closed.node.tags, TAG_CIRCUIT_OPEN));
    for cleared in [
        "parked_reason",
        "parked_stage",
        "circuit_open",
        "needs_redispatch",
        "blocked_kind",
        "blocked_reason",
        "active_form",
    ] {
        assert!(closed.node.body.get(cleared).is_none(), "expected {cleared} cleared");
    }
    assert_eq!(closed.node.body["pending_cl"], json!("cl/9001"));
    assert_eq!(
        store
            .edge_list_kind(Some("t-old"), Some("node:t-repl"), Some(EDGE_KIND_SUPERSEDED_BY))
            .unwrap()
            .len(),
        1
    );

    // Explicit in_review keeps status:in_review for worker already_shipped handoff.
    eng.create(
        &lead,
        TaskCreateReq {
            id: Some("t-ship-rev".into()),
            title: "Verify 0-diff".into(),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    let in_rev = eng
        .update(
            &lead,
            &cfg,
            TaskUpdateReq {
                task_id: "t-ship-rev".into(),
                status: Some(TaskStatus::InReview),
                resolution: Some(TaskResolution::AlreadyShipped),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(in_rev.task.status, TaskStatus::InReview);
    assert!(!has_tag(&in_rev.node.tags, TAG_SUPERSEDED));

    // Edge-only superseded_by hydrates on get() and list(); archived wrapper and legacy non-done
    // superseded nodes stay hidden while status:done + superseded remains visible.
    store
        .commit_as(
            &human,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("t-edge-only".into()),
                    tags: vec![TAG_TASK.into(), "status:done".into(), TAG_SUPERSEDED.into()],
                    owner: "human:alice".into(),
                    body: json!({ "title": "Edge only", "status": "done", "resolution": "duplicate" }),
                },
                CommitOp::PutEdge {
                    actor: "human:alice".into(),
                    src: "t-edge-only".into(),
                    dst: Handle::Node("t-repl".into()),
                    kind: Some(EDGE_KIND_SUPERSEDED_BY.into()),
                },
                CommitOp::PutNode {
                    id: Some("t-arch-wrap".into()),
                    tags: vec![TAG_TASK.into(), "status:archived".into(), TAG_SUPERSEDED.into()],
                    owner: "human:alice".into(),
                    body: json!({ "title": "Wrapper", "status": "archived", "resolution": "superseded" }),
                },
                CommitOp::PutNode {
                    id: Some("t-legacy-sup".into()),
                    tags: vec![TAG_TASK.into(), "status:blocked".into(), TAG_SUPERSEDED.into()],
                    owner: "human:alice".into(),
                    body: json!({ "title": "Legacy sup", "status": "blocked" }),
                },
                CommitOp::PutNode {
                    id: Some("t-legacy-res-blk".into()),
                    tags: vec![TAG_TASK.into(), "status:blocked".into(), TAG_CIRCUIT_OPEN.into()],
                    owner: "human:alice".into(),
                    body: json!({
                        "title": "Legacy blocked resolved",
                        "status": "blocked",
                        "blocked_kind": "owner",
                        "resolution": "already_shipped",
                    }),
                },
            ],
        )
        .unwrap();

    let got_edge = eng.get(TaskGetReq { task_id: "t-edge-only".into(), ..Default::default() }).unwrap();
    assert_eq!(got_edge.task.superseded_by.as_deref(), Some("t-repl"));

    let active_list = eng
        .list(TaskListReq { view: Some(TaskListView::Global), ..Default::default() })
        .unwrap();
    let active_ids: Vec<&str> = active_list.tasks.iter().map(|t| t.id.as_str()).collect();
    assert!(!active_ids.contains(&"t-old"));
    assert!(!active_ids.contains(&"t-edge-only"));
    assert!(!active_ids.contains(&"t-legacy-sup"));

    let done_list = eng
        .list(TaskListReq { status: Some(TaskStatus::Done), ..Default::default() })
        .unwrap();
    let done_ids: Vec<&str> = done_list.tasks.iter().map(|t| t.id.as_str()).collect();
    assert!(done_ids.contains(&"t-old") && done_ids.contains(&"t-edge-only"), "{done_ids:?}");
    assert_eq!(
        done_list.tasks.iter().find(|t| t.id == "t-edge-only").unwrap().superseded_by.as_deref(),
        Some("t-repl")
    );

    let all_list = eng
        .list(TaskListReq { include_archived: Some(true), ..Default::default() })
        .unwrap();
    let all_ids: Vec<&str> = all_list.tasks.iter().map(|t| t.id.as_str()).collect();
    assert!(all_ids.contains(&"t-old"));
    assert!(!all_ids.contains(&"t-arch-wrap"));
    assert!(!all_ids.contains(&"t-legacy-sup"));

    // Legacy blocked task carrying a terminal-done resolution is excluded from blocked/attention counts.
    let badge = evaluate_badge(&store, &TaskBadgeConfig::default()).unwrap();
    assert_eq!(badge.blocked_count, 0);
    assert_eq!(badge.attention_count, 0);

    // Reopening and clearing both resolution and superseded_by drops the managed superseded tag and edge.
    let reopened = eng
        .update(
            &human,
            &cfg,
            TaskUpdateReq {
                task_id: "t-old".into(),
                status: Some(TaskStatus::Todo),
                clear_resolution: Some(true),
                superseded_by: Some(String::new()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(reopened.task.status, TaskStatus::Todo);
    assert_eq!(reopened.task.resolution, None);
    assert_eq!(reopened.task.superseded_by, None);
    assert!(!has_tag(&reopened.node.tags, TAG_SUPERSEDED));
    assert!(store
        .edge_list_kind(Some("t-old"), None, Some(EDGE_KIND_SUPERSEDED_BY))
        .unwrap()
        .is_empty());
    flush_hooks(&hooks, &backend).await;
}

#[tokio::test]
async fn task_migrate_canonicalizes_change_fields_respects_opt_out_and_avoids_thread_ping_pong() {
    let store = in_memory_store();
    let human = Caller::new("human:owner");

    // 1. Legacy submitted_cl only (int) + mirrored thread_id == activity_thread_id (must stay).
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("fw-t-1".into()),
                tags: vec!["message".into(), "channel:imp::flywheel".into()],
                body: json!({ "body": "[task] task-1", "channel": "imp::flywheel" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("task-1".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({
                    "title": "Done with legacy submitted_cl",
                    "status": "done",
                    "submitted_cl": 1051162861,
                    "thread_id": "fw-t-1",
                    "activity_thread_id": "fw-t-1",
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // 2. Approved task with newer canonical pending_change + stale legacy pending_cl (never clobber).
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("task-2".into()),
                tags: vec!["task".into(), "status:approved".into()],
                body: json!({
                    "title": "Approved canonical wins",
                    "status": "approved",
                    "pending_change": "rev-new-2",
                    "pending_cl": "rev-old-1",
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // 3. Approved task with pending_change + legacy submitted_cl (preserve pending_change, copy submitted).
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("task-3".into()),
                tags: vec!["task".into(), "status:approved".into()],
                body: json!({
                    "title": "Submitted awaiting promote",
                    "status": "approved",
                    "pending_change": "1051082737",
                    "submitted_cl": 1051166194,
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // 4. In-review task with legacy pending_cl only + multi-status matching body.status.
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("task-4".into()),
                tags: vec!["task".into(), "status:in_review".into(), "status:todo".into()],
                body: json!({
                    "title": "Legacy pending_cl and multi-status",
                    "status": "todo",
                    "pending_cl": "  9001  ",
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // 5. Shipped parent goal with 2 done children (stages via todo so TaskDag rolls up to done).
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("task-5".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({ "title": "Second done child", "status": "done" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &Caller::store(),
            NodePutReq {
                id: Some("goal-auto-task-1".into()),
                tags: vec!["goal".into(), "status:shipped".into()],
                body: json!({ "title": "Shipped wrapper", "status": "shipped" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .edge_put_kind(&human, "task-1", &Handle::Node("goal-auto-task-1".into()), "step_of")
        .unwrap();
    store
        .edge_put_kind(&human, "task-5", &Handle::Node("goal-auto-task-1".into()), "step_of")
        .unwrap();

    // 6. Superseded task carrying legacy submitted_cl also gets canonicalized.
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("task-6".into()),
                tags: vec!["task".into(), "status:done".into(), "superseded".into()],
                body: json!({
                    "title": "Superseded legacy",
                    "status": "done",
                    "submitted_cl": 777,
                }),
                expected_version: None,
            },
        )
        .unwrap();

    // Install TaskDag after seeding pre-migration legacy rows.
    store.install_hook_plugin(&TaskDag::default()).unwrap();

    // Dry-run mutates zero rows/events.
    let head_before = store.head_seq().unwrap();
    let dry = TaskMigrator::migrate(
        &store,
        &human,
        TaskMigrateReq {
            dry_run: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(dry.dry_run);
    assert!(!dry.already_converged);
    assert_eq!(store.head_seq().unwrap(), head_before);

    // Rolling-upgrade apply: preserve_legacy_change_fields = true populates canonical, keeps legacy.
    let keep = TaskMigrator::migrate(
        &store,
        &human,
        TaskMigrateReq {
            dry_run: Some(false),
            preserve_legacy_change_fields: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!keep.already_converged);
    assert_eq!(keep.change_fields_migrated, 4);

    let t1 = store.node_get("task-1").unwrap().unwrap();
    assert_eq!(t1.body["submitted_change"], json!(1051162861));
    assert_eq!(t1.body["submitted_cl"], json!(1051162861));
    assert_eq!(t1.body["thread_id"], json!("fw-t-1"));
    assert_eq!(t1.body["activity_thread_id"], json!("fw-t-1"));
    assert_eq!(t1.body["_consolidated_at_version"], json!(t1.version));

    let t2 = store.node_get("task-2").unwrap().unwrap();
    assert_eq!(t2.body["pending_change"], json!("rev-new-2"));
    assert_eq!(t2.body["pending_cl"], json!("rev-old-1"));

    let t4 = store.node_get("task-4").unwrap().unwrap();
    assert_eq!(t4.body["pending_change"], json!("9001"));
    assert_eq!(t4.body["pending_cl"], json!("  9001  "));
    assert_eq!(status_of_node(&t4), TaskStatus::Todo);
    assert!(!has_tag(&t4.tags, "status:in_review"));

    let g1 = store.node_get("goal-auto-task-1").unwrap().unwrap();
    assert!(has_tag(&g1.tags, TAG_TASK));
    assert!(has_tag(&g1.tags, TAG_TASK_CONTAINER));
    assert!(!has_tag(&g1.tags, "goal"));
    assert_eq!(status_of_node(&g1), TaskStatus::Done);

    // Re-running with preserve_legacy_change_fields = true is a strict 0-write no-op.
    let keep2 = TaskMigrator::migrate(
        &store,
        &human,
        TaskMigrateReq {
            dry_run: Some(false),
            preserve_legacy_change_fields: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(keep2.already_converged);
    assert_eq!(keep2.writes, 0);

    // Full apply (default preserve_legacy_change_fields = false) strips all legacy keys.
    let strip = TaskMigrator::migrate(
        &store,
        &human,
        TaskMigrateReq {
            dry_run: Some(false),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!strip.already_converged);
    assert_eq!(strip.change_fields_migrated, 5);

    for (id, key) in [
        ("task-1", "submitted_cl"),
        ("task-2", "pending_cl"),
        ("task-3", "submitted_cl"),
        ("task-4", "pending_cl"),
        ("task-6", "submitted_cl"),
    ] {
        let n = store.node_get(id).unwrap().unwrap();
        assert!(n.body.get(key).is_none(), "{id} still carries {key}");
    }
    let t2 = store.node_get("task-2").unwrap().unwrap();
    assert_eq!(t2.body["pending_change"], json!("rev-new-2"));
    let t3 = store.node_get("task-3").unwrap().unwrap();
    assert_eq!(t3.body["pending_change"], json!("1051082737"));
    assert_eq!(t3.body["submitted_change"], json!(1051166194));
    let t6 = store.node_get("task-6").unwrap().unwrap();
    assert_eq!(t6.body["submitted_change"], json!(777));

    // Second full apply is a strict 0-write no-op.
    let head_after = store.head_seq().unwrap();
    let strip2 = TaskMigrator::migrate(&store, &human, TaskMigrateReq::default()).unwrap();
    assert!(strip2.already_converged);
    assert_eq!(strip2.writes, 0);
    assert_eq!(store.head_seq().unwrap(), head_after);
}


#[test]
fn task_blocker_precedence_summarization_and_explicit_counts() {
    use impromptu_tasks::{
        format_blocked_by_tasks, format_tasks_blocked, node_to_task, resolve_blocker_for_view,
        resolve_task_blocker, summarize_error_line, BlockerCategory, BlockerDepRef, BlockerInput,
        BlockerWaitRef,
    };

    assert_eq!(format_tasks_blocked(0), "0 tasks blocked");
    assert_eq!(format_tasks_blocked(1), "1 task blocked");
    assert_eq!(format_tasks_blocked(3), "3 tasks blocked");
    assert_eq!(format_blocked_by_tasks(1), "Blocked by 1 task");
    assert_eq!(format_blocked_by_tasks(3), "Blocked by 3 tasks");

    // Multi-line promote health-probe failure skips preamble and trailing log tail.
    let probe_err = "stage_dev exited 1: cache miss\nbuilding binary\nError: \"ephemeral UI server failed (failed health probes (bound in 1.8s of 60s): GET /api/models returned HTTP 404; server log tail:\\nlistening on 127.0.0.1)\"";
    assert_eq!(summarize_error_line(probe_err, 140), "GET /api/models returned HTTP 404");

    // Escaped test-runner output surfaces failed target + summary count (OSS-pure fixture).
    let test_err = "stage_dev exited 1\nError: \"runner test //pkg/a/... failed (exit status: 3): //pkg/a:ok_test PASSED in 1.0s\\n//pkg/b:store_sync_test FAILED in 11.0s\\nExecuted 10 out of 10 tests: 9 tests pass and 1 fails.\\nInvocation failed with message: tests failed; dev LKG rollback: restored 1 binary\"";
    assert_eq!(
        summarize_error_line(test_err, 140),
        "store_sync_test failed (9 tests pass and 1 fails)"
    );

    // Cargo test output surfaces failed test + passed/failed counts.
    let cargo_err = "test alpha::round_trip ... FAILED\ntest result: FAILED. 4 passed; 1 failed; 0 ignored";
    assert_eq!(
        summarize_error_line(cargo_err, 140),
        "round_trip failed (4 passed, 1 failed)"
    );

    // Submit merge conflict compacts file paths to basenames.
    let submit_err = "submit failed: submit exited with Some(1): Error: \"auto-rebase aborted: 3-way merge conflict in non-generated file(s): packages/swarm/ui/a.ts, packages/swarm/ui/b.ts, ui/core/c.ts; run `git rebase`\"";
    assert_eq!(
        summarize_error_line(submit_err, 140),
        "merge conflict in a.ts, b.ts (+1 more)"
    );

    // Dispatch turn step cap extracts the concise bracketed cause.
    let dispatch_err = "worker 'worker-1' exited without completing review handoff: [turn step cap reached: step 101 exceeds max_steps_per_turn 100]";
    assert_eq!(
        summarize_error_line(dispatch_err, 140),
        "turn step cap reached: step 101 exceeds max_steps_per_turn 100"
    );

    // Non-blocked task without deps -> None; with unresolved deps -> Dependency; terminal -> None.
    let deps = [
        BlockerDepRef { id: "task-1", title: Some("Publish schema") },
        BlockerDepRef { id: "task-2", title: Some("Wire host") },
        BlockerDepRef { id: "task-3", title: Some("Add guard") },
    ];
    assert!(resolve_task_blocker(&BlockerInput { status: TaskStatus::Todo, ..Default::default() }).is_none());
    let gated = resolve_task_blocker(&BlockerInput {
        status: TaskStatus::Todo,
        unresolved_deps: &deps,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(gated.category, BlockerCategory::Dependency);
    assert_eq!(gated.summary, "Blocked by 3 tasks: Publish schema, Wire host (+1 more)");
    assert_eq!(gated.dependency_count, 3);
    assert!(resolve_task_blocker(&BlockerInput {
        status: TaskStatus::Done,
        unresolved_deps: &deps,
        last_promote_error: Some(probe_err),
        ..Default::default()
    })
    .is_none());

    // Precedence: non-agent waiting_on > explicit blocked_reason > stopped/cancelled > deps >
    // explicit parked_reason > automated failure (auto-copied parked_reason treated as failure).
    let waits = [
        BlockerWaitRef { kind: "agent", id: "worker-1" },
        BlockerWaitRef { kind: "external", id: "promote-fix" },
    ];
    let w = resolve_task_blocker(&BlockerInput {
        status: TaskStatus::Blocked,
        waiting_on: &waits,
        last_promote_error: Some(probe_err),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(w.category, BlockerCategory::Waiting);
    assert_eq!(
        w.summary,
        "Waiting on promote-fix: Promote failed: GET /api/models returned HTTP 404"
    );

    let br = resolve_task_blocker(&BlockerInput {
        status: TaskStatus::Blocked,
        blocked_kind: Some(BlockedKind::Owner),
        blocked_reason: Some("Approve API shape"),
        unresolved_deps: &deps[..1],
        parked_reason: Some("Held"),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(br.category, BlockerCategory::Waiting);
    assert_eq!(br.summary, "Waiting on owner: Approve API shape");

    let dep_over_park = resolve_task_blocker(&BlockerInput {
        status: TaskStatus::Blocked,
        unresolved_deps: &deps[..1],
        parked_reason: Some("Sequenced after task-1"),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(dep_over_park.category, BlockerCategory::Dependency);
    assert_eq!(dep_over_park.summary, "Blocked by 1 task: Publish schema");

    // Auto-parked failure (parked_reason == raw error) classifies as Failure, not Parked.
    let auto_fail = resolve_task_blocker(&BlockerInput {
        status: TaskStatus::Blocked,
        parked_reason: Some(submit_err),
        parked_stage: Some("submit"),
        circuit_open: true,
        last_submit_error: Some(submit_err),
        last_dispatch_error: Some(dispatch_err),
        include_detail: true,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(auto_fail.category, BlockerCategory::Failure);
    assert_eq!(auto_fail.label, "Submit failed");
    assert_eq!(auto_fail.summary, "Submit failed: merge conflict in a.ts, b.ts (+1 more)");
    assert!(auto_fail.circuit_open);
    let detail = auto_fail.detail.unwrap();
    assert!(detail.contains("Last dispatch error:"));
    assert!(detail.contains("circuit_open=true"));

    // Distinct operator parked_reason overrides stale failure (e.g. superseded continuation).
    let manual_park = resolve_task_blocker(&BlockerInput {
        status: TaskStatus::Blocked,
        parked_reason: Some("Superseded by continuation task-154"),
        parked_stage: Some("submit"),
        circuit_open: true,
        last_submit_error: Some(submit_err),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(manual_park.category, BlockerCategory::Parked);
    assert_eq!(manual_park.summary, "Parked: Superseded by continuation task-154");

    // circuit_open with no error text reports retry limit reached; stopped beats deps.
    let co = resolve_task_blocker(&BlockerInput {
        status: TaskStatus::Blocked,
        parked_stage: Some("canary"),
        circuit_open: true,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(co.category, BlockerCategory::Failure);
    assert_eq!(co.summary, "Promote failed: retry limit reached (circuit open)");

    let stopped = resolve_task_blocker(&BlockerInput {
        status: TaskStatus::Blocked,
        parked_stage: Some("stopped"),
        unresolved_deps: &deps[..1],
        ..Default::default()
    })
    .unwrap();
    assert_eq!(stopped.category, BlockerCategory::Parked);
    assert_eq!(stopped.summary, "Parked: stopped by operator");

    // node_to_task extracts failure/park fields and never leaks stale active_form into blocker.
    let store = Store::from_backend_unhooked(Arc::new(MemoryBackend::new()));
    let caller = Caller::agent("lead").unwrap();
    let node = store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-blk-1".into()),
                tags: vec![TAG_TASK.into(), "status:blocked".into(), TAG_CIRCUIT_OPEN.into()],
                body: json!({
                    "title": "Bridge catalog route",
                    "status": "blocked",
                    "active_form": "Awaiting 1/1 review on change 42",
                    "last_promote_error": probe_err,
                    "parked_stage": "promote",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let view = node_to_task(&node).unwrap();
    assert!(view.circuit_open);
    assert_eq!(view.parked_stage.as_deref(), Some("promote"));
    let resolved = resolve_blocker_for_view(&view, &[], &[], false).unwrap();
    assert_eq!(resolved.summary, "Promote failed: GET /api/models returned HTTP 404");
    assert!(!resolved.summary.contains("Awaiting 1/1 review"));
    assert!(resolved.detail.is_none());
}

#[test]
fn stalled_attention_projects_structured_diagnosis_and_strips_raw_list_errors() {
    use impromptu_tasks::query::{build_enriched_task_json, TaskEnrichInput};
    use impromptu_tasks::{
        classify_task_attention, summarize_error_line, AttentionInput, AttentionReason, StallKind,
        TaskEdgeGraph, TaskSlaConfig, TaskWaitSignals,
    };
    use std::collections::BTreeMap;

    let abort_err = "worker 'worker-9' exited without completing review handoff: [step aborted: cross-tool repeated failure targeting 'ui/tests/m2b_core.test.ts' (3 failures)]";
    assert_eq!(
        summarize_error_line(abort_err, 180),
        "step aborted: cross-tool repeated failure targeting 'ui/tests/m2b_core.test.ts' (3 failures)"
    );

    let now = 1_800_000_000_000_i64;
    let sla = TaskSlaConfig::default();
    let sig = TaskWaitSignals::default();
    let store = Store::from_backend_unhooked(Arc::new(MemoryBackend::new()));
    let lead = Caller::agent("lead").unwrap();
    let step_cap_err = "worker 'worker-256-a2' exited without completing review handoff: [turn step cap reached: step 101 exceeds max_steps_per_turn 100]";

    // 1. Non-blocked (todo) retry-capped task preserves compact cause while list strips raw error.
    let retry_node = store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("t-retry".into()),
                tags: vec![TAG_TASK.into(), "status:todo".into()],
                body: json!({
                    "title": "Align wire contract",
                    "status": "todo",
                    "consecutive_failures": 2,
                    "circuit_open": true,
                    "parked_stage": "dispatch",
                    "last_dispatch_error": step_cap_err,
                    "updated_at_ms": now - 60_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let retry_att = classify_task_attention(AttentionInput {
        node: &retry_node,
        is_container: false,
        signals: &sig,
        unblocks_count: 2,
        sla: &sla,
        max_consecutive_failures: 2,
        now_ms: now,
    })
    .expect("retry-capped attention");
    assert_eq!(retry_att.reason, AttentionReason::Stalled);
    assert_eq!(retry_att.stall_kind, Some(StallKind::RetryCapped));
    assert!(retry_att.ask.contains("Stopped after 2 of 2 worker attempts"), "{}", retry_att.ask);
    assert!(retry_att.ask.contains("turn step cap reached"), "{}", retry_att.ask);
    let retry_json = serde_json::to_value(&retry_att).unwrap();
    assert_eq!(retry_json["stall"]["stage"], "dispatch");
    assert_eq!(retry_json["stall"]["label"], "Dispatch failed");
    assert_eq!(retry_json["stall"]["count"], 2);
    assert_eq!(retry_json["stall"]["limit"], 2);
    assert_eq!(retry_json["stall"]["circuit_open"], true);
    assert_eq!(
        retry_json["stall"]["cause"],
        "turn step cap reached: step 101 exceeds max_steps_per_turn 100"
    );
    assert_eq!(retry_json["inline_actions"], json!(["retry", "park", "defer"]));

    let graph = TaskEdgeGraph::load(&store).unwrap();
    let nodes_map = BTreeMap::new();
    let enriched = build_enriched_task_json(TaskEnrichInput {
        node: &retry_node,
        graph: &graph,
        nodes_map: &nodes_map,
        attention: Some(&retry_att),
        auto_handling: None,
        review: None,
        change: None,
        unblocks_count: 2,
        waiting_on: json!([]),
        wait_refs: &[],
        extra_blocking_ids: &[],
        include_blocker_detail: false,
        descendant_waiting: json!([]),
        fields: impromptu_tasks::query::TaskFieldsMode::Full,
        live_ids: None,
        deleted_ids: None,
    })
    .unwrap();
    assert!(enriched.get("last_dispatch_error").is_none(), "list strips raw error");
    assert!(enriched.get("blocker").is_none(), "non-blocked task keeps blocker absent");
    assert_eq!(
        enriched["attention"]["stall"]["cause"],
        "turn step cap reached: step 101 exceeds max_steps_per_turn 100"
    );

    // 2. Healthy non-stalled in_progress task with prior dispatch error stays out of Needs You.
    let healthy_node = store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("t-healthy".into()),
                tags: vec![TAG_TASK.into(), "status:in_progress".into()],
                body: json!({
                    "title": "Retrying cleanly",
                    "status": "in_progress",
                    "consecutive_failures": 1,
                    "last_dispatch_error": step_cap_err,
                    "updated_at_ms": now - 60_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(classify_task_attention(AttentionInput {
        node: &healthy_node,
        is_container: false,
        signals: &sig,
        unblocks_count: 0,
        sla: &sla,
        max_consecutive_failures: 2,
        now_ms: now,
    })
    .is_none());

    // 3. Conflict-peeled task exposes count, threshold, and conflict_files (ignoring stale dispatch error).
    let peeled_node = store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("t-peel".into()),
                tags: vec![TAG_TASK.into(), "status:in_progress".into()],
                body: json!({
                    "title": "Peeled patch",
                    "status": "in_progress",
                    "peel_count": 3,
                    "conflict_files": ["ui/src/api.rs", "ui/src/lib.rs"],
                    "last_dispatch_error": step_cap_err,
                    "updated_at_ms": now - 60_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let peeled_json = serde_json::to_value(
        classify_task_attention(AttentionInput {
            node: &peeled_node,
            is_container: false,
            signals: &sig,
            unblocks_count: 1,
            sla: &sla,
            max_consecutive_failures: 2,
            now_ms: now,
        })
        .unwrap(),
    )
    .unwrap();
    assert_eq!(peeled_json["stall_kind"], "conflict_peeled");
    assert_eq!(peeled_json["stall"]["count"], 3);
    assert_eq!(peeled_json["stall"]["limit"], 2);
    assert_eq!(peeled_json["stall"]["conflict_files"], json!(["ui/src/api.rs", "ui/src/lib.rs"]));
    assert!(peeled_json["stall"].get("cause").is_none(), "ignores stale dispatch error on peel");
    assert!(peeled_json["ask"].as_str().unwrap().contains("Pulled from merge train 3 times"));

    // 4. Idle in_review ignores stale pre-handoff last_dispatch_error and omits retry inline action.
    let idle_rev = store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("t-idle-rev".into()),
                tags: vec![TAG_TASK.into(), "status:in_review".into()],
                body: json!({
                    "title": "Quiet review",
                    "status": "in_review",
                    "last_dispatch_error": step_cap_err,
                    "updated_at_ms": now - 2_400_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let idle_rev_json = serde_json::to_value(
        classify_task_attention(AttentionInput {
            node: &idle_rev,
            is_container: false,
            signals: &sig,
            unblocks_count: 0,
            sla: &sla,
            max_consecutive_failures: 2,
            now_ms: now,
        })
        .unwrap(),
    )
    .unwrap();
    assert_eq!(idle_rev_json["stall_kind"], "idle_past_sla");
    assert_eq!(idle_rev_json["stall"]["stage"], "in_review");
    assert_eq!(idle_rev_json["stall"]["sla_ms"], sla.in_review_ms);
    assert!(idle_rev_json["stall"].get("cause").is_none(), "ignores stale dispatch error in review");
    assert_eq!(idle_rev_json["inline_actions"], json!(["defer", "park"]));

    // 5. Idle approved retains submit failure cause while omitting retry inline action.
    let idle_app = store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("t-idle-app".into()),
                tags: vec![TAG_TASK.into(), "status:approved".into()],
                body: json!({
                    "title": "Quiet approved",
                    "status": "approved",
                    "last_dispatch_error": step_cap_err,
                    "last_submit_error": "submit failed: merge conflict in file(s): a/x.rs",
                    "updated_at_ms": now - 1_200_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let idle_app_json = serde_json::to_value(
        classify_task_attention(AttentionInput {
            node: &idle_app,
            is_container: false,
            signals: &sig,
            unblocks_count: 0,
            sla: &sla,
            max_consecutive_failures: 2,
            now_ms: now,
        })
        .unwrap(),
    )
    .unwrap();
    assert_eq!(idle_app_json["stall"]["stage"], "approved");
    assert_eq!(idle_app_json["stall"]["cause"], "merge conflict in x.rs");
    assert_eq!(idle_app_json["inline_actions"], json!(["defer", "park"]));

    // 6. Approved submitted promote retry-cap omits retry inline action; blocked external includes unblock.
    let app_sub = store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("t-app-sub".into()),
                tags: vec![TAG_TASK.into(), "status:approved".into(), TAG_CIRCUIT_OPEN.into()],
                body: json!({
                    "title": "Submitted promote stall",
                    "status": "approved",
                    "submitted_change": "rev-99",
                    "parked_stage": "promote",
                    "last_promote_error": "Error: failed health probe: HTTP 503",
                    "updated_at_ms": now - 60_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let app_sub_json = serde_json::to_value(
        classify_task_attention(AttentionInput {
            node: &app_sub,
            is_container: false,
            signals: &sig,
            unblocks_count: 0,
            sla: &sla,
            max_consecutive_failures: 2,
            now_ms: now,
        })
        .unwrap(),
    )
    .unwrap();
    assert_eq!(app_sub_json["stall"]["stage"], "promote");
    assert_eq!(app_sub_json["stall"]["cause"], "HTTP 503");
    assert_eq!(app_sub_json["inline_actions"], json!(["defer", "park"]));

    let ext_blk = store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("t-ext".into()),
                tags: vec![TAG_TASK.into(), "status:blocked".into()],
                body: json!({
                    "title": "External outage",
                    "status": "blocked",
                    "blocked_kind": "external",
                    "blocked_reason": "Upstream registry unavailable",
                    "updated_at_ms": now - 60_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let ext_json = serde_json::to_value(
        classify_task_attention(AttentionInput {
            node: &ext_blk,
            is_container: false,
            signals: &sig,
            unblocks_count: 0,
            sla: &sla,
            max_consecutive_failures: 2,
            now_ms: now,
        })
        .unwrap(),
    )
    .unwrap();
    assert_eq!(ext_json["stall"]["stage"], "external");
    assert_eq!(ext_json["stall"]["cause"], "Upstream registry unavailable");
    assert_eq!(ext_json["inline_actions"], json!(["unblock", "retry", "park", "defer"]));
}

#[test]
fn remove_circuit_open_resets_retry_state_for_authorized_callers_only() {
    use impromptu_tasks::{
        classify_task_attention, AttentionInput, AttentionReason, StallKind, TaskWaitSignals,
    };

    let (eng, store, _backend, _hooks) = open_engine_with_hooks();
    let cfg = TasksConfig::default();
    let human = Caller::human("alice").unwrap();
    let lead = Caller::agent("lead").unwrap();
    let worker = Caller::agent("worker-t-cap-a2").unwrap();
    let other_worker = Caller::agent("worker-other").unwrap();

    for (id, role) in [
        ("agent:lead", "role:lead"),
        ("agent:worker-t-cap-a2", "role:worker"),
        ("agent:worker-other", "role:worker"),
    ] {
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["actor".into(), "agent".into(), role.into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    // Already-stripped `circuit-open` tag on a `todo` task retaining stale failure body fields.
    let seeded = store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("t-cap".into()),
                tags: vec![TAG_TASK.into(), "status:todo".into(), "priority:1".into()],
                body: json!({
                    "title": "Retry-capped task",
                    "status": "todo",
                    "priority": 1,
                    "circuit_open": true,
                    "circuit_opened_at_ms": 1_000,
                    "parked_stage": "dispatch",
                    "parked_reason": "step cap reached",
                    "consecutive_failures": 2,
                    "submit_consecutive_failures": 2,
                    "submit_next_retry_at_ms": 9_999,
                    "canary_failures": 1,
                    "next_canary_retry_at_ms": 9_999,
                    "last_dispatch_deferred": "wip",
                    "last_canary_deferred": "busy",
                    "dispatch_attempts": 2,
                    "last_dispatch_error": "turn step cap reached",
                    "dispatched_worker": "worker-t-cap-a2",
                    "dispatched_workers": ["worker-t-cap", "worker-t-cap-a2"],
                    "workspace_id": "dev-t-cap-a1",
                    "updated_at_ms": 2_000,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let signals = TaskWaitSignals::default();
    let classify = |node: &impromptu_core::state::Node| {
        classify_task_attention(AttentionInput {
            node,
            is_container: false,
            signals: &signals,
            unblocks_count: 1,
            sla: &cfg.sla,
            max_consecutive_failures: 2,
            now_ms: 5_000,
        })
    };
    let before = classify(&seeded).expect("seeded task is stalled");
    assert_eq!(before.reason, AttentionReason::Stalled);
    assert_eq!(before.stall_kind, Some(StallKind::RetryCapped));

    // Assigned worker and unrelated role:worker cannot reset counters or stamp circuit_reset_at_ms.
    for actor in [&worker, &other_worker] {
        let res = eng
            .update(
                actor,
                &cfg,
                TaskUpdateReq {
                    task_id: "t-cap".into(),
                    status: Some(TaskStatus::Todo),
                    remove_tags: vec![TAG_CIRCUIT_OPEN.into()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(res.node.body["circuit_open"], json!(true));
        assert_eq!(res.node.body["consecutive_failures"], json!(2));
        assert_eq!(res.node.body["parked_stage"], json!("dispatch"));
        assert!(res.node.body.get("circuit_reset_at_ms").is_none());
        assert_eq!(classify(&res.node).unwrap().stall_kind, Some(StallKind::RetryCapped));
    }

    // Human retry while still blocked or parked does not stamp a circuit reset.
    let still_blocked = eng
        .plan_update(
            &human,
            &cfg,
            &TaskUpdateReq {
                task_id: "t-cap".into(),
                status: Some(TaskStatus::Blocked),
                remove_tags: vec![TAG_CIRCUIT_OPEN.into()],
                ..Default::default()
            },
            5_000,
        )
        .unwrap();
    assert!(still_blocked.body.get("circuit_reset_at_ms").is_none());
    assert_eq!(still_blocked.body["consecutive_failures"], json!(2));

    let still_parked = eng
        .plan_update(
            &human,
            &cfg,
            &TaskUpdateReq {
                task_id: "t-cap".into(),
                status: Some(TaskStatus::Todo),
                add_tags: vec![TAG_PARKED.into()],
                remove_tags: vec![TAG_CIRCUIT_OPEN.into()],
                ..Default::default()
            },
            5_000,
        )
        .unwrap();
    assert!(still_parked.body.get("circuit_reset_at_ms").is_none());

    // Human retry onto unparked `todo` clears failure latches even without the tag, preserves
    // prior-attempt error/workspace/dispatched_worker, and stamps monotonic circuit_reset_at_ms.
    let plan1 = eng
        .plan_update(
            &human,
            &cfg,
            &TaskUpdateReq {
                task_id: "t-cap".into(),
                status: Some(TaskStatus::Todo),
                remove_tags: vec![TAG_CIRCUIT_OPEN.into()],
                comment: Some("Retry requested".into()),
                ..Default::default()
            },
            5_000,
        )
        .unwrap();
    let committed = store
        .commit_as(&human, &plan1.preconditions, &plan1.ops)
        .unwrap();
    let after = committed.nodes.into_iter().find(|n| n.id == "t-cap").unwrap();
    for key in [
        "circuit_open",
        "circuit_opened_at_ms",
        "parked_stage",
        "parked_reason",
        "consecutive_failures",
        "submit_consecutive_failures",
        "submit_next_retry_at_ms",
        "canary_failures",
        "next_canary_retry_at_ms",
        "last_dispatch_deferred",
        "last_canary_deferred",
        "dispatch_attempts",
    ] {
        assert!(after.body.get(key).is_none(), "expected {key} removed");
    }
    assert_eq!(after.body["last_dispatch_error"], json!("turn step cap reached"));
    assert_eq!(after.body["dispatched_worker"], json!("worker-t-cap-a2"));
    assert_eq!(after.body["workspace_id"], json!("dev-t-cap-a1"));
    assert_eq!(after.body["circuit_reset_at_ms"], json!(5_000));
    assert!(classify(&after).is_none(), "task must leave retry_capped stalled bucket");

    // Same-millisecond (or older-clock) second retry advances circuit_reset_at_ms monotonically.
    let plan2 = eng
        .plan_update(
            &lead,
            &cfg,
            &TaskUpdateReq {
                task_id: "t-cap".into(),
                status: Some(TaskStatus::Todo),
                remove_tags: vec![TAG_CIRCUIT_OPEN.into()],
                ..Default::default()
            },
            5_000,
        )
        .unwrap();
    assert_eq!(plan2.body["circuit_reset_at_ms"], json!(5_001));

    // Role:lead unparking a blocked + parked + circuit-open task in one update also resets it.
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("t-cap-2".into()),
                tags: vec![
                    TAG_TASK.into(),
                    "status:blocked".into(),
                    TAG_PARKED.into(),
                    TAG_CIRCUIT_OPEN.into(),
                ],
                body: json!({
                    "title": "Blocked circuit-open",
                    "status": "blocked",
                    "circuit_open": true,
                    "parked_stage": "dispatch",
                    "parked_reason": "failed twice",
                    "consecutive_failures": 2,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let unparked = eng
        .update(
            &lead,
            &cfg,
            TaskUpdateReq {
                task_id: "t-cap-2".into(),
                status: Some(TaskStatus::Todo),
                remove_tags: vec![TAG_PARKED.into(), TAG_CIRCUIT_OPEN.into()],
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!has_tag(&unparked.node.tags, TAG_PARKED));
    assert!(!has_tag(&unparked.node.tags, TAG_CIRCUIT_OPEN));
    assert!(unparked.node.body.get("circuit_open").is_none());
    assert!(unparked.node.body.get("consecutive_failures").is_none());
    assert!(unparked.node.body.get("parked_stage").is_none());
    assert!(unparked.node.body.get("parked_reason").is_none());
    assert!(unparked.node.body["circuit_reset_at_ms"].as_i64().unwrap_or(0) > 0);
    assert!(classify(&unparked.node).is_none());
}

#[test]
fn retry_and_unpark_paths_clear_parked_and_circuit_atomically_while_preserving_holds() {
    let (eng, store, _backend, _hooks) = open_engine_with_hooks();
    let cfg = TasksConfig::default();
    let human = Caller::human("alice").unwrap();
    let lead = Caller::agent("lead").unwrap();
    let worker = Caller::agent("worker-1").unwrap();

    for (id, role) in [("agent:lead", "role:lead"), ("agent:worker-1", "role:worker")] {
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["actor".into(), "agent".into(), role.into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    let seed_parked = |id: &str, status: &str, caller: &Caller| {
        store
            .node_put(
                caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec![
                        TAG_TASK.into(),
                        format!("status:{status}"),
                        TAG_PARKED.into(),
                        TAG_CIRCUIT_OPEN.into(),
                    ],
                    body: json!({
                        "title": format!("Parked {id}"),
                        "status": status,
                        "parked": true,
                        "circuit_open": true,
                        "circuit_opened_at_ms": 1_000,
                        "parked_stage": "dispatch",
                        "parked_reason": "step cap exceeded",
                        "blocked_kind": if status == "blocked" { json!("parked") } else { json!(null) },
                        "consecutive_failures": 2,
                        "canary_failures": 1,
                        "next_canary_retry_at_ms": 9_999,
                        "last_dispatch_deferred": "wip",
                        "last_canary_deferred": "busy",
                        "needs_redispatch": true,
                        "last_dispatch_error": "step cap exceeded",
                        "dispatched_worker": "worker-1",
                        "workspace_id": "dev-w1",
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    };
    let assert_fully_unparked = |node: &impromptu_core::state::Node| {
        assert!(!has_tag(&node.tags, TAG_PARKED), "{}: parked tag left", node.id);
        assert!(!has_tag(&node.tags, TAG_CIRCUIT_OPEN), "{}: circuit-open tag left", node.id);
        for key in [
            "parked",
            "circuit_open",
            "circuit_opened_at_ms",
            "parked_stage",
            "parked_reason",
            "blocked_kind",
            "consecutive_failures",
            "canary_failures",
            "next_canary_retry_at_ms",
            "last_dispatch_deferred",
            "last_canary_deferred",
            "needs_redispatch",
        ] {
            assert!(node.body.get(key).is_none_or(Value::is_null), "{}: {key} left", node.id);
        }
        assert!(
            node.body["circuit_reset_at_ms"].as_i64().unwrap_or(0) > 0,
            "{}: missing circuit_reset_at_ms",
            node.id
        );
        assert_eq!(node.body["last_dispatch_error"], json!("step cap exceeded"));
        assert_eq!(node.body["dispatched_worker"], json!("worker-1"));
        assert_eq!(node.body["workspace_id"], json!("dev-w1"));
    };

    // 1. Direct `task_update(status: 'todo')` (no remove_tags/parked_reason) unparks both
    //    `blocked + parked + circuit-open` and already-`todo + parked + circuit-open` tasks.
    seed_parked("t-direct-blk", "blocked", &lead);
    seed_parked("t-direct-todo", "todo", &lead);
    // Worker cannot self-unpark via bare `status: 'todo'`.
    let w_try = eng
        .update(
            &worker,
            &cfg,
            TaskUpdateReq {
                task_id: "t-direct-blk".into(),
                status: Some(TaskStatus::Todo),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(has_tag(&w_try.node.tags, TAG_PARKED));
    assert!(has_tag(&w_try.node.tags, TAG_CIRCUIT_OPEN));
    assert!(w_try.node.body.get("circuit_reset_at_ms").is_none());

    for (tid, actor) in [("t-direct-blk", &human), ("t-direct-todo", &lead)] {
        // Unrelated metadata update preserves parked/circuit state.
        let meta = eng
            .update(
                actor,
                &cfg,
                TaskUpdateReq {
                    task_id: tid.into(),
                    priority: Some(0),
                    comment: Some("triaging".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(has_tag(&meta.node.tags, TAG_PARKED));
        assert!(has_tag(&meta.node.tags, TAG_CIRCUIT_OPEN));
        assert_eq!(meta.node.body["parked_reason"], json!("step cap exceeded"));

        // Explicit `status: todo` clears all park/circuit latches and stamps circuit_reset_at_ms.
        let retried = eng
            .update(
                actor,
                &cfg,
                TaskUpdateReq {
                    task_id: tid.into(),
                    status: Some(TaskStatus::Todo),
                    comment: Some("Retry requested".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(retried.task.status, TaskStatus::Todo);
        assert_fully_unparked(&retried.node);
    }

    // 2. Unblocking `blocked + parked + circuit-open -> in_progress`, clearing `parked_reason: ""`,
    //    and `remove_tags: ["parked"]` each clear both `parked` + `circuit-open` and stamp reset.
    seed_parked("t-unblock-ip", "blocked", &lead);
    let ip = eng
        .update(
            &human,
            &cfg,
            TaskUpdateReq {
                task_id: "t-unblock-ip".into(),
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(ip.task.status, TaskStatus::InProgress);
    assert_fully_unparked(&ip.node);

    seed_parked("t-clear-reason", "todo", &lead);
    let cr = eng
        .update(
            &lead,
            &cfg,
            TaskUpdateReq {
                task_id: "t-clear-reason".into(),
                parked_reason: Some(String::new()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_fully_unparked(&cr.node);

    seed_parked("t-rm-parked", "todo", &lead);
    let rp = eng
        .update(
            &human,
            &cfg,
            TaskUpdateReq {
                task_id: "t-rm-parked".into(),
                remove_tags: vec![TAG_PARKED.into()],
                ..Default::default()
            },
        )
        .unwrap();
    assert_fully_unparked(&rp.node);

    // 3. Explicit `status: todo` WITH `parked_reason` sets/preserves park without reset; and
    //    `role:lead` calling `status: todo` on a human-parked task preserves the pinned human hold.
    seed_parked("t-human-hold", "blocked", &human);
    let lead_todo = eng
        .update(
            &lead,
            &cfg,
            TaskUpdateReq {
                task_id: "t-human-hold".into(),
                status: Some(TaskStatus::Todo),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(has_tag(&lead_todo.node.tags, TAG_PARKED));
    assert_eq!(lead_todo.node.body["parked_reason"], json!("step cap exceeded"));
    assert!(lead_todo.node.body.get("circuit_reset_at_ms").is_none());

    let reparked = eng
        .update(
            &human,
            &cfg,
            TaskUpdateReq {
                task_id: "t-human-hold".into(),
                status: Some(TaskStatus::Todo),
                parked_reason: Some("hold for maintenance window".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(has_tag(&reparked.node.tags, TAG_PARKED));
    assert_eq!(reparked.node.body["parked_reason"], json!("hold for maintenance window"));
    assert!(reparked.node.body.get("circuit_reset_at_ms").is_none());

    let human_release = eng
        .update(
            &human,
            &cfg,
            TaskUpdateReq {
                task_id: "t-human-hold".into(),
                status: Some(TaskStatus::Todo),
                ..Default::default()
            },
        )
        .unwrap();
    assert_fully_unparked(&human_release.node);

    // 4. Non-override role:worker (assigned or unrelated) cannot self-unpark an agent:lead-parked
    //    or circuit-open task via full Retry payload (`parked_reason: ""`, `remove_tags`) OR `tags`
    //    replacement — both `parked` and `circuit-open` tags plus `parked_reason` remain intact.
    seed_parked("t-lead-parked", "blocked", &lead);
    let other_worker = Caller::new("agent:worker-other");
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("agent:worker-other".into()),
                tags: vec!["actor".into(), "agent".into(), "role:worker".into()],
                body: json!({ "name": "worker-other", "role": "worker" }),
                expected_version: None,
            },
        )
        .unwrap();
    let assigned_worker = Caller::new("agent:worker-1");
    for actor in [&assigned_worker, &other_worker] {
        let retry_attempt = eng
            .update(
                actor,
                &cfg,
                TaskUpdateReq {
                    task_id: "t-lead-parked".into(),
                    status: Some(TaskStatus::Todo),
                    parked_reason: Some(String::new()),
                    remove_tags: vec![TAG_PARKED.into(), TAG_CIRCUIT_OPEN.into()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(has_tag(&retry_attempt.node.tags, TAG_PARKED));
        assert!(has_tag(&retry_attempt.node.tags, TAG_CIRCUIT_OPEN));
        assert_eq!(retry_attempt.node.body["parked_reason"], json!("step cap exceeded"));
        assert_eq!(retry_attempt.node.body["circuit_open"], json!(true));
        assert_eq!(retry_attempt.node.body["consecutive_failures"], json!(2));
        assert!(retry_attempt.node.body.get("circuit_reset_at_ms").is_none());

        let replace_attempt = eng
            .update(
                actor,
                &cfg,
                TaskUpdateReq {
                    task_id: "t-lead-parked".into(),
                    tags: Some(vec!["keep".into()]),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(has_tag(&replace_attempt.node.tags, "keep"));
        assert!(has_tag(&replace_attempt.node.tags, TAG_PARKED));
        assert!(has_tag(&replace_attempt.node.tags, TAG_CIRCUIT_OPEN));
        assert_eq!(replace_attempt.node.body["parked_reason"], json!("step cap exceeded"));
        assert!(replace_attempt.node.body.get("circuit_reset_at_ms").is_none());
    }
}

#[tokio::test]
async fn task_dependency_sequencing_parked_reason_routes_to_blocked_reason_and_auto_unblocks() {
    use impromptu_tasks::{create_task_in_store, update_task_in_store};

    let (store, _, _) = open_hooked_store_with_roles(vec!["lead".into()]);
    let cfg = TasksConfig::default();
    let lead = Caller::agent("lead").unwrap();
    let worker = Caller::agent("worker-seq").unwrap();
    for (id, role) in [("lead", "role:lead"), ("worker-seq", "role:worker")] {
        store
            .node_put(
                &Caller::store(),
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["actor".into(), "agent".into(), role.into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    // Create two M2a prerequisite slices plus M2b/M3 downstream cards whose sequencing note was
    // passed in `parked_reason` (live Diff Mode `task-254` / `task-255` regression shape).
    for id in ["task-0256", "task-0300"] {
        create_task_in_store(
            &store,
            &lead,
            TaskCreateReq {
                id: Some(id.into()),
                title: format!("Slice {id}"),
                status: Some(TaskStatus::Todo),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let m2b = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("task-0254".into()),
            title: "Diff Mode M2b UI".into(),
            status: Some(TaskStatus::Blocked),
            blocked_kind: Some(BlockedKind::Dependency),
            depends_on: vec!["task-0256".into(), "task-0300".into()],
            parked_reason: Some(
                "Sequenced immediately after prerequisite wave-1/M2a slices land at @HEAD.".into(),
            ),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!has_tag(&m2b.node.tags, TAG_PARKED), "tags: {:?}", m2b.node.tags);
    assert_eq!(m2b.task.parked_reason, None);
    assert_eq!(m2b.task.blocked_kind, Some(BlockedKind::Dependency));
    assert_eq!(
        m2b.task.blocked_reason.as_deref(),
        Some("Sequenced immediately after prerequisite wave-1/M2a slices land at @HEAD.")
    );

    let m3 = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("task-0255".into()),
            title: "Diff Mode M3 validation".into(),
            status: Some(TaskStatus::Blocked),
            depends_on: vec!["task-0254".into()],
            parked_reason: Some("Sequenced immediately after task-0254 is submitted.".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!has_tag(&m3.node.tags, TAG_PARKED), "tags: {:?}", m3.node.tags);
    assert_eq!(m3.task.parked_reason, None);
    assert_eq!(m3.task.blocked_kind, Some(BlockedKind::Dependency));
    assert_eq!(
        m3.task.blocked_reason.as_deref(),
        Some("Sequenced immediately after task-0254 is submitted.")
    );

    // Non-dependency holds (human approval, explicit BlockedKind::Parked, or lead-set park edited
    // by a worker) must keep `TAG_PARKED` intact.
    let human_hold = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("task-0260".into()),
            title: "Needs owner sign-off".into(),
            status: Some(TaskStatus::Blocked),
            depends_on: vec!["task-0256".into()],
            parked_reason: Some(
                "Sequenced after task-0256; also waiting on human:owner approval.".into(),
            ),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(has_tag(&human_hold.node.tags, TAG_PARKED));
    assert!(human_hold.task.parked_reason.is_some());

    let worker_spoof = update_task_in_store(
        &store,
        &worker,
        &cfg,
        TaskUpdateReq {
            task_id: "task-0260".into(),
            parked_reason: Some("Sequenced after task-0256".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        has_tag(&worker_spoof.node.tags, TAG_PARKED),
        "non-override worker must never strip lead-set TAG_PARKED via sequencing parked_reason"
    );

    // Lead updating an unparked task to `status:blocked` with `depends_on` + sequencing
    // `parked_reason` also demotes cleanly.
    let upd_seq = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("task-0261".into()),
            title: "Updated consumer".into(),
            status: Some(TaskStatus::Todo),
            ..Default::default()
        },
    )
    .unwrap();
    let upd_seq = update_task_in_store(
        &store,
        &lead,
        &cfg,
        TaskUpdateReq {
            task_id: upd_seq.task.id,
            status: Some(TaskStatus::Blocked),
            depends_on: Some(vec!["task-0256".into()]),
            parked_reason: Some("Blocked on task-0256 landing.".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!has_tag(&upd_seq.node.tags, TAG_PARKED));
    assert_eq!(upd_seq.task.parked_reason, None);
    assert_eq!(upd_seq.task.blocked_reason.as_deref(), Some("Blocked on task-0256 landing."));

    // Completing M2a auto-unblocks M2b (and `task-0261`), while keeping `task-0260` parked;
    // completing M2b then cascades auto-unblock to M3.
    for id in ["task-0256", "task-0300"] {
        update_task_in_store(
            &store,
            &lead,
            &cfg,
            TaskUpdateReq { task_id: id.into(), status: Some(TaskStatus::Done), ..Default::default() },
        )
        .unwrap();
    }
    let m2b_after = store.node_get("task-0254").unwrap().unwrap();
    assert_eq!(m2b_after.body["status"], json!("todo"));
    assert_eq!(store.node_get("task-0261").unwrap().unwrap().body["status"], json!("todo"));
    assert_eq!(store.node_get("task-0260").unwrap().unwrap().body["status"], json!("blocked"));
    assert_eq!(store.node_get("task-0255").unwrap().unwrap().body["status"], json!("blocked"));

    update_task_in_store(
        &store,
        &lead,
        &cfg,
        TaskUpdateReq {
            task_id: "task-0254".into(),
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(store.node_get("task-0255").unwrap().unwrap().body["status"], json!("todo"));
}

#[test]
fn task_decide_three_part_packet_validation_event_and_history() {
    let (eng, store, _backend, _hooks) = open_engine_with_hooks();
    let worker = Caller::agent("worker-1").unwrap();
    let human = Caller::human("alice").unwrap();

    eng.create(
        &worker,
        TaskCreateReq {
            id: Some("t-dec-3p".into()),
            title: "Choose migration strategy".into(),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();

    // Reject when both question and why_blocked are empty.
    let empty_err = eng
        .decide(
            &worker,
            TaskDecideReq {
                task_id: "t-dec-3p".into(),
                action: TaskDecideAction::Open,
                options: vec!["A".into(), "B".into()],
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(empty_err.contains("question or why_blocked"), "got: {empty_err}");

    // Reject non-human or malformed decider principals.
    for bad in ["agent:lead", "role:reviewer", "human:", "human:..bad", "human:a/b", "human:.dot"] {
        let err = eng
            .decide(
                &worker,
                TaskDecideReq {
                    task_id: "t-dec-3p".into(),
                    action: TaskDecideAction::Open,
                    why_blocked: Some("Need sign-off".into()),
                    decider: Some(bad.into()),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert!(err.contains("decider"), "bad={bad} got: {err}");
    }

    // Open with why_blocked only (no explicit question) + options + recommendation + decider.
    let opened = eng
        .decide(
            &worker,
            TaskDecideReq {
                task_id: "t-dec-3p".into(),
                action: TaskDecideAction::Open,
                kind: Some(DecisionKind::Choice),
                why_blocked: Some("  Dual-write adds latency until cutover.  ".into()),
                options: vec![" Dual-write ".into(), "".into(), "Cut over directly".into()],
                recommendation: Some("Cut over directly — zero rollback drift".into()),
                decider: Some("Human:Alice".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(opened.task.status, TaskStatus::NeedsDecision);
    let dec = opened.task.decision.expect("open decision");
    assert_eq!(dec.question, "Dual-write adds latency until cutover.");
    assert_eq!(dec.why_blocked.as_deref(), Some("Dual-write adds latency until cutover."));
    assert_eq!(dec.options, vec!["Dual-write", "Cut over directly"]);
    assert_eq!(dec.recommendation.as_deref(), Some("Cut over directly — zero rollback drift"));
    assert_eq!(dec.decider.as_deref(), Some("human:alice"));
    assert_eq!(dec.resume_status, TaskStatus::InProgress);

    let events = store.events_since(0, Some(100)).unwrap();
    let ev = events
        .iter()
        .rev()
        .find(|e| e.kind == EVENT_TASK_NEEDS_DECISION && e.target == "t-dec-3p")
        .expect("task.needs_decision event");
    assert_eq!(ev.payload["why_blocked"], json!("Dual-write adds latency until cutover."));
    assert_eq!(ev.payload["options"], json!(["Dual-write", "Cut over directly"]));
    assert_eq!(ev.payload["recommendation"], json!("Cut over directly — zero rollback drift"));
    assert_eq!(ev.payload["decider"], json!("human:alice"));

    // Resolve preserves 3-part metadata in decision_history and resumes status.
    let resolved = eng
        .decide(
            &human,
            TaskDecideReq {
                task_id: "t-dec-3p".into(),
                action: TaskDecideAction::Resolve,
                decision_id: Some(dec.id.clone()),
                answer: Some("Cut over directly".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(resolved.task.status, TaskStatus::InProgress);
    assert!(resolved.task.decision.is_none());
    let rec = resolved.task.decision_history.last().expect("history entry");
    assert_eq!(rec.why_blocked.as_deref(), Some("Dual-write adds latency until cutover."));
    assert_eq!(rec.recommendation.as_deref(), Some("Cut over directly — zero rollback drift"));
    assert_eq!(rec.decider.as_deref(), Some("human:alice"));
    assert_eq!(rec.answer, "Cut over directly");
    assert_eq!(rec.resolved_by, "human:alice");
}

#[test]
fn bind_discussion_thread_cas_and_shared_thread_resolution() {
    use impromptu_tasks::bind_discussion_thread_in_store;
    use impromptu_tasks::query::{
        is_shared_discussion_thread, task_activity_thread_id, task_thread_id,
    };

    let (eng, store, _backend, _hooks) = open_engine_with_hooks();
    let human = Caller::human("alice").unwrap();

    for mid in ["msg-root-1", "msg-root-2", "msg-act-1", "msg-orig-1"] {
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some(mid.into()),
                    tags: vec!["message".into()],
                    body: json!({ "body": format!("hello {mid}"), "author": "human:alice" }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    eng.create(
        &human,
        TaskCreateReq {
            id: Some("t-lazy".into()),
            title: "Standalone 0:1 task".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let before = store.node_get("t-lazy").unwrap().unwrap();
    assert_eq!(task_thread_id(&before), None);

    // First CAS bind wins; second concurrent candidate returns the live winner.
    assert_eq!(
        bind_discussion_thread_in_store(&store, &human, "t-lazy", "msg-root-1").unwrap(),
        "msg-root-1"
    );
    assert_eq!(
        bind_discussion_thread_in_store(&store, &human, "t-lazy", "msg-root-2").unwrap(),
        "msg-root-1"
    );

    // If the bound thread root is soft-deleted, rebinding moves to the new live candidate.
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::DeleteNode {
                id: "msg-root-1".into(),
                actor: human.principal.clone(),
            }],
        )
        .unwrap();
    assert_eq!(
        bind_discussion_thread_in_store(&store, &human, "t-lazy", "msg-root-2").unwrap(),
        "msg-root-2"
    );

    // Mirrored activity_thread_id is excluded from task_thread_id, falling back to origin_thread_id.
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("t-act-only".into()),
                tags: vec!["task".into(), "status:todo".into()],
                body: json!({
                    "title": "With activity thread",
                    "status": "todo",
                    "thread_id": "msg-act-1",
                    "activity_thread_id": "msg-act-1",
                    "origin_thread_id": "msg-orig-1",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let act_node = store.node_get("t-act-only").unwrap().unwrap();
    assert_eq!(task_activity_thread_id(&act_node).as_deref(), Some("msg-act-1"));
    assert_eq!(task_thread_id(&act_node).as_deref(), Some("msg-orig-1"));

    // 1:1 vs 1:N shared discussion detection (ignoring superseded siblings).
    put_edge(&store, &human, "t-act-only", "msg-orig-1", EDGE_KIND_DERIVED_FROM).unwrap();
    assert!(!is_shared_discussion_thread(
        &store,
        "t-act-only",
        Some("msg-orig-1"),
        &["node:msg-orig-1".into()],
        std::slice::from_ref(&act_node),
    ));
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("t-sib-sup".into()),
                tags: vec!["task".into(), "status:done".into(), TAG_SUPERSEDED.into()],
                body: json!({ "title": "Old sibling", "status": "done", "origin_thread_id": "msg-orig-1" }),
                expected_version: None,
            },
        )
        .unwrap();
    put_edge(&store, &human, "t-sib-sup", "msg-orig-1", EDGE_KIND_DERIVED_FROM).unwrap();
    assert!(!is_shared_discussion_thread(
        &store,
        "t-act-only",
        Some("msg-orig-1"),
        &["node:msg-orig-1".into()],
        std::slice::from_ref(&act_node),
    ));
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("t-sib-live".into()),
                tags: vec!["task".into(), "status:done".into()],
                body: json!({ "title": "Done sibling", "status": "done", "origin_thread_id": "msg-orig-1" }),
                expected_version: None,
            },
        )
        .unwrap();
    put_edge(&store, &human, "t-sib-live", "msg-orig-1", EDGE_KIND_DERIVED_FROM).unwrap();
    assert!(is_shared_discussion_thread(
        &store,
        "t-act-only",
        Some("msg-orig-1"),
        &["node:msg-orig-1".into()],
        std::slice::from_ref(&act_node),
    ));
}

#[test]
fn activity_target_excludes_human_origins_and_nudge_preserves_progress_and_fences() {
    use impromptu_tasks::query::{
        format_task_unblock_nudge, resolve_live_activity_target, task_nudge_cooldown_until_ms,
        TaskNudgeContext, TASK_NUDGE_COOLDOWN_MS,
    };
    use impromptu_tasks::{
        last_progress_ms_of, record_task_nudge_in_store, RecordTaskNudge, EDGE_KIND_REPLIES_TO,
    };

    let (_eng, store, _backend, _hooks) = open_engine_with_hooks();
    let human = Caller::human("alice").unwrap();
    let agent = Caller::agent("lead").unwrap();
    let put = |caller: &Caller, id: &str, tags: &[&str], body: serde_json::Value| {
        store
            .node_put(
                caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    body,
                    expected_version: None,
                },
            )
            .unwrap()
    };

    put(&human, "msg-h", &["message", "channel:main"], json!({ "body": "Hi", "author": "human:alice" }));
    put(&agent, "msg-h-reply", &["message", "channel:main"], json!({ "body": "On it" }));
    put_edge(&store, &agent, "msg-h-reply", "msg-h", EDGE_KIND_REPLIES_TO).unwrap();
    put(&human, "fb-1", &["message", "feedback", "channel:imp::flywheel"], json!({ "body": "Bug" }));
    put(&agent, "br-1", &["message", "branch"], json!({ "body": "Fork", "isolated": true }));
    put(&agent, "msg-derived", &["message", "channel:main"], json!({ "body": "Origin" }));
    put(&agent, "msg-disc", &["message", "channel:main"], json!({ "body": "Discuss" }));
    put(&agent, "msg-unrelated", &["message", "channel:main"], json!({ "body": "Other" }));
    put(
        &agent,
        "msg-task-root",
        &["message", "channel:imp::flywheel"],
        json!({ "body": "[task] t-ok created (todo, P1): Ok", "node_id": "t-ok", "channel": "imp::flywheel" }),
    );

    // Every unsafe candidate (human root, agent reply to human root, feedback, branch,
    // derived_from, discussion_thread_id, unrelated fallback thread_id) returns None.
    for (idx, cand) in ["msg-h", "msg-h-reply", "fb-1", "br-1", "msg-derived", "msg-disc"].iter().enumerate() {
        let tid = format!("t-bad-{idx}");
        let t = put(
            &human,
            &tid,
            &["task", "status:blocked"],
            json!({
                "title": "Bad",
                "status": "blocked",
                "channel": "ops",
                "activity_thread_id": cand,
                "discussion_thread_id": "msg-disc",
                "thread_id": "msg-unrelated",
            }),
        );
        put_edge(&store, &human, &tid, "msg-derived", EDGE_KIND_DERIVED_FROM).unwrap();
        assert_eq!(resolve_live_activity_target(&store, &t).unwrap(), (None, Some("ops".into())), "cand={cand}");
    }

    // Task-bound legacy thread_id resolves when activity_thread_id is unset.
    let t_ok = put(
        &human,
        "t-ok",
        &["task", "status:in_review"],
        json!({ "title": "Fix ```fence``` and @alice", "status": "in_review", "thread_id": "msg-task-root" }),
    );
    assert_eq!(
        resolve_live_activity_target(&store, &t_ok).unwrap(),
        (Some("msg-task-root".into()), Some("imp::flywheel".into())),
    );

    // Recording a nudge on a task lacking body progress keys preserves prev_progress_ms.
    let t_legacy = put(
        &human,
        "t-legacy",
        &["task", "status:in_review"],
        json!({ "title": "Legacy", "status": "in_review" }),
    );
    let reply = put(&human, "msg-nudge-1", &["message"], json!({ "body": "[unblock]", "node_id": "t-legacy" }));
    let old_prog = 1_700_000_000_000;
    let nudged_at = 1_700_003_600_000;
    let (bound, ver) = record_task_nudge_in_store(
        &store,
        &human,
        &RecordTaskNudge {
            task_id: &t_legacy.id,
            live_thread_id: None,
            reply_msg: &reply,
            nudged_at_ms: nudged_at,
            prev_progress_ms: old_prog,
        },
    )
    .unwrap();
    assert_eq!(bound, "msg-nudge-1");
    let fresh = store.node_get("t-legacy").unwrap().unwrap();
    assert_eq!(fresh.version, ver);
    assert_eq!(last_progress_ms_of(&fresh), old_prog);
    assert_eq!(resolve_live_activity_target(&store, &fresh).unwrap().0.as_deref(), Some("msg-nudge-1"));
    assert_eq!(
        task_nudge_cooldown_until_ms(&fresh, nudged_at + 1_000),
        Some(nudged_at + TASK_NUDGE_COOLDOWN_MS),
    );
    assert_eq!(task_nudge_cooldown_until_ms(&fresh, nudged_at + TASK_NUDGE_COOLDOWN_MS), None);
    // Far-future timestamp (> 60s skew) does not wedge nudging forever.
    assert_eq!(task_nudge_cooldown_until_ms(&fresh, nudged_at - 120_000), None);

    // Embedded triple backticks widen the outer fence to 4 backticks.
    let formatted = format_task_unblock_nudge(&TaskNudgeContext {
        task: &t_ok,
        attention: None,
        blocker: None,
        change: None,
        unresolved_deps: &["t-dep-1".into()],
        waiting_on: &["role:reviewer".into()],
        unblocks_count: 2,
        requested_by: "human:alice",
    });
    assert!(formatted.contains("````text\n"), "{formatted}");
    assert!(formatted.contains("unresolved_deps: t-dep-1"), "{formatted}");
    assert!(formatted.contains("waiting_on: role:reviewer"), "{formatted}");
    assert!(formatted.contains("unblocks: 2"), "{formatted}");
}

#[test]
fn pipeline_default_tab_and_embedded_lazy_chunk_are_registered() {
    assert_eq!(TaskDefaultTab::default(), TaskDefaultTab::Pipeline);
    assert_eq!(TasksConfig::default().default_tab, TaskDefaultTab::Pipeline);
    assert_eq!(TaskDefaultTab::Pipeline.normalized(), TaskDefaultTab::Pipeline);
    assert_eq!(TaskDefaultTab::Global.normalized(), TaskDefaultTab::Pipeline);
    assert_eq!(TaskDefaultTab::Auto.normalized(), TaskDefaultTab::Pipeline);
    assert_eq!(TaskDefaultTab::Attention.normalized(), TaskDefaultTab::Pipeline);
    assert_eq!(TaskDefaultTab::Explore.normalized(), TaskDefaultTab::Explore);
    for (raw, expected) in [
        ("\"pipeline\"", TaskDefaultTab::Pipeline),
        ("\"explore\"", TaskDefaultTab::Explore),
        ("\"global\"", TaskDefaultTab::Global),
        ("\"auto\"", TaskDefaultTab::Auto),
        ("\"attention\"", TaskDefaultTab::Attention),
    ] {
        let parsed: TaskDefaultTab = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed, expected);
        assert_eq!(serde_json::to_string(&parsed).unwrap(), raw);
    }
    let pkg_root = {
        let has_bundle = |d: &std::path::Path| {
            d.join("plugin.toml").is_file() && d.join("ui/dist/tasks_pipeline.js").is_file()
        };
        option_env!("CARGO_MANIFEST_DIR")
            .map(std::path::PathBuf::from)
            .filter(|d| has_bundle(d))
            .or_else(|| {
                std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(std::path::Path::to_path_buf))
                    .filter(|d| has_bundle(d))
            })
            .or_else(|| {
                let srcdir = std::env::var("TEST_SRCDIR").ok()?;
                let ws = std::env::var("TEST_WORKSPACE").unwrap_or_else(|_| "_main".into());
                let mut stack = vec![std::path::Path::new(&srcdir).join(ws)];
                while let Some(dir) = stack.pop() {
                    let cand = dir.join("packages/tasks");
                    if has_bundle(&cand) {
                        return Some(cand);
                    }
                    if let Ok(rd) = std::fs::read_dir(&dir) {
                        for entry in rd.flatten() {
                            if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                                stack.push(entry.path());
                            }
                        }
                    }
                }
                None
            })
            .expect("locate packages/tasks bundle root via CARGO_MANIFEST_DIR or TEST_SRCDIR")
    };
    for rel in ["ui/dist/tasks_pipeline.js", "ui/dist/tasks_explore.js"] {
        let bytes = std::fs::read(pkg_root.join(rel))
            .unwrap_or_else(|e| panic!("{rel} must exist in packages/tasks bundle: {e}"));
        assert!(!bytes.is_empty(), "{rel} must be non-empty");
    }
}

#[test]
fn partition_auto_handled_tasks_separates_active_automation_from_halted_stalls() {
    use impromptu_tasks::query::{
        assemble_tasks_summary, read_task_automation_state, AutomationStateKeys,
        SummaryAssembleInput,
    };
    use impromptu_tasks::{
        classify_task_attention, partition_auto_handled_tasks, AttentionInput, AutoHandlingKind,
        BadgePreset, BadgeTone, StallActorState, TaskAutomationState, TaskEdgeGraph,
        TaskSlaConfig, TaskWaitSignals, TasksConfig,
    };
    use std::collections::{BTreeMap, BTreeSet};

    let now = 1_800_000_000_000_i64;
    let sla = TaskSlaConfig::default();
    let store = Store::from_backend_unhooked(Arc::new(MemoryBackend::new()));
    let lead = Caller::agent("lead").unwrap();
    let owner = Caller::human("owner").unwrap();
    let put = |id: &str, tags: &[&str], body: serde_json::Value| {
        store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    body,
                    expected_version: None,
                },
            )
            .unwrap()
    };

    let tasks = vec![
        put("t-run", &["task", "status:in_progress"], json!({
            "title": "Long run", "status": "in_progress", "updated_at_ms": now - 2_400_000,
        })),
        put("t-rev", &["task", "status:in_review"], json!({
            "title": "Long review", "status": "in_review", "updated_at_ms": now - 2_400_000,
        })),
        put("t-retry-live", &["task", "status:in_progress"], json!({
            "title": "Retry live", "status": "in_progress", "consecutive_failures": 1,
            "updated_at_ms": now - 2_400_000,
        })),
        put("t-retry-cap-live", &["task", "status:in_progress"], json!({
            "title": "Retry cap with live worker", "status": "in_progress",
            "dispatch_attempts": 2, "max_attempts": 2, "updated_at_ms": now - 60_000,
        })),
        put("t-retry-q", &["task", "status:in_progress"], json!({
            "title": "Retry queued", "status": "in_progress", "auto_dispatched": true,
            "needs_redispatch": true, "consecutive_failures": 1, "updated_at_ms": now - 2_400_000,
        })),
        put("t-peel-live", &["task", "status:in_progress"], json!({
            "title": "Peel live", "status": "in_progress", "peel_count": 2,
            "conflict_files": ["a.rs"], "updated_at_ms": now - 60_000,
        })),
        put("t-peel-q", &["task", "status:in_progress"], json!({
            "title": "Peel queued", "status": "in_progress", "peel_count": 2,
            "auto_dispatched": true, "needs_redispatch": true, "updated_at_ms": now - 60_000,
        })),
        put("t-peel-todo", &["task", "status:todo"], json!({
            "title": "Peel requeued todo", "status": "todo", "peel_count": 2,
            "updated_at_ms": now - 60_000,
        })),
        put("t-app-land", &["task", "status:approved"], json!({
            "title": "Approved batch", "status": "approved", "pending_change": "c-1",
            "updated_at_ms": now - 1_500_000,
        })),
        put("t-app-retry", &["task", "status:approved"], json!({
            "title": "Approved submit retry", "status": "approved", "pending_change": "c-2",
            "submit_consecutive_failures": 1, "submit_next_retry_at_ms": now + 60_000,
            "updated_at_ms": now - 1_500_000,
        })),
        put("t-app-prom", &["task", "status:approved"], json!({
            "title": "Submitted promote", "status": "approved", "submitted_change": "c-3",
            "updated_at_ms": now - 1_500_000,
        })),
        put("t-app-canary", &["task", "status:approved"], json!({
            "title": "Submitted canary retry", "status": "approved", "submitted_change": "c-4",
            "next_canary_retry_at_ms": now + 60_000, "updated_at_ms": now - 1_500_000,
        })),
        // Truly halted tasks:
        put("t-halt-co", &["task", "status:in_progress", "circuit-open"], json!({
            "title": "Circuit open even if actor working", "status": "in_progress",
            "consecutive_failures": 2, "updated_at_ms": now - 60_000,
        })),
        put("t-halt-cap", &["task", "status:todo"], json!({
            "title": "Retry capped offline", "status": "todo",
            "consecutive_failures": 2, "updated_at_ms": now - 60_000,
        })),
        put("t-halt-ext", &["task", "status:blocked"], json!({
            "title": "External block", "status": "blocked", "blocked_kind": "external",
            "blocked_reason": "CI down", "updated_at_ms": now - 60_000,
        })),
        put("t-halt-off", &["task", "status:in_progress"], json!({
            "title": "Offline worker", "status": "in_progress", "dispatched_worker": "w-off",
            "updated_at_ms": now - 2_400_000,
        })),
        put("t-halt-peel", &["task", "status:in_progress"], json!({
            "title": "Unqueued peel", "status": "in_progress", "peel_count": 2,
            "updated_at_ms": now - 60_000,
        })),
    ];

    let build_atts = || {
        let mut map = BTreeMap::new();
        let sig = TaskWaitSignals { swarm_active: true, ..Default::default() };
        for n in &tasks {
            let mut att = classify_task_attention(AttentionInput {
                node: n, is_container: false, signals: &sig, unblocks_count: 0,
                sla: &sla, max_consecutive_failures: 2, now_ms: now,
            }).expect("every fixture hits a stall threshold");
            let state = match n.id.as_str() {
                "t-run" | "t-rev" | "t-retry-live" | "t-retry-cap-live" | "t-peel-live" | "t-halt-co" => {
                    Some(StallActorState::Working)
                }
                "t-halt-cap" | "t-halt-off" => Some(StallActorState::Offline),
                _ => None,
            };
            if let Some(s) = att.stall.as_mut() {
                s.actor_state = state;
            }
            map.insert(n.id.clone(), att);
        }
        map
    };

    let mut atts = build_atts();
    let ah = partition_auto_handled_tasks(
        &tasks,
        &mut atts,
        TaskAutomationState { dispatch_active: true, submit_active: true, promote_active: true },
        |id| (id == "t-app-land").then_some(("9", "verifying")),
        2,
        now,
    );
    assert_eq!(ah["t-run"].kind, AutoHandlingKind::LongRunning);
    assert_eq!(ah["t-run"].label, "Long-running");
    assert_eq!(ah["t-rev"].kind, AutoHandlingKind::LongRunning);
    assert_eq!(ah["t-rev"].label, "Long-running review");
    assert_eq!(ah["t-retry-live"].kind, AutoHandlingKind::AutoRetrying);
    assert_eq!(ah["t-retry-cap-live"].kind, AutoHandlingKind::AutoRetrying);
    assert_eq!(ah["t-retry-q"].kind, AutoHandlingKind::AutoRetrying);
    assert_eq!(ah["t-peel-live"].kind, AutoHandlingKind::AutoRebasing);
    assert_eq!(ah["t-peel-q"].kind, AutoHandlingKind::AutoRebasing);
    assert_eq!(ah["t-peel-todo"].kind, AutoHandlingKind::AutoRebasing);
    assert_eq!(ah["t-app-land"].kind, AutoHandlingKind::AutoLanding);
    assert_eq!(ah["t-app-land"].summary, "In merge train batch #9 (verifying)");
    assert_eq!(ah["t-app-retry"].kind, AutoHandlingKind::AutoRetrying);
    assert_eq!(ah["t-app-prom"].kind, AutoHandlingKind::AutoLanding);
    assert_eq!(ah["t-app-canary"].kind, AutoHandlingKind::AutoRetrying);
    let halted: Vec<&str> = atts.keys().map(String::as_str).collect();
    assert_eq!(halted, vec!["t-halt-cap", "t-halt-co", "t-halt-ext", "t-halt-off", "t-halt-peel"]);

    // With all lanes paused/inactive, only tasks with an actively working actor stay auto-handled.
    let mut paused_atts = build_atts();
    let paused_ah = partition_auto_handled_tasks(
        &tasks, &mut paused_atts, TaskAutomationState::default(), |_| None, 2, now,
    );
    let still_auto: Vec<&str> = paused_ah.keys().map(String::as_str).collect();
    assert_eq!(still_auto, vec!["t-peel-live", "t-retry-cap-live", "t-retry-live", "t-rev", "t-run"]);
    assert_eq!(paused_atts.len(), tasks.len() - 5);

    // Summary badge stays 0/hidden/non-danger when all stalled candidates are auto-handled.
    let mut cfg = TasksConfig::default();
    cfg.badge.preset = BadgePreset::NeedsYou;
    let graph = TaskEdgeGraph::load(&store).unwrap();
    let only_auto = &tasks[..2];
    let live_ids: BTreeSet<String> = only_auto.iter().map(|n| n.id.clone()).collect();
    let sum = assemble_tasks_summary(SummaryAssembleInput {
        store_id: "default".into(), tasks_cfg: &cfg, tasks: only_auto, done_slice: &[],
        extra_count_nodes: &[], hold_signals: &BTreeMap::new(),
        proposals: &[], graph: &graph, live_ids: &live_ids, attentions: &BTreeMap::new(),
        peer_decision_count: 0, peer_review_count: 0, peer_triage_count: 0,
        merge_train: None, truncated: false, now_ms: now,
    });
    assert_eq!(sum.needs_you_counts.stalled, 0);
    assert_eq!(sum.badge.count, 0);
    assert!(sum.badge.hidden);
    assert_ne!(sum.badge.tone, BadgeTone::Danger);

    // Automation state reader honors higher control_seq pause, baseline_red, and culprit override.
    let keys = AutomationStateKeys {
        dispatch_state_key: Some("test.dispatch.state"),
        dispatch_pause_key: Some("test.dispatch.pause"),
        submit_state_key: Some("test.submit.state"),
        promote_state_key: Some("test.promote.state"),
        default_owners: &["human:owner", "agent:lead"],
    };
    store.node_put(&owner, NodePutReq {
        id: Some("state:human:owner:test.submit.state".into()),
        tags: vec!["state".into()],
        body: json!({ "paused": false, "baseline_red": { "reason": "broken" }, "control_seq": 1, "updated_at_ms": now }),
        expected_version: None,
    }).unwrap();
    store.node_put(&lead, NodePutReq {
        id: Some("state:agent:lead:test.promote.state".into()),
        tags: vec!["state".into()],
        body: json!({ "paused": false, "blocked_culprit_rev": 55, "control_seq": 1, "override_culprit_seq": 0, "updated_at_ms": now + 100 }),
        expected_version: None,
    }).unwrap();
    store.node_put(&owner, NodePutReq {
        id: Some("state:human:owner:test.promote.state".into()),
        tags: vec!["state".into()],
        body: json!({ "paused": false, "control_seq": 2, "override_culprit_seq": 1, "overridden_culprit_rev": 55, "updated_at_ms": now }),
        expected_version: None,
    }).unwrap();
    store.node_put(&lead, NodePutReq {
        id: Some("state:agent:lead:test.dispatch.state".into()),
        tags: vec!["state".into()],
        body: json!({ "circuit_open": true, "updated_at_ms": now }),
        expected_version: None,
    }).unwrap();
    let mut watched = BTreeSet::new();
    let st = read_task_automation_state(&store, &keys, &mut watched).unwrap();
    assert_eq!(st, TaskAutomationState { dispatch_active: false, submit_active: false, promote_active: true });
    assert!(watched.contains("state:agent:lead:test.dispatch.pause"));
}

#[test]
fn multi_user_viewer_handles_strict_isolation_and_single_user_parity() {
    use impromptu_tasks::query::ViewerHandles;

    // Solo SingleUser default preserves owner + human compatibility.
    let solo = ViewerHandles::default();
    assert!(!solo.is_strict());
    assert!(solo.matches_human_id("owner"));
    assert!(solo.matches_human_id("human:owner"));
    assert!(solo.matches_principal("human:owner"));
    assert!(solo.matches_principal("human"));
    assert!(solo.matches_role("owner"));
    assert!(solo.matches_role("human"));
    assert!(!solo.matches_human_id("bob"));

    // Strict MultiUser handle set for Alice never widens to owner, human, or Bob.
    let mut alice = ViewerHandles::strict_for_human("human:alice");
    assert!(alice.is_strict());
    assert!(alice.matches_human_id("alice"));
    assert!(alice.matches_human_id("human:Alice"));
    assert!(alice.matches_principal("human:alice"));
    assert!(!alice.matches_human_id("owner"));
    assert!(!alice.matches_human_id("bob"));
    assert!(!alice.matches_human_id("human"));
    assert!(!alice.matches_principal("human:owner"));
    assert!(!alice.matches_principal("human"));
    assert!(!alice.matches_principal("role:human"));
    assert!(!alice.matches_role("owner"));
    assert!(!alice.matches_role("admin"));

    // Bare "human" insertion is rejected in strict mode; explicit owner/admin roles match only when added.
    alice.insert("human");
    alice.insert_role("human");
    assert!(!alice.matches_human_id("human"));
    assert!(!alice.matches_role("human"));
    alice.insert_role("admin");
    assert!(alice.matches_role("admin"));
    assert!(alice.matches_principal("role:admin"));
    assert!(!alice.matches_role("owner"));

    // Bare/unnamed human and nested/malformed prefixes fail closed.
    for bad in ["human", "human:", "human:human", "human:human:alice", "human:@alice", "human: alice", "agent:alice"] {
        let bare = ViewerHandles::strict_for_human(bad);
        assert!(bare.handles().is_empty(), "expected empty handles for {bad:?}");
        assert!(!bare.matches_human_id("owner"));
        assert!(!bare.matches_human_id("human"));
        assert!(!bare.matches_human_id("alice"));
    }
    assert!(!alice.matches_principal("human:human:alice"));
    assert!(!alice.matches_principal("human:@alice"));
    assert!(!alice.matches_principal("role:role:admin"));
    assert!(!alice.matches_principal("agent:alice"));

    // Explicit human:owner in strict mode never widens to human, role:owner, or another user.
    let strict_owner = ViewerHandles::strict_for_human("human:owner");
    assert!(strict_owner.matches_principal("human:owner"));
    assert!(!strict_owner.matches_principal("human"));
    assert!(!strict_owner.matches_principal("role:human"));
    assert!(!strict_owner.matches_role("owner"));
    assert!(!strict_owner.matches_principal("human:bob"));
}

#[test]
fn m0_2_multi_user_tasks_migrate_cli_and_engine_zero_owner_artifacts() {
    use impromptu_core::state::{NodeQuery, DEFAULT_HUMAN_PRINCIPAL};
    use impromptu_store::tools::DefaultPluginStoreHost;
    use impromptu_tasks::{run_migrate_cli, run_migrate_cli_with_host};

    let tmp = tempfile::tempdir().unwrap();
    let cfg_mu = tmp.path().join("mu_tasks.toml");
    std::fs::write(
        &cfg_mu,
        r#"[plugins.rbac]
enabled = true

[plugins.rbac.tenancy]
mode = "multi_user"
owners = ["human:alice"]
"#,
    )
    .unwrap();

    // 1. Missing --principal and human:owner are rejected on MultiUser config.
    let err_missing = run_migrate_cli(&[
        "--store".into(),
        "memory".into(),
        "--config".into(),
        cfg_mu.display().to_string(),
    ])
    .unwrap_err();
    assert!(err_missing.contains("--principal") && err_missing.contains("permission denied"), "{err_missing}");

    let err_owner = run_migrate_cli(&[
        "--store".into(),
        "memory".into(),
        "--config".into(),
        cfg_mu.display().to_string(),
        "--principal".into(),
        DEFAULT_HUMAN_PRINCIPAL.into(),
    ])
    .unwrap_err();
    assert!(err_owner.contains("permission denied") && err_owner.contains(DEFAULT_HUMAN_PRINCIPAL), "{err_owner}");

    let err_mixed_human = run_migrate_cli(&[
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
        "{err_mixed_human}"
    );

    // Standalone run_migrate_cli fails closed without a host even with a valid principal.
    let err_no_host = run_migrate_cli(&[
        "--store".into(),
        "memory".into(),
        "--config".into(),
        cfg_mu.display().to_string(),
        "--principal".into(),
        "human:alice".into(),
    ])
    .expect_err("standalone run_migrate_cli must fail closed without a PluginStoreHost");
    assert!(err_no_host.contains("PluginStoreHost"), "{err_no_host}");
    assert!(run_migrate_cli(&["--help".into()]).unwrap().contains("Usage:"));

    // Explicit --principal human:alice succeeds with a host-injected PluginStoreHost.
    let ok_cli = run_migrate_cli_with_host(
        &[
            "--store".into(),
            "memory".into(),
            "--config".into(),
            cfg_mu.display().to_string(),
            "--principal".into(),
            "human:alice".into(),
        ],
        &DefaultPluginStoreHost,
    )
    .expect("explicit --principal human:alice must succeed");
    assert!(ok_cli.contains("\"dry_run\": true"), "{ok_cli}");

    // [identity].principal satisfies MultiUser migrate CLI without --principal.
    let cfg_ident = tmp.path().join("mu_tasks_ident.toml");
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
    let ok_ident = run_migrate_cli_with_host(
        &[
            "--store".into(),
            "memory".into(),
            "--config".into(),
            cfg_ident.display().to_string(),
        ],
        &DefaultPluginStoreHost,
    )
    .expect("[identity].principal must satisfy MultiUser task migrate CLI");
    assert!(ok_ident.contains("\"dry_run\": true"), "{ok_ident}");

    // 2. TaskEngine create/update/list lifecycle under human:alice + human:bob on MultiUser store
    //    produces zero human:owner nodes, tags, edges, or events.
    let store = in_memory_store().with_multi_user(true).unwrap();
    let alice = Caller::human("alice").unwrap();
    let bob = Caller::human("bob").unwrap();
    let cfg = TasksConfig::default();
    let eng = TaskEngine::new(Arc::new(store.clone()));
    let created = eng
        .create(
            &alice,
            TaskCreateReq {
                title: "Multi-user task".into(),
                description: Some("Verify zero human:owner artifacts".into()),
                allow_unbound: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    eng.update(
        &bob,
        &cfg,
        TaskUpdateReq {
            task_id: created.task.id.clone(),
            status: Some(TaskStatus::InProgress),
            expected_version: Some(created.task.version),
            ..Default::default()
        },
    )
    .unwrap();
    let listed = eng.list(TaskListReq::default()).unwrap();
    assert_eq!(listed.tasks.len(), 1);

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

#[tokio::test]
async fn approved_submitted_change_unlocks_dependents_except_requires_promoted_and_reblocks_on_rollback()
{
    use impromptu_tasks::query::{
        assemble_tasks_summary, build_enriched_task_json, build_task_unblock_nudge_body,
        SummaryAssembleInput, TaskEnrichInput, TaskNudgeBodyInput,
    };
    use impromptu_tasks::{
        build_prereq_entry, compute_task_readiness, project_workstreams, TaskEdgeGraph,
    };
    use std::collections::BTreeSet;

    let (eng, store, backend, hooks) = open_engine_with_hooks();
    let cfg = TasksConfig::default();
    let lead = Caller::new("agent:lead");
    let mk = |req: TaskCreateReq| eng.create(&lead, req).unwrap().task;

    mk(TaskCreateReq {
        id: Some("task-a".into()),
        title: "Upstream change".into(),
        allow_unbound: Some(true),
        ..Default::default()
    });
    mk(TaskCreateReq {
        id: Some("task-b".into()),
        title: "Code dependent (blocked)".into(),
        status: Some(TaskStatus::Blocked),
        blocked_kind: Some(BlockedKind::Dependency),
        blocked_reason: Some("waiting on task-a".into()),
        depends_on: vec!["task-a".into()],
        allow_unbound: Some(true),
        ..Default::default()
    });
    mk(TaskCreateReq {
        id: Some("task-c".into()),
        title: "Live cutover (requires promoted)".into(),
        status: Some(TaskStatus::Blocked),
        blocked_kind: Some(BlockedKind::Dependency),
        blocked_reason: Some("waiting on task-a".into()),
        depends_on: vec!["task-a".into()],
        tags: vec!["requires:promoted".into()],
        allow_unbound: Some(true),
        ..Default::default()
    });
    mk(TaskCreateReq {
        id: Some("task-d".into()),
        title: "Code dependent (todo)".into(),
        depends_on: vec!["task-a".into()],
        allow_unbound: Some(true),
        ..Default::default()
    });
    mk(TaskCreateReq {
        id: Some("task-e".into()),
        title: "Dependent container".into(),
        depends_on: vec!["task-a".into()],
        allow_unbound: Some(true),
        ..Default::default()
    });
    mk(TaskCreateReq {
        id: Some("task-e1".into()),
        title: "Container code leaf".into(),
        parent_id: Some("task-e".into()),
        allow_unbound: Some(true),
        ..Default::default()
    });
    mk(TaskCreateReq {
        id: Some("task-e2".into()),
        title: "Container promoted leaf".into(),
        parent_id: Some("task-e".into()),
        tags: vec!["requires:promoted".into()],
        allow_unbound: Some(true),
        ..Default::default()
    });
    mk(TaskCreateReq {
        id: Some("task-p".into()),
        title: "Promoted-gated container".into(),
        depends_on: vec!["task-a".into()],
        tags: vec!["requires:promoted".into()],
        allow_unbound: Some(true),
        ..Default::default()
    });
    mk(TaskCreateReq {
        id: Some("task-p1".into()),
        title: "Leaf under promoted container".into(),
        parent_id: Some("task-p".into()),
        allow_unbound: Some(true),
        ..Default::default()
    });
    mk(TaskCreateReq {
        id: Some("task-c-todo".into()),
        title: "Todo cutover (requires promoted)".into(),
        depends_on: vec!["task-a".into()],
        tags: vec!["requires:promoted".into()],
        allow_unbound: Some(true),
        ..Default::default()
    });
    flush_hooks(&hooks, &backend).await;

    let set_status = |id: &str, st: TaskStatus| {
        eng.update(
            &lead,
            &cfg,
            TaskUpdateReq { task_id: id.into(), status: Some(st), ..Default::default() },
        )
    };
    let patch_a = |patch: Value| {
        let cur = store.node_get("task-a").unwrap().unwrap();
        store
            .commit_as(
                &lead,
                &[Precondition::NodeVersion { id: "task-a".into(), expected: cur.version }],
                &[CommitOp::PatchNode {
                    id: "task-a".into(),
                    patch,
                    actor: lead.principal.clone(),
                }],
            )
            .unwrap();
    };
    let todo_ready_for = |ids: &[&str]| {
        let graph = TaskEdgeGraph::load(&store).unwrap();
        let nodes: Vec<_> = ids.iter().map(|id| store.node_get(id).unwrap().unwrap()).collect();
        let done: Vec<_> =
            nodes.iter().filter(|n| status_of_node(n) == TaskStatus::Done).cloned().collect();
        let live_ids: BTreeSet<String> = nodes.iter().map(|n| n.id.clone()).collect();
        assemble_tasks_summary(SummaryAssembleInput {
            store_id: "default".into(),
            tasks_cfg: &cfg,
            tasks: &nodes,
            done_slice: &done,
            extra_count_nodes: &[],
            hold_signals: &BTreeMap::new(),
            proposals: &[],
            graph: &graph,
            live_ids: &live_ids,
            attentions: &BTreeMap::new(),
            peer_decision_count: 0,
            peer_review_count: 0,
            peer_triage_count: 0,
            merge_train: None,
            truncated: false,
            now_ms: now_unix_ms(),
        })
        .todo_ready_count
    };

    // 1. Approved WITHOUT submitted_change still blocks every dependent.
    set_status("task-a", TaskStatus::Approved).unwrap();
    flush_hooks(&hooks, &backend).await;
    for id in ["task-b", "task-c", "task-d", "task-e1", "task-e2", "task-p1", "task-c-todo"] {
        assert!(!compute_task_readiness(&store, id).unwrap().ready, "{id} must stay blocked");
    }
    assert!(set_status("task-d", TaskStatus::InProgress).is_err());
    assert_eq!(status_of_node(&store.node_get("task-b").unwrap().unwrap()), TaskStatus::Blocked);
    assert_eq!(status_of_node(&store.node_get("task-c").unwrap().unwrap()), TaskStatus::Blocked);
    assert_eq!(todo_ready_for(&["task-a", "task-b", "task-c", "task-d", "task-c-todo"]), 0);

    // 2. Empty/zero/malformed submitted_change (including masking stale submitted_cl) stays blocked.
    for bad in [
        json!({ "submitted_change": "", "submitted_cl": null }),
        json!({ "submitted_change": "   ", "submitted_cl": null }),
        json!({ "submitted_change": 0, "submitted_cl": 999 }),
        json!({ "submitted_change": "0", "submitted_cl": 999 }),
        json!({ "submitted_change": "cl/0", "submitted_cl": 999 }),
        json!({ "submitted_change": {}, "submitted_cl": 999 }),
        json!({ "submitted_change": false, "submitted_cl": 999 }),
    ] {
        patch_a(bad.clone());
        flush_hooks(&hooks, &backend).await;
        assert!(
            !compute_task_readiness(&store, "task-b").unwrap().ready,
            "bad submitted_change {bad} must not unlock task-b"
        );
        assert_eq!(
            status_of_node(&store.node_get("task-b").unwrap().unwrap()),
            TaskStatus::Blocked
        );
    }

    // 3. Verified submitted_change patched onto approved task-a unlocks code dependents only.
    patch_a(json!({ "submitted_change": 1_052_001, "submitted_cl": 1_052_001 }));
    flush_hooks(&hooks, &backend).await;
    for id in ["task-b", "task-d", "task-e1"] {
        assert!(compute_task_readiness(&store, id).unwrap().ready, "{id} must unlock");
    }
    for id in ["task-c", "task-e2", "task-p1", "task-c-todo"] {
        assert!(
            !compute_task_readiness(&store, id).unwrap().ready,
            "{id} (requires:promoted) must stay blocked until done"
        );
    }
    let b_node = store.node_get("task-b").unwrap().unwrap();
    assert_eq!(status_of_node(&b_node), TaskStatus::Todo);
    assert!(b_node.body.get("blocked_kind").is_none());
    assert!(b_node.body.get("blocked_reason").is_none());
    let c_node = store.node_get("task-c").unwrap().unwrap();
    assert_eq!(status_of_node(&c_node), TaskStatus::Blocked);
    assert!(store.events_since(0, None).unwrap().iter().any(|ev| {
        ev.kind == EVENT_TASK_UNBLOCKED && ev.payload["task_id"] == "task-b"
    }));
    assert!(!store.events_since(0, None).unwrap().iter().any(|ev| {
        ev.kind == EVENT_TASK_UNBLOCKED && ev.payload["task_id"] == "task-c"
    }));

    // Summary counts task-b and task-d as ready, excluding task-c-todo (requires:promoted).
    assert_eq!(todo_ready_for(&["task-a", "task-b", "task-c", "task-d", "task-c-todo"]), 2);

    // Enriched JSON, nudge body, and workstream critical_blocker agree on submitted vs promoted.
    let graph = TaskEdgeGraph::load(&store).unwrap();
    let a_node = store.node_get("task-a").unwrap().unwrap();
    let nodes_map = BTreeMap::from([("task-a".to_string(), a_node.clone())]);
    let enrich = |node: &impromptu_core::state::Node| {
        build_enriched_task_json(TaskEnrichInput {
            node,
            graph: &graph,
            nodes_map: &nodes_map,
            attention: None,
            auto_handling: None,
            review: None,
            change: None,
            unblocks_count: 0,
            waiting_on: json!([]),
            wait_refs: &[],
            extra_blocking_ids: &[],
            include_blocker_detail: false,
            descendant_waiting: json!([]),
            fields: impromptu_tasks::query::TaskFieldsMode::Full,
            live_ids: None,
            deleted_ids: None,
        })
        .unwrap()
    };
    let b_json = enrich(&b_node);
    assert_eq!(b_json["prerequisites"][0]["state"], "submitted");
    assert_eq!(b_json["prerequisites"][0]["resolved"], true);
    let c_json = enrich(&c_node);
    assert_eq!(c_json["prerequisites"][0]["state"], "unresolved");
    assert_eq!(c_json["prerequisites"][0]["resolved"], false);
    assert!(c_json.get("blocker").is_some());

    let nudge_b = build_task_unblock_nudge_body(
        &store,
        &TaskNudgeBodyInput {
            task: &b_node,
            graph: &graph,
            attention: None,
            change: None,
            wait_refs: &[],
            waiting_on: &[],
            unblocks_count: 0,
            requested_by: "human:alice",
        },
    )
    .unwrap();
    let nudge_c = build_task_unblock_nudge_body(
        &store,
        &TaskNudgeBodyInput {
            task: &c_node,
            graph: &graph,
            attention: None,
            change: None,
            wait_refs: &[],
            waiting_on: &[],
            unblocks_count: 0,
            requested_by: "human:alice",
        },
    )
    .unwrap();
    assert!(!nudge_b.contains("task-a"), "nudge_b should omit satisfied task-a: {nudge_b}");
    assert!(nudge_c.contains("task-a"), "nudge_c should retain unresolved task-a: {nudge_c}");

    let (ws_b, _) = project_workstreams(
        std::slice::from_ref(&b_node),
        &nodes_map,
        &graph,
        &BTreeMap::new(),
        &BTreeMap::new(),
    );
    assert!(
        ws_b.iter().all(|w| w.critical_blocker.as_ref().map(|cb| cb.task_id.as_str()) != Some("task-a")),
        "submitted external task-a must not be critical_blocker for task-b: {ws_b:?}"
    );
    let c_todo_node = store.node_get("task-c-todo").unwrap().unwrap();
    let (ws_c, _) = project_workstreams(
        std::slice::from_ref(&c_todo_node),
        &nodes_map,
        &graph,
        &BTreeMap::new(),
        &BTreeMap::new(),
    );
    assert!(
        ws_c.iter().any(|w| w.critical_blocker.as_ref().map(|cb| cb.task_id.as_str()) == Some("task-a")),
        "submitted external task-a must stay critical_blocker for requires:promoted: {ws_c:?}"
    );

    // TaskDag premature-start gate allows task-d, vetoes task-c, task-e2, and task-p1.
    assert!(set_status("task-d", TaskStatus::InProgress).is_ok());
    assert!(set_status("task-c", TaskStatus::InProgress).is_err());
    assert!(set_status("task-e2", TaskStatus::InProgress).is_err());
    assert!(set_status("task-p1", TaskStatus::InProgress).is_err());

    // 4. Parking approved+submitted task-a re-blocks unstarted task-b; unparking unlocks again.
    let a_cur = store.node_get("task-a").unwrap().unwrap();
    store
        .commit_as(
            &lead,
            &[Precondition::NodeVersion { id: "task-a".into(), expected: a_cur.version }],
            &[CommitOp::AddTags {
                id: "task-a".into(),
                tags: vec![TAG_PARKED.into()],
                actor: lead.principal.clone(),
            }],
        )
        .unwrap();
    assert!(!compute_task_readiness(&store, "task-b").unwrap().ready);
    assert!(set_status("task-b", TaskStatus::InProgress).is_err());
    let a_cur = store.node_get("task-a").unwrap().unwrap();
    store
        .commit_as(
            &lead,
            &[Precondition::NodeVersion { id: "task-a".into(), expected: a_cur.version }],
            &[CommitOp::RemoveTags {
                id: "task-a".into(),
                tags: vec![TAG_PARKED.into()],
                actor: lead.principal.clone(),
            }],
        )
        .unwrap();
    assert!(compute_task_readiness(&store, "task-b").unwrap().ready);

    // 5. Promotion rollback (approved -> blocked keeping submitted_change) re-blocks unstarted B.
    set_status("task-a", TaskStatus::Blocked).unwrap();
    flush_hooks(&hooks, &backend).await;
    assert!(!compute_task_readiness(&store, "task-b").unwrap().ready);
    assert!(set_status("task-b", TaskStatus::InProgress).is_err());
    assert_eq!(todo_ready_for(&["task-a", "task-b", "task-c-todo"]), 0);
    let rb_map = BTreeMap::from([("task-a".to_string(), store.node_get("task-a").unwrap().unwrap())]);
    let rb_entry = build_prereq_entry("task-a", &rb_map);
    assert_eq!(rb_entry["state"], "unresolved");
    assert_eq!(rb_entry["resolved"], false);

    // Dual-tag status:approved + status:blocked on an unhooked node also fails closed.
    let mut dual = a_node.clone();
    dual.tags.push("status:blocked".into());
    let dual_entry = build_prereq_entry("task-a", &BTreeMap::from([("task-a".into(), dual)]));
    assert_eq!(dual_entry["state"], "unresolved");
    assert_eq!(dual_entry["resolved"], false);

    // Clearing submitted_change while returning to approved keeps B blocked; OSS SHA unlocks B.
    set_status("task-a", TaskStatus::Approved).unwrap();
    patch_a(json!({ "submitted_change": null, "submitted_cl": null }));
    assert!(!compute_task_readiness(&store, "task-b").unwrap().ready);
    patch_a(json!({ "submitted_change": "deadbeef12" }));
    assert!(compute_task_readiness(&store, "task-b").unwrap().ready);
    assert!(!compute_task_readiness(&store, "task-c").unwrap().ready);

    // 6. Full promotion to status:done auto-unblocks requires:promoted task-c and unlocks e2/p1.
    set_status("task-a", TaskStatus::Done).unwrap();
    flush_hooks(&hooks, &backend).await;
    assert_eq!(status_of_node(&store.node_get("task-c").unwrap().unwrap()), TaskStatus::Todo);
    for id in ["task-b", "task-c", "task-e2", "task-p1", "task-c-todo"] {
        assert!(compute_task_readiness(&store, id).unwrap().ready, "{id} must unlock on done");
    }
    assert!(set_status("task-c", TaskStatus::InProgress).is_ok());
    assert!(set_status("task-p1", TaskStatus::InProgress).is_ok());
}

#[tokio::test]
async fn removing_requires_promoted_auto_unblocks_submitted_dependents_via_remove_tags_and_update()
{
    let (eng, store, backend, hooks) = open_engine_with_hooks();
    let cfg = TasksConfig::default();
    let lead = Caller::new("agent:lead");
    let mk = |req: TaskCreateReq| eng.create(&lead, req).unwrap().task;
    let status_of = |id: &str| status_of_node(&store.node_get(id).unwrap().unwrap());
    let unblocked_event = |id: &str| {
        store
            .events_since(0, None)
            .unwrap()
            .into_iter()
            .any(|ev| ev.kind == EVENT_TASK_UNBLOCKED && ev.payload["task_id"] == id)
    };
    let remove_tags_op = |id: &str, tags: &[&str]| {
        let cur = store.node_get(id).unwrap().unwrap();
        store
            .commit_as(
                &lead,
                &[Precondition::NodeVersion { id: id.into(), expected: cur.version }],
                &[CommitOp::RemoveTags {
                    id: id.into(),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    actor: lead.principal.clone(),
                }],
            )
            .unwrap();
    };

    // Upstream prerequisite is approved with a verified submitted_change (not yet done).
    mk(TaskCreateReq {
        id: Some("task-a".into()),
        title: "Upstream submitted".into(),
        allow_unbound: Some(true),
        ..Default::default()
    });
    eng.update(
        &lead,
        &cfg,
        TaskUpdateReq {
            task_id: "task-a".into(),
            status: Some(TaskStatus::Approved),
            submitted_change: Some(json!("deadbeef42")),
            ..Default::default()
        },
    )
    .unwrap();

    // Leaves gated by requires:promoted (RemoveTags, task_update, and legacy raw PutNode).
    mk(TaskCreateReq {
        id: Some("task-rm-op".into()),
        title: "Leaf unlocked via RemoveTags".into(),
        status: Some(TaskStatus::Blocked),
        blocked_kind: Some(BlockedKind::Dependency),
        blocked_reason: Some("waiting on task-a".into()),
        depends_on: vec!["task-a".into()],
        tags: vec!["requires:promoted".into(), "area:ops".into()],
        allow_unbound: Some(true),
        ..Default::default()
    });
    mk(TaskCreateReq {
        id: Some("task-rm-upd".into()),
        title: "Leaf unlocked via task_update".into(),
        status: Some(TaskStatus::Blocked),
        blocked_kind: Some(BlockedKind::Dependency),
        blocked_reason: Some("waiting on task-a".into()),
        depends_on: vec!["task-a".into()],
        tags: vec!["requires:promoted".into()],
        allow_unbound: Some(true),
        ..Default::default()
    });
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("task-rm-raw".into()),
                tags: vec![TAG_TASK.into(), "status:blocked".into(), "requires:promoted".into()],
                body: json!({ "title": "Legacy raw blocked leaf", "status": "blocked" }),
                expected_version: None,
            },
        )
        .unwrap();
    eng.link(
        &lead,
        TaskLinkReq {
            task_id: "task-rm-raw".into(),
            add_depends_on: vec!["task-a".into()],
            ..Default::default()
        },
    )
    .unwrap();

    // All-blocked parent container unlocked via CommitOp::RemoveTags.
    mk(TaskCreateReq {
        id: Some("task-cp-op".into()),
        title: "Container unlocked via RemoveTags".into(),
        depends_on: vec!["task-a".into()],
        tags: vec!["requires:promoted".into()],
        allow_unbound: Some(true),
        ..Default::default()
    });
    mk(TaskCreateReq {
        id: Some("task-cp-op-1".into()),
        title: "Inherited blocked child (RemoveTags)".into(),
        parent_id: Some("task-cp-op".into()),
        status: Some(TaskStatus::Blocked),
        blocked_kind: Some(BlockedKind::Dependency),
        blocked_reason: Some("waiting on task-a".into()),
        allow_unbound: Some(true),
        ..Default::default()
    });

    // Mixed parent container (status:todo, rollup.leaf_counts.blocked > 0) unlocked via task_update.
    mk(TaskCreateReq {
        id: Some("task-cp-upd".into()),
        title: "Mixed container unlocked via task_update".into(),
        depends_on: vec!["task-a".into()],
        tags: vec!["requires:promoted".into()],
        allow_unbound: Some(true),
        ..Default::default()
    });
    mk(TaskCreateReq {
        id: Some("task-cp-upd-todo".into()),
        title: "Todo sibling".into(),
        parent_id: Some("task-cp-upd".into()),
        allow_unbound: Some(true),
        ..Default::default()
    });
    mk(TaskCreateReq {
        id: Some("task-cp-upd-blk".into()),
        title: "Inherited blocked child (task_update)".into(),
        parent_id: Some("task-cp-upd".into()),
        status: Some(TaskStatus::Blocked),
        blocked_kind: Some(BlockedKind::Dependency),
        blocked_reason: Some("waiting on task-a".into()),
        allow_unbound: Some(true),
        ..Default::default()
    });
    mk(TaskCreateReq {
        id: Some("task-cp-upd-keep".into()),
        title: "Child keeping own requires:promoted".into(),
        parent_id: Some("task-cp-upd".into()),
        status: Some(TaskStatus::Blocked),
        blocked_kind: Some(BlockedKind::Dependency),
        tags: vec!["requires:promoted".into()],
        allow_unbound: Some(true),
        ..Default::default()
    });
    let cp_own_dec = seed_open_canonical_decision(&store, &lead, "inbox_decision_cp_upd_own");
    mk(TaskCreateReq {
        id: Some("task-cp-upd-own".into()),
        title: "Owner-blocked child".into(),
        parent_id: Some("task-cp-upd".into()),
        status: Some(TaskStatus::Blocked),
        blocked_kind: Some(BlockedKind::Owner),
        decision_id: Some(cp_own_dec),
        allow_unbound: Some(true),
        ..Default::default()
    });
    flush_hooks(&hooks, &backend).await;

    for id in [
        "task-rm-op",
        "task-rm-upd",
        "task-rm-raw",
        "task-cp-op",
        "task-cp-op-1",
        "task-cp-upd-blk",
        "task-cp-upd-keep",
        "task-cp-upd-own",
    ] {
        assert_eq!(status_of(id), TaskStatus::Blocked, "{id} must start blocked");
    }
    assert_eq!(status_of("task-cp-upd"), TaskStatus::Todo);
    assert_eq!(
        store.node_get("task-cp-upd").unwrap().unwrap().body["rollup"]["leaf_counts"]["blocked"],
        json!(3)
    );

    // 1. Removing an unrelated tag keeps requires:promoted leaf blocked.
    remove_tags_op("task-rm-op", &["area:ops"]);
    flush_hooks(&hooks, &backend).await;
    assert_eq!(status_of("task-rm-op"), TaskStatus::Blocked);
    assert!(!unblocked_event("task-rm-op"));

    // 2. Removing requires:promoted via CommitOp::RemoveTags inspects payload["delta"] and unblocks.
    remove_tags_op("task-rm-op", &["requires:promoted"]);
    flush_hooks(&hooks, &backend).await;
    let rm_op = store.node_get("task-rm-op").unwrap().unwrap();
    assert_eq!(status_of_node(&rm_op), TaskStatus::Todo);
    assert!(rm_op.body.get("blocked_kind").is_none());
    assert!(rm_op.body.get("blocked_reason").is_none());
    assert!(unblocked_event("task-rm-op"));

    // 3. Removing requires:promoted via task_update (NodePut) unblocks immediately.
    eng.update(
        &lead,
        &cfg,
        TaskUpdateReq {
            task_id: "task-rm-upd".into(),
            remove_tags: vec!["requires:promoted".into()],
            ..Default::default()
        },
    )
    .unwrap();
    flush_hooks(&hooks, &backend).await;
    let rm_upd = store.node_get("task-rm-upd").unwrap().unwrap();
    assert_eq!(status_of_node(&rm_upd), TaskStatus::Todo);
    assert!(rm_upd.body.get("blocked_kind").is_none());
    assert!(rm_upd.body.get("blocked_reason").is_none());
    assert!(unblocked_event("task-rm-upd"));

    // 4. Raw PutNode dropping requires:promoted on a legacy blocked_kind=None leaf unblocks.
    let raw_cur = store.node_get("task-rm-raw").unwrap().unwrap();
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("task-rm-raw".into()),
                tags: vec![TAG_TASK.into(), "status:blocked".into()],
                body: raw_cur.body,
                expected_version: Some(raw_cur.version),
            },
        )
        .unwrap();
    flush_hooks(&hooks, &backend).await;
    assert_eq!(status_of("task-rm-raw"), TaskStatus::Todo);
    assert!(unblocked_event("task-rm-raw"));

    // 5. Removing requires:promoted on a parent container via RemoveTags unblocks leaf & rolls up.
    remove_tags_op("task-cp-op", &["requires:promoted"]);
    flush_hooks(&hooks, &backend).await;
    assert_eq!(status_of("task-cp-op-1"), TaskStatus::Todo);
    assert_eq!(status_of("task-cp-op"), TaskStatus::Todo);
    assert!(unblocked_event("task-cp-op-1"));

    // 6. Removing requires:promoted on a mixed parent container via task_update unblocks only
    //    the eligible dependency-blocked leaf without its own requires:promoted tag.
    eng.update(
        &lead,
        &cfg,
        TaskUpdateReq {
            task_id: "task-cp-upd".into(),
            remove_tags: vec!["requires:promoted".into()],
            ..Default::default()
        },
    )
    .unwrap();
    flush_hooks(&hooks, &backend).await;
    assert_eq!(status_of("task-cp-upd-blk"), TaskStatus::Todo);
    assert!(unblocked_event("task-cp-upd-blk"));
    assert_eq!(status_of("task-cp-upd-keep"), TaskStatus::Blocked);
    assert_eq!(status_of("task-cp-upd-own"), TaskStatus::Blocked);

    // 7. NodePut safety: a dependency-blocked leaf with zero edges yet (before linking) and a
    //    promotion-failed blocked leaf (no blocked_kind/parked, submitted_change or
    //    last_promote_error) stay blocked even when prerequisites are satisfied.
    mk(TaskCreateReq {
        id: Some("task-no-edge".into()),
        title: "Blocked before linking".into(),
        status: Some(TaskStatus::Blocked),
        blocked_kind: Some(BlockedKind::Dependency),
        allow_unbound: Some(true),
        ..Default::default()
    });
    for (id, submitted, err_msg) in [
        ("task-rb-sub", Some(json!("cafe999")), "canary failed"),
        ("task-rb-err", None, "canary failed"),
    ] {
        mk(TaskCreateReq {
            id: Some(id.into()),
            title: format!("Promote rollback {id}"),
            depends_on: vec!["task-a".into()],
            allow_unbound: Some(true),
            ..Default::default()
        });
        eng.update(
            &lead,
            &cfg,
            TaskUpdateReq {
                task_id: id.into(),
                status: Some(TaskStatus::Approved),
                submitted_change: submitted,
                ..Default::default()
            },
        )
        .unwrap();
        let cur = store.node_get(id).unwrap().unwrap();
        store
            .commit_as(
                &lead,
                &[Precondition::NodeVersion { id: id.into(), expected: cur.version }],
                &[
                    CommitOp::RemoveTags {
                        id: id.into(),
                        tags: vec!["status:approved".into()],
                        actor: lead.principal.clone(),
                    },
                    CommitOp::AddTags {
                        id: id.into(),
                        tags: vec!["status:blocked".into()],
                        actor: lead.principal.clone(),
                    },
                    CommitOp::PatchNode {
                        id: id.into(),
                        patch: json!({ "status": "blocked", "last_promote_error": err_msg }),
                        actor: lead.principal.clone(),
                    },
                ],
            )
            .unwrap();
    }
    flush_hooks(&hooks, &backend).await;
    for id in ["task-no-edge", "task-rb-sub", "task-rb-err"] {
        assert_eq!(status_of(id), TaskStatus::Blocked, "{id} must not auto-unblock on NodePut");
        assert!(!unblocked_event(id), "{id} must not emit task.unblocked");
    }
}

#[test]
fn triage_context_strips_shift_left_boilerplate_and_merges_downsides_on_matching_revision() {
    use impromptu_tasks::query::{
        finalize_triage_items, read_pending_triage_items, PendingTriageReadOpts,
    };
    use std::collections::{BTreeSet, HashMap};

    let store = in_memory_store();
    let sc = Caller::store();
    let now = 1_800_000_000_000i64;
    for (id, title) in [("task-159", "Plugin scaffold"), ("task-496", "Runtime audit")] {
        store
            .node_put(
                &sc,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["task".into(), "status:done".into()],
                    body: json!({ "title": title, "status": "done" }),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    store
        .node_put(
            &sc,
            NodePutReq {
                id: Some("flywheel_binding:sl-1".into()),
                tags: vec!["flywheel_binding".into(), "triage:pending".into()],
                body: json!({
                    "binding_id": "flywheel_binding:sl-1",
                    "source_name": "shift_left",
                    "item_kind": { "custom": "shift_left_ratchet" },
                    "trusted_author": true,
                    "title": "[shift-left:boundary] Legacy title",
                    "body": "Audit key: `[audit-key:shift-left:defect:boundary]`\nFingerprint: `defect:boundary`\nSignal: `review_shift_left` (`2` occurrences, threshold `2`)\nSample tasks: task-159, task-496\nSample reviews: node-1, node-2\nActors: agent:reviewer-1\nDetail: GET /readyz timed out after 15s\nRequired fix: encode a fast guard.",
                    "priority": 1,
                    "revision_fingerprint": "shift_left:rev-1",
                    "triage_state": { "state": "pending" },
                    "file_scopes": ["verifiers/doctor.sh", "eval/"],
                    "updated_at_ms": now - 1_000,
                    "metadata": {
                        "sample_task_ids": ["task-159", "task-496"],
                        "triage_context": {
                            "automated": true,
                            "detail": "Audit key: `[audit-key:x]`\nSignal: `review_shift_left`\nSample reviews: node-1\nActors: agent:r1\nDetail: GET /readyz timed out after 15s"
                        }
                    }
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let (mut items, _) = read_pending_triage_items(
        &store,
        PendingTriageReadOpts {
            binding_tag: "flywheel_binding",
            limit: 10,
            now_ms: now,
        },
        |_| {},
        |id| format!("/api/flywheel/triage/{id}"),
        |_| None,
    )
    .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].ask, "GET /readyz timed out after 15s");
    let fallback_detail = items[0]
        .context
        .as_ref()
        .and_then(|c| c.detail.as_deref())
        .unwrap_or("");
    assert_eq!(fallback_detail, "GET /readyz timed out after 15s");

    // Stale revision does not overwrite; matching revision merges downsides + related tasks.
    let mut rpc = HashMap::new();
    rpc.insert(
        "flywheel_binding:sl-1".to_string(),
        (
            "shift_left:rev-stale".to_string(),
            json!({ "downsides": "Should be ignored" }),
        ),
    );
    finalize_triage_items(&store, &mut items, &rpc, &BTreeSet::new(), |_| true).unwrap();
    let stale_json = serde_json::to_value(&items[0].context).unwrap();
    assert!(stale_json.get("downsides").is_none());

    rpc.insert(
        "flywheel_binding:sl-1".to_string(),
        (
            "shift_left:rev-1".to_string(),
            json!({
                "automated": true,
                "headline": "2 review rejections tagged \"boundary\"",
                "summary": "task-159 (Plugin scaffold) · task-496 (Runtime audit)",
                "recommendation": "Check for a shared contract or close as no_code.",
                "downsides": "Broad regexes trigger false positives and add merge friction.",
                "caveat": "No concrete guard is drafted yet.",
                "findings": [{ "summary": "task-159 · Plugin scaffold", "detail": "Dotted widget kind" }],
                "related_task_ids": ["task-159", "task-496"]
            }),
        ),
    );
    finalize_triage_items(&store, &mut items, &rpc, &BTreeSet::new(), |_| true).unwrap();
    let merged_json = serde_json::to_value(&items[0].context).unwrap();
    assert_eq!(
        merged_json["downsides"],
        "Broad regexes trigger false positives and add merge friction."
    );
    assert_eq!(merged_json["related_tasks"].as_array().unwrap().len(), 2);
}

#[test]
fn dispatched_worker_working_on_edge_preserved_and_pruned_per_contract() {
    use impromptu_core::state::StoreEventKind;
    use impromptu_tasks::{
        create_task_in_store, update_task_in_store, WorkingOnEdge,
        EDGE_KIND_WORKING_ON,
    };

    let store = in_memory_store();
    configure_tasks_store(&store).unwrap();
    store.install_hook_plugin(&TaskDag::default()).unwrap();
    let cfg = TasksConfig::default();
    let lead = Caller::new("agent:lead");
    let worker = Caller::new("agent:worker-1");

    let seed_task = |id: &str, status: TaskStatus, extra: BTreeMap<&str, Value>, add_edge: bool| {
        let mut body = serde_json::Map::new();
        body.insert("title".into(), json!(format!("Task {id}")));
        body.insert("status".into(), json!(status.as_str()));
        body.insert("priority".into(), json!(2));
        for (k, v) in extra {
            body.insert(k.into(), v);
        }
        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec![TAG_TASK.into(), status.tag().into()],
                    owner: lead.principal.clone(),
                    body: Value::Object(body),
                }],
            )
            .unwrap();
        if add_edge {
            store
                .commit_as(
                    &worker,
                    &[],
                    &[CommitOp::put_typed_edge::<WorkingOnEdge>(
                        &worker.principal,
                        &worker.principal,
                        Handle::Node(id.into()),
                    )
                    .unwrap()],
                )
                .unwrap();
        }
    };
    let has_working_on = |id: &str| {
        let dst = Handle::Node(id.into()).as_str();
        !store
            .edge_list_kind(Some(&worker.principal), Some(&dst), Some(EDGE_KIND_WORKING_ON))
            .unwrap()
            .is_empty()
    };
    let deleted_working_on_count = |since_seq: u64, id: &str| {
        let dst = Handle::Node(id.into()).as_str();
        store
            .events_since(since_seq, None)
            .unwrap()
            .into_iter()
            .filter(|ev| {
                ev.kind == StoreEventKind::EdgeDeleted.as_str()
                    && ev.target == dst
                    && ev.payload.get("kind").and_then(Value::as_str) == Some(EDGE_KIND_WORKING_ON)
                    && ev.payload.get("src").and_then(Value::as_str) == Some(worker.principal.as_str())
            })
            .count()
    };

    // 1. Dispatched worker updates (bare, @-prefixed, agent:-prefixed, mixed-case) preserve
    //    `working_on` across quiet active_form/steps, pending_change, and in_review transitions,
    //    while still opportunistically pruning stale `working_on` edges on closed sibling tasks.
    seed_task("task-dw-stale", TaskStatus::Done, BTreeMap::new(), true);
    assert!(has_working_on("task-dw-stale"));

    for (idx, raw_worker) in [
        "worker-1",
        "@worker-1",
        "agent:worker-1",
        "Worker-1",
        "agent:Worker-1",
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("task-dw-keep-{idx}");
        seed_task(
            &id,
            TaskStatus::InProgress,
            BTreeMap::from([("dispatched_worker", json!(raw_worker))]),
            true,
        );
        let seq0 = store.head_seq().unwrap();

        update_task_in_store(
            &store,
            &worker,
            &cfg,
            TaskUpdateReq {
                task_id: id.clone(),
                active_form: Some("Running scoped tests".into()),
                steps: Some(vec!["[~] Verify behavior".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(has_working_on(&id), "quiet update dropped working_on for {raw_worker}");
        assert_eq!(deleted_working_on_count(seq0, &id), 0, "unexpected edge.deleted for {raw_worker}");
        if idx == 0 {
            assert!(!has_working_on("task-dw-stale"), "stale closed-task working_on must be pruned");
        }

        update_task_in_store(
            &store,
            &worker,
            &cfg,
            TaskUpdateReq {
                task_id: id.clone(),
                pending_change: Some(json!("rev-draft-1")),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(has_working_on(&id), "pending_change dropped working_on for {raw_worker}");
        assert_eq!(deleted_working_on_count(seq0, &id), 0);

        update_task_in_store(
            &store,
            &worker,
            &cfg,
            TaskUpdateReq {
                task_id: id.clone(),
                status: Some(TaskStatus::InReview),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(has_working_on(&id), "in_review transition dropped working_on for {raw_worker}");
        assert_eq!(deleted_working_on_count(seq0, &id), 0);
    }

    // 2. No spurious edge creation when `working_on` was absent; claim/owner assignment still adds it.
    seed_task(
        "task-dw-no-edge",
        TaskStatus::InProgress,
        BTreeMap::from([("dispatched_worker", json!("worker-1"))]),
        false,
    );
    update_task_in_store(
        &store,
        &worker,
        &cfg,
        TaskUpdateReq {
            task_id: "task-dw-no-edge".into(),
            active_form: Some("Continuing without working_on".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!has_working_on("task-dw-no-edge"));

    let claimed_task = create_task_in_store(
        &store,
        &lead,
        TaskCreateReq {
            id: Some("task-dw-claim".into()),
            title: "Claimable task".into(),
            ..Default::default()
        },
    )
    .unwrap();
    update_task_in_store(
        &store,
        &worker,
        &cfg,
        TaskUpdateReq {
            task_id: claimed_task.task.id.clone(),
            claim_if_unassigned: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(has_working_on(&claimed_task.task.id));

    seed_task("task-dw-owner-set", TaskStatus::InProgress, BTreeMap::new(), false);
    update_task_in_store(
        &store,
        &worker,
        &cfg,
        TaskUpdateReq {
            task_id: "task-dw-owner-set".into(),
            owner: Some("agent:worker-1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(has_working_on("task-dw-owner-set"));

    // 3. Status exit deletes `working_on` even when `dispatched_worker` matches caller.
    for (idx, exit_status) in [
        TaskStatus::Blocked,
        TaskStatus::Todo,
        TaskStatus::NeedsDecision,
        TaskStatus::Approved,
        TaskStatus::Done,
        TaskStatus::Archived,
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("task-dw-exit-{idx}");
        seed_task(
            &id,
            TaskStatus::InProgress,
            BTreeMap::from([("dispatched_worker", json!("worker-1"))]),
            true,
        );
        let seq0 = store.head_seq().unwrap();
        update_task_in_store(
            &store,
            &worker,
            &cfg,
            TaskUpdateReq {
                task_id: id.clone(),
                status: Some(exit_status),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!has_working_on(&id), "status {exit_status} must delete working_on");
        assert_eq!(deleted_working_on_count(seq0, &id), 1);
    }

    // 4. Explicit unassign (`owner = ""`), reassignment, existing different owner, superseded
    //    `dispatched_worker`, absent fields, and malformed/non-string `dispatched_worker` all
    //    delete `working_on` cleanly without error.
    seed_task(
        "task-dw-unassign",
        TaskStatus::InProgress,
        BTreeMap::from([("dispatched_worker", json!("worker-1"))]),
        true,
    );
    update_task_in_store(
        &store,
        &worker,
        &cfg,
        TaskUpdateReq {
            task_id: "task-dw-unassign".into(),
            owner: Some(String::new()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!has_working_on("task-dw-unassign"));

    seed_task(
        "task-dw-reassign",
        TaskStatus::InProgress,
        BTreeMap::from([("dispatched_worker", json!("worker-1"))]),
        true,
    );
    update_task_in_store(
        &store,
        &worker,
        &cfg,
        TaskUpdateReq {
            task_id: "task-dw-reassign".into(),
            owner: Some("agent:worker-2".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!has_working_on("task-dw-reassign"));

    let drop_cases: Vec<(&str, BTreeMap<&str, Value>)> = vec![
        (
            "task-dw-other-owner",
            BTreeMap::from([
                ("owner", json!("agent:worker-2")),
                ("dispatched_worker", json!("worker-1")),
            ]),
        ),
        (
            "task-dw-superseded",
            BTreeMap::from([
                ("dispatched_worker", json!("worker-1-a2")),
                ("dispatched_workers", json!(["worker-1", "worker-1-a2"])),
            ]),
        ),
        ("task-dw-neither", BTreeMap::new()),
        ("task-dw-empty", BTreeMap::from([("dispatched_worker", json!(""))])),
        ("task-dw-space", BTreeMap::from([("dispatched_worker", json!("   "))])),
        ("task-dw-at-only", BTreeMap::from([("dispatched_worker", json!("@"))])),
        ("task-dw-num", BTreeMap::from([("dispatched_worker", json!(42))])),
        ("task-dw-null", BTreeMap::from([("dispatched_worker", Value::Null)])),
        ("task-dw-arr", BTreeMap::from([("dispatched_worker", json!(["worker-1"]))])),
        ("task-dw-node", BTreeMap::from([("dispatched_worker", json!("node:worker-1"))])),
    ];
    for (id, extra) in drop_cases {
        seed_task(id, TaskStatus::InProgress, extra, true);
        update_task_in_store(
            &store,
            &worker,
            &cfg,
            TaskUpdateReq {
                task_id: id.into(),
                active_form: Some("Quiet update".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!has_working_on(id), "case {id} must delete working_on");
    }
}

#[test]
fn non_human_wait_opened_preserves_snooze_while_human_and_other_escalations_break_it() {
    let store = in_memory_store();
    let cfg = TasksConfig::default();
    let owner = Caller::human("owner").unwrap();
    let week_ms: i64 = 7 * 86_400_000;

    let emit_event = |kind: &str, target: &str, payload: Value| {
        store
            .commit_as(
                &owner,
                &[],
                &[CommitOp::EmitEvent {
                    kind: kind.to_string(),
                    target: target.to_string(),
                    actor: owner.principal.clone(),
                    payload,
                }],
            )
            .unwrap();
    };
    let defer_task = |id: &str| {
        let now = now_unix_ms();
        impromptu_tasks::create_task_in_store(
            &store,
            &owner,
            TaskCreateReq {
                id: Some(id.into()),
                title: format!("Snooze test {id}"),
                status: Some(TaskStatus::Blocked),
                blocked_kind: Some(BlockedKind::Parked),
                parked_reason: Some("deferred for regression test".into()),
                ..Default::default()
            },
        )
        .unwrap();
        impromptu_tasks::update_task_in_store(
            &store,
            &owner,
            &cfg,
            TaskUpdateReq {
                task_id: id.into(),
                deferred_until_ms: Some(now + week_ms),
                ..Default::default()
            },
        )
        .unwrap();
        let node = store.node_get(id).unwrap().unwrap();
        let deferred_at = node.body["deferred_at_ms"].as_i64().unwrap();
        while now_unix_ms() <= deferred_at {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        node
    };

    // Non-human wait.opened events must NOT bump escalation_ms or break snooze,
    // while still recording wait_reason when present.
    let non_human_cases = [
        ("task-snz-ext", "external:dep"),
        ("task-snz-ext-ci", "  EXTERNAL:ci-outage  "),
        ("task-snz-agent", "agent:pm-1"),
        ("task-snz-agent-ci", "AGENT:worker-9"),
        ("task-snz-worker", "role:worker"),
        ("task-snz-reviewer", "role:reviewer"),
        ("task-snz-lead", "role:lead"),
        ("task-snz-pm", "role:pm"),
        ("task-snz-human-empty-id", "human:"),
        ("task-snz-human-ws-id", "human:   "),
    ];
    let mut non_human_nodes = Vec::new();
    for (id, target) in non_human_cases {
        let node = defer_task(id);
        emit_event(
            "wait.opened",
            id,
            json!({ "wait_target": target, "reason": format!("waiting on {target}") }),
        );
        non_human_nodes.push((id, target, node));
    }

    // Prior human wait before defer followed by non-human wait after defer stays snoozed.
    emit_event(
        "wait.opened",
        "task-snz-prior-human",
        json!({ "wait_target": "human:owner", "reason": "earlier ask" }),
    );
    let prior_ts = now_unix_ms();
    while now_unix_ms() <= prior_ts {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let prior_human_node = defer_task("task-snz-prior-human");
    emit_event(
        "wait.opened",
        "task-snz-prior-human",
        json!({ "wait_target": "external:dep", "reason": "parked on dep" }),
    );

    // Human and legacy missing/empty/non-string wait_target events MUST break snooze.
    let human_payload_cases: Vec<(&str, Value)> = vec![
        ("task-snz-h-owner", json!({ "wait_target": "human:owner", "reason": "need sign-off" })),
        ("task-snz-h-alice", json!({ "wait_target": "human:alice" })),
        ("task-snz-h-case", json!({ "wait_target": "  HUMAN:Bob  " })),
        ("task-snz-r-human", json!({ "wait_target": "role:human" })),
        ("task-snz-r-owner", json!({ "wait_target": "role:owner" })),
        ("task-snz-r-admin", json!({ "wait_target": "role:admin" })),
        ("task-snz-r-admin-ci", json!({ "wait_target": "  Role:Admin  " })),
        ("task-snz-missing", json!({ "reason": "legacy event without wait_target" })),
        ("task-snz-empty", json!({ "wait_target": "" })),
        ("task-snz-ws", json!({ "wait_target": "   " })),
        ("task-snz-num", json!({ "wait_target": 42 })),
        ("task-snz-null", json!({ "wait_target": Value::Null })),
    ];
    let mut human_nodes = Vec::new();
    for (id, payload) in human_payload_cases {
        let node = defer_task(id);
        emit_event("wait.opened", id, payload);
        human_nodes.push((id, node));
    }

    // Other escalation kinds still break snooze.
    let review_node = defer_task("task-snz-review");
    emit_event("task.review_requested", "task-snz-review", json!({}));

    let peel_node = defer_task("task-snz-peel");
    emit_event(
        "merge_train.batch_peeled",
        "batch-1",
        json!({ "task_id": "task-snz-peel" }),
    );

    let hints = impromptu_tasks::query::scan_recent_task_event_hints(
        &store,
        512,
        "wait.opened",
        "task.review_requested",
        "merge_train.batch_peeled",
    );
    let now = now_unix_ms();

    for (id, target, node) in &non_human_nodes {
        assert!(
            !hints.escalation_ms.contains_key(*id),
            "non-human wait_target '{target}' must not bump escalation_ms"
        );
        assert!(
            impromptu_tasks::is_snoozed(node, hints.escalation_ms.get(*id).copied(), now),
            "non-human wait_target '{target}' must keep task snoozed"
        );
        let (_, reason) = hints
            .wait_reason
            .get(&((*id).to_string(), (*target).to_string()))
            .unwrap_or_else(|| panic!("wait_reason must be preserved for '{target}'"));
        assert_eq!(reason, &format!("waiting on {target}").trim());
    }

    assert!(
        impromptu_tasks::is_snoozed(
            &prior_human_node,
            hints.escalation_ms.get("task-snz-prior-human").copied(),
            now,
        ),
        "human wait before defer + external wait after defer must stay snoozed"
    );

    for (id, node) in &human_nodes {
        assert!(
            hints.escalation_ms.contains_key(*id),
            "human/fail-safe case '{id}' must bump escalation_ms"
        );
        assert!(
            !impromptu_tasks::is_snoozed(node, hints.escalation_ms.get(*id).copied(), now),
            "human/fail-safe case '{id}' must break snooze"
        );
    }

    assert!(
        !impromptu_tasks::is_snoozed(
            &review_node,
            hints.escalation_ms.get("task-snz-review").copied(),
            now,
        ),
        "review_requested after defer must break snooze"
    );
    assert_eq!(hints.peel_counts.get("task-snz-peel"), Some(&1));
    assert!(
        !impromptu_tasks::is_snoozed(
            &peel_node,
            hints.escalation_ms.get("task-snz-peel").copied(),
            now,
        ),
        "batch_peeled after defer must break snooze"
    );

    // Body escalation timestamps still break snooze without event hints.
    for key in ["last_peeled_ms", "last_failure_ms", "circuit_opened_at_ms"] {
        let mut body_node = non_human_nodes[0].2.clone();
        let deferred_at = body_node.body["deferred_at_ms"].as_i64().unwrap();
        body_node.body[key] = json!(deferred_at + 1);
        assert!(
            !impromptu_tasks::is_snoozed(&body_node, None, now),
            "body field '{key}' after deferred_at_ms must break snooze"
        );
    }
}

mod tagged_page_and_automation_regression {
    use super::*;
    use impromptu_core::state::{
        StoreRead, StoreReadResult, StoreSubscription, TableSchema, TaggedPageItem,
        TaggedPageQuery, TaggedPageResult,
    };
    use impromptu_tasks::query::{read_task_automation_state, AutomationStateKeys};
    use impromptu_tasks::{
        load_nodes_by_tag_bounded, load_nodes_by_tag_paginated,
        load_nodes_by_tag_paginated_with_limit, TaskAutomationState,
    };
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

    #[derive(Default)]
    struct ReadCounters {
        nodes: AtomicUsize,
        tag_entries: AtomicUsize,
        state_tag_entries: AtomicUsize,
        snapshots: AtomicUsize,
        tagged_pages: AtomicUsize,
    }

    impl ReadCounters {
        fn reset(&self) {
            self.nodes.store(0, Ordering::Relaxed);
            self.tag_entries.store(0, Ordering::Relaxed);
            self.state_tag_entries.store(0, Ordering::Relaxed);
            self.snapshots.store(0, Ordering::Relaxed);
            self.tagged_pages.store(0, Ordering::Relaxed);
        }
    }

    struct CountingBackend {
        inner: Arc<dyn StoreBackend>,
        counts: Arc<ReadCounters>,
    }

    impl StoreBackend for CountingBackend {
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            match &req {
                StoreRead::Nodes { .. } => {
                    self.counts.nodes.fetch_add(1, Ordering::Relaxed);
                }
                StoreRead::NodeTagEntries { tag, .. } => {
                    self.counts.tag_entries.fetch_add(1, Ordering::Relaxed);
                    if tag.as_deref() == Some("state") {
                        self.counts.state_tag_entries.fetch_add(1, Ordering::Relaxed);
                    }
                }
                StoreRead::Snapshot { .. } => {
                    self.counts.snapshots.fetch_add(1, Ordering::Relaxed);
                }
                _ => {}
            }
            self.inner.read(req)
        }

        fn query_tagged_page(&self, req: &TaggedPageQuery) -> Result<TaggedPageResult, String> {
            self.counts.tagged_pages.fetch_add(1, Ordering::Relaxed);
            self.inner.query_tagged_page(req)
        }

        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<impromptu_core::state::CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }

        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }

        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }

        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    fn counting_store_with_clock(clock_ms: Arc<AtomicI64>) -> (Store, Arc<ReadCounters>) {
        let counts = Arc::new(ReadCounters::default());
        let mem = MemoryBackend::new().with_clock(Arc::new(move || clock_ms.load(Ordering::Relaxed)));
        let backend = Arc::new(CountingBackend {
            inner: Arc::new(mem),
            counts: Arc::clone(&counts),
        });
        (Store::from_backend_unhooked(backend), counts)
    }

    #[test]
    fn badge_paginated_and_bounded_use_query_tagged_page_across_boundaries() {
        let clock = Arc::new(AtomicI64::new(1_700_000_000_000));
        let (store, counts) = counting_store_with_clock(Arc::clone(&clock));
        let owner = Caller::human("owner").unwrap();

        // Empty store boundaries.
        counts.reset();
        assert!(load_nodes_by_tag_paginated(&store, TAG_TASK, &[]).unwrap().is_empty());
        assert_eq!(counts.tag_entries.load(Ordering::Relaxed), 0);
        assert_eq!(counts.snapshots.load(Ordering::Relaxed), 0);
        assert_eq!(counts.nodes.load(Ordering::Relaxed), 0);
        assert_eq!(counts.tagged_pages.load(Ordering::Relaxed), 1);

        counts.reset();
        let (empty_zero, empty_zero_trunc) = load_nodes_by_tag_bounded(&store, TAG_TASK, &[], 0).unwrap();
        assert!(empty_zero.is_empty());
        assert!(!empty_zero_trunc);

        counts.reset();
        let (empty_500, empty_500_trunc) = load_nodes_by_tag_bounded(&store, TAG_TASK, &[], 500).unwrap();
        assert!(empty_500.is_empty());
        assert!(!empty_500_trunc);
        assert_eq!(counts.tag_entries.load(Ordering::Relaxed), 0);
        assert_eq!(counts.snapshots.load(Ordering::Relaxed), 0);
        assert_eq!(counts.nodes.load(Ordering::Relaxed), 0);

        // Seed 499 live tasks with identical timestamps so page-boundary ties are exercised.
        let seed_batch = |store: &Store, range: std::ops::RangeInclusive<usize>, extra_tag: &str| {
            let ops: Vec<CommitOp> = range
                .map(|i| CommitOp::PutNode {
                    id: Some(format!("tp-task-{i:04}")),
                    tags: vec![TAG_TASK.into(), extra_tag.into()],
                    owner: owner.principal.clone(),
                    body: json!({ "title": format!("Task {i}"), "status": "todo" }),
                })
                .collect();
            store.commit_as(&owner, &[], &ops).unwrap();
        };

        seed_batch(&store, 1..=499, "status:todo");
        counts.reset();
        let (b499, t499) = load_nodes_by_tag_bounded(&store, TAG_TASK, &["status:done"], 499).unwrap();
        assert_eq!(b499.len(), 499);
        assert!(!t499);
        assert_eq!(counts.nodes.load(Ordering::Relaxed), 1);
        assert_eq!(counts.tagged_pages.load(Ordering::Relaxed), 0);

        counts.reset();
        let (b500_on_499, t500_on_499) = load_nodes_by_tag_bounded(&store, TAG_TASK, &["status:done"], 500).unwrap();
        assert_eq!(b500_on_499.len(), 499);
        assert!(!t500_on_499);
        assert_eq!(counts.nodes.load(Ordering::Relaxed), 0);
        assert_eq!(counts.tag_entries.load(Ordering::Relaxed), 0);
        assert_eq!(counts.snapshots.load(Ordering::Relaxed), 0);
        assert_eq!(counts.tagged_pages.load(Ordering::Relaxed), 1);

        // Reach exact 500 live tasks (same timestamp).
        seed_batch(&store, 500..=500, "status:todo");
        counts.reset();
        let (b499_on_500, t499_on_500) = load_nodes_by_tag_bounded(&store, TAG_TASK, &["status:done"], 499).unwrap();
        assert_eq!(b499_on_500.len(), 499);
        assert!(t499_on_500);
        assert_eq!(counts.nodes.load(Ordering::Relaxed), 1);
        assert_eq!(counts.tagged_pages.load(Ordering::Relaxed), 0);

        counts.reset();
        let (b500_exact, t500_exact) = load_nodes_by_tag_bounded(&store, TAG_TASK, &["status:done"], 500).unwrap();
        assert_eq!(b500_exact.len(), 500);
        assert!(!t500_exact, "exact 500-node match must not report truncated");
        assert_eq!(counts.nodes.load(Ordering::Relaxed), 0);
        assert_eq!(counts.tag_entries.load(Ordering::Relaxed), 0);
        assert_eq!(counts.snapshots.load(Ordering::Relaxed), 0);
        assert_eq!(counts.tagged_pages.load(Ordering::Relaxed), 1);

        // Reach 501 live tasks (still same timestamp across the 500/501 page boundary).
        seed_batch(&store, 501..=501, "status:todo");
        counts.reset();
        let (b500_on_501, t500_on_501) = load_nodes_by_tag_bounded(&store, TAG_TASK, &["status:done"], 500).unwrap();
        assert_eq!(b500_on_501.len(), 500);
        assert!(t500_on_501);
        assert_eq!(counts.nodes.load(Ordering::Relaxed), 0);
        assert_eq!(counts.tag_entries.load(Ordering::Relaxed), 0);
        assert_eq!(counts.snapshots.load(Ordering::Relaxed), 0);
        assert_eq!(counts.tagged_pages.load(Ordering::Relaxed), 1);

        counts.reset();
        let (b501_exact, t501_exact) = load_nodes_by_tag_bounded(&store, TAG_TASK, &["status:done"], 501).unwrap();
        assert_eq!(b501_exact.len(), 501);
        assert!(!t501_exact);
        assert_eq!(counts.nodes.load(Ordering::Relaxed), 0);
        assert_eq!(counts.tag_entries.load(Ordering::Relaxed), 0);
        assert_eq!(counts.snapshots.load(Ordering::Relaxed), 0);
        assert_eq!(counts.tagged_pages.load(Ordering::Relaxed), 2);

        // Expand to 1,001 live todo tasks (all tied at the same timestamp across 500 and 1,000 boundaries),
        // plus 20 excluded `status:done` tasks and 3 soft-deleted tasks.
        seed_batch(&store, 502..=1_001, "status:todo");
        let done_ops: Vec<CommitOp> = (1..=20)
            .map(|i| CommitOp::PutNode {
                id: Some(format!("tp-done-{i:02}")),
                tags: vec![TAG_TASK.into(), "status:done".into()],
                owner: owner.principal.clone(),
                body: json!({ "title": format!("Done {i}"), "status": "done" }),
            })
            .collect();
        store.commit_as(&owner, &[], &done_ops).unwrap();
        for i in 1..=3 {
            let id = format!("tp-deleted-{i}");
            store
                .node_put(
                    &owner,
                    NodePutReq {
                        id: Some(id.clone()),
                        tags: vec![TAG_TASK.into(), "status:todo".into()],
                        body: json!({ "title": "deleted" }),
                        expected_version: None,
                    },
                )
                .unwrap();
            store.node_delete(&owner, &id, None).unwrap();
        }

        // max_nodes == 0 issues zero reads.
        counts.reset();
        assert!(load_nodes_by_tag_paginated_with_limit(&store, TAG_TASK, &["status:done"], Some(0))
            .unwrap()
            .is_empty());
        assert_eq!(counts.nodes.load(Ordering::Relaxed), 0);
        assert_eq!(counts.tagged_pages.load(Ordering::Relaxed), 0);

        // max_nodes < 500 keeps single-RPC node_query fast path.
        counts.reset();
        let fast_42 = load_nodes_by_tag_paginated_with_limit(&store, TAG_TASK, &["status:done"], Some(42)).unwrap();
        assert_eq!(fast_42.len(), 42);
        assert_eq!(counts.nodes.load(Ordering::Relaxed), 1);
        assert_eq!(counts.tagged_pages.load(Ordering::Relaxed), 0);
        assert_eq!(counts.tag_entries.load(Ordering::Relaxed), 0);
        assert_eq!(counts.snapshots.load(Ordering::Relaxed), 0);

        // Unbounded paginated load (> 1,000 nodes with tied timestamps) issues 0 NodeTagEntries,
        // 0 Snapshot, and 0 Nodes reads, returning all 1,001 unique live todo tasks.
        counts.reset();
        let all_todo = load_nodes_by_tag_paginated(&store, TAG_TASK, &["status:done"]).unwrap();
        assert_eq!(all_todo.len(), 1_001);
        let uniq: BTreeSet<&str> = all_todo.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(uniq.len(), 1_001);
        assert!(uniq.iter().all(|id| id.starts_with("tp-task-")));
        assert_eq!(counts.nodes.load(Ordering::Relaxed), 0);
        assert_eq!(counts.tag_entries.load(Ordering::Relaxed), 0);
        assert_eq!(counts.snapshots.load(Ordering::Relaxed), 0);
        assert_eq!(counts.tagged_pages.load(Ordering::Relaxed), 3);

        // Bounded exact-match at 1,001 vs truncated at 1,000 vs bounded at 0.
        counts.reset();
        let (b0, t0) = load_nodes_by_tag_bounded(&store, TAG_TASK, &["status:done"], 0).unwrap();
        assert!(b0.is_empty());
        assert!(t0);
        assert_eq!(counts.nodes.load(Ordering::Relaxed), 1);

        counts.reset();
        let (b1000, t1000) = load_nodes_by_tag_bounded(&store, TAG_TASK, &["status:done"], 1_000).unwrap();
        assert_eq!(b1000.len(), 1_000);
        assert!(t1000);
        assert_eq!(counts.nodes.load(Ordering::Relaxed), 0);
        assert_eq!(counts.tag_entries.load(Ordering::Relaxed), 0);
        assert_eq!(counts.snapshots.load(Ordering::Relaxed), 0);
        assert_eq!(counts.tagged_pages.load(Ordering::Relaxed), 2);

        counts.reset();
        let (b1001, t1001) = load_nodes_by_tag_bounded(&store, TAG_TASK, &["status:done"], 1_001).unwrap();
        assert_eq!(b1001.len(), 1_001);
        assert!(!t1001);
        assert_eq!(counts.nodes.load(Ordering::Relaxed), 0);
        assert_eq!(counts.tag_entries.load(Ordering::Relaxed), 0);
        assert_eq!(counts.snapshots.load(Ordering::Relaxed), 0);
        assert_eq!(counts.tagged_pages.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn badge_query_tagged_page_stops_on_non_advancing_cursor_and_filters_stale_items() {
        struct StuckCursorBackend {
            calls: Arc<AtomicUsize>,
            inner: MemoryBackend,
        }

        impl StoreBackend for StuckCursorBackend {
            fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
                self.inner.read(req)
            }

            fn query_tagged_page(&self, _req: &TaggedPageQuery) -> Result<TaggedPageResult, String> {
                self.calls.fetch_add(1, Ordering::Relaxed);
                let mk = |id: &str, tags: &[&str], deleted: bool| TaggedPageItem {
                    created_at: 1000,
                    node: impromptu_core::state::Node {
                        id: id.into(),
                        tags: tags.iter().map(|t| (*t).to_string()).collect(),
                        owner: "human:owner".into(),
                        body: json!({ "title": id }),
                        version: 1,
                        updated_at: 1000,
                        deleted,
                    },
                    out_edges: Vec::new(),
                    tag_entries: Vec::new(),
                    incoming_summary: None,
                };
                Ok(TaggedPageResult {
                    items: vec![
                        mk("task-live", &[TAG_TASK, "status:todo"], false),
                        mk("task-live", &[TAG_TASK, "status:todo"], false),
                        mk("task-deleted", &[TAG_TASK, "status:todo"], true),
                        mk("task-done", &[TAG_TASK, "status:done"], false),
                    ],
                    exhausted: false,
                    next_before_ts: Some(1000),
                    next_before_id: Some("task-done".into()),
                })
            }

            fn commit(
                &self,
                pre: &[Precondition],
                ops: &[CommitOp],
            ) -> Result<impromptu_core::state::CommitResult, CommitError> {
                self.inner.commit(pre, ops)
            }

            fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
                self.inner.ensure_table(schema)
            }

            fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
                self.inner.subscribe(handles)
            }

            fn subscribe_all(&self) -> StoreSubscription {
                self.inner.subscribe_all()
            }
        }

        let calls = Arc::new(AtomicUsize::new(0));
        let store = Store::from_backend_unhooked(Arc::new(StuckCursorBackend {
            calls: Arc::clone(&calls),
            inner: MemoryBackend::new(),
        }));

        let got = load_nodes_by_tag_paginated(&store, TAG_TASK, &["status:done"]).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, "task-live");
        assert_eq!(calls.load(Ordering::Relaxed), 2, "must break immediately on repeated cursor");

        calls.store(0, Ordering::Relaxed);
        let (bounded, truncated) = load_nodes_by_tag_bounded(&store, TAG_TASK, &["status:done"], 600).unwrap();
        assert_eq!(bounded.len(), 1);
        assert!(truncated, "non-advancing cursor with !exhausted must report truncated");
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn read_task_automation_state_uses_point_lookup_without_state_tag_scan_past_5000_nodes() {
        let clock = Arc::new(AtomicI64::new(1_000));
        let (store, counts) = counting_store_with_clock(Arc::clone(&clock));
        let owner = Caller::human("owner").unwrap();
        let store_caller = Caller::raw("store");

        // Empty active_keys issues zero Store reads and inserts zero watched IDs.
        let empty_keys = AutomationStateKeys {
            dispatch_state_key: None,
            dispatch_pause_key: None,
            submit_state_key: None,
            promote_state_key: None,
            default_owners: &["human:owner", "agent:lead", "store"],
        };
        let mut empty_watched = BTreeSet::new();
        counts.reset();
        let empty_st = read_task_automation_state(&store, &empty_keys, &mut empty_watched).unwrap();
        assert_eq!(empty_st, TaskAutomationState::default());
        assert!(empty_watched.is_empty());
        assert_eq!(counts.tag_entries.load(Ordering::Relaxed), 0);
        assert_eq!(counts.snapshots.load(Ordering::Relaxed), 0);
        assert_eq!(counts.nodes.load(Ordering::Relaxed), 0);

        // Seed older automation state nodes first (ts = 1_000).
        store
            .commit_as(
                &owner,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("state:human:owner:swarm.task_dispatch.pause".into()),
                        tags: vec!["state".into()],
                        owner: owner.principal.clone(),
                        body: json!({ "paused": true, "updated_at_ms": 1_000 }),
                    },
                    CommitOp::PutNode {
                        id: Some("state:human:owner:flywheel.merge_train.state".into()),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: owner.principal.clone(),
                        body: json!({ "paused": true, "control_seq": 3, "updated_at_ms": 1_000 }),
                    },
                    CommitOp::PutNode {
                        id: Some("state:human:owner:flywheel.promote_train.state".into()),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: owner.principal.clone(),
                        body: json!({ "paused": false, "control_seq": 1, "updated_at_ms": 1_000 }),
                    },
                ],
            )
            .unwrap();

        // Seed > 5,000 newer unrelated `state` nodes (ts = 2_000) that would push the older
        // automation state nodes past a 5,000-entry `NodeTagEntries("state")` scan.
        clock.store(2_000, Ordering::Relaxed);
        for chunk_start in (0..5_050).step_by(500) {
            let chunk_end = (chunk_start + 500).min(5_050);
            let ops: Vec<CommitOp> = (chunk_start..chunk_end)
                .map(|i| CommitOp::PutNode {
                    id: Some(format!("state:noise:item-{i:04}")),
                    tags: vec!["state".into()],
                    owner: owner.principal.clone(),
                    body: json!({ "seq": i }),
                })
                .collect();
            store.commit_as(&owner, &[], &ops).unwrap();
        }

        let keys = AutomationStateKeys {
            dispatch_state_key: Some("swarm.task_dispatch.state"),
            dispatch_pause_key: Some("swarm.task_dispatch.pause"),
            submit_state_key: Some("flywheel.merge_train.state"),
            promote_state_key: Some("flywheel.promote_train.state"),
            default_owners: &["human:owner", "agent:lead", "store"],
        };
        let mut watched = BTreeSet::new();
        counts.reset();
        let st = read_task_automation_state(&store, &keys, &mut watched).unwrap();
        assert_eq!(
            st,
            TaskAutomationState {
                dispatch_active: false,
                submit_active: false,
                promote_active: true,
            }
        );
        assert_eq!(
            counts.state_tag_entries.load(Ordering::Relaxed),
            0,
            "read_task_automation_state must issue zero NodeTagEntries(\"state\") reads"
        );
        assert_eq!(counts.tag_entries.load(Ordering::Relaxed), 0);
        assert_eq!(
            counts.snapshots.load(Ordering::Relaxed),
            1,
            "read_task_automation_state must resolve all candidate state nodes in 1 Snapshot"
        );
        for expected_watch in [
            "state:swarm.task_dispatch.state",
            "state:human:owner:swarm.task_dispatch.pause",
            "state:agent:lead:swarm.task_dispatch.state",
            "state:human:owner:flywheel.merge_train.state",
            "state:store:flywheel.merge_train.state",
            "state:flywheel.promote_train.state",
            "state:store:flywheel.promote_train.state",
        ] {
            assert!(watched.contains(expected_watch), "missing watched id {expected_watch}");
        }

        // Deleting the pause node and writing a null body / higher control_seq preserves tie-breaking.
        store
            .node_delete(&owner, "state:human:owner:swarm.task_dispatch.pause", None)
            .unwrap();
        store
            .commit_as(
                &store_caller,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("state:store:swarm.task_dispatch.state".into()),
                        tags: vec!["state".into()],
                        owner: store_caller.principal.clone(),
                        body: Value::Null,
                    },
                    CommitOp::PutNode {
                        id: Some("state:store:flywheel.merge_train.state".into()),
                        tags: vec!["state".into(), "flywheel".into()],
                        owner: store_caller.principal.clone(),
                        body: json!({ "paused": false, "control_seq": 4, "updated_at_ms": 1_500 }),
                    },
                ],
            )
            .unwrap();
        counts.reset();
        let st2 = read_task_automation_state(&store, &keys, &mut watched).unwrap();
        assert_eq!(
            st2,
            TaskAutomationState {
                dispatch_active: true,
                submit_active: true,
                promote_active: true,
            }
        );
        assert_eq!(counts.tag_entries.load(Ordering::Relaxed), 0);
        assert_eq!(counts.snapshots.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn explore_s0b_areas_provenance_origin_entry_superseded_wrappers_and_horizon() {
        use std::collections::HashMap;
        use impromptu_tasks::query::{
            apply_horizon_filter, build_enriched_task_json, read_task_automation_and_promote_state,
            read_task_automation_state, select_explore_workstreams, AutomationStateKeys,
            ExploreSelectInput, TaskEnrichInput, TaskFieldsMode, TaskHorizon, TaskListQuery,
        };
        use impromptu_tasks::{
            build_origin_entry, build_prereq_entry, extract_task_areas, project_task_change,
            project_workstreams, TaskEdgeGraph, DONE_WINDOW_24H_MS, DONE_WINDOW_7D_MS,
        };

        let now = 1_798_400_000_000i64;
        let store = in_memory_store();
        let lead = Caller::agent("lead").unwrap();
        let human = Caller::human("owner").unwrap();
        let put = |caller: &Caller, id: &str, tags: &[&str], body: Value| {
            store
                .commit_as(
                    caller,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: tags.iter().map(|t| (*t).to_string()).collect(),
                        owner: caller.principal.clone(),
                        body,
                    }],
                )
                .unwrap();
            store.node_get(id).unwrap().unwrap()
        };

        // 1. KNOWN_AREA_SLUGS sync + provenance suppression (EC3).
        let fb_areas = extract_task_areas(
            &[
                "source:feedback".into(),
                "feedback".into(),
                "flywheel".into(),
                "area:tasks".into(),
                "views".into(),
                "pulse".into(),
                "spawn".into(),
            ],
            &[],
        );
        assert_eq!(fb_areas, vec!["tasks".to_string(), "views".to_string()]);
        let explicit_fw = extract_task_areas(
            &["source:feedback".into(), "flywheel".into(), "area:flywheel".into()],
            &[],
        );
        assert_eq!(explicit_fw, vec!["flywheel".to_string()]);
        let scoped_fw = extract_task_areas(
            &["source:audit".into(), "flywheel".into()],
            &["packages/flywheel/src/x.rs".into()],
        );
        assert_eq!(scoped_fw, vec!["flywheel".to_string()]);
        let new_plugins = extract_task_areas(
            &["acp".into(), "postgres_store".into(), "store_http".into(), "workspace".into()],
            &[],
        );
        assert_eq!(
            new_plugins,
            vec!["acp".to_string(), "postgres_store".to_string(), "store_http".to_string(), "workspace".to_string()]
        );

        // 2. build_origin_entry blank text skip + created_at_ms + is_feedback + validated context + safe raster preview (EC2).
        let fb_node = put(
            &human,
            "fb-1",
            &["feedback", "message"],
            json!({
                "body": "   ",
                "text": "Real feedback text",
                "author": "human:owner",
                "created_ms": now - 5_000,
                "context": { "view": "tasks", "url": "/?view=tasks&tab=explore" },
                "attachments": [
                    { "url": "/api/blobs/x.svg", "mime_type": "image/svg+xml" },
                    { "url": "//evil.test/x.png", "mime_type": "image/png" },
                    { "url": "/\\evil.test/x.png", "mime_type": "image/png" },
                    { "url": "https://evil.test/x.png", "mime_type": "image/png" },
                    { "url": "/api/blobs/ok", "mime_type": "image/webp", "filename": "ok.webp" }
                ]
            }),
        );
        let entry = build_origin_entry(
            "node:fb-1",
            &BTreeMap::from([("fb-1".into(), fb_node.clone())]),
            120,
        );
        assert_eq!(entry["text"], "Real feedback text");
        assert_eq!(entry["created_at_ms"], now - 5_000);
        assert_eq!(entry["is_feedback"], true);
        assert_eq!(entry["context_view"], "tasks");
        assert_eq!(entry["context_url"], "/?view=tasks&tab=explore");
        assert_eq!(entry["image_preview"]["url"], "/api/blobs/ok");
        assert_eq!(entry["image_preview"]["mime_type"], "image/webp");
        assert_eq!(entry["image_preview"]["filename"], "ok.webp");

        // Blank `text` must fall through to `body`; blank `author`/`sender` fall through cleanly;
        // `/\` URLs are dropped; `task` nodes tagged `feedback` are not marked `is_feedback`.
        let fb_blank_text = put(
            &human,
            "fb-blank-text",
            &["feedback", "message"],
            json!({
                "text": "   ",
                "body": "Body after blank text",
                "author": "   ",
                "sender": "human:alice",
                "context": { "view": "tasks", "url": "/\\evil.test/path" },
                "attachments": [
                    { "url": "/\\evil.test/bs.png", "mime_type": "image/png" }
                ]
            }),
        );
        let fb_blank_authors = put(
            &human,
            "fb-blank-authors",
            &["feedback", "message"],
            json!({ "text": "", "body": "", "content": "From content", "author": "", "sender": "  " }),
        );
        let fb_task = put(
            &lead,
            "t-fb-tagged",
            &["task", "status:todo", "feedback"],
            json!({ "title": "Task carrying feedback tag", "status": "todo" }),
        );
        let origin_map = BTreeMap::from([
            ("fb-blank-text".into(), fb_blank_text),
            ("fb-blank-authors".into(), fb_blank_authors),
            ("t-fb-tagged".into(), fb_task),
        ]);
        let e_bt = build_origin_entry("node:fb-blank-text", &origin_map, 120);
        assert_eq!(e_bt["text"], "Body after blank text");
        assert_eq!(e_bt["context_view"], "tasks");
        assert!(e_bt.get("context_url").is_none(), "backslash URL must be dropped: {e_bt}");
        assert!(e_bt.get("image_preview").is_none(), "backslash attachment must be dropped: {e_bt}");
        assert_eq!(e_bt["author"], "human:alice");
        let e_ba = build_origin_entry("node:fb-blank-authors", &origin_map, 120);
        assert_eq!(e_ba["text"], "From content");
        assert_eq!(e_ba["author"], "human:owner");
        let e_ft = build_origin_entry("node:t-fb-tagged", &origin_map, 120);
        assert_eq!(e_ft["is_feedback"], false, "task tagged feedback is not a feedback origin");

        // 3. Superseded done prereq never missing in critical_blocker, build_prereq_entry, or
        //    build_enriched_task_json (including edge-only superseded_by) (EC1).
        let sup_pre = put(
            &lead,
            "t-sup-done",
            &["task", "status:done", "superseded"],
            json!({ "title": "Superseded done", "status": "done", "resolution": "superseded", "superseded_by": "t-rep" }),
        );
        let sup_edge_pre = put(
            &lead,
            "t-sup-edge-pre",
            &["task", "status:done", "superseded"],
            json!({ "title": "Edge-only superseded prereq", "status": "done", "resolution": "superseded" }),
        );
        let sup_edge_down = put(
            &lead,
            "t-sup-edge-down",
            &["task", "status:done", "superseded"],
            json!({ "title": "Edge-only superseded down", "status": "done", "resolution": "superseded" }),
        );
        let open_child = put(
            &lead,
            "t-dep",
            &["task", "status:in_progress"],
            json!({
                "title": "Depends on superseded",
                "status": "in_progress",
                "description": "Long description stripped in summary",
                "acceptance": ["AC 1"],
                "steps": ["[ ] Step 1"],
                "dispatched_worker": "w-watched",
                "origin_message_id": "fb-1",
                "channel": "imp::flywheel",
            }),
        );
        let open_sib = put(
            &lead,
            "t-dep-sib",
            &["task", "status:todo"],
            json!({
                "title": "Sibling sharing origin_message_id",
                "status": "todo",
                "origin_message_id": "fb-1",
                "channel": "imp::flywheel",
            }),
        );
        let miss_a = put(
            &lead,
            "t-miss-a",
            &["task", "status:todo"],
            json!({ "title": "Missing thread A", "status": "todo", "channel": "imp::ops", "origin_thread_id": "th-missing" }),
        );
        let miss_b = put(
            &lead,
            "t-miss-b",
            &["task", "status:todo"],
            json!({ "title": "Missing thread B", "status": "todo", "channel": "imp::ops", "origin_thread_id": "th-missing" }),
        );
        let del_a = put(
            &lead,
            "t-del-a",
            &["task", "status:todo"],
            json!({ "title": "Deleted thread A", "status": "todo", "channel": "imp::ops", "origin_thread_id": "th-deleted" }),
        );
        let del_b = put(
            &lead,
            "t-del-b",
            &["task", "status:todo"],
            json!({ "title": "Deleted thread B", "status": "todo", "channel": "imp::ops", "origin_thread_id": "th-deleted" }),
        );
        let mut del_tn = put(&human, "th-deleted", &["message"], json!({ "title": "Gone", "channel": Value::Null }));
        del_tn.deleted = true;
        store.edge_put_kind(&lead, "t-dep", &Handle::Node("t-sup-done".into()), "depends_on").unwrap();
        store.edge_put_kind(&lead, "t-dep", &Handle::Node("t-sup-edge-pre".into()), "depends_on").unwrap();
        store.edge_put_kind(&lead, "t-sup-edge-down", &Handle::Node("t-dep".into()), "depends_on").unwrap();
        store.edge_put_kind(&lead, "t-sup-edge-pre", &Handle::Node("t-rep".into()), "superseded_by").unwrap();
        store.edge_put_kind(&lead, "t-sup-edge-down", &Handle::Node("t-rep".into()), "superseded_by").unwrap();
        let graph = TaskEdgeGraph::load(&store).unwrap();
        let (ws_sup, _) = project_workstreams(
            &[
                sup_pre.clone(),
                sup_edge_pre.clone(),
                sup_edge_down.clone(),
                open_child.clone(),
                open_sib,
                miss_a,
                miss_b,
                del_a,
                del_b,
            ],
            &BTreeMap::from([("fb-1".into(), fb_node.clone()), ("th-deleted".into(), del_tn)]),
            &graph,
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        assert!(
            ws_sup.iter().all(|w| w.critical_blocker.as_ref().is_none_or(|c| !c.missing)),
            "superseded done prereq must never be missing: {ws_sup:?}"
        );
        let ws_fb = ws_sup.iter().find(|w| w.id == "thread:fb-1").expect("origin_message_id cluster");
        assert_eq!(ws_fb.task_ids, vec!["t-dep".to_string(), "t-dep-sib".to_string()]);
        assert_eq!(ws_fb.origin_thread.as_ref().unwrap().channel, None);
        let ws_miss = ws_sup.iter().find(|w| w.id == "thread:th-missing").expect("missing tn cluster");
        assert_eq!(ws_miss.origin_thread.as_ref().unwrap().channel.as_deref(), Some("imp::ops"));
        let ws_del = ws_sup.iter().find(|w| w.id == "thread:th-deleted").expect("deleted tn cluster");
        assert_eq!(ws_del.origin_thread.as_ref().unwrap().channel.as_deref(), Some("imp::ops"));
        let pre_entry = build_prereq_entry("t-sup-done", &BTreeMap::from([("t-sup-done".into(), sup_pre.clone())]));
        assert_eq!(pre_entry["exists"], true);
        assert_eq!(pre_entry["resolved"], true);
        assert_eq!(pre_entry["superseded_by"], "t-rep");

        // 4. Approved submitted_change distinguishes Awaiting promote vs Awaiting submit (EC4).
        let app_sub = put(
            &lead,
            "t-ap-sub",
            &["task", "status:approved"],
            json!({ "title": "Sub", "status": "approved", "submitted_change": "chg-1" }),
        );
        let app_unsub = put(
            &lead,
            "t-ap-unsub",
            &["task", "status:approved"],
            json!({ "title": "Unsub", "status": "approved", "pending_change": "chg-2" }),
        );
        assert_eq!(project_task_change(&app_sub, None, 0).unwrap().state.as_deref(), Some("Awaiting promote"));
        assert_eq!(project_task_change(&app_unsub, None, 0).unwrap().state.as_deref(), Some("Awaiting submit"));

        // 5. Query parsing for fields & horizon + invalid rejection (EC5).
        let q_ok = TaskListQuery::parse(
            &HashMap::from([
                ("view".into(), "explore".into()),
                ("fields".into(), "summary".into()),
                ("horizon".into(), "24h".into()),
            ]),
            BTreeSet::new(),
        )
        .unwrap();
        assert_eq!(q_ok.fields, TaskFieldsMode::Summary);
        assert_eq!(q_ok.horizon, Some(TaskHorizon::H24));
        assert!(TaskListQuery::parse(&HashMap::from([("fields".into(), "nope".into())]), BTreeSet::new()).is_err());
        assert!(TaskListQuery::parse(&HashMap::from([("horizon".into(), "2w".into())]), BTreeSet::new()).is_err());

        // 6. select_explore_workstreams watches actor IDs, skips invalid IDs, and bounds 24h/7d
        //    next_expiry_ms including exact `ts == cutoff` boundaries.
        let done_recent = put(
            &lead,
            "t-h-done",
            &["task", "status:done"],
            json!({ "title": "Recent done", "status": "done", "completed_at_ms": now - 3_600_000 }),
        );
        let bad_ids_task = put(
            &lead,
            "t-bad-ids",
            &["task", "status:in_progress"],
            json!({
                "title": "Untrusted IDs",
                "status": "in_progress",
                "origin_message_id": "https://bad.example/msg",
                "origin_thread_id": "bad thread id",
                "dispatched_worker": "bad actor id",
            }),
        );
        let done_cont = put(
            &lead,
            "t-done-cont",
            &["task", "status:done"],
            json!({ "title": "Done container", "status": "done", "completed_at_ms": now - DONE_WINDOW_7D_MS }),
        );
        let done_cont_leaf = put(
            &lead,
            "t-done-cont-leaf",
            &["task", "status:done"],
            json!({ "title": "Done child", "status": "done", "completed_at_ms": now - DONE_WINDOW_7D_MS }),
        );
        store
            .edge_put_kind(&lead, "t-done-cont-leaf", &Handle::Node("t-done-cont".into()), "subtask_of")
            .unwrap();
        let done_24h_edge = put(
            &lead,
            "t-h-24h-edge",
            &["task", "status:done"],
            json!({ "title": "Exact 24h cutoff", "status": "done", "completed_at_ms": now - DONE_WINDOW_24H_MS }),
        );
        let done_3d = put(
            &lead,
            "t-h-3d",
            &["task", "status:done"],
            json!({ "title": "3d done", "status": "done", "completed_at_ms": now - 3 * DONE_WINDOW_24H_MS }),
        );
        let done_7d_past = put(
            &lead,
            "t-h-7d-past",
            &["task", "status:done"],
            json!({ "title": "Past 7d cutoff", "status": "done", "completed_at_ms": now - DONE_WINDOW_7D_MS - 1 }),
        );
        let graph = TaskEdgeGraph::load(&store).unwrap();
        let run_sel = |nodes: &[impromptu_core::state::Node], horizon: TaskHorizon, watched: &mut BTreeSet<String>| {
            let live: BTreeSet<String> = nodes.iter().map(|n| n.id.clone()).collect();
            let matched: BTreeSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
            select_explore_workstreams(ExploreSelectInput {
                store: &store,
                raw_nodes: nodes,
                live_ids: &live,
                graph: &graph,
                attentions: &BTreeMap::new(),
                unblocks_map: &BTreeMap::new(),
                matched_ids: &matched,
                include_archived: false,
                include_completed: false,
                horizon: Some(horizon),
                now_ms: now,
                focus: None,
                watched_node_ids: Some(watched),
            })
            .unwrap()
        };
        let mut watched = BTreeSet::new();
        let sel_24h = run_sel(
            &[sup_pre.clone(), open_child.clone(), done_recent.clone(), bad_ids_task],
            TaskHorizon::H24,
            &mut watched,
        );
        assert_eq!(watched, BTreeSet::from(["agent:w-watched".to_string()]));
        assert_eq!(
            sel_24h.next_expiry_ms,
            Some((now - 3_600_000) + DONE_WINDOW_24H_MS + 1),
            "24h horizon must bound next_expiry_ms to first ms outside window"
        );
        let sel_24h_edge = run_sel(std::slice::from_ref(&done_24h_edge), TaskHorizon::H24, &mut BTreeSet::new());
        assert!(sel_24h_edge.keep_ids.contains("t-h-24h-edge"));
        assert_eq!(sel_24h_edge.next_expiry_ms, Some(now + 1), "exact 24h cutoff must expire at now+1");

        let sel_7d = run_sel(&[done_3d.clone(), done_7d_past.clone()], TaskHorizon::D7, &mut BTreeSet::new());
        assert_eq!(sel_7d.keep_ids, BTreeSet::from(["t-h-3d".to_string()]));
        assert_eq!(
            sel_7d.next_expiry_ms,
            Some((now - 3 * DONE_WINDOW_24H_MS) + DONE_WINDOW_7D_MS + 1)
        );
        let sel_7d_edge = run_sel(
            &[done_cont.clone(), done_cont_leaf.clone(), done_7d_past.clone()],
            TaskHorizon::D7,
            &mut BTreeSet::new(),
        );
        assert!(sel_7d_edge.keep_ids.contains("t-done-cont"));
        assert!(!sel_7d_edge.keep_ids.contains("t-h-7d-past"));
        assert_eq!(sel_7d_edge.next_expiry_ms, Some(now + 1), "exact 7d container cutoff must expire at now+1");

        let mut flat = vec![&done_24h_edge, &done_7d_past];
        let mut flat_exp = None;
        apply_horizon_filter(&mut flat, Some(TaskHorizon::H24), now, &mut flat_exp);
        assert_eq!(flat.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), vec!["t-h-24h-edge"]);
        assert_eq!(flat_exp, Some(now + 1));

        // 7. build_enriched_task_json: summary stripping, edge-only superseded_by, origin fallback,
        //    and all-done container is_container when done child is only in nodes_map.
        let enrich_nodes = BTreeMap::from([
            ("fb-1".into(), fb_node),
            ("t-sup-done".into(), sup_pre),
            ("t-sup-edge-pre".into(), sup_edge_pre),
            ("t-sup-edge-down".into(), sup_edge_down),
            ("t-done-cont-leaf".into(), done_cont_leaf),
        ]);
        let active_only_live = BTreeSet::from(["t-dep".to_string(), "t-done-cont".to_string()]);
        let enriched = build_enriched_task_json(TaskEnrichInput {
            node: &open_child,
            graph: &graph,
            nodes_map: &enrich_nodes,
            attention: None,
            auto_handling: None,
            review: None,
            change: None,
            unblocks_count: 1,
            waiting_on: json!([]),
            wait_refs: &[],
            extra_blocking_ids: &[],
            include_blocker_detail: false,
            descendant_waiting: json!([]),
            fields: TaskFieldsMode::Summary,
            live_ids: Some(&active_only_live),
            deleted_ids: None,
        })
        .unwrap();
        assert!(enriched.get("description").is_none());
        assert!(enriched.get("acceptance").is_none());
        assert!(enriched.get("steps").is_none());
        assert_eq!(enriched["derived_from"], json!([]));
        assert_eq!(enriched["origins"][0]["id"], "fb-1");
        assert_eq!(enriched["origins"][0]["exists"], true);
        let edge_pre = enriched["prerequisites"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "t-sup-edge-pre")
            .unwrap();
        assert_eq!(edge_pre["exists"], true);
        assert_eq!(edge_pre["resolved"], true);
        assert_eq!(edge_pre["superseded_by"], "t-rep");
        let edge_down = enriched["unblocks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["id"] == "t-sup-edge-down")
            .unwrap();
        assert_eq!(edge_down["exists"], true);
        assert_eq!(edge_down["deleted"], false);
        assert_eq!(edge_down["superseded_by"], "t-rep");

        let enriched_cont = build_enriched_task_json(TaskEnrichInput {
            node: &done_cont,
            graph: &graph,
            nodes_map: &enrich_nodes,
            attention: None,
            auto_handling: None,
            review: None,
            change: None,
            unblocks_count: 0,
            waiting_on: json!([]),
            wait_refs: &[],
            extra_blocking_ids: &[],
            include_blocker_detail: true,
            descendant_waiting: json!([]),
            fields: TaskFieldsMode::Full,
            live_ids: Some(&active_only_live),
            deleted_ids: None,
        })
        .unwrap();
        assert_eq!(enriched_cont["is_container"], true, "done child in nodes_map sets is_container");

        // 8. read_task_automation_state & read_task_automation_and_promote_state (failed_revs cap).
        let mut failed_map = serde_json::Map::new();
        for rev in 101..=120u64 {
            failed_map.insert(rev.to_string(), json!(format!("err {rev}")));
        }
        put(
            &human,
            "state:human:owner:flywheel.promote_train.state",
            &["state"],
            json!({
                "paused": false,
                "last_promoted_rev": 100,
                "consecutive_canary_failures": 0,
                "failed_revs": failed_map,
                "last_error": "Error: canary failed\nsecond line",
                "updated_at_ms": now,
            }),
        );
        let keys = AutomationStateKeys {
            dispatch_state_key: None,
            dispatch_pause_key: None,
            submit_state_key: None,
            promote_state_key: Some("flywheel.promote_train.state"),
            default_owners: &["human:owner"],
        };
        let mut auto_watched = BTreeSet::new();
        let auto = read_task_automation_state(&store, &keys, &mut auto_watched).unwrap();
        assert!(auto.promote_active);
        assert_eq!(
            auto_watched,
            BTreeSet::from([
                "state:flywheel.promote_train.state".to_string(),
                "state:human:owner:flywheel.promote_train.state".to_string(),
            ])
        );
        let (_, ps) = read_task_automation_and_promote_state(&store, &keys, &mut BTreeSet::new()).unwrap();
        let ps_json = serde_json::to_value(ps.expect("promote summary")).unwrap();
        assert_eq!(ps_json["status"], "failed");
        assert_eq!(ps_json["active"], true);
        assert_eq!(ps_json["failed_revs_count"], 20);
        assert_eq!(ps_json["failed_revs"], json!((105..=120u64).collect::<Vec<_>>()));
        assert!(ps_json["error_summary"].as_str().is_some_and(|s| !s.contains('\n')));
    }

    #[test]
    fn explore_s0b_legacy_goal_container_root_liveness_and_focus_keep_ids() {
        use impromptu_tasks::query::{select_explore_workstreams, ExploreSelectInput, TaskHorizon};
        use impromptu_tasks::TaskEdgeGraph;

        let now = 1_798_400_000_000i64;
        let store = in_memory_store();
        let lead = Caller::agent("lead").unwrap();
        let human = Caller::human("owner").unwrap();
        let put = |caller: &Caller, id: &str, tags: &[&str], body: Value| {
            store
                .commit_as(
                    caller,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: tags.iter().map(|t| (*t).to_string()).collect(),
                        owner: caller.principal.clone(),
                        body,
                    }],
                )
                .unwrap();
            store.node_get(id).unwrap().unwrap()
        };

        put(&human, "agent:pm-offline", &["actor", "agent", "offline"], json!({}));
        put(&human, "agent:pm-live", &["actor", "agent"], json!({}));
        put(&human, "agent:pm-deleted", &["actor", "agent"], json!({}));
        store.node_delete(&human, "agent:pm-deleted", None).unwrap();

        // Pure-goal container roots (no `task` tag).
        put(&human, "goal-shipped-done", &["goal", "status:shipped"], json!({ "title": "Shipped done", "status": "shipped", "owner": "agent:pm-ghost-done" }));
        put(&human, "goal-shipped-open", &["goal", "status:shipped"], json!({ "title": "Shipped open", "status": "shipped", "owner": "agent:pm-ghost-open" }));
        put(&human, "goal-cancelled-body", &["goal"], json!({ "title": "Cancelled body", "status": "cancelled", "owner": "agent:pm-cancelled" }));
        put(&human, "goal-active-done", &["goal", "status:active"], json!({ "title": "Active all done", "status": "active", "owner": "agent:pm-done-ws" }));
        put(&human, "goal-active-offline", &["goal", "status:active"], json!({ "title": "Active offline", "status": "active", "owner": "agent:pm-offline" }));
        put(&human, "goal-active-deleted", &["goal", "status:active"], json!({ "title": "Active deleted", "status": "active", "owner": "agent:pm-deleted" }));
        put(&human, "goal-active-live", &["goal", "status:active"], json!({ "title": "Active live", "status": "active", "owner": "pm-live" }));

        let specs = [
            ("t-gsd", "done", "goal-shipped-done"),
            ("t-gso", "todo", "goal-shipped-open"),
            ("t-gcb", "todo", "goal-cancelled-body"),
            ("t-gad", "done", "goal-active-done"),
            ("t-gao", "todo", "goal-active-offline"),
            ("t-gadel", "todo", "goal-active-deleted"),
            ("t-gal", "todo", "goal-active-live"),
        ];
        let mut raw_nodes = Vec::new();
        for (tid, st, gid) in specs {
            let st_tag = format!("status:{st}");
            raw_nodes.push(put(&lead, tid, &["task", &st_tag], json!({ "title": tid, "status": st })));
            store.edge_put_kind(&lead, tid, &Handle::Node(gid.into()), "step_of").unwrap();
        }
        let graph = TaskEdgeGraph::load(&store).unwrap();
        let live_ids: BTreeSet<String> = raw_nodes.iter().map(|n| n.id.clone()).collect();
        let matched_ids: BTreeSet<&str> = raw_nodes.iter().map(|n| n.id.as_str()).collect();
        let mut watched = BTreeSet::new();
        let sel = select_explore_workstreams(ExploreSelectInput {
            store: &store,
            raw_nodes: &raw_nodes,
            live_ids: &live_ids,
            graph: &graph,
            attentions: &BTreeMap::new(),
            unblocks_map: &BTreeMap::new(),
            matched_ids: &matched_ids,
            include_archived: false,
            include_completed: true,
            horizon: Some(TaskHorizon::All),
            now_ms: now,
            focus: Some("goal-active-live"),
            watched_node_ids: Some(&mut watched),
        })
        .unwrap();

        let agents_of = |id: &str| -> Vec<String> {
            sel.visible_ws.iter().find(|w| w.id == id).unwrap().active_agents.clone()
        };
        for empty_ws in [
            "goal-shipped-done",
            "goal-shipped-open",
            "goal-cancelled-body",
            "goal-active-done",
            "goal-active-offline",
            "goal-active-deleted",
        ] {
            assert_eq!(agents_of(empty_ws), Vec::<String>::new(), "{empty_ws} must have no ghost PM");
        }
        assert_eq!(agents_of("goal-active-live"), vec!["agent:pm-live".to_string()]);
        assert_eq!(
            watched,
            BTreeSet::from([
                "agent:pm-deleted".to_string(),
                "agent:pm-live".to_string(),
                "agent:pm-offline".to_string(),
            ]),
            "only non-terminal open legacy goal root actors should be watched"
        );
        assert_eq!(
            sel.keep_ids, live_ids,
            "focus must retain sibling visible workstream task IDs in keep_ids"
        );
    }

    struct SoftDeleteProbeBackend {
        inner: Arc<dyn StoreBackend>,
        forward_tombstones: bool,
        head_seq_override: Option<u64>,
        synthetic_events: Option<Vec<impromptu_core::state::StoreEvent>>,
        queries: Arc<std::sync::Mutex<Vec<impromptu_core::state::EventQuery>>>,
    }

    impl StoreBackend for SoftDeleteProbeBackend {
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            match req {
                StoreRead::HeadSeq => {
                    if let Some(h) = self.head_seq_override {
                        Ok(StoreReadResult::HeadSeq(h))
                    } else {
                        self.inner.read(StoreRead::HeadSeq)
                    }
                }
                StoreRead::EventsQuery { query } => {
                    self.queries.lock().unwrap().push(query.clone());
                    if let Some(ref evs) = self.synthetic_events {
                        let lim = query.limit.unwrap_or(500);
                        let mut out: Vec<_> = evs
                            .iter()
                            .rev()
                            .filter(|e| {
                                e.seq > query.since_seq
                                    && query.max_seq.is_none_or(|hi| e.seq <= hi)
                                    && query.any_of.iter().any(|f| {
                                        f.kinds.contains(&e.kind) && f.targets.contains(&e.target)
                                    })
                            })
                            .take(lim)
                            .cloned()
                            .collect();
                        if !query.descending {
                            out.reverse();
                        }
                        Ok(StoreReadResult::Events(out))
                    } else {
                        self.inner.read(StoreRead::EventsQuery { query })
                    }
                }
                other => self.inner.read(other),
            }
        }

        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<impromptu_core::state::CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }

        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }

        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }

        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }

        fn deleted_node_tags(&self, id: &str) -> Option<Vec<String>> {
            if self.forward_tombstones {
                self.inner.deleted_node_tags(id)
            } else {
                None
            }
        }

        fn prune_events_through(&self, through_seq: u64) -> Result<u64, String> {
            self.inner.prune_events_through(through_seq)
        }
    }

    #[test]
    fn explore_s0b_collect_soft_deleted_ids_tombstones_and_duplicate_deletes() {
        use impromptu_tasks::query::collect_soft_deleted_ids;

        let human = Caller::human("owner").unwrap();
        let mem: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
        let direct_queries = Arc::new(std::sync::Mutex::new(Vec::new()));
        let direct = Store::from_backend_unhooked(Arc::new(SoftDeleteProbeBackend {
            inner: Arc::clone(&mem),
            forward_tombstones: true,
            head_seq_override: None,
            synthetic_events: None,
            queries: Arc::clone(&direct_queries),
        }));
        let put_del = |id: &str| {
            direct
                .commit_as(
                    &human,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: vec!["task".into()],
                        owner: human.principal.clone(),
                        body: json!({ "title": id }),
                    }],
                )
                .unwrap();
            direct.node_delete(&human, id, None).unwrap();
        };
        // Delete `b` once, then delete/recreate/delete `a` twice so `a` has 2 newer events.
        put_del("b");
        put_del("a");
        put_del("a");

        let rpc_queries = Arc::new(std::sync::Mutex::new(Vec::new()));
        let rpc_like = Store::from_backend_unhooked(Arc::new(SoftDeleteProbeBackend {
            inner: Arc::clone(&mem),
            forward_tombstones: false,
            head_seq_override: None,
            synthetic_events: None,
            queries: Arc::clone(&rpc_queries),
        }));
        let targets = BTreeSet::from(["a".to_string(), "b".to_string()]);
        assert_eq!(
            collect_soft_deleted_ids(&rpc_like, &targets).unwrap(),
            targets,
            "duplicate node.deleted events for `a` must not hide `b`"
        );
        assert_eq!(rpc_queries.lock().unwrap()[0].limit, Some(500));

        // Direct backend resolves via O(1) deleted_node_tags with zero EventsQuery calls,
        // even after events are pruned.
        let head = direct.head_seq().unwrap();
        direct.prune_events_through(head).unwrap();
        assert_eq!(collect_soft_deleted_ids(&direct, &targets).unwrap(), targets);
        assert!(direct_queries.lock().unwrap().is_empty(), "direct tombstones must skip EventsQuery");
    }

    #[test]
    fn explore_s0b_collect_soft_deleted_ids_bounded_tail_and_max_seq_paging() {
        use impromptu_core::state::StoreEvent;
        use impromptu_core::state::StoreEventKind;
        use impromptu_tasks::query::{collect_soft_deleted_ids, SOFT_DELETE_EVENT_TAIL};

        let mk_ev = |seq: u64, target: &str| StoreEvent {
            seq,
            kind: StoreEventKind::NodeDeleted.as_str().to_string(),
            actor: "human:owner".into(),
            target: target.into(),
            payload: json!({}),
            created_at: 1_000,
            client_op_id: None,
        };
        let mut evs = vec![mk_ev(10, "c"), mk_ev(99_400, "b")];
        for seq in 99_496..=100_000u64 {
            evs.push(mk_ev(seq, "a"));
        }
        let queries = Arc::new(std::sync::Mutex::new(Vec::new()));
        let store = Store::from_backend_unhooked(Arc::new(SoftDeleteProbeBackend {
            inner: Arc::new(MemoryBackend::new()),
            forward_tombstones: false,
            head_seq_override: Some(100_000),
            synthetic_events: Some(evs),
            queries: Arc::clone(&queries),
        }));
        let targets = BTreeSet::from(["a".into(), "b".into(), "c".into(), "d".into()]);
        let found = collect_soft_deleted_ids(&store, &targets).unwrap();
        assert_eq!(found, BTreeSet::from(["a".to_string(), "b".to_string()]));

        let recorded = queries.lock().unwrap();
        assert_eq!(recorded.len(), 2, "expected 2 paged queries, got {recorded:?}");
        for q in recorded.iter() {
            assert_eq!(
                q.since_seq,
                100_000 - SOFT_DELETE_EVENT_TAIL,
                "since_seq must be bounded to tail"
            );
            assert_eq!(q.limit, Some(500));
        }
        assert_eq!(recorded[0].max_seq, Some(100_000));
        assert_eq!(recorded[1].max_seq, Some(99_500));
        assert!(!recorded[1].any_of[0].targets.contains(&"a".to_string()));
    }
}

#[test]
fn migrate_cli_config_boundary_jsonc_non_object_and_xdg_default() {
    use impromptu_store::tools::DefaultPluginStoreHost;
    use impromptu_tasks::{find_tasks_bin, run_migrate_cli, run_migrate_cli_with_host};

    let tmp = tempfile::tempdir().unwrap();

    // Missing and whitespace-only explicit --config succeed as single-user defaults.
    let missing = tmp.path().join("nonexistent.toml");
    let ok_missing = run_migrate_cli_with_host(
        &[
            "--store".into(),
            "memory".into(),
            "--config".into(),
            missing.display().to_string(),
        ],
        &DefaultPluginStoreHost,
    )
    .expect("missing --config should default to single-user");
    assert!(ok_missing.contains("\"dry_run\": true"), "{ok_missing}");

    let empty = tmp.path().join("empty.toml");
    std::fs::write(&empty, "  \n ").unwrap();
    let ok_empty = run_migrate_cli_with_host(
        &[
            "--store".into(),
            "memory".into(),
            "--config".into(),
            empty.display().to_string(),
        ],
        &DefaultPluginStoreHost,
    )
    .expect("whitespace-only --config should default to single-user");
    assert!(ok_empty.contains("\"dry_run\": true"), "{ok_empty}");

    // JSONC config with multi_user tenancy fails closed without --principal.
    let jsonc = tmp.path().join("multi.jsonc");
    std::fs::write(
        &jsonc,
        "// comment\n{ \"plugins\": { \"rbac\": { \"tenancy\": { \"mode\": \"multi_user\", \"owners\": [\"human:alice\"], } } } }\n",
    )
    .unwrap();
    let err_jsonc = run_migrate_cli(&[
        "--store".into(),
        "memory".into(),
        "--config".into(),
        jsonc.display().to_string(),
    ])
    .unwrap_err();
    assert!(
        err_jsonc.contains("permission denied") && err_jsonc.contains("--principal"),
        "{err_jsonc}"
    );
    let ok_jsonc = run_migrate_cli_with_host(
        &[
            "--store".into(),
            "memory".into(),
            "--config".into(),
            jsonc.display().to_string(),
            "--principal".into(),
            "human:alice".into(),
        ],
        &DefaultPluginStoreHost,
    )
    .expect("JSONC multi_user config with valid principal should succeed");
    assert!(ok_jsonc.contains("\"dry_run\": true"), "{ok_jsonc}");

    // Non-object JSON config root and malformed TOML fail closed.
    let non_obj = tmp.path().join("bad_root.json");
    std::fs::write(&non_obj, "[\"not-an-object\"]").unwrap();
    let err_root = run_migrate_cli(&[
        "--store".into(),
        "memory".into(),
        "--config".into(),
        non_obj.display().to_string(),
    ])
    .unwrap_err();
    assert!(err_root.contains("must be a table/object"), "{err_root}");

    let bad_toml = tmp.path().join("bad.toml");
    std::fs::write(&bad_toml, "[plugins\n").unwrap();
    let err_toml = run_migrate_cli(&[
        "--store".into(),
        "memory".into(),
        "--config".into(),
        bad_toml.display().to_string(),
    ])
    .unwrap_err();
    assert!(err_toml.contains("invalid TOML"), "{err_toml}");

    // Default XDG_CONFIG_HOME/impromptu/config.toml is discovered when --config is omitted.
    let xdg_home = tmp.path().join("xdg");
    let xdg_cfg = xdg_home.join("impromptu/config.toml");
    std::fs::create_dir_all(xdg_cfg.parent().unwrap()).unwrap();
    std::fs::write(
        &xdg_cfg,
        "[plugins.rbac]\nenabled = true\n[plugins.rbac.tenancy]\nmode = \"multi_user\"\nowners = [\"human:alice\"]\n",
    )
    .unwrap();
    let bin = find_tasks_bin().expect("impromptu-tasks binary must be discoverable");
    let out = std::process::Command::new(&bin)
        .args(["migrate", "--store", "memory"])
        .env("XDG_CONFIG_HOME", &xdg_home)
        .output()
        .expect("spawn impromptu-tasks migrate");
    assert!(!out.status.success(), "expected multi-user principal rejection");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("permission denied") && stderr.contains("--principal"),
        "{stderr}"
    );
}

#[test]
fn owner_reply_grace_suppresses_owner_hold_and_badge_with_boundary_skew_and_reblock_guards() {
    use impromptu_core::state::Node;
    use impromptu_tasks::query::{assemble_tasks_summary, SummaryAssembleInput};
    use impromptu_tasks::{
        classify_task_attention, evaluate_badge, AttentionInput,
        AttentionReason, StallKind, TaskEdgeGraph, TaskSlaConfig, TaskWaitSignals,
    };
    use std::collections::{BTreeMap, BTreeSet};

    const GRACE_MS: i64 = 15 * 60 * 1_000;
    const SKEW_MS: i64 = 60_000;

    // 1. Schema allows integer `owner_replied_at_ms` and rejects non-integer values.
    let store = in_memory_store();
    configure_tasks_store(&store).unwrap();
    let human = Caller::human("owner").unwrap();
    let eng = TaskEngine::new(Arc::new(store.clone()));
    let schema_dec = seed_open_canonical_decision(&store, &human, "inbox_decision_t_schema");
    eng.create(
        &human,
        TaskCreateReq {
            id: Some("t-schema".into()),
            title: "Owner hold schema".into(),
            status: Some(TaskStatus::Blocked),
            blocked_kind: Some(BlockedKind::Owner),
            blocked_reason: Some("Need owner sign-off".into()),
            decision_id: Some(schema_dec),
            ..Default::default()
        },
    )
    .unwrap();
    let now = store.now_ms();
    store
        .commit_as(
            &human,
            &[],
            &[CommitOp::PatchNode {
                id: "t-schema".into(),
                patch: json!({ "owner_replied_at_ms": now }),
                actor: "human:owner".into(),
            }],
        )
        .expect("integer owner_replied_at_ms must pass task schema");
    assert!(
        store
            .commit_as(
                &human,
                &[],
                &[CommitOp::PatchNode {
                    id: "t-schema".into(),
                    patch: json!({ "owner_replied_at_ms": "not-an-int" }),
                    actor: "human:owner".into(),
                }],
            )
            .is_err(),
        "non-integer owner_replied_at_ms must be rejected by TaskGraphNode schema"
    );
    // Live `evaluate_badge` suppresses the recently-answered owner-blocked task from NeedsDecision
    // while keeping it in `blocked_count` (never auto-unblocked).
    let nd_cfg = TaskBadgeConfig { preset: BadgePreset::NeedsDecision, ..Default::default() };
    let live_badge = evaluate_badge(&store, &nd_cfg).unwrap();
    assert_eq!(live_badge.count, 0, "answered owner hold inside grace must be excluded from badge");
    assert_eq!(live_badge.attention_count, 0);
    assert_eq!(live_badge.blocked_count, 1, "task remains blocked during grace");

    // 2. Exact boundary, clock-skew, re-escalation, re-block, and circuit-open checks.
    let replied_at: i64 = 1_700_000_000_000;
    let mk_node = |id: &str, extra_tags: &[&str], mut body: Value| -> Node {
        let mut tags = vec![TAG_TASK.to_string(), "status:blocked".to_string()];
        tags.extend(extra_tags.iter().map(|t| (*t).to_string()));
        body["title"] = json!(format!("Task {id}"));
        body["status"] = json!("blocked");
        body["blocked_kind"] = json!("owner");
        body["blocked_reason"] = json!("Awaiting owner sign-off");
        Node {
            id: id.to_string(),
            tags,
            owner: "agent:lead".to_string(),
            body,
            version: 2,
            updated_at: replied_at + 10,
            deleted: false,
        }
    };
    let sla = TaskSlaConfig::default();
    let base_sig = TaskWaitSignals { swarm_active: true, ..Default::default() };

    // Task created directly in `blocked` (`stage_entered_ms` absent):
    let grace_node = mk_node("t-grace", &[], json!({ "owner_replied_at_ms": replied_at }));
    // At `replied_at + GRACE_MS - 1`: suppressed.
    assert!(
        classify_task_attention(AttentionInput {
            node: &grace_node,
            is_container: false,
            signals: &base_sig,
            unblocks_count: 0,
            sla: &sla,
            max_consecutive_failures: 2,
            now_ms: replied_at + GRACE_MS - 1,
        })
        .is_none(),
        "must suppress owner_hold at exact grace_end - 1ms"
    );
    // At `replied_at + GRACE_MS` (exact boundary): resurfaces as Decision.
    let expired_att = classify_task_attention(AttentionInput {
        node: &grace_node,
        is_container: false,
        signals: &base_sig,
        unblocks_count: 0,
        sla: &sla,
        max_consecutive_failures: 2,
        now_ms: replied_at + GRACE_MS,
    })
    .expect("must resurface owner_hold at exact grace boundary");
    assert_eq!(expired_att.reason, AttentionReason::Decision);

    // Far-future `owner_replied_at_ms > now_ms + SKEW_MS` is ignored (never hides indefinitely).
    let skew_now = replied_at - SKEW_MS - 1;
    let skew_att = classify_task_attention(AttentionInput {
        node: &grace_node,
        is_container: false,
        signals: &base_sig,
        unblocks_count: 0,
        sla: &sla,
        max_consecutive_failures: 2,
        now_ms: skew_now,
    })
    .expect("far-future owner_replied_at_ms must be ignored");
    assert_eq!(skew_att.reason, AttentionReason::Decision);

    // Re-escalation inside grace window: active `has_viewer_wait` wins immediately, and a strictly
    // newer `latest_escalation_ms` also supersedes the old reply.
    let reesc_sig = TaskWaitSignals {
        swarm_active: true,
        has_viewer_wait: true,
        latest_escalation_ms: Some(replied_at + 5_000),
        ..Default::default()
    };
    let reesc_att = classify_task_attention(AttentionInput {
        node: &grace_node,
        is_container: false,
        signals: &reesc_sig,
        unblocks_count: 0,
        sla: &sla,
        max_consecutive_failures: 2,
        now_ms: replied_at + 10_000,
    })
    .expect("re-opened human wait inside grace must immediately surface as Decision");
    assert_eq!(reesc_att.reason, AttentionReason::Decision);

    let newer_esc_only_sig = TaskWaitSignals {
        swarm_active: true,
        latest_escalation_ms: Some(replied_at + 5_000),
        ..Default::default()
    };
    assert!(
        classify_task_attention(AttentionInput {
            node: &grace_node,
            is_container: false,
            signals: &newer_esc_only_sig,
            unblocks_count: 0,
            sla: &sla,
            max_consecutive_failures: 2,
            now_ms: replied_at + 10_000,
        })
        .is_some(),
        "strictly newer escalation must supersede older owner_replied_at_ms"
    );

    // Re-blocked task (`stage_entered_ms > owner_replied_at_ms`) ignores old `owner_replied_at_ms`.
    let reblocked_node = mk_node(
        "t-reblock",
        &[],
        json!({ "owner_replied_at_ms": replied_at, "stage_entered_ms": replied_at + 1 }),
    );
    assert!(
        classify_task_attention(AttentionInput {
            node: &reblocked_node,
            is_container: false,
            signals: &base_sig,
            unblocks_count: 0,
            sla: &sla,
            max_consecutive_failures: 2,
            now_ms: replied_at + 10_000,
        })
        .is_some(),
        "re-blocked task with stage_entered_ms > owner_replied_at_ms must not be suppressed"
    );

    // Circuit-open / retry-capped task inside grace still surfaces as Stalled.
    let circuit_node = mk_node(
        "t-circuit",
        &[TAG_CIRCUIT_OPEN],
        json!({ "owner_replied_at_ms": replied_at }),
    );
    let circuit_att = classify_task_attention(AttentionInput {
        node: &circuit_node,
        is_container: false,
        signals: &base_sig,
        unblocks_count: 0,
        sla: &sla,
        max_consecutive_failures: 2,
        now_ms: replied_at + 10_000,
    })
    .expect("circuit-open task must still surface during owner reply grace");
    assert_eq!(circuit_att.reason, AttentionReason::Stalled);
    assert_eq!(circuit_att.stall_kind, Some(StallKind::RetryCapped));

    // 3. `assemble_tasks_summary` consistency across grace, re-escalation, and expiry.
    let tasks_cfg = TasksConfig { badge: nd_cfg, ..Default::default() };
    let graph = TaskEdgeGraph::default();
    let tasks = vec![grace_node.clone()];
    let live_ids: BTreeSet<String> = BTreeSet::from(["t-grace".to_string()]);

    // Inside grace, no viewer wait -> 0 needs_decision / attention / needs_you, 1 blocked stage.
    let sum_grace = assemble_tasks_summary(SummaryAssembleInput {
        store_id: "primary".into(),
        tasks_cfg: &tasks_cfg,
        tasks: &tasks,
        done_slice: &[],
        extra_count_nodes: &[],
        hold_signals: &BTreeMap::new(),
        proposals: &[],
        graph: &graph,
        live_ids: &live_ids,
        attentions: &BTreeMap::new(),
        peer_decision_count: 0,
        peer_review_count: 0,
        peer_triage_count: 0,
        merge_train: None,
        truncated: false,
        now_ms: replied_at + GRACE_MS - 1,
    });
    assert_eq!(sum_grace.needs_decision_count, 0);
    assert_eq!(sum_grace.badge.count, 0);
    assert_eq!(sum_grace.badge.attention_count, 0);
    assert_eq!(sum_grace.needs_you_counts.decision, 0);
    assert_eq!(sum_grace.stage_counts.blocked, 1);

    // Inside grace with re-opened viewer wait -> folded into needs_decision_count & attention_count (1).
    let mut reesc_atts = BTreeMap::new();
    reesc_atts.insert("t-grace".to_string(), reesc_att);
    let sum_reesc = assemble_tasks_summary(SummaryAssembleInput {
        store_id: "primary".into(),
        tasks_cfg: &tasks_cfg,
        tasks: &tasks,
        done_slice: &[],
        extra_count_nodes: &[],
        hold_signals: &BTreeMap::new(),
        proposals: &[],
        graph: &graph,
        live_ids: &live_ids,
        attentions: &reesc_atts,
        peer_decision_count: 0,
        peer_review_count: 0,
        peer_triage_count: 0,
        merge_train: None,
        truncated: false,
        now_ms: replied_at + 10_000,
    });
    assert_eq!(sum_reesc.needs_decision_count, 1);
    assert_eq!(sum_reesc.badge.count, 1);
    assert_eq!(sum_reesc.badge.attention_count, 1);
    assert_eq!(sum_reesc.needs_you_counts.decision, 1);

    // At exact expiry boundary -> counted once (zero double-counting).
    let mut exp_atts = BTreeMap::new();
    exp_atts.insert("t-grace".to_string(), expired_att);
    let sum_exp = assemble_tasks_summary(SummaryAssembleInput {
        store_id: "primary".into(),
        tasks_cfg: &tasks_cfg,
        tasks: &tasks,
        done_slice: &[],
        extra_count_nodes: &[],
        hold_signals: &BTreeMap::new(),
        proposals: &[],
        graph: &graph,
        live_ids: &live_ids,
        attentions: &exp_atts,
        peer_decision_count: 0,
        peer_review_count: 0,
        peer_triage_count: 0,
        merge_train: None,
        truncated: false,
        now_ms: replied_at + GRACE_MS,
    });
    assert_eq!(sum_exp.needs_decision_count, 1);
    assert_eq!(sum_exp.badge.count, 1);
    assert_eq!(sum_exp.badge.attention_count, 1);
    assert_eq!(sum_exp.needs_you_counts.decision, 1);
}

#[test]
fn s0_cancelled_task_status_round_trips_excludes_from_todo_and_keeps_dependents_blocked() {
    let (eng, store, _backend, _hooks) = open_engine_with_hooks_and_roles(vec![]);
    let owner = Caller::human("owner").unwrap();

    // 1. Enum contract: canonical `cancelled` + `canceled` alias, terminal, included in ALL.
    assert_eq!(TaskStatus::parse("cancelled"), Some(TaskStatus::Cancelled));
    assert_eq!(TaskStatus::parse("CANCELED"), Some(TaskStatus::Cancelled));
    assert_eq!(TaskStatus::Cancelled.as_str(), "cancelled");
    assert_eq!(TaskStatus::Cancelled.tag(), "status:cancelled");
    assert!(TaskStatus::Cancelled.is_terminal());
    assert!(TaskStatus::ALL.contains(&TaskStatus::Cancelled));
    let de: TaskStatus = serde_json::from_str("\"canceled\"").unwrap();
    assert_eq!(de, TaskStatus::Cancelled);
    assert_eq!(serde_json::to_string(&de).unwrap(), "\"cancelled\"");

    // 2. Raw store node with `status:cancelled` (`task-fw-1ce575aaf50c63c1` repro) parses as
    //    `TaskStatus::Cancelled` (never `TaskStatus::Todo`) and stays out of active/todo lists.
    let raw_node = store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("task-fw-1ce575aaf50c63c1".into()),
                tags: vec!["task".into(), "status:cancelled".into(), "channel:main".into()],
                body: json!({
                    "title": "Cancelled flywheel task",
                    "status": "cancelled",
                    "priority": 1,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(status_of_node(&raw_node), TaskStatus::Cancelled);
    let raw_got = eng
        .get(TaskGetReq {
            task_id: "task-fw-1ce575aaf50c63c1".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(raw_got.task.status, TaskStatus::Cancelled);

    let default_list = eng.list(TaskListReq::default()).unwrap();
    let in_default = default_list
        .tasks
        .iter()
        .find(|t| t.id == "task-fw-1ce575aaf50c63c1")
        .expect("unarchived cancelled task remains visible with status=cancelled");
    assert_eq!(in_default.status, TaskStatus::Cancelled);
    let needs_you_list = eng
        .list(TaskListReq {
            view: Some(TaskListView::NeedsYou),
            ..Default::default()
        })
        .unwrap();
    assert!(
        needs_you_list.tasks.iter().all(|t| t.id != "task-fw-1ce575aaf50c63c1"),
        "cancelled task must never enter needs_you view"
    );
    let todo_list = eng
        .list(TaskListReq {
            status: Some(TaskStatus::Todo),
            ..Default::default()
        })
        .unwrap();
    assert!(
        todo_list.tasks.iter().all(|t| t.id != "task-fw-1ce575aaf50c63c1"),
        "cancelled task must never fall back to TaskStatus::Todo"
    );
    let cancelled_list = eng
        .list(TaskListReq {
            status: Some(TaskStatus::Cancelled),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(cancelled_list.tasks.len(), 1);
    assert_eq!(cancelled_list.tasks[0].id, "task-fw-1ce575aaf50c63c1");

    // 3. Cancelling a prerequisite + subtask keeps dependents blocked and rolls up parent terminal.
    let cfg = TasksConfig::default();
    let parent = eng
        .create(
            &owner,
            TaskCreateReq {
                title: "Parent epic".into(),
                ..Default::default()
            },
        )
        .unwrap();
    let prereq = eng
        .create(
            &owner,
            TaskCreateReq {
                title: "Superseded prerequisite".into(),
                parent_id: Some(parent.task.id.clone()),
                active_form: Some("Working on old approach".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let downstream = eng
        .create(
            &owner,
            TaskCreateReq {
                title: "Downstream consumer".into(),
                depends_on: vec![prereq.task.id.clone()],
                status: Some(TaskStatus::Blocked),
                blocked_kind: Some(BlockedKind::Dependency),
                blocked_reason: Some(format!("Waiting on {}", prereq.task.id)),
                ..Default::default()
            },
        )
        .unwrap();
    let cancelled = eng
        .update(
            &owner,
            &cfg,
            TaskUpdateReq {
                task_id: prereq.task.id.clone(),
                status: Some(TaskStatus::Cancelled),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(cancelled.task.status, TaskStatus::Cancelled);
    assert!(has_tag(&cancelled.node.tags, "status:cancelled"));
    assert!(cancelled.task.active_form.is_none(), "terminal cancelled clears active_form");
    assert!(
        cancelled.node.body.get("completed_at_ms").is_none(),
        "cancelled must not fabricate Done completed_at_ms"
    );

    let downstream_after = eng
        .get(TaskGetReq {
            task_id: downstream.task.id.clone(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        downstream_after.task.status,
        TaskStatus::Blocked,
        "cancelling an uncompleted prerequisite must NOT silently satisfy depends_on"
    );
    let parent_after = eng
        .get(TaskGetReq {
            task_id: parent.task.id.clone(),
            ..Default::default()
        })
        .unwrap();
    assert!(
        parent_after.task.status.is_terminal(),
        "container whose sole child is cancelled rolls up to terminal: {:?}",
        parent_after.task.status
    );
    assert_ne!(
        parent_after.task.status,
        TaskStatus::Done,
        "container whose sole child was cancelled must never falsely report Done"
    );
}

#[test]
fn canonical_decision_packet_and_legacy_task_decision_compat() {
    use impromptu_tasks::types::{
        decision_status_of, has_answered_decision, has_open_decision, DecisionDoor, DecisionOption,
        DecisionPacket, DecisionStatus, TaskDecision,
    };

    // Legacy string options deserialize and convert without guessing options[0] on prose.
    let legacy: TaskDecision = serde_json::from_value(json!({
        "id": "dec-1",
        "kind": "choice",
        "question": "Pick rollout?",
        "why_blocked": "Two options available.",
        "options": ["Option A", "Option B"],
        "recommendation": "Option B because it is smaller",
        "requested_by": "agent:lead",
        "requested_at_ms": 1_000
    }))
    .unwrap();
    let pkt = legacy.to_decision_packet();
    assert!(pkt.validate().is_ok());
    assert_eq!(pkt.recommended_option_id, None);
    assert_eq!(pkt.recommendation_rationale.as_deref(), Some("Option B because it is smaller"));

    // Exact match maps to Option B's id.
    let mut exact = legacy.clone();
    exact.recommendation = Some("Option B".into());
    let exact_pkt = exact.to_decision_packet();
    assert_eq!(exact_pkt.recommended_option().unwrap().label, "Option B");

    // Typed DecisionOption objects also deserialize cleanly into legacy TaskDecision.
    let typed_row: TaskDecision = serde_json::from_value(json!({
        "id": "dec-2",
        "kind": "choice",
        "question": "Pick rollout?",
        "options": [
            { "id": "a", "label": "Alpha", "door": "two_way" },
            { "id": "b", "label": "Beta", "door": "one_way" }
        ],
        "requested_by": "agent:lead",
        "requested_at_ms": 2_000
    }))
    .unwrap();
    assert_eq!(typed_row.options, vec!["Alpha", "Beta"]);

    // Invalid recommended_option_id FK fails closed.
    let bad = DecisionPacket {
        headline: "Choose?".into(),
        context: "Need input.".into(),
        if_ignored: None,
        evidence: vec![],
        technical_details: None,
        options: vec![DecisionOption {
            id: "a".into(),
            label: "Alpha".into(),
            summary: None,
            tradeoff: None,
            what_happens_next: None,
            door: DecisionDoor::TwoWay,
        }],
        recommended_option_id: Some("b".into()),
        recommendation_rationale: None,
        snoozed_until_ms: None,
    };
    assert!(bad.validate().unwrap_err().contains("recommended_option_id"));

    // has_open_decision / decision_status_of / has_answered_decision across all 6 states + legacy.
    assert!(has_open_decision(&json!({ "decision": { "id": "d1" } })));
    assert_eq!(
        decision_status_of(&json!({ "decision": { "id": "d1" } })),
        Some(DecisionStatus::Open)
    );
    for (st, want_open, want_ans) in [
        (DecisionStatus::Open, true, false),
        (DecisionStatus::Clarifying, true, false),
        (DecisionStatus::Answered, false, true),
        (DecisionStatus::Resolved, false, false),
        (DecisionStatus::Superseded, false, false),
        (DecisionStatus::Cancelled, false, false),
    ] {
        let body = json!({ "decision": { "id": "d1", "status": st.as_str() } });
        assert_eq!(has_open_decision(&body), want_open, "{st:?}");
        assert_eq!(has_answered_decision(&body), want_ans, "{st:?}");
        assert_eq!(decision_status_of(&body), Some(st));
    }
    assert!(!has_open_decision(&json!({ "decision_status": "answered" })));
    assert!(has_answered_decision(&json!({ "decision_status": "answered" })));

    // Evidence URL allowlist matches packages/services::decision.
    let mut with_ev = bad;
    with_ev.recommended_option_id = Some("a".into());
    for bad_url in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "blob:https://example.com/1",
        "//evil.example/x",
        "/\\evil.example/x",
        "\u{0000}",
    ] {
        with_ev.evidence = vec![impromptu_tasks::types::DecisionEvidence {
            label: "ref".into(),
            kind: impromptu_tasks::types::DecisionEvidenceKind::Link,
            url: Some(bad_url.into()),
            snippet: None,
        }];
        assert!(with_ev.validate().is_err(), "expected rejection for {bad_url:?}");
    }
    for ok_url in ["https://example.com", "http://example.com", "aux://kn-1", "/diff/1", "?a=1", "#L1"] {
        with_ev.evidence[0].url = Some(ok_url.into());
        assert!(with_ev.validate().is_ok(), "expected allowed for {ok_url}");
    }
}

fn schema_contains_forbidden_keyword(val: &Value, forbidden: &[&str]) -> Option<String> {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                if forbidden.contains(&k.as_str()) {
                    return Some(k.clone());
                }
                if let Some(hit) = schema_contains_forbidden_keyword(v, forbidden) {
                    return Some(hit);
                }
            }
            None
        }
        Value::Array(arr) => {
            for item in arr {
                if let Some(hit) = schema_contains_forbidden_keyword(item, forbidden) {
                    return Some(hit);
                }
            }
            None
        }
        _ => None,
    }
}

#[test]
fn task_update_verified_receipt_validation_stamping_invalidation_and_schema() {
    use impromptu_store::GraphSchemaRegistry;
    use impromptu_tasks::{
        register_tasks_graph_schemas, update_task_in_store,
        EVENT_TASK_UPDATED,
    };

    let store = in_memory_store();
    configure_tasks_store(&store).unwrap();
    store
        .register_graph_schemas(|r| {
            *r = GraphSchemaRegistry::strict();
            register_tasks_graph_schemas(r)
        })
        .unwrap();
    store.install_hook_plugin(&TaskDag::default()).unwrap();
    let eng = TaskEngine::new(Arc::new(store.clone()));
    let worker = Caller::agent("worker-vr").unwrap();
    let cfg = TasksConfig::default();

    let created = eng
        .create(
            &worker,
            TaskCreateReq {
                id: Some("t-vr-1".into()),
                title: "Receipt contract test".into(),
                status: Some(TaskStatus::InProgress),
                pending_change: Some(json!("100")),
                ..Default::default()
            },
        )
        .unwrap();
    let sha_a = "a".repeat(64);
    let sha_b_upper = "B".repeat(64);
    let sha_b_lower = "b".repeat(64);

    // EC1: valid receipt without verified_at_ms auto-stamps positive integer now_ms and normalizes sha256: prefix.
    let req_auto: TaskUpdateReq = serde_json::from_value(json!({
        "task_id": "t-vr-1",
        "expected_version": created.node.version,
        "active_form": "attaching receipt",
        "verified_receipt": {
            "verified_receipt_sha": format!("sha256:{sha_b_upper}"),
            "base_rev": 1001,
            "passed": true,
            "changed_files": ["  packages/tasks/src/types.rs ", "packages/tasks/src/engine.rs", "packages/tasks/src/types.rs"],
            "snapshot_hash": "snap-001",
            "pending_change": "100",
            "presubmit_passed": true
        }
    }))
    .expect("TaskUpdateReq must accept typed verified_receipt");

    let head_before = store.head_seq().unwrap();
    let resp_auto = update_task_in_store(&store, &worker, &cfg, req_auto).unwrap();
    let rec = resp_auto
        .node
        .body
        .get("verified_receipt")
        .and_then(Value::as_object)
        .expect("top-level body.verified_receipt must be persisted");
    assert_eq!(rec.get("verified_receipt_sha"), Some(&json!(sha_b_lower)));
    assert_eq!(rec.get("base_rev"), Some(&json!(1001)));
    assert_eq!(rec.get("passed"), Some(&json!(true)));
    assert_eq!(
        rec.get("changed_files"),
        Some(&json!(["packages/tasks/src/types.rs", "packages/tasks/src/engine.rs"]))
    );
    assert_eq!(rec.get("snapshot_hash"), Some(&json!("snap-001")));
    assert_eq!(rec.get("pending_change"), Some(&json!("100")));
    assert_eq!(rec.get("presubmit_passed"), Some(&json!(true)));
    let stamped_ts = rec
        .get("verified_at_ms")
        .and_then(Value::as_i64)
        .expect("verified_at_ms must be auto-stamped as integer");
    assert!(stamped_ts > 0, "stamped verified_at_ms must be positive, got {stamped_ts}");

    // EC3: passing verified_receipt alongside active_form must NOT be treated as a quiet-only update.
    let evs = store.events_since(head_before, Some(32)).unwrap();
    let upd_ev = evs
        .iter()
        .find(|e| e.kind == EVENT_TASK_UPDATED && e.target == "t-vr-1")
        .expect("task.updated event must be emitted");
    assert_eq!(
        upd_ev.payload.get("quiet"),
        Some(&json!(false)),
        "verified_receipt + active_form must not be quiet"
    );

    // EC3: CAS expected_version mismatch rejects fail-closed.
    let req_stale_cas: TaskUpdateReq = serde_json::from_value(json!({
        "task_id": "t-vr-1",
        "expected_version": created.node.version,
        "verified_receipt": {
            "verified_receipt_sha": sha_a,
            "base_rev": 1002,
            "passed": true,
            "changed_files": ["packages/tasks/src/types.rs"]
        }
    }))
    .unwrap();
    let cas_err = update_task_in_store(&store, &worker, &cfg, req_stale_cas).unwrap_err();
    assert!(
        cas_err.to_ascii_lowercase().contains("version")
            || cas_err.to_ascii_lowercase().contains("precondition"),
        "expected CAS error, got: {cas_err}"
    );

    // EC1: explicit positive verified_at_ms is preserved and legacy verify_receipt is removed.
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PatchNode {
                id: "t-vr-1".into(),
                actor: worker.principal.clone(),
                patch: json!({ "verify_receipt": { "legacy": true } }),
            }],
        )
        .unwrap();
    let req_explicit_ts: TaskUpdateReq = serde_json::from_value(json!({
        "task_id": "t-vr-1",
        "verified_receipt": {
            "verified_receipt_sha": sha_a,
            "base_rev": 1003,
            "passed": true,
            "changed_files": ["packages/tasks/src/types.rs"],
            "verified_at_ms": 1_750_000_000_123_i64
        }
    }))
    .unwrap();
    let resp_explicit = update_task_in_store(&store, &worker, &cfg, req_explicit_ts).unwrap();
    assert!(
        resp_explicit.node.body.get("verify_receipt").is_none(),
        "legacy body.verify_receipt must be removed when writing verified_receipt"
    );
    assert_eq!(
        resp_explicit.node.body.pointer("/verified_receipt/verified_at_ms"),
        Some(&json!(1_750_000_000_123_i64))
    );
    assert_eq!(
        resp_explicit.node.body.pointer("/verified_receipt/verified_receipt_sha"),
        Some(&json!(sha_a))
    );

    // EC1: reject string base_rev and unknown fields at deserialization.
    assert!(
        serde_json::from_value::<TaskUpdateReq>(json!({
            "task_id": "t-vr-1",
            "verified_receipt": {
                "verified_receipt_sha": sha_a,
                "base_rev": "1003",
                "passed": true,
                "changed_files": []
            }
        }))
        .is_err(),
        "string base_rev must be rejected"
    );
    assert!(
        serde_json::from_value::<TaskUpdateReq>(json!({
            "task_id": "t-vr-1",
            "verified_receipt": {
                "verified_receipt_sha": sha_a,
                "base_rev": 1003,
                "passed": true,
                "changed_files": [],
                "extra_field": 1
            }
        }))
        .is_err(),
        "unknown fields in verified_receipt must be rejected"
    );

    // EC1: reject invalid sha, base_rev == 0, verified_at_ms <= 0, empty/NUL/overlong changed_files, and >512 entries.
    let invalid_receipts = vec![
        ("short sha", json!({ "verified_receipt_sha": "deadbeef", "base_rev": 1, "passed": true, "changed_files": ["a.rs"] })),
        ("non-hex sha", json!({ "verified_receipt_sha": "g".repeat(64), "base_rev": 1, "passed": true, "changed_files": ["a.rs"] })),
        ("utf8 sha crossing byte 7 (prefix)", json!({ "verified_receipt_sha": "sha256é", "base_rev": 1, "passed": true, "changed_files": ["a.rs"] })),
        ("utf8 sha crossing byte 7 (multibyte)", json!({ "verified_receipt_sha": "éééé", "base_rev": 1, "passed": true, "changed_files": ["a.rs"] })),
        ("utf8 sha fullwidth colon", json!({ "verified_receipt_sha": format!("sha256：{sha_a}"), "base_rev": 1, "passed": true, "changed_files": ["a.rs"] })),
        ("utf8 64-byte non-hex sha", json!({ "verified_receipt_sha": format!("sha256:{}", "é".repeat(32)), "base_rev": 1, "passed": true, "changed_files": ["a.rs"] })),
        ("zero base_rev", json!({ "verified_receipt_sha": sha_a, "base_rev": 0, "passed": true, "changed_files": ["a.rs"] })),
        ("zero verified_at_ms", json!({ "verified_receipt_sha": sha_a, "base_rev": 1, "passed": true, "changed_files": ["a.rs"], "verified_at_ms": 0 })),
        ("negative verified_at_ms", json!({ "verified_receipt_sha": sha_a, "base_rev": 1, "passed": true, "changed_files": ["a.rs"], "verified_at_ms": -5 })),
        ("empty changed_files entry", json!({ "verified_receipt_sha": sha_a, "base_rev": 1, "passed": true, "changed_files": ["   "] })),
        ("NUL changed_files entry", json!({ "verified_receipt_sha": sha_a, "base_rev": 1, "passed": true, "changed_files": ["a\0b.rs"] })),
        ("overlong changed_files entry", json!({ "verified_receipt_sha": sha_a, "base_rev": 1, "passed": true, "changed_files": ["x".repeat(513)] })),
        ("oversized changed_files list", json!({
            "verified_receipt_sha": sha_a,
            "base_rev": 1,
            "passed": true,
            "changed_files": (0..513).map(|i| format!("f{i}.rs")).collect::<Vec<_>>()
        })),
    ];
    for (label, bad_rec) in invalid_receipts {
        let req: TaskUpdateReq = serde_json::from_value(json!({
            "task_id": "t-vr-1",
            "verified_receipt": bad_rec,
        }))
        .unwrap_or_else(|e| panic!("fixture '{label}' should deserialize for engine validation: {e}"));
        let err = update_task_in_store(&store, &worker, &cfg, req)
            .expect_err(&format!("invalid receipt '{label}' must fail closed"));
        assert!(
            err.contains("Validation:"),
            "error for '{label}' must be a validation error, got: {err}"
        );
    }

    // EC2: updating active_form / comment / status with omitted pending_change or identical pending_change preserves receipt.
    let resp_omitted = update_task_in_store(
        &store,
        &worker,
        &cfg,
        TaskUpdateReq {
            task_id: "t-vr-1".into(),
            active_form: Some("omitted pending_change".into()),
            comment: Some("status update without pending_change".into()),
            status: Some(TaskStatus::InReview),
            pending_change: None,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(resp_omitted.task.pending_change, Some(json!("100")));
    assert_eq!(
        resp_omitted.node.body.pointer("/verified_receipt/verified_receipt_sha"),
        Some(&json!(sha_a)),
        "omitting pending_change must preserve verified_receipt"
    );

    let resp_same = update_task_in_store(
        &store,
        &worker,
        &cfg,
        TaskUpdateReq {
            task_id: "t-vr-1".into(),
            active_form: Some("still verifying".into()),
            comment: Some("unchanged change ref".into()),
            status: Some(TaskStatus::InReview),
            pending_change: Some(json!("100")),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        resp_same.node.body.pointer("/verified_receipt/verified_receipt_sha"),
        Some(&json!(sha_a)),
        "re-passing identical pending_change must preserve verified_receipt"
    );

    // EC2: changing pending_change from "100" to "101" without a new receipt drops both verified_receipt and legacy verify_receipt.
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PatchNode {
                id: "t-vr-1".into(),
                actor: worker.principal.clone(),
                patch: json!({ "verify_receipt": { "legacy": true } }),
            }],
        )
        .unwrap();
    let resp_changed_pc = update_task_in_store(
        &store,
        &worker,
        &cfg,
        TaskUpdateReq {
            task_id: "t-vr-1".into(),
            pending_change: Some(json!("101")),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        resp_changed_pc.node.body.get("verified_receipt").is_none(),
        "changing pending_change without fresh receipt must drop body.verified_receipt"
    );
    assert!(
        resp_changed_pc.node.body.get("verify_receipt").is_none(),
        "changing pending_change without fresh receipt must drop legacy body.verify_receipt"
    );

    // EC2: passing new pending_change + new verified_receipt in the same call keeps the new receipt.
    let req_pc_and_rec: TaskUpdateReq = serde_json::from_value(json!({
        "task_id": "t-vr-1",
        "pending_change": "102",
        "verified_receipt": {
            "verified_receipt_sha": sha_b_lower,
            "base_rev": 1004,
            "passed": true,
            "changed_files": ["packages/tasks/src/engine.rs"],
            "pending_change": "102"
        }
    }))
    .unwrap();
    let resp_pc_and_rec = update_task_in_store(&store, &worker, &cfg, req_pc_and_rec).unwrap();
    assert_eq!(resp_pc_and_rec.task.pending_change, Some(json!("102")));
    assert_eq!(
        resp_pc_and_rec.node.body.pointer("/verified_receipt/verified_receipt_sha"),
        Some(&json!(sha_b_lower))
    );

    // EC2: clearing pending_change with "" or null drops verified_receipt.
    let resp_clear_empty = update_task_in_store(
        &store,
        &worker,
        &cfg,
        TaskUpdateReq {
            task_id: "t-vr-1".into(),
            pending_change: Some(json!("")),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(resp_clear_empty.task.pending_change.is_none());
    assert!(resp_clear_empty.node.body.get("verified_receipt").is_none());

    // Re-attach receipt with pending_change, then clear pending_change with null.
    let req_reattach: TaskUpdateReq = serde_json::from_value(json!({
        "task_id": "t-vr-1",
        "pending_change": "103",
        "verified_receipt": {
            "verified_receipt_sha": sha_a,
            "base_rev": 1005,
            "passed": true,
            "changed_files": ["packages/tasks/src/lib.rs"]
        }
    }))
    .unwrap();
    update_task_in_store(&store, &worker, &cfg, req_reattach).unwrap();
    let resp_clear_null = update_task_in_store(
        &store,
        &worker,
        &cfg,
        TaskUpdateReq {
            task_id: "t-vr-1".into(),
            pending_change: Some(Value::Null),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(resp_clear_null.node.body.get("verified_receipt").is_none());

    // EC2 & EC3: explicit clear_verified_receipt removes receipt and is not quiet when paired with active_form.
    let req_reattach2: TaskUpdateReq = serde_json::from_value(json!({
        "task_id": "t-vr-1",
        "pending_change": "104",
        "verified_receipt": {
            "verified_receipt_sha": sha_a,
            "base_rev": 1006,
            "passed": true,
            "changed_files": ["packages/tasks/src/lib.rs"]
        }
    }))
    .unwrap();
    update_task_in_store(&store, &worker, &cfg, req_reattach2).unwrap();
    let head_before_clear = store.head_seq().unwrap();
    let req_explicit_clear: TaskUpdateReq = serde_json::from_value(json!({
        "task_id": "t-vr-1",
        "active_form": "clearing stale receipt",
        "clear_verified_receipt": true
    }))
    .unwrap();
    let resp_explicit_clear =
        update_task_in_store(&store, &worker, &cfg, req_explicit_clear).unwrap();
    assert_eq!(resp_explicit_clear.task.pending_change, Some(json!("104")));
    assert!(resp_explicit_clear.node.body.get("verified_receipt").is_none());
    let clear_evs = store.events_since(head_before_clear, Some(32)).unwrap();
    let clear_ev = clear_evs
        .iter()
        .find(|e| e.kind == EVENT_TASK_UPDATED && e.target == "t-vr-1")
        .expect("task.updated event for clear_verified_receipt");
    assert_eq!(clear_ev.payload.get("quiet"), Some(&json!(false)));

    // Reject setting both verified_receipt and clear_verified_receipt=true in the same call.
    let req_conflict: TaskUpdateReq = serde_json::from_value(json!({
        "task_id": "t-vr-1",
        "verified_receipt": {
            "verified_receipt_sha": sha_a,
            "base_rev": 1007,
            "passed": true,
            "changed_files": ["packages/tasks/src/lib.rs"]
        },
        "clear_verified_receipt": true
    }))
    .unwrap();
    assert!(
        update_task_in_store(&store, &worker, &cfg, req_conflict).is_err(),
        "setting both verified_receipt and clear_verified_receipt=true must fail closed"
    );

    // EC3: TaskUpdateReq JSON schema stays free of `const` and `oneOf` (OpenAPI 3.0 / Gemini compatible).
    let schema = impromptu_core::rpc::schema_for::<TaskUpdateReq>();
    assert_eq!(
        schema_contains_forbidden_keyword(&schema, &["const", "oneOf"]),
        None,
        "TaskUpdateReq schema must not contain const or oneOf: {schema}"
    );
    assert!(
        schema.pointer("/properties/verified_receipt").is_some(),
        "TaskUpdateReq schema must expose verified_receipt"
    );
}

#[test]
fn task_update_blank_submitted_change_preserves_parked_state() {
    use impromptu_store::GraphSchemaRegistry;
    use impromptu_tasks::{
        register_tasks_graph_schemas, update_task_in_store,
    };

    let store = in_memory_store();
    configure_tasks_store(&store).unwrap();
    store
        .register_graph_schemas(|r| {
            *r = GraphSchemaRegistry::strict();
            register_tasks_graph_schemas(r)
        })
        .unwrap();
    store.install_hook_plugin(&TaskDag::default()).unwrap();
    let eng = TaskEngine::new(Arc::new(store.clone()));
    let lead = Caller::agent("lead").unwrap();
    let worker = Caller::agent("worker-park").unwrap();
    let cfg = TasksConfig::default();

    for (idx, blank) in [json!(""), json!("   "), Value::Null].into_iter().enumerate() {
        let task_id = format!("t-park-sub-{idx}");
        let created = eng
            .create(
                &lead,
                TaskCreateReq {
                    id: Some(task_id.clone()),
                    title: format!("Parked task {idx}"),
                    status: Some(TaskStatus::Blocked),
                    parked_reason: Some("awaiting manual triage".into()),
                    submitted_change: Some(json!("rev-old")),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(has_tag(&created.node.tags, TAG_PARKED));
        assert_eq!(
            created.node.body.get("parked_reason"),
            Some(&json!("awaiting manual triage"))
        );
        assert_eq!(created.task.submitted_change, Some(json!("rev-old")));

        store
            .commit_as(
                &lead,
                &[],
                &[CommitOp::PatchNode {
                    id: task_id.clone(),
                    actor: lead.principal.clone(),
                    patch: json!({ "submitted_cl": "rev-legacy" }),
                }],
            )
            .unwrap();

        let cleared = update_task_in_store(
            &store,
            &worker,
            &cfg,
            TaskUpdateReq {
                task_id: task_id.clone(),
                submitted_change: Some(blank.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            cleared.task.submitted_change.is_none(),
            "submitted_change={blank:?} must clear task.submitted_change"
        );
        assert!(
            cleared.node.body.get("submitted_change").is_none(),
            "submitted_change={blank:?} must remove body.submitted_change"
        );
        assert!(
            cleared.node.body.get("submitted_cl").is_none(),
            "submitted_change={blank:?} must remove legacy body.submitted_cl"
        );
        assert_eq!(
            cleared.node.body.get("parked_reason"),
            Some(&json!("awaiting manual triage")),
            "submitted_change={blank:?} must preserve parked_reason"
        );
        assert!(
            has_tag(&cleared.node.tags, TAG_PARKED),
            "submitted_change={blank:?} must preserve TAG_PARKED"
        );
    }

    // Control-character-only submitted_change still fails closed without unparking.
    let ctrl_err = update_task_in_store(
        &store,
        &worker,
        &cfg,
        TaskUpdateReq {
            task_id: "t-park-sub-0".into(),
            submitted_change: Some(json!("\n")),
            ..Default::default()
        },
    )
    .expect_err("control-character submitted_change must fail closed");
    assert!(ctrl_err.contains("control characters"), "got: {ctrl_err}");

    // Non-blank submitted_change still persists and clears parked_reason + TAG_PARKED.
    let submitted = update_task_in_store(
        &store,
        &lead,
        &cfg,
        TaskUpdateReq {
            task_id: "t-park-sub-0".into(),
            submitted_change: Some(json!("rev-new")),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(submitted.task.submitted_change, Some(json!("rev-new")));
    assert!(submitted.node.body.get("parked_reason").is_none());
    assert!(!has_tag(&submitted.node.tags, TAG_PARKED));
}

fn seed_open_canonical_decision(store: &Store, caller: &Caller, id: &str) -> String {
    store
        .node_put(
            caller,
            NodePutReq {
                id: Some(id.into()),
                tags: vec![
                    "attention:decision".into(),
                    "decision:v1".into(),
                    "inbox".into(),
                    "status:pending".into(),
                ],
                body: json!({
                    "inbox_kind": "decision_request",
                    "status": "pending",
                    "attention_reason": "decision",
                    "blocked_kind": "decision_request",
                    "request_id": id,
                    "decision_kind": "choice",
                    "title": "Approve scoped owner hold?",
                    "prompt": "Approve scoped owner hold?",
                    "context": "Needs an explicit owner choice before continuing.",
                    "requested_by": caller.principal,
                    "created_at": store.now_ms(),
                    "decision_status": "open",
                    "decision_packet": {
                        "headline": "Approve scoped owner hold?",
                        "context": "Needs an explicit owner choice before continuing.",
                        "options": [
                            { "id": "approve", "label": "Approve", "door": "two_way" },
                            { "id": "defer", "label": "Defer", "door": "two_way" }
                        ],
                        "recommended_option_id": "approve"
                    }
                }),
                expected_version: None,
            },
        )
        .unwrap();
    id.to_string()
}

#[test]
fn s2a_owner_block_gate_and_canonical_task_decide() {
    use impromptu_tasks::types::{
        DecisionDoor, DecisionEvidence, DecisionEvidenceKind, DecisionOption, DecisionPacket,
    };

    let store = in_memory_store();
    configure_tasks_store(&store).unwrap();
    let eng = TaskEngine::new(Arc::new(store.clone()));
    let cfg = TasksConfig::default();
    let lead = Caller::new("agent:lead");
    let owner = Caller::human("owner").unwrap();

    // 1. Explicit blocked_kind=owner without a linked open canonical Decision fails closed.
    let err = eng
        .create(
            &lead,
            TaskCreateReq {
                id: Some("t-no-dec".into()),
                title: "Missing decision".into(),
                status: Some(TaskStatus::Blocked),
                blocked_kind: Some(BlockedKind::Owner),
                ..Default::default()
            },
        )
        .expect_err("create with blocked_kind=owner and no decision must fail");
    assert!(err.contains("blocked_kind='owner'"), "{err}");

    // Omitted blocked_kind on status=blocked defaults to External (never silently Owner).
    let ext = eng
        .create(
            &lead,
            TaskCreateReq {
                id: Some("t-default-blk".into()),
                title: "Blocked without kind".into(),
                status: Some(TaskStatus::Blocked),
                blocked_reason: Some("Waiting on upstream release".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    assert_eq!(ext.blocked_kind, Some(BlockedKind::External));

    // Non-open (answered/resolved/cancelled), legacy non-decision:v1, and computer-approval
    // inbox nodes are all rejected as decision_id.
    for (id, status, dstatus, extra) in [
        ("inb-ans", "responded", "answered", json!({})),
        ("inb-res", "responded", "resolved", json!({})),
        ("inb-can", "cancelled", "cancelled", json!({})),
        ("inb-cu", "pending", "open", json!({ "metadata": { "trigger": "host_session_open" } })),
    ] {
        seed_open_canonical_decision(&store, &lead, id);
        let mut patch = json!({ "status": status, "decision_status": dstatus });
        if let Some(m) = extra.as_object() {
            for (k, v) in m {
                patch[k] = v.clone();
            }
        }
        store
            .commit_as(
                &owner,
                &[],
                &[CommitOp::PatchNode { id: id.into(), patch, actor: "human:owner".into() }],
            )
            .unwrap();
        assert!(
            eng.update(
                &lead,
                &cfg,
                TaskUpdateReq {
                    task_id: ext.id.clone(),
                    status: Some(TaskStatus::Blocked),
                    blocked_kind: Some(BlockedKind::Owner),
                    decision_id: Some(id.into()),
                    ..Default::default()
                },
            )
            .is_err(),
            "{id} must not satisfy blocked_kind=owner gate"
        );
    }
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("inb-legacy".into()),
                tags: vec!["inbox".into(), "status:pending".into()],
                body: json!({
                    "inbox_kind": "decision_request",
                    "status": "pending",
                    "title": "Legacy prompt",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(eng
        .update(
            &lead,
            &cfg,
            TaskUpdateReq {
                task_id: ext.id.clone(),
                status: Some(TaskStatus::Blocked),
                blocked_kind: Some(BlockedKind::Owner),
                decision_id: Some("inb-legacy".into()),
                ..Default::default()
            },
        )
        .is_err());

    // 2. Legacy owner-blocked task already in Store stays readable, allows unrelated partial
    //    updates and unblocking to todo, while rejecting explicit re-set of blocked_kind=owner.
    store
        .node_put(
            &lead,
            NodePutReq {
                id: Some("t-legacy-own".into()),
                tags: vec![TAG_TASK.into(), "status:blocked".into()],
                body: json!({
                    "title": "Legacy owner hold",
                    "status": "blocked",
                    "blocked_kind": "owner",
                    "blocked_reason": "Pre-S2a hold",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let got = eng.get(TaskGetReq { task_id: "t-legacy-own".into(), ..Default::default() }).unwrap();
    assert_eq!(got.task.blocked_kind, Some(BlockedKind::Owner));
    let patched = eng
        .update(
            &lead,
            &cfg,
            TaskUpdateReq {
                task_id: "t-legacy-own".into(),
                title: Some("Legacy owner hold renamed".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    assert_eq!(patched.blocked_kind, Some(BlockedKind::Owner));
    assert!(eng
        .update(
            &lead,
            &cfg,
            TaskUpdateReq {
                task_id: "t-legacy-own".into(),
                blocked_kind: Some(BlockedKind::Owner),
                ..Default::default()
            },
        )
        .is_err());
    let freed = eng
        .update(
            &lead,
            &cfg,
            TaskUpdateReq {
                task_id: "t-legacy-own".into(),
                status: Some(TaskStatus::Todo),
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    assert_eq!(freed.status, TaskStatus::Todo);
    assert_eq!(freed.blocked_kind, None);

    // 3. task_decide(action='open') rejects bad FK & raw machine IDs, and emits a canonical
    //    decision:v1 inbox node linked via inbox_for.
    let t = eng
        .create(
            &lead,
            TaskCreateReq {
                id: Some("t-can-dec".into()),
                title: "Choose migration path".into(),
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    let good_pkt = DecisionPacket {
        headline: "Which rollout strategy should we use for task-831?".into(),
        context: "Both paths work; staged rollout keeps rollback fast on node-1.".into(),
        if_ignored: Some("Cutover waits until chosen.".into()),
        evidence: vec![DecisionEvidence {
            label: "Origin thread".into(),
            kind: DecisionEvidenceKind::Thread,
            url: Some("/threads/msg-01a2ad8d-0624-7e9d-9d59-30522f3ba641".into()),
            snippet: Some("See node-1798423519450-25".into()),
        }],
        technical_details: Some(
            "msg-01a2ad8d-0624-7e9d-9d59-30522f3ba641 / node-1798423519450-25".into(),
        ),
        options: vec![
            DecisionOption {
                id: "staged".into(),
                label: "Staged rollout".into(),
                summary: Some("Ship to 10% first.".into()),
                tradeoff: Some("Takes one extra day.".into()),
                what_happens_next: Some("Starts canary batch.".into()),
                door: DecisionDoor::TwoWay,
            },
            DecisionOption {
                id: "direct".into(),
                label: "Direct cutover".into(),
                summary: Some("Ship to 100% now.".into()),
                tradeoff: Some("Higher blast radius.".into()),
                what_happens_next: Some("Drops old path immediately.".into()),
                door: DecisionDoor::OneWay,
            },
        ],
        recommended_option_id: Some("staged".into()),
        recommendation_rationale: Some("Reversible with minimal risk.".into()),
        snoozed_until_ms: None,
    };
    let mut bad_fk = good_pkt.clone();
    bad_fk.recommended_option_id = Some("missing".into());
    assert!(eng
        .decide(
            &lead,
            TaskDecideReq {
                task_id: t.id.clone(),
                action: TaskDecideAction::Open,
                kind: Some(DecisionKind::Choice),
                decision_packet: Some(bad_fk),
                ..Default::default()
            },
        )
        .is_err());
    let mut bad_mid = good_pkt.clone();
    bad_mid.headline = "Resolve msg-01a2ad8d-0624-7e9d-9d59-30522f3ba641?".into();
    assert!(eng
        .decide(
            &lead,
            TaskDecideReq {
                task_id: t.id.clone(),
                action: TaskDecideAction::Open,
                kind: Some(DecisionKind::Choice),
                decision_packet: Some(bad_mid),
                ..Default::default()
            },
        )
        .is_err());
    let mut bad_ctx = good_pkt.clone();
    bad_ctx.context = "Triggered by node-1798423519450-25.".into();
    assert!(bad_ctx.validate().is_err());
    let mut bad_url = good_pkt.clone();
    bad_url.evidence[0].url = Some("/\\evil.example".into());
    assert!(bad_url.validate().is_err());

    let opened = eng
        .decide(
            &lead,
            TaskDecideReq {
                task_id: t.id.clone(),
                action: TaskDecideAction::Open,
                kind: Some(DecisionKind::Choice),
                decision_packet: Some(good_pkt),
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    let inbox_id = opened.decision.as_ref().unwrap().inbox_id.clone().unwrap();
    let inb = store.node_get(&inbox_id).unwrap().unwrap();
    assert!(inb.has_tag("inbox") && inb.has_tag("decision:v1") && inb.has_tag("status:pending"));
    assert_eq!(inb.body["decision_status"], "open");
    assert_eq!(inb.body["decision_packet"]["recommended_option_id"], "staged");
    assert_eq!(inb.body["decision_packet"]["options"][1]["door"], "one_way");
    let dst = Handle::Node(t.id.clone()).as_str();
    assert_eq!(store.edge_list_kind(Some(&inbox_id), Some(&dst), Some("inbox_for")).unwrap().len(), 1);

    // Linking an open canonical Decision via decision_id allows blocked_kind=owner and writes
    // the inbox_for edge (and stays idempotent on subsequent title patches).
    let ext_dec = seed_open_canonical_decision(&store, &lead, "inb-open-ok");
    let blk = eng
        .update(
            &lead,
            &cfg,
            TaskUpdateReq {
                task_id: ext.id.clone(),
                status: Some(TaskStatus::Blocked),
                blocked_kind: Some(BlockedKind::Owner),
                decision_id: Some(ext_dec.clone()),
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    assert_eq!(blk.status, TaskStatus::Blocked);
    assert_eq!(blk.blocked_kind, Some(BlockedKind::Owner));
    let ext_dst = Handle::Node(ext.id.clone()).as_str();
    assert_eq!(
        store.edge_list_kind(Some(&ext_dec), Some(&ext_dst), Some("inbox_for")).unwrap().len(),
        1
    );
    assert!(eng
        .update(
            &lead,
            &cfg,
            TaskUpdateReq {
                task_id: ext.id.clone(),
                title: Some("Blocked with linked decision".into()),
                ..Default::default()
            },
        )
        .is_ok());
    // Tasks with an embedded open decision remain needs_decision until resolved (TaskDag parity).
    for target in [TaskStatus::Blocked, TaskStatus::Todo] {
        assert!(eng
            .update(
                &lead,
                &cfg,
                TaskUpdateReq {
                    task_id: t.id.clone(),
                    status: Some(target),
                    ..Default::default()
                },
            )
            .is_err());
    }

    // Once answered by the human, task_decide(resolve) transitions answered -> resolved.
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PatchNode {
                id: inbox_id.clone(),
                actor: "human:owner".into(),
                patch: json!({
                    "status": "responded",
                    "decision_status": "answered",
                    "chosen_option_id": "staged",
                    "response": "staged",
                }),
            }],
        )
        .unwrap();
    let resolved = eng
        .decide(
            &lead,
            TaskDecideReq {
                task_id: t.id.clone(),
                action: TaskDecideAction::Resolve,
                answer: Some("Applied staged rollout".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    assert_eq!(resolved.status, TaskStatus::InProgress);
    let inb_after = store.node_get(&inbox_id).unwrap().unwrap();
    assert_eq!(inb_after.body["decision_status"], "resolved");
    assert_eq!(inb_after.body["resolution_note"], "Applied staged rollout");

    // 4. Blank or null discussion_thread_id falls back to origin_thread_id on emitted Decision.
    for (tid, disc) in [("t-th-empty", json!("")), ("t-th-null", Value::Null)] {
        store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some(tid.into()),
                    tags: vec![TAG_TASK.into(), "status:todo".into()],
                    body: json!({
                        "title": "Thread fallback",
                        "status": "todo",
                        "discussion_thread_id": disc,
                        "origin_thread_id": "th-origin",
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        let op = eng
            .decide(
                &lead,
                TaskDecideReq {
                    task_id: tid.into(),
                    action: TaskDecideAction::Open,
                    kind: Some(DecisionKind::Approval),
                    question: Some("Approve?".into()),
                    why_blocked: Some("Need sign-off.".into()),
                    ..Default::default()
                },
            )
            .unwrap()
            .task;
        let iid = op.decision.unwrap().inbox_id.unwrap();
        assert_eq!(store.node_get(&iid).unwrap().unwrap().body["thread_id"], "th-origin", "{tid}");
    }
}

#[test]
fn s4a_cancelled_status_never_coerces_to_todo_and_manifest_includes_cancelled() {
    use impromptu_tasks::types::status_of_raw;
    use impromptu_tasks::TASKS_PLUGIN_TOML;

    // Every TaskStatus variant round-trips cleanly, plus the legacy "canceled" alias.
    for st in TaskStatus::ALL {
        let ser = serde_json::to_string(&st).unwrap();
        let de: TaskStatus = serde_json::from_str(&ser).unwrap();
        assert_eq!(de, st);
        assert_eq!(TaskStatus::parse(st.as_str()), Some(st));
    }
    assert_eq!(serde_json::from_str::<TaskStatus>("\"canceled\"").unwrap(), TaskStatus::Cancelled);

    // Cancelled nodes without an explicit `status:*` tag or `body.status` never coerce to Todo.
    assert_eq!(
        status_of_raw(&["task".into(), "cancelled".into()], &json!({ "title": "Bare" })),
        Some(TaskStatus::Cancelled)
    );
    assert_eq!(
        status_of_raw(&["task".into(), "CANCELED".into()], &json!({ "title": "Alias" })),
        Some(TaskStatus::Cancelled)
    );
    assert_eq!(
        status_of_raw(&["task".into()], &json!({ "title": "Res", "resolution": "cancelled" })),
        Some(TaskStatus::Cancelled)
    );
    // Explicit `status:archived` still wins over `resolution: cancelled`.
    assert_eq!(
        status_of_raw(
            &["task".into(), "status:archived".into()],
            &json!({ "title": "Migrated", "resolution": "cancelled" })
        ),
        Some(TaskStatus::Archived)
    );
    assert_eq!(status_of_raw(&["task".into()], &json!({ "title": "Unset" })), None);

    // Manifest schema exposes "cancelled" in badge.statuses and task_{create,update,list}.status,
    // plus external_hold / clear_external_hold.
    let status_enum_lines: Vec<&str> = TASKS_PLUGIN_TOML
        .lines()
        .filter(|l| l.starts_with("status = ") || l.starts_with("statuses = "))
        .collect();
    assert_eq!(status_enum_lines.len(), 4, "{status_enum_lines:?}");
    for line in status_enum_lines {
        assert!(line.contains("\"cancelled\""), "missing cancelled in plugin.toml: {line}");
    }
    assert_eq!(
        TASKS_PLUGIN_TOML.lines().filter(|l| l.starts_with("external_hold = ")).count(),
        2
    );
    assert_eq!(
        TASKS_PLUGIN_TOML.lines().filter(|l| l.starts_with("clear_external_hold = ")).count(),
        1
    );

    // DAG prerequisite error reports the real status ('cancelled' / 'unset'), never 'todo'.
    let store = in_memory_store();
    configure_tasks_store(&store).unwrap();
    let owner = Caller::human("owner").unwrap();
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("pre-unset".into()),
                tags: vec![TAG_TASK.into()],
                body: json!({ "title": "Unset prereq" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("pre-cancel".into()),
                tags: vec![TAG_TASK.into(), "status:cancelled".into()],
                body: json!({ "title": "Cancelled prereq", "status": "cancelled" }),
                expected_version: None,
            },
        )
        .unwrap();
    store.install_hook_plugin(&TaskDag::default()).unwrap();
    let eng = TaskEngine::new(Arc::new(store.clone()));
    let err_unset = eng
        .create(
            &owner,
            TaskCreateReq {
                id: Some("dep-unset".into()),
                title: "Dep unset".into(),
                status: Some(TaskStatus::InProgress),
                depends_on: vec!["pre-unset".into()],
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(err_unset.contains("is 'unset'"), "unexpected error: {err_unset}");
    let err_cancel = eng
        .create(
            &owner,
            TaskCreateReq {
                id: Some("dep-cancel".into()),
                title: "Dep cancel".into(),
                status: Some(TaskStatus::InProgress),
                depends_on: vec!["pre-cancel".into()],
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(err_cancel.contains("is 'cancelled'"), "unexpected error: {err_cancel}");
}

#[test]
fn s4a_external_hold_lifecycle_validation_authz_and_four_hold_states() {
    use impromptu_tasks::projection::{
        classify_work_hold_state, is_failure_parked_task, WorkHoldSignals,
    };
    use impromptu_tasks::types::{ExternalHold, WorkHoldState};
    use impromptu_tasks::{
        classify_task_attention, AttentionInput, TaskWaitSignals,
        EVENT_TASK_UPDATED,
    };

    for st in WorkHoldState::ALL {
        assert_eq!(WorkHoldState::parse(st.as_str()), Some(st));
        let is_fail = st == WorkHoldState::FailedParked;
        assert_eq!(st.counts_in_circuit_breaker(), is_fail);
        assert_eq!(st.is_error(), is_fail);
    }
    assert!(serde_json::from_value::<ExternalHold>(json!({
        "target": "upstream-goal-42",
        "reason": "Waiting",
        "extra": true,
    }))
    .is_err());

    let store = in_memory_store();
    configure_tasks_store(&store).unwrap();
    store.install_hook_plugin(&TaskDag::default()).unwrap();
    let eng = TaskEngine::new(Arc::new(store.clone()));
    let owner = Caller::human("owner").unwrap();
    let worker = Caller::agent("worker-other").unwrap();
    let cfg = TasksConfig::default();

    // Validation failures on create: blank target/reason, non-positive set_at_ms, terminal status.
    for bad in [
        ExternalHold { target: "   ".into(), reason: "ok".into(), set_at_ms: None },
        ExternalHold { target: "ext-1".into(), reason: "".into(), set_at_ms: None },
        ExternalHold { target: "ext-1".into(), reason: "ok".into(), set_at_ms: Some(0) },
        ExternalHold { target: "ext-1".into(), reason: "ok".into(), set_at_ms: Some(-5) },
    ] {
        assert!(eng
            .create(
                &owner,
                TaskCreateReq {
                    title: "Bad hold".into(),
                    status: Some(TaskStatus::Blocked),
                    external_hold: Some(bad),
                    ..Default::default()
                },
            )
            .is_err());
    }
    for term in [TaskStatus::Done, TaskStatus::Cancelled, TaskStatus::Archived] {
        assert!(eng
            .create(
                &owner,
                TaskCreateReq {
                    title: "Term hold".into(),
                    status: Some(term),
                    external_hold: Some(ExternalHold {
                        target: "ext-1".into(),
                        reason: "nope".into(),
                        set_at_ms: None,
                    }),
                    ..Default::default()
                },
            )
            .is_err());
    }

    // Create held task without set_at_ms or deferred_until_ms.
    let held = eng
        .create(
            &owner,
            TaskCreateReq {
                id: Some("t-held".into()),
                title: "Held on upstream".into(),
                status: Some(TaskStatus::Blocked),
                external_hold: Some(ExternalHold {
                    target: " upstream-goal-42 ".into(),
                    reason: " Awaiting upstream API ".into(),
                    set_at_ms: None,
                }),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(held.task.blocked_kind, Some(BlockedKind::External));
    assert_eq!(held.task.block_category, Some(WorkHoldState::HeldExternal));
    let eh = held.task.external_hold.expect("external_hold persisted");
    assert_eq!(eh.target, "upstream-goal-42");
    assert_eq!(eh.reason, "Awaiting upstream API");
    assert!(eh.set_at_ms.unwrap_or(0) > 0);
    assert!(held.node.body.get("deferred_until_ms").is_none());

    // Even with stale dispatch-ledger park, held_external is NEVER failed_parked.
    let ledger_sig = WorkHoldSignals { dispatch_ledger_parked: true, ..Default::default() };
    assert!(!is_failure_parked_task(&held.node, &ledger_sig));
    assert_eq!(classify_work_hold_state(&held.node, &ledger_sig), Some(WorkHoldState::HeldExternal));

    // Non-expiring: stays out of Needs You attention, badge blocked_count, and attention_count
    // even 30 days later with zero deferred_until_ms.
    let far_future = now_unix_ms() + 30 * 86_400_000;
    assert!(classify_task_attention(AttentionInput {
        node: &held.node,
        is_container: false,
        signals: &TaskWaitSignals::default(),
        unblocks_count: 0,
        sla: &cfg.sla,
        max_consecutive_failures: 2,
        now_ms: far_future,
    })
    .is_none());
    let badge = evaluate_badge(&store, &TaskBadgeConfig::default()).unwrap();
    assert_eq!(badge.blocked_count, 0);
    assert_eq!(badge.attention_count, 0);
    let ny = eng
        .list(TaskListReq { view: Some(TaskListView::NeedsYou), ..Default::default() })
        .unwrap();
    assert!(ny.tasks.iter().all(|t| t.id != "t-held"));

    // Conflicting external_hold + clear_external_hold=true fails closed.
    assert!(eng
        .update(
            &owner,
            &cfg,
            TaskUpdateReq {
                task_id: "t-held".into(),
                external_hold: Some(ExternalHold {
                    target: "chg-2".into(),
                    reason: "r".into(),
                    set_at_ms: None,
                }),
                clear_external_hold: Some(true),
                ..Default::default()
            },
        )
        .is_err());

    // Migrating a snoozed task to external_hold strips stale deferred_until_ms and is NOT quiet.
    let snoozed = eng
        .create(
            &owner,
            TaskCreateReq {
                id: Some("t-mig".into()),
                title: "Migrate snooze".into(),
                status: Some(TaskStatus::Blocked),
                parked_reason: Some("old wait".into()),
                ..Default::default()
            },
        )
        .unwrap();
    eng.update(
        &owner,
        &cfg,
        TaskUpdateReq {
            task_id: snoozed.task.id.clone(),
            deferred_until_ms: Some(far_future),
            ..Default::default()
        },
    )
    .unwrap();
    let seq_before = store.head_seq().unwrap();
    let migrated = eng
        .update(
            &owner,
            &cfg,
            TaskUpdateReq {
                task_id: "t-mig".into(),
                active_form: Some("Holding".into()),
                external_hold: Some(ExternalHold {
                    target: "chg-1042".into(),
                    reason: "Waiting on upstream change".into(),
                    set_at_ms: Some(1_700_000_000_000),
                }),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(migrated.node.body.get("deferred_until_ms").is_none());
    assert!(migrated.node.body.get("deferred_at_ms").is_none());
    assert_eq!(migrated.task.external_hold.unwrap().set_at_ms, Some(1_700_000_000_000));
    assert_eq!(migrated.task.block_category, Some(WorkHoldState::HeldExternal));
    let upd_ev = store
        .events_since(seq_before, None)
        .unwrap()
        .into_iter()
        .find(|e| e.kind == EVENT_TASK_UPDATED && e.target == "t-mig")
        .expect("task.updated emitted");
    assert_eq!(upd_ev.payload["quiet"], json!(false));

    // Resuming Blocked -> Todo auto-clears external_hold; closing as Cancelled auto-clears too.
    let resumed = eng
        .update(
            &owner,
            &cfg,
            TaskUpdateReq {
                task_id: "t-mig".into(),
                status: Some(TaskStatus::Todo),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(resumed.task.external_hold.is_none());
    assert!(resumed.task.block_category.is_none());
    let cancelled = eng
        .update(
            &owner,
            &cfg,
            TaskUpdateReq {
                task_id: "t-held".into(),
                status: Some(TaskStatus::Cancelled),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(cancelled.task.status, TaskStatus::Cancelled);
    assert!(cancelled.task.external_hold.is_none());
    assert!(cancelled.task.block_category.is_none());

    // Unauthorized non-owner agent cannot mask a circuit-open task with external_hold.
    let cb = eng
        .create(
            &owner,
            TaskCreateReq {
                id: Some("t-cb".into()),
                title: "Circuit open".into(),
                owner: Some("agent:worker-assigned".into()),
                status: Some(TaskStatus::Blocked),
                tags: vec![TAG_CIRCUIT_OPEN.into(), TAG_PARKED.into()],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(cb.task.block_category, Some(WorkHoldState::FailedParked));
    assert!(is_failure_parked_task(&cb.node, &WorkHoldSignals::default()));
    let denied = eng
        .update(
            &worker,
            &cfg,
            TaskUpdateReq {
                task_id: "t-cb".into(),
                external_hold: Some(ExternalHold {
                    target: "ext-9".into(),
                    reason: "mask".into(),
                    set_at_ms: None,
                }),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(denied.starts_with("PermissionDenied:"), "expected PermissionDenied, got: {denied}");
    let allowed = eng
        .update(
            &owner,
            &cfg,
            TaskUpdateReq {
                task_id: "t-cb".into(),
                external_hold: Some(ExternalHold {
                    target: "ext-9".into(),
                    reason: "Intentional hold after review".into(),
                    set_at_ms: None,
                }),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(allowed.task.block_category, Some(WorkHoldState::HeldExternal));
    assert!(!is_failure_parked_task(&allowed.node, &WorkHoldSignals::default()));
    let cleared = eng
        .update(
            &owner,
            &cfg,
            TaskUpdateReq {
                task_id: "t-cb".into(),
                clear_external_hold: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(cleared.task.external_hold.is_none());
    assert_eq!(cleared.task.block_category, Some(WorkHoldState::FailedParked));

    // Decision-resolve regression: NeedsDecision (ready=false, deps_ready=true) resumes cleanly
    // to InProgress; with an active external_hold it lands in Blocked(External).
    eng.create(
        &owner,
        TaskCreateReq {
            id: Some("t-dec-ok".into()),
            title: "Decision resume".into(),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    eng.decide(
        &owner,
        TaskDecideReq {
            task_id: "t-dec-ok".into(),
            action: TaskDecideAction::Open,
            question: Some("Proceed?".into()),
            why_blocked: Some("Need choice.".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let rd_dec = impromptu_tasks::compute_task_readiness(&store, "t-dec-ok").unwrap();
    assert!(!rd_dec.ready);
    assert!(rd_dec.deps_ready);
    assert_eq!(rd_dec.block_category, Some(WorkHoldState::AwaitingDecision));
    let resolved_ok = eng
        .decide(
            &owner,
            TaskDecideReq {
                task_id: "t-dec-ok".into(),
                action: TaskDecideAction::Resolve,
                answer: Some("Yes".into()),
                resume_status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(resolved_ok.task.status, TaskStatus::InProgress);

    eng.create(
        &owner,
        TaskCreateReq {
            id: Some("t-dec-held".into()),
            title: "Decision with hold".into(),
            status: Some(TaskStatus::Todo),
            external_hold: Some(ExternalHold {
                target: "ext-release-9".into(),
                reason: "Wait for release".into(),
                set_at_ms: None,
            }),
            ..Default::default()
        },
    )
    .unwrap();
    eng.decide(
        &owner,
        TaskDecideReq {
            task_id: "t-dec-held".into(),
            action: TaskDecideAction::Open,
            question: Some("Approve plan?".into()),
            why_blocked: Some("Need approval.".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let resolved_held = eng
        .decide(
            &owner,
            TaskDecideReq {
                task_id: "t-dec-held".into(),
                action: TaskDecideAction::Resolve,
                answer: Some("Approved".into()),
                resume_status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(resolved_held.task.status, TaskStatus::Blocked);
    assert_eq!(resolved_held.task.blocked_kind, Some(BlockedKind::External));
    assert_eq!(resolved_held.task.block_category, Some(WorkHoldState::HeldExternal));

    // P1.3: Non-circuit_open failure-parked tasks (parked_stage, attempts cap, last_*_error)
    // also reject external_hold from unauthorized callers, while non-failure parked external
    // waits remain migratable.
    for (tid, extra) in [
        ("t-fp-stage", json!({ "parked_stage": "dispatch" })),
        ("t-fp-cap", json!({ "dispatch_attempts": 3, "max_attempts": 3 })),
        ("t-fp-err", json!({ "last_submit_error": "merge conflict" })),
    ] {
        let mut body = json!({
            "title": tid,
            "status": "blocked",
            "owner": "agent:worker-assigned",
            "parked": true,
            "blocked_kind": "parked",
        });
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some(tid.into()),
                    tags: vec![TAG_TASK.into(), "status:blocked".into(), TAG_PARKED.into()],
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
        let err = eng
            .update(
                &worker,
                &cfg,
                TaskUpdateReq {
                    task_id: tid.into(),
                    external_hold: Some(ExternalHold {
                        target: "ext-9".into(),
                        reason: "mask".into(),
                        set_at_ms: None,
                    }),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert!(err.starts_with("PermissionDenied:"), "{tid}: {err}");
        let ok = eng
            .update(
                &owner,
                &cfg,
                TaskUpdateReq {
                    task_id: tid.into(),
                    external_hold: Some(ExternalHold {
                        target: "ext-9".into(),
                        reason: "Reviewed hold".into(),
                        set_at_ms: None,
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(ok.task.block_category, Some(WorkHoldState::HeldExternal), "{tid}");
    }
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("t-pk-ext-wait".into()),
                tags: vec![TAG_TASK.into(), "status:blocked".into(), TAG_PARKED.into()],
                body: json!({
                    "title": "Non-failure parked wait",
                    "status": "blocked",
                    "owner": "agent:worker-assigned",
                    "parked": true,
                    "blocked_kind": "external",
                    "parked_reason": "Waiting on upstream",
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let mig_ext = eng
        .update(
            &worker,
            &cfg,
            TaskUpdateReq {
                task_id: "t-pk-ext-wait".into(),
                external_hold: Some(ExternalHold {
                    target: "upstream-goal-42".into(),
                    reason: "Migrate external wait".into(),
                    set_at_ms: None,
                }),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(mig_ext.task.block_category, Some(WorkHoldState::HeldExternal));

    // P2.3: Blocked -> NeedsDecision preserves external_hold; Todo -> InProgress clears it.
    let to_nd = eng
        .update(
            &owner,
            &cfg,
            TaskUpdateReq {
                task_id: "t-pk-ext-wait".into(),
                status: Some(TaskStatus::NeedsDecision),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(to_nd.task.status, TaskStatus::NeedsDecision);
    assert_eq!(
        to_nd.task.external_hold.as_ref().map(|h| h.target.as_str()),
        Some("upstream-goal-42")
    );
    eng.create(
        &owner,
        TaskCreateReq {
            id: Some("t-todo-start".into()),
            title: "Start clears hold".into(),
            status: Some(TaskStatus::Todo),
            external_hold: Some(ExternalHold {
                target: "ext-start".into(),
                reason: "Wait".into(),
                set_at_ms: None,
            }),
            ..Default::default()
        },
    )
    .unwrap();
    let started = eng
        .update(
            &owner,
            &cfg,
            TaskUpdateReq {
                task_id: "t-todo-start".into(),
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(started.task.status, TaskStatus::InProgress);
    assert!(started.task.external_hold.is_none());
    assert!(started.task.block_category.is_none());
}

#[test]
fn s4a_compute_task_readiness_honors_status_waits_external_hold_and_children() {
    use impromptu_tasks::dag::compute_task_readiness_with_waits;
    use impromptu_tasks::types::WorkHoldState;
    use impromptu_tasks::compute_task_readiness;

    let store = in_memory_store();
    let owner = Caller::human("owner").unwrap();
    let put = |id: &str, tags: &[&str], body: Value| {
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    };

    put("r-todo", &[TAG_TASK, "status:todo"], json!({ "title": "Todo", "status": "todo" }));
    let rd_todo = compute_task_readiness(&store, "r-todo").unwrap();
    assert!(rd_todo.ready && rd_todo.deps_ready);
    assert_eq!(rd_todo.reason, None);

    let rd_ext_wait =
        compute_task_readiness_with_waits(&store, "r-todo", &["human:alice".into()]).unwrap();
    assert!(!rd_ext_wait.ready && rd_ext_wait.deps_ready);
    assert_eq!(rd_ext_wait.waiting_on, vec!["human:alice"]);
    assert_eq!(rd_ext_wait.block_category, Some(WorkHoldState::AwaitingDecision));

    put("r-ip", &[TAG_TASK, "status:in_progress"], json!({ "title": "IP", "status": "in_progress" }));
    assert!(compute_task_readiness(&store, "r-ip").unwrap().ready);
    assert!(!compute_task_readiness_with_waits(&store, "r-ip", &["external:ci".into()]).unwrap().ready);

    for (id, st, expected_reason) in [
        ("r-blk", "blocked", "Blocked"),
        ("r-nd", "needs_decision", "Awaiting decision"),
        ("r-done", "done", "Done"),
        ("r-can", "cancelled", "Cancelled"),
        ("r-arch", "archived", "Archived"),
    ] {
        put(id, &[TAG_TASK, &format!("status:{st}")], json!({ "title": id, "status": st }));
        let rd = compute_task_readiness(&store, id).unwrap();
        assert!(!rd.ready, "{id} must not be ready");
        assert!(rd.deps_ready, "{id} has no unresolved depends_on");
        assert_eq!(rd.reason.as_deref(), Some(expected_reason), "{id}");
    }

    put(
        "r-body-wait",
        &[TAG_TASK, "status:todo"],
        json!({ "title": "Body wait", "status": "todo", "waiting_on": ["external:ci"] }),
    );
    let rd_bw = compute_task_readiness(&store, "r-body-wait").unwrap();
    assert!(!rd_bw.ready && rd_bw.deps_ready);
    assert_eq!(rd_bw.waiting_on, vec!["external:ci"]);
    assert_eq!(rd_bw.block_category, Some(WorkHoldState::HeldExternal));

    put("r-awaits", &[TAG_TASK, "status:todo"], json!({ "title": "Awaits", "status": "todo" }));
    store
        .edge_put_kind(&owner, "r-awaits", &Handle::parse("human:bob").unwrap(), "awaits")
        .unwrap();
    let rd_aw = compute_task_readiness(&store, "r-awaits").unwrap();
    assert!(!rd_aw.ready && rd_aw.deps_ready);
    assert_eq!(rd_aw.waiting_on, vec!["human:bob"]);

    put(
        "r-held",
        &[TAG_TASK, "status:todo"],
        json!({
            "title": "Held",
            "status": "todo",
            "external_hold": { "target": "upstream-goal-42", "reason": "Wait", "set_at_ms": 1000 }
        }),
    );
    let rd_held = compute_task_readiness(&store, "r-held").unwrap();
    assert!(!rd_held.ready && rd_held.deps_ready);
    assert_eq!(rd_held.block_category, Some(WorkHoldState::HeldExternal));
    assert_eq!(rd_held.reason.as_deref(), Some("Held externally on upstream-goal-42"));

    // Container with 1 done child + 2 held subtasks on the same external target.
    put("c-held", &[TAG_TASK, "status:blocked"], json!({ "title": "Epic", "status": "blocked" }));
    put("c-d1", &[TAG_TASK, "status:done"], json!({ "title": "Done", "status": "done" }));
    for cid in ["c-h1", "c-h2"] {
        put(
            cid,
            &[TAG_TASK, "status:blocked", TAG_PARKED],
            json!({
                "title": cid,
                "status": "blocked",
                "external_hold": { "target": "upstream-goal-42", "reason": "Wait", "set_at_ms": 1000 }
            }),
        );
        store.edge_put_kind(&owner, cid, &Handle::Node("c-held".into()), EDGE_KIND_SUBTASK_OF).unwrap();
    }
    store.edge_put_kind(&owner, "c-d1", &Handle::Node("c-held".into()), EDGE_KIND_SUBTASK_OF).unwrap();
    let rd_ch = compute_task_readiness(&store, "c-held").unwrap();
    assert!(!rd_ch.ready && rd_ch.deps_ready);
    assert_eq!(rd_ch.blocking_children, vec!["c-h1", "c-h2"]);
    assert_eq!(rd_ch.block_category, Some(WorkHoldState::HeldExternal));
    assert_eq!(rd_ch.reason.as_deref(), Some("Held externally (2 subtasks on upstream-goal-42)"));

    // Container with clean todo + done + cancelled children is ready; nested blocked grandchild is not.
    put("c-ok", &[TAG_TASK, "status:todo"], json!({ "title": "OK", "status": "todo" }));
    put("c-ok-t", &[TAG_TASK, "status:todo"], json!({ "title": "T", "status": "todo" }));
    put("c-ok-c", &[TAG_TASK, "status:cancelled"], json!({ "title": "C", "status": "cancelled" }));
    store.edge_put_kind(&owner, "c-ok-t", &Handle::Node("c-ok".into()), EDGE_KIND_SUBTASK_OF).unwrap();
    store.edge_put_kind(&owner, "c-ok-c", &Handle::Node("c-ok".into()), EDGE_KIND_SUBTASK_OF).unwrap();
    assert!(compute_task_readiness(&store, "c-ok").unwrap().ready);

    put("c-gc", &[TAG_TASK, "status:todo"], json!({ "title": "GC", "status": "todo" }));
    store.edge_put_kind(&owner, "c-gc", &Handle::Node("c-ok-t".into()), EDGE_KIND_SUBTASK_OF).unwrap();
    store.edge_put_kind(&owner, "c-gc", &Handle::Node("r-todo".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    let rd_nested = compute_task_readiness(&store, "c-ok").unwrap();
    assert!(!rd_nested.ready && rd_nested.deps_ready);
    assert_eq!(rd_nested.blocking_children, vec!["c-gc"]);

    // P2.4a: A child carrying external_hold while in NeedsDecision is AwaitingDecision, not held.
    put("c-mix", &[TAG_TASK, "status:todo"], json!({ "title": "Mix", "status": "todo" }));
    put(
        "c-mix-nd",
        &[TAG_TASK, "status:needs_decision"],
        json!({
            "title": "ND + hold",
            "status": "needs_decision",
            "external_hold": { "target": "upstream-goal-42", "reason": "Wait", "set_at_ms": 1000 }
        }),
    );
    store.edge_put_kind(&owner, "c-mix-nd", &Handle::Node("c-mix".into()), EDGE_KIND_SUBTASK_OF).unwrap();
    let rd_mix = compute_task_readiness(&store, "c-mix").unwrap();
    assert_eq!(rd_mix.block_category, Some(WorkHoldState::WaitingOnDep));
    assert_eq!(rd_mix.reason.as_deref(), Some("Blocked by 1 subtask"));

    // P2.4b: Dep-blocked or FailedParked parent with held children reports its own reason first.
    store.edge_put_kind(&owner, "c-held", &Handle::Node("r-todo".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    let rd_ch_dep = compute_task_readiness(&store, "c-held").unwrap();
    assert_eq!(rd_ch_dep.block_category, Some(WorkHoldState::WaitingOnDep));
    assert!(
        !rd_ch_dep.reason.as_deref().unwrap_or("").starts_with("Held externally"),
        "unexpected reason: {:?}",
        rd_ch_dep.reason
    );
}

#[test]
fn s4a_count_leaf_work_and_human_summary_projection() {
    use impromptu_tasks::projection::{count_leaf_work, project_work_copy};
    use impromptu_tasks::query::{build_enriched_task_json, TaskEnrichInput, TaskFieldsMode};
    use impromptu_tasks::{project_workstreams, TaskEdgeGraph, TAG_TASK_CONTAINER};

    let store = in_memory_store();
    let owner = Caller::human("owner").unwrap();
    let now = 1_800_000_000_000i64;
    let put = |id: &str, tags: &[&str], body: Value| {
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    };

    put("p-tag", &[TAG_TASK, TAG_TASK_CONTAINER, "status:todo"], json!({ "title": "P tag", "status": "todo" }));
    put("p-done", &[TAG_TASK, "status:done"], json!({ "title": "P done", "status": "done" }));
    put("l-done", &[TAG_TASK, "status:done"], json!({ "title": "L done", "status": "done", "completed_at_ms": now - 60_000 }));
    store.edge_put_kind(&owner, "l-done", &Handle::Node("p-done".into()), EDGE_KIND_SUBTASK_OF).unwrap();
    put("p-arch", &[TAG_TASK, "status:todo"], json!({ "title": "P arch", "status": "todo" }));
    put("l-arch", &[TAG_TASK, "status:archived"], json!({ "title": "L arch", "status": "archived" }));
    store.edge_put_kind(&owner, "l-arch", &Handle::Node("p-arch".into()), EDGE_KIND_SUBTASK_OF).unwrap();
    put("l-done-sup", &[TAG_TASK, "status:done", TAG_SUPERSEDED], json!({ "title": "Done sup", "status": "done", "resolution": "superseded", "completed_at_ms": now - 60_000 }));
    put("l-blk-sup", &[TAG_TASK, "status:blocked", TAG_SUPERSEDED], json!({ "title": "Blk sup", "status": "blocked" }));
    put("l-app", &[TAG_TASK, "status:approved"], json!({ "title": "App", "status": "approved", "submitted_change": 0 }));
    put("l-sub", &[TAG_TASK, "status:approved"], json!({ "title": "Sub", "status": "approved", "submitted_change": 4201 }));
    put("l-can", &[TAG_TASK, "status:cancelled"], json!({ "title": "Can", "status": "cancelled" }));
    put("l-nd", &[TAG_TASK, "status:needs_decision"], json!({ "title": "ND", "status": "needs_decision" }));
    put("l-todo-ok", &[TAG_TASK, "status:todo"], json!({ "title": "Ready", "status": "todo" }));
    store.edge_put_kind(&owner, "l-todo-ok", &Handle::Node("l-sub".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    put("p-prom", &[TAG_TASK, "status:todo", "requires:promoted"], json!({ "title": "Prom", "status": "todo" }));
    store.edge_put_kind(&owner, "p-prom", &Handle::Node("l-sub".into()), EDGE_KIND_DEPENDS_ON).unwrap();
    put("l-todo-prom", &[TAG_TASK, "status:todo"], json!({ "title": "Wait prom", "status": "todo" }));
    store.edge_put_kind(&owner, "l-todo-prom", &Handle::Node("p-prom".into()), EDGE_KIND_SUBTASK_OF).unwrap();

    let all = impromptu_tasks::load_all_tasks(&store).unwrap();
    let graph = TaskEdgeGraph::load(&store).unwrap();
    let counts = count_leaf_work(all.iter(), &graph, &BTreeMap::new(), now);
    assert_eq!(counts.container_count, 4); // p-tag, p-done, p-arch, p-prom
    assert_eq!(counts.stage_counts.approved, 1);
    assert_eq!(counts.stage_counts.submitted, 1);
    assert_eq!(counts.stage_counts.done, 2); // l-done + l-done-sup
    assert_eq!(counts.done_30m_count, 1); // l-done only
    assert_eq!(counts.done_24h_count, 1);
    assert_eq!(counts.stage_counts.blocked, 0); // l-blk-sup excluded
    assert_eq!(counts.stage_counts.cancelled, 1);
    assert_eq!(counts.stage_counts.needs_decision, 1);
    assert_eq!(counts.stage_counts.todo, 2);
    assert_eq!(counts.todo_ready_count, 1); // l-todo-ok unlocked by l-sub; l-todo-prom gated
    assert_eq!(counts.superseded_count, 2); // l-done-sup + l-blk-sup
    assert_eq!(counts.hold_counts.waiting_on_dep, 1);
    assert_eq!(counts.hold_counts.awaiting_decision, 1);

    let (ws, _) = project_workstreams(&all, &BTreeMap::new(), &graph, &BTreeMap::new(), &BTreeMap::new());
    let ws_sub: usize = ws.iter().map(|w| w.leaf_counts.get("submitted").copied().unwrap_or(0)).sum();
    let ws_app: usize = ws.iter().map(|w| w.leaf_counts.get("approved").copied().unwrap_or(0)).sum();
    let ws_can: usize = ws.iter().map(|w| w.leaf_counts.get("cancelled").copied().unwrap_or(0)).sum();
    assert_eq!((ws_sub, ws_app, ws_can), (1, 1, 1));

    // P2.5b: workstreams skips a blocked leaf carrying a terminal done resolution, matching
    // count_leaf_work.
    put(
        "l-blk-dup",
        &[TAG_TASK, "status:blocked"],
        json!({ "title": "Blocked duplicate", "status": "blocked", "resolution": "duplicate" }),
    );
    let all_wf = impromptu_tasks::load_all_tasks(&store).unwrap();
    let counts_wf = count_leaf_work(all_wf.iter(), &graph, &BTreeMap::new(), now);
    let (ws_wf, _) = project_workstreams(&all_wf, &BTreeMap::new(), &graph, &BTreeMap::new(), &BTreeMap::new());
    let ws_blk: usize = ws_wf.iter().map(|w| w.leaf_counts.get("blocked").copied().unwrap_or(0)).sum();
    assert_eq!(counts_wf.stage_counts.blocked, 0);
    assert_eq!(ws_blk, 0);

    // human_summary vs agent_spec stripping.
    let raw_spec = "\
<!-- AGENTS_WATERMARK: 2026-12-17T21:54PT -->\n\
`[AGENTS.md: 2026-12-17.2 (Dec 17 21:54 PT)]` — [Owner Directive `post-100`]\n\
[scope: packages/tasks]\n\
goal:123 **Context:** Fix the flaky startup check in foo.rs (e.g. v1.2) for 日本語 users (msg-01a2ad8d-0624-7e9d-9d59-30522f3ba641, `status:blocked`, node-1798423519450-25, 0123456789abcdef0123456789abcdef, hold:alice). \
Shipped baseline in 2026. Third sentence should be omitted from summary.\n\
\n\
```rust\n\
fn ignore_me() {}\n\
```\n\
- **Touch ONLY:** `packages/tasks/src/types.rs`\n\
- **DO NOT touch:** `core/**`\n\
### Exclusive File Ownership\n\
Everything inside this section stays hidden, including `wl:model:fast` and `task:container`.\n\
### Principles Applied\n\
- model-the-domain.md\n";
    let (hs, spec) = project_work_copy(None, Some(raw_spec), &["hold:"]);
    let hs = hs.expect("human_summary expected");
    assert_eq!(
        hs,
        "Fix the flaky startup check in foo.rs (e.g. v1.2) for 日本語 users. Shipped baseline in 2026."
    );
    assert_eq!(spec.as_deref(), Some(raw_spec.trim()));

    // Inline fence tail, URL preservation, plain 1-sentence, pure boilerplate, and empty.
    let (hs_inline, _) = project_work_copy(
        Some("See https://example.com/docs for details. Touch ONLY: src/lib.rs"),
        None,
        &[],
    );
    assert_eq!(hs_inline.as_deref(), Some("See https://example.com/docs for details."));
    assert_eq!(
        project_work_copy(None, Some("Fix the login button."), &[]),
        (Some("Fix the login button.".to_string()), None)
    );
    let only_meta = "[AGENTS.md: 2026-12-17]\n- Touch ONLY: src/a.rs\nstatus:blocked circuit-open";
    assert_eq!(project_work_copy(None, Some(only_meta), &[]), (None, Some(only_meta.to_string())));
    assert_eq!(project_work_copy(None, None, &[]), (None, None));

    // build_enriched_task_json drops agent_spec in Summary mode and preserves it in Full mode.
    put("l-spec", &[TAG_TASK, "status:todo"], json!({ "title": "Spec", "status": "todo", "description": raw_spec }));
    let spec_node = store.node_get("l-spec").unwrap().unwrap();
    let empty_map = BTreeMap::new();
    let enrich = |fields| {
        build_enriched_task_json(TaskEnrichInput {
            node: &spec_node,
            graph: &graph,
            nodes_map: &empty_map,
            attention: None,
            auto_handling: None,
            review: None,
            change: None,
            unblocks_count: 0,
            waiting_on: json!([]),
            wait_refs: &[],
            extra_blocking_ids: &[],
            include_blocker_detail: false,
            descendant_waiting: json!([]),
            fields,
            live_ids: None,
            deleted_ids: None,
        })
        .unwrap()
    };
    let full = enrich(TaskFieldsMode::Full);
    assert!(full.get("human_summary").is_some());
    assert!(full.get("agent_spec").is_some());
    let compact = enrich(TaskFieldsMode::Summary);
    assert!(compact.get("human_summary").is_some());
    assert!(compact.get("agent_spec").is_none());
}

#[test]
fn s6_workstreams_ignore_drifted_thread_text_and_strip_task_audit_titles() {
    use impromptu_tasks::{project_workstreams, TaskEdgeGraph};

    let (eng, store, _backend, _hooks) = open_engine_with_hooks();
    let lead = Caller::agent("lead").unwrap();

    // 1. Shared thread with only drifted chat `text`/`body` (no explicit `title`/`summary`)
    //    falls back to the highest-priority non-terminal lead member, never the drifted chat text
    //    and never an older terminal P0 task.
    let t_done = eng
        .create(
            &lead,
            TaskCreateReq {
                title: "Finished setup".into(),
                priority: Some(0),
                status: Some(TaskStatus::Done),
                thread_id: Some("post-drift".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    let t_p2 = eng
        .create(
            &lead,
            TaskCreateReq {
                title: "Polish tooltip copy".into(),
                priority: Some(2),
                thread_id: Some("post-drift".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    let t_p1 = eng
        .create(
            &lead,
            TaskCreateReq {
                title: "Fix queue retry backoff".into(),
                priority: Some(1),
                thread_id: Some("post-drift".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .task;

    // 2. Shared thread whose explicit title is a `[task] ... created ...:` audit extracts subject
    //    and strips trailing `by <actor>`.
    let a1 = eng
        .create(
            &lead,
            TaskCreateReq {
                title: "Sub-item one".into(),
                thread_id: Some("post-created".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    let a2 = eng
        .create(
            &lead,
            TaskCreateReq {
                title: "Sub-item two".into(),
                thread_id: Some("post-created".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .task;

    // 3. Shared thread whose explicit title is a `[task] ... review: approve by ...` audit
    //    rejects the audit line and falls back to the lead member title.
    let r1 = eng
        .create(
            &lead,
            TaskCreateReq {
                title: "Audit fallback primary".into(),
                priority: Some(1),
                thread_id: Some("post-review".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .task;
    let r2 = eng
        .create(
            &lead,
            TaskCreateReq {
                title: "Audit fallback secondary".into(),
                priority: Some(3),
                thread_id: Some("post-review".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .task;

    let mut tasks = Vec::new();
    for (id, ot) in [
        (&t_done.id, "post-drift"),
        (&t_p2.id, "post-drift"),
        (&t_p1.id, "post-drift"),
        (&a1.id, "post-created"),
        (&a2.id, "post-created"),
        (&r1.id, "post-review"),
        (&r2.id, "post-review"),
    ] {
        let mut n = store.node_get(id).unwrap().unwrap();
        n.body["origin_thread_id"] = json!(ot);
        tasks.push(n);
    }
    let mk_thread = |id: &str, body: serde_json::Value| {
        let mut n = tasks[0].clone();
        n.id = id.to_string();
        n.tags = vec!["message".into()];
        n.body = body;
        n.deleted = false;
        n
    };
    let mut extra = BTreeMap::new();
    extra.insert(
        "post-drift".to_string(),
        mk_thread(
            "post-drift",
            json!({ "text": "Unrelated drifted chat root from last month", "body": "Also drifted" }),
        ),
    );
    extra.insert(
        "post-created".to_string(),
        mk_thread(
            "post-created",
            json!({ "title": "[task] task-900 created (P1): Unify release checks by @lead" }),
        ),
    );
    extra.insert(
        "post-review".to_string(),
        mk_thread(
            "post-review",
            json!({ "title": "[task] task-901 review: approve by reviewer (1/1)" }),
        ),
    );

    let (ws, _) = project_workstreams(
        &tasks,
        &extra,
        &TaskEdgeGraph::default(),
        &BTreeMap::new(),
        &BTreeMap::new(),
    );
    let by_id: BTreeMap<_, _> = ws.iter().map(|w| (w.id.as_str(), w)).collect();

    let drift = by_id.get("thread:post-drift").expect("drift workstream");
    assert_eq!(drift.title, "Fix queue retry backoff");
    assert_eq!(drift.origin_thread.as_ref().and_then(|o| o.title.as_deref()), None);

    let created = by_id.get("thread:post-created").expect("created workstream");
    assert_eq!(created.title, "Unify release checks");
    assert_eq!(
        created.origin_thread.as_ref().and_then(|o| o.title.as_deref()),
        Some("Unify release checks")
    );

    let review = by_id.get("thread:post-review").expect("review workstream");
    assert_eq!(review.title, "Audit fallback primary");
    assert_eq!(review.origin_thread.as_ref().and_then(|o| o.title.as_deref()), None);

    // 4. Case-insensitive `Created`, qualified `by agent:<id>` stripped, bare `by date` preserved.
    extra.insert(
        "post-created".to_string(),
        mk_thread(
            "post-created",
            json!({ "title": "[task] task-902 Created (todo, P1): Sort rows by date" }),
        ),
    );
    extra.insert(
        "post-review".to_string(),
        mk_thread(
            "post-review",
            json!({ "title": "[task] task-903 created (todo, P1): Keep focus calm by agent:lead" }),
        ),
    );
    let (ws2, _) = project_workstreams(
        &tasks,
        &extra,
        &TaskEdgeGraph::default(),
        &BTreeMap::new(),
        &BTreeMap::new(),
    );
    let by_id2: BTreeMap<_, _> = ws2.iter().map(|w| (w.id.as_str(), w)).collect();
    assert_eq!(by_id2["thread:post-created"].title, "Sort rows by date");
    assert_eq!(by_id2["thread:post-review"].title, "Keep focus calm");
}

#[test]
fn workstream_critical_blocker_excludes_internal_blocked_container_rollup() {
    use impromptu_tasks::{
        project_workstreams, AttentionReason, TaskAttention, TaskEdgeGraph, TAG_TASK_CONTAINER,
    };

    let store = in_memory_store();
    let owner = Caller::human("owner").unwrap();
    let put = |id: &str, tags: &[&str], body: Value| {
        store
            .node_put(
                &owner,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    };
    let child_of = |child: &str, parent: &str| {
        store
            .edge_put_kind(&owner, child, &Handle::Node(parent.into()), EDGE_KIND_SUBTASK_OF)
            .unwrap();
    };
    let dep_on = |dep: &str, prereq: &str| {
        store
            .edge_put_kind(&owner, dep, &Handle::Node(prereq.into()), EDGE_KIND_DEPENDS_ON)
            .unwrap();
    };

    // (a) status:blocked container root with only non-blocked open leaves (in_progress/approved):
    // critical_blocker == None, completed == false, and container owner retained in active_agents.
    put(
        "c-open-leaves",
        &[TAG_TASK, TAG_TASK_CONTAINER, "status:blocked"],
        json!({
            "title": "Blocked container with running leaves",
            "status": "blocked",
            "priority": 1,
            "owner": "agent:pm-open"
        }),
    );
    put(
        "c-open-l1",
        &[TAG_TASK, "status:in_progress"],
        json!({ "title": "Running leaf", "status": "in_progress", "priority": 2 }),
    );
    put(
        "c-open-l2",
        &[TAG_TASK, "status:approved"],
        json!({ "title": "Approved leaf", "status": "approved", "priority": 2 }),
    );
    child_of("c-open-l1", "c-open-leaves");
    child_of("c-open-l2", "c-open-leaves");

    // Edge case 1: status:blocked container with all leaves done still has completed == false,
    // retains container owner in active_agents, and critical_blocker == None.
    put(
        "c-all-done",
        &[TAG_TASK, TAG_TASK_CONTAINER, "status:blocked"],
        json!({
            "title": "Awaiting closeout",
            "status": "blocked",
            "priority": 1,
            "owner": "agent:pm-closeout"
        }),
    );
    put(
        "c-all-done-l1",
        &[TAG_TASK, "status:done"],
        json!({ "title": "Done leaf", "status": "done", "priority": 2 }),
    );
    child_of("c-all-done-l1", "c-all-done");

    // (b) status:blocked P1 container root (lexicographically smaller ID) with a P2 blocked leaf:
    // the blocked leaf must win critical_blocker, never the container root.
    put(
        "c-has-blk-leaf",
        &[TAG_TASK, TAG_TASK_CONTAINER, "status:blocked"],
        json!({ "title": "P1 blocked container", "status": "blocked", "priority": 1 }),
    );
    put(
        "z-blk-leaf",
        &[TAG_TASK, "status:blocked"],
        json!({ "title": "P2 blocked leaf", "status": "blocked", "priority": 2 }),
    );
    child_of("z-blk-leaf", "c-has-blk-leaf");

    // (c) status:blocked P1 container root with an unresolved external depends_on on the container:
    // the external prereq must win critical_blocker.
    put(
        "c-ext-dep",
        &[TAG_TASK, TAG_TASK_CONTAINER, "status:blocked"],
        json!({ "title": "Blocked container waiting on external", "status": "blocked", "priority": 1 }),
    );
    put(
        "c-ext-dep-l1",
        &[TAG_TASK, "status:in_progress"],
        json!({ "title": "Open leaf", "status": "in_progress", "priority": 2 }),
    );
    child_of("c-ext-dep-l1", "c-ext-dep");
    put(
        "z-ext-prereq",
        &[TAG_TASK, "status:in_progress"],
        json!({ "title": "External prereq", "status": "in_progress", "priority": 3 }),
    );
    dep_on("c-ext-dep", "z-ext-prereq");

    // (d1) internal container with explicit NeedsDecision still surfaces as critical_blocker.
    put(
        "c-needs-dec",
        &[TAG_TASK, TAG_TASK_CONTAINER, "status:needs_decision"],
        json!({ "title": "Container needs decision", "status": "needs_decision", "priority": 2 }),
    );
    put(
        "c-needs-dec-l1",
        &[TAG_TASK, "status:in_progress"],
        json!({ "title": "Open leaf", "status": "in_progress", "priority": 2 }),
    );
    child_of("c-needs-dec-l1", "c-needs-dec");

    // (d2) internal status:blocked container with explicit AttentionReason still surfaces.
    put(
        "c-attn",
        &[TAG_TASK, TAG_TASK_CONTAINER, "status:blocked"],
        json!({ "title": "Container with explicit attention", "status": "blocked", "priority": 2 }),
    );
    put(
        "c-attn-l1",
        &[TAG_TASK, "status:in_progress"],
        json!({ "title": "Open leaf", "status": "in_progress", "priority": 2 }),
    );
    child_of("c-attn-l1", "c-attn");

    // (d3) status:blocked container referenced as an external depends_on of another workstream
    // still surfaces as critical_blocker for the dependent workstream (while not self-blocking).
    put(
        "c-ext-target",
        &[TAG_TASK, TAG_TASK_CONTAINER, "status:blocked"],
        json!({ "title": "External container prereq", "status": "blocked", "priority": 2 }),
    );
    put(
        "c-ext-target-l1",
        &[TAG_TASK, "status:in_progress"],
        json!({ "title": "Target leaf", "status": "in_progress", "priority": 2 }),
    );
    child_of("c-ext-target-l1", "c-ext-target");
    put(
        "c-consumer",
        &[TAG_TASK, TAG_TASK_CONTAINER, "status:in_progress"],
        json!({ "title": "Consumer workstream", "status": "in_progress", "priority": 2 }),
    );
    put(
        "c-consumer-l1",
        &[TAG_TASK, "status:todo"],
        json!({ "title": "Consumer leaf", "status": "todo", "priority": 2 }),
    );
    child_of("c-consumer-l1", "c-consumer");
    dep_on("c-consumer-l1", "c-ext-target");

    // (e) nested status:blocked sub-container with 0 blocked leaves does not self-report as
    // critical_blocker (even without explicit task:container tag, via live child detection).
    put(
        "c-nested-root",
        &[TAG_TASK, TAG_TASK_CONTAINER, "status:blocked"],
        json!({ "title": "Outer blocked container", "status": "blocked", "priority": 1 }),
    );
    put(
        "c-nested-sub",
        &[TAG_TASK, "status:blocked"],
        json!({ "title": "Inner blocked sub-container", "status": "blocked", "priority": 1 }),
    );
    put(
        "c-nested-leaf",
        &[TAG_TASK, "status:in_progress"],
        json!({ "title": "Inner active leaf", "status": "in_progress", "priority": 2 }),
    );
    child_of("c-nested-sub", "c-nested-root");
    child_of("c-nested-leaf", "c-nested-sub");

    // Edge case 4: standalone 0-child status:blocked leaf still surfaces as critical_blocker.
    put(
        "solo-blk-leaf",
        &[TAG_TASK, "status:blocked"],
        json!({ "title": "Standalone blocked leaf", "status": "blocked", "priority": 2 }),
    );

    let all = impromptu_tasks::load_all_tasks(&store).unwrap();
    let graph = TaskEdgeGraph::load(&store).unwrap();
    let mut attentions = BTreeMap::new();
    attentions.insert(
        "c-attn".to_string(),
        TaskAttention {
            reason: AttentionReason::Decision,
            ask: "Confirm container scope".to_string(),
            unblocks_count: 0,
            since_ms: 1_800_000_000_000,
            stall_kind: None,
            stall: None,
            inline_actions: Vec::new(),
        },
    );

    let (ws, _) =
        project_workstreams(&all, &BTreeMap::new(), &graph, &attentions, &BTreeMap::new());
    let find_ws = |id: &str| {
        ws.iter().find(|w| w.id == id).unwrap_or_else(|| panic!("missing workstream {id}: {ws:?}"))
    };

    // (a)
    let w_open = find_ws("c-open-leaves");
    assert!(
        w_open.critical_blocker.is_none(),
        "internal Blocked container with non-blocked leaves must not self-block: {:?}",
        w_open.critical_blocker
    );
    assert!(!w_open.completed, "non-terminal container must not be completed");
    assert!(
        w_open.active_agents.iter().any(|a| a == "agent:pm-open"),
        "container owner must stay in active_agents: {:?}",
        w_open.active_agents
    );

    // Edge case 1
    let w_done = find_ws("c-all-done");
    assert!(
        w_done.critical_blocker.is_none(),
        "Blocked container with all leaves done must not self-block: {:?}",
        w_done.critical_blocker
    );
    assert!(!w_done.completed, "open container root awaiting closeout must stay incomplete");
    assert!(
        w_done.active_agents.iter().any(|a| a == "agent:pm-closeout"),
        "container owner must stay in active_agents: {:?}",
        w_done.active_agents
    );

    // (b)
    let w_blk_leaf = find_ws("c-has-blk-leaf");
    assert_eq!(
        w_blk_leaf.critical_blocker.as_ref().map(|cb| cb.task_id.as_str()),
        Some("z-blk-leaf"),
        "blocked leaf must win over P1 Blocked container root: {:?}",
        w_blk_leaf.critical_blocker
    );

    // (c)
    let w_ext_dep = find_ws("c-ext-dep");
    let cb_ext = w_ext_dep.critical_blocker.as_ref().expect("external prereq must surface");
    assert_eq!(cb_ext.task_id, "z-ext-prereq");
    assert!(cb_ext.external);

    // (d1)
    let w_nd = find_ws("c-needs-dec");
    assert_eq!(
        w_nd.critical_blocker.as_ref().map(|cb| cb.task_id.as_str()),
        Some("c-needs-dec"),
        "internal container with NeedsDecision must still surface: {:?}",
        w_nd.critical_blocker
    );

    // (d2)
    let w_attn = find_ws("c-attn");
    let cb_attn = w_attn.critical_blocker.as_ref().expect("container with attention must surface");
    assert_eq!(cb_attn.task_id, "c-attn");
    assert_eq!(cb_attn.attention_reason, Some(AttentionReason::Decision));

    // (d3)
    let w_ext_target = find_ws("c-ext-target");
    assert!(
        w_ext_target.critical_blocker.is_none(),
        "target container must not self-block inside its own workstream: {:?}",
        w_ext_target.critical_blocker
    );
    let w_consumer = find_ws("c-consumer");
    let cb_consumer = w_consumer
        .critical_blocker
        .as_ref()
        .expect("external container prereq must surface on consumer workstream");
    assert_eq!(cb_consumer.task_id, "c-ext-target");
    assert!(cb_consumer.external);

    // (e)
    let w_nested = find_ws("c-nested-root");
    assert!(
        w_nested.critical_blocker.is_none(),
        "nested Blocked sub-container with 0 blocked leaves must not self-block: {:?}",
        w_nested.critical_blocker
    );

    // Edge case 4
    let w_solo = find_ws("standalone");
    assert_eq!(
        w_solo.critical_blocker.as_ref().map(|cb| cb.task_id.as_str()),
        Some("solo-blk-leaf"),
        "standalone blocked leaf must still surface: {:?}",
        w_solo.critical_blocker
    );
}

#[test]
fn task_update_preserves_mutable_tag_prefixes_locally_and_over_bridge_policy() {
    use impromptu_core::state::{
        BridgeStoreBackend, CommitMeta, GraphSchemaRegistry, NodeKind, NodeSchema,
        POLICY_PROTECTED_WRITES,
    };
    use impromptu_store::{exec_store_bridge_rpc, CoreSchemaProvider};
    use impromptu_tasks::types::strip_managed_caller_tags_for_store;
    use impromptu_tasks::{
        create_task_in_store, update_task_in_store, TasksSchemaProvider, PLUGIN_NAME,
    };

    // 1. CoreSchemaProvider adapts TasksSchemaProvider onto a concrete Store, and
    //    strip_managed_caller_tags_for_store namespaces custom kinds from GraphSchemaRegistry.
    let store = in_memory_store();
    store
        .register_schema_provider(&CoreSchemaProvider(TasksSchemaProvider))
        .expect("register TasksSchemaProvider via CoreSchemaProvider");
    let mut custom_reg = GraphSchemaRegistry::new();
    custom_reg
        .register_node(NodeSchema::new(NodeKind::new("custom_widget").unwrap()))
        .unwrap();
    assert_eq!(
        strip_managed_caller_tags_for_store(Some(&custom_reg), ["custom_widget", "plain"]).unwrap(),
        vec!["plain".to_string(), "topic:custom_widget".to_string()]
    );
    assert_eq!(
        strip_managed_caller_tags_for_store(None, ["custom_widget", "review"]).unwrap(),
        vec!["custom_widget".to_string(), "topic:review".to_string()]
    );

    // 2. Local hooked Store preserves live update_protected_writes mutable_tag_prefixes without
    //    a policy:protected_writes node.
    store
        .update_protected_writes(|pw| pw.mutable_tag_prefixes.push("ext:".into()))
        .unwrap();
    let alice = Caller::human("alice").unwrap();
    let cfg = TasksConfig::default();
    let created = create_task_in_store(
        &store,
        &alice,
        TaskCreateReq {
            id: Some("t-pfx-1".into()),
            title: "Prefix preservation".into(),
            tags: vec!["ext:keep".into(), "dropme".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let upd = update_task_in_store(
        &store,
        &alice,
        &cfg,
        TaskUpdateReq {
            task_id: created.task.id.clone(),
            tags: Some(vec!["fresh".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(upd.node.tags.iter().any(|t| t == "ext:keep"), "{:?}", upd.node.tags);
    assert!(upd.node.tags.iter().any(|t| t == "fresh"), "{:?}", upd.node.tags);
    assert!(!upd.node.tags.iter().any(|t| t == "dropme"), "{:?}", upd.node.tags);

    // 3. Over BridgeStoreBackend (is_remote_rpc() == true), policy:protected_writes is merged
    //    (preserving seeded external prefixes), honors replace_defaults, and fails closed when
    //    malformed.
    let bridge_store = in_memory_store();
    bridge_store
        .register_graph_schemas(impromptu_tasks::register_tasks_graph_schemas)
        .unwrap();
    let plugin_caller = Caller::raw(format!("agent:plugin.{PLUGIN_NAME}"));
    create_task_in_store(
        &bridge_store,
        &plugin_caller,
        TaskCreateReq {
            id: Some("t-pfx-2".into()),
            title: "Bridged prefix".into(),
            tags: vec!["ext:one".into(), "other:two".into(), "old".into()],
            ..Default::default()
        },
    )
    .unwrap();
    bridge_store
        .backend()
        .commit_with_meta(
            "human:alice",
            &[],
            &[CommitOp::PutNode {
                id: Some(POLICY_PROTECTED_WRITES.into()),
                tags: vec!["policy".into()],
                owner: "human:alice".into(),
                body: json!({
                    "replace_defaults": false,
                    "mutable_tag_prefixes": ["ext:", "other:"]
                }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let bs = bridge_store.clone();
    let proxy = BridgeStoreBackend::new(Arc::new(move |m, p| {
        exec_store_bridge_rpc(&bs, PLUGIN_NAME, None, m, p)
    }));
    let b_upd = update_task_in_store(
        &proxy,
        &plugin_caller,
        &cfg,
        TaskUpdateReq {
            task_id: "t-pfx-2".into(),
            tags: Some(vec!["next".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(b_upd.node.tags.iter().any(|t| t == "ext:one"), "{:?}", b_upd.node.tags);
    assert!(b_upd.node.tags.iter().any(|t| t == "other:two"), "{:?}", b_upd.node.tags);
    assert!(b_upd.node.tags.iter().any(|t| t == "next"), "{:?}", b_upd.node.tags);
    assert!(!b_upd.node.tags.iter().any(|t| t == "old"), "{:?}", b_upd.node.tags);

    // replace_defaults: true narrows to only the declared prefixes.
    bridge_store
        .backend()
        .commit_with_meta(
            "human:alice",
            &[],
            &[CommitOp::PutNode {
                id: Some(POLICY_PROTECTED_WRITES.into()),
                tags: vec!["policy".into()],
                owner: "human:alice".into(),
                body: json!({
                    "replace_defaults": true,
                    "mutable_tag_prefixes": ["ext:"]
                }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let b_rep = update_task_in_store(
        &proxy,
        &plugin_caller,
        &cfg,
        TaskUpdateReq {
            task_id: "t-pfx-2".into(),
            tags: Some(vec!["final".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(b_rep.node.tags.iter().any(|t| t == "ext:one"), "{:?}", b_rep.node.tags);
    assert!(!b_rep.node.tags.iter().any(|t| t == "other:two"), "{:?}", b_rep.node.tags);

    // Malformed policy:protected_writes fails closed.
    bridge_store
        .backend()
        .commit_with_meta(
            "human:alice",
            &[],
            &[CommitOp::PutNode {
                id: Some(POLICY_PROTECTED_WRITES.into()),
                tags: vec!["policy".into()],
                owner: "human:alice".into(),
                body: json!({ "unknown_field": 123 }),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let err = update_task_in_store(
        &proxy,
        &plugin_caller,
        &cfg,
        TaskUpdateReq {
            task_id: "t-pfx-2".into(),
            tags: Some(vec!["nope".into()]),
            ..Default::default()
        },
    )
    .expect_err("malformed policy:protected_writes must fail closed");
    assert!(err.contains(POLICY_PROTECTED_WRITES), "{err}");
}
