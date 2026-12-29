//! End-to-end symmetric cross-app cleanup tests for View Class and View Instance deletion
//! (`specs/views.md` §6.4):
//! - exact `view:*` tag boundary (`ops` vs `ops-2` / `ops_2` and reserved `view:<ns>:*` prefixes)
//!   with shared-node bodies and domain tags untouched, zero `TagCounts` / `list_tag_summaries`
//!   residue, and `E_PLAN_STALE` when new cross-app `view:*` refs appear after planning;
//! - sibling `link_bindings` + `follows_selection` pruning, surviving overlay `instance_id` /
//!   `view:instance:<id>` detachment, and deleted-class `derived_from` / `instance_of` /
//!   `revision_of` / `owned_by_class` edge cleanup;
//! - reversible `trash_then_purge` / `export_then_purge` + `view_class_restore` round-trip,
//!   `soft_closed` instance undo round-trip (including repeated soft-close merge), TTL expiry reap,
//!   and `data_policy = "retain"` preserving queryable `view_data_orphaned:<class_id>` records;
//! - `> 500` tagged nodes untruncated pagination, mid-phase crash-replay idempotency,
//!   pre-existing orphan sweep in `view_recover`, clean post-purge slug reuse without corrupting
//!   prior audit journals, and multi-user / default-`ProtectedWrites` tag-source safety.

use impromptu_core::state::{
    Caller, CommitOp, Handle, NodeKind, NodeSchema, StoreBackend, TypedNode,
};
use impromptu_store::{
    list_tag_summaries, GraphSchemaRegistry, MemoryBackend, ProtectedWrites, ProtectedWritesRules,
    Store, StoreHooks,
};
use impromptu_views::*;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use tempfile::TempDir;

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().expect("json object").clone()
}

fn make_store(with_mutable_view_prefixes: bool) -> Arc<Store> {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mut reg = GraphSchemaRegistry::new()
        .with_enforce_registered_schemas(true)
        .with_require_non_empty_edge_kinds(true);
    for kind in ["task", "message", "doc", "channel", "workbench", "cron_trigger"] {
        reg.register_node(NodeSchema::new(NodeKind::new(kind).unwrap()))
            .unwrap();
    }
    register_views_graph_schemas(&mut reg).unwrap();
    let mut pw = ProtectedWrites::default().with_rules(views_protected_writes_rules());
    if with_mutable_view_prefixes {
        pw = pw.with_rules(ProtectedWritesRules {
            mutable_tag_prefixes: vec!["view:".into(), "view_data_orphaned:".into()],
            ..Default::default()
        });
    }
    let pw = pw.with_schema_registry(reg);
    let hooks =
        StoreHooks::with_default_policy("views-cleanup-test", Arc::clone(&backend), pw).unwrap();
    Arc::new(Store::from_backend(backend).with_hooks(hooks))
}

fn put_node(store: &Store, caller: &Caller, id: &str, tags: &[&str], body: Value) {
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
}

fn add_tags(store: &Store, caller: &Caller, id: &str, tags: &[&str]) {
    store
        .commit_as(
            caller,
            &[],
            &[CommitOp::AddTags {
                id: id.into(),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
                actor: caller.principal.clone(),
            }],
        )
        .unwrap();
}

fn class_req(slug: &str) -> ViewClassSaveReq {
    ViewClassSaveReq {
        store: None,
        slug: slug.into(),
        title: format!("View {slug}"),
        description: None,
        icon: None,
        origin: Some(ViewOrigin::User),
        plugin: None,
        paradigm: Some(ViewParadigm::ImpMarkdownV1),
        spec: json!({ "title": slug, "content": format!("# {slug}") }),
        params_schema: Some(BTreeMap::from([(
            "status_filter".into(),
            ViewParamDef {
                param_type: ParamType::String,
                default: Some(json!("open")),
                required: Some(false),
                enum_values: None,
                min: None,
                max: None,
                url: None,
                label: None,
                description: None,
            },
        )])),
        param_migrations: None,
        capabilities: None,
        data_ownership: Some(DataOwnershipSpec {
            shared_reads: vec![SharedSourceRef {
                kind: SharedSourceKind::Nodes,
                tags: Some(vec!["task".into(), "message".into(), "doc".into()]),
                table: None,
                edge_kind: None,
                path: None,
                endpoint: None,
                store_id: None,
                description: None,
            }],
            owned_data: Some(OwnedDataSpec {
                record_collections: Some(vec![OwnedCollectionSpec {
                    name: "entries".into(),
                    schema_version: 1,
                    max_rows: None,
                    fields: BTreeMap::from([(
                        "note".into(),
                        CollectionFieldSpec {
                            field_type: ParamType::String,
                            required: Some(true),
                            description: None,
                        },
                    )]),
                    read_lens: None,
                    description: None,
                }]),
                annotations_enabled: Some(true),
                saved_filters_enabled: Some(true),
                rollups_enabled: Some(true),
                ..Default::default()
            }),
            ephemeral_keys: Some(vec!["sort".into()]),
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

fn inst_req(class_id: &str, ws: &str) -> ViewInstanceCreateReq {
    ViewInstanceCreateReq {
        store: None,
        class_id: class_id.into(),
        clone_from_instance_id: None,
        block_id: None,
        title_override: None,
        upgrade_policy: None,
        pinned_class_version: None,
        surface: Some(ViewSurface::Grid),
        workbench_id: ws.into(),
        workbench_scope: Some(WorkbenchScope::Shared),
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

fn plan_for(
    eng: &ViewsEngine,
    cfg: &ViewsConfig,
    ui_dir: &std::path::Path,
    class_id: &str,
    ip: InstanceDeletionPolicy,
    dp: DataDeletionPolicy,
) -> ClassDeletionPlan {
    eng.class_delete_plan(
        cfg,
        Some(ui_dir),
        &ViewClassDeletePlanReq {
            store: None,
            class_id: class_id.into(),
            instance_policy: Some(ip),
            data_policy: Some(dp),
            trash_ttl_ms: None,
        },
    )
    .unwrap()
}

fn del_req(
    class_id: &str,
    plan_hash: &str,
    ip: InstanceDeletionPolicy,
    dp: DataDeletionPolicy,
    confirm_slug: Option<&str>,
) -> ViewClassDeleteReq {
    ViewClassDeleteReq {
        store: None,
        class_id: class_id.into(),
        plan_hash: plan_hash.into(),
        instance_policy: Some(ip),
        data_policy: Some(dp),
        confirm_slug: confirm_slug.map(str::to_string),
        trash_ttl_ms: None,
        include_other_principals: None,
        offline: None,
        tainted: None,
        expected_version: None,
    }
}

fn view_tag_set(store: &Store) -> BTreeSet<String> {
    let from_counts: BTreeSet<String> = store
        .tag_counts(Some("view:"))
        .unwrap()
        .into_iter()
        .map(|c| c.tag)
        .collect();
    let from_summaries: BTreeSet<String> = list_tag_summaries(store, Some("view:"))
        .unwrap()
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(from_counts, from_summaries);
    from_counts
}

#[test]
fn purge_now_cleans_exact_tags_links_edges_with_zero_residue_and_stale_plan_guard() {
    let store = make_store(true);
    let eng = ViewsEngine::new(store.clone());
    let cfg = ViewsConfig::default();
    let owner = Caller::new("human:owner");
    let tmp = TempDir::new().unwrap();

    put_node(&store, &owner, "ws-ops", &["workbench"], json!({ "name": "ops" }));
    put_node(&store, &owner, "ws-keep", &["workbench"], json!({ "name": "keep" }));

    eng.class_save(&owner, &cfg, Some(tmp.path()), &class_req("ops")).unwrap();
    eng.class_save(&owner, &cfg, Some(tmp.path()), &class_req("ops-2")).unwrap();
    eng.class_save(&owner, &cfg, Some(tmp.path()), &class_req("ops_2")).unwrap();
    eng.class_fork(
        &owner,
        &cfg,
        Some(tmp.path()),
        &ViewClassForkReq {
            store: None,
            source_class_id: "vc_ops".into(),
            source_version: None,
            new_slug: "ops-fork".into(),
            title: None,
            description: None,
            rebind_instance_id: None,
            rebind_expected_version: None,
        },
    )
    .unwrap();

    let mut page_req = inst_req("vc_ops", "ws-ops");
    page_req.surface = Some(ViewSurface::Page);
    page_req.page_slug = Some("v_ops".into());
    page_req.page_nav = Some(PageNavMode::Primary);
    let i_ops_1 = eng.instance_create(&owner, &page_req).unwrap().instance.id;
    let i_ops_2 = eng
        .instance_create(&owner, &inst_req("vc_ops", "ws-ops"))
        .unwrap()
        .instance
        .id;
    let i_keep_a = eng
        .instance_create(&owner, &inst_req("vc_ops-2", "ws-keep"))
        .unwrap()
        .instance
        .id;

    // Sibling instance links to BOTH cascaded instances plus an unrelated live instance, and follows i_ops_1.
    let mut sib_req = inst_req("vc_ops_2", "ws-keep");
    sib_req.follows_selection_of = Some(i_ops_1.clone());
    sib_req.link_bindings = Some(vec![
        ParamLinkBinding {
            from_instance: Some(i_ops_1.clone()),
            source_key: "status".into(),
            target_instance: None,
            target_param: "status_filter".into(),
        },
        ParamLinkBinding {
            from_instance: Some(i_ops_2.clone()),
            source_key: "tier".into(),
            target_instance: None,
            target_param: "status_filter".into(),
        },
        ParamLinkBinding {
            from_instance: Some(i_keep_a.clone()),
            source_key: "status".into(),
            target_instance: None,
            target_param: "status_filter".into(),
        },
    ]);
    let i_sib = eng.instance_create(&owner, &sib_req).unwrap().instance.id;

    // Owned record, annotation, and saved filter on vc_ops.
    eng.record_save(
        &owner,
        &ViewRecordSaveReq {
            store: None,
            class_id: "vc_ops".into(),
            collection: "entries".into(),
            record_id: None,
            data: obj(json!({ "note": "ephemeral" })),
            expected_version: None,
        },
    )
    .unwrap();

    let itag1 = format!("view:instance:{i_ops_1}");
    let itag2 = format!("view:instance:{i_ops_2}");
    let task_body = json!({ "title": "Keep me", "nested": { "k": 42 } });
    let msg_body = json!({ "text": "Shared message" });
    let doc_body = json!({ "markdown": "# Runbook" });
    let chan_body = json!({ "name": "ops-room" });
    put_node(
        &store,
        &owner,
        "task-1",
        &[
            "task",
            "status:todo",
            "channel:main",
            "view:ops",
            "view:slug:ops",
            "view:class:vc_ops",
            &itag1,
            "view:ops-2",
            "view:slug:ops-2",
            "view:class:vc_ops-2",
            "view:class:vc_ops_2",
            "view:surface:custom",
            "view:target:task-1",
        ],
        task_body.clone(),
    );
    put_node(
        &store,
        &owner,
        "msg-1",
        &["message", "channel:main", "view:ops", &itag2],
        msg_body.clone(),
    );
    put_node(
        &store,
        &owner,
        "doc-1",
        &["doc", "view:slug:ops", "view:ops-2"],
        doc_body.clone(),
    );
    put_node(
        &store,
        &owner,
        "chan-1",
        &["channel", "channel:ops", "view:class:vc_ops"],
        chan_body.clone(),
    );

    eng.annotation_save(
        &owner,
        &ViewAnnotationSaveReq {
            store: None,
            class_id: "vc_ops".into(),
            instance_id: Some(i_ops_1.clone()),
            annotation_id: None,
            target_id: "task-1".into(),
            note: Some("pin".into()),
            starred: Some(true),
            labels: None,
            expected_version: None,
        },
    )
    .unwrap();
    // Non-views provenance edge into vc_ops must stay untouched, while fork derived_from is unlinked.
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutEdge {
                actor: owner.principal.clone(),
                src: "task-1".into(),
                dst: Handle::Node("vc_ops".into()),
                kind: Some(EDGE_KIND_DERIVED_FROM.into()),
            }],
        )
        .unwrap();

    let plan1 = plan_for(
        &eng,
        &cfg,
        tmp.path(),
        "vc_ops",
        InstanceDeletionPolicy::CascadeRemove,
        DataDeletionPolicy::PurgeNow,
    );
    assert_eq!(plan1.cross_app_impact.tagged_node_count, 4);
    assert_eq!(plan1.cross_app_impact.tag_attachment_count, 8);
    assert_eq!(plan1.cross_app_impact.sibling_link_count, 3); // 2 link_bindings + 1 follows_selection
    assert_eq!(plan1.cross_app_impact.overlay_instance_ref_count, 1);
    assert!(plan1.confirm.blast_radius.contains("4 cross-app view:* tagged node(s)"));
    assert!(plan1.confirm.blast_radius.contains("3 sibling link(s)"));

    // Adding a new cross-app `view:ops` tag invalidates plan_hash with E_PLAN_STALE.
    put_node(
        &store,
        &owner,
        "doc-late",
        &["doc", "view:ops"],
        json!({ "markdown": "late" }),
    );
    let stale_err = eng
        .class_delete(
            &owner,
            &cfg,
            Some(tmp.path()),
            &del_req(
                "vc_ops",
                &plan1.plan_hash,
                InstanceDeletionPolicy::CascadeRemove,
                DataDeletionPolicy::PurgeNow,
                Some("ops"),
            ),
        )
        .unwrap_err();
    assert!(
        matches!(stale_err, ViewsError::Conflict(ref m) if m.contains(ERR_PLAN_STALE)),
        "expected E_PLAN_STALE, got {stale_err:?}"
    );

    let plan2 = plan_for(
        &eng,
        &cfg,
        tmp.path(),
        "vc_ops",
        InstanceDeletionPolicy::CascadeRemove,
        DataDeletionPolicy::PurgeNow,
    );
    assert_eq!(plan2.cross_app_impact.tagged_node_count, 5);
    let resp = eng
        .class_delete(
            &owner,
            &cfg,
            Some(tmp.path()),
            &del_req(
                "vc_ops",
                &plan2.plan_hash,
                InstanceDeletionPolicy::CascadeRemove,
                DataDeletionPolicy::PurgeNow,
                Some("ops"),
            ),
        )
        .unwrap();
    assert_eq!(resp.lifecycle, ViewClassLifecycle::Deleted);
    assert_eq!(resp.cleaned_tag_node_ids.len(), 5);
    assert_eq!(resp.pruned_link_instance_ids, vec![i_sib.clone()]);

    // Shared nodes survive with identical bodies and every non-ops tag preserved.
    let t1 = store.node_get("task-1").unwrap().unwrap();
    assert_eq!(t1.body, task_body);
    let t1_tags: BTreeSet<&str> = t1.tags.iter().map(String::as_str).collect();
    assert_eq!(
        t1_tags,
        BTreeSet::from([
            "task",
            "status:todo",
            "channel:main",
            "view:ops-2",
            "view:slug:ops-2",
            "view:class:vc_ops-2",
            "view:class:vc_ops_2",
            "view:surface:custom",
            "view:target:task-1",
        ])
    );
    assert_eq!(store.node_get("msg-1").unwrap().unwrap().body, msg_body);
    assert_eq!(
        store.node_get("msg-1").unwrap().unwrap().tags,
        vec!["channel:main", "message"]
    );
    assert_eq!(store.node_get("doc-1").unwrap().unwrap().body, doc_body);
    assert_eq!(
        store.node_get("doc-1").unwrap().unwrap().tags,
        vec!["doc", "view:ops-2"]
    );
    assert_eq!(store.node_get("chan-1").unwrap().unwrap().body, chan_body);
    assert_eq!(
        store.node_get("chan-1").unwrap().unwrap().tags,
        vec!["channel", "channel:ops"]
    );
    assert_eq!(store.node_get("doc-late").unwrap().unwrap().tags, vec!["doc"]);

    // Tombstone, closed instances, and completed journal retain audit status tags with zero view:* tags.
    let cnode = store.node_get("vc_ops").unwrap().unwrap();
    assert!(cnode.has_tag("status:deleted"));
    assert!(!cnode.tags.iter().any(|t| t.starts_with("view:")));
    for iid in [&i_ops_1, &i_ops_2] {
        let inode = store.node_get(iid).unwrap().unwrap();
        assert!(inode.has_tag("status:closed"));
        assert!(!inode.tags.iter().any(|t| t.starts_with("view:")));
    }
    let jnode = store.node_get(&resp.journal_id).unwrap().unwrap();
    assert!(jnode.has_tag("status:completed"));
    assert!(!jnode.tags.iter().any(|t| t.starts_with("view:")));

    // Closed instances remain queryable via instance_list(class_id, include_closed=true).
    let closed = eng
        .instance_list(&ViewInstanceListReq {
            class_id: Some("vc_ops".into()),
            include_closed: Some(true),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(closed.instances.len(), 2);

    // TagCounts / list_tag_summaries contain zero stale ops tags, while keeping ops-2 / ops_2.
    let tags = view_tag_set(&store);
    for gone in [
        "view:ops",
        "view:slug:ops",
        "view:class:vc_ops",
        itag1.as_str(),
        itag2.as_str(),
        "view:surface:page",
        "view:workbench:ws-ops",
        "view:collection:entries",
    ] {
        assert!(!tags.contains(gone), "stale tag leaked in TagCounts: {gone} ({tags:?})");
    }
    for kept in [
        "view:ops-2",
        "view:slug:ops-2",
        "view:class:vc_ops-2",
        "view:class:vc_ops_2",
        "view:surface:grid",
        "view:workbench:ws-keep",
    ] {
        assert!(tags.contains(kept), "expected tag preserved: {kept}");
    }

    // Sibling keeps only its unrelated link_binding; follows_selection is removed.
    let sib = ViewInstanceBody::from_node(&store.node_get(&i_sib).unwrap().unwrap()).unwrap();
    assert_eq!(
        sib.link_bindings.unwrap(),
        vec![ParamLinkBinding {
            from_instance: Some(i_keep_a),
            source_key: "status".into(),
            target_instance: None,
            target_param: "status_filter".into(),
        }]
    );
    assert!(store
        .edge_list_kind(Some(&i_sib), None, Some(EDGE_KIND_FOLLOWS_SELECTION))
        .unwrap()
        .is_empty());

    // Fork derived_from and all views-owned edges to vc_ops are unlinked; task-1 provenance remains.
    let vc_handle = Handle::Node("vc_ops".into()).to_string();
    for kind in [EDGE_KIND_INSTANCE_OF, EDGE_KIND_REVISION_OF, EDGE_KIND_OWNED_BY_CLASS] {
        assert!(store.edge_list_kind(None, Some(&vc_handle), Some(kind)).unwrap().is_empty());
    }
    let derived: Vec<String> = store
        .edge_list_kind(None, Some(&vc_handle), Some(EDGE_KIND_DERIVED_FROM))
        .unwrap()
        .into_iter()
        .map(|e| e.src)
        .collect();
    assert_eq!(derived, vec!["task-1"]);

    // Disk mirror removed.
    assert!(!tmp.path().join("widgets/ops.view.json").exists());

    // Even a slug matching a reserved namespace bare word ("surface") never touches `view:surface:*`.
    eng.class_save(&owner, &cfg, Some(tmp.path()), &class_req("surface")).unwrap();
    add_tags(&store, &owner, "task-1", &["view:surface"]);
    let sp = plan_for(
        &eng,
        &cfg,
        tmp.path(),
        "vc_surface",
        InstanceDeletionPolicy::BlockIfActive,
        DataDeletionPolicy::PurgeNow,
    );
    eng.class_delete(
        &owner,
        &cfg,
        Some(tmp.path()),
        &del_req(
            "vc_surface",
            &sp.plan_hash,
            InstanceDeletionPolicy::BlockIfActive,
            DataDeletionPolicy::PurgeNow,
            Some("surface"),
        ),
    )
    .unwrap();
    let t1_after = store.node_get("task-1").unwrap().unwrap();
    assert!(!t1_after.has_tag("view:surface"));
    assert!(t1_after.has_tag("view:surface:custom"));
}

#[test]
fn trash_export_restore_roundtrip_ttl_reap_and_retain_policy() {
    let store = make_store(true);
    let eng = ViewsEngine::new(store.clone());
    let cfg = ViewsConfig::default();
    let owner = Caller::new("human:owner");
    let tmp = TempDir::new().unwrap();

    for (slug, policy) in [
        ("rev-trash", DataDeletionPolicy::TrashThenPurge),
        ("rev-export", DataDeletionPolicy::ExportThenPurge),
    ] {
        let cid = format!("vc_{slug}");
        eng.class_save(&owner, &cfg, Some(tmp.path()), &class_req(slug)).unwrap();
        let tid = format!("task-{slug}");
        let sh = format!("view:{slug}");
        let sl = format!("view:slug:{slug}");
        let cl = format!("view:class:{cid}");
        put_node(
            &store,
            &owner,
            &tid,
            &["task", "status:todo", &sh, &sl, &cl],
            json!({ "title": slug }),
        );

        let p = plan_for(&eng, &cfg, tmp.path(), &cid, InstanceDeletionPolicy::BlockIfActive, policy);
        let d = eng
            .class_delete(
                &owner,
                &cfg,
                Some(tmp.path()),
                &del_req(&cid, &p.plan_hash, InstanceDeletionPolicy::BlockIfActive, policy, None),
            )
            .unwrap();
        assert_eq!(d.lifecycle, ViewClassLifecycle::Trashed);
        assert_eq!(store.node_get(&tid).unwrap().unwrap().tags, vec!["status:todo", "task"]);
        assert!(!view_tag_set(&store).contains(&sh));
        assert!(!view_tag_set(&store).contains(&sl));

        // Restore before TTL expiry recovers all external view:* tags and class view:slug:<slug>.
        let r = eng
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
        assert_eq!(r.restored_tag_node_ids, vec![tid.clone()]);
        let restored = store.node_get(&tid).unwrap().unwrap();
        assert!(restored.has_tag(&sh) && restored.has_tag(&sl) && restored.has_tag(&cl));
        assert!(view_tag_set(&store).contains(&sl));

        // Trash again, add a stray tag during TTL, then expire via view_recover -> permanent purge.
        let p2 = plan_for(&eng, &cfg, tmp.path(), &cid, InstanceDeletionPolicy::BlockIfActive, policy);
        let d2 = eng
            .class_delete(
                &owner,
                &cfg,
                Some(tmp.path()),
                &del_req(&cid, &p2.plan_hash, InstanceDeletionPolicy::BlockIfActive, policy, None),
            )
            .unwrap();
        add_tags(&store, &owner, &tid, &[&sh]);
        let exp = d2.trash_expires_ms.unwrap() + 1;
        let rec = eng
            .recover(
                &owner,
                &cfg,
                Some(tmp.path()),
                &ViewRecoverReq {
                    store: None,
                    now_ms: Some(exp),
                    reconcile_mirrors: None,
                },
            )
            .unwrap();
        assert!(rec.purged_class_ids.contains(&cid));
        assert!(rec.cleaned_tag_node_ids.contains(&tid));
        let j = ViewDeletionJournalBody::from_node(
            &store.node_get(&d2.journal_id).unwrap().unwrap(),
        )
        .unwrap();
        assert!(j.stashed_tag_refs.is_empty());
    }
    assert!(view_tag_set(&store).is_empty(), "expected zero view:* residue after TTL reap");

    // data_policy = "retain": keeps view_data_orphaned:<cid> queryable while stripping dead
    // cross-app view:<slug> / view:slug:<slug> tags and sibling links.
    put_node(&store, &owner, "ws-r", &["workbench"], json!({}));
    eng.class_save(&owner, &cfg, Some(tmp.path()), &class_req("keep-data")).unwrap();
    eng.class_save(&owner, &cfg, Some(tmp.path()), &class_req("peer")).unwrap();
    let i_kd = eng.instance_create(&owner, &inst_req("vc_keep-data", "ws-r")).unwrap().instance.id;
    let mut peer_req = inst_req("vc_peer", "ws-r");
    peer_req.link_bindings = Some(vec![ParamLinkBinding {
        from_instance: Some(i_kd.clone()),
        source_key: "status".into(),
        target_instance: None,
        target_param: "status_filter".into(),
    }]);
    let i_peer = eng.instance_create(&owner, &peer_req).unwrap().instance.id;
    let saved_rec = eng
        .record_save(
            &owner,
            &ViewRecordSaveReq {
                store: None,
                class_id: "vc_keep-data".into(),
                collection: "entries".into(),
                record_id: None,
                data: obj(json!({ "note": "must stay" })),
                expected_version: None,
            },
        )
        .unwrap();
    put_node(
        &store,
        &owner,
        "msg-kd",
        &["message", "view:keep-data", "view:slug:keep-data", "view:class:vc_keep-data"],
        json!({ "text": "hi" }),
    );
    let rp = plan_for(
        &eng,
        &cfg,
        tmp.path(),
        "vc_keep-data",
        InstanceDeletionPolicy::CascadeRemove,
        DataDeletionPolicy::Retain,
    );
    let rd = eng
        .class_delete(
            &owner,
            &cfg,
            Some(tmp.path()),
            &del_req(
                "vc_keep-data",
                &rp.plan_hash,
                InstanceDeletionPolicy::CascadeRemove,
                DataDeletionPolicy::Retain,
                None,
            ),
        )
        .unwrap();
    assert_eq!(store.node_get("msg-kd").unwrap().unwrap().tags, vec!["message"]);
    let peer = ViewInstanceBody::from_node(&store.node_get(&i_peer).unwrap().unwrap()).unwrap();
    assert!(peer.link_bindings.is_none());
    let tags_mid = view_tag_set(&store);
    assert!(!tags_mid.contains("view:keep-data"));
    assert!(!tags_mid.contains("view:slug:keep-data"));

    // Even after TTL expiry, retained record stays queryable with view_data_orphaned:vc_keep-data.
    eng.recover(
        &owner,
        &cfg,
        Some(tmp.path()),
        &ViewRecoverReq {
            store: None,
            now_ms: Some(rd.trash_expires_ms.unwrap() + 1),
            reconcile_mirrors: None,
        },
    )
    .unwrap();
    let rnode = store.node_get(&saved_rec.item.record.id).unwrap().unwrap();
    assert!(rnode.has_tag("view_data_orphaned:vc_keep-data"));
    let listed = eng
        .record_list(&ViewRecordListReq {
            store: None,
            class_id: "vc_keep-data".into(),
            collection: Some("entries".into()),
            include_orphaned: Some(true),
            limit: None,
        })
        .unwrap();
    assert_eq!(listed.records.len(), 1);
    assert_eq!(listed.records[0].record.data.get("note"), Some(&json!("must stay")));
}

#[test]
fn soft_close_instance_undo_roundtrip_and_expiry_reap() {
    let store = make_store(true);
    let eng = ViewsEngine::new(store.clone());
    let cfg = ViewsConfig::default();
    let owner = Caller::new("human:owner");
    let tmp = TempDir::new().unwrap();

    put_node(&store, &owner, "ws-1", &["workbench"], json!({}));
    put_node(&store, &owner, "ws-2", &["workbench"], json!({}));
    eng.class_save(&owner, &cfg, Some(tmp.path()), &class_req("dash")).unwrap();
    let mut src_req = inst_req("vc_dash", "ws-1");
    src_req.surface = Some(ViewSurface::Page);
    src_req.page_slug = Some("v_dash".into());
    let i_src = eng.instance_create(&owner, &src_req).unwrap().instance.id;
    let mut dst_req = inst_req("vc_dash", "ws-2");
    dst_req.follows_selection_of = Some(i_src.clone());
    dst_req.link_bindings = Some(vec![ParamLinkBinding {
        from_instance: Some(i_src.clone()),
        source_key: "status".into(),
        target_instance: None,
        target_param: "status_filter".into(),
    }]);
    let i_dst = eng.instance_create(&owner, &dst_req).unwrap().instance.id;
    let itag = format!("view:instance:{i_src}");
    put_node(&store, &owner, "task-a", &["task", &itag], json!({ "title": "A" }));
    put_node(&store, &owner, "task-b", &["task"], json!({ "title": "B" }));
    put_node(&store, &owner, "msg-dash", &["message", "view:v_dash"], json!({ "text": "from v_dash" }));

    let sf = eng
        .saved_filter_save(
            &owner,
            &ViewSavedFilterSaveReq {
                store: None,
                class_id: "vc_dash".into(),
                instance_id: Some(i_src.clone()),
                filter_id: None,
                name: "Open only".into(),
                filters: obj(json!({ "status": "open" })),
                param_values: None,
                pinned: None,
                expected_version: None,
            },
        )
        .unwrap();
    let sf_id = sf.item.saved_filter.id;

    // Soft-close strips external tag, pauses sibling link + follow edge, detaches overlay.
    let sc1 = eng
        .instance_delete(
            &owner,
            &cfg,
            &ViewInstanceDeleteReq {
                store: None,
                instance_id: i_src.clone(),
                undoable_ttl_ms: Some(30_000),
                force_close: None,
                restore: None,
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(sc1.cleaned_tag_node_ids, vec!["msg-dash", "task-a"]);
    assert_eq!(sc1.pruned_link_instance_ids, vec![i_dst.clone()]);
    assert_eq!(sc1.detached_overlay_ids, vec![sf_id.clone()]);
    assert!(!view_tag_set(&store).contains(&itag));
    assert!(!view_tag_set(&store).contains("view:v_dash"));
    assert_eq!(store.node_get("msg-dash").unwrap().unwrap().tags, vec!["message"]);
    assert!(store.node_get(&sf_id).unwrap().unwrap().body.get("instance_id").is_none());
    assert!(ViewInstanceBody::from_node(&store.node_get(&i_dst).unwrap().unwrap())
        .unwrap()
        .link_bindings
        .is_none());

    // Tagging task-b and soft-closing again merges into the existing stash journal.
    add_tags(&store, &owner, "task-b", &[&itag]);
    eng.instance_delete(
        &owner,
        &cfg,
        &ViewInstanceDeleteReq {
            store: None,
            instance_id: i_src.clone(),
            undoable_ttl_ms: Some(30_000),
            force_close: None,
            restore: None,
            expected_version: None,
        },
    )
    .unwrap();

    // Undo restore recovers task-a, task-b, sibling link_binding, follows_selection, and overlay.
    let und = eng
        .instance_delete(
            &owner,
            &cfg,
            &ViewInstanceDeleteReq {
                store: None,
                instance_id: i_src.clone(),
                undoable_ttl_ms: None,
                force_close: None,
                restore: Some(true),
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(und.restored_tag_node_ids, vec!["msg-dash", "task-a", "task-b"]);
    assert_eq!(und.restored_link_instance_ids, vec![i_dst.clone()]);
    assert!(store.node_get("msg-dash").unwrap().unwrap().has_tag("view:v_dash"));
    assert!(store.node_get("task-a").unwrap().unwrap().has_tag(&itag));
    assert!(store.node_get("task-b").unwrap().unwrap().has_tag(&itag));
    let sf_rest = store.node_get(&sf_id).unwrap().unwrap();
    assert_eq!(sf_rest.body.get("instance_id"), Some(&json!(i_src)));
    assert!(sf_rest.has_tag(&itag));
    assert_eq!(
        ViewInstanceBody::from_node(&store.node_get(&i_dst).unwrap().unwrap())
            .unwrap()
            .link_bindings
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .edge_list_kind(Some(&i_dst), None, Some(EDGE_KIND_FOLLOWS_SELECTION))
            .unwrap()
            .len(),
        1
    );

    // Soft-close again and expire via view_recover -> closed, zero ws-1 / instance residue.
    let sc2 = eng
        .instance_delete(
            &owner,
            &cfg,
            &ViewInstanceDeleteReq {
                store: None,
                instance_id: i_src.clone(),
                undoable_ttl_ms: Some(5_000),
                force_close: None,
                restore: None,
                expected_version: None,
            },
        )
        .unwrap();
    let exp = sc2.record.instance.soft_close_expires_ms.unwrap() + 1;
    let rec = eng
        .recover(
            &owner,
            &cfg,
            Some(tmp.path()),
            &ViewRecoverReq {
                store: None,
                now_ms: Some(exp),
                reconcile_mirrors: None,
            },
        )
        .unwrap();
    assert_eq!(rec.expired_instance_ids, vec![i_src.clone()]);
    let tags = view_tag_set(&store);
    assert!(!tags.contains(&itag));
    assert!(!tags.contains("view:v_dash"));
    assert!(!tags.contains("view:workbench:ws-1"));
    assert_eq!(store.node_get("msg-dash").unwrap().unwrap().tags, vec!["message"]);
    assert!(store.node_get(&sf_id).unwrap().is_some(), "surviving overlay preserved");
    assert!(store.node_get(&format!("vdel_inst_{i_src}")).unwrap().is_none());
}

#[test]
fn over_500_tagged_nodes_crash_replay_orphan_sweep_and_slug_reuse() {
    let store = make_store(true);
    let eng = ViewsEngine::new(store.clone());
    let cfg = ViewsConfig::default();
    let owner = Caller::new("human:owner");
    let tmp = TempDir::new().unwrap();

    eng.class_save(&owner, &cfg, Some(tmp.path()), &class_req("bulk")).unwrap();
    let mut ops = Vec::with_capacity(550);
    for i in 0..550 {
        ops.push(CommitOp::PutNode {
            id: Some(format!("doc-{i:04}")),
            tags: vec!["doc".into(), "view:bulk".into(), "view:slug:bulk".into()],
            owner: owner.principal.clone(),
            body: json!({ "idx": i }),
        });
    }
    store.commit_as(&owner, &[], &ops).unwrap();

    let plan = plan_for(
        &eng,
        &cfg,
        tmp.path(),
        "vc_bulk",
        InstanceDeletionPolicy::BlockIfActive,
        DataDeletionPolicy::PurgeNow,
    );
    assert_eq!(plan.cross_app_impact.tagged_node_count, 550);
    assert_eq!(plan.cross_app_impact.tag_attachment_count, 1_100);

    // Halt right after JournalWritten, then replay via view_recover twice for idempotency.
    let halted = eng
        .class_delete_with_fault(
            &owner,
            &cfg,
            Some(tmp.path()),
            &del_req(
                "vc_bulk",
                &plan.plan_hash,
                InstanceDeletionPolicy::BlockIfActive,
                DataDeletionPolicy::PurgeNow,
                Some("bulk"),
            ),
            Some(DeleteStopAfter::JournalWritten),
        )
        .unwrap();
    let r1 = eng
        .recover(&owner, &cfg, Some(tmp.path()), &ViewRecoverReq::default())
        .unwrap();
    assert_eq!(r1.replayed_journal_ids, vec![halted.journal_id.clone()]);
    assert_eq!(r1.cleaned_tag_node_ids.len(), 550);
    assert!(view_tag_set(&store).is_empty(), "all 550+ nodes and view artifacts cleaned");
    assert_eq!(store.node_get("doc-0549").unwrap().unwrap().body, json!({ "idx": 549 }));
    assert_eq!(store.node_get("doc-0549").unwrap().unwrap().tags, vec!["doc"]);

    let r2 = eng
        .recover(&owner, &cfg, Some(tmp.path()), &ViewRecoverReq::default())
        .unwrap();
    assert!(r2.replayed_journal_ids.is_empty());
    assert!(r2.cleaned_tag_node_ids.is_empty());
    assert!(r2.pruned_link_instance_ids.is_empty());

    // Inject pre-existing orphaned view:* tags, tombstone tag, and stale link_binding -> swept.
    put_node(&store, &owner, "ws-o", &["workbench"], json!({}));
    eng.class_save(&owner, &cfg, Some(tmp.path()), &class_req("alive")).unwrap();
    let mut orphan_link_req = inst_req("vc_alive", "ws-o");
    orphan_link_req.link_bindings = Some(vec![ParamLinkBinding {
        from_instance: Some("vi_ghost".into()),
        source_key: "status".into(),
        target_instance: None,
        target_param: "status_filter".into(),
    }]);
    let i_alive = eng.instance_create(&owner, &orphan_link_req).unwrap().instance.id;
    add_tags(&store, &owner, "vc_bulk", &["view:slug:bulk"]);
    add_tags(&store, &owner, &halted.journal_id, &["view:class:vc_bulk"]);
    add_tags(
        &store,
        &owner,
        "doc-0000",
        &[
            "view:bulk",
            "view:slug:ghost",
            "view:class:vc_ghost",
            "view:instance:vi_ghost",
            "view:class:tasks.tasks", // dotted projected ID kept when catalog_ctx is inactive
        ],
    );
    let r3 = eng
        .recover(&owner, &cfg, Some(tmp.path()), &ViewRecoverReq::default())
        .unwrap();
    assert!(r3.cleaned_tag_node_ids.contains(&"vc_bulk".to_string()));
    assert!(r3.cleaned_tag_node_ids.contains(&halted.journal_id));
    assert!(r3.cleaned_tag_node_ids.contains(&"doc-0000".to_string()));
    assert_eq!(r3.pruned_link_instance_ids, vec![i_alive.clone()]);
    assert!(ViewInstanceBody::from_node(&store.node_get(&i_alive).unwrap().unwrap())
        .unwrap()
        .link_bindings
        .is_none());
    assert_eq!(
        store.node_get("doc-0000").unwrap().unwrap().tags,
        vec!["doc", "view:class:tasks.tasks"]
    );

    // Re-creating the purged slug starts cleanly at v1 without corrupting the prior audit journal.
    let prior_journal = store.node_get(&halted.journal_id).unwrap().unwrap();
    let mut fresh_req = class_req("bulk");
    fresh_req.title = "Bulk v2 reborn".into();
    let reborn = eng.class_save(&owner, &cfg, Some(tmp.path()), &fresh_req).unwrap();
    assert_eq!(reborn.record.class.lifecycle, ViewClassLifecycle::Active);
    assert_eq!(reborn.record.class.class_version, 1);
    assert_eq!(reborn.record.class.lkg_version, 1);
    assert!(reborn.record.class.deletion_journal_id.is_none());
    assert_eq!(
        store.node_get(&halted.journal_id).unwrap().unwrap().body,
        prior_journal.body
    );

    // Deleting again and halting at StoreApplied blocks premature slug reuse until view_recover.
    let p_re = plan_for(
        &eng,
        &cfg,
        tmp.path(),
        "vc_bulk",
        InstanceDeletionPolicy::BlockIfActive,
        DataDeletionPolicy::PurgeNow,
    );
    let h_re = eng
        .class_delete_with_fault(
            &owner,
            &cfg,
            Some(tmp.path()),
            &del_req(
                "vc_bulk",
                &p_re.plan_hash,
                InstanceDeletionPolicy::BlockIfActive,
                DataDeletionPolicy::PurgeNow,
                Some("bulk"),
            ),
            Some(DeleteStopAfter::StoreApplied),
        )
        .unwrap();
    assert_ne!(h_re.journal_id, halted.journal_id);
    assert!(matches!(
        eng.class_save(&owner, &cfg, Some(tmp.path()), &class_req("bulk")),
        Err(ViewsError::Conflict(_))
    ));
    eng.recover(&owner, &cfg, Some(tmp.path()), &ViewRecoverReq::default())
        .unwrap();
    assert!(eng.class_save(&owner, &cfg, Some(tmp.path()), &class_req("bulk")).is_ok());
}

#[test]
fn multi_user_and_default_protected_writes_tag_source_safety() {
    // Default ProtectedWrites (no `mutable_tag_prefixes` override for `view:`).
    let store = make_store(false);
    let eng = ViewsEngine::new(store.clone()).with_store_mutable_view_tags(true);
    let cfg = ViewsConfig::default();
    let owner = Caller::new("human:owner");
    let alice = Caller::new("human:alice");
    let agent = Caller::agent("worker-1").unwrap();
    let store_caller = Caller::store();
    let tmp = TempDir::new().unwrap();

    put_node(&store, &owner, "ws-p", &["workbench"], json!({}));
    eng.class_save(&owner, &cfg, Some(tmp.path()), &class_req("sec")).unwrap();
    let i_ag = eng.instance_create(&agent, &inst_req("vc_sec", "ws-p")).unwrap().instance.id;
    let itag = format!("view:instance:{i_ag}");

    // Mixed human- and agent-applied `view:instance:<id>` tags, plus Alice's private node and
    // a human-applied tag directly on the agent's instance.
    put_node(&store, &owner, "task-human-tag", &["task", &itag, "view:sec"], json!({ "t": 1 }));
    put_node(&store, &agent, "task-agent-tag", &["task", &itag, "view:sec"], json!({ "t": 2 }));
    put_node(
        &store,
        &alice,
        "doc-alice-priv",
        &["doc", "visibility:private", "view:sec"],
        json!({ "secret": true }),
    );
    add_tags(&store, &owner, &i_ag, &["view:sec"]);

    // Agent force-close must NOT abort mid-batch on human-sourced view:* tags: it strips the
    // agent-sourced tag and leaves the human-sourced tag intact for privileged recovery.
    let fc = eng
        .instance_delete(
            &agent,
            &cfg,
            &ViewInstanceDeleteReq {
                store: None,
                instance_id: i_ag.clone(),
                undoable_ttl_ms: None,
                force_close: Some(true),
                restore: None,
                expected_version: None,
            },
        )
        .unwrap();
    assert_eq!(fc.cleaned_tag_node_ids, vec!["task-agent-tag"]);
    assert!(!store.node_get("task-agent-tag").unwrap().unwrap().has_tag(&itag));
    assert!(store.node_get("task-human-tag").unwrap().unwrap().has_tag(&itag));

    // Human `owner` trash-delete strips mixed human/agent tags on visible nodes without failing on
    // Alice's `visibility:private` node.
    let plan = plan_for(
        &eng,
        &cfg,
        tmp.path(),
        "vc_sec",
        InstanceDeletionPolicy::BlockIfActive,
        DataDeletionPolicy::TrashThenPurge,
    );
    let del = eng
        .class_delete(
            &owner,
            &cfg,
            Some(tmp.path()),
            &del_req(
                "vc_sec",
                &plan.plan_hash,
                InstanceDeletionPolicy::BlockIfActive,
                DataDeletionPolicy::TrashThenPurge,
                None,
            ),
        )
        .unwrap();
    assert!(!store.node_get("task-human-tag").unwrap().unwrap().has_tag("view:sec"));
    assert!(!store.node_get("task-agent-tag").unwrap().unwrap().has_tag("view:sec"));
    assert!(store.node_get("doc-alice-priv").unwrap().unwrap().has_tag("view:sec"));

    // Re-add a human-sourced tag, then run post-TTL `view_recover` as `store` -> cleans all
    // remaining mixed human/agent/private `view:*` tags with zero residue and zero body mutation.
    add_tags(&store, &owner, "task-human-tag", &["view:slug:sec"]);
    let rec = eng
        .recover(
            &store_caller,
            &cfg,
            Some(tmp.path()),
            &ViewRecoverReq {
                store: None,
                now_ms: Some(del.trash_expires_ms.unwrap() + 1),
                reconcile_mirrors: None,
            },
        )
        .unwrap();
    assert_eq!(rec.purged_class_ids, vec!["vc_sec"]);
    assert!(view_tag_set(&store).is_empty(), "residual tags: {:?}", view_tag_set(&store));
    let alice_doc = store.node_get("doc-alice-priv").unwrap().unwrap();
    assert_eq!(alice_doc.body, json!({ "secret": true }));
    assert_eq!(alice_doc.tags, vec!["doc", "visibility:private"]);

    // Subsequent human `view_recover` removes the human-sourced revision node that `store` could
    // only strip of `view:*` tags under `ProtectedWrites`.
    let rev_id = revision_id_for("vc_sec", 1);
    assert!(store.node_get(&rev_id).unwrap().is_some());
    eng.recover(&owner, &cfg, Some(tmp.path()), &ViewRecoverReq::default())
        .unwrap();
    assert!(store.node_get(&rev_id).unwrap().is_none());
    assert!(view_tag_set(&store).is_empty());
}

#[test]
fn legacy_view_instance_workbench_migration_and_reserved_prefix() {
    let store = make_store(false);
    let eng = ViewsEngine::new(store.clone()).with_store_mutable_view_tags(true);
    let cfg = ViewsConfig::default();
    let owner = Caller::new("human:owner");
    let alice = Caller::new("human:alice");
    let agent = Caller::agent("worker-1").unwrap();
    let store_caller = Caller::store();
    let tmp = TempDir::new().unwrap();

    assert_eq!(DEFAULT_WORKBENCH_ID, "default");
    assert_eq!(TAG_PREFIX_VIEW_WORKBENCH, "view:workbench:");

    // Both `workbench` and `workspace` remain protected domain kinds.
    for kind in ["workbench", "workspace"] {
        let mut bad = class_req(&format!("own-{kind}"));
        bad.data_ownership = Some(
            serde_json::from_value(json!({
                "owned_data": {
                    "record_collections": [{
                        "name": kind,
                        "schema_version": 1,
                        "fields": { "note": { "type": "string" } }
                    }]
                }
            }))
            .unwrap(),
        );
        let err = eng.class_save(&owner, &cfg, Some(tmp.path()), &bad).unwrap_err();
        assert!(
            err.to_string().contains(ERR_SHARED_DATA_PROTECTED),
            "expected {ERR_SHARED_DATA_PROTECTED} for {kind}, got {err}"
        );
    }

    // Strict canonical request/body schemas reject legacy workspace_id / workspace_scope.
    assert!(serde_json::from_value::<ViewInstanceListReq>(json!({ "workspace_id": "a" })).is_err());
    assert!(serde_json::from_value::<ViewInstanceCreateReq>(
        json!({ "class_id": "vc_mig", "workspace_id": "a" })
    )
    .is_err());
    assert!(serde_json::from_value::<ViewInstanceMoveReq>(
        json!({ "instance_id": "vi_1", "workspace_scope": "shared" })
    )
    .is_err());

    // CRUD + move + force-close cleans up `view:workbench:*` and `placed_in` edges.
    eng.class_save(&owner, &cfg, Some(tmp.path()), &class_req("mig")).unwrap();
    let mut create = inst_req("vc_mig", "wb-a");
    create.workbench_scope = Some(WorkbenchScope::Personal);
    let created = eng.instance_create(&owner, &create).unwrap();
    let cid = created.instance.id.clone();
    assert_eq!(created.instance.placement.workbench_id, "wb-a");
    assert_eq!(created.instance.placement.workbench_scope, Some(WorkbenchScope::Personal));
    assert!(store.node_get(&cid).unwrap().unwrap().has_tag("view:workbench:wb-a"));
    assert!(!view_tag_set(&store).iter().any(|t| t.starts_with("view:workspace:")));

    let moved = eng
        .instance_move(
            &owner,
            &ViewInstanceMoveReq {
                store: None,
                instance_id: cid.clone(),
                surface: None,
                workbench_id: Some("wb-b".into()),
                workbench_scope: Some(WorkbenchScope::Shared),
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
                tier_deltas: None,
                clear_tier: None,
                expected_version: Some(created.node_version),
            },
        )
        .unwrap();
    assert_eq!(moved.record.instance.placement.workbench_id, "wb-b");
    assert_eq!(moved.record.instance.placement.workbench_scope, Some(WorkbenchScope::Shared));
    assert!(!view_tag_set(&store).contains("view:workbench:wb-a"));
    assert!(view_tag_set(&store).contains("view:workbench:wb-b"));
    let placed: Vec<String> = store
        .edge_list_kind(Some(&cid), None, Some(EDGE_KIND_PLACED_IN))
        .unwrap()
        .into_iter()
        .map(|e| e.dst)
        .collect();
    assert_eq!(placed, vec![Handle::Node("wb-b".into()).to_string()]);
    eng.instance_delete(
        &owner,
        &cfg,
        &ViewInstanceDeleteReq {
            store: None,
            instance_id: cid,
            undoable_ttl_ms: None,
            force_close: Some(true),
            restore: None,
            expected_version: None,
        },
    )
    .unwrap();
    assert!(!view_tag_set(&store).contains("view:workbench:wb-b"));

    // ViewsPolicy rejects direct writes containing legacy placement keys.
    let legacy_body = |id: &str, class_id: &str, lifecycle: &str, placement: Value| {
        json!({
            "id": id,
            "class_id": class_id,
            "upgrade_policy": "follow_latest",
            "surface": "grid",
            "placement": placement,
            "param_values": { "status_filter": "open" },
            "filter_state": {},
            "lifecycle": lifecycle,
        })
    };
    let policy_err = ViewsPolicy::default().validate_ops_on_store(
        store.as_ref(),
        &owner.principal,
        &[CommitOp::PutNode {
            id: Some("vi_reject".into()),
            tags: vec!["view_instance".into(), "status:active".into()],
            owner: owner.principal.clone(),
            body: legacy_body(
                "vi_reject",
                "vc_mig",
                "active",
                json!({ "workspace_id": "default", "order": 0, "size_slot": "md", "pinned": false }),
            ),
        }],
    );
    assert!(policy_err.is_err(), "ViewsPolicy must reject legacy placement.workspace_id");

    // Malformed canonical `workbench_scope` fails closed instead of falling back to legacy `shared`.
    let bad_store = make_store(false);
    put_node(
        &bad_store,
        &owner,
        "vi_bad_scope",
        &["view_instance", "status:active"],
        legacy_body(
            "vi_bad_scope",
            "vc_mig",
            "active",
            json!({
                "workbench_id": "wb-x",
                "workbench_scope": 42,
                "workspace_scope": "shared",
                "order": 0,
                "size_slot": "md",
                "pinned": false,
            }),
        ),
    );
    assert!(
        ViewInstanceBody::from_node(&bad_store.node_get("vi_bad_scope").unwrap().unwrap()).is_err()
    );

    // Seed legacy persisted `view_instance` nodes directly in Store (bypassing ViewsPolicy).
    put_node(
        &store,
        &owner,
        "vi_leg_human",
        &["view_instance", "status:active", "view:class:vc_mig", "view:surface:grid", "view:workspace:ops-team"],
        legacy_body(
            "vi_leg_human",
            "vc_mig",
            "active",
            json!({ "workspace_id": "Ops-Team", "workspace_scope": "shared", "order": 1, "size_slot": "lg", "pinned": true }),
        ),
    );
    put_node(
        &store,
        &agent,
        "vi_leg_agent",
        &["view_instance", "status:active", "view:class:vc_mig", "view:surface:grid", "view:workspace:default"],
        legacy_body(
            "vi_leg_agent",
            "vc_mig",
            "active",
            json!({ "workspace_id": "default", "order": 2, "size_slot": "md", "pinned": false }),
        ),
    );
    put_node(
        &store,
        &agent,
        "vi_leg_agent_ht",
        &["view_instance", "status:active", "view:class:vc_mig", "view:surface:grid"],
        legacy_body(
            "vi_leg_agent_ht",
            "vc_mig",
            "active",
            json!({ "workspace_id": "wb-ht", "order": 3, "size_slot": "md", "pinned": false }),
        ),
    );
    add_tags(&store, &owner, "vi_leg_agent_ht", &["view:workspace:wb-ht"]);
    put_node(
        &store,
        &owner,
        "vi_leg_both",
        &["view_instance", "status:active", "view:class:vc_mig", "view:surface:grid", "view:workspace:wb-old"],
        legacy_body(
            "vi_leg_both",
            "vc_mig",
            "active",
            json!({
                "workbench_id": "wb-new",
                "workspace_id": "wb-old",
                "workbench_scope": "personal",
                "workspace_scope": "shared",
                "order": 4,
                "size_slot": "sm",
                "pinned": false,
            }),
        ),
    );
    put_node(
        &store,
        &owner,
        "vi_leg_null",
        &["view_instance", "status:active", "view:class:vc_mig", "view:surface:grid", "view:workspace:wb-null"],
        legacy_body(
            "vi_leg_null",
            "vc_mig",
            "active",
            json!({
                "workbench_id": "wb-null",
                "workbench_scope": null,
                "workspace_scope": "shared",
                "order": 5,
                "size_slot": "sm",
                "pinned": false,
            }),
        ),
    );
    let mut soft_body = legacy_body(
        "vi_leg_soft",
        "vc_mig",
        "soft_closed",
        json!({ "workspace_id": "wb-soft", "order": 6, "size_slot": "md", "pinned": false }),
    );
    soft_body["soft_close_expires_ms"] = json!(now_unix_ms() + 600_000);
    put_node(
        &store,
        &owner,
        "vi_leg_soft",
        &["view_instance", "status:soft_closed", "view:class:vc_mig", "view:surface:grid", "view:workspace:wb-soft"],
        soft_body,
    );
    put_node(
        &store,
        &owner,
        "vi_leg_closed",
        &["view_instance", "status:closed", "view:workspace:wb-closed"],
        legacy_body(
            "vi_leg_closed",
            "vc_mig",
            "closed",
            json!({ "workspace_id": "wb-closed", "workspace_scope": "personal", "order": 7, "size_slot": "md", "pinned": false }),
        ),
    );
    let mut det_body = legacy_body(
        "vi_leg_det",
        "vc_gone",
        "active",
        json!({ "workspace_id": "wb-det", "order": 8, "size_slot": "md", "pinned": false }),
    );
    det_body["detached_snapshot"] = json!({
        "captured_at_ms": 1,
        "source_class_id": "vc_gone",
        "source_class_version": 1,
        "badge": "Snapshot",
        "frozen_document": { "title": "Frozen", "content": "ok" },
    });
    put_node(
        &store,
        &owner,
        "vi_leg_det",
        &["view_instance", "status:active", "view:class:vc_gone", "view:surface:grid", "view:workspace:wb-det"],
        det_body,
    );
    put_node(
        &store,
        &alice,
        "vi_leg_priv",
        &["view_instance", "status:active", "visibility:private", "view:class:vc_mig", "view:surface:grid", "view:workspace:wb-priv"],
        legacy_body(
            "vi_leg_priv",
            "vc_mig",
            "active",
            json!({ "workspace_id": "wb-priv", "workspace_scope": "personal", "order": 9, "size_slot": "md", "pinned": false }),
        ),
    );
    put_node(
        &store,
        &owner,
        "task-stray-ws",
        &["task", "view:workspace:ghost", "view:workbench:custom"],
        json!({ "title": "keep" }),
    );

    // Pre-recovery read path returns canonical fields with zero duplicate legacy keys.
    let pre_list = eng
        .instance_list(&ViewInstanceListReq {
            workbench_id: Some("Ops-Team".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(pre_list.instances.len(), 1);
    assert_eq!(pre_list.instances[0].instance.id, "vi_leg_human");
    assert_eq!(pre_list.instances[0].instance.placement.workbench_scope, Some(WorkbenchScope::Shared));
    let pre_json = serde_json::to_value(&pre_list.instances[0].instance.placement).unwrap();
    assert!(pre_json.get("workspace_id").is_none());
    assert!(pre_json.get("workspace_scope").is_none());
    let both_pre = ViewInstanceBody::from_node(&store.node_get("vi_leg_both").unwrap().unwrap()).unwrap();
    assert_eq!(both_pre.placement.workbench_id, "wb-new");
    assert_eq!(both_pre.placement.workbench_scope, Some(WorkbenchScope::Personal));
    let null_pre = ViewInstanceBody::from_node(&store.node_get("vi_leg_null").unwrap().unwrap()).unwrap();
    assert_eq!(null_pre.placement.workbench_scope, None);

    // Non-privileged agent `view_recover` migrates only its own instances without aborting on
    // a human-sourced legacy tag, and repeats idempotently with zero version bump.
    let human_v0 = store.node_get("vi_leg_human").unwrap().unwrap().version;
    let r_ag1 = eng.recover(&agent, &cfg, Some(tmp.path()), &ViewRecoverReq::default()).unwrap();
    assert_eq!(r_ag1.migrated_instance_ids, vec!["vi_leg_agent", "vi_leg_agent_ht"]);
    assert_eq!(store.node_get("vi_leg_human").unwrap().unwrap().version, human_v0);
    let ag_node = store.node_get("vi_leg_agent").unwrap().unwrap();
    assert!(ag_node.has_tag("view:workbench:default") && !ag_node.has_tag("view:workspace:default"));
    let ht_node = store.node_get("vi_leg_agent_ht").unwrap().unwrap();
    assert!(ht_node.has_tag("view:workbench:wb-ht") && ht_node.has_tag("view:workspace:wb-ht"));
    let r_ag2 = eng.recover(&agent, &cfg, Some(tmp.path()), &ViewRecoverReq::default()).unwrap();
    assert!(r_ag2.migrated_instance_ids.is_empty());
    assert_eq!(store.node_get("vi_leg_agent_ht").unwrap().unwrap().version, ht_node.version);

    // Human `owner` migrates all visible legacy instances (and strips the human-sourced legacy tag
    // + stray external `view:workspace:ghost`) while skipping Alice's `visibility:private` node.
    let priv_v0 = store.node_get("vi_leg_priv").unwrap().unwrap().version;
    let r_owner = eng.recover(&owner, &cfg, Some(tmp.path()), &ViewRecoverReq::default()).unwrap();
    assert!(r_owner.migrated_instance_ids.contains(&"vi_leg_human".to_string()));
    assert!(r_owner.migrated_instance_ids.contains(&"vi_leg_agent_ht".to_string()));
    assert!(r_owner.migrated_instance_ids.contains(&"vi_leg_closed".to_string()));
    assert!(!r_owner.migrated_instance_ids.contains(&"vi_leg_priv".to_string()));
    assert_eq!(store.node_get("vi_leg_priv").unwrap().unwrap().version, priv_v0);

    // `store` recovery finishes migrating Alice's private instance -> zero `view:workspace:*`.
    let r_store = eng.recover(&store_caller, &cfg, Some(tmp.path()), &ViewRecoverReq::default()).unwrap();
    assert_eq!(r_store.migrated_instance_ids, vec!["vi_leg_priv"]);
    let all_ids = [
        "vi_leg_human",
        "vi_leg_agent",
        "vi_leg_agent_ht",
        "vi_leg_both",
        "vi_leg_null",
        "vi_leg_soft",
        "vi_leg_closed",
        "vi_leg_det",
        "vi_leg_priv",
    ];
    let mut versions = BTreeMap::new();
    for id in all_ids {
        let n = store.node_get(id).unwrap().unwrap();
        let pl = n.body.get("placement").unwrap().as_object().unwrap();
        assert!(pl.contains_key("workbench_id"), "{id} missing workbench_id");
        assert!(!pl.contains_key("workspace_id"), "{id} kept workspace_id");
        assert!(!pl.contains_key("workspace_scope"), "{id} kept workspace_scope");
        assert!(!n.tags.iter().any(|t| t.starts_with("view:workspace:")), "{id}: {:?}", n.tags);
        versions.insert(id, n.version);
    }
    let human_n = store.node_get("vi_leg_human").unwrap().unwrap();
    assert_eq!(human_n.body.pointer("/placement/workbench_id"), Some(&json!("Ops-Team")));
    assert_eq!(human_n.body.pointer("/placement/workbench_scope"), Some(&json!("shared")));
    assert!(human_n.has_tag("view:workbench:ops-team"));
    let both_n = store.node_get("vi_leg_both").unwrap().unwrap();
    assert_eq!(both_n.body.pointer("/placement/workbench_id"), Some(&json!("wb-new")));
    assert_eq!(both_n.body.pointer("/placement/workbench_scope"), Some(&json!("personal")));
    assert!(both_n.has_tag("view:workbench:wb-new"));
    assert!(store.node_get("vi_leg_null").unwrap().unwrap().body.pointer("/placement/workbench_scope").is_none());
    assert!(store.node_get("vi_leg_soft").unwrap().unwrap().has_tag("view:workbench:wb-soft"));
    let closed_n = store.node_get("vi_leg_closed").unwrap().unwrap();
    assert!(!closed_n.tags.iter().any(|t| t.starts_with("view:")), "closed tags: {:?}", closed_n.tags);
    let det_n = store.node_get("vi_leg_det").unwrap().unwrap();
    assert!(det_n.has_tag("view:workbench:wb-det") && !det_n.has_tag("view:class:vc_gone"));
    let priv_n = store.node_get("vi_leg_priv").unwrap().unwrap();
    assert!(priv_n.has_tag("visibility:private") && priv_n.has_tag("view:workbench:wb-priv"));
    assert_eq!(priv_n.owner, "human:alice");
    let stray = store.node_get("task-stray-ws").unwrap().unwrap();
    assert_eq!(stray.body, json!({ "title": "keep" }));
    assert_eq!(stray.tags, vec!["task", "view:workbench:custom"]);

    let tags = view_tag_set(&store);
    assert!(!tags.iter().any(|t| t.starts_with("view:workspace:")), "stale tags: {tags:?}");
    let summaries = list_tag_summaries(&store, Some("view:workspace:")).unwrap();
    assert!(summaries.is_empty(), "stale tag summaries: {summaries:?}");

    // Second `store` recovery is strictly idempotent (zero writes, zero version bumps).
    let r_store2 = eng.recover(&store_caller, &cfg, Some(tmp.path()), &ViewRecoverReq::default()).unwrap();
    assert!(r_store2.migrated_instance_ids.is_empty());
    assert!(r_store2.cleaned_tag_node_ids.is_empty());
    for (id, v) in versions {
        assert_eq!(store.node_get(id).unwrap().unwrap().version, v, "{id} version bumped");
    }

    // Reserved prefix guard: bare slug `workbench` and even a forged `workbench:custom` slug never
    // strip `view:workbench:custom`.
    eng.class_save(&owner, &cfg, Some(tmp.path()), &class_req("workbench")).unwrap();
    add_tags(&store, &owner, "task-stray-ws", &["view:workbench"]);
    let wb_plan = plan_for(
        &eng,
        &cfg,
        tmp.path(),
        "vc_workbench",
        InstanceDeletionPolicy::BlockIfActive,
        DataDeletionPolicy::PurgeNow,
    );
    eng.class_delete(
        &owner,
        &cfg,
        Some(tmp.path()),
        &del_req(
            "vc_workbench",
            &wb_plan.plan_hash,
            InstanceDeletionPolicy::BlockIfActive,
            DataDeletionPolicy::PurgeNow,
            Some("workbench"),
        ),
    )
    .unwrap();
    let mut forged = store.node_get("vc_mig").unwrap().unwrap().body;
    forged["id"] = json!("vc_forged_wb");
    forged["slug"] = json!("workbench:custom");
    forged["lifecycle"] = json!("deleted");
    forged.as_object_mut().unwrap().remove("disk_mirror_path");
    put_node(&store, &owner, "vc_forged_wb", &["view_class", "status:deleted"], forged);
    eng.recover(&store_caller, &cfg, Some(tmp.path()), &ViewRecoverReq::default()).unwrap();
    let stray_after = store.node_get("task-stray-ws").unwrap().unwrap();
    assert!(!stray_after.has_tag("view:workbench"));
    assert!(stray_after.has_tag("view:workbench:custom"));
}

#[test]
fn store_recover_without_store_mutable_opt_in_does_not_abort_on_human_tags() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mut reg = GraphSchemaRegistry::new()
        .with_enforce_registered_schemas(true)
        .with_require_non_empty_edge_kinds(true);
    reg.register_node(NodeSchema::new(NodeKind::new("task").unwrap()))
        .unwrap();
    register_views_graph_schemas(&mut reg).unwrap();
    // Deliberately omit `views_protected_writes_rules()` and keep default
    // `store_mutable_view_tags = false`.
    let pw = ProtectedWrites::default().with_schema_registry(reg);
    let hooks =
        StoreHooks::with_default_policy("views-cleanup-no-optin", Arc::clone(&backend), pw)
            .unwrap();
    let store = Arc::new(Store::from_backend(backend).with_hooks(hooks));
    let eng = ViewsEngine::new(store.clone());
    let owner = Caller::new("human:owner");
    let agent = Caller::agent("worker-1").unwrap();
    let store_caller = Caller::store();
    let tmp = TempDir::new().unwrap();

    put_node(&store, &owner, "task-h", &["task", "view:slug:gone_h"], json!({}));
    put_node(&store, &agent, "task-a", &["task", "view:slug:gone_a"], json!({}));

    eng.recover(
        &store_caller,
        &ViewsConfig::default(),
        Some(tmp.path()),
        &ViewRecoverReq::default(),
    )
    .expect("default store_mutable_view_tags=false must not abort mid-batch");
    assert!(store.node_get("task-h").unwrap().unwrap().has_tag("view:slug:gone_h"));
    assert!(!store.node_get("task-a").unwrap().unwrap().has_tag("view:slug:gone_a"));
}
