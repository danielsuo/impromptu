//! Focused Views M3 integration tests (`specs/views.md` 9 M3):
//! - unified `follows_selection` + `link_bindings` cycle rejection and principal-scoped
//!   `view_instance_select` isolation;
//! - schema-validated `view_annotation`, `view_saved_filter`, and server-materialized `view_rollup`
//!   CRUD, CAS, Ring 3b/tainted `E_TAINT_BLOCKED`, and class-delete cleanup/restore leaving
//!   `shared_reads` untouched;
//! - Store-first budgeted `owns_trigger` cron ingestion: multi-client attachment wake/sleep,
//!   lease-expiry auto-sleep via `recover()`, soft-close pause/restore, force-close reap,
//!   unmanaged trigger protection, and deterministic crash-journal / expired-trash reap;
//! - `param_migrations` (`rename`, `set_default`, `drop`, `map_value`), automatic LKG pinning,
//!   `apply_migrations` upgrade, atomic `rebind_class_id`, and staged capability-widening hold,
//!   diff, offline `E_OFFLINE_ONE_WAY`, agent veto, reject, and human approval.

use impromptu_core::state::{
    Caller, Handle, NodeKind, NodePutReq, NodeSchema, StoreBackend, TypedNode,
};
use impromptu_store::{
    GraphSchemaRegistry, MemoryBackend, ProtectedWrites, ProtectedWritesRules, Store, StoreHooks,
};
use impromptu_views::*;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use tempfile::TempDir;

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().expect("json object").clone()
}

fn strict_store() -> Arc<Store> {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mut reg = GraphSchemaRegistry::new()
        .with_enforce_registered_schemas(true)
        .with_require_non_empty_edge_kinds(true);
    for kind in ["task", "message", "workbench", "cron_trigger"] {
        reg.register_node(NodeSchema::new(NodeKind::new(kind).unwrap()))
            .unwrap();
    }
    register_views_graph_schemas(&mut reg).unwrap();
    let pw = ProtectedWrites::default()
        .with_rules(ProtectedWritesRules {
            mutable_tag_prefixes: vec!["view:".into(), "view_data_orphaned:".into()],
            ..Default::default()
        })
        .with_schema_registry(reg);
    let hooks = StoreHooks::with_default_policy("views-m3-test", Arc::clone(&backend), pw).unwrap();
    Arc::new(Store::from_backend(backend).with_hooks(hooks))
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

fn sample_spec(title: &str) -> Value {
    json!({
        "v": 1,
        "id": "m3_pulse",
        "title": title,
        "layout": "stack",
        "sources": {
            "tasks": { "read": { "Nodes": { "tags": ["task"], "limit": 50 } } }
        },
        "atoms": [{
            "kind": "metric_chip",
            "source": "tasks",
            "agg": "count",
            "label": "Tasks",
            "unit": "tasks",
            "explain": "Bounded count of task nodes.",
            "empty_label": "No tasks"
        }]
    })
}

fn base_class_req(slug: &str) -> ViewClassSaveReq {
    ViewClassSaveReq {
        store: None,
        slug: slug.into(),
        title: format!("Class {slug}"),
        description: None,
        icon: None,
        origin: Some(ViewOrigin::User),
        plugin: None,
        paradigm: Some(ViewParadigm::ImpViewV1),
        spec: sample_spec(slug),
        params_schema: Some(BTreeMap::from([
            (
                "status_filter".into(),
                ViewParamDef {
                    param_type: ParamType::String,
                    default: Some(json!("open")),
                    required: Some(false),
                    enum_values: Some(vec![json!("open"), json!("blocked"), json!("done")]),
                    min: None,
                    max: None,
                    url: None,
                    label: None,
                    description: None,
                },
            ),
            (
                "tier".into(),
                ViewParamDef {
                    param_type: ParamType::Number,
                    default: Some(json!(1)),
                    required: Some(false),
                    enum_values: Some(vec![json!(1), json!(2)]),
                    min: None,
                    max: None,
                    url: None,
                    label: None,
                    description: None,
                },
            ),
        ])),
        param_migrations: None,
        capabilities: None,
        data_ownership: Some(DataOwnershipSpec {
            shared_reads: vec![shared_tag("task"), shared_tag("message")],
            owned_data: Some(OwnedDataSpec {
                annotations_enabled: Some(true),
                saved_filters_enabled: Some(true),
                rollups_enabled: Some(true),
                ..Default::default()
            }),
            ephemeral_keys: None,
        }),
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

fn inst_req(class_id: &str, scope: WorkbenchScope) -> ViewInstanceCreateReq {
    ViewInstanceCreateReq {
        store: None,
        class_id: class_id.into(),
        clone_from_instance_id: None,
        block_id: None,
        title_override: None,
        upgrade_policy: None,
        pinned_class_version: None,
        surface: Some(ViewSurface::Grid),
        workbench_id: "ws-m3".into(),
        workbench_scope: Some(scope),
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

fn empty_update(instance_id: &str) -> ViewInstanceUpdateReq {
    ViewInstanceUpdateReq {
        store: None,
        instance_id: instance_id.into(),
        title_override: None,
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
    }
}

fn seed_shared(store: &Store, owner: &Caller) -> Vec<(String, u64, Value)> {
    let rows = [
        ("task-1", vec!["task".into()], json!({ "status": "open", "points": 2 })),
        ("task-2", vec!["task".into()], json!({ "status": "open", "points": 6 })),
        ("task-3", vec!["task".into()], json!({ "status": "blocked", "points": 4 })),
        ("msg-1", vec!["message".into()], json!({ "body": "keep me" })),
    ];
    rows.into_iter()
        .map(|(id, tags, body)| {
            let n = store
                .node_put(
                    owner,
                    NodePutReq {
                        id: Some(id.into()),
                        tags,
                        body,
                        expected_version: None,
                    },
                )
                .unwrap();
            (n.id, n.version, n.body)
        })
        .collect()
}

fn assert_shared_intact(store: &Store, snap: &[(String, u64, Value)]) {
    for (id, ver, body) in snap {
        let n = store
            .node_get(id)
            .unwrap()
            .unwrap_or_else(|| panic!("shared node {id} missing"));
        assert_eq!(n.version, *ver, "shared node {id} version changed");
        assert_eq!(&n.body, body, "shared node {id} body changed");
    }
}

fn default_budget() -> ViewTriggerBudget {
    ViewTriggerBudget {
        min_interval_ms: 60_000,
        max_runs_per_day: 24,
        max_tokens_per_run: 0,
    }
}

#[test]
fn m3_cross_view_selection_and_combined_link_cycle_rejection() {
    let store = strict_store();
    let eng = ViewsEngine::new(store.clone());
    let cfg = ViewsConfig::default();
    let alice = Caller::new("human:alice");
    let bob = Caller::new("human:bob");

    let cls = eng.class_save(&alice, &cfg, None, &base_class_req("link-hub")).unwrap();
    let cid = cls.record.class.id;

    let a = eng.instance_create(&alice, &inst_req(&cid, WorkbenchScope::Shared)).unwrap();
    let mut b_req = inst_req(&cid, WorkbenchScope::Shared);
    b_req.follows_selection_of = Some(a.instance.id.clone());
    let b = eng.instance_create(&alice, &b_req).unwrap();
    assert_eq!(b.follows_selection_of.as_deref(), Some(a.instance.id.as_str()));

    let mut c_req = inst_req(&cid, WorkbenchScope::Shared);
    c_req.link_bindings = Some(vec![ParamLinkBinding {
        from_instance: Some(b.instance.id.clone()),
        source_key: "status_filter".into(),
        target_instance: None,
        target_param: "status_filter".into(),
    }]);
    let c = eng.instance_create(&alice, &c_req).unwrap();

    // Self-loop, direct follows_selection cycle, and mixed 3-hop (A -> B -> C -> A) cycle.
    for (target, follow, bindings) in [
        (&a.instance.id, Some(a.instance.id.clone()), None),
        (&a.instance.id, Some(b.instance.id.clone()), None),
        (&a.instance.id, Some(c.instance.id.clone()), None),
        (
            &c.instance.id,
            None,
            Some(vec![
                ParamLinkBinding {
                    from_instance: Some(b.instance.id.clone()),
                    source_key: "status_filter".into(),
                    target_instance: None,
                    target_param: "status_filter".into(),
                },
                ParamLinkBinding {
                    from_instance: None,
                    source_key: "status_filter".into(),
                    target_instance: Some(a.instance.id.clone()),
                    target_param: "status_filter".into(),
                },
            ]),
        ),
    ] {
        let mut upd = empty_update(target);
        upd.follows_selection_of = follow;
        upd.link_bindings = bindings;
        let err = eng.instance_update(&alice, &upd).unwrap_err();
        assert!(
            matches!(&err, ViewsError::Invalid(m) if m.contains(ERR_VIEW_LINK_CYCLE)),
            "expected {ERR_VIEW_LINK_CYCLE}, got {err:?}"
        );
    }

    // Principal-scoped selection does not clobber across humans on a shared instance.
    let sel_a = eng
        .instance_select(
            &alice,
            &ViewInstanceSelectReq {
                store: None,
                instance_id: a.instance.id.clone(),
                selection: vec![FrameSelectionRef {
                    id: "task-1".into(),
                    kind: Some("task".into()),
                    label: None,
                    field: Some("status_filter".into()),
                    value: Some(json!("open")),
                }],
                clear: None,
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(sel_a.follower_instance_ids, vec![b.instance.id.clone()]);
    assert_eq!(sel_a.principal, alice.principal);

    let sel_b = eng
        .instance_select(
            &bob,
            &ViewInstanceSelectReq {
                store: None,
                instance_id: a.instance.id.clone(),
                selection: vec![FrameSelectionRef {
                    id: "task-3".into(),
                    kind: None,
                    label: None,
                    field: None,
                    value: None,
                }],
                clear: None,
                expected_version: None,
            },
        )
        .unwrap();
    let map = sel_b.record.instance.selection.as_ref().unwrap();
    assert_eq!(map[&alice.principal][0].id, "task-1");
    assert_eq!(map[&bob.principal][0].id, "task-3");

    let cleared = eng
        .instance_select(
            &alice,
            &ViewInstanceSelectReq {
                store: None,
                instance_id: a.instance.id.clone(),
                selection: vec![],
                clear: Some(true),
                expected_version: None,
            },
        )
        .unwrap();
    let map_after = cleared.record.instance.selection.as_ref().unwrap();
    assert!(!map_after.contains_key(&alice.principal));
    assert_eq!(map_after[&bob.principal][0].id, "task-3");

    // Bounds, proto-key, and personal-instance isolation.
    let too_many: Vec<FrameSelectionRef> = (0..=MAX_SELECTION_REFS)
        .map(|i| FrameSelectionRef {
            id: format!("id-{i}"),
            kind: None,
            label: None,
            field: None,
            value: None,
        })
        .collect();
    assert!(matches!(
        eng.instance_select(
            &alice,
            &ViewInstanceSelectReq {
                store: None,
                instance_id: a.instance.id.clone(),
                selection: too_many,
                clear: None,
                expected_version: None,
            },
        ),
        Err(ViewsError::Invalid(_))
    ));
    assert!(matches!(
        eng.instance_select(
            &alice,
            &ViewInstanceSelectReq {
                store: None,
                instance_id: a.instance.id,
                selection: vec![FrameSelectionRef {
                    id: "__proto__".into(),
                    kind: None,
                    label: None,
                    field: None,
                    value: None,
                }],
                clear: None,
                expected_version: None,
            },
        ),
        Err(ViewsError::Invalid(_))
    ));
    let priv_inst = eng.instance_create(&alice, &inst_req(&cid, WorkbenchScope::Personal)).unwrap();
    assert!(matches!(
        eng.instance_select(
            &bob,
            &ViewInstanceSelectReq {
                store: None,
                instance_id: priv_inst.instance.id,
                selection: vec![FrameSelectionRef {
                    id: "task-1".into(),
                    kind: None,
                    label: None,
                    field: None,
                    value: None,
                }],
                clear: None,
                expected_version: None,
            },
        ),
        Err(ViewsError::Forbidden(_))
    ));
}

#[test]
fn m3_overlays_crud_cas_materialization_taint_and_delete_cleanup() {
    let store = strict_store();
    let eng = ViewsEngine::new(store.clone());
    let cfg = ViewsConfig::default();
    let owner = Caller::new("human:owner");
    let shared = seed_shared(&store, &owner);
    let tmp = TempDir::new().unwrap();

    let cls = eng.class_save(&owner, &cfg, Some(tmp.path()), &base_class_req("ov-hub")).unwrap();
    let cid = cls.record.class.id;
    let inst = eng.instance_create(&owner, &inst_req(&cid, WorkbenchScope::Personal)).unwrap();
    let iid = inst.instance.id;

    // 1. view_annotation CRUD + edges + CAS + missing target.
    assert!(matches!(
        eng.annotation_save(
            &owner,
            &ViewAnnotationSaveReq {
                store: None,
                class_id: cid.clone(),
                instance_id: Some(iid.clone()),
                annotation_id: None,
                target_id: "missing-node".into(),
                note: Some("x".into()),
                starred: Some(true),
                labels: None,
                expected_version: None,
            },
        ),
        Err(ViewsError::NotFound(_))
    ));
    let ann = eng
        .annotation_save(
            &owner,
            &ViewAnnotationSaveReq {
                store: None,
                class_id: cid.clone(),
                instance_id: Some(iid.clone()),
                annotation_id: None,
                target_id: "task-1".into(),
                note: Some("first".into()),
                starred: Some(true),
                labels: Some(vec!["p1".into()]),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(ann.created);
    let aid = ann.item.annotation.id.clone();
    let ann_edges = store
        .edge_list_kind(Some(&aid), None, Some(EDGE_KIND_ANNOTATES))
        .unwrap();
    assert_eq!(ann_edges.len(), 1);
    assert_eq!(ann_edges[0].dst, Handle::Node("task-1".into()).to_string());
    assert_eq!(
        store.edge_list_kind(Some(&aid), None, Some(EDGE_KIND_OWNED_BY_CLASS)).unwrap().len(),
        1
    );
    let ann_v2 = eng
        .annotation_save(
            &owner,
            &ViewAnnotationSaveReq {
                store: None,
                class_id: cid.clone(),
                instance_id: Some(iid.clone()),
                annotation_id: Some(aid.clone()),
                target_id: "task-1".into(),
                note: Some("updated".into()),
                starred: Some(true),
                labels: None,
                expected_version: Some(ann.item.node_version),
            },
        )
        .unwrap();
    assert!(!ann_v2.created);
    assert!(matches!(
        eng.annotation_save(
            &owner,
            &ViewAnnotationSaveReq {
                store: None,
                class_id: cid.clone(),
                instance_id: Some(iid.clone()),
                annotation_id: Some(aid.clone()),
                target_id: "task-1".into(),
                note: Some("stale".into()),
                starred: Some(false),
                labels: None,
                expected_version: Some(ann.item.node_version),
            },
        ),
        Err(ViewsError::Conflict(_))
    ));
    let ann_list = eng
        .annotation_list(&ViewAnnotationListReq {
            store: None,
            class_id: cid.clone(),
            instance_id: Some(iid.clone()),
            target_id: Some("task-1".into()),
            starred_only: Some(true),
            include_orphaned: None,
            limit: None,
        })
        .unwrap();
    assert_eq!(ann_list.annotations.len(), 1);
    assert_eq!(ann_list.annotations[0].annotation.note.as_deref(), Some("updated"));
    assert!(matches!(
        eng.annotation_save(
            &Caller::new("human:bob"),
            &ViewAnnotationSaveReq {
                store: None,
                class_id: cid.clone(),
                instance_id: None,
                annotation_id: Some(aid.clone()),
                target_id: "task-1".into(),
                note: Some("hijack".into()),
                starred: None,
                labels: None,
                expected_version: None,
            },
        ),
        Err(ViewsError::Forbidden(_))
    ));
    assert!(matches!(
        eng.annotation_delete(
            &Caller::new("human:bob"),
            &ViewAnnotationDeleteReq {
                store: None,
                class_id: cid.clone(),
                annotation_id: aid.clone(),
                expected_version: None,
            },
        ),
        Err(ViewsError::Forbidden(_))
    ));

    // 2. view_saved_filter schema validation (including numeric enum) + CRUD.
    assert!(matches!(
        eng.saved_filter_save(
            &owner,
            &ViewSavedFilterSaveReq {
                store: None,
                class_id: cid.clone(),
                instance_id: Some(iid.clone()),
                filter_id: None,
                name: "Bad tier".into(),
                filters: obj(json!({ "status": "open" })),
                param_values: Some(obj(json!({ "tier": 99 }))),
                pinned: None,
                expected_version: None,
            },
        ),
        Err(ViewsError::Invalid(_))
    ));
    let sf = eng
        .saved_filter_save(
            &owner,
            &ViewSavedFilterSaveReq {
                store: None,
                class_id: cid.clone(),
                instance_id: Some(iid.clone()),
                filter_id: None,
                name: "Open T2".into(),
                filters: obj(json!({ "status": "open" })),
                param_values: Some(obj(json!({ "status_filter": "open", "tier": 2 }))),
                pinned: Some(true),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(sf.created);
    let sf_temp = eng
        .saved_filter_save(
            &owner,
            &ViewSavedFilterSaveReq {
                store: None,
                class_id: cid.clone(),
                instance_id: None,
                filter_id: None,
                name: "Temp".into(),
                filters: obj(json!({})),
                param_values: None,
                pinned: None,
                expected_version: None,
            },
        )
        .unwrap();
    assert!(
        eng.saved_filter_delete(
            &owner,
            &ViewSavedFilterDeleteReq {
                store: None,
                class_id: cid.clone(),
                filter_id: sf_temp.item.saved_filter.id,
                expected_version: Some(sf_temp.item.node_version),
            },
        )
        .unwrap()
        .deleted
    );

    // 3. view_rollup server-side materialization (count/sum/avg/min/max/pct) + row cap.
    let sq = RollupSourceQuery {
        tags: vec!["task".into()],
        any_tags: None,
        exclude_tags: None,
        owner: None,
        group_by: Some("status".into()),
        bucket_ms: None,
        limit: 50,
        metrics: vec![
            RollupMetricSpec { id: "cnt".into(), agg: RollupAgg::Count, path: None, match_value: None, unit: None },
            RollupMetricSpec { id: "sum_p".into(), agg: RollupAgg::Sum, path: Some("points".into()), match_value: None, unit: None },
            RollupMetricSpec { id: "avg_p".into(), agg: RollupAgg::Avg, path: Some("points".into()), match_value: None, unit: None },
            RollupMetricSpec { id: "min_p".into(), agg: RollupAgg::Min, path: Some("points".into()), match_value: None, unit: None },
            RollupMetricSpec { id: "max_p".into(), agg: RollupAgg::Max, path: Some("points".into()), match_value: None, unit: None },
            RollupMetricSpec { id: "pct_6".into(), agg: RollupAgg::Pct, path: Some("points".into()), match_value: Some(json!(6)), unit: None },
        ],
    };
    let rol = eng
        .rollup_save(
            &owner,
            &ViewRollupSaveReq {
                store: None,
                class_id: cid.clone(),
                instance_id: None,
                rollup_id: None,
                name: "by_status".into(),
                source_query: sq.clone(),
                grain: Some("status".into()),
                rows: None,
                source_uri: None,
                etag: None,
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(rol.item.rollup.source_row_count, 3);
    assert_eq!(rol.item.rollup.rows.len(), 2);
    let open_row = rol
        .item
        .rollup
        .rows
        .iter()
        .find(|r| r.get("cnt") == Some(&json!(2)))
        .expect("open group row");
    assert_eq!(open_row.get("sum_p"), Some(&json!(8)));
    assert_eq!(open_row.get("avg_p"), Some(&json!(4)));
    assert_eq!(open_row.get("min_p"), Some(&json!(2)));
    assert_eq!(open_row.get("max_p"), Some(&json!(6)));
    assert_eq!(open_row.get("pct_6"), Some(&json!(50)));

    assert!(matches!(
        eng.rollup_save(
            &owner,
            &ViewRollupSaveReq {
                store: None,
                class_id: cid.clone(),
                instance_id: None,
                rollup_id: None,
                name: "too_big".into(),
                source_query: sq.clone(),
                grain: None,
                rows: Some(vec![Map::new(); MAX_ROLLUP_ROWS + 1]),
                source_uri: None,
                etag: None,
                expected_version: None,
            },
        ),
        Err(ViewsError::Invalid(_))
    ));

    // Disabled flags rejected.
    let mut off_req = base_class_req("ov-off");
    off_req.data_ownership = Some(DataOwnershipSpec {
        shared_reads: vec![shared_tag("task")],
        owned_data: Some(OwnedDataSpec {
            annotations_enabled: Some(false),
            saved_filters_enabled: Some(false),
            rollups_enabled: Some(false),
            ..Default::default()
        }),
        ephemeral_keys: None,
    });
    let off_cid = eng.class_save(&owner, &cfg, None, &off_req).unwrap().record.class.id;
    assert!(matches!(
        eng.rollup_save(
            &owner,
            &ViewRollupSaveReq {
                store: None,
                class_id: off_cid,
                instance_id: None,
                rollup_id: None,
                name: "no".into(),
                source_query: sq.clone(),
                grain: None,
                rows: None,
                source_uri: None,
                etag: None,
                expected_version: None,
            },
        ),
        Err(ViewsError::Invalid(_))
    ));

    // 4. Ring 3b / tainted class rejects overlays and triggers with E_TAINT_BLOCKED.
    let mut t_req = base_class_req("ov-tainted");
    t_req.tainted = Some(true);
    t_req.data_ownership = Some(DataOwnershipSpec {
        shared_reads: vec![shared_tag("task")],
        owned_data: None,
        ephemeral_keys: None,
    });
    let t_cid = eng.class_save(&owner, &cfg, None, &t_req).unwrap().record.class.id;
    let t_inst = eng.instance_create(&owner, &inst_req(&t_cid, WorkbenchScope::Personal)).unwrap();
    let assert_tainted = |err: ViewsError| {
        assert!(
            matches!(&err, ViewsError::Forbidden(m) if m.contains(ERR_TAINT_BLOCKED)),
            "expected {ERR_TAINT_BLOCKED}, got {err:?}"
        );
    };
    assert_tainted(
        eng.annotation_save(
            &owner,
            &ViewAnnotationSaveReq {
                store: None,
                class_id: t_cid.clone(),
                instance_id: None,
                annotation_id: None,
                target_id: "task-1".into(),
                note: Some("no".into()),
                starred: None,
                labels: None,
                expected_version: None,
            },
        )
        .unwrap_err(),
    );
    assert_tainted(
        eng.saved_filter_save(
            &owner,
            &ViewSavedFilterSaveReq {
                store: None,
                class_id: t_cid.clone(),
                instance_id: None,
                filter_id: None,
                name: "no".into(),
                filters: Map::new(),
                param_values: None,
                pinned: None,
                expected_version: None,
            },
        )
        .unwrap_err(),
    );
    assert_tainted(
        eng.rollup_save(
            &owner,
            &ViewRollupSaveReq {
                store: None,
                class_id: t_cid.clone(),
                instance_id: None,
                rollup_id: None,
                name: "no".into(),
                source_query: sq,
                grain: None,
                rows: None,
                source_uri: None,
                etag: None,
                expected_version: None,
            },
        )
        .unwrap_err(),
    );
    assert_tainted(
        eng.trigger_save(
            &owner,
            &ViewTriggerSaveReq {
                store: None,
                class_id: t_cid,
                instance_id: None,
                name: "bad".into(),
                tenant_id: None,
                every_secs: Some(120),
                cron: None,
                prompt: None,
                cmd: None,
                budget: default_budget(),
                keep_alive_detached: None,
                paused: None,
                source_uri: None,
                etag: None,
                as_of_ms: None,
                expected_version: None,
            },
        )
        .unwrap_err(),
    );
    assert_tainted(
        eng.trigger_presence(
            &owner,
            &ViewTriggerPresenceReq {
                store: None,
                instance_id: t_inst.instance.id,
                client_id: "tab_1".into(),
                subscribed: true,
                lease_ttl_ms: None,
                now_ms: None,
            },
        )
        .unwrap_err(),
    );

    // 5. trash_then_purge -> restore -> purge_now leaves shared_reads untouched.
    let plan = eng
        .class_delete_plan(
            &cfg,
            Some(tmp.path()),
            &ViewClassDeletePlanReq {
                store: None,
                class_id: cid.clone(),
                instance_policy: Some(InstanceDeletionPolicy::CascadeRemove),
                data_policy: Some(DataDeletionPolicy::TrashThenPurge),
                trash_ttl_ms: None,
            },
        )
        .unwrap();
    assert_eq!(plan.owned_data_summary.view_annotations, 1);
    assert_eq!(plan.owned_data_summary.view_saved_filters, 1);
    assert_eq!(plan.owned_data_summary.view_rollups, 1);
    let trashed = eng
        .class_delete(
            &owner,
            &cfg,
            Some(tmp.path()),
            &ViewClassDeleteReq {
                store: None,
                class_id: cid.clone(),
                plan_hash: plan.plan_hash,
                instance_policy: Some(InstanceDeletionPolicy::CascadeRemove),
                data_policy: Some(DataDeletionPolicy::TrashThenPurge),
                confirm_slug: None,
                trash_ttl_ms: None,
                include_other_principals: None,
                offline: None,
                tainted: None,
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(trashed.trashed_owned_node_ids.len(), 3);
    let restored = eng
        .class_restore(
            &owner,
            &cfg,
            Some(tmp.path()),
            &ViewClassRestoreReq {
                store: None,
                class_id: cid.clone(),
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(restored.restored_owned_node_ids.len(), 3);

    let p2 = eng
        .class_delete_plan(
            &cfg,
            Some(tmp.path()),
            &ViewClassDeletePlanReq {
                store: None,
                class_id: cid.clone(),
                instance_policy: Some(InstanceDeletionPolicy::CascadeRemove),
                data_policy: Some(DataDeletionPolicy::PurgeNow),
                trash_ttl_ms: None,
            },
        )
        .unwrap();
    let purged = eng
        .class_delete(
            &owner,
            &cfg,
            Some(tmp.path()),
            &ViewClassDeleteReq {
                store: None,
                class_id: cid,
                plan_hash: p2.plan_hash,
                instance_policy: Some(InstanceDeletionPolicy::CascadeRemove),
                data_policy: Some(DataDeletionPolicy::PurgeNow),
                confirm_slug: Some("ov-hub".into()),
                trash_ttl_ms: None,
                include_other_principals: None,
                offline: None,
                tainted: None,
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(purged.purged_owned_node_ids.len(), 3);
    assert!(store.node_get(&aid).unwrap().is_none());
    assert!(store.node_get(&sf.item.saved_filter.id).unwrap().is_none());
    assert!(store.node_get(&rol.item.rollup.id).unwrap().is_none());
    assert_shared_intact(&store, &shared);
}

#[test]
fn m3_owns_trigger_budget_auto_sleep_multi_client_soft_close_and_crash_reap() {
    let store = strict_store();
    let eng = ViewsEngine::new(store.clone());
    let cfg = ViewsConfig::default();
    let owner = Caller::new("human:owner");
    let agent = Caller::agent("worker-1").unwrap();
    let shared = seed_shared(&store, &owner);
    let tmp = TempDir::new().unwrap();

    let cid = eng
        .class_save(&owner, &cfg, Some(tmp.path()), &base_class_req("trg-hub"))
        .unwrap()
        .record
        .class
        .id;
    let i1 = eng.instance_create(&owner, &inst_req(&cid, WorkbenchScope::Personal)).unwrap();
    let i2 = eng.instance_create(&owner, &inst_req(&cid, WorkbenchScope::Personal)).unwrap();

    let mk_trg = |name: &str, iid: Option<String>| ViewTriggerSaveReq {
        store: None,
        class_id: cid.clone(),
        instance_id: iid,
        name: name.into(),
        tenant_id: None,
        every_secs: Some(120),
        cron: None,
        prompt: None,
        cmd: None,
        budget: default_budget(),
        keep_alive_detached: None,
        paused: None,
        source_uri: Some("https://example.invalid/feed".into()),
        etag: None,
        as_of_ms: None,
        expected_version: None,
    };

    // Budget & privilege guards.
    let mut too_fast = mk_trg("fast", None);
    too_fast.every_secs = Some(10);
    assert!(matches!(eng.trigger_save(&owner, &too_fast), Err(ViewsError::Invalid(_))));

    let mut zero_tok_prompt = mk_trg("prompted", None);
    zero_tok_prompt.prompt = Some("summarize".into());
    assert!(matches!(eng.trigger_save(&owner, &zero_tok_prompt), Err(ViewsError::Invalid(_))));

    let mut ambig = mk_trg("ambig", None);
    ambig.cron = Some("*/5 * * * *".into());
    assert!(matches!(eng.trigger_save(&owner, &ambig), Err(ViewsError::Invalid(_))));

    let mut agent_cmd = mk_trg("shell", None);
    agent_cmd.cmd = Some("echo nope".into());
    assert!(matches!(eng.trigger_save(&agent, &agent_cmd), Err(ViewsError::Forbidden(_))));

    // Unmanaged cron_trigger is protected from overwrite and delete.
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("cron_trigger:default:ext".into()),
                tags: vec!["cron_trigger".into()],
                body: json!({ "name": "ext", "status": "active" }),
                expected_version: None,
            },
        )
        .unwrap();
    assert!(matches!(
        eng.trigger_save(&owner, &mk_trg("ext", None)),
        Err(ViewsError::Forbidden(m)) if m.contains(ERR_SHARED_DATA_PROTECTED)
    ));
    assert!(matches!(
        eng.trigger_delete(
            &owner,
            &ViewTriggerDeleteReq {
                store: None,
                trigger_id: "cron_trigger:default:ext".into(),
                class_id: None,
                instance_id: None,
                expected_version: None,
            },
        ),
        Err(ViewsError::Forbidden(m)) if m.contains(ERR_SHARED_DATA_PROTECTED)
    ));

    // Class-scoped trigger starts asleep; multi-client presence keeps it awake until last detaches.
    let cls_trg = eng.trigger_save(&owner, &mk_trg("cls-sync", None)).unwrap();
    let cls_tid = cls_trg.item.trigger_id.clone();
    assert!(cls_trg.item.sleeping);
    assert_eq!(cls_trg.item.sleep_reason, Some(ViewTriggerSleepReason::IdleNoAttachments));

    let t0 = now_unix_ms();
    assert!(matches!(
        eng.trigger_presence(
            &agent,
            &ViewTriggerPresenceReq {
                store: None,
                instance_id: i1.instance.id.clone(),
                client_id: "tab_a".into(),
                subscribed: true,
                lease_ttl_ms: Some(10_000),
                now_ms: Some(t0),
            },
        ),
        Err(ViewsError::Forbidden(_))
    ));

    let w1 = eng
        .trigger_presence(
            &owner,
            &ViewTriggerPresenceReq {
                store: None,
                instance_id: i1.instance.id.clone(),
                client_id: "tab_a".into(),
                subscribed: true,
                lease_ttl_ms: Some(10_000),
                now_ms: Some(t0),
            },
        )
        .unwrap();
    assert_eq!(w1.woke_trigger_ids, vec![cls_tid.clone()]);
    assert_eq!(w1.triggers[0].active_attachments, 1);

    let w2 = eng
        .trigger_presence(
            &owner,
            &ViewTriggerPresenceReq {
                store: None,
                instance_id: i1.instance.id.clone(),
                client_id: "tab_b".into(),
                subscribed: true,
                lease_ttl_ms: Some(10_000),
                now_ms: Some(t0 + 500),
            },
        )
        .unwrap();
    assert!(w2.woke_trigger_ids.is_empty());
    assert_eq!(w2.triggers[0].active_attachments, 2);

    let d1 = eng
        .trigger_presence(
            &owner,
            &ViewTriggerPresenceReq {
                store: None,
                instance_id: i1.instance.id.clone(),
                client_id: "tab_a".into(),
                subscribed: false,
                lease_ttl_ms: None,
                now_ms: Some(t0 + 1_000),
            },
        )
        .unwrap();
    assert!(d1.slept_trigger_ids.is_empty());
    assert!(!d1.triggers[0].sleeping);
    assert_eq!(d1.triggers[0].active_attachments, 1);

    // Concurrent presence updates across independent ViewsEngine handles retry CAS cleanly (no 409).
    let barrier = Arc::new(std::sync::Barrier::new(4));
    let handles: Vec<_> = (0..4)
        .map(|idx| {
            let st = Arc::clone(&store);
            let bar = Arc::clone(&barrier);
            let iid = if idx % 2 == 0 { i1.instance.id.clone() } else { i2.instance.id.clone() };
            let caller = Caller::new("human:owner");
            std::thread::spawn(move || {
                let local_eng = ViewsEngine::new(st);
                bar.wait();
                local_eng
                    .trigger_presence(
                        &caller,
                        &ViewTriggerPresenceReq {
                            store: None,
                            instance_id: iid,
                            client_id: format!("tile_{idx}"),
                            subscribed: true,
                            lease_ttl_ms: Some(10_000),
                            now_ms: Some(t0 + 1_500),
                        },
                    )
                    .expect("concurrent trigger_presence must not conflict");
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let after_conc = eng
        .trigger_list(&ViewTriggerListReq {
            store: None,
            class_id: Some(cid.clone()),
            instance_id: None,
            limit: None,
        })
        .unwrap();
    assert_eq!(after_conc.triggers[0].active_attachments, 5);

    // Lease expiry via recover() auto-sleeps cls-sync while keep_alive_detached stays active.
    let mut ka_req = mk_trg("cls-ka", None);
    ka_req.keep_alive_detached = Some(true);
    let ka_trg = eng.trigger_save(&owner, &ka_req).unwrap();
    assert!(!ka_trg.item.sleeping);

    let rec = eng
        .recover(
            &owner,
            &cfg,
            Some(tmp.path()),
            &ViewRecoverReq {
                store: None,
                now_ms: Some(t0 + 30_000),
                reconcile_mirrors: Some(false),
            },
        )
        .unwrap();
    assert_eq!(rec.slept_trigger_ids, vec![cls_tid.clone()]);
    assert_eq!(
        store.node_get(&ka_trg.item.trigger_id).unwrap().unwrap().body["status"],
        json!("active")
    );
    // Merge-patch preserved schedule metadata on cls-sync.
    assert_eq!(
        store.node_get(&cls_tid).unwrap().unwrap().body["spec"]["every_secs"],
        json!(120)
    );

    // Instance-scoped trigger: soft-close pauses, restore returns to idle sleep, force-close reaps.
    let it1 = eng
        .trigger_save(&owner, &mk_trg("inst-1", Some(i1.instance.id.clone())))
        .unwrap();
    assert!(matches!(
        eng.trigger_delete(
            &Caller::new("human:bob"),
            &ViewTriggerDeleteReq {
                store: None,
                trigger_id: it1.item.trigger_id.clone(),
                class_id: Some(cid.clone()),
                instance_id: None,
                expected_version: None,
            },
        ),
        Err(ViewsError::Forbidden(_))
    ));
    let sc = eng
        .instance_delete(
            &owner,
            &cfg,
            &ViewInstanceDeleteReq {
                store: None,
                instance_id: i1.instance.id.clone(),
                undoable_ttl_ms: None,
                force_close: None,
                restore: None,
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(sc.paused_trigger_ids, vec![it1.item.trigger_id.clone()]);
    eng.instance_delete(
        &owner,
        &cfg,
        &ViewInstanceDeleteReq {
            store: None,
            instance_id: i1.instance.id.clone(),
            undoable_ttl_ms: None,
            force_close: None,
            restore: Some(true),
            expected_version: None,
        },
    )
    .unwrap();
    let listed = eng
        .trigger_list(&ViewTriggerListReq {
            store: None,
            class_id: None,
            instance_id: Some(i1.instance.id.clone()),
            limit: None,
        })
        .unwrap();
    assert_eq!(listed.triggers.len(), 1);
    assert_eq!(listed.triggers[0].sleep_reason, Some(ViewTriggerSleepReason::IdleNoAttachments));

    let fc = eng
        .instance_delete(
            &owner,
            &cfg,
            &ViewInstanceDeleteReq {
                store: None,
                instance_id: i1.instance.id,
                undoable_ttl_ms: None,
                force_close: Some(true),
                restore: None,
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(fc.reaped_trigger_ids, vec![it1.item.trigger_id.clone()]);
    assert!(store.node_get(&it1.item.trigger_id).unwrap().is_none());

    // Mid-delete crash after JournalWritten -> recover() reaps class + instance triggers idempotently.
    let it2 = eng
        .trigger_save(&owner, &mk_trg("inst-2", Some(i2.instance.id)))
        .unwrap();
    let plan = eng
        .class_delete_plan(
            &cfg,
            Some(tmp.path()),
            &ViewClassDeletePlanReq {
                store: None,
                class_id: cid.clone(),
                instance_policy: Some(InstanceDeletionPolicy::CascadeRemove),
                data_policy: Some(DataDeletionPolicy::PurgeNow),
                trash_ttl_ms: None,
            },
        )
        .unwrap();
    assert_eq!(plan.owned_triggers.len(), 3);
    let halted = eng
        .class_delete_with_fault(
            &owner,
            &cfg,
            Some(tmp.path()),
            &ViewClassDeleteReq {
                store: None,
                class_id: cid,
                plan_hash: plan.plan_hash,
                instance_policy: Some(InstanceDeletionPolicy::CascadeRemove),
                data_policy: Some(DataDeletionPolicy::PurgeNow),
                confirm_slug: Some("trg-hub".into()),
                trash_ttl_ms: None,
                include_other_principals: None,
                offline: None,
                tainted: None,
                expected_version: None,
            },
            Some(DeleteStopAfter::JournalWritten),
        )
        .unwrap();
    assert!(store.node_get(&cls_tid).unwrap().is_some());
    assert!(store.node_get(&it2.item.trigger_id).unwrap().is_some());

    let r1 = eng
        .recover(&owner, &cfg, Some(tmp.path()), &ViewRecoverReq::default())
        .unwrap();
    assert_eq!(r1.replayed_journal_ids, vec![halted.journal_id]);
    for tid in [&cls_tid, &ka_trg.item.trigger_id, &it2.item.trigger_id] {
        assert!(store.node_get(tid).unwrap().is_none(), "trigger {tid} not reaped");
    }
    assert!(store.node_get("cron_trigger:default:ext").unwrap().is_some());
    let r2 = eng
        .recover(&owner, &cfg, Some(tmp.path()), &ViewRecoverReq::default())
        .unwrap();
    assert!(r2.replayed_journal_ids.is_empty());
    assert!(r2.reaped_trigger_ids.is_empty());
    assert_shared_intact(&store, &shared);
}

#[test]
fn m3_param_migrations_lkg_pin_rebind_and_staged_widening_approval() {
    let store = strict_store();
    let eng = ViewsEngine::new(store.clone());
    let cfg = ViewsConfig::default();
    let owner = Caller::new("human:owner");
    let agent = Caller::agent("worker-1").unwrap();
    let tmp = TempDir::new().unwrap();

    let str_param = |req: bool, def: Option<Value>, evs: Option<Vec<Value>>| ViewParamDef {
        param_type: ParamType::String,
        default: def,
        required: Some(req),
        enum_values: evs,
        min: None,
        max: None,
        url: None,
        label: None,
        description: None,
    };

    let mut v1_req = base_class_req("evo-hub");
    v1_req.params_schema = Some(BTreeMap::from([
        ("legacy_mode".into(), str_param(true, None, None)),
        ("obsolete".into(), str_param(false, Some(json!("old")), None)),
    ]));
    let v1 = eng.class_save(&owner, &cfg, Some(tmp.path()), &v1_req).unwrap();
    let cid = v1.record.class.id;

    let mut ok_req = inst_req(&cid, WorkbenchScope::Personal);
    ok_req.param_values = Some(obj(json!({ "legacy_mode": "fast", "obsolete": "x" })));
    let i_ok = eng.instance_create(&owner, &ok_req).unwrap();

    let mut bad_req = inst_req(&cid, WorkbenchScope::Personal);
    bad_req.param_values = Some(obj(json!({ "legacy_mode": "custom", "obsolete": "x" })));
    let i_bad = eng.instance_create(&owner, &bad_req).unwrap();

    let mut pin_req = inst_req(&cid, WorkbenchScope::Personal);
    pin_req.upgrade_policy = Some(UpgradePolicy::PinVersion);
    pin_req.pinned_class_version = Some(1);
    pin_req.param_values = Some(obj(json!({ "legacy_mode": "fast", "obsolete": "y" })));
    let i_pin = eng.instance_create(&owner, &pin_req).unwrap();

    // v2 exercises all 4 migration ops: rename, map_value, drop, set_default.
    let mut v2_req = base_class_req("evo-hub");
    v2_req.params_schema = Some(BTreeMap::from([
        ("exec_mode".into(), str_param(true, None, Some(vec![json!("turbo"), json!("safe")]))),
        ("region".into(), str_param(true, None, None)),
    ]));
    v2_req.param_migrations = Some(vec![
        ParamMigration {
            from_version: 1,
            to_version: 2,
            op: ParamMigrationOp::Rename,
            param: "legacy_mode".into(),
            to_param: Some("exec_mode".into()),
            default_value: None,
            value_map: None,
        },
        ParamMigration {
            from_version: 1,
            to_version: 2,
            op: ParamMigrationOp::MapValue,
            param: "exec_mode".into(),
            to_param: None,
            default_value: None,
            value_map: Some(BTreeMap::from([("fast".into(), json!("turbo"))])),
        },
        ParamMigration {
            from_version: 1,
            to_version: 2,
            op: ParamMigrationOp::Drop,
            param: "obsolete".into(),
            to_param: None,
            default_value: None,
            value_map: None,
        },
        ParamMigration {
            from_version: 1,
            to_version: 2,
            op: ParamMigrationOp::SetDefault,
            param: "region".into(),
            to_param: None,
            default_value: Some(json!("global")),
            value_map: None,
        },
    ]);
    let v2 = eng.class_save(&owner, &cfg, Some(tmp.path()), &v2_req).unwrap();
    assert_eq!(v2.migrated_instance_ids, vec![i_ok.instance.id.clone()]);
    assert_eq!(v2.lkg_pinned_instance_ids, vec![i_bad.instance.id.clone()]);

    let ok_body = ViewInstanceBody::from_node(&store.node_get(&i_ok.instance.id).unwrap().unwrap()).unwrap();
    assert_eq!(ok_body.param_values, obj(json!({ "exec_mode": "turbo", "region": "global" })));
    let bad_body = ViewInstanceBody::from_node(&store.node_get(&i_bad.instance.id).unwrap().unwrap()).unwrap();
    assert_eq!(bad_body.upgrade_policy, UpgradePolicy::PinVersion);
    assert_eq!(bad_body.pinned_class_version, Some(1));
    assert_eq!(
        bad_body.migration_notice.as_deref(),
        Some("View updated to v2: parameter changes needed")
    );

    // Manually pinned instance upgrades cleanly with apply_migrations = true.
    let mut up_pin = empty_update(&i_pin.instance.id);
    up_pin.upgrade_policy = Some(UpgradePolicy::FollowLatest);
    up_pin.apply_migrations = Some(true);
    let pin_after = eng.instance_update(&owner, &up_pin).unwrap();
    assert_eq!(pin_after.instance.upgrade_policy, UpgradePolicy::FollowLatest);
    assert_eq!(
        pin_after.instance.param_values,
        obj(json!({ "exec_mode": "turbo", "region": "global" }))
    );

    // Atomic rebind_class_id moves i_bad to another compatible class.
    let alt_cid = eng
        .class_save(&owner, &cfg, None, &base_class_req("evo-alt"))
        .unwrap()
        .record
        .class
        .id;
    let mut rebind = empty_update(&i_bad.instance.id);
    rebind.rebind_class_id = Some(alt_cid.clone());
    rebind.param_values = Some(obj(json!({ "status_filter": "blocked" })));
    let rebound = eng.instance_update(&owner, &rebind).unwrap();
    assert_eq!(rebound.instance.class_id, alt_cid);
    assert_eq!(rebound.instance.migration_notice, None);

    // Staged capability-widening v3: held, diff exposed, offline/agent/stale blocked, reject works.
    let mut v3_req = v2_req.clone();
    v3_req.param_migrations = None;
    v3_req.capabilities = Some(ViewCapabilityManifest {
        capabilities: vec!["ui.read".into(), "state.read:task".into(), "state.write:view_record".into()],
        ..Default::default()
    });
    let v3 = eng.class_save(&agent, &cfg, Some(tmp.path()), &v3_req).unwrap();
    assert!(v3.staged_for_approval);
    assert_eq!(v3.record.class.lkg_version, 2);
    assert_eq!(v3.record.class.staged_version, Some(3));

    let got = eng
        .class_get(
            &cfg,
            Some(tmp.path()),
            &ViewClassGetReq {
                store: None,
                class_id: cid.clone(),
                version: None,
                include_revisions: Some(true),
            },
        )
        .unwrap();
    let diff = got.staged_diff.expect("staged_diff populated");
    assert_eq!(diff.base_version, 2);
    assert_eq!(diff.staged_version, 3);
    assert!(diff.widened_capabilities.contains(&"state.write:view_record".to_string()));
    assert!(
        diff.confirm.blast_radius.starts_with(&format!("Advances live view '{cid}'")),
        "unexpected blast_radius: {}",
        diff.confirm.blast_radius
    );

    assert!(matches!(
        eng.class_approve_staged(
            &owner,
            &cfg,
            Some(tmp.path()),
            &ViewClassApproveStagedReq {
                store: None,
                class_id: cid.clone(),
                staged_version: 3,
                reject: None,
                offline: Some(true),
                expected_version: None,
            },
        ),
        Err(ViewsError::Forbidden(m)) if m.contains(ERR_OFFLINE_ONE_WAY)
    ));
    assert!(matches!(
        eng.class_approve_staged(
            &agent,
            &cfg,
            Some(tmp.path()),
            &ViewClassApproveStagedReq {
                store: None,
                class_id: cid.clone(),
                staged_version: 3,
                reject: None,
                offline: None,
                expected_version: None,
            },
        ),
        Err(ViewsError::Forbidden(_))
    ));
    assert!(matches!(
        eng.class_approve_staged(
            &owner,
            &cfg,
            Some(tmp.path()),
            &ViewClassApproveStagedReq {
                store: None,
                class_id: cid.clone(),
                staged_version: 99,
                reject: None,
                offline: None,
                expected_version: None,
            },
        ),
        Err(ViewsError::Conflict(m)) if m.contains(ERR_PLAN_STALE)
    ));

    let rej = eng
        .class_approve_staged(
            &owner,
            &cfg,
            Some(tmp.path()),
            &ViewClassApproveStagedReq {
                store: None,
                class_id: cid.clone(),
                staged_version: 3,
                reject: Some(true),
                offline: None,
                expected_version: None,
            },
        )
        .unwrap();
    assert!(rej.rejected && !rej.approved);
    assert_eq!(rej.record.class.lkg_version, 2);
    assert_eq!(rej.record.class.staged_version, None);

    // Stage v4 with widening + migration, then approve as human -> promotes LKG, syncs mirror, migrates.
    let mut v4_req = v3_req;
    v4_req.spec = sample_spec("evo-hub-v4");
    v4_req.params_schema.as_mut().unwrap().insert("lane".into(), str_param(true, None, None));
    v4_req.param_migrations = Some(vec![ParamMigration {
        from_version: 2,
        to_version: 4,
        op: ParamMigrationOp::SetDefault,
        param: "lane".into(),
        to_param: None,
        default_value: Some(json!("main")),
        value_map: None,
    }]);
    let v4 = eng.class_save(&owner, &cfg, Some(tmp.path()), &v4_req).unwrap();
    assert!(v4.staged_for_approval);
    assert_eq!(v4.record.class.staged_version, Some(4));

    let app = eng
        .class_approve_staged(
            &owner,
            &cfg,
            Some(tmp.path()),
            &ViewClassApproveStagedReq {
                store: None,
                class_id: cid,
                staged_version: 4,
                reject: None,
                offline: None,
                expected_version: Some(v4.record.node_version),
            },
        )
        .unwrap();
    assert!(app.approved && !app.rejected);
    assert_eq!(app.applied_version, 4);
    assert_eq!(app.record.class.lkg_version, 4);
    assert_eq!(app.record.class.staged_version, None);
    assert!(app.record.class.granted_manifest.capabilities.contains(&"state.write:view_record".to_string()));
    assert_eq!(app.migrated_instance_ids.len(), 2);
    assert_eq!(
        check_spec_mirror(tmp.path(), "evo-hub", &app.record.class.spec_sha256),
        Ok(MirrorSyncState::InSync)
    );
}
