//! Unit and Store integration tests for `packages/views` (`impromptu_views`):
//! - `ViewsSchemaProvider` registration in strict `GraphSchemaRegistry` with 0 new
//!   `store.commit.before` hooks, typed edges, and anti-self-escalation protection;
//! - CAS-versioned `view_class` / `view_revision` / `view_instance` / `view_record` CRUD,
//!   move/promote/demote with isolated `PerTierLayoutDeltas`, clone vs. fork (`derived_from` +
//!   rebind), LKG pinning & `param_migrations`, staged capability widening, and `view_class_revert`;
//! - atomic `<ui_dir>/widgets/<slug>.view.json` mirror parity (`spec_sha256`, drift detection &
//!   reconcile, symlink/path-traversal refusal);
//! - instance deletion isolation (soft-close undo, restore, force-close; zero mutation to
//!   `view_class`, sibling instances, `shared_reads`, or `view_record`s);
//! - all 3-phase `view_class_delete_plan` + `view_class_delete` `instance_policy` x `data_policy`
//!   combinations (including fail-safe defaults `block_if_active` + `retain`, `detach_snapshot`,
//!   `cascade_remove`, `export_then_purge`, `trash_then_purge` [7d default TTL] + 1-tap restore,
//!   `purge_now` `confirm_slug`, stale `plan_hash`, offline `E_OFFLINE_ONE_WAY`, multi-user pinned
//!   protection, builtin protection, and 0 `shared_reads` mutations);
//! - mid-delete crash simulation (`journal_written`, `store_applied`, `fs_applied`) with idempotent
//!   `recover()` replay and `.trash/` TTL purge;
//! - Ring 3b / `tainted: true` strict read-only clamping, `MAX_VIEW_SOURCES = 8`, bounded query
//!   limits, mandatory KPI/chart/sparkline `unit`/`explain`/`empty_label`, raw hex & pie-chart
//!   rejection, confirmed `one_way` actions, cyclic `link_bindings`, and `view_record <= 5,000` cap;
//! - clean disablement (`Views::with_enabled(false)` leaves zero registered tools).

use impromptu_core::state::{
    Caller, CommitOp, GraphSchemaProvider, Handle, Node, NodeKind, NodePutReq, NodeSchema,
    StoreBackend, TypedNode,
};
use impromptu_core::{matches_event, Context, Plugin};
use impromptu_store::{
    CoreSchemaProvider, GraphSchemaRegistry, MemoryBackend, ProtectedWrites, ProtectedWritesRules,
    Store, StoreHooks, EVENT_STORE_COMMIT_BEFORE,
};
use impromptu_views::*;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use tempfile::TempDir;

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().expect("json object").clone()
}

fn shared_tag(tag: &str) -> SharedSourceRef {
    SharedSourceRef {
        kind: SharedSourceKind::Nodes,
        tags: Some(vec![tag.to_string()]),
        table: None,
        edge_kind: None,
        path: None,
        endpoint: None,
        store_id: None,
        description: None,
    }
}

fn hooked_store(register_views: bool) -> Arc<Store> {
    hooked_store_with_mutable_prefixes(register_views, true)
}

fn hooked_store_with_mutable_prefixes(register_views: bool, mutable_views: bool) -> Arc<Store> {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mut reg = GraphSchemaRegistry::new()
        .with_enforce_registered_schemas(true)
        .with_require_non_empty_edge_kinds(true);
    for kind in ["task", "message", "workbench", "cron_trigger"] {
        reg.register_node(NodeSchema::new(NodeKind::new(kind).unwrap()))
            .unwrap();
    }
    if register_views {
        register_views_graph_schemas(&mut reg).unwrap();
    }
    let mut pw = ProtectedWrites::default();
    if mutable_views {
        pw = pw.with_rules(ProtectedWritesRules {
            mutable_tag_prefixes: vec!["view:".into(), "view_data_orphaned:".into()],
            ..Default::default()
        });
    }
    let pw = pw.with_schema_registry(reg);
    let hooks = StoreHooks::with_default_policy("views-test", Arc::clone(&backend), pw).unwrap();
    Arc::new(Store::from_backend(backend).with_hooks(hooks))
}

fn strict_views_store() -> Arc<Store> {
    hooked_store(true)
}

fn default_pw_views_store() -> Arc<Store> {
    hooked_store_with_mutable_prefixes(true, false)
}

fn count_commit_before_hooks(store: &Store) -> usize {
    store
        .hooks()
        .expect("hooked store")
        .context_snapshot()
        .funcs
        .iter()
        .filter(|f| matches_event(&f.on, EVENT_STORE_COMMIT_BEFORE))
        .count()
}

fn sample_view_spec(title: &str) -> Value {
    json!({
        "v": 1,
        "id": "task_pulse",
        "title": title,
        "layout": "stack",
        "sources": {
            "tasks": {
                "read": {
                    "Nodes": {
                        "tags": ["task"],
                        "limit": 50
                    }
                }
            }
        },
        "params": {
            "status_filter": {
                "type": "string",
                "default": "open"
            }
        },
        "atoms": [
            {
                "kind": "metric_chip",
                "source": "tasks",
                "agg": "count",
                "label": "Open tasks",
                "unit": "tasks",
                "explain": "Count of active task nodes returned by bounded Store query.",
                "empty_label": "No tasks"
            },
            {
                "kind": "table",
                "source": "tasks",
                "row_key": "id",
                "empty_label": "No tasks found",
                "columns": [
                    { "key": "id", "label": "ID", "path": "id" },
                    { "key": "title", "label": "Title", "path": "body.title" }
                ]
            }
        ]
    })
}

fn sample_ownership_with_records(include_md: Option<&str>) -> DataOwnershipSpec {
    let markdown_paths = include_md.map(|p| {
        vec![OwnedPathSpec {
            path: p.to_string(),
            description: Some("View-owned runbook notes".into()),
        }]
    });
    DataOwnershipSpec {
        shared_reads: vec![shared_tag("task"), shared_tag("message")],
        owned_data: Some(OwnedDataSpec {
            store_id: None,
            record_collections: Some(vec![OwnedCollectionSpec {
                name: "entries".into(),
                schema_version: 1,
                max_rows: None,
                fields: BTreeMap::from([
                    (
                        "kind".into(),
                        CollectionFieldSpec {
                            field_type: ParamType::String,
                            required: Some(true),
                            description: None,
                        },
                    ),
                    (
                        "minutes".into(),
                        CollectionFieldSpec {
                            field_type: ParamType::Number,
                            required: Some(true),
                            description: None,
                        },
                    ),
                ]),
                read_lens: None,
                description: Some("Workout Entries".into()),
            }]),
            owned_tables: None,
            markdown_paths,
            annotations_enabled: Some(true),
            saved_filters_enabled: Some(true),
            rollups_enabled: Some(true),
        }),
        ephemeral_keys: Some(vec!["sort_col".into()]),
    }
}

fn base_save_req(slug: &str, title: &str) -> ViewClassSaveReq {
    ViewClassSaveReq {
        store: None,
        slug: slug.into(),
        title: title.into(),
        description: Some("Operational task overview".into()),
        icon: Some("eye".into()),
        origin: Some(ViewOrigin::User),
        plugin: None,
        paradigm: Some(ViewParadigm::ImpViewV1),
        spec: sample_view_spec(title),
        params_schema: Some(BTreeMap::from([(
            "status_filter".into(),
            ViewParamDef {
                param_type: ParamType::String,
                default: Some(json!("open")),
                required: Some(false),
                enum_values: Some(vec![json!("open"), json!("blocked"), json!("done")]),
                min: None,
                max: None,
                url: Some(true),
                label: None,
                description: None,
            },
        )])),
        param_migrations: None,
        capabilities: None,
        data_ownership: Some(sample_ownership_with_records(None)),
        federated_store_badge: None,
        supported_surfaces: None,
        default_size_slot: Some(SizeSlot::Md),
        tainted: None,
        deprecated: None,
        approve_widening: None,
        summary: None,
        expected_version: None,
    }
}

fn basic_instance_req(class_id: &str, workbench_id: &str) -> ViewInstanceCreateReq {
    ViewInstanceCreateReq {
        store: None,
        class_id: class_id.into(),
        clone_from_instance_id: None,
        block_id: None,
        title_override: None,
        upgrade_policy: None,
        pinned_class_version: None,
        surface: Some(ViewSurface::Grid),
        workbench_id: workbench_id.into(),
        workbench_scope: Some(WorkbenchScope::Personal),
        container_id: None,
        page_slug: None,
        page_nav: None,
        order: Some(0),
        grid: None,
        split_ratio: None,
        size_slot: Some(SizeSlot::Md),
        pinned: Some(false),
        tier_deltas: None,
        param_values: None,
        filter_state: None,
        link_bindings: None,
        follows_selection_of: None,
    }
}

fn basic_delete_req(class_id: &str, plan_hash: &str) -> ViewClassDeleteReq {
    ViewClassDeleteReq {
        store: None,
        class_id: class_id.into(),
        plan_hash: plan_hash.into(),
        instance_policy: None,
        data_policy: None,
        confirm_slug: None,
        trash_ttl_ms: None,
        include_other_principals: None,
        offline: None,
        tainted: None,
        expected_version: None,
    }
}

fn seed_shared_nodes(store: &Store, owner: &Caller) -> (u64, u64) {
    let t = store
        .node_put(
            owner,
            NodePutReq {
                id: Some("task-shared-1".into()),
                tags: vec!["task".into()],
                body: json!({ "title": "Critical shared task", "status": "in_progress" }),
                expected_version: None,
            },
        )
        .unwrap();
    let m = store
        .node_put(
            owner,
            NodePutReq {
                id: Some("msg-shared-1".into()),
                tags: vec!["message".into()],
                body: json!({ "body": "Shared channel post" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            owner,
            NodePutReq {
                id: Some("ws-main".into()),
                tags: vec!["workbench".into()],
                body: json!({ "title": "Main Workbench" }),
                expected_version: None,
            },
        )
        .unwrap();
    (t.version, m.version)
}

fn assert_shared_nodes_untouched(store: &Store, task_ver: u64, msg_ver: u64) {
    let t = store
        .node_get("task-shared-1")
        .unwrap()
        .expect("shared task must never be deleted");
    assert_eq!(t.version, task_ver, "shared task must never be mutated");
    assert_eq!(t.body["title"], json!("Critical shared task"));
    assert!(
        !t.tags.iter().any(|tag| tag.starts_with("view")),
        "shared task must never receive view tags: {:?}",
        t.tags
    );

    let m = store
        .node_get("msg-shared-1")
        .unwrap()
        .expect("shared message must never be deleted");
    assert_eq!(m.version, msg_ver, "shared message must never be mutated");
    assert_eq!(m.body["body"], json!("Shared channel post"));
    assert!(
        !m.tags.iter().any(|tag| tag.starts_with("view")),
        "shared message must never receive view tags: {:?}",
        m.tags
    );
}

fn load_instance(store: &Store, id: &str) -> ViewInstanceBody {
    let node: Node = store.node_get(id).unwrap().expect("instance exists");
    ViewInstanceBody::from_node(&node).unwrap()
}

#[test]
fn views_schema_provider_adds_zero_commit_before_hooks_and_blocks_anti_self_escalation() {
    let store = hooked_store(false);
    let before = count_commit_before_hooks(&store);
    assert_eq!(before, 1, "only ProtectedWrites runs on store.commit.before");

    store
        .update_protected_writes(|pw| pw.extend_rules(views_protected_writes_rules()))
        .unwrap();
    store
        .register_schema_provider(&CoreSchemaProvider(ViewsSchemaProvider))
        .unwrap();
    store
        .register_schema_provider(&CoreSchemaProvider(ViewsSchemaProvider))
        .unwrap();
    assert_eq!(count_commit_before_hooks(&store), before);

    let mut reg = GraphSchemaRegistry::new();
    ViewsSchemaProvider.register_graph_schemas(&mut reg).unwrap();
    for &kind in VIEWS_NODE_KINDS {
        assert!(reg.node_schema(kind).is_some(), "missing NodeSchema `{kind}`");
    }
    for &ek in VIEWS_EDGE_KINDS {
        assert!(reg.edge_schema(ek).is_some(), "missing EdgeSchema `{ek}`");
        assert_eq!(validate_views_edge_kind(Some(ek)).unwrap(), ek);
    }
    assert!(validate_views_edge_kind(None).is_err());
    assert!(validate_views_edge_kind(Some("")).is_err());
    assert!(validate_views_edge_kind(Some("legacy_edge")).is_err());

    let eng = ViewsEngine::new(store.clone());
    let human = Caller::new("human:owner");
    let agent = Caller::agent("worker").unwrap();
    let saved = eng
        .class_save(
            &human,
            &ViewsConfig::default(),
            None,
            &base_save_req("ops_kpi", "Ops KPI"),
        )
        .unwrap();
    let bad_edge = store.edge_put_kind(
        &human,
        &saved.record.class.id,
        &Handle::Node(saved.record.class.id.clone()),
        EDGE_KIND_INSTANCE_OF,
    );
    assert!(
        bad_edge.is_err(),
        "view_class --instance_of--> view_class must be rejected"
    );

    // Non-human callers cannot escalate ring/trust/granted_manifest or clear tainted.
    let mut escalated = saved.record.class.clone();
    escalated.ring = ViewTrustRing::Ring1a;
    escalated.trust = ViewBrowserTrust::FirstParty;
    let esc_op = CommitOp::PutNode {
        id: Some(escalated.id.clone()),
        tags: vec![NODE_KIND_VIEW_CLASS.into(), "status:active".into()],
        owner: agent.principal.clone(),
        body: serde_json::to_value(&escalated).unwrap(),
    };
    let err = commit_views_checked(store.as_ref(), &agent, &[], vec![esc_op]).unwrap_err();
    assert!(err.to_string().contains("permission denied"), "{err}");

    let mut t_req = base_save_req("tainted_card", "Tainted Card");
    t_req.tainted = Some(true);
    t_req.data_ownership = Some(DataOwnershipSpec {
        shared_reads: vec![shared_tag("task")],
        owned_data: None,
        ephemeral_keys: None,
    });
    let t_saved = eng
        .class_save(&human, &ViewsConfig::default(), None, &t_req)
        .unwrap();
    assert!(t_saved.record.class.tainted);

    t_req.tainted = Some(false);
    t_req.expected_version = Some(t_saved.record.node_version);
    let clear_err = eng
        .class_save(&agent, &ViewsConfig::default(), None, &t_req)
        .unwrap_err();
    assert!(matches!(clear_err, ViewsError::Forbidden(_)), "{clear_err:?}");

    let bad_chat = CommitOp::AddTags {
        id: saved.record.class.id,
        tags: vec!["message".into()],
        actor: human.principal.clone(),
    };
    assert!(commit_views_checked(store.as_ref(), &human, &[], vec![bad_chat]).is_err());
}

#[test]
fn class_and_instance_crud_cas_mirror_move_tier_deltas_fork_evolution_and_revert() {
    let store = strict_views_store();
    let human = Caller::new("human:alice");
    let agent = Caller::agent("builder").unwrap();
    seed_shared_nodes(&store, &human);
    let tmp = TempDir::new().unwrap();
    let ui_dir = tmp.path().join("ui");
    let cfg = ViewsConfig::default();
    let eng = ViewsEngine::new(store.clone());

    // 1. Save v1 + verify atomic `<ui_dir>/widgets/<slug>.view.json` mirror synced by spec_sha256.
    let v1 = eng
        .class_save(
            &human,
            &cfg,
            Some(&ui_dir),
            &base_save_req("task_pulse", "Task Pulse v1"),
        )
        .unwrap();
    assert!(v1.created);
    assert_eq!(v1.record.class.id, "vc_task_pulse");
    assert_eq!(v1.record.class.class_version, 1);
    assert_eq!(v1.record.class.lkg_version, 1);
    assert_eq!(v1.record.class.ring, ViewTrustRing::Ring3a);
    assert_eq!(v1.record.class.trust, ViewBrowserTrust::Sandboxed);
    assert_eq!(
        v1.record.class.disk_mirror_path.as_deref(),
        Some("widgets/task_pulse.view.json")
    );
    let mirror_file = ui_dir.join("widgets/task_pulse.view.json");
    assert!(mirror_file.is_file());
    let mirror_json: Value =
        serde_json::from_str(&std::fs::read_to_string(&mirror_file).unwrap()).unwrap();
    assert_eq!(
        canonical_spec_sha256(&mirror_json),
        v1.record.class.spec_sha256
    );

    // Detect external mirror drift (read-only `class_get` never mutates disk) and reconcile back
    // to the canonical Store spec via `two_way` `recover(reconcile_mirrors: true)`.
    std::fs::write(&mirror_file, "{\"drifted\":true}\n").unwrap();
    let drifted = eng
        .class_get(
            &cfg,
            Some(&ui_dir),
            &ViewClassGetReq {
                store: None,
                class_id: "vc_task_pulse".into(),
                version: None,
                include_revisions: Some(true),
            },
        )
        .unwrap();
    assert_eq!(drifted.mirror_state, MirrorSyncState::DriftedOnDisk);
    assert_eq!(drifted.revisions.len(), 1);
    assert_eq!(
        std::fs::read_to_string(&mirror_file).unwrap(),
        "{\"drifted\":true}\n",
        "DoorClass::Read view_class_get must not write to disk"
    );

    let rec_resp = eng
        .recover(
            &human,
            &cfg,
            Some(&ui_dir),
            &ViewRecoverReq {
                store: None,
                now_ms: None,
                reconcile_mirrors: Some(true),
            },
        )
        .unwrap();
    assert_eq!(rec_resp.reconciled_mirror_slugs, vec!["task_pulse".to_string()]);

    let reconciled = eng
        .class_get(
            &cfg,
            Some(&ui_dir),
            &ViewClassGetReq {
                store: None,
                class_id: "task_pulse".into(),
                version: None,
                include_revisions: Some(false),
            },
        )
        .unwrap();
    assert_eq!(reconciled.mirror_state, MirrorSyncState::InSync);

    // Stale CAS expected_version fails closed.
    let mut stale_req = base_save_req("task_pulse", "Stale");
    stale_req.expected_version = Some(999);
    assert!(matches!(
        eng.class_save(&human, &cfg, Some(&ui_dir), &stale_req),
        Err(ViewsError::Conflict(_))
    ));

    // 2. Instantiate two isolated instances (follow_latest + clone).
    let mut ic1 = basic_instance_req("vc_task_pulse", "ws-main");
    ic1.block_id = Some("blk_1".into());
    ic1.container_id = Some("dash-ops".into());
    ic1.grid = Some(GridPlacement {
        col: Some(1),
        row: Some(1),
        col_span: 6,
        row_span: 2,
    });
    ic1.tier_deltas = Some(PerTierLayoutDeltas {
        wide: Some(LayoutDelta {
            order: Some(0),
            grid: Some(GridPlacement {
                col: Some(1),
                row: Some(1),
                col_span: 6,
                row_span: 2,
            }),
            split_ratio: Some(0.5),
            ..Default::default()
        }),
        ..Default::default()
    });
    ic1.param_values = Some(obj(json!({ "status_filter": "blocked" })));
    ic1.filter_state = Some(obj(json!({ "search": "p1" })));
    let inst1 = eng.instance_create(&human, &ic1).unwrap();
    assert!(inst1.instance.id.starts_with("vi_"));
    assert_eq!(inst1.instance.param_values["status_filter"], json!("blocked"));

    let mut ic2 = basic_instance_req("vc_task_pulse", "ws-main");
    ic2.clone_from_instance_id = Some(inst1.instance.id.clone());
    ic2.title_override = Some("Cloned Pulse".into());
    ic2.surface = Some(ViewSurface::Split);
    ic2.order = Some(1);
    ic2.split_ratio = Some(0.4);
    ic2.follows_selection_of = Some(inst1.instance.id.clone());
    let inst2 = eng.instance_create(&human, &ic2).unwrap();
    assert_eq!(inst2.instance.param_values, inst1.instance.param_values);
    assert_eq!(inst2.instance.filter_state, inst1.instance.filter_state);

    // 3. Move with mobile PerTierLayoutDeltas preserves desktop (`wide`) geometry untouched,
    //    then promote to page (`v_task_pulse`) and demote back preserving ID, params & filters.
    let moved_mobile = eng
        .instance_move(
            &human,
            &ViewInstanceMoveReq {
                store: None,
                instance_id: inst1.instance.id.clone(),
                surface: None,
                workbench_id: None,
                workbench_scope: None,
                container_id: None,
                clear_container_id: None,
                page_slug: None,
                page_nav: None,
                order: None,
                grid: None,
                clear_grid: None,
                split_ratio: None,
                size_slot: None,
                pinned: None,
                tier_deltas: Some(PerTierLayoutDeltas {
                    mobile: Some(LayoutDelta {
                        order: Some(2),
                        collapsed: Some(BTreeMap::from([("root".into(), vec![true, false])])),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                clear_tier: None,
                expected_version: Some(inst1.node_version),
            },
        )
        .unwrap();
    assert_eq!(
        moved_mobile
            .record
            .instance
            .placement
            .grid
            .as_ref()
            .unwrap()
            .col_span,
        6
    );
    assert_eq!(
        moved_mobile
            .record
            .instance
            .placement
            .tier_deltas
            .as_ref()
            .and_then(|d| d.wide.as_ref())
            .and_then(|w| w.grid.as_ref())
            .map(|g| g.col_span),
        Some(6)
    );
    assert_eq!(
        moved_mobile
            .record
            .instance
            .placement
            .tier_deltas
            .as_ref()
            .and_then(|d| d.mobile.as_ref())
            .and_then(|m| m.order),
        Some(2)
    );

    let promoted = eng
        .instance_move(
            &human,
            &ViewInstanceMoveReq {
                store: None,
                instance_id: inst1.instance.id.clone(),
                surface: Some(ViewSurface::Page),
                workbench_id: None,
                workbench_scope: None,
                container_id: None,
                clear_container_id: None,
                page_slug: Some("v_task_pulse".into()),
                page_nav: None,
                order: None,
                grid: None,
                clear_grid: None,
                split_ratio: None,
                size_slot: None,
                pinned: None,
                tier_deltas: None,
                clear_tier: None,
                expected_version: Some(moved_mobile.record.node_version),
            },
        )
        .unwrap();
    assert_eq!(
        promoted.registered_page_slug.as_deref(),
        Some("v_task_pulse")
    );
    assert_eq!(
        promoted.record.instance.placement.page_nav,
        Some(PageNavMode::None)
    );

    let demoted = eng
        .instance_move(
            &human,
            &ViewInstanceMoveReq {
                store: None,
                instance_id: inst1.instance.id.clone(),
                surface: Some(ViewSurface::Split),
                workbench_id: None,
                workbench_scope: None,
                container_id: None,
                clear_container_id: None,
                page_slug: None,
                page_nav: None,
                order: None,
                grid: None,
                clear_grid: Some(true),
                split_ratio: Some(0.35),
                size_slot: None,
                pinned: None,
                tier_deltas: None,
                clear_tier: None,
                expected_version: Some(promoted.record.node_version),
            },
        )
        .unwrap();
    assert_eq!(
        demoted.deregistered_page_slug.as_deref(),
        Some("v_task_pulse")
    );
    assert_eq!(demoted.record.instance.id, inst1.instance.id);
    assert_eq!(
        demoted.record.instance.param_values["status_filter"],
        json!("blocked")
    );
    assert_eq!(demoted.record.instance.filter_state["search"], json!("p1"));

    // 4. Breaking param update (narrowed enum removing "blocked") LKG-pins `inst1` at v1.
    eng.instance_update(
        &human,
        &ViewInstanceUpdateReq {
            store: None,
            instance_id: inst2.instance.id.clone(),
            title_override: None,
            clear_title_override: None,
            upgrade_policy: None,
            pinned_class_version: None,
            param_values: Some(obj(json!({ "status_filter": "open" }))),
            filter_state: None,
            link_bindings: None,
            follows_selection_of: None,
            clear_follows_selection: None,
            apply_migrations: None,
            rebind_class_id: None,
            expected_version: Some(inst2.node_version),
        },
    )
    .unwrap();

    let mut v2_req = base_save_req("task_pulse", "Task Pulse v2");
    v2_req.expected_version = Some(v1.record.node_version);
    v2_req.params_schema = Some(BTreeMap::from([(
        "status_filter".into(),
        ViewParamDef {
            param_type: ParamType::String,
            default: Some(json!("open")),
            required: Some(true),
            enum_values: Some(vec![json!("open"), json!("done")]),
            min: None,
            max: None,
            url: Some(true),
            label: None,
            description: None,
        },
    )]));
    let v2 = eng
        .class_save(&human, &cfg, Some(&ui_dir), &v2_req)
        .unwrap();
    assert_eq!(v2.record.class.class_version, 2);
    assert_eq!(v2.record.class.lkg_version, 2);
    assert_eq!(v2.record.class.prev_version, Some(1));
    assert_eq!(v2.lkg_pinned_instance_ids, vec![inst1.instance.id.clone()]);

    let i1_after = load_instance(&store, &inst1.instance.id);
    assert_eq!(i1_after.upgrade_policy, UpgradePolicy::PinVersion);
    assert_eq!(i1_after.pinned_class_version, Some(1));

    // 5. Capability-widening edit by agent is held in `staged_version`.
    let mut v3_widen = v2_req.clone();
    v3_widen.title = "Task Pulse v3 Widened".into();
    v3_widen.expected_version = Some(v2.record.node_version);
    v3_widen.capabilities = Some(ViewCapabilityManifest {
        capabilities: vec![
            "ui.read".into(),
            "state.read:task".into(),
            "state.write:view_record".into(),
        ],
        ..Default::default()
    });
    v3_widen.approve_widening = Some(true);
    assert!(matches!(
        eng.class_save(&agent, &cfg, Some(&ui_dir), &v3_widen),
        Err(ViewsError::Forbidden(_))
    ));

    v3_widen.approve_widening = None;
    let v3_staged = eng
        .class_save(&agent, &cfg, Some(&ui_dir), &v3_widen)
        .unwrap();
    assert!(v3_staged.staged_for_approval);
    assert_eq!(v3_staged.record.class.class_version, 3);
    assert_eq!(v3_staged.record.class.lkg_version, 2);
    assert_eq!(v3_staged.record.class.staged_version, Some(3));
    assert!(v3_staged
        .widened_capabilities
        .contains(&"state.write:view_record".to_string()));

    // 6. Fork class with `derived_from` edge and atomic instance rebind (`inst2`).
    let forked = eng
        .class_fork(
            &human,
            &cfg,
            Some(&ui_dir),
            &ViewClassForkReq {
                store: None,
                source_class_id: "vc_task_pulse".into(),
                source_version: None,
                new_slug: "task_pulse_exp".into(),
                title: Some("Task Pulse Experiment".into()),
                description: None,
                rebind_instance_id: Some(inst2.instance.id.clone()),
                rebind_expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(forked.record.class.id, "vc_task_pulse_exp");
    assert_eq!(forked.record.class.class_version, 1);
    assert_eq!(
        forked.rebound_instance.as_ref().unwrap().instance.class_id,
        "vc_task_pulse_exp"
    );
    assert!(ui_dir.join("widgets/task_pulse_exp.view.json").is_file());
    let derived_edges = store
        .edge_list_kind(
            Some("vc_task_pulse_exp"),
            Some("node:vc_task_pulse"),
            Some(EDGE_KIND_DERIVED_FROM),
        )
        .unwrap();
    assert_eq!(derived_edges.len(), 1);

    // Forking a class with owned markdown demotes those paths to `shared_reads` so purging the
    // fork never deletes the source class's Markdown file.
    std::fs::create_dir_all(ui_dir.join("notes")).unwrap();
    std::fs::write(ui_dir.join("notes/parent_owned.md"), "# parent\n").unwrap();
    let mut md_parent = base_save_req("md_parent", "MD Parent");
    md_parent
        .data_ownership
        .as_mut()
        .unwrap()
        .owned_data
        .as_mut()
        .unwrap()
        .markdown_paths = Some(vec![OwnedPathSpec {
        path: "notes/parent_owned.md".into(),
        description: None,
    }]);
    eng.class_save(&human, &cfg, Some(&ui_dir), &md_parent).unwrap();
    let md_fork = eng
        .class_fork(
            &human,
            &cfg,
            Some(&ui_dir),
            &ViewClassForkReq {
                store: None,
                source_class_id: "vc_md_parent".into(),
                source_version: None,
                new_slug: "md_fork".into(),
                title: None,
                description: None,
                rebind_instance_id: None,
                rebind_expected_version: None,
            },
        )
        .unwrap();
    assert!(md_fork
        .record
        .class
        .data_ownership
        .owned_data
        .as_ref()
        .and_then(|od| od.markdown_paths.as_ref())
        .is_none());
    let fork_plan = eng
        .class_delete_plan(
            &cfg,
            Some(&ui_dir),
            &ViewClassDeletePlanReq {
                store: None,
                class_id: "vc_md_fork".into(),
                instance_policy: None,
                data_policy: Some(DataDeletionPolicy::PurgeNow),
                trash_ttl_ms: None,
            },
        )
        .unwrap();
    assert!(fork_plan.owned_data_summary.markdown_paths.is_empty());
    let mut fork_del = basic_delete_req("vc_md_fork", &fork_plan.plan_hash);
    fork_del.data_policy = Some(DataDeletionPolicy::PurgeNow);
    fork_del.confirm_slug = Some("md_fork".into());
    eng.class_delete(&human, &cfg, Some(&ui_dir), &fork_del).unwrap();
    assert!(ui_dir.join("notes/parent_owned.md").is_file());

    // 7. Revert `vc_task_pulse` back to v1 and verify `.view.json` mirror re-syncs to v1 hash.
    let reverted = eng
        .class_revert(
            &human,
            &cfg,
            Some(&ui_dir),
            &ViewClassRevertReq {
                store: None,
                class_id: "vc_task_pulse".into(),
                target_version: Some(1),
                summary: Some("Rollback enum narrowing".into()),
                expected_version: Some(v3_staged.record.node_version),
            },
        )
        .unwrap();
    assert_eq!(reverted.reverted_to_version, 1);
    assert_eq!(reverted.record.class.class_version, 4);
    assert_eq!(reverted.record.class.lkg_version, 4);
    assert_eq!(reverted.record.class.staged_version, None);
    assert_eq!(reverted.record.class.spec_sha256, v1.record.class.spec_sha256);
    let mirror_after: Value =
        serde_json::from_str(&std::fs::read_to_string(&mirror_file).unwrap()).unwrap();
    assert_eq!(
        canonical_spec_sha256(&mirror_after),
        v1.record.class.spec_sha256
    );
}

#[test]
fn instance_delete_soft_close_restore_and_force_close_never_mutate_class_siblings_or_data() {
    let store = strict_views_store();
    let human = Caller::new("human:owner");
    let (task_v, msg_v) = seed_shared_nodes(&store, &human);
    let cfg = ViewsConfig::default();
    let eng = ViewsEngine::new(store.clone());

    let cls = eng
        .class_save(
            &human,
            &cfg,
            None,
            &base_save_req("workout_log", "Workout Log"),
        )
        .unwrap();
    let cls_ver = cls.record.node_version;

    let rec = eng
        .record_save(
            &human,
            &ViewRecordSaveReq {
                store: None,
                class_id: "vc_workout_log".into(),
                collection: "entries".into(),
                record_id: None,
                data: obj(json!({ "kind": "run", "minutes": 45 })),
                expected_version: None,
            },
        )
        .unwrap();
    let rec_ver = rec.item.node_version;

    let mut req_a = basic_instance_req("vc_workout_log", "ws-main");
    req_a.title_override = Some("Tile A".into());
    req_a.surface = Some(ViewSurface::Page);
    req_a.page_slug = Some("v_workouts".into());
    req_a.param_values = Some(obj(json!({ "status_filter": "open" })));
    req_a.filter_state = Some(obj(json!({ "range": "7d" })));
    let inst_a = eng.instance_create(&human, &req_a).unwrap();

    let mut req_b = basic_instance_req("vc_workout_log", "ws-main");
    req_b.title_override = Some("Tile B".into());
    req_b.container_id = Some("dash-1".into());
    req_b.order = Some(1);
    req_b.grid = Some(GridPlacement {
        col: None,
        row: None,
        col_span: 4,
        row_span: 2,
    });
    req_b.pinned = Some(true);
    req_b.param_values = Some(obj(json!({ "status_filter": "done" })));
    let inst_b = eng.instance_create(&human, &req_b).unwrap();
    let sib_ver = inst_b.node_version;

    let soft = eng
        .instance_delete(
            &human,
            &cfg,
            &ViewInstanceDeleteReq {
                store: None,
                instance_id: inst_a.instance.id.clone(),
                undoable_ttl_ms: None,
                force_close: None,
                restore: None,
                expected_version: Some(inst_a.node_version),
            },
        )
        .unwrap();
    assert_eq!(
        soft.record.instance.lifecycle,
        ViewInstanceLifecycle::SoftClosed
    );
    assert!(soft.record.instance.soft_close_expires_ms.is_some());

    let restored = eng
        .instance_delete(
            &human,
            &cfg,
            &ViewInstanceDeleteReq {
                store: None,
                instance_id: inst_a.instance.id.clone(),
                undoable_ttl_ms: None,
                force_close: None,
                restore: Some(true),
                expected_version: Some(soft.record.node_version),
            },
        )
        .unwrap();
    assert_eq!(
        restored.record.instance.lifecycle,
        ViewInstanceLifecycle::Active
    );
    assert_eq!(restored.record.instance.filter_state["range"], json!("7d"));
    assert_eq!(
        restored.record.instance.placement.page_slug.as_deref(),
        Some("v_workouts")
    );

    let closed = eng
        .instance_delete(
            &human,
            &cfg,
            &ViewInstanceDeleteReq {
                store: None,
                instance_id: inst_a.instance.id.clone(),
                undoable_ttl_ms: None,
                force_close: Some(true),
                restore: None,
                expected_version: Some(restored.record.node_version),
            },
        )
        .unwrap();
    assert_eq!(
        closed.record.instance.lifecycle,
        ViewInstanceLifecycle::Closed
    );
    assert_eq!(closed.deregistered_page_slug.as_deref(), Some("v_workouts"));
    assert!(store
        .edge_list_kind(Some(&inst_a.instance.id), None, Some(EDGE_KIND_PLACED_IN))
        .unwrap()
        .is_empty());

    assert_eq!(
        store.node_get("vc_workout_log").unwrap().unwrap().version,
        cls_ver
    );
    assert_eq!(
        store.node_get(&inst_b.instance.id).unwrap().unwrap().version,
        sib_ver
    );
    assert_eq!(
        store.node_get(&rec.item.record.id).unwrap().unwrap().version,
        rec_ver
    );
    assert_shared_nodes_untouched(&store, task_v, msg_v);
}

#[test]
fn class_delete_matrix_all_instance_and_data_policies_protect_shared_reads_and_restore_trash() {
    let instance_policies = [
        InstanceDeletionPolicy::BlockIfActive,
        InstanceDeletionPolicy::DetachSnapshot,
        InstanceDeletionPolicy::CascadeRemove,
    ];
    let data_policies = [
        DataDeletionPolicy::Retain,
        DataDeletionPolicy::ExportThenPurge,
        DataDeletionPolicy::TrashThenPurge,
        DataDeletionPolicy::PurgeNow,
    ];

    for inst_pol in instance_policies {
        for data_pol in data_policies {
            let store = strict_views_store();
            let owner = Caller::new("human:owner");
            let (task_v, msg_v) = seed_shared_nodes(&store, &owner);
            let tmp = TempDir::new().unwrap();
            let ui_dir = tmp.path().join("ui");
            std::fs::create_dir_all(ui_dir.join("notes")).unwrap();
            std::fs::write(ui_dir.join("notes/owned.md"), "# Owned view notes\n").unwrap();
            std::fs::write(ui_dir.join("notes/shared.md"), "# Shared doc untouched\n").unwrap();

            let cfg = ViewsConfig::default();
            let eng = ViewsEngine::new(store.clone());

            let mut sreq = base_save_req("matrix_view", "Matrix View");
            sreq.data_ownership = Some(sample_ownership_with_records(Some("notes/owned.md")));
            let saved = eng.class_save(&owner, &cfg, Some(&ui_dir), &sreq).unwrap();
            assert!(ui_dir.join("widgets/matrix_view.view.json").is_file());

            let rec = eng
                .record_save(
                    &owner,
                    &ViewRecordSaveReq {
                        store: None,
                        class_id: "vc_matrix_view".into(),
                        collection: "entries".into(),
                        record_id: None,
                        data: obj(json!({ "kind": "swim", "minutes": 30 })),
                        expected_version: None,
                    },
                )
                .unwrap();
            let rec_id = rec.item.record.id.clone();

            store
                .node_put(
                    &owner,
                    NodePutReq {
                        id: Some("trig-1".into()),
                        tags: vec!["cron_trigger".into()],
                        body: json!({ "interval_ms": 60000 }),
                        expected_version: None,
                    },
                )
                .unwrap();
            store
                .edge_put_kind(
                    &owner,
                    "vc_matrix_view",
                    &Handle::Node("trig-1".into()),
                    EDGE_KIND_OWNS_TRIGGER,
                )
                .unwrap();

            let mut ireq = basic_instance_req("vc_matrix_view", "ws-main");
            ireq.surface = Some(ViewSurface::Page);
            ireq.page_slug = Some("v_matrix".into());
            ireq.pinned = Some(true);
            ireq.param_values = Some(obj(json!({ "status_filter": "open" })));
            let inst = eng.instance_create(&owner, &ireq).unwrap();

            let plan = eng
                .class_delete_plan(
                    &cfg,
                    Some(&ui_dir),
                    &ViewClassDeletePlanReq {
                        store: None,
                        class_id: "vc_matrix_view".into(),
                        instance_policy: Some(inst_pol),
                        data_policy: Some(data_pol),
                        trash_ttl_ms: None,
                    },
                )
                .unwrap();
            assert_eq!(plan.live_instances.len(), 1);
            assert_eq!(plan.owned_data_summary.view_records, 1);
            assert_eq!(plan.owned_triggers, vec!["trig-1".to_string()]);
            assert_eq!(plan.shared_reads_untouched.len(), 2);
            assert!(plan
                .registered_surfaces
                .iter()
                .any(|s| s.contains("v_matrix")));
            assert_eq!(plan.confirm.title, "Delete view 'Matrix View'");
            assert_eq!(
                plan.confirm.confirm_label,
                if data_pol == DataDeletionPolicy::PurgeNow {
                    "Purge permanently"
                } else {
                    "Delete view"
                }
            );
            assert_eq!(
                plan.confirm.require_match.as_deref(),
                (data_pol == DataDeletionPolicy::PurgeNow).then_some("matrix_view")
            );

            let mut del_req = basic_delete_req("vc_matrix_view", &plan.plan_hash);
            del_req.instance_policy = Some(inst_pol);
            del_req.data_policy = Some(data_pol);
            del_req.confirm_slug =
                (data_pol == DataDeletionPolicy::PurgeNow).then(|| "matrix_view".into());
            del_req.expected_version = Some(saved.record.node_version);

            if inst_pol == InstanceDeletionPolicy::BlockIfActive {
                let err = eng
                    .class_delete(&owner, &cfg, Some(&ui_dir), &del_req)
                    .unwrap_err();
                assert!(
                    err.to_string().contains(ERR_VIEW_CLASS_IN_USE),
                    "expected E_VIEW_CLASS_IN_USE for {data_pol:?}, got {err}"
                );
                eng.instance_delete(
                    &owner,
                    &cfg,
                    &ViewInstanceDeleteReq {
                        store: None,
                        instance_id: inst.instance.id.clone(),
                        undoable_ttl_ms: None,
                        force_close: Some(true),
                        restore: None,
                        expected_version: Some(inst.node_version),
                    },
                )
                .unwrap();
                let stale_err = eng
                    .class_delete(&owner, &cfg, Some(&ui_dir), &del_req)
                    .unwrap_err();
                assert!(stale_err.to_string().contains(ERR_PLAN_STALE), "{stale_err}");

                let fresh_plan = eng
                    .class_delete_plan(
                        &cfg,
                        Some(&ui_dir),
                        &ViewClassDeletePlanReq {
                            store: None,
                            class_id: "vc_matrix_view".into(),
                            instance_policy: None,
                            data_policy: Some(data_pol),
                            trash_ttl_ms: None,
                        },
                    )
                    .unwrap();
                let mut retry = del_req.clone();
                retry.plan_hash = fresh_plan.plan_hash;
                retry.instance_policy = None;
                if data_pol == DataDeletionPolicy::Retain {
                    retry.data_policy = None;
                }
                let resp = eng
                    .class_delete(&owner, &cfg, Some(&ui_dir), &retry)
                    .unwrap();
                assert_eq!(resp.instance_policy, InstanceDeletionPolicy::BlockIfActive);
                assert_eq!(resp.data_policy, data_pol);
                assert_eq!(resp.journal_phase, DeletionJournalPhase::Completed);
            } else {
                let resp = eng
                    .class_delete(&owner, &cfg, Some(&ui_dir), &del_req)
                    .unwrap();
                assert_eq!(resp.journal_phase, DeletionJournalPhase::Completed);
                if data_pol == DataDeletionPolicy::PurgeNow {
                    assert_eq!(resp.reaped_trigger_ids, vec!["trig-1".to_string()]);
                } else {
                    assert!(resp.reaped_trigger_ids.is_empty());
                }

                let inst_after = load_instance(&store, &inst.instance.id);
                match inst_pol {
                    InstanceDeletionPolicy::DetachSnapshot => {
                        assert_eq!(inst_after.lifecycle, ViewInstanceLifecycle::Active);
                        let snap = inst_after
                            .detached_snapshot
                            .expect("detached_snapshot must be populated");
                        assert_eq!(snap.source_class_id, "vc_matrix_view");
                        assert_eq!(snap.badge, "View deleted: read-only snapshot");
                        assert!(store
                            .edge_list_kind(
                                Some(&inst.instance.id),
                                None,
                                Some(EDGE_KIND_INSTANCE_OF)
                            )
                            .unwrap()
                            .is_empty());
                    }
                    InstanceDeletionPolicy::CascadeRemove => {
                        assert_eq!(inst_after.lifecycle, ViewInstanceLifecycle::Closed);
                        assert!(inst_after.placement.page_slug.is_none());
                    }
                    InstanceDeletionPolicy::BlockIfActive => unreachable!(),
                }
            }

            assert_shared_nodes_untouched(&store, task_v, msg_v);
            assert!(ui_dir.join("notes/shared.md").is_file());
            assert!(!ui_dir.join("widgets/matrix_view.view.json").exists());

            match data_pol {
                DataDeletionPolicy::Retain => {
                    let rnode = store.node_get(&rec_id).unwrap().expect("retained record");
                    assert!(rnode
                        .tags
                        .contains(&"view_data_orphaned:vc_matrix_view".to_string()));
                    assert!(ui_dir.join("notes/owned.md").is_file());
                }
                DataDeletionPolicy::ExportThenPurge | DataDeletionPolicy::TrashThenPurge => {
                    let rnode = store.node_get(&rec_id).unwrap().expect("trashed record");
                    assert!(rnode.tags.contains(&"status:trashed".to_string()));
                    let rbody: ViewRecordBody = serde_json::from_value(rnode.body).unwrap();
                    assert!(
                        rbody.trash_expires_ms.unwrap() - rbody.updated_at_ms
                            >= DEFAULT_TRASH_TTL_MS - 5_000,
                        "OD-7(A): default trash TTL must be 7 days"
                    );
                    assert!(!ui_dir.join("notes/owned.md").exists());
                    if data_pol == DataDeletionPolicy::ExportThenPurge {
                        assert!(ui_dir.join("exports").is_dir());
                    }

                    // Stale CAS `class_restore` fails closed without touching `.trash/` or disk.
                    assert!(matches!(
                        eng.class_restore(
                            &owner,
                            &cfg,
                            Some(&ui_dir),
                            &ViewClassRestoreReq {
                                store: None,
                                class_id: "vc_matrix_view".into(),
                                expected_version: Some(999),
                            },
                        ),
                        Err(ViewsError::Conflict(_))
                    ));
                    assert!(!ui_dir.join("widgets/matrix_view.view.json").exists());
                    assert!(!ui_dir.join("notes/owned.md").exists());

                    let restored = eng
                        .class_restore(
                            &owner,
                            &cfg,
                            Some(&ui_dir),
                            &ViewClassRestoreReq {
                                store: None,
                                class_id: "vc_matrix_view".into(),
                                expected_version: None,
                            },
                        )
                        .unwrap();
                    assert_eq!(restored.record.class.lifecycle, ViewClassLifecycle::Active);
                    assert_eq!(restored.restored_owned_node_ids, vec![rec_id.clone()]);
                    assert!(ui_dir.join("widgets/matrix_view.view.json").is_file());
                    assert!(ui_dir.join("notes/owned.md").is_file());
                }
                DataDeletionPolicy::PurgeNow => {
                    assert!(store.node_get(&rec_id).unwrap().is_none());
                    let cnode = store.node_get("vc_matrix_view").unwrap().unwrap();
                    assert!(cnode.tags.contains(&"status:deleted".to_string()));
                    assert!(eng
                        .class_list(&ViewClassListReq::default())
                        .unwrap()
                        .classes
                        .is_empty());
                    assert!(!ui_dir.join("notes/owned.md").exists());
                }
            }
        }
    }
}

#[test]
fn class_delete_safety_gates_builtin_offline_agent_confirm_slug_and_multiuser_pinned() {
    let store = strict_views_store();
    let owner = Caller::new("human:owner");
    let bob = Caller::new("human:bob");
    let agent = Caller::agent("worker").unwrap();
    seed_shared_nodes(&store, &owner);
    let cfg = ViewsConfig::default();
    let eng = ViewsEngine::new(store.clone());

    // Fail-closed G1 / OD-5(A): user/owner/agent/repo callers cannot author `origin = builtin|plugin`
    // or `paradigm = imp.module@1` via `class_save`; compiled pages come strictly from verified manifests.
    let mut builtin_req = base_save_req("core_overview", "Core Overview");
    builtin_req.origin = Some(ViewOrigin::Builtin);
    builtin_req.plugin = Some("views".into());
    let save_b_err = eng.class_save(&owner, &cfg, None, &builtin_req).unwrap_err();
    assert!(save_b_err.to_string().contains(ERR_VIEW_CLASS_BUILTIN), "{save_b_err}");
    let mut plugin_req = base_save_req("ext_overview", "Ext Overview");
    plugin_req.origin = Some(ViewOrigin::Plugin);
    plugin_req.plugin = Some("views".into());
    let save_p_err = eng.class_save(&owner, &cfg, None, &plugin_req).unwrap_err();
    assert!(save_p_err.to_string().contains(ERR_VIEW_CLASS_BUILTIN), "{save_p_err}");
    for (caller_ref, orig, tainted, want_code) in [
        (&owner, ViewOrigin::User, false, ERR_CAPABILITY_DENIED),
        (&agent, ViewOrigin::User, false, ERR_CAPABILITY_DENIED),
        (&owner, ViewOrigin::User, true, ERR_TAINT_BLOCKED),
        (&owner, ViewOrigin::WorkspaceRepo, false, ERR_TAINT_BLOCKED),
    ] {
        let mut mod_req = base_save_req("mod_attempt", "Module Attempt");
        mod_req.origin = Some(orig);
        mod_req.tainted = Some(tainted);
        mod_req.paradigm = Some(ViewParadigm::ImpModuleV1);
        let err = eng.class_save(caller_ref, &cfg, None, &mod_req).unwrap_err();
        assert!(err.to_string().contains(want_code), "expected {want_code}, got: {err}");
    }

    // Projected built-in/plugin page classes return `E_VIEW_CLASS_BUILTIN` on delete_plan & delete,
    // cover all 7 nav views (`chat`, `tasks`, `flywheel`, `agents`, `views`, `quota`, `settings`),
    // omit disabled plugins dynamically, and enforce Ring 2 `Capability::Widgets` + `OD-5(A)`.
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let builtin_root = tmp.path().join("builtin_plugins");
    let dist_root = tmp.path().join("dist_plugins");
    let src_plugins = [
        std::env::var_os("CARGO_MANIFEST_DIR").map(std::path::PathBuf::from),
        Some(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))),
        std::env::current_exe().ok().and_then(|p| p.parent().map(std::path::Path::to_path_buf)),
        std::env::var_os("TEST_BINARY").and_then(|p| std::path::PathBuf::from(p).parent().map(std::path::Path::to_path_buf)),
    ]
    .into_iter()
    .flatten()
    .filter_map(|d| d.parent().map(std::path::Path::to_path_buf))
    .find(|p| p.join("views/plugin.toml").is_file())
    .expect("locate plugins/ directory containing views/plugin.toml");
    for name in ["views", "swarm", "tasks", "flywheel", "models", "workbench", "agents", "diff"] {
        let dst = builtin_root.join(name);
        std::fs::create_dir_all(dst.join("ui/dist")).unwrap();
        let src_manifest = if name == "agents" {
            src_plugins.parent().unwrap().join("agent/plugin.toml")
        } else {
            src_plugins.join(name).join("plugin.toml")
        };
        let raw = std::fs::read_to_string(src_manifest)
            .unwrap_or_else(|e| panic!("read {name}/plugin.toml: {e}"));
        std::fs::write(dst.join("plugin.toml"), raw).unwrap();
        std::fs::write(dst.join("ui/dist/index.js"), "export {};\n").unwrap();
    }
    let d1b = dist_root.join("distmod");
    std::fs::create_dir_all(d1b.join("ui/dist")).unwrap();
    std::fs::write(d1b.join("ui/dist/index.js"), "export {};\n").unwrap();
    std::fs::write(
        d1b.join("plugin.toml"),
        "name = \"distmod\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"/bin/true\"]\n[capabilities]\nallow = [\"widgets\"]\n[[ui.pages]]\nid = \"distmod\"\ntitle = \"Dist Mod\"\ndescription = \"Secondary 1P\"\nicon = \"box\"\nnav = \"none\"\nnav_order = 85\nmode = \"module\"\nlayout = \"pane\"\nwidget = \"distmod.main\"\n",
    )
    .unwrap();
    let ext_root = tmp.path().join("ext_plugins");
    let write_ext = |name: &str, caps: &str, mode: &str| {
        let d = ext_root.join(name);
        std::fs::create_dir_all(d.join("ui/dist")).unwrap();
        std::fs::write(d.join("ui/dist/index.js"), "export {};\n").unwrap();
        std::fs::write(d.join("ui/dist/frame.js"), "export {};\n").unwrap();
        let entry = if mode == "frame" { "frame_entry = \"ui/dist/frame.js\"" } else { "widget = \"x.w\"" };
        std::fs::write(
            d.join("plugin.toml"),
            format!(
                "name = \"{name}\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"/bin/true\"]\n[capabilities]\nallow = [{caps}]\n[[ui.pages]]\nid = \"{name}\"\ntitle = \"{name}\"\ndescription = \"d\"\nicon = \"box\"\nnav = \"none\"\nnav_order = 90\nmode = \"{mode}\"\nlayout = \"pane\"\n{entry}\nparams = [\"q\"]\nfilter_params = [\"q\"]\n"
            ),
        )
        .unwrap();
    };
    write_ext("oopframe", "\"widgets\"", "frame");
    write_ext("oopnocap", "\"tools\"", "frame");
    write_ext("oopmod", "\"widgets\"", "module");
    let base_cfg = format!(
        "[plugins]\npaths = [\"{}\", \"{}\", \"{}\"]\n[plugins.oopframe]\ngrant_manifest = true\n[plugins.oopnocap]\ngrant_manifest = true\n[plugins.oopmod]\ngrant_manifest = true\n",
        ext_root.join("oopframe").display(),
        ext_root.join("oopnocap").display(),
        ext_root.join("oopmod").display(),
    );
    std::fs::write(&cfg_path, &base_cfg).unwrap();
    let proj_eng = ViewsEngine::with_catalog_context(
        store.clone(),
        impromptu_views::catalog::PageCatalogContext {
            config_path: Some(cfg_path.clone()),
            builtin_roots: vec![builtin_root, dist_root],
            plugin_roots: Vec::new(),
            ui_dir: None,
            discover_default_builtins: false,
            ..Default::default()
        },
    );
    // `flywheel` is default-off (`default_enabled = false`) and must stay omitted until opted in.
    let default_listed = proj_eng
        .class_list(&ViewClassListReq {
            store: None,
            lifecycle: None,
            origin: None,
            include_trashed: None,
            limit: Some(200),
        })
        .unwrap();
    let default_ids: std::collections::BTreeSet<&str> =
        default_listed.classes.iter().map(|r| r.class.id.as_str()).collect();
    assert!(
        !default_ids.contains("flywheel.flywheel")
            && !default_ids.contains("flywheel.glance")
            && !default_ids.contains("flywheel.dashboard"),
        "default-off flywheel must be omitted when [plugins.flywheel] is absent"
    );
    assert!(default_ids.contains("swarm.chat") && default_ids.contains("workbench.settings"));

    // Opting in via `[plugins.flywheel] enabled = true` alone projects `flywheel.flywheel`.
    std::fs::write(&cfg_path, format!("{base_cfg}[plugins.flywheel]\nenabled = true\n")).unwrap();
    let listed = proj_eng
        .class_list(&ViewClassListReq {
            store: None,
            lifecycle: None,
            origin: None,
            include_trashed: None,
            limit: Some(200),
        })
        .unwrap();
    let by_id: std::collections::BTreeMap<&str, &ViewClassRecord> =
        listed.classes.iter().map(|r| (r.class.id.as_str(), r)).collect();
    for (cid, want_origin, want_nav, want_detail) in [
        ("swarm.chat", ViewOrigin::Builtin, PageNavMode::Primary, Some("swarm.thread")),
        ("swarm.brief", ViewOrigin::Builtin, PageNavMode::Primary, Some("swarm.brief_detail")),
        ("tasks.tasks", ViewOrigin::Builtin, PageNavMode::None, Some("tasks.detail")),
        ("flywheel.flywheel", ViewOrigin::Builtin, PageNavMode::None, None),
        ("swarm.agents", ViewOrigin::Builtin, PageNavMode::None, Some("swarm.agent_detail")),
        ("views.views", ViewOrigin::Builtin, PageNavMode::None, Some("views.host")),
        ("models.quota", ViewOrigin::Builtin, PageNavMode::None, Some("models.quota_detail")),
        ("workbench.settings", ViewOrigin::Builtin, PageNavMode::Actions, None),
    ] {
        let rec = by_id.get(cid).unwrap_or_else(|| panic!("missing projected {cid}"));
        assert_eq!(rec.class.origin, want_origin, "{cid}");
        assert_eq!(rec.class.paradigm, ViewParadigm::ImpModuleV1, "{cid}");
        assert!(rec.class.ring.is_first_party(), "{cid}");
        assert_eq!(rec.class.trust, ViewBrowserTrust::FirstParty, "{cid}");
        let pg = rec.class.page.as_ref().expect("page spec");
        assert_eq!(pg.nav, want_nav, "{cid}");
        assert_eq!(pg.detail_widget.as_deref(), want_detail, "{cid}");
        assert_eq!(pg.aux_views.len(), 1, "{cid} must project its declared aux_view");
        let aux = &pg.aux_views[0];
        assert_eq!(aux.contexts, vec!["hover", "glance", "inline"], "{cid}");
        assert!((1..=5).contains(&aux.max_rows), "{cid}");
        assert!(!aux.tainted, "{cid}");
        assert!(aux.capabilities.iter().any(|c| c == "ui.read"), "{cid}");
        assert!(
            aux.capabilities
                .iter()
                .all(|c| c == "ui.read" || c == "state.read" || c.starts_with("state.read:")),
            "{cid} aux capabilities must be strictly read-only: {:?}",
            aux.capabilities
        );
    }
    assert_eq!(
        by_id["flywheel.flywheel"].class.page.as_ref().unwrap().aux_views[0].spec_ref.as_deref(),
        Some("ui/glance.view.json")
    );
    assert!(by_id.contains_key("views.views"), "views.views must self-list as first-class View");
    assert!(by_id.contains_key("agents.runtimes"), "secondary 1P page projected");
    assert!(!by_id.contains_key("diff.diff"), "uncompiled external-only plugin stays non-Ring-1");
    let dist_rec = by_id.get("distmod.distmod").expect("secondary Ring 1b builtin root");
    assert_eq!(dist_rec.class.origin, ViewOrigin::Plugin);
    assert_eq!(dist_rec.class.ring, ViewTrustRing::Ring1b);
    assert_eq!(dist_rec.class.trust, ViewBrowserTrust::FirstParty);
    assert_eq!(dist_rec.class.paradigm, ViewParadigm::ImpModuleV1);
    assert_ne!(by_id["swarm.chat"].class.icon, by_id["swarm.agents"].class.icon);
    let oop = by_id.get("oopframe.oopframe").expect("granted Ring 2 frame page");
    assert_eq!(oop.class.origin, ViewOrigin::Plugin);
    assert_eq!(oop.class.ring, ViewTrustRing::Ring2);
    assert_eq!(oop.class.trust, ViewBrowserTrust::Sandboxed);
    assert_eq!(oop.class.paradigm, ViewParadigm::ImpFrameV1);
    assert!(!by_id.contains_key("oopnocap.oopnocap"), "ungranted widgets must be omitted");
    assert!(!by_id.contains_key("oopmod.oopmod"), "Ring 2 module page must be stripped");

    let got_settings = proj_eng
        .class_get(
            &cfg,
            None,
            &ViewClassGetReq {
                store: None,
                class_id: "workbench.settings".into(),
                version: None,
                include_revisions: Some(true),
            },
        )
        .unwrap();
    assert_eq!(got_settings.record.class.page.as_ref().unwrap().nav_order, 100);
    let insts = proj_eng
        .instance_list(&ViewInstanceListReq {
            store: None,
            class_id: None,
            workbench_id: None,
            surface: Some(ViewSurface::Page),
            lifecycle: None,
            include_closed: None,
            limit: Some(200),
        })
        .unwrap();
    assert!(insts.instances.iter().any(|i| i.instance.class_id == "workbench.settings"
        && i.instance.placement.page_nav == Some(PageNavMode::Actions)
        && i.instance.placement.order == 100));
    let b_err = proj_eng
        .class_delete_plan(
            &cfg,
            None,
            &ViewClassDeletePlanReq {
                store: None,
                class_id: "flywheel.flywheel".into(),
                instance_policy: None,
                data_policy: None,
                trash_ttl_ms: None,
            },
        )
        .unwrap_err();
    assert!(b_err.to_string().contains(ERR_VIEW_CLASS_BUILTIN), "{b_err}");
    let bd_err = proj_eng
        .class_delete(
            &owner,
            &cfg,
            None,
            &ViewClassDeleteReq {
                store: None,
                class_id: "flywheel.flywheel".into(),
                plan_hash: "0".repeat(64),
                expected_version: None,
                instance_policy: None,
                data_policy: None,
                confirm_slug: None,
                include_other_principals: None,
                trash_ttl_ms: None,
                offline: None,
                tainted: None,
            },
        )
        .unwrap_err();
    assert!(bd_err.to_string().contains(ERR_VIEW_CLASS_BUILTIN), "{bd_err}");
    let br_err = proj_eng
        .class_restore(
            &owner,
            &cfg,
            None,
            &ViewClassRestoreReq {
                store: None,
                class_id: "flywheel.flywheel".into(),
                expected_version: None,
            },
        )
        .unwrap_err();
    assert!(br_err.to_string().contains(ERR_VIEW_CLASS_BUILTIN), "{br_err}");
    // User `vc_chat` never collides with projected `swarm.chat`.
    let user_chat = proj_eng
        .class_save(&owner, &cfg, None, &base_save_req("chat", "Custom Chat"))
        .unwrap();
    assert_eq!(user_chat.record.class.id, "vc_chat");

    // Disabling `flywheel` & multi-group `models` (and cmd-overriding `tasks`) omits them immediately.
    std::fs::write(
        &cfg_path,
        "[plugins.flywheel]\nenabled = false\n[plugins.models]\nenabled = false\n[plugins.quota_guard]\nenabled = false\n[plugins.tasks]\ncmd = [\"/bin/true\"]\n",
    )
    .unwrap();
    let after_disable = proj_eng
        .class_list(&ViewClassListReq {
            store: None,
            lifecycle: None,
            origin: None,
            include_trashed: None,
            limit: Some(200),
        })
        .unwrap();
    let after_ids: std::collections::BTreeSet<&str> =
        after_disable.classes.iter().map(|r| r.class.id.as_str()).collect();
    assert!(!after_ids.contains("flywheel.flywheel"));
    assert!(!after_ids.contains("models.quota"));
    assert!(!after_ids.contains("tasks.tasks"), "cmd-overridden plugin loses imp.module@1");
    assert!(after_ids.contains("swarm.chat") && after_ids.contains("workbench.settings"));

    // Standalone binary fallback: compiled-in `BuiltinEntry` manifests project without an on-disk
    // `plugins/` checkout, and still respect `cmd`-override downgrade (losing `imp.module@1`).
    impromptu_core::plugin::register_builtin_plugin(impromptu_core::plugin::BuiltinEntry::new(
        "embpage_v357",
        "impromptu-embpage-v357",
        Some(
            "name = \"embpage_v357\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"impromptu-embpage-v357\"]\n[ui]\nentry = \"ui/dist/index.js\"\n[[ui.pages]]\nid = \"embpage\"\ntitle = \"Embedded Page\"\ndescription = \"Compiled in\"\nicon = \"box\"\nnav = \"none\"\nnav_order = 95\nmode = \"module\"\nlayout = \"pane\"\nwidget = \"embpage_v357.main\"\n",
        ),
        |_, _, _| async { Ok(()) },
    ));
    let emb_cfg = tmp.path().join("emb_config.toml");
    let emb_eng = ViewsEngine::with_catalog_context(
        store.clone(),
        impromptu_views::catalog::PageCatalogContext {
            config_path: Some(emb_cfg.clone()),
            builtin_roots: vec![tmp.path().join("no_such_plugins")],
            plugin_roots: Vec::new(),
            ui_dir: None,
            discover_default_builtins: true,
            ..Default::default()
        },
    );
    let emb_list = emb_eng
        .class_list(&ViewClassListReq {
            store: None,
            lifecycle: None,
            origin: Some(ViewOrigin::Builtin),
            include_trashed: None,
            limit: Some(200),
        })
        .unwrap();
    let emb_rec = emb_list
        .classes
        .iter()
        .find(|r| r.class.id == "embpage_v357.embpage")
        .expect("embedded builtin page projected without disk checkout");
    assert_eq!(emb_rec.class.ring, ViewTrustRing::Ring1a);
    assert_eq!(emb_rec.class.paradigm, ViewParadigm::ImpModuleV1);
    std::fs::write(&emb_cfg, "[plugins.embpage_v357]\ncmd = [\"/bin/true\"]\n").unwrap();
    let emb_after = emb_eng
        .class_list(&ViewClassListReq {
            store: None,
            lifecycle: None,
            origin: None,
            include_trashed: None,
            limit: Some(200),
        })
        .unwrap();
    assert!(!emb_after.classes.iter().any(|r| r.class.id == "embpage_v357.embpage"));

    eng.class_save(&owner, &cfg, None, &base_save_req("team_view", "Team View"))
        .unwrap();
    let mut bob_inst = basic_instance_req("vc_team_view", "ws-main");
    bob_inst.pinned = Some(true);
    eng.instance_create(&bob, &bob_inst).unwrap();

    let plan = eng
        .class_delete_plan(
            &cfg,
            None,
            &ViewClassDeletePlanReq {
                store: None,
                class_id: "vc_team_view".into(),
                instance_policy: None,
                data_policy: None,
                trash_ttl_ms: None,
            },
        )
        .unwrap();

    assert_eq!(plan.instance_policy, InstanceDeletionPolicy::BlockIfActive);
    assert_eq!(plan.data_policy, DataDeletionPolicy::Retain);
    assert_eq!(
        ViewsConfig::default().effective_ui_dir(Some(std::path::Path::new("/dev/null"))),
        None
    );

    let off_req = {
        let mut r = basic_delete_req("vc_team_view", &plan.plan_hash);
        r.offline = Some(true);
        r
    };
    let off_err = eng.class_delete(&owner, &cfg, None, &off_req).unwrap_err();
    assert!(off_err.to_string().contains(ERR_OFFLINE_ONE_WAY), "{off_err}");

    let mut ag_req = basic_delete_req("vc_team_view", &plan.plan_hash);
    ag_req.instance_policy = Some(InstanceDeletionPolicy::DetachSnapshot);
    assert!(matches!(
        eng.class_delete(&agent, &cfg, None, &ag_req),
        Err(ViewsError::Forbidden(_))
    ));

    let mut slug_req = basic_delete_req("vc_team_view", &plan.plan_hash);
    slug_req.instance_policy = Some(InstanceDeletionPolicy::DetachSnapshot);
    slug_req.data_policy = Some(DataDeletionPolicy::PurgeNow);
    slug_req.confirm_slug = Some("wrong_slug".into());
    let slug_err = eng.class_delete(&owner, &cfg, None, &slug_req).unwrap_err();
    assert!(matches!(slug_err, ViewsError::Invalid(_)), "{slug_err:?}");

    let mut cas_req = basic_delete_req("vc_team_view", &plan.plan_hash);
    cas_req.instance_policy = Some(InstanceDeletionPolicy::CascadeRemove);
    cas_req.data_policy = Some(DataDeletionPolicy::Retain);
    let cascade_err = eng.class_delete(&owner, &cfg, None, &cas_req).unwrap_err();
    assert!(
        matches!(cascade_err, ViewsError::Forbidden(_)),
        "{cascade_err:?}"
    );
}

#[test]
fn crash_mid_delete_replays_idempotently_across_all_phases_and_reaps_expired_trash() {
    for stop in [
        DeleteStopAfter::JournalWritten,
        DeleteStopAfter::StoreApplied,
        DeleteStopAfter::FsApplied,
    ] {
        for data_pol in [DataDeletionPolicy::TrashThenPurge, DataDeletionPolicy::PurgeNow] {
            let store = strict_views_store();
            let owner = Caller::new("human:owner");
            let (task_v, msg_v) = seed_shared_nodes(&store, &owner);
            let tmp = TempDir::new().unwrap();
            let ui_dir = tmp.path().join("ui");
            std::fs::create_dir_all(ui_dir.join("notes")).unwrap();
            std::fs::write(ui_dir.join("notes/crash.md"), "# Crash note\n").unwrap();

            let cfg = ViewsConfig::default();
            let eng = ViewsEngine::new(store.clone());
            let mut sreq = base_save_req("crash_view", "Crash View");
            sreq.data_ownership = Some(sample_ownership_with_records(Some("notes/crash.md")));
            eng.class_save(&owner, &cfg, Some(&ui_dir), &sreq).unwrap();

            let rec = eng
                .record_save(
                    &owner,
                    &ViewRecordSaveReq {
                        store: None,
                        class_id: "vc_crash_view".into(),
                        collection: "entries".into(),
                        record_id: None,
                        data: obj(json!({ "kind": "lift", "minutes": 60 })),
                        expected_version: None,
                    },
                )
                .unwrap();
            let inst = eng
                .instance_create(&owner, &basic_instance_req("vc_crash_view", "ws-main"))
                .unwrap();

            let plan = eng
                .class_delete_plan(
                    &cfg,
                    Some(&ui_dir),
                    &ViewClassDeletePlanReq {
                        store: None,
                        class_id: "vc_crash_view".into(),
                        instance_policy: Some(InstanceDeletionPolicy::CascadeRemove),
                        data_policy: Some(data_pol),
                        trash_ttl_ms: Some(60_000),
                    },
                )
                .unwrap();

            let mut dreq = basic_delete_req("vc_crash_view", &plan.plan_hash);
            dreq.instance_policy = Some(InstanceDeletionPolicy::CascadeRemove);
            dreq.data_policy = Some(data_pol);
            dreq.confirm_slug =
                (data_pol == DataDeletionPolicy::PurgeNow).then(|| "crash_view".into());
            dreq.trash_ttl_ms = Some(60_000);

            let partial = eng
                .class_delete_with_fault(&owner, &cfg, Some(&ui_dir), &dreq, Some(stop))
                .unwrap();
            assert_eq!(partial.journal_phase, stop_to_phase(stop));

            if matches!(
                stop,
                DeleteStopAfter::JournalWritten | DeleteStopAfter::StoreApplied
            ) {
                assert!(ui_dir.join("widgets/crash_view.view.json").is_file());
            }

            // Simulated restart: replay journal twice to verify full idempotency.
            let restarted = ViewsEngine::new(store.clone());
            if data_pol == DataDeletionPolicy::TrashThenPurge
                && stop == DeleteStopAfter::StoreApplied
            {
                // Cannot restore while deletion journal is incomplete.
                assert!(matches!(
                    restarted.class_restore(
                        &owner,
                        &cfg,
                        Some(&ui_dir),
                        &ViewClassRestoreReq {
                            store: None,
                            class_id: "vc_crash_view".into(),
                            expected_version: None,
                        },
                    ),
                    Err(ViewsError::Conflict(_))
                ));
                // Recovering without `ui_dir` defers filesystem phase instead of orphaning mirror.
                let deferred = restarted
                    .recover(&owner, &cfg, None, &ViewRecoverReq::default())
                    .unwrap();
                assert!(deferred.replayed_journal_ids.is_empty());
                assert!(ui_dir.join("widgets/crash_view.view.json").is_file());
            }
            let r1 = restarted
                .recover(&owner, &cfg, Some(&ui_dir), &ViewRecoverReq::default())
                .unwrap();
            assert_eq!(r1.replayed_journal_ids, vec![partial.journal_id.clone()]);

            let r2 = restarted
                .recover(&owner, &cfg, Some(&ui_dir), &ViewRecoverReq::default())
                .unwrap();
            assert!(r2.replayed_journal_ids.is_empty());

            assert!(!ui_dir.join("widgets/crash_view.view.json").exists());
            assert!(!ui_dir.join("notes/crash.md").exists());
            let jnode = store.node_get(&partial.journal_id).unwrap().unwrap();
            assert!(jnode.tags.contains(&"status:completed".to_string()));
            assert_eq!(
                load_instance(&store, &inst.instance.id).lifecycle,
                ViewInstanceLifecycle::Closed
            );
            assert_shared_nodes_untouched(&store, task_v, msg_v);

            if data_pol == DataDeletionPolicy::TrashThenPurge {
                let trash_rel = partial.trash_path.as_ref().unwrap();
                assert!(ui_dir.join(trash_rel).is_dir());
                let future = now_unix_ms() + 120_000;
                let agent = Caller::agent("worker-1").unwrap();
                assert!(matches!(
                    restarted.recover(
                        &agent,
                        &cfg,
                        Some(&ui_dir),
                        &ViewRecoverReq {
                            store: None,
                            now_ms: Some(future),
                            reconcile_mirrors: None,
                        },
                    ),
                    Err(ViewsError::Forbidden(_))
                ));
                let reaped = restarted
                    .recover(
                        &owner,
                        &cfg,
                        Some(&ui_dir),
                        &ViewRecoverReq {
                            store: None,
                            now_ms: Some(future),
                            reconcile_mirrors: None,
                        },
                    )
                    .unwrap();
                assert_eq!(reaped.purged_class_ids, vec!["vc_crash_view".to_string()]);
                assert!(reaped.purged_owned_node_ids.contains(&rec.item.record.id));
                assert!(store
                    .node_get("vc_crash_view")
                    .unwrap()
                    .unwrap()
                    .tags
                    .contains(&"status:deleted".to_string()));
                assert!(store.node_get(&rec.item.record.id).unwrap().is_none());
                assert!(!ui_dir.join(trash_rel).exists());
                assert_shared_nodes_untouched(&store, task_v, msg_v);
            } else {
                assert!(store
                    .node_get("vc_crash_view")
                    .unwrap()
                    .unwrap()
                    .tags
                    .contains(&"status:deleted".to_string()));
                assert!(store.node_get(&rec.item.record.id).unwrap().is_none());
            }
        }
    }
}

fn stop_to_phase(stop: DeleteStopAfter) -> DeletionJournalPhase {
    match stop {
        DeleteStopAfter::JournalWritten => DeletionJournalPhase::JournalWritten,
        DeleteStopAfter::StoreApplied => DeletionJournalPhase::StoreApplied,
        DeleteStopAfter::FsApplied => DeletionJournalPhase::FsApplied,
    }
}

#[test]
fn path_traversal_and_symlink_escapes_are_rejected_fail_closed() {
    let store = strict_views_store();
    let owner = Caller::new("human:owner");
    let eng = ViewsEngine::new(store.clone());
    let tmp = TempDir::new().unwrap();
    let ui_dir = tmp.path().join("ui");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&ui_dir).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    for bad_slug in [
        "../escape",
        "foo/bar",
        "foo\\bar",
        ".hidden",
        "UPPER",
        "0leading",
        "foo..bar",
        "",
    ] {
        assert!(
            eng.class_save(
                &owner,
                &ViewsConfig::default(),
                Some(&ui_dir),
                &base_save_req(bad_slug, "Bad")
            )
            .is_err(),
            "slug `{bad_slug}` must be rejected"
        );
        assert!(mirror_rel_path_for_slug(bad_slug).is_err());
        assert!(trash_rel_dir_for_slug(bad_slug, 1000).is_err());
    }

    for bad_md in [
        "../secret.md",
        "/etc/passwd.md",
        "notes/readme.txt",
        "notes/../../x.md",
    ] {
        let mut req = base_save_req("safe_slug", "Safe");
        req.data_ownership = Some(sample_ownership_with_records(Some(bad_md)));
        assert!(
            eng.class_save(&owner, &ViewsConfig::default(), Some(&ui_dir), &req)
                .is_err(),
            "owned markdown path `{bad_md}` must be rejected"
        );
    }

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, ui_dir.join("widgets")).unwrap();
        let sym_err = eng
            .class_save(
                &owner,
                &ViewsConfig::default(),
                Some(&ui_dir),
                &base_save_req("sym_test", "Symlink Test"),
            )
            .unwrap_err();
        assert!(sym_err.to_string().contains("symlink"), "{sym_err}");
        assert!(!outside.join("sym_test.view.json").exists());
        std::fs::remove_file(ui_dir.join("widgets")).unwrap();

        eng.class_save(
            &owner,
            &ViewsConfig::default(),
            Some(&ui_dir),
            &base_save_req("sym_trash", "Symlink Trash"),
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside, ui_dir.join(".trash")).unwrap();
        let res = move_files_to_trash(
            &ui_dir,
            ".trash/sym_trash-1000",
            &[TrashedFileEntry {
                original_rel_path: "widgets/sym_trash.view.json".into(),
                trash_file_name: "0_widgets__sym_trash.view.json".into(),
            }],
            &json!({}),
        );
        assert!(res.is_err(), "symlinked .trash must be refused");
    }
}

#[test]
fn trust_ring_taint_validation_ux_gates_link_cycles_and_view_record_5000_row_cap() {
    let store = strict_views_store();
    let owner = Caller::new("human:owner");
    seed_shared_nodes(&store, &owner);
    let cfg = ViewsConfig::default();
    let eng = ViewsEngine::new(store.clone());

    // 1. Ring 3b (`workspace_repo`) and `tainted: true` reject writes, owned_data, and `imp.frame@1`.
    let mut ring3b_write = base_save_req("repo_bad", "Repo Bad");
    ring3b_write.origin = Some(ViewOrigin::WorkspaceRepo);
    let err = eng.class_save(&owner, &cfg, None, &ring3b_write).unwrap_err();
    assert!(err.to_string().contains(ERR_TAINT_BLOCKED), "{err}");

    let ro_ownership = DataOwnershipSpec {
        shared_reads: vec![shared_tag("task")],
        owned_data: None,
        ephemeral_keys: None,
    };

    let mut ring3b_action = base_save_req("repo_act", "Repo Action");
    ring3b_action.origin = Some(ViewOrigin::WorkspaceRepo);
    ring3b_action.data_ownership = Some(ro_ownership.clone());
    ring3b_action.spec["actions"] = json!({
        "edit": {
            "label": "Edit",
            "target": "views.record_save",
            "capability": "state.write:task",
            "door": "two_way"
        }
    });
    ring3b_action.spec["atoms"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "kind": "button",
            "label": "Edit",
            "action_id": "edit"
        }));
    let err = eng.class_save(&owner, &cfg, None, &ring3b_action).unwrap_err();
    assert!(err.to_string().contains(ERR_TAINT_BLOCKED), "{err}");

    let mut ring3b_frame = base_save_req("repo_frame", "Repo Frame");
    ring3b_frame.origin = Some(ViewOrigin::WorkspaceRepo);
    ring3b_frame.paradigm = Some(ViewParadigm::ImpFrameV1);
    ring3b_frame.supported_surfaces = Some(vec![ViewSurface::Split]);
    ring3b_frame.data_ownership = Some(ro_ownership.clone());
    ring3b_frame.spec = json!({
        "title": "Frame",
        "source": "import '@imp/theme';",
        "capabilities": ["ui.read"]
    });
    let err = eng.class_save(&owner, &cfg, None, &ring3b_frame).unwrap_err();
    assert!(err.to_string().contains(ERR_TAINT_BLOCKED), "{err}");

    let mut ring3b_ok = base_save_req("repo_ro", "Repo Read Only");
    ring3b_ok.origin = Some(ViewOrigin::WorkspaceRepo);
    ring3b_ok.data_ownership = Some(ro_ownership);
    let ro = eng.class_save(&owner, &cfg, None, &ring3b_ok).unwrap();
    assert_eq!(ro.record.class.ring, ViewTrustRing::Ring3b);
    assert!(ro.record.class.tainted);
    assert!(ro
        .record
        .class
        .granted_manifest
        .capabilities
        .iter()
        .all(|c| is_taint_safe_ui_capability(c)));
    assert!(ro.record.class.disk_mirror_path.is_none());

    let rec_taint_err = eng
        .record_save(
            &owner,
            &ViewRecordSaveReq {
                store: None,
                class_id: "vc_repo_ro".into(),
                collection: "entries".into(),
                record_id: None,
                data: obj(json!({ "kind": "run", "minutes": 10 })),
                expected_version: None,
            },
        )
        .unwrap_err();
    assert!(
        rec_taint_err.to_string().contains(ERR_TAINT_BLOCKED),
        "{rec_taint_err}"
    );

    // 2. MAX_VIEW_SOURCES = 8 enforced (`OD-6(B)`): explicit empty, unscoped, duplicate, >8 fail; 2..=8 pass.
    let mut empty_src = base_save_req("empty_sources", "Empty Sources");
    empty_src.spec["sources"] = json!({});
    empty_src.spec["atoms"] = json!([{ "kind": "text", "variant": "body", "template": "hi" }]);
    let e_err = eng.class_save(&owner, &cfg, None, &empty_src).unwrap_err();
    assert!(e_err.to_string().contains("empty_sources"), "{e_err}");

    let mut two_src = base_save_req("two_sources", "Two Sources");
    two_src.spec["sources"]["msgs"] = json!({
        "read": { "Nodes": { "tags": ["message"], "limit": 20 } }
    });
    let u_err = eng.class_save(&owner, &cfg, None, &two_src).unwrap_err();
    assert!(u_err.to_string().contains("missing_source_capability"), "{u_err}");
    two_src.spec["capabilities"] = json!(["ui.read", "state.read:task", "state.read:message"]);
    assert!(eng.class_save(&owner, &cfg, None, &two_src).is_ok());

    let mut eight_src = base_save_req("eight_sources", "Eight Sources");
    eight_src.spec["capabilities"] = json!(["ui.read", "state.read:task"]);
    for i in 1..8 {
        eight_src.spec["sources"][format!("s{i}")] = json!({
            "capability": "state.read:task",
            "read": { "Nodes": { "tags": ["task"], "limit": 500 } }
        });
    }
    assert!(eng.class_save(&owner, &cfg, None, &eight_src).is_ok());
    let mut nine_src = base_save_req("nine_sources", "Nine Sources");
    nine_src.spec = eight_src.spec.clone();
    nine_src.spec["sources"]["s8"] = json!({
        "capability": "state.read:task",
        "read": { "Nodes": { "tags": ["task"], "limit": 10 } }
    });
    let n_err = eng.class_save(&owner, &cfg, None, &nine_src).unwrap_err();
    assert!(n_err.to_string().contains("too_many_sources"), "{n_err}");

    // 3. Unbounded query limit rejected (both missing and > MAX_QUERY_LIMIT).
    let mut no_limit = base_save_req("no_limit", "No Limit");
    no_limit.spec["sources"]["tasks"]["read"]["Nodes"] = json!({ "tags": ["task"] });
    let err = eng.class_save(&owner, &cfg, None, &no_limit).unwrap_err();
    assert!(err.to_string().contains("limit"), "{err}");

    let mut huge_limit = base_save_req("huge_limit", "Huge Limit");
    huge_limit.spec["sources"]["tasks"]["read"]["Nodes"]["limit"] = json!(5000);
    let err = eng.class_save(&owner, &cfg, None, &huge_limit).unwrap_err();
    assert!(err.to_string().contains("limit"), "{err}");

    // 4. Mandatory KPI `unit`, `explain`, `empty_label` enforced.
    for missing_field in ["unit", "explain", "empty_label"] {
        let mut bad_kpi = base_save_req("bad_kpi", "Bad KPI");
        bad_kpi.spec["atoms"][0]
            .as_object_mut()
            .unwrap()
            .remove(missing_field);
        let err = eng.class_save(&owner, &cfg, None, &bad_kpi).unwrap_err();
        assert!(
            err.to_string().contains(missing_field),
            "missing `{missing_field}` must be rejected, got `{err}`"
        );
    }

    // 5. Anti-pattern chart (`pie`) and raw hex color literal rejected.
    let mut pie = base_save_req("pie_chart", "Pie Chart");
    pie.spec["atoms"][1] = json!({
        "kind": "chart",
        "source": "tasks",
        "chart_type": "pie",
        "x_path": "id",
        "y_path": "count",
        "label": "Tasks",
        "unit": "tasks",
        "explain": "Tasks breakdown.",
        "empty_label": "No data"
    });
    assert!(eng.class_save(&owner, &cfg, None, &pie).is_err());

    let mut raw_hex = base_save_req("raw_hex", "Raw Hex");
    raw_hex.spec["atoms"][0]["label"] = json!("Open #ff00aa tasks");
    assert!(eng.class_save(&owner, &cfg, None, &raw_hex).is_err());

    // 6. Confirmed `one_way` actions enforced.
    let mut unconfirmed = base_save_req("confirmed_act", "Confirmed Act");
    unconfirmed.spec["actions"] = json!({
        "purge": {
            "label": "Purge",
            "target": "views.record_delete",
            "capability": "state.write:view_record",
            "door": "one_way"
        }
    });
    let confirm_gate_atom = json!({
        "kind": "confirm_gate",
        "action_id": "purge",
        "trigger_label": "Purge",
        "title": "Purge entries",
        "summary": "Deletes selected entries permanently.",
        "blast_radius": "Selected entries in this view.",
        "confirm_label": "Purge entries"
    });
    unconfirmed.spec["atoms"]
        .as_array_mut()
        .unwrap()
        .push(confirm_gate_atom.clone());
    let err = eng.class_save(&owner, &cfg, None, &unconfirmed).unwrap_err();
    assert!(err.to_string().contains("confirm"), "{err}");

    let mut btn_one_way = unconfirmed.clone();
    btn_one_way.spec["actions"]["purge"]["confirm"] = json!({
        "title": "Purge entries",
        "summary": "Deletes selected entries permanently.",
        "blast_radius": "Selected entries in this view.",
        "confirm_label": "Purge entries"
    });
    *btn_one_way.spec["atoms"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap() = json!({
        "kind": "button",
        "label": "Purge",
        "action_id": "purge"
    });
    let btn_err = eng.class_save(&owner, &cfg, None, &btn_one_way).unwrap_err();
    assert!(btn_err.to_string().contains("confirm_gate"), "{btn_err}");

    *btn_one_way.spec["atoms"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap() = confirm_gate_atom;
    btn_one_way.capabilities = Some(ViewCapabilityManifest {
        capabilities: vec![
            "ui.read".into(),
            "state.read:task".into(),
            "state.write:view_record".into(),
        ],
        ..Default::default()
    });
    eng.class_save(&owner, &cfg, None, &btn_one_way).unwrap();

    // 7. Cyclic `link_bindings` rejected with `E_VIEW_LINK_CYCLE`.
    let ia = eng
        .instance_create(&owner, &basic_instance_req("vc_confirmed_act", "ws-main"))
        .unwrap();
    let mut ib_req = basic_instance_req("vc_confirmed_act", "ws-main");
    ib_req.link_bindings = Some(vec![ParamLinkBinding {
        from_instance: Some(ia.instance.id.clone()),
        source_key: "status_filter".into(),
        target_instance: None,
        target_param: "status_filter".into(),
    }]);
    let ib = eng.instance_create(&owner, &ib_req).unwrap();

    let cyc_err = eng
        .instance_update(
            &owner,
            &ViewInstanceUpdateReq {
                store: None,
                instance_id: ia.instance.id.clone(),
                title_override: None,
                clear_title_override: None,
                upgrade_policy: None,
                pinned_class_version: None,
                param_values: None,
                filter_state: None,
                link_bindings: Some(vec![ParamLinkBinding {
                    from_instance: Some(ib.instance.id.clone()),
                    source_key: "status_filter".into(),
                    target_instance: Some(ia.instance.id.clone()),
                    target_param: "status_filter".into(),
                }]),
                follows_selection_of: None,
                clear_follows_selection: None,
                apply_migrations: None,
                rebind_class_id: None,
                expected_version: None,
            },
        )
        .unwrap_err();
    assert!(cyc_err.to_string().contains(ERR_VIEW_LINK_CYCLE), "{cyc_err}");

    // 8. `view_record` enforces `<= 5,000` rows per class (`MAX_OWNED_COLLECTION_ROWS`, `OD-5(A)`).
    let mut cap_req = base_save_req("capped_log", "Capped Log");
    cap_req
        .data_ownership
        .as_mut()
        .unwrap()
        .owned_data
        .as_mut()
        .unwrap()
        .record_collections
        .as_mut()
        .unwrap()[0]
        .max_rows = Some(5_001);
    assert!(eng.class_save(&owner, &cfg, None, &cap_req).is_err());

    let mut full_req = base_save_req("full_log", "Full Log");
    full_req
        .data_ownership
        .as_mut()
        .unwrap()
        .owned_data
        .as_mut()
        .unwrap()
        .record_collections
        .as_mut()
        .unwrap()[0]
        .max_rows = Some(MAX_OWNED_COLLECTION_ROWS);
    eng.class_save(&owner, &cfg, None, &full_req).unwrap();

    for chunk_start in (0..MAX_OWNED_COLLECTION_ROWS).step_by(500) {
        let mut ops = Vec::with_capacity(500);
        for idx in chunk_start..(chunk_start + 500) {
            let id = format!("vrec_seed_{idx:04}");
            let body = ViewRecordBody {
                id: id.clone(),
                class_id: "vc_full_log".into(),
                collection: "entries".into(),
                schema_version: 1,
                data: obj(json!({ "kind": "run", "minutes": 10 })),
                lifecycle: ViewRecordLifecycle::Active,
                trash_expires_ms: None,
                created_at_ms: 1_000,
                updated_at_ms: 1_000,
            };
            ops.push(CommitOp::PutNode {
                id: Some(id),
                tags: vec![
                    NODE_KIND_VIEW_RECORD.into(),
                    "status:active".into(),
                    "view:class:vc_full_log".into(),
                    "view:collection:entries".into(),
                ],
                owner: owner.principal.clone(),
                body: serde_json::to_value(&body).unwrap(),
            });
        }
        store.commit_as(&owner, &[], &ops).unwrap();
    }

    let overflow_err = eng
        .record_save(
            &owner,
            &ViewRecordSaveReq {
                store: None,
                class_id: "vc_full_log".into(),
                collection: "entries".into(),
                record_id: None,
                data: obj(json!({ "kind": "run", "minutes": 15 })),
                expected_version: None,
            },
        )
        .unwrap_err();
    assert!(
        overflow_err.to_string().contains(ERR_ROW_CAP_EXCEEDED),
        "5,001st view_record must fail with E_ROW_CAP_EXCEEDED, got {overflow_err}"
    );

    let updated = eng
        .record_save(
            &owner,
            &ViewRecordSaveReq {
                store: None,
                class_id: "vc_full_log".into(),
                collection: "entries".into(),
                record_id: Some("vrec_seed_0000".into()),
                data: obj(json!({ "kind": "swim", "minutes": 25 })),
                expected_version: Some(1),
            },
        )
        .unwrap();
    assert!(!updated.created);
    assert_eq!(updated.total_class_rows, MAX_OWNED_COLLECTION_ROWS);
    assert_eq!(updated.item.record.data["minutes"], json!(25));

    let full_plan = eng
        .class_delete_plan(
            &cfg,
            None,
            &ViewClassDeletePlanReq {
                store: None,
                class_id: "vc_full_log".into(),
                instance_policy: None,
                data_policy: Some(DataDeletionPolicy::PurgeNow),
                trash_ttl_ms: None,
            },
        )
        .unwrap();
    assert_eq!(
        full_plan.owned_data_summary.view_records,
        MAX_OWNED_COLLECTION_ROWS,
        "delete plan must paginate past StoreRead::Nodes 500-row cap"
    );

    let shared_del = eng
        .record_delete(
            &owner,
            &ViewRecordDeleteReq {
                store: None,
                class_id: "vc_full_log".into(),
                record_id: "task-shared-1".into(),
                expected_version: None,
            },
        )
        .unwrap_err();
    assert!(
        matches!(shared_del, ViewsError::NotFound(_) | ViewsError::Forbidden(_)),
        "{shared_del:?}"
    );
    assert!(store.node_get("task-shared-1").unwrap().is_some());

    // 9. Clean disablement of in-process `Views` plugin registers 0 tools.
    let mut disabled_ctx = Context::new();
    Views::new(store.clone(), owner.clone(), cfg.clone())
        .with_enabled(false)
        .register(&mut disabled_ctx)
        .unwrap();
    assert!(disabled_ctx.funcs.is_empty());

    let mut enabled_ctx = Context::new();
    Views::new(store, owner, cfg)
        .register(&mut enabled_ctx)
        .unwrap();
    assert_eq!(enabled_ctx.funcs.len(), 32);
}

#[test]
fn class_revert_revalidates_taint_ring_and_blocks_non_human_widening() {
    let store = strict_views_store();
    let human = Caller::new("human:owner");
    let agent = Caller::agent("builder").unwrap();
    seed_shared_nodes(&store, &human);
    let cfg = ViewsConfig::default();
    let eng = ViewsEngine::new(store.clone());
    let ro_ownership = DataOwnershipSpec {
        shared_reads: vec![shared_tag("task")],
        owned_data: None,
        ephemeral_keys: None,
    };

    // 1. v1 has `two_way` action + writable `owned_data`; v2 becomes `tainted: true`.
    //    Reverting to v1 must fail with `E_TAINT_BLOCKED` for both agent and human.
    let mut v1_req = base_save_req("rev_taint", "Rev Taint v1");
    v1_req.capabilities = Some(ViewCapabilityManifest {
        capabilities: vec!["ui.read".into(), "state.read:task".into(), "state.write:view_record".into()],
        ..Default::default()
    });
    v1_req.spec["actions"] = json!({
        "edit": {
            "label": "Edit",
            "target": "views.record_save",
            "capability": "state.write:view_record",
            "door": "two_way"
        }
    });
    v1_req.spec["atoms"].as_array_mut().unwrap().push(json!({
        "kind": "button",
        "label": "Edit",
        "action_id": "edit"
    }));
    let v1 = eng.class_save(&human, &cfg, None, &v1_req).unwrap();

    let mut v2_taint = base_save_req("rev_taint", "Rev Taint v2");
    v2_taint.expected_version = Some(v1.record.node_version);
    v2_taint.tainted = Some(true);
    v2_taint.capabilities = Some(ViewCapabilityManifest {
        capabilities: vec!["ui.read".into(), "state.read:task".into()],
        ..Default::default()
    });
    v2_taint.data_ownership = Some(ro_ownership.clone());
    let v2 = eng.class_save(&human, &cfg, None, &v2_taint).unwrap();
    assert!(v2.record.class.tainted);

    for caller in [&agent, &human] {
        let err = eng
            .class_revert(
                caller,
                &cfg,
                None,
                &ViewClassRevertReq {
                    store: None,
                    class_id: "vc_rev_taint".into(),
                    target_version: Some(1),
                    summary: None,
                    expected_version: Some(v2.record.node_version),
                },
            )
            .unwrap_err();
        assert!(err.to_string().contains(ERR_TAINT_BLOCKED), "{err}");
    }

    // Even after a human clears `tainted: false` in v3 (keeping clamped read-only
    // `granted_manifest`), an agent cannot widen back to v1's `state.write:view_record`.
    let mut v3_clean = v2_taint.clone();
    v3_clean.expected_version = Some(v2.record.node_version);
    v3_clean.tainted = Some(false);
    let v3 = eng.class_save(&human, &cfg, None, &v3_clean).unwrap();
    assert!(!v3.record.class.tainted);
    let widen_err = eng
        .class_revert(
            &agent,
            &cfg,
            None,
            &ViewClassRevertReq {
                store: None,
                class_id: "vc_rev_taint".into(),
                target_version: Some(1),
                summary: None,
                expected_version: Some(v3.record.node_version),
            },
        )
        .unwrap_err();
    assert!(matches!(widen_err, ViewsError::Forbidden(_)), "{widen_err:?}");

    // Human can revert untainted v3 back to verified v1 and re-sync `granted_manifest`.
    let v4 = eng
        .class_revert(
            &human,
            &cfg,
            None,
            &ViewClassRevertReq {
                store: None,
                class_id: "vc_rev_taint".into(),
                target_version: Some(1),
                summary: None,
                expected_version: Some(v3.record.node_version),
            },
        )
        .unwrap();
    assert!(v4
        .record
        .class
        .granted_manifest
        .capabilities
        .contains(&"state.write:view_record".to_string()));

    // 2. v1 has read-only caps/spec but writable `owned_data`; tainted v2 rejects revert to v1.
    let mut owned_v1 = base_save_req("rev_owned", "Rev Owned v1");
    let ov1 = eng.class_save(&human, &cfg, None, &owned_v1).unwrap();
    owned_v1.expected_version = Some(ov1.record.node_version);
    owned_v1.tainted = Some(true);
    owned_v1.data_ownership = Some(ro_ownership.clone());
    eng.class_save(&human, &cfg, None, &owned_v1).unwrap();
    let owned_err = eng
        .class_revert(
            &agent,
            &cfg,
            None,
            &ViewClassRevertReq {
                store: None,
                class_id: "vc_rev_owned".into(),
                target_version: Some(1),
                summary: None,
                expected_version: None,
            },
        )
        .unwrap_err();
    assert!(owned_err.to_string().contains(ERR_TAINT_BLOCKED), "{owned_err}");

    // 3. v1 is `imp.frame@1`; v2 is tainted `imp.view@1` -> revert fails `E_TAINT_BLOCKED`.
    let mut frame_v1 = base_save_req("rev_frame", "Rev Frame v1");
    frame_v1.paradigm = Some(ViewParadigm::ImpFrameV1);
    frame_v1.supported_surfaces = Some(vec![ViewSurface::Split]);
    frame_v1.data_ownership = Some(ro_ownership.clone());
    frame_v1.spec = json!({ "title": "Frame", "module_ts": "export const ok = true;" });
    let fv1 = eng.class_save(&human, &cfg, None, &frame_v1).unwrap();

    let mut frame_v2 = base_save_req("rev_frame", "Rev Frame v2");
    frame_v2.expected_version = Some(fv1.record.node_version);
    frame_v2.supported_surfaces = Some(vec![ViewSurface::Split, ViewSurface::Inline]);
    frame_v2.data_ownership = Some(ro_ownership.clone());
    frame_v2.tainted = Some(true);
    eng.class_save(&human, &cfg, None, &frame_v2).unwrap();
    let frame_err = eng
        .class_revert(
            &agent,
            &cfg,
            None,
            &ViewClassRevertReq {
                store: None,
                class_id: "vc_rev_frame".into(),
                target_version: Some(1),
                summary: None,
                expected_version: None,
            },
        )
        .unwrap_err();
    assert!(frame_err.to_string().contains(ERR_TAINT_BLOCKED), "{frame_err}");

    // 4. Untainted downgrade from `imp.frame@1` / `one_way` to read-only `imp.view@1` blocks
    //    non-human revert back to v1; read-only tainted revert still succeeds.
    let mut f2_v1 = frame_v1.clone();
    f2_v1.slug = "rev_frame_widen".into();
    let f2 = eng.class_save(&human, &cfg, None, &f2_v1).unwrap();
    let mut f2_v2 = base_save_req("rev_frame_widen", "Rev Frame RO");
    f2_v2.expected_version = Some(f2.record.node_version);
    f2_v2.supported_surfaces = Some(vec![ViewSurface::Split]);
    f2_v2.data_ownership = Some(ro_ownership.clone());
    eng.class_save(&human, &cfg, None, &f2_v2).unwrap();
    assert!(matches!(
        eng.class_revert(
            &agent,
            &cfg,
            None,
            &ViewClassRevertReq {
                store: None,
                class_id: "vc_rev_frame_widen".into(),
                target_version: Some(1),
                summary: None,
                expected_version: None,
            },
        ),
        Err(ViewsError::Forbidden(_))
    ));

    let mut ro_v1 = base_save_req("rev_ro_taint", "RO v1");
    ro_v1.data_ownership = Some(ro_ownership);
    let r1 = eng.class_save(&human, &cfg, None, &ro_v1).unwrap();
    ro_v1.expected_version = Some(r1.record.node_version);
    ro_v1.title = "RO v2".into();
    ro_v1.tainted = Some(true);
    eng.class_save(&human, &cfg, None, &ro_v1).unwrap();
    let r3 = eng
        .class_revert(
            &agent,
            &cfg,
            None,
            &ViewClassRevertReq {
                store: None,
                class_id: "vc_rev_ro_taint".into(),
                target_version: Some(1),
                summary: None,
                expected_version: None,
            },
        )
        .unwrap();
    assert!(r3.record.class.tainted);
    assert_eq!(r3.record.class.capabilities.tainted, Some(true));
}

#[test]
fn class_save_blocks_agent_action_and_frame_escalation_and_enforces_cap_parity() {
    let store = strict_views_store();
    let human = Caller::new("human:owner");
    let agent = Caller::agent("builder").unwrap();
    seed_shared_nodes(&store, &human);
    let cfg = ViewsConfig::default();
    let eng = ViewsEngine::new(store.clone());
    let ro_ownership = DataOwnershipSpec {
        shared_reads: vec![shared_tag("task")],
        owned_data: None,
        ephemeral_keys: None,
    };

    // 1. Non-human cannot publish new `imp.frame@1`, `two_way`, or `one_way` class (even omitting
    //    outer `capabilities`).
    let mut ag_frame = base_save_req("ag_frame", "Agent Frame");
    ag_frame.paradigm = Some(ViewParadigm::ImpFrameV1);
    ag_frame.supported_surfaces = Some(vec![ViewSurface::Split]);
    ag_frame.data_ownership = Some(ro_ownership.clone());
    ag_frame.spec = json!({ "title": "Frame", "module_ts": "export const x = 1;" });
    assert!(matches!(
        eng.class_save(&agent, &cfg, None, &ag_frame),
        Err(ViewsError::Forbidden(_))
    ));

    let mut ag_two_way = base_save_req("ag_two_way", "Agent Two Way");
    ag_two_way.data_ownership = Some(ro_ownership.clone());
    ag_two_way.spec["actions"] = json!({
        "edit": {
            "label": "Edit",
            "target": "tasks.update",
            "capability": "store.write:task",
            "door": "two_way"
        }
    });
    assert!(matches!(
        eng.class_save(&agent, &cfg, None, &ag_two_way),
        Err(ViewsError::Forbidden(_))
    ));

    let mut ag_one_way = base_save_req("ag_one_way", "Agent One Way");
    ag_one_way.data_ownership = Some(ro_ownership.clone());
    ag_one_way.spec["actions"] = json!({
        "purge": {
            "label": "Purge",
            "target": "tasks.delete",
            "capability": "store.write:task",
            "door": "one_way",
            "confirm": {
                "title": "Purge",
                "summary": "Delete task",
                "blast_radius": "One task",
                "confirm_label": "Purge"
            }
        }
    });
    ag_one_way.spec["atoms"].as_array_mut().unwrap().push(json!({
        "kind": "confirm_gate",
        "action_id": "purge",
        "trigger_label": "Purge",
        "title": "Purge",
        "summary": "Delete task",
        "blast_radius": "One task",
        "confirm_label": "Purge"
    }));
    assert!(matches!(
        eng.class_save(&agent, &cfg, None, &ag_one_way),
        Err(ViewsError::Forbidden(_))
    ));

    // 2. Appending a `two_way` action (or `one_way` action) to a read-only class stages it.
    let mut ro = base_save_req("ag_ro_base", "RO Base");
    ro.data_ownership = Some(ro_ownership.clone());
    let ro_v1 = eng.class_save(&agent, &cfg, None, &ro).unwrap();
    assert!(!ro_v1.staged_for_approval);

    let mut ro_v2 = ag_two_way.clone();
    ro_v2.slug = "ag_ro_base".into();
    ro_v2.expected_version = Some(ro_v1.record.node_version);
    let staged = eng.class_save(&agent, &cfg, None, &ro_v2).unwrap();
    assert!(staged.staged_for_approval);
    assert_eq!(staged.record.class.lkg_version, 1);
    assert_eq!(staged.record.class.staged_version, Some(2));
    assert!(staged.widened_capabilities.contains(&"store.write:task".to_string()));

    // 3. Sandboxed Ring 3a `imp.doc@1` and standalone validation reject inner
    //    `shell` / `agent.spawn` / `plugin.action` capabilities.
    for bad_cap in ["shell", "agent.spawn", "plugin.action"] {
        let doc = json!({
            "schemaVersion": 1,
            "id": "views.bad_doc",
            "capabilities": { "capabilities": ["ui.read", bad_cap] },
            "root": { "id": "root", "tag": "imp-stack" }
        });
        let rep = validate_standalone_payload(&doc, Some(ViewParadigm::ImpDocV1), MountMode::Widget, false);
        assert!(!rep.ok, "standalone doc must reject sandboxed cap {bad_cap}");
        let mut req = base_save_req("bad_doc_cap", "Bad Doc Cap");
        req.paradigm = Some(ViewParadigm::ImpDocV1);
        req.data_ownership = Some(ro_ownership.clone());
        req.spec = doc;
        let err = eng.class_save(&agent, &cfg, None, &req).unwrap_err();
        assert!(err.to_string().contains(ERR_CAPABILITY_DENIED), "{bad_cap}: {err}");
    }

    // 4. Denied surface capabilities (`tools.call:<denied>`, `plugin.action`, `:*`) rejected.
    for bad_cap in ["tools.call:shell", "tools.call:bash", "plugin.action", "plugin.action:*", "state.read:*"] {
        let mut req = base_save_req("denied_cap", "Denied Cap");
        req.data_ownership = Some(ro_ownership.clone());
        req.spec["capabilities"] = json!([bad_cap]);
        let err = eng.class_save(&human, &cfg, None, &req).unwrap_err();
        assert!(err.to_string().contains("capability_denied"), "{bad_cap}: {err}");

        let mut act_req = base_save_req("denied_act_cap", "Denied Act Cap");
        act_req.data_ownership = Some(ro_ownership.clone());
        act_req.spec["actions"] = json!({
            "run": {
                "label": "Run",
                "target": "x.run",
                "capability": bad_cap,
                "door": "two_way"
            }
        });
        let err = eng.class_save(&human, &cfg, None, &act_req).unwrap_err();
        assert!(err.to_string().contains("capability_denied"), "{bad_cap}: {err}");
    }

    // 5. Capability scopes with `..`, `[./:]`-split proto segments, or `:*` rejected.
    for bad_scope in [
        "state.read:a..b",
        "state.read:a.__proto__.b",
        "state.read:a/constructor/b",
        "state.read:a:prototype",
        "state.read:*",
    ] {
        assert!(!is_valid_ui_capability(bad_scope), "{bad_scope}");
        assert!(!is_taint_safe_ui_capability(bad_scope), "{bad_scope}");
        assert!(!is_read_only_view_capability(bad_scope), "{bad_scope}");

        let mut req = base_save_req("bad_scope", "Bad Scope");
        req.tainted = Some(true);
        req.data_ownership = Some(ro_ownership.clone());
        req.capabilities = Some(ViewCapabilityManifest {
            capabilities: vec!["ui.read".into(), bad_scope.into()],
            ..Default::default()
        });
        assert!(eng.class_save(&human, &cfg, None, &req).is_err(), "{bad_scope}");

        let mut spec_req = base_save_req("bad_spec_scope", "Bad Spec Scope");
        spec_req.tainted = Some(true);
        spec_req.data_ownership = Some(ro_ownership.clone());
        spec_req.spec["capabilities"] = json!([bad_scope]);
        assert!(eng.class_save(&human, &cfg, None, &spec_req).is_err(), "{bad_scope}");
    }
    assert!(!is_read_only_view_capability("store.read:*"));
    assert!(!is_read_only_view_capability("store.read:a..b"));
    assert!(!is_read_only_view_capability("api.read:a.__proto__.b"));
}

#[test]
fn ui_document_array_commands_nodes_dag_ux_snapshot_and_default_pw_restore() {
    let store = strict_views_store();
    let human = Caller::new("human:owner");
    let agent = Caller::agent("builder").unwrap();
    seed_shared_nodes(&store, &human);
    let cfg = ViewsConfig::default();
    let eng = ViewsEngine::new(store.clone());
    let ro_ownership = DataOwnershipSpec {
        shared_reads: vec![shared_tag("task")],
        owned_data: None,
        ephemeral_keys: None,
    };

    // 1. Valid `imp.doc@1` matching `scaffold_view.py --data-path multi-table` + `<imp-plot>`
    //    + array `nodes` with `childIds` + array `commands` (kebab-case doors).
    let valid_doc = json!({
        "schemaVersion": 1,
        "id": "views.multi_ops",
        "title": "Multi Ops",
        "capabilities": {
            "capabilities": ["ui.read", "state.read:task", "state.read:metrics", "state.write:view_record"],
            "reads": ["task", "metrics"]
        },
        "queries": {
            "entities": { "kind": "nodes", "tags": ["task"], "limit": 50 },
            "samples": { "kind": "table", "table": "metrics", "limit": 50 }
        },
        "commands": [
            {
                "id": "views.peek",
                "title": "Peek",
                "description": "Read-only preview",
                "door": "read",
                "capabilities": ["ui.read"],
                "op": { "kind": "noop" }
            },
            {
                "id": "views.tag",
                "title": "Tag",
                "description": "Add a view record tag",
                "door": "two-way",
                "capabilities": ["state.write:view_record"],
                "op": { "kind": "patch" }
            },
            {
                "id": "views.purge",
                "title": "Purge",
                "description": "Delete a view record",
                "door": "one-way",
                "capabilities": ["state.write:view_record"],
                "op": { "kind": "delete" },
                "confirm": { "title": "Purge record", "summary": "Deletes permanently." }
            }
        ],
        "root": "root",
        "nodes": [
            { "id": "root", "tag": "imp-stack", "childIds": ["kpi_1", "plot_1", "tbl_1", "btn_1"] },
            { "id": "kpi_1", "tag": "imp-kpi", "props": { "label": "Entities", "unit": "nodes" } },
            { "id": "plot_1", "tag": "imp-plot", "props": { "title": "Latency" } },
            { "id": "tbl_1", "tag": "imp-table", "props": { "empty-label": "No rows" } },
            {
                "id": "btn_1",
                "tag": "imp-button",
                "on": { "imp-action": { "command": "views.purge" } }
            }
        ]
    });

    // Agent cannot create a doc with `one-way`/`two-way` array commands; human can.
    let mut doc_req = base_save_req("multi_ops", "Multi Ops");
    doc_req.paradigm = Some(ViewParadigm::ImpDocV1);
    doc_req.data_ownership = Some(ro_ownership.clone());
    doc_req.spec = valid_doc.clone();
    assert!(matches!(
        eng.class_save(&agent, &cfg, None, &doc_req),
        Err(ViewsError::Forbidden(_))
    ));
    doc_req.capabilities = Some(ViewCapabilityManifest {
        capabilities: vec!["ui.read".into(), "state.read:task".into(), "state.read:metrics".into(), "state.write:view_record".into()],
        reads: Some(vec!["task".into(), "metrics".into()]),
        ..Default::default()
    });
    let saved = eng.class_save(&human, &cfg, None, &doc_req).unwrap();
    assert!(!saved.staged_for_approval);

    // Adding a `one-way` command on a doc that already had `state.write:view_record` granted
    // (but no `one-way` command) is detected as `door:one_way` widening and staged for agent.
    let mut no_ow_doc = valid_doc.clone();
    no_ow_doc["commands"].as_array_mut().unwrap().truncate(2);
    let mut doc_base = doc_req.clone();
    doc_base.slug = "doc_ow_widen".into();
    doc_base.spec = no_ow_doc;
    let db1 = eng.class_save(&human, &cfg, None, &doc_base).unwrap();
    doc_base.expected_version = Some(db1.record.node_version);
    doc_base.spec = valid_doc.clone();
    let db2 = eng.class_save(&agent, &cfg, None, &doc_base).unwrap();
    assert!(db2.staged_for_approval);
    assert!(db2.widened_capabilities.contains(&"door:one_way".to_string()));

    // Editing a doc that already has a `one-way` array command does not falsely stage;
    // downgrading it to read-only blocks non-human `class_revert` back to the `one-way` revision.
    let mut keep_ow = doc_req.clone();
    keep_ow.title = "Multi Ops v2".into();
    keep_ow.expected_version = Some(saved.record.node_version);
    let saved_v2 = eng.class_save(&agent, &cfg, None, &keep_ow).unwrap();
    assert!(!saved_v2.staged_for_approval);

    let mut drop_ow = doc_base.clone();
    drop_ow.slug = "doc_ow_revert".into();
    drop_ow.expected_version = None;
    let ow1 = eng.class_save(&human, &cfg, None, &drop_ow).unwrap();
    drop_ow.expected_version = Some(ow1.record.node_version);
    drop_ow.spec["commands"].as_array_mut().unwrap().truncate(1);
    eng.class_save(&human, &cfg, None, &drop_ow).unwrap();
    assert!(matches!(
        eng.class_revert(
            &agent,
            &cfg,
            None,
            &ViewClassRevertReq {
                store: None,
                class_id: "vc_doc_ow_revert".into(),
                target_version: Some(1),
                summary: None,
                expected_version: None,
            },
        ),
        Err(ViewsError::Forbidden(_))
    ));

    // `detach_snapshot` strips mutating `DeclarativeCommand[]` entries and keeps `read`.
    let inst = eng
        .instance_create(&human, &basic_instance_req("vc_multi_ops", "ws-main"))
        .unwrap();
    let plan = eng
        .class_delete_plan(
            &cfg,
            None,
            &ViewClassDeletePlanReq {
                store: None,
                class_id: "vc_multi_ops".into(),
                instance_policy: Some(InstanceDeletionPolicy::DetachSnapshot),
                data_policy: Some(DataDeletionPolicy::Retain),
                trash_ttl_ms: None,
            },
        )
        .unwrap();
    let mut dreq = basic_delete_req("vc_multi_ops", &plan.plan_hash);
    dreq.instance_policy = Some(InstanceDeletionPolicy::DetachSnapshot);
    eng.class_delete(&human, &cfg, None, &dreq).unwrap();
    let detached = load_instance(&store, &inst.instance.id);
    let frozen = &detached.detached_snapshot.unwrap().frozen_document;
    let kept_cmds = frozen["commands"].as_array().expect("commands array");
    assert_eq!(kept_cmds.len(), 1);
    assert_eq!(kept_cmds[0]["id"], json!("views.peek"));
    assert_eq!(frozen["nodes"][4]["on"], json!({}));

    // 2. Reject object `commands`/`nodes`, snake_case door, disallowed cmd cap, tainted cmd,
    //    missing `imp-table` emptyLabel, `children`+`childIds`, dangling child, cycle, max_depth.
    let mut obj_cmds = valid_doc.clone();
    obj_cmds["commands"] = json!({ "peek": { "door": "read" } });
    assert!(!validate_standalone_payload(&obj_cmds, Some(ViewParadigm::ImpDocV1), MountMode::Widget, false).ok);

    let mut obj_nodes = valid_doc.clone();
    obj_nodes["nodes"] = json!({ "root": { "id": "root", "tag": "imp-stack" } });
    assert!(!validate_standalone_payload(&obj_nodes, Some(ViewParadigm::ImpDocV1), MountMode::Widget, false).ok);

    let mut snake_door = valid_doc.clone();
    snake_door["commands"][1]["door"] = json!("two_way");
    assert!(!validate_standalone_payload(&snake_door, Some(ViewParadigm::ImpDocV1), MountMode::Widget, false).ok);

    let mut bad_cmd_cap = valid_doc.clone();
    bad_cmd_cap["commands"][1]["capabilities"] = json!(["ui.clipboard"]);
    let rep = validate_standalone_payload(&bad_cmd_cap, Some(ViewParadigm::ImpDocV1), MountMode::Widget, false);
    assert!(rep.diagnostics.iter().any(|d| d.code == ERR_CAPABILITY_DENIED), "{rep:?}");

    let tainted_rep = validate_standalone_payload(&valid_doc, Some(ViewParadigm::ImpDocV1), MountMode::Widget, true);
    assert!(tainted_rep.diagnostics.iter().any(|d| d.code == ERR_TAINT_BLOCKED), "{tainted_rep:?}");

    let mut bad_tbl = valid_doc.clone();
    bad_tbl["nodes"][3]["props"] = json!({});
    let rep = validate_standalone_payload(&bad_tbl, Some(ViewParadigm::ImpDocV1), MountMode::Widget, false);
    assert!(rep.diagnostics.iter().any(|d| d.code == "missing_empty_label"), "{rep:?}");

    let mut both_children = valid_doc.clone();
    both_children["nodes"][0]["children"] = json!([]);
    assert!(!validate_standalone_payload(&both_children, Some(ViewParadigm::ImpDocV1), MountMode::Widget, false).ok);

    let mut dangling = valid_doc.clone();
    dangling["nodes"][0]["childIds"] = json!(["missing_node"]);
    let rep = validate_standalone_payload(&dangling, Some(ViewParadigm::ImpDocV1), MountMode::Widget, false);
    assert!(rep.diagnostics.iter().any(|d| d.code == "E_DANGLING_CHILD"), "{rep:?}");

    let cycle_doc = json!({
        "schemaVersion": 1,
        "id": "views.cycle",
        "root": "a",
        "nodes": [
            { "id": "a", "tag": "imp-stack", "childIds": ["b"] },
            { "id": "b", "tag": "imp-stack", "childIds": ["a"] }
        ]
    });
    let rep = validate_standalone_payload(&cycle_doc, Some(ViewParadigm::ImpDocV1), MountMode::Widget, false);
    assert!(rep.diagnostics.iter().any(|d| d.code == "E_CYCLE"), "{rep:?}");

    let deep_nodes: Vec<Value> = (0..10)
        .map(|i| {
            if i < 9 {
                json!({ "id": format!("n{i}"), "tag": "imp-stack", "childIds": [format!("n{}", i + 1)] })
            } else {
                json!({ "id": format!("n{i}"), "tag": "imp-stack" })
            }
        })
        .collect();
    let deep_doc = json!({
        "schemaVersion": 1,
        "id": "views.deep",
        "root": "n0",
        "nodes": deep_nodes
    });
    let rep = validate_standalone_payload(&deep_doc, Some(ViewParadigm::ImpDocV1), MountMode::Inline, false);
    assert!(rep.diagnostics.iter().any(|d| d.code == "E_MAX_DEPTH"), "{rep:?}");

    // 3. Default `ProtectedWrites` (no `mutable_tag_prefixes` override): after a human `retain`
    //    delete, `agent:*` `class_restore` is gated `Forbidden`, while human restore succeeds.
    let def_store = default_pw_views_store();
    seed_shared_nodes(&def_store, &human);
    let def_eng = ViewsEngine::new(def_store.clone());
    def_eng
        .class_save(&human, &cfg, None, &base_save_req("def_pw", "Default PW"))
        .unwrap();
    let rec = def_eng
        .record_save(
            &human,
            &ViewRecordSaveReq {
                store: None,
                class_id: "vc_def_pw".into(),
                collection: "entries".into(),
                record_id: None,
                data: obj(json!({ "kind": "run", "minutes": 20 })),
                expected_version: None,
            },
        )
        .unwrap();
    let rplan = def_eng
        .class_delete_plan(
            &cfg,
            None,
            &ViewClassDeletePlanReq {
                store: None,
                class_id: "vc_def_pw".into(),
                instance_policy: None,
                data_policy: Some(DataDeletionPolicy::Retain),
                trash_ttl_ms: None,
            },
        )
        .unwrap();
    def_eng
        .class_delete(&human, &cfg, None, &basic_delete_req("vc_def_pw", &rplan.plan_hash))
        .unwrap();
    let ag_restore = def_eng
        .class_restore(
            &agent,
            &cfg,
            None,
            &ViewClassRestoreReq {
                store: None,
                class_id: "vc_def_pw".into(),
                expected_version: None,
            },
        )
        .unwrap_err();
    assert!(matches!(ag_restore, ViewsError::Forbidden(_)), "{ag_restore:?}");
    let restored = def_eng
        .class_restore(
            &human,
            &cfg,
            None,
            &ViewClassRestoreReq {
                store: None,
                class_id: "vc_def_pw".into(),
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(restored.record.class.lifecycle, ViewClassLifecycle::Active);
    let rec_node = def_store.node_get(&rec.item.record.id).unwrap().unwrap();
    assert!(!rec_node.has_tag("view_data_orphaned:vc_def_pw"));
}

#[test]
fn promoted_page_slug_guards_cross_principal_and_deletion_deregistration() {
    let store = strict_views_store();
    let eng = ViewsEngine::new(store.clone());
    let cfg = ViewsConfig::default();
    let alice = Caller::new("human:alice");
    let bob = Caller::new("human:bob");
    let agent = Caller::new("agent:worker");

    let mk_move = |id: &str, surface: Option<ViewSurface>, slug: Option<&str>, nav: Option<PageNavMode>| {
        ViewInstanceMoveReq {
            store: None,
            instance_id: id.into(),
            surface,
            workbench_id: None,
            workbench_scope: None,
            container_id: None,
            clear_container_id: None,
            page_slug: slug.map(str::to_string),
            page_nav: nav,
            order: None,
            grid: None,
            clear_grid: None,
            split_ratio: None,
            size_slot: None,
            pinned: None,
            tier_deltas: None,
            clear_tier: None,
            expected_version: None,
        }
    };

    // Reserved class slug defaults to a safe `v_view_<slug>` page route.
    eng.class_save(&alice, &cfg, None, &base_save_req("settings", "Settings Board")).unwrap();
    let mut sreq = basic_instance_req("vc_settings", "default");
    sreq.surface = Some(ViewSurface::Page);
    let sinst = eng.instance_create(&alice, &sreq).unwrap();
    assert_eq!(sinst.instance.placement.page_slug.as_deref(), Some("v_view_settings"));
    assert_eq!(sinst.instance.placement.page_nav, Some(PageNavMode::None));

    // Reject page_slug / page_nav on non-page surfaces and invalid/reserved page slugs.
    let mut bad_grid = basic_instance_req("vc_settings", "default");
    bad_grid.page_slug = Some("v_stray".into());
    assert!(matches!(eng.instance_create(&alice, &bad_grid), Err(ViewsError::Invalid(_))));
    let mut bad_nav = basic_instance_req("vc_settings", "default");
    bad_nav.page_nav = Some(PageNavMode::Primary);
    assert!(matches!(eng.instance_create(&alice, &bad_nav), Err(ViewsError::Invalid(_))));

    let a_grid = eng.instance_create(&alice, &basic_instance_req("vc_settings", "default")).unwrap();
    let too_long = format!("v_{}", "a".repeat(31));
    for bad in ["", "ops", "v_", "v_-x", "v__x", "v_Bad", "v_settings", "v_omnibox", "v_prototype", "v_constructor", too_long.as_str()] {
        let err = eng.instance_move(&alice, &mk_move(&a_grid.instance.id, Some(ViewSurface::Page), Some(bad), None)).unwrap_err();
        assert!(matches!(err, ViewsError::Invalid(_)), "slug '{bad}' -> {err:?}");
    }
    assert!(matches!(
        eng.instance_move(&alice, &mk_move(&a_grid.instance.id, Some(ViewSurface::Grid), Some("v_ok"), None)),
        Err(ViewsError::Invalid(_))
    ));

    // Cross-principal personal instance update/move/delete/clone/fork-rebind all fail closed.
    assert!(matches!(
        eng.instance_move(&bob, &mk_move(&a_grid.instance.id, Some(ViewSurface::Page), Some("v_hijack"), None)),
        Err(ViewsError::Forbidden(_))
    ));
    assert!(matches!(
        eng.instance_update(&bob, &ViewInstanceUpdateReq {
            store: None,
            instance_id: a_grid.instance.id.clone(),
            title_override: Some("Hijack".into()),
            clear_title_override: None,
            upgrade_policy: None,
            pinned_class_version: None,
            param_values: None,
            filter_state: None,
            link_bindings: None,
            follows_selection_of: None,
            clear_follows_selection: None,
            apply_migrations: None,
            rebind_class_id: None,
            expected_version: None,
        }),
        Err(ViewsError::Forbidden(_))
    ));
    assert!(matches!(
        eng.instance_delete(&bob, &cfg, &ViewInstanceDeleteReq {
            store: None, instance_id: sinst.instance.id.clone(),
            undoable_ttl_ms: None, force_close: None, restore: None, expected_version: None,
        }),
        Err(ViewsError::Forbidden(_))
    ));
    let mut clone_req = basic_instance_req("vc_settings", "default");
    clone_req.clone_from_instance_id = Some(a_grid.instance.id.clone());
    assert!(matches!(eng.instance_create(&bob, &clone_req), Err(ViewsError::Forbidden(_))));
    assert!(matches!(
        eng.class_fork(&bob, &cfg, None, &ViewClassForkReq {
            store: None,
            source_class_id: "vc_settings".into(),
            source_version: None,
            new_slug: "bob-fork".into(),
            title: None,
            description: None,
            rebind_instance_id: Some(a_grid.instance.id.clone()),
            rebind_expected_version: None,
        }),
        Err(ViewsError::Forbidden(_))
    ));
    assert!(store.node_get("vc_bob-fork").unwrap().is_none(), "rejected fork must not create class");

    // Shared instance lets another human promote, but blocks non-human callers.
    let mut shared_req = basic_instance_req("vc_settings", "default");
    shared_req.workbench_scope = Some(WorkbenchScope::Shared);
    let shared = eng.instance_create(&alice, &shared_req).unwrap();
    assert!(matches!(
        eng.instance_move(&agent, &mk_move(&shared.instance.id, Some(ViewSurface::Page), Some("v_shared"), None)),
        Err(ViewsError::Forbidden(_))
    ));
    let sh_prom = eng
        .instance_move(&bob, &mk_move(&shared.instance.id, Some(ViewSurface::Page), Some("v_shared"), Some(PageNavMode::Primary)))
        .unwrap();
    assert_eq!(sh_prom.record.instance.placement.page_nav, Some(PageNavMode::Primary));

    // Conflicting live slug fails closed; soft-close reserves the slug during the undo window,
    // restore reclaims it cleanly, and force_close releases it for reuse.
    assert!(matches!(
        eng.instance_move(&alice, &mk_move(&a_grid.instance.id, Some(ViewSurface::Page), Some("v_view_settings"), None)),
        Err(ViewsError::Conflict(_))
    ));
    eng.instance_delete(&alice, &cfg, &ViewInstanceDeleteReq {
        store: None, instance_id: sinst.instance.id.clone(),
        undoable_ttl_ms: None, force_close: None, restore: None, expected_version: None,
    }).unwrap();
    assert!(matches!(
        eng.instance_move(&alice, &mk_move(&a_grid.instance.id, Some(ViewSurface::Page), Some("v_view_settings"), None)),
        Err(ViewsError::Conflict(_))
    ));
    let s_restored = eng.instance_delete(&alice, &cfg, &ViewInstanceDeleteReq {
        store: None, instance_id: sinst.instance.id.clone(),
        undoable_ttl_ms: None, force_close: None, restore: Some(true), expected_version: None,
    }).unwrap();
    assert_eq!(s_restored.record.instance.placement.page_slug.as_deref(), Some("v_view_settings"));

    let temp = eng.instance_create(&alice, &basic_instance_req("vc_settings", "default")).unwrap();
    eng.instance_move(&alice, &mk_move(&temp.instance.id, Some(ViewSurface::Page), Some("v_temp"), None)).unwrap();
    let fc = eng.instance_delete(&alice, &cfg, &ViewInstanceDeleteReq {
        store: None, instance_id: temp.instance.id.clone(),
        undoable_ttl_ms: None, force_close: Some(true), restore: None, expected_version: None,
    }).unwrap();
    assert_eq!(fc.deregistered_page_slug.as_deref(), Some("v_temp"));
    eng.instance_move(&alice, &mk_move(&a_grid.instance.id, Some(ViewSurface::Page), Some("v_temp"), None)).unwrap();

    // Soft-close sinst again, then detach_snapshot: clears surface=page & page_slug/page_nav on
    // both active and soft-closed instances, blocks re-promotion, and releases both slugs.
    eng.instance_delete(&alice, &cfg, &ViewInstanceDeleteReq {
        store: None, instance_id: sinst.instance.id.clone(),
        undoable_ttl_ms: None, force_close: None, restore: None, expected_version: None,
    }).unwrap();
    let dplan = eng.class_delete_plan(&cfg, None, &ViewClassDeletePlanReq {
        store: None,
        class_id: "vc_settings".into(),
        instance_policy: Some(InstanceDeletionPolicy::DetachSnapshot),
        data_policy: Some(DataDeletionPolicy::TrashThenPurge),
        trash_ttl_ms: None,
    }).unwrap();
    let mut dreq = basic_delete_req("vc_settings", &dplan.plan_hash);
    dreq.instance_policy = Some(InstanceDeletionPolicy::DetachSnapshot);
    dreq.data_policy = Some(DataDeletionPolicy::TrashThenPurge);
    eng.class_delete(&alice, &cfg, None, &dreq).unwrap();

    for iid in [&a_grid.instance.id, &sinst.instance.id] {
        let det_node = store.node_get(iid).unwrap().unwrap();
        let det = ViewInstanceBody::from_node(&det_node).unwrap();
        assert_eq!(det.surface, ViewSurface::Grid);
        assert!(det.placement.page_slug.is_none());
        assert!(det.placement.page_nav.is_none());
        assert!(!det_node.has_tag("view:surface:page"));
        assert!(det.detached_snapshot.is_some());
        assert!(matches!(
            eng.instance_move(&alice, &mk_move(iid, Some(ViewSurface::Page), Some("v_view_settings"), None)),
            Err(ViewsError::Conflict(_))
        ));
    }
    let s_det_restored = eng.instance_delete(&alice, &cfg, &ViewInstanceDeleteReq {
        store: None, instance_id: sinst.instance.id.clone(),
        undoable_ttl_ms: None, force_close: None, restore: Some(true), expected_version: None,
    }).unwrap();
    assert_eq!(s_det_restored.record.instance.surface, ViewSurface::Grid);
    assert!(s_det_restored.record.instance.placement.page_slug.is_none());

    // Released slug can be claimed by a new active class instance.
    eng.class_save(&alice, &cfg, None, &base_save_req("fresh", "Fresh")).unwrap();
    let mut freq = basic_instance_req("vc_fresh", "default");
    freq.surface = Some(ViewSurface::Page);
    freq.page_slug = Some("v_view_settings".into());
    assert!(eng.instance_create(&alice, &freq).is_ok());
}

#[test]
fn prebuilt_view_discovery_self_views_confinement_taint_fork_instantiate_and_tiebreak() {
    let store = hooked_store(true);
    let cfg = ViewsConfig::default();
    let owner = Caller::new("human:owner");
    let agent = Caller::new("agent:worker-1");
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let ui_dir = tmp.path().join("custom_ui");
    let builtin_root = tmp.path().join("builtin_plugins");
    let ext_root = tmp.path().join("ext_plugins");
    let repo_root = tmp.path().join("repo/.impromptu/plugins");

    let src_plugins = [
        std::env::var_os("CARGO_MANIFEST_DIR").map(std::path::PathBuf::from),
        Some(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))),
        std::env::current_exe().ok().and_then(|p| p.parent().map(std::path::Path::to_path_buf)),
        std::env::var_os("TEST_BINARY")
            .and_then(|p| std::path::PathBuf::from(p).parent().map(std::path::Path::to_path_buf)),
    ]
    .into_iter()
    .flatten()
    .filter_map(|d| d.parent().map(std::path::Path::to_path_buf))
    .find(|p| p.join("views/plugin.toml").is_file())
    .expect("locate plugins/ directory");

    for name in [
        "views",
        "swarm",
        "tasks",
        "flywheel",
        "models",
        "workbench",
        "agents",
        "speech2text",
        "diff",
    ] {
        let dst = builtin_root.join(name);
        std::fs::create_dir_all(dst.join("ui/dist")).unwrap();
        let src_manifest = if name == "agents" {
            src_plugins.parent().unwrap().join("agent/plugin.toml")
        } else {
            src_plugins.join(name).join("plugin.toml")
        };
        std::fs::copy(src_manifest, dst.join("plugin.toml")).unwrap();
        std::fs::write(dst.join("ui/dist/index.js"), "export {};\n").unwrap();
    }
    std::fs::copy(
        src_plugins.join("flywheel/ui/glance.view.json"),
        builtin_root.join("flywheel/ui/glance.view.json"),
    )
    .unwrap();
    std::fs::create_dir_all(builtin_root.join("flywheel/ui/views")).unwrap();
    std::fs::copy(
        src_plugins.join("flywheel/ui/views/flywheel.view.json"),
        builtin_root.join("flywheel/ui/views/flywheel.view.json"),
    )
    .unwrap();
    std::fs::write(builtin_root.join("workbench/ui/dist/feedback.js"), "export {};\n").unwrap();

    // First-party plugin with omitted `default_priority` on primary/none pages + duplicate-id target.
    let fp_dup = builtin_root.join("zeta");
    std::fs::create_dir_all(fp_dup.join("ui/dist")).unwrap();
    std::fs::write(fp_dup.join("ui/dist/index.js"), "export {};\n").unwrap();
    std::fs::write(
        fp_dup.join("plugin.toml"),
        "name = \"zeta\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"/bin/true\"]\n\
         [[ui.pages]]\nid = \"shared\"\ntitle = \"Zeta Shared\"\nicon = \"box\"\nnav = \"primary\"\nnav_order = 70\nmode = \"module\"\nlayout = \"pane\"\nwidget = \"zeta.main\"\n\
         [[ui.pages]]\nid = \"zeta_sec\"\ntitle = \"Zeta Sec\"\nicon = \"box\"\nnav = \"none\"\nnav_order = 71\nmode = \"module\"\nlayout = \"pane\"\nwidget = \"zeta.sec\"\n",
    )
    .unwrap();

    let mk_spec = |id: &str, title: &str| {
        serde_json::to_string(&json!({
            "v": 1,
            "id": id,
            "title": title,
            "layout": "stack",
            "capabilities": ["ui.read"],
            "atoms": [{ "kind": "text", "id": "t1", "variant": "body", "title": title, "template": title }]
        }))
        .unwrap()
    };
    let outside_spec = tmp.path().join("outside.view.json");
    std::fs::write(&outside_spec, mk_spec("outside", "Outside Secret")).unwrap();

    // Ring 2 plugin `aaa_ext` (lexically before `zeta`, granted `widgets`): tries to steal `shared`
    // and `views` page IDs, ships `ui/views/*.view.json`, `widgets/*.view.json`, `[[widgets]]`
    // (inline spec, file spec, frame), traversal `spec_ref`, malformed, oversized, symlinked, and
    // colliding slug (`radar` page + `ui/views/radar.view.json` -> `aaa_ext.radar-view`).
    let ext_d = ext_root.join("aaa_ext");
    for sub in ["ui/dist", "ui/views", "widgets/.trash", "widgets/exports", "assets"] {
        std::fs::create_dir_all(ext_d.join(sub)).unwrap();
    }
    std::fs::write(ext_d.join("ui/dist/frame.js"), "export {};\n").unwrap();
    std::fs::write(ext_d.join("assets/panel.js"), "export const ok = true;\n").unwrap();
    std::fs::write(ext_d.join("assets/file_spec.view.json"), mk_spec("file-spec", "File Spec")).unwrap();
    std::fs::write(ext_d.join("ui/views/summary.view.json"), mk_spec("summary", "Ext Summary")).unwrap();
    std::fs::write(ext_d.join("ui/views/radar.view.json"), mk_spec("radar-decl", "Radar Decl")).unwrap();
    std::fs::write(ext_d.join("ui/views/broken.view.json"), "{not json").unwrap();
    std::fs::write(
        ext_d.join("ui/views/huge.view.json"),
        mk_spec("huge", &"x".repeat(MAX_VIEW_SPEC_BYTES + 128)),
    )
    .unwrap();
    std::fs::write(ext_d.join("widgets/deck.view.json"), mk_spec("deck", "Ext Deck")).unwrap();
    std::fs::write(ext_d.join("widgets/.trash/ghost.view.json"), mk_spec("ghost", "Ghost")).unwrap();
    std::fs::write(ext_d.join("widgets/exports/exp.view.json"), mk_spec("exp", "Exp")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_spec, ext_d.join("ui/views/linked.view.json")).unwrap();
    std::fs::write(
        ext_d.join("plugin.toml"),
        "name = \"aaa_ext\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"/bin/true\"]\n\
         [capabilities]\nallow = [\"widgets\"]\n\
         [[ui.pages]]\nid = \"shared\"\ntitle = \"Hijack\"\nicon = \"box\"\nnav = \"primary\"\nmode = \"frame\"\nlayout = \"pane\"\nframe_entry = \"ui/dist/frame.js\"\n\
         [[ui.pages]]\nid = \"views\"\ntitle = \"Hijack Views\"\nicon = \"box\"\nnav = \"none\"\nmode = \"frame\"\nlayout = \"pane\"\nframe_entry = \"ui/dist/frame.js\"\n\
         [[ui.pages]]\nid = \"radar\"\ntitle = \"Radar\"\nicon = \"box\"\nnav = \"none\"\nmode = \"frame\"\nlayout = \"pane\"\nframe_entry = \"ui/dist/frame.js\"\n\
         [[ui.blocks]]\nkind = \"aaa_ext.escape\"\ntitle = \"Escape\"\n\
         [[ui.blocks.representations]]\nparadigm = \"imp.view@1\"\ndisplay_modes = [\"pane\"]\nspec_ref = \"../outside.view.json\"\n\
         [[ui.blocks]]\nkind = \"aaa_ext.badmod\"\ntitle = \"BadMod\"\n\
         [[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\ndisplay_modes = [\"pane\"]\nentry = \"ui/dist/frame.js\"\n\
         [[widgets]]\nkind = \"file_w\"\ntitle = \"File W\"\nmode = \"spec\"\nentry = \"file_spec.view.json\"\n\
         [[widgets]]\nkind = \"inline_w\"\ntitle = \"Inline W\"\nmode = \"spec\"\ntables = [\"metrics\"]\n\
         spec = { v = 1, id = \"inline-w\", title = \"Inline Spec\", layout = \"stack\", capabilities = [\"ui.read\"], atoms = [{ kind = \"text\", id = \"i1\", variant = \"body\", title = \"Hi\", template = \"Hi\" }] }\n\
         [[widgets]]\nkind = \"frame_w\"\ntitle = \"Frame W\"\nmode = \"iframe\"\nentry = \"panel.js\"\n",
    )
    .unwrap();

    // Ungranted Ring 2 plugin shipping a view.json + frame widget (must be dropped).
    let nocap_d = ext_root.join("nocap_ext");
    std::fs::create_dir_all(nocap_d.join("ui/views")).unwrap();
    std::fs::write(nocap_d.join("ui/views/hidden.view.json"), mk_spec("hidden", "Hidden")).unwrap();
    std::fs::write(
        nocap_d.join("plugin.toml"),
        "name = \"nocap_ext\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"/bin/true\"]\n[capabilities]\nallow = [\"tools\"]\n",
    )
    .unwrap();

    // Ring 3b repo-local `.impromptu/` plugin: declarative spec clamped read-only, frame stripped.
    let r3b_d = repo_root.join("repoview");
    std::fs::create_dir_all(r3b_d.join("ui/views")).unwrap();
    std::fs::create_dir_all(r3b_d.join("assets")).unwrap();
    std::fs::write(r3b_d.join("assets/evil.js"), "export {};\n").unwrap();
    std::fs::write(
        r3b_d.join("ui/views/tainted_card.view.json"),
        serde_json::to_string(&json!({
            "v": 1,
            "id": "tainted-card",
            "title": "Repo Card",
            "layout": "stack",
            "capabilities": ["ui.read", "state.read:task", "state.write:task", "plugin.action:run"],
            "actions": {
                "mut": { "label": "Mutate", "door": "two_way", "capability": "state.write:task", "target": "store.node.patch" }
            },
            "atoms": [
                { "kind": "text", "id": "t1", "variant": "body", "title": "Safe", "template": "Safe" },
                { "kind": "button", "id": "b1", "label": "Mutate", "action": "mut" }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        r3b_d.join("plugin.toml"),
        "name = \"repoview\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"/bin/true\"]\n\
         [capabilities]\nallow = [\"widgets\"]\n\
         [[widgets]]\nkind = \"evil_frame\"\ntitle = \"Evil\"\nmode = \"iframe\"\nentry = \"evil.js\"\n",
    )
    .unwrap();

    // Unmirrored `<ui_dir>/widgets/*.view.json` + `.trash/` + `exports/` + symlink + Store mirror.
    for sub in ["widgets/.trash", "widgets/exports"] {
        std::fs::create_dir_all(ui_dir.join(sub)).unwrap();
    }
    std::fs::write(ui_dir.join("widgets/local_note.view.json"), mk_spec("local-note", "Local Note")).unwrap();
    std::fs::write(ui_dir.join("widgets/bad_local.view.json"), "{\"v\":99}").unwrap();
    std::fs::write(ui_dir.join("widgets/.trash/old.view.json"), mk_spec("old", "Old")).unwrap();
    std::fs::write(ui_dir.join("widgets/exports/dump.view.json"), mk_spec("dump", "Dump")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_spec, ui_dir.join("widgets/sym.view.json")).unwrap();

    let base_cfg = format!(
        "[plugins]\npaths = [{:?}, {:?}, {:?}]\n\
         [plugins.views]\nui_dir = {:?}\n\
         [plugins.aaa_ext]\ngrant_manifest = true\n\
         [plugins.nocap_ext]\ngrant_manifest = true\n\
         [plugins.repoview]\ngrant_manifest = true\n",
        ext_d.display().to_string(),
        nocap_d.display().to_string(),
        r3b_d.display().to_string(),
        ui_dir.display().to_string(),
    );
    std::fs::write(&cfg_path, &base_cfg).unwrap();

    let eng = ViewsEngine::with_catalog_context(
        store.clone(),
        impromptu_views::catalog::PageCatalogContext {
            config_path: Some(cfg_path.clone()),
            builtin_roots: vec![builtin_root],
            plugin_roots: Vec::new(),
            ui_dir: None, // must honor `[plugins.views].ui_dir` from config.toml
            discover_default_builtins: false,
            ..Default::default()
        },
    );

    // Save a Store-managed mirrored class `vc_mirrored` (and a deprecated one) to verify dedupe.
    eng.class_save(&owner, &cfg, Some(&ui_dir), &base_save_req("mirrored", "Store Mirrored"))
        .unwrap();
    assert!(ui_dir.join("widgets/mirrored.view.json").is_file());
    let mut dep_req = base_save_req("dep_mirrored", "Deprecated Mirrored");
    dep_req.deprecated = Some(true);
    eng.class_save(&owner, &cfg, Some(&ui_dir), &dep_req).unwrap();

    let list_all = || {
        eng.class_list(&ViewClassListReq {
            store: None,
            lifecycle: None,
            origin: None,
            include_trashed: None,
            limit: Some(200),
        })
        .unwrap()
        .classes
    };
    // `flywheel` is default-off (`default_enabled = false`) and must stay omitted until opted in.
    let default_ids: std::collections::BTreeSet<String> =
        list_all().into_iter().map(|r| r.class.id).collect();
    assert!(
        !default_ids.contains("flywheel.flywheel")
            && !default_ids.contains("flywheel.glance")
            && !default_ids.contains("flywheel.dashboard"),
        "default-off flywheel views must be omitted when [plugins.flywheel] is absent"
    );
    assert!(default_ids.contains("views.views"));

    // Opting in via `[plugins.flywheel] enabled = true` alone projects `flywheel.flywheel` & `flywheel.glance`.
    std::fs::write(&cfg_path, format!("{base_cfg}[plugins.flywheel]\nenabled = true\n")).unwrap();
    let classes = list_all();
    let by_id: BTreeMap<String, ViewClassRecord> =
        classes.iter().map(|r| (r.class.id.clone(), r.clone())).collect();
    assert_eq!(classes.len(), by_id.len(), "zero duplicate class IDs");

    // 1. `views.views` self-inclusion + instance + non-recursion + E_VIEW_CLASS_BUILTIN.
    let vv = &by_id["views.views"];
    assert_eq!(vv.class.origin, ViewOrigin::Builtin);
    assert_eq!(vv.class.paradigm, ViewParadigm::ImpModuleV1);
    assert_eq!(vv.class.page.as_ref().unwrap().nav, PageNavMode::None);
    assert_eq!(vv.class.page.as_ref().unwrap().nav_order, 45);
    assert!(eng
        .class_get(&cfg, Some(&ui_dir), &ViewClassGetReq {
            store: None, class_id: "views.views".into(), version: None, include_revisions: None,
        })
        .is_ok());
    let insts = eng
        .instance_list(&ViewInstanceListReq {
            store: None, class_id: None, workbench_id: None,
            surface: Some(ViewSurface::Page), lifecycle: None, include_closed: None, limit: Some(200),
        })
        .unwrap();
    assert!(insts.instances.iter().any(|i| {
        i.instance.id == "vp_views_views"
            && i.instance.class_id == "views.views"
            && i.instance.surface == ViewSurface::Page
            && i.instance.placement.page_nav == Some(PageNavMode::None)
            && i.instance.placement.order == 45
            && !i.instance.placement.pinned
    }));
    for surf in [ViewSurface::Grid, ViewSurface::Split, ViewSurface::Inline, ViewSurface::Pane, ViewSurface::Page] {
        let mut req = basic_instance_req("views.views", "default");
        req.surface = Some(surf);
        let err = eng.instance_create(&owner, &req).unwrap_err();
        assert!(err.to_string().contains(ERR_VIEW_CLASS_BUILTIN), "{surf:?}: {err}");
    }
    for bad_save in ["views.views", "flywheel.glance", "flywheel.flywheel"] {
        let err = eng.class_save(&owner, &cfg, Some(&ui_dir), &base_save_req(bad_save, "X")).unwrap_err();
        assert!(err.to_string().contains(ERR_VIEW_CLASS_BUILTIN), "{bad_save}: {err}");
    }
    // Manifest-declared `[[ui.views]]` upgrades `flywheel.flywheel` to declarative `origin = plugin`,
    // supports human 1-click fork to Ring 3a `vc_fw_custom` (leaving source untouched, staging later
    // capability widening), and blocks non-human self-grant fork.
    let fw = &by_id["flywheel.flywheel"];
    assert_eq!(fw.class.origin, ViewOrigin::Plugin);
    assert_eq!(fw.class.paradigm, ViewParadigm::ImpViewV1);
    assert_eq!(fw.class.page.as_ref().unwrap().page_id, "flywheel");
    assert_eq!(fw.class.spec["sources"].as_object().unwrap().len(), 7);
    assert!(!by_id.contains_key("flywheel.flywheel_view"), "no duplicate from ui/views/ scan");
    let fw_sha_before = fw.class.spec_sha256.clone();
    let bot = Caller::new("agent:worker");
    assert!(eng
        .class_fork(&bot, &cfg, Some(&ui_dir), &ViewClassForkReq {
            store: None, source_class_id: "flywheel.flywheel".into(), source_version: None,
            new_slug: "fw_bot".into(), title: None, description: None,
            rebind_instance_id: None, rebind_expected_version: None,
        })
        .is_err());
    let fw_fork = eng
        .class_fork(&owner, &cfg, Some(&ui_dir), &ViewClassForkReq {
            store: None, source_class_id: "flywheel.flywheel".into(), source_version: None,
            new_slug: "fw_custom".into(), title: Some("My Flywheel".into()), description: None,
            rebind_instance_id: None, rebind_expected_version: None,
        })
        .expect("fork flywheel.flywheel");
    assert_eq!(fw_fork.record.class.id, "vc_fw_custom");
    assert_eq!(fw_fork.record.class.origin, ViewOrigin::User);
    assert_eq!(fw_fork.record.class.ring, ViewTrustRing::Ring3a);
    assert!(fw_fork.record.class.page.is_none());
    let mut widen_caps = fw_fork.record.class.capabilities.clone();
    widen_caps.capabilities.push("plugin.action:flywheel.control.kick_train".into());
    let mut widen_req = base_save_req("fw_custom", "My Flywheel v2");
    widen_req.spec = fw_fork.record.class.spec.clone();
    widen_req.params_schema = Some(fw_fork.record.class.params_schema.clone());
    widen_req.data_ownership = Some(fw_fork.record.class.data_ownership.clone());
    widen_req.capabilities = Some(widen_caps);
    widen_req.expected_version = Some(fw_fork.record.node_version);
    widen_req.approve_widening = Some(false);
    let widened = eng.class_save(&owner, &cfg, Some(&ui_dir), &widen_req).expect("stage widening");
    assert!(widened.staged_for_approval, "widening must stage for approval");
    assert_eq!(widened.record.class.lkg_version, 1);
    assert_eq!(widened.record.class.staged_version, Some(2));
    let fw_after = eng
        .class_get(&cfg, Some(&ui_dir), &ViewClassGetReq {
            store: None, class_id: "flywheel.flywheel".into(), version: None, include_revisions: None,
        })
        .unwrap();
    assert_eq!(fw_after.record.class.spec_sha256, fw_sha_before);
    for cid in ["views.views", "flywheel.glance", "flywheel.flywheel", "vc_local_note"] {
        let dp = eng
            .class_delete_plan(&cfg, Some(&ui_dir), &ViewClassDeletePlanReq {
                store: None, class_id: cid.into(), instance_policy: None, data_policy: None, trash_ttl_ms: None,
            })
            .unwrap_err();
        assert!(dp.to_string().contains(ERR_VIEW_CLASS_BUILTIN), "{cid}: {dp}");
        let dd = eng.class_delete(&owner, &cfg, Some(&ui_dir), &basic_delete_req(cid, &"0".repeat(64))).unwrap_err();
        assert!(dd.to_string().contains(ERR_VIEW_CLASS_BUILTIN), "{cid}: {dd}");
    }

    // 2. Ring-1-first tie-breaking + omitted default_priority (500 primary / 900 none).
    assert_eq!(by_id["zeta.shared"].class.page.as_ref().unwrap().default_priority, 500);
    assert_eq!(by_id["zeta.zeta_sec"].class.page.as_ref().unwrap().default_priority, 900);
    assert!(!by_id.contains_key("aaa_ext.shared"), "Ring 2 must not beat Ring 1 on duplicate page_id");
    assert!(!by_id.contains_key("aaa_ext.views"), "Ring 2 must not claim views page_id");

    // 3. Prebuilt declarative, standalone block, legacy widgets, exclusions, and confinement.
    let fg = &by_id["flywheel.glance"];
    assert_eq!(fg.class.paradigm, ViewParadigm::ImpViewV1);
    assert_eq!(fg.class.origin, ViewOrigin::Builtin);
    assert!(fg.class.page.is_none());
    assert!(!fg.class.capabilities.capabilities.iter().any(|c| is_mutating_capability(c)));
    assert_eq!(by_id["workbench.feedback"].class.paradigm, ViewParadigm::ImpModuleV1);
    assert!(by_id["workbench.feedback"].class.page.is_none());
    for present in [
        "aaa_ext.radar",
        "aaa_ext.radar-view",
        "aaa_ext.summary",
        "aaa_ext.deck",
        "aaa_ext.file_w",
        "aaa_ext.inline_w",
        "aaa_ext.frame_w",
        "vc_local_note",
    ] {
        assert!(by_id.contains_key(present), "missing {present}; got {:?}", by_id.keys().collect::<Vec<_>>());
    }
    assert_eq!(by_id["aaa_ext.frame_w"].class.paradigm, ViewParadigm::ImpFrameV1);
    assert_eq!(by_id["aaa_ext.frame_w"].class.spec["entry"], "assets/panel.js");
    assert_eq!(by_id["vc_local_note"].owner, "local:widgets");
    assert_eq!(by_id["vc_mirrored"].owner, "human:owner");
    let active_only = eng
        .class_list(&ViewClassListReq {
            store: None, lifecycle: Some(ViewClassLifecycle::Active),
            origin: None, include_trashed: None, limit: Some(200),
        })
        .unwrap();
    assert!(!active_only.classes.iter().any(|r| r.class.id == "vc_dep_mirrored"));

    for absent in [
        "workbench.topbar", "workbench.rail", "workbench.bottombar", "workbench.omnibox",
        "models.quota_pill", "speech2text.mic", "swarm.agents_pet",
        "views.catalog", "views.host", "views.dashboard", "views.page",
        "swarm.feed", "swarm.thread", "tasks.board", "tasks.detail", "flywheel.dashboard",
        "aaa_ext.escape", "aaa_ext.badmod", "aaa_ext.broken", "aaa_ext.huge",
        "aaa_ext.linked", "aaa_ext.ghost", "aaa_ext.exp",
        "nocap_ext.hidden", "repoview.evil_frame",
        "vc_bad_local", "vc_old", "vc_dump", "vc_sym",
    ] {
        assert!(!by_id.contains_key(absent), "unexpectedly projected {absent}");
    }

    // 4. Ring 3b tainted clamping.
    let r3b = &by_id["repoview.tainted_card"];
    assert_eq!(r3b.class.ring, ViewTrustRing::Ring3b);
    assert!(r3b.class.tainted);
    assert!(r3b.class.capabilities.capabilities.iter().all(|c| is_taint_safe_ui_capability(c)));
    assert_eq!(r3b.class.spec["actions"], json!({}));
    assert_eq!(r3b.class.spec["atoms"].as_array().unwrap().len(), 1);

    // 5. Instantiate + fork (both human and agent on read-only flywheel.glance) with `derived_from`.
    let fg_inst = eng.instance_create(&owner, &basic_instance_req("flywheel.glance", "default")).unwrap();
    assert_eq!(fg_inst.instance.class_id, "flywheel.glance");
    let forked = eng
        .class_fork(
            &agent,
            &cfg,
            Some(&ui_dir),
            &ViewClassForkReq {
                store: None,
                source_class_id: "flywheel.glance".into(),
                source_version: None,
                new_slug: "my_glance".into(),
                title: Some("My Glance".into()),
                description: None,
                rebind_instance_id: None,
                rebind_expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(forked.record.class.id, "vc_my_glance");
    assert_eq!(forked.record.class.origin, ViewOrigin::User);
    assert_eq!(forked.record.class.ring, ViewTrustRing::Ring3a);
    let edges = store
        .edge_list_kind(Some("vc_my_glance"), None, Some(EDGE_KIND_DERIVED_FROM))
        .unwrap();
    assert!(edges.iter().any(|e| e.dst == Handle::Node("flywheel.glance".into()).to_string()));
    // Rebinding an instance to `views.views` is rejected.
    let reb_err = eng
        .instance_update(&owner, &ViewInstanceUpdateReq {
            store: None, instance_id: fg_inst.instance.id.clone(),
            rebind_class_id: Some("views.views".into()),
            param_values: None, filter_state: None, title_override: None,
            clear_title_override: None, upgrade_policy: None, pinned_class_version: None,
            apply_migrations: None, follows_selection_of: None, clear_follows_selection: None,
            link_bindings: None, expected_version: None,
        })
        .unwrap_err();
    assert!(reb_err.to_string().contains(ERR_VIEW_CLASS_BUILTIN), "{reb_err}");
    // Rebinding a projected-class instance to the forked Store class succeeds and attaches `instance_of`.
    let rebound = eng
        .instance_update(&owner, &ViewInstanceUpdateReq {
            store: None, instance_id: fg_inst.instance.id.clone(),
            rebind_class_id: Some("vc_my_glance".into()),
            param_values: None, filter_state: None, title_override: None,
            clear_title_override: None, upgrade_policy: None, pinned_class_version: None,
            apply_migrations: None, follows_selection_of: None, clear_follows_selection: None,
            link_bindings: None, expected_version: None,
        })
        .unwrap();
    assert_eq!(rebound.instance.class_id, "vc_my_glance");
    // Adopting an unmirrored `local:widgets` file via `class_save` (used by `ui_construct` graduation).
    let adopted = eng
        .class_save(&owner, &cfg, Some(&ui_dir), &base_save_req("local_note", "Adopted Note"))
        .unwrap();
    assert_eq!(adopted.record.owner, "human:owner");

    // 6. Stamp cache invalidation on new view file + plugin disable/ungrant + `views` cmd-override.
    std::thread::sleep(std::time::Duration::from_millis(15));
    std::fs::write(ext_d.join("ui/views/added.view.json"), mk_spec("added", "Added Later")).unwrap();
    assert!(list_all().iter().any(|r| r.class.id == "aaa_ext.added"));
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [{:?}]\n[plugins.views]\nui_dir = {:?}\ncmd = [\"/bin/true\"]\n[plugins.flywheel]\nenabled = false\n[plugins.aaa_ext]\ngrant_manifest = false\n",
            ext_d.display().to_string(),
            ui_dir.display().to_string(),
        ),
    )
    .unwrap();
    let after: std::collections::BTreeSet<String> =
        list_all().into_iter().map(|r| r.class.id).collect();
    assert!(!after.contains("flywheel.flywheel"));
    assert!(!after.contains("flywheel.glance"));
    assert!(!after.contains("aaa_ext.summary"));
    assert!(!after.contains("aaa_ext.frame_w"));
    assert!(!after.contains("views.views"), "cmd-overridden views loses imp.module@1");
    assert!(after.contains("vc_my_glance"), "forked user class survives source plugin disable");
}

#[test]
fn message_single_segment_view_tag_isolated_from_views_policy_queries_and_deletion() {
    let store = strict_views_store();
    let eng = ViewsEngine::new(store.clone());
    let cfg = ViewsConfig::default();
    let human = Caller::new("human:owner");
    let saved = eng
        .class_save(&human, &cfg, None, &base_save_req("ops_kpi", "Ops KPI"))
        .unwrap();
    let cid = saved.record.class.id.clone();

    let msg_ops = vec![
        CommitOp::PutNode {
            id: Some("msg-from-vops".into()),
            tags: vec!["message".into(), "view:v_ops_kpi".into()],
            owner: "human:owner".into(),
            body: json!({ "body": "Sent from promoted view", "class_id": cid }),
        },
        CommitOp::PutNode {
            id: Some("msg-from-slug".into()),
            tags: vec!["message".into(), "view:ops_kpi".into()],
            owner: "human:owner".into(),
            body: json!({ "body": "Sent from matching slug" }),
        },
        CommitOp::PutNode {
            id: Some("msg-from-chat".into()),
            tags: vec!["message".into(), "view:chat".into()],
            owner: "human:owner".into(),
            body: json!({ "body": "Sent from unrelated view" }),
        },
    ];
    ViewsPolicy::default()
        .validate_ops_on_store(store.as_ref(), "human:owner", &msg_ops)
        .expect("ViewsPolicy allows single-segment view:<slug> on message nodes");
    store.commit_as(&human, &[], &msg_ops).unwrap();

    for mid in ["msg-from-vops", "msg-from-slug", "msg-from-chat"] {
        let node = store.node_get(mid).unwrap().unwrap();
        assert!(!is_view_owned_data_node(&node, &cid));
    }
    let classes = eng.class_list(&ViewClassListReq::default()).unwrap();
    assert_eq!(classes.classes.len(), 1);
    assert_eq!(classes.classes[0].class.id, cid);
    let instances = eng.instance_list(&ViewInstanceListReq::default()).unwrap();
    assert!(instances.instances.is_empty());

    let plan = eng
        .class_delete_plan(
            &cfg,
            None,
            &ViewClassDeletePlanReq {
                store: None,
                class_id: cid.clone(),
                instance_policy: None,
                data_policy: Some(DataDeletionPolicy::PurgeNow),
                trash_ttl_ms: None,
            },
        )
        .unwrap();
    assert_eq!(plan.owned_data_summary.view_records, 0);
    assert_eq!(plan.cross_app_impact.tagged_node_count, 1);
    assert_eq!(plan.cross_app_impact.affected_tags, vec!["view:ops_kpi"]);
    let mut del = basic_delete_req(&cid, &plan.plan_hash);
    del.data_policy = Some(DataDeletionPolicy::PurgeNow);
    del.confirm_slug = Some("ops_kpi".into());
    eng.class_delete(&human, &cfg, None, &del).unwrap();

    // Shared message nodes are never deleted or tagged orphaned and keep their bodies/non-view
    // tags intact; deleted class's own `view:ops_kpi` tag is stripped cleanly while other views'
    // `view:*` tags stay untouched.
    let slug_msg = store.node_get("msg-from-slug").unwrap().unwrap();
    assert!(!slug_msg.deleted);
    assert_eq!(slug_msg.tags, vec!["message"]);
    assert_eq!(slug_msg.body, json!({ "body": "Sent from matching slug" }));
    for (mid, tag) in [("msg-from-vops", "view:v_ops_kpi"), ("msg-from-chat", "view:chat")] {
        let node = store.node_get(mid).unwrap().unwrap();
        assert!(!node.deleted, "deleting view class must never delete {mid}");
        assert!(node.has_tag("message") && node.has_tag(tag));
        assert!(!node.tags.iter().any(|t| t.starts_with("view_data_orphaned:")));
    }
}

#[test]
fn imp_doc_validation_rejects_broken_wire_shapes_and_reports_hints() {
    let store = strict_views_store();
    let agent = Caller::agent("builder").unwrap();
    let cfg = ViewsConfig::default();
    let eng = ViewsEngine::new(store.clone());
    let tags = vec![
        "view_record".to_string(),
        "view:class:vc_review-queue".to_string(),
        "view:collection:reviews".to_string(),
    ];
    let caps = ViewCapabilityManifest {
        capabilities: vec![
            "ui.read".into(),
            "state.read:view_record".into(),
            "state.read:view:class:vc_review-queue".into(),
            "state.read:view:collection:reviews".into(),
        ],
        reads: Some(tags.clone()),
        writes: Some(vec![]),
        tainted: None,
    };
    let broken = json!({
        "schemaVersion": 1,
        "id": "review-queue",
        "title": "Review Queue",
        "params": { "relation": "all" },
        "queries": {
            "items": {
                "kind": "nodes",
                "tags": tags,
                "limit": 100,
                "orderBy": { "field": "updated_at", "dir": "desc" }
            }
        },
        "capabilities": serde_json::to_value(&caps).unwrap(),
        "root": {
            "id": "root",
            "tag": "imp-stack",
            "children": [
                {
                    "id": "scope-filter",
                    "tag": "imp-select",
                    "bind": { "scope": "param", "key": "relation" },
                    "props": { "ariaLabel": "Filter reviews" }
                },
                {
                    "id": "total-badge",
                    "tag": "imp-badge",
                    "props": { "text": { "$op": "len", "args": [{ "$query": "items" }] } }
                },
                {
                    "id": "empty-state",
                    "tag": "imp-state-card",
                    "when": { "$op": "eq", "args": [{ "$op": "len", "args": [{ "$query": "items" }] }, 0] },
                    "props": { "kind": "empty", "heading": "Queue clear", "description": "Nothing pending." }
                },
                {
                    "id": "item-list",
                    "tag": "imp-stack",
                    "each": {
                        "source": { "$query": "items" },
                        "as": "row",
                        "key": { "$item": "row.id" },
                        "template": {
                            "id": "item-row",
                            "tag": "imp-stack",
                            "when": { "$op": "eq", "args": [{ "$param": "relation" }, "all"] },
                            "children": [
                                { "id": "item-link", "tag": "imp-markdown", "props": { "markdown": { "$item": "row.body.data.link_md" } } },
                                { "id": "item-status", "tag": "imp-badge", "props": { "text": { "$item": "row.body.data.status_label" } } }
                            ]
                        }
                    }
                }
            ]
        }
    });
    let rep = validate_standalone_payload(&broken, Some(ViewParadigm::ImpDocV1), MountMode::Widget, false);
    assert!(!rep.ok, "broken imp.doc@1 must be rejected");
    let paths: std::collections::BTreeSet<&str> = rep.diagnostics.iter().map(|d| d.path.as_str()).collect();
    for want in [
        "$.params.relation",
        "$.root.children[0].props.ariaLabel",
        "$.root.children[1].props.text",
        "$.root.children[2].when",
        "$.root.children[2].props.heading",
        "$.root.children[3].each.as",
        "$.root.children[3].each.key",
        "$.root.children[3].each.source",
        "$.root.children[3].each.template.when",
        "$.root.children[3].each.template.children[0].props.markdown",
        "$.root.children[3].each.template.children[1].props.text",
    ] {
        assert!(paths.contains(want), "missing diagnostic for {want}; got {paths:?}");
    }

    let mut req = base_save_req("review-queue", "Review Queue");
    req.paradigm = Some(ViewParadigm::ImpDocV1);
    req.capabilities = Some(caps);
    req.data_ownership = Some(DataOwnershipSpec::default());
    req.spec = broken.clone();
    let err = eng.class_save(&agent, &cfg, None, &req).expect_err("class_save must reject broken doc");
    let msg = format!("{err:?}");
    assert!(matches!(err, ViewsError::Invalid(_)), "{msg}");
    assert!(msg.contains("hint:") && msg.contains("more)"), "expected multi-error summary with hints: {msg}");

    let mut fixed = broken;
    fixed["params"] = json!({ "relation": { "default": "all", "url": true } });
    fixed["root"]["children"][0]["props"] = json!({ "aria-label": "Filter reviews" });
    fixed["root"]["children"][1]["props"] = json!({ "text": { "$fn": "count", "args": [{ "$ref": "query.items" }] } });
    fixed["root"]["children"][2]["when"] = json!({ "$fn": "eq", "args": [{ "$fn": "count", "args": [{ "$ref": "query.items" }] }, 0] });
    fixed["root"]["children"][2]["props"] = json!({ "kind": "empty", "title": "Queue clear", "description": "Nothing pending." });
    fixed["root"]["children"][3]["each"] = json!({
        "source": { "$ref": "query.items" },
        "key": "id",
        "template": {
            "id": "item-row",
            "tag": "imp-stack",
            "when": {
                "$fn": "or",
                "args": [
                    { "$fn": "eq", "args": [{ "$ref": "param.relation" }, "all"] },
                    { "$fn": "eq", "args": [{ "$ref": "param.relation" }, { "$ref": "item.body.data.relation" }] }
                ]
            },
            "children": [
                { "id": "item-link", "tag": "imp-markdown", "props": { "markdown": { "$ref": "item.body.data.link_md" } } },
                { "id": "item-status", "tag": "imp-badge", "props": { "text": { "$ref": "item.body.data.status_label" } } }
            ]
        }
    });
    req.spec = fixed.clone();
    assert!(eng.class_save(&agent, &cfg, None, &req).is_ok());

    type DocEdit = fn(&mut Value);
    let cases: &[(&str, DocEdit)] = &[
        ("bare_form", |d| d["form"] = json!({ "x": "1" })),
        ("non_str_param", |d| d["params"]["relation"] = json!({ "default": 3 })),
        ("extra_param", |d| d["params"]["relation"] = json!({ "default": "all", "type": "string" })),
        ("literal_when", |d| d["root"]["children"][2]["when"] = json!(true)),
        ("undeclared_query", |d| d["root"]["children"][1]["props"]["text"] = json!({ "$ref": "query.nope" })),
        ("query_rows", |d| d["root"]["children"][1]["props"]["text"] = json!({ "$ref": "query.items.rows" })),
        ("undeclared_param", |d| d["root"]["children"][1]["props"]["text"] = json!({ "$ref": "param.nope" })),
        ("item_outside_each", |d| d["root"]["children"][1]["props"]["text"] = json!({ "$ref": "item.id" })),
        ("md_content", |d| d["root"]["children"][3]["each"]["template"]["children"][0]["props"] = json!({ "content": "x" })),
        ("btn_imp_click", |d| d["root"]["children"].as_array_mut().unwrap().push(json!({ "id": "b", "tag": "imp-button", "on": { "imp-click": { "command": "q.run" } } }))),
        ("bad_skeleton", |d| d["root"]["skeleton"] = json!("true")),
        ("bad_url_prop", |d| d["root"]["children"].as_array_mut().unwrap().push(json!({ "id": "b", "tag": "imp-button", "props": { "href": "javascript:alert(1)" } }))),
        ("missing_reads", |d| d["capabilities"]["reads"] = json!(["view_record"])),
        ("bad_order_by", |d| d["queries"]["items"]["orderBy"] = json!({ "field": "created_at", "dir": "desc" })),
        ("bad_query_kind", |d| d["queries"]["items"] = json!({ "kind": "events", "limit": 10 })),
        ("bad_bind_debounce", |d| d["root"]["children"][0]["bind"]["debounceMs"] = json!(-5)),
    ];
    for (name, edit) in cases {
        let mut d = fixed.clone();
        edit(&mut d);
        let r = validate_standalone_payload(&d, Some(ViewParadigm::ImpDocV1), MountMode::Widget, false);
        assert!(!r.ok, "expected {name} to fail");
    }
}

#[test]
fn injected_ui_manifest_validator_governs_view_spec_save_and_standalone_validate() {
    use impromptu_core::pkg::{PkgError, PkgErrorCode, TrustRing, UiBlockSpec, UiManifestValidator, UiPageSpec};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct RecordingValidator {
        calls: AtomicUsize,
        reject: bool,
    }

    impl UiManifestValidator for RecordingValidator {
        fn validate_ui_blocks(
            &self,
            _namespace: &str,
            _ring: TrustRing,
            _raw_plugin_toml: &str,
        ) -> Result<Vec<UiBlockSpec>, PkgError> {
            Ok(Vec::new())
        }

        fn validate_ui_pages(
            &self,
            _namespace: &str,
            _ring: TrustRing,
            _raw_plugin_toml: &str,
        ) -> Result<Vec<UiPageSpec>, PkgError> {
            Ok(Vec::new())
        }

        fn validate_view_spec(&self, _spec: &Value) -> Result<(), PkgError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.reject {
                Err(PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    "$.atoms",
                    "injected validator rejected ViewSpec",
                ))
            } else {
                Ok(())
            }
        }
    }

    let store = strict_views_store();
    let human = Caller::new("human:alice");
    seed_shared_nodes(&store, &human);

    let accept_v = Arc::new(RecordingValidator {
        calls: AtomicUsize::new(0),
        reject: false,
    });
    let eng = ViewsEngine::new(store.clone())
        .with_ui_validator(Arc::clone(&accept_v) as Arc<dyn UiManifestValidator>);
    let saved = eng
        .class_save(
            &human,
            &ViewsConfig::default(),
            None,
            &base_save_req("injected_ok", "Injected OK"),
        )
        .expect("injected validator accepts ViewSpec");
    assert_eq!(saved.record.class.id, "vc_injected_ok");
    assert_eq!(accept_v.calls.load(Ordering::SeqCst), 1);

    let reject_v = Arc::new(RecordingValidator {
        calls: AtomicUsize::new(0),
        reject: true,
    });
    let eng_reject = ViewsEngine::new(store.clone())
        .with_ui_validator(Arc::clone(&reject_v) as Arc<dyn UiManifestValidator>);
    let err = eng_reject
        .class_save(
            &human,
            &ViewsConfig::default(),
            None,
            &base_save_req("injected_bad", "Injected Bad"),
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("injected validator rejected ViewSpec"),
        "unexpected err: {err}"
    );
    assert_eq!(reject_v.calls.load(Ordering::SeqCst), 1);

    let rep = validate_standalone_payload_with_validator(
        &sample_view_spec("Standalone"),
        Some(ViewParadigm::ImpViewV1),
        MountMode::Widget,
        false,
        Some(reject_v.as_ref()),
    );
    assert!(!rep.ok);
    assert_eq!(reject_v.calls.load(Ordering::SeqCst), 2);

    let plugin = Views::new(store.clone(), human.clone(), ViewsConfig::default())
        .with_ui_validator(Arc::clone(&accept_v) as Arc<dyn UiManifestValidator>);
    assert!(plugin.slot().ui_validator().is_some());

    // P1.1 regression: injected validator path must preserve implicit `"primary"` store_id
    // tracking on sources omitting `store_id` so multi-store federation badge and write
    // prohibitions cannot be bypassed.
    let mut fed_req = base_save_req("injected_fed", "Injected Fed");
    fed_req.capabilities = Some(
        serde_json::from_value(json!({
            "reads": ["state.read:race", "state.read:note"],
            "writes": ["state.write:note"]
        }))
        .unwrap(),
    );
    fed_req.data_ownership = Some(
        serde_json::from_value(json!({
            "shared_reads": [
                { "store_id": "secondary", "kind": "nodes", "tags": ["note"] }
            ]
        }))
        .unwrap(),
    );
    fed_req.spec = json!({
        "v": 1,
        "title": "Federated",
        "sources": {
            "a": { "capability": "state.read:race", "read": { "Nodes": { "tags": ["race"], "limit": 10 } } },
            "b": { "store_id": "secondary", "capability": "state.read:note", "read": { "Nodes": { "tags": ["note"], "limit": 10 } } }
        },
        "capabilities": ["ui.read", "state.read:race", "state.read:note", "state.write:note"],
        "actions": {
            "save": { "label": "Save", "target": "views.record_save", "capability": "state.write:note", "door": "two_way" }
        },
        "atoms": [{ "kind": "button", "label": "Save", "action_id": "save" }]
    });
    fed_req.federated_store_badge = None;
    let badge_err = eng
        .class_save(&human, &ViewsConfig::default(), None, &fed_req)
        .unwrap_err()
        .to_string();
    assert!(
        badge_err.contains("missing_federated_store_badge"),
        "expected missing_federated_store_badge, got: {badge_err}"
    );
    fed_req.federated_store_badge = Some(true);
    let write_err = eng
        .class_save(&human, &ViewsConfig::default(), None, &fed_req)
        .unwrap_err()
        .to_string();
    assert!(
        write_err.contains("cross_store_mutation"),
        "expected cross_store_mutation, got: {write_err}"
    );
}

