mod common;

use common::{c_event, c_node, cal, commit1, hs, node_req, read_events, read_node};
use impromptu_store::{
    Caller, CommitError, CommitOp, Handle, MemoryBackend, MemoryStoreOpener, NodeQuery,
    Precondition, Store, StoreAdapter, StoreBackend, StoreConfig, StoreNotification, StoreOpener,
    StoreRead, StoreReadResult, StoreSubscription, StoreTarget,
};
#[cfg(feature = "sqlite")]
use impromptu_store::{DefaultStoreOpener, SqliteBackend};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

async fn recv_2s(sub: &mut StoreSubscription) -> StoreNotification {
    tokio::time::timeout(Duration::from_secs(2), sub.recv()).await.unwrap().unwrap()
}

fn run_cas_and_precondition_parity(b: &dyn StoreBackend) {
    use {CommitOp::*, Precondition::*};
    let h = Handle::Agent("w1".into());
    let ee = |exists| EdgeExists { src: "t-1".into(), dst: h.clone(), kind: None, exists };
    let ops = [
        c_node("t-1", "lead", json!({"title": "p4", "tags": ["rust"]})),
        PutEdge { actor: "lead".into(), src: "t-1".into(), dst: h.clone(), kind: None },
        c_event("handoff", "lead", "agent:w1", json!({"task": "t-1", "tags": ["rust"]})),
    ];
    let r = b.commit(&[NodeVersion { id: "t-1".into(), expected: 0 }, ee(false)], &ops).unwrap();
    assert!(r.nodes.len() == 1 && r.nodes[0].version == 1 && r.edges.len() == 1 && r.head_seq >= 3);
    let r0 = b.commit(&[ee(false)], &[c_node("t-1", "w1", json!({"b": 1}))]);
    assert!(matches!(r0, Err(CommitError::PreconditionFailed(_))));
    let node = read_node(b, "t-1").unwrap();
    assert!(node.version == 1 && node.body["title"] == "p4");
    let pre = [ee(true), NodeVersion { id: "t-1".into(), expected: 1 }];
    let ops2 = [
        DeleteEdge { actor: "w1".into(), src: "t-1".into(), dst: h.clone(), kind: None },
        c_node("t-1", "w1", json!({"title": "p4", "done": true})),
    ];
    let rel = b.commit(&pre, &ops2).unwrap();
    assert!(rel.nodes[0].version == 2 && rel.nodes[0].owner == "lead");
    let del = [DeleteNode { id: "t-1".into(), actor: "lead".into() }];
    let r1 = b.commit(&[ee(true)], &del);
    assert!(matches!(r1, Err(CommitError::PreconditionFailed(_))) && read_node(b, "t-1").is_some());
    b.commit(&[ee(false)], &del).unwrap();
    assert!(read_node(b, "t-1").is_none());
}

async fn run_push_pubsub_parity(b: &dyn StoreBackend) {
    let (mut sub_w1, mut sub_all) =
        (b.subscribe(&hs(&["agent:w1", "role:worker", "node:n-watch"])), b.subscribe_all());
    let miss = b.commit(&[], &[c_event("handoff", "lead", "agent:w2", json!({}))]).unwrap();
    assert!(sub_w1.try_recv().is_none() && recv_2s(&mut sub_all).await.head_seq == miss.head_seq);
    let mut seqs = Vec::new();
    for (op, exp) in [
        (
            c_node("n-watch", "lead", json!({"title": "Watched"})),
            Some(Handle::Node("n-watch".into())),
        ),
        (c_event("handoff", "lead", "role:worker", json!({})), Some(Handle::Role("worker".into()))),
        (c_event("shutdown", "lead", "*", json!({})), None),
    ] {
        let hit = b.commit(&[], &[op]).unwrap();
        let n = recv_2s(&mut sub_w1).await;
        assert!(n.head_seq == hit.head_seq && exp.is_none_or(|h| n.matched_handles == vec![h]));
        seqs.push(hit.head_seq);
    }
    let cu = read_events(b, miss.head_seq, Some(50));
    assert_eq!((cu.len(), cu[0].seq, cu[2].seq), (3, seqs[0], seqs[2]));
    assert_eq!(cu[0].payload.get("body"), Some(&json!({"title": "Watched"})));
    assert!(cu[0].payload.get("body_omitted").is_none());
    assert_eq!(cu[0].payload.get("tags"), Some(&json!([])));
    assert!(cu[0].payload.get("kind").is_none());
}

#[test] // allow_core_test
fn handle_codec_round_trip_and_classification() {
    let cases = [
        ("human:owner", Handle::Human("owner".into()), true),
        ("human:dana", Handle::Human("dana".into()), true),
        ("agent:w1", Handle::Agent("w1".into()), true),
        ("role:worker", Handle::Role("worker".into()), true),
        ("node:n-1", Handle::Node("n-1".into()), false),
    ];
    for (raw, expected, actor) in cases {
        let p = Handle::parse(raw).unwrap();
        assert_eq!((&p, p.as_str().as_str(), p.is_actor()), (&expected, raw, actor));
    }
    assert!(
        Handle::parse("unprefixed").is_err()
            && Handle::parse("human").is_err()
            && Handle::parse("human:").is_err()
            && Handle::parse("agent:").is_err()
            && Handle::parse("tag:rust").is_err()
    );
}

#[test] // allow_core_test
fn backend_cas_and_precondition_parity() {
    run_cas_and_precondition_parity(&MemoryBackend::new());
    #[cfg(feature = "sqlite")]
    {
        let dir = tempfile::tempdir().unwrap();
        run_cas_and_precondition_parity(&SqliteBackend::open_in_memory().unwrap());
        run_cas_and_precondition_parity(&SqliteBackend::open(dir.path().join("cas.db")).unwrap());
    }
}

#[tokio::test] // allow_core_test
async fn backend_push_pubsub_parity() {
    run_push_pubsub_parity(&MemoryBackend::new()).await;
    #[cfg(feature = "sqlite")]
    {
        let dir = tempfile::tempdir().unwrap();
        run_push_pubsub_parity(&SqliteBackend::open_in_memory().unwrap()).await;
        run_push_pubsub_parity(&SqliteBackend::open(dir.path().join("pubsub.db")).unwrap()).await;
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test] // allow_core_test
async fn sqlite_cross_connection_wal_wakeup_delivers_push_notification() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("wal_pubsub.db");
    let (reader, writer) = (SqliteBackend::open(&db).unwrap(), SqliteBackend::open(&db).unwrap());
    let mut sub = reader.subscribe(&[Handle::Agent("w9".into())]);
    let c =
        writer.commit(&[], &[c_event("handoff", "lead", "agent:w9", json!({"msg": "x"}))]).unwrap();
    let n = recv_2s(&mut sub).await;
    assert_eq!((n.head_seq, n.matched_handles), (c.head_seq, vec![Handle::Agent("w9".into())]));
    let evs = read_events(&reader, 0, Some(10));
    assert_eq!((evs.len(), &evs[0].payload["msg"]), (1, &json!("x")));
}

#[test] // allow_core_test
fn store_open_in_memory_file_and_from_backend_facade_parity() {
    let alice = cal("alice");
    #[cfg_attr(not(feature = "sqlite"), allow(unused_mut))]
    let mut stores = vec![impromptu_store::in_memory_store(), Store::from_backend(Arc::new(MemoryBackend::new()))];
    #[cfg(feature = "sqlite")]
    let _dir = {
        let dir = tempfile::tempdir().unwrap();
        stores.push(impromptu_store::open_sqlite_in_memory().unwrap());
        stores.push(impromptu_store::open_sqlite_store(dir.path().join("facade.db")).unwrap());
        stores.push(Store::from_backend(Arc::new(SqliteBackend::open_in_memory().unwrap())));
        dir
    };
    for s in stores {
        let req = node_req(Some("n-1"), json!({"s": 1}), Some(0));
        assert!(s.node_put(&alice, req).unwrap().version == 1);
        let q = (
            s.node_query(NodeQuery::default()).unwrap().len(),
            s.events_since(0, None).unwrap().len(),
        );
        assert_eq!(q, (1, 1));
        assert!(s.node_delete(&alice, "n-1", Some(1)).unwrap());
        assert!(s.node_get("n-1").unwrap().is_none());
    }
}

#[tokio::test] // allow_core_test
async fn event_handle_matching_covers_human_agent_role_node_and_wildcard() {
    async fn check(backend: Arc<dyn StoreBackend>, k: &str) {
        let mut sub_g = backend.subscribe(&hs(&["agent:w1", "role:worker", "node:n-gpu"]));
        let mut sub_c = backend.subscribe(&hs(&["node:n-cpu"]));
        let tc =
            commit1(&*backend, c_event(k, "agent:lead", "node:n-gpu", json!({"model": "m-gpu"})));
        let n = recv_2s(&mut sub_g).await;
        assert!(sub_c.try_recv().is_none() && n.head_seq == tc.head_seq);
        assert_eq!(n.matched_handles, vec![Handle::Node("n-gpu".into())]);
        let (store, human) = (Store::from_backend(Arc::clone(&backend)), Caller::new("human:owner"));
        for (tgt, m) in [("agent:w1", "m-w1"), ("role:worker", "m-role"), ("*", "m-all")] {
            store.emit_event(&human, k, tgt, Some(json!({"model": m}))).unwrap();
        }
        let tgts: Vec<_> =
            store.events_since(0, None).unwrap().into_iter().map(|e| e.target).collect();
        assert_eq!(tgts, ["node:n-gpu", "agent:w1", "role:worker", "*"]);
        commit1(
            &*backend,
            CommitOp::PutNode {
                id: Some("custom-parity".into()),
                tags: vec!["task".into()],
                owner: "human:owner".into(),
                body: json!({"v": 1}),
            },
        );
        let StoreReadResult::Nodes(got) = backend
            .read(StoreRead::Nodes { owner: None, tags: vec!["task".into()], order_by: None, limit: None, any_tags: Vec::new(), exclude_tags: Vec::new() })
            .unwrap()
        else {
            panic!("expected Nodes");
        };
        assert_eq!(got.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), vec!["custom-parity"]);
    }
    check(Arc::new(MemoryBackend::new()), "handoff").await;
    #[cfg(feature = "sqlite")]
    {
        let dir = tempfile::tempdir().unwrap();
        check(Arc::new(SqliteBackend::open_in_memory().unwrap()), "handoff").await;
        check(Arc::new(SqliteBackend::open(dir.path().join("handles.db")).unwrap()), "handoff")
            .await;
    }
}

impromptu_store::store_table! {
    struct ParityItem {
        table: "parity_items",
        pk: id,
        versioned: true,
        columns: {
            id: Text,
            score: Int,
            active: Bool,
            payload: Json,
            tag: Option<Text>,
        },
        indexes: [
            idx_parity_score(score),
            unique idx_parity_tag(tag),
        ],
    }
}

#[tokio::test] // allow_core_test
async fn orm_table_commit_cas_and_pubsub_parity() {
    use impromptu_store::{Filter, OrderBy, StoreRecord, TableQuery};
    #[cfg_attr(not(feature = "sqlite"), allow(unused_mut))]
    let mut backends: Vec<Arc<dyn StoreBackend>> = vec![Arc::new(MemoryBackend::new())];
    #[cfg(feature = "sqlite")]
    let _dir = {
        let dir = tempfile::tempdir().unwrap();
        backends.push(Arc::new(SqliteBackend::open_in_memory().unwrap()));
        backends.push(Arc::new(SqliteBackend::open(dir.path().join("orm.db")).unwrap()));
        dir
    };
    for backend in backends {
        let store = Store::from_backend(Arc::clone(&backend));
        let lead = cal("lead");
        store.ensure_record_table::<ParityItem>().unwrap();
        let mut sub_all = store.subscribe_all().unwrap();
        let item1 = ParityItem {
            id: "i1".into(),
            score: 10,
            active: true,
            payload: json!({"k": "v1"}),
            tag: Some("alpha".into()),
        };
        let v1 = store.table_put(&lead, &item1, Some(0), false).unwrap();
        assert_eq!(v1.version, 1);
        let note = recv_2s(&mut sub_all).await;
        assert_eq!(note.head_seq, 1);

        // Silent patch updates fields & version without emitting events.
        let mut patch = std::collections::BTreeMap::new();
        patch.insert("score".into(), 42i64.into());
        patch.insert("active".into(), false.into());
        let v2 = store.table_patch::<ParityItem>(&lead, "i1", patch, Some(1), true).unwrap();
        assert_eq!((v2.version, v2.record.score, v2.record.active), (2, 42, false));
        assert!(sub_all.try_recv().is_none(), "silent patch must not wake pubsub");
        assert_eq!(store.head_seq().unwrap(), 1);

        // Stale TableVersion CAS fails without mutating state.
        let err = store.table_put(&lead, &item1, Some(1), false).unwrap_err();
        assert!(err.contains("CAS conflict"), "{err}");

        // Atomic multi-table commit: TablePut + PutNode.
        let item2 = ParityItem {
            id: "i2".into(),
            score: 99,
            active: true,
            payload: json!({"k": "v2"}),
            tag: None,
        };
        let multi = store
            .commit(
                &[Precondition::TableVersion {
                    table: ParityItem::SCHEMA.name.into(),
                    pk: "i1".into(),
                    expected: 2,
                }],
                &[
                    CommitOp::TablePut {
                        table: ParityItem::SCHEMA.name.into(),
                        pk: item2.primary_key_val(),
                        values: item2.to_columns().unwrap(),
                        actor: "lead".into(),
                        silent: false,
                    },
                    CommitOp::PutNode {
                        id: Some("n-linked".into()),
                        tags: vec!["task".into()],
                        owner: "lead".into(),
                        body: json!({"item": "i2"}),
                    },
                ],
            )
            .unwrap();
        assert_eq!((multi.table_rows.len(), multi.nodes.len(), multi.events.len()), (1, 1, 2));

        let rows = store
            .table_query::<ParityItem>(
                TableQuery::new()
                    .filter(Filter::gte("score", 10i64))
                    .filter(Filter::is_null("tag"))
                    .order_by(OrderBy::desc("score")),
            )
            .unwrap();
        assert_eq!(rows, vec![item2]);
        let vrows = store
            .table_query_versioned::<ParityItem>(TableQuery::new().order_by(OrderBy::asc("id")))
            .unwrap();
        assert_eq!(vrows.len(), 2);

        assert!(store.table_delete::<ParityItem>(&lead, "i1", Some(2), true).unwrap());
        assert!(!store.table_delete::<ParityItem>(&lead, "i1", None, true).unwrap());
        assert!(store.table_get::<ParityItem>("i1").unwrap().is_none());
    }
}

#[test]
fn try_table_backend_parity_tolerates_unregistered_tables() {
    #[cfg_attr(not(feature = "sqlite"), allow(unused_mut))]
    let mut backends: Vec<Arc<dyn StoreBackend>> = vec![Arc::new(MemoryBackend::new())];
    #[cfg(feature = "sqlite")]
    let _dir = {
        let dir = tempfile::tempdir().unwrap();
        backends.push(Arc::new(SqliteBackend::open_in_memory().unwrap()));
        backends.push(Arc::new(SqliteBackend::open(dir.path().join("try_par.db")).unwrap()));
        dir
    };
    for backend in backends {
        let store = Store::from_backend(backend);
        assert!(store.try_table_get::<ParityItem>("missing").unwrap().is_none());
        assert!(store
            .try_table_query::<ParityItem>(impromptu_store::TableQuery::new())
            .unwrap()
            .is_empty());

        let item = ParityItem {
            id: "p1".into(),
            score: 5,
            active: true,
            payload: json!({"ok": true}),
            tag: None,
        };
        store.table_put(&cal("lead"), &item, Some(0), true).unwrap();
        assert_eq!(store.try_table_get::<ParityItem>("p1").unwrap(), Some(item.clone()));
        assert_eq!(
            store
                .try_table_filter::<ParityItem>(impromptu_store::Filter::eq("active", true))
                .unwrap(),
            vec![item]
        );
    }
}

#[test]
fn memory_backend_unique_constraint_atomic_rollback_and_schema_drift() {
    use impromptu_store::{ColSpec, ColType, StoreRecord, TableSpec};

    let b = MemoryBackend::new();
    let store = Store::from_backend(Arc::new(b.clone()));
    store.ensure_record_table::<ParityItem>().unwrap();
    let lead = cal("lead");

    let a = ParityItem {
        id: "a".into(),
        score: 1,
        active: true,
        payload: json!({}),
        tag: Some("uniq".into()),
    };
    let b_row = ParityItem {
        id: "b".into(),
        score: 2,
        active: true,
        payload: json!({}),
        tag: Some("uniq".into()),
    };
    store.table_put(&lead, &a, Some(0), false).unwrap();

    // Unique violation mid-batch rolls back earlier PutNode in the same commit!
    let res = store.commit(
        &[],
        &[
            CommitOp::PutNode {
                id: Some("rolled-back-node".into()),
                tags: vec!["task".into()],
                owner: "lead".into(),
                body: json!({"x": 1}),
            },
            CommitOp::TablePut {
                table: "parity_items".into(),
                pk: b_row.primary_key_val(),
                values: b_row.to_columns().unwrap(),
                actor: "lead".into(),
                silent: false,
            },
        ],
    );
    assert!(res.is_err());
    assert!(store.node_get("rolled-back-node").unwrap().is_none());
    assert_eq!(store.head_seq().unwrap(), 1);

    // NULL values in unique columns do not collide.
    let n1 = ParityItem { id: "n1".into(), tag: None, ..a.clone() };
    let n2 = ParityItem { id: "n2".into(), tag: None, ..b_row };
    store.table_put(&lead, &n1, Some(0), true).unwrap();
    store.table_put(&lead, &n2, Some(0), true).unwrap();

    // Additive column migration succeeds; type drift fails loudly.
    let mut extended = TableSpec::from(&ParityItem::SCHEMA);
    extended.columns.push(ColSpec::nullable("extra", ColType::Text));
    b.ensure_table_spec(&extended).unwrap();
    let mut drifted = extended.clone();
    drifted.columns[1].ty = ColType::Text;
    assert!(b.ensure_table_spec(&drifted).unwrap_err().contains("schema drift"));

    // Re-registering narrower base schema retains previously added column `extra` (additive parity).
    b.ensure_table_spec(&TableSpec::from(&ParityItem::SCHEMA)).unwrap();
    let mut vals_with_extra = ParityItem {
        id: "with_extra".into(),
        score: 7,
        active: true,
        payload: json!({}),
        tag: None,
    }
    .to_columns()
    .unwrap();
    vals_with_extra.insert("extra".into(), impromptu_store::SqlVal::Text("kept".into()));
    store
        .commit(
            &[],
            &[CommitOp::TablePut {
                table: "parity_items".into(),
                pk: impromptu_store::SqlVal::Text("with_extra".into()),
                values: vals_with_extra,
                actor: "lead".into(),
                silent: true,
            }],
        )
        .unwrap();
    let row = match b
        .read(StoreRead::TableGet {
            table: "parity_items".into(),
            pk: impromptu_store::SqlVal::Text("with_extra".into()),
        })
        .unwrap()
    {
        StoreReadResult::TableRow(Some(r)) => r,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(row.columns.get("extra"), Some(&impromptu_store::SqlVal::Text("kept".into())));

    // Adding a new unique index over existing duplicate non-null rows fails cleanly without mutating spec.
    let mut dup_idx = extended;
    dup_idx
        .indexes
        .push(impromptu_store::IndexSpec::unique("idx_parity_active_uniq", vec!["active".into()]));
    assert!(b.ensure_table_spec(&dup_idx).unwrap_err().contains("UNIQUE constraint failed"));
}

#[test]
fn noop_backend_discards_writes_and_returns_empty_reads() {
    let store = Store::noop();
    store.ensure_record_table::<ParityItem>().unwrap();
    let res = store
        .commit(
            &[],
            &[
                c_node("n-noop", "lead", json!({"a": 1})),
                c_event("ping", "lead", "agent:w1", json!({"hi": 1})),
            ],
        )
        .unwrap();
    assert_eq!(res.head_seq, 0);
    assert!(res.nodes.is_empty() && res.events.is_empty());
    assert!(store.node_get("n-noop").unwrap().is_none());
    assert!(store.node_query(NodeQuery::default()).unwrap().is_empty());
    assert!(store.events_since(0, None).unwrap().is_empty());
    assert_eq!(store.head_seq().unwrap(), 0);
    assert!(store.try_table_get::<ParityItem>("missing").unwrap().is_none());
    assert!(store
        .try_table_query::<ParityItem>(impromptu_store::TableQuery::new())
        .unwrap()
        .is_empty());
}

#[test]
fn store_target_and_opener_dispatch() {
    assert_eq!(StoreTarget::parse("memory").unwrap(), StoreTarget::Memory);
    assert_eq!(StoreTarget::parse("memory://").unwrap(), StoreTarget::Memory);
    assert_eq!(
        StoreTarget::parse("remote://proj/inst/db").unwrap(),
        StoreTarget::Uri("remote://proj/inst/db".into())
    );
    assert_eq!(
        StoreTarget::parse("sqlite:///tmp/test.db").unwrap(),
        StoreTarget::Sqlite("/tmp/test.db".into())
    );
    assert!(StoreTarget::parse("   ").is_err());

    let mem_opener = MemoryStoreOpener;
    let s = mem_opener.open(&StoreTarget::Memory).unwrap();
    s.node_put(&cal("a"), node_req(Some("n1"), json!({"ok": true}), Some(0))).unwrap();
    assert!(s.node_get("n1").unwrap().is_some());
    assert!(mem_opener.open(&StoreTarget::Uri("remote://x".into())).is_err());

    #[cfg(feature = "sqlite")]
    {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("opened.db");
        let opener = DefaultStoreOpener;
        let sq = opener.open(&StoreTarget::Sqlite(db.clone())).unwrap();
        assert_eq!(sq.path(), Some(db.as_path()));
        assert!(opener.open(&StoreTarget::Memory).unwrap().path().is_none());
        assert!(opener.open(&StoreTarget::Uri("remote://x".into())).is_err());
    }

    struct CustomUriOpener;
    impl StoreOpener for CustomUriOpener {
        fn open(&self, target: &StoreTarget) -> Result<Store, String> {
            match target {
                StoreTarget::Uri(u) if u == "custom://mem" => Ok(impromptu_store::in_memory_store()),
                other => MemoryStoreOpener.open(other),
            }
        }
    }
    let cfg = StoreConfig { path: Some("custom://mem".into()), ..Default::default() };
    let (adapter, primary) =
        StoreAdapter::from_config_with_opener(&cfg, &CustomUriOpener).unwrap().unwrap();
    assert_eq!(adapter.stores().len(), 1);
    assert!(primary.path().is_none());
}

fn assert_protected_write_gate_parity(store: &Store) {
    use impromptu_store::{human_caller, plugin_caller, ColDef, ColType, SqlVal, TableSchema};
    use std::collections::BTreeMap;
    static TAGS_COLS: &[ColDef] = &[
        ColDef::new("name", ColType::Text),
        ColDef::new("description", ColType::Text),
        ColDef::nullable("alias_of", ColType::Text),
        ColDef::new("created_at", ColType::Int),
    ];
    static NODE_TAGS_COLS: &[ColDef] = &[
        ColDef::new("id", ColType::Text),
        ColDef::new("node_id", ColType::Text),
        ColDef::new("tag", ColType::Text),
        ColDef::new("source", ColType::Text),
        ColDef::new("created_at", ColType::Int),
    ];
    store
        .ensure_table(&TableSchema {
            name: "tags",
            primary_key: "name",
            columns: TAGS_COLS,
            indexes: &[],
            versioned: true,
        })
        .unwrap();
    store
        .ensure_table(&TableSchema {
            name: "node_tags",
            primary_key: "id",
            columns: NODE_TAGS_COLS,
            indexes: &[],
            versioned: true,
        })
        .unwrap();
    let agent = Caller::new("worker1");
    let plugin = plugin_caller();
    let human = human_caller();

    assert!(store
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("tool:bash".into()),
                tags: vec!["tool".into()],
                owner: "worker1".into(),
                body: json!({"name": "bash"}),
            }],
        )
        .is_err());

    store.node_put(&plugin, node_req(Some("tool:bash"), json!({"name": "bash"}), None)).unwrap();
    // Cannot overwrite existing tool:* node as agent even with kind=None.
    assert!(store.node_put(&agent, node_req(Some("tool:bash"), json!({"x": 1}), None)).is_err());

    impromptu_store::seed_store_owner(store.backend().as_ref(), "human:owner").unwrap();
    store.node_add_tags(&human, "tool:bash", vec!["risk:one-way".into()], None).unwrap();
    // Agent cannot add or remove tags on protected `tool:*` nodes or remove `store`-provenance tags.
    assert!(store.node_add_tags(&agent, "tool:bash", vec!["benign".into()], None).is_err());
    assert!(store.node_remove_tags(&agent, "tool:bash", vec!["risk:one-way".into()], None).is_err());
    // Store-provenance tag on an agent-owned node cannot be removed by the agent owner.
    store.node_put(&agent, node_req(Some("task-1"), json!({"t": 1}), None)).unwrap();
    store.node_add_tags(&plugin, "task-1", vec!["verified".into()], None).unwrap();
    assert!(store.node_remove_tags(&agent, "task-1", vec!["verified".into()], None).is_err());
    assert!(store.node_get("task-1").unwrap().unwrap().has_tag("verified"));
    // Agent cannot write to human-only table `tool_grants`.
    assert!(store
        .commit(
            &[],
            &[CommitOp::TableDelete {
                table: "tool_grants".into(),
                pk: SqlVal::Text("grant-1".into()),
                actor: "worker1".into(),
                silent: false,
            }],
        )
        .is_err());
    assert!(store.node_get("tool:bash").unwrap().unwrap().has_tag("risk:one-way"));
    // Agent cannot add/remove protected node tags, `role:*`/`policy:*`/`elevation:*`, or `human`.
    for bad in [
        "role:admin",
        "role:worker",
        "policy:strict",
        "elevation:sudo",
        "pinned",
        "disabled",
        "tool",
        "human",
    ] {
        assert!(
            store.node_add_tags(&agent, "task-1", vec![bad.into()], None).is_err(),
            "agent must not add protected tag {bad}"
        );
    }

    // P1 parity: agent cannot alias "disabled" via TablePatch.
    assert!(store
        .commit(
            &[],
            &[CommitOp::TablePatch {
                table: "tags".into(),
                pk: SqlVal::Text("disabled".into()),
                fields: BTreeMap::from([("alias_of".into(), SqlVal::Text("benign".into()))]),
                actor: "worker1".into(),
                silent: false,
            }],
        )
        .is_err());
}

#[test]
fn protected_write_gate_backend_parity() {
    assert_protected_write_gate_parity(&impromptu_store::in_memory_store());
    #[cfg(feature = "sqlite")]
    {
        let dir = tempfile::tempdir().unwrap();
        assert_protected_write_gate_parity(&impromptu_store::open_sqlite_store(dir.path().join("prot.db")).unwrap());
    }
}

fn assert_tagged_page_and_incoming_tree_parity(store: &Store, clock: &std::sync::atomic::AtomicI64, label: &str) {
    use impromptu_store::{
        IncomingSummarySpec, IncomingTreeQuery, OutEdgeTargetFilter, TagExclusion, TaggedPageQuery,
    };
    use std::sync::atomic::Ordering;

    let alice = Caller::new("human:alice");
    let bob = Caller::new("agent:bob");
    let carol = Caller::new("agent:carol");
    let dave = Caller::new("agent:dave");

    // 1. Seed sparse roots (with same-ts tie and a late-added channel tag whose created_at differs).
    clock.store(100, Ordering::Relaxed);
    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("sp-A".into()),
                    tags: vec!["message".into(), "channel:sparse".into()],
                    owner: alice.principal.clone(),
                    body: json!({"body": "A"}),
                },
                CommitOp::PutNode {
                    id: Some("sp-a".into()),
                    tags: vec!["message".into(), "channel:sparse".into()],
                    owner: alice.principal.clone(),
                    body: json!({"body": "a"}),
                },
                CommitOp::PutNode {
                    id: Some("sp-late".into()),
                    tags: vec!["message".into()],
                    owner: alice.principal.clone(),
                    body: json!({"body": "late"}),
                },
                CommitOp::PutNode {
                    id: Some("task-1".into()),
                    tags: vec!["task".into()],
                    owner: alice.principal.clone(),
                    body: json!({"title": "t1"}),
                },
            ],
        )
        .unwrap();
    clock.store(999, Ordering::Relaxed);
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::AddTags {
                id: "sp-late".into(),
                tags: vec!["channel:sparse".into()],
                actor: alice.principal.clone(),
            }],
        )
        .unwrap();

    // 2. Seed main roots (untagged + channel:main + task-linked untyped edge) and a newer sparse root.
    clock.store(200, Ordering::Relaxed);
    store
        .commit_as(
            &alice,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("sp-new".into()),
                    tags: vec!["message".into(), "channel:sparse".into()],
                    owner: alice.principal.clone(),
                    body: json!({"body": "new"}),
                },
                CommitOp::PutNode {
                    id: Some("m-1".into()),
                    tags: vec!["message".into()],
                    owner: alice.principal.clone(),
                    body: json!({"body": "untagged"}),
                },
                CommitOp::PutNode {
                    id: Some("m-2".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: alice.principal.clone(),
                    body: json!({"body": "tagged"}),
                },
                CommitOp::PutNode {
                    id: Some("m-task-audit".into()),
                    tags: vec!["message".into()],
                    owner: alice.principal.clone(),
                    body: json!({"body": "audit", "node_id": "task-1"}),
                },
                CommitOp::PutEdge {
                    actor: alice.principal.clone(),
                    src: "m-task-audit".into(),
                    dst: Handle::Node("task-1".into()),
                    kind: None,
                },
                CommitOp::PutNode {
                    id: Some("m-dual".into()),
                    tags: vec!["message".into(), "post".into()],
                    owner: alice.principal.clone(),
                    body: json!({"body": "dual"}),
                },
                CommitOp::PutNode {
                    id: Some("p-note".into()),
                    tags: vec!["post".into(), "note".into()],
                    owner: alice.principal.clone(),
                    body: json!({"body": "excluded note"}),
                },
                CommitOp::PutNode {
                    id: Some("m-note".into()),
                    tags: vec!["message".into(), "note".into()],
                    owner: alice.principal.clone(),
                    body: json!({"body": "kept message+note"}),
                },
            ],
        )
        .unwrap();

    // 3. Flat replies on m-1 (same-ts ties + duplicate edge kinds for r-1 + deleted r-del).
    clock.store(300, Ordering::Relaxed);
    for (caller, id) in [(&bob, "r-1"), (&carol, "r-2"), (&dave, "r-3"), (&alice, "r-del")] {
        store
            .commit_as(
                caller,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: vec!["message".into()],
                        owner: caller.principal.clone(),
                        body: json!({"body": id}),
                    },
                    CommitOp::PutEdge {
                        actor: caller.principal.clone(),
                        src: id.into(),
                        dst: Handle::Node("m-1".into()),
                        kind: Some("reply_to".into()),
                    },
                ],
            )
            .unwrap();
    }
    clock.store(350, Ordering::Relaxed);
    store
        .commit_as(
            &bob,
            &[],
            &[
                // Duplicate untyped edge on r-1 at a later ts must not duplicate r-1 or move its ts.
                CommitOp::PutEdge {
                    actor: bob.principal.clone(),
                    src: "r-1".into(),
                    dst: Handle::Node("m-1".into()),
                    kind: None,
                },
            ],
        )
        .unwrap();
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::DeleteNode { id: "r-del".into(), actor: alice.principal.clone() }],
        )
        .unwrap();

    // 4. Nested replies on m-2 with an excluded `channel:plug` subtree + untyped reply edge.
    clock.store(400, Ordering::Relaxed);
    store
        .commit_as(
            &bob,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("nr-1".into()),
                    tags: vec!["message".into()],
                    owner: bob.principal.clone(),
                    body: json!({"body": "nr1"}),
                },
                CommitOp::PutEdge {
                    actor: bob.principal.clone(),
                    src: "nr-1".into(),
                    dst: Handle::Node("m-2".into()),
                    kind: None,
                },
                CommitOp::PutNode {
                    id: Some("nr-plug".into()),
                    tags: vec!["message".into(), "channel:plug".into()],
                    owner: bob.principal.clone(),
                    body: json!({"body": "plug"}),
                },
                CommitOp::PutEdge {
                    actor: bob.principal.clone(),
                    src: "nr-plug".into(),
                    dst: Handle::Node("m-2".into()),
                    kind: Some("reply_to".into()),
                },
            ],
        )
        .unwrap();
    clock.store(401, Ordering::Relaxed);
    store
        .commit_as(
            &carol,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("nr-2".into()),
                    tags: vec!["message".into()],
                    owner: carol.principal.clone(),
                    body: json!({"body": "nr2"}),
                },
                CommitOp::PutEdge {
                    actor: carol.principal.clone(),
                    src: "nr-2".into(),
                    dst: Handle::Node("nr-1".into()),
                    kind: Some("reply_to".into()),
                },
                CommitOp::PutNode {
                    id: Some("nr-plug-child".into()),
                    tags: vec!["message".into()],
                    owner: carol.principal.clone(),
                    body: json!({"body": "pruned"}),
                },
                CommitOp::PutEdge {
                    actor: carol.principal.clone(),
                    src: "nr-plug-child".into(),
                    dst: Handle::Node("nr-plug".into()),
                    kind: Some("reply_to".into()),
                },
            ],
        )
        .unwrap();

    // 5. Invalid cursor (before_id without before_ts) rejected.
    assert!(
        store
            .query_tagged_page(&TaggedPageQuery {
                tag: "message".into(),
                before_id: Some("m-1".into()),
                ..Default::default()
            })
            .is_err(),
        "{label}: expected invalid cursor error"
    );

    // 6. Sparse channel page orders by primary `message` tag ts (sp-late stays at ts=100, not 999).
    let mut sp_ids = Vec::new();
    let (mut bts, mut bid) = (None, None);
    for _ in 0..5 {
        let page = store
            .query_tagged_page(&TaggedPageQuery {
                tag: "message".into(),
                require_tags: vec!["channel:sparse".into()],
                before_ts: bts,
                before_id: bid.clone(),
                limit: Some(2),
                ..Default::default()
            })
            .unwrap();
        sp_ids.extend(page.items.iter().map(|i| i.node.id.clone()));
        if page.exhausted {
            break;
        }
        bts = page.next_before_ts;
        bid = page.next_before_id;
    }
    assert_eq!(sp_ids, vec!["sp-new", "sp-late", "sp-a", "sp-A"], "{label}: sparse order");

    // 7. Main roots exclude sparse, plug, post (dual), typed replies, and untyped replies to messages,
    //    while keeping untyped task-linked audit root and computing accurate incoming summaries.
    let reply_kinds = vec!["".into(), "reply_to".into()];
    let main_page = store
        .query_tagged_page(&TaggedPageQuery {
            tag: "message".into(),
            exclusion: TagExclusion {
                exclude_tags: vec!["channel:sparse".into(), "channel:plug".into(), "post".into()],
                ..Default::default()
            },
            exclude_out_edge_kinds: vec!["reply_to".into()],
            exclude_out_edge_to_tagged: vec![OutEdgeTargetFilter {
                kinds: vec!["".into()],
                target_any_tags: vec!["message".into()],
                target_exclude_tags: Vec::new(),
            }],
            limit: Some(10),
            include_out_edges: true,
            include_tag_entries: true,
            incoming_summary: Some(IncomingSummarySpec {
                edge_kinds: reply_kinds.clone(),
                exclusion: TagExclusion {
                    exclude_tags: vec!["channel:plug".into()],
                    ..Default::default()
                },
                max_owners: 2,
                max_descendants: Some(100),
            }),
            ..Default::default()
        })
        .unwrap();
    assert!(main_page.exhausted, "{label}");
    let main_ids: Vec<&str> = main_page.items.iter().map(|i| i.node.id.as_str()).collect();
    assert_eq!(main_ids, vec!["m-task-audit", "m-note", "m-2", "m-1"], "{label}: main roots");
    assert_eq!(main_page.items[0].out_edges.len(), 1, "{label}: task-audit out edge");
    assert!(!main_page.items[0].tag_entries.is_empty(), "{label}: tag entries");
    let s1 = main_page.items[3].incoming_summary.as_ref().expect("m-1 summary");
    assert_eq!((s1.count, s1.last_created_at, s1.last_id.as_deref()), (3, Some(300), Some("r-3")), "{label}");
    assert_eq!(s1.owners, vec!["agent:bob", "agent:carol"], "{label}: m-1 owners capped at 2");
    let s2 = main_page.items[2].incoming_summary.as_ref().expect("m-2 summary");
    assert_eq!((s2.count, s2.last_created_at, s2.last_id.as_deref()), (2, Some(401), Some("nr-2")), "{label}");
    assert_eq!(s2.owners, vec!["agent:bob", "agent:carol"], "{label}: m-2 owners");

    // 8. Conditional exclusion on `post` stream drops `p-note` but keeps `m-dual`.
    let post_page = store
        .query_tagged_page(&TaggedPageQuery {
            tag: "post".into(),
            exclusion: TagExclusion {
                exclude_tags: Vec::new(),
                unless_tag: Some("message".into()),
                conditional_exclude_tags: vec!["note".into()],
            },
            ..Default::default()
        })
        .unwrap();
    let post_ids: Vec<&str> = post_page.items.iter().map(|i| i.node.id.as_str()).collect();
    assert_eq!(post_ids, vec!["m-dual"], "{label}: conditional post exclusion");

    // 9. Flat incoming tree paginates same-ts ties with duplicate edge dedup and skips deleted node.
    let t1 = store
        .query_incoming_tree(&IncomingTreeQuery {
            root_id: "m-1".into(),
            edge_kinds: reply_kinds.clone(),
            limit: Some(2),
            include_tag_entries: true,
            ..Default::default()
        })
        .unwrap();
    assert!(t1.has_more, "{label}");
    assert_eq!(t1.items.iter().map(|i| i.node.id.as_str()).collect::<Vec<_>>(), vec!["r-2", "r-3"], "{label}");
    assert!(t1.tag_entries.iter().any(|e| e.node_id == "m-1"), "{label}: root tag entries");
    let t2 = store
        .query_incoming_tree(&IncomingTreeQuery {
            root_id: "m-1".into(),
            edge_kinds: reply_kinds.clone(),
            before_ts: t1.next_before_ts,
            before_id: t1.next_before_id,
            limit: Some(2),
            ..Default::default()
        })
        .unwrap();
    assert!(!t2.has_more && t2.next_before_ts.is_none(), "{label}");
    assert_eq!(t2.items.iter().map(|i| i.node.id.as_str()).collect::<Vec<_>>(), vec!["r-1"], "{label}");
    assert_eq!(t2.items[0].edge.created_at, 300, "{label}: earliest edge ts kept");

    // 10. Nested incoming tree prunes `nr-plug` and its child `nr-plug-child`.
    let nt = store
        .query_incoming_tree(&IncomingTreeQuery {
            root_id: "m-2".into(),
            edge_kinds: reply_kinds,
            exclusion: TagExclusion { exclude_tags: vec!["channel:plug".into()], ..Default::default() },
            limit: Some(10),
            ..Default::default()
        })
        .unwrap();
    assert!(!nt.has_more, "{label}");
    assert_eq!(nt.items.iter().map(|i| i.node.id.as_str()).collect::<Vec<_>>(), vec!["nr-1", "nr-2"], "{label}");

    // 11. Sparse `StoreRead::Nodes` returns exact matches without missing tags.
    let sparse_nodes = store
        .node_query(NodeQuery { tags: vec!["channel:sparse".into()], ..Default::default() })
        .unwrap();
    assert_eq!(sparse_nodes.len(), 4, "{label}: sparse node_query");
    let empty_nodes = store
        .node_query(NodeQuery { tags: vec!["channel:nonexistent".into()], ..Default::default() })
        .unwrap();
    assert!(empty_nodes.is_empty(), "{label}: empty node_query");
}

#[test]
fn tagged_page_and_incoming_tree_backend_parity() {
    use std::sync::atomic::{AtomicI64, Ordering};

    let mc = Arc::new(AtomicI64::new(0));
    let mc2 = Arc::clone(&mc);
    let mem_backend = Arc::new(MemoryBackend::new().with_clock(Arc::new(move || mc2.load(Ordering::Relaxed))));
    assert_tagged_page_and_incoming_tree_parity(&Store::from_backend(mem_backend), &mc, "memory");

    #[cfg(feature = "sqlite")]
    {
        let sc = Arc::new(AtomicI64::new(0));
        let sc2 = Arc::clone(&sc);
        let dir = tempfile::tempdir().unwrap();
        let sq_backend = Arc::new(
            SqliteBackend::open(dir.path().join("page.db"))
                .unwrap()
                .with_clock(Arc::new(move || sc2.load(Ordering::Relaxed))),
        );
        assert_tagged_page_and_incoming_tree_parity(&Store::from_backend(sq_backend), &sc, "sqlite");

        // Also verify OOP RPC forwarding over `store/tagged_page` and `store/incoming_tree`.
        let rc = Arc::new(AtomicI64::new(0));
        let rc2 = Arc::clone(&rc);
        let rpc_sq: Arc<dyn StoreBackend> = Arc::new(
            SqliteBackend::open(dir.path().join("rpc_page.db"))
                .unwrap()
                .with_clock(Arc::new(move || rc2.load(Ordering::Relaxed))),
        );
        struct FixedOpener(Arc<dyn StoreBackend>);
        impl impromptu_store::StoreServerOpener for FixedOpener {
            fn open(
                &self,
                _params: &impromptu_store::StoreOpenParams,
            ) -> Result<impromptu_store::OpenedStore, impromptu_core::rpc::RpcError> {
                Ok(impromptu_store::OpenedStore {
                    backend: Arc::clone(&self.0),
                    backend_name: "sqlite".into(),
                    path: None,
                    shared_hooks: None,
                })
            }
        }
        let opener: Arc<dyn impromptu_store::StoreServerOpener> = Arc::new(FixedOpener(rpc_sq));
        let rpc_backend = impromptu_store::connect_in_process_for_test(
            opener,
            impromptu_store::StoreOpenParams { target: "memory".into(), ..Default::default() },
        )
        .unwrap();
        assert_tagged_page_and_incoming_tree_parity(&Store::from_backend(Arc::new(rpc_backend)), &rc, "rpc-sqlite");
    }
}

#[test]
fn nodes_order_by_and_limit_backend_parity() {
    use impromptu_store::{NodeOrderBy, NodePutReq};
    use std::sync::atomic::{AtomicI64, Ordering};

    fn run_case(backend: Arc<dyn StoreBackend>, clock: &AtomicI64, label: &str) {
        let store = Store::from_backend(Arc::clone(&backend));
        let owner = Caller::new("human:owner");
        // Seed out-of-ID-order timestamps plus an exact timestamp tie (`ts == 300`).
        for (id, ts, tags) in [
            ("n-delta", 200i64, vec!["message", "alpha"]),
            ("n-alpha", 500, vec!["message", "alpha"]),
            ("n-echo", 100, vec!["message", "beta"]),
            ("n-charlie", 300, vec!["message", "beta"]),
            ("n-bravo", 300, vec!["message", "alpha"]),
            ("n-skip", 999, vec!["message", "alpha", "archived"]),
        ] {
            clock.store(ts, Ordering::Relaxed);
            store
                .node_put(
                    &owner,
                    NodePutReq {
                        id: Some(id.into()),
                        tags: tags.into_iter().map(String::from).collect(),
                        body: json!({ "ts": ts }),
                        expected_version: None,
                    },
                )
                .unwrap();
        }
        let query_ids = |order_by: Option<NodeOrderBy>, limit: Option<usize>| -> Vec<String> {
            let StoreReadResult::Nodes(rows) = backend
                .read(StoreRead::Nodes {
                    owner: None,
                    tags: vec!["message".into()],
                    any_tags: vec!["beta".into(), "alpha".into()],
                    exclude_tags: vec!["archived".into()],
                    order_by,
                    limit,
                })
                .unwrap()
            else {
                panic!("{label}: expected Nodes result");
            };
            rows.into_iter().map(|n| n.id).collect()
        };

        // LIMIT must apply strictly AFTER ORDER BY across every sort variant (including ties).
        assert_eq!(
            query_ids(None, Some(3)),
            vec!["n-alpha", "n-bravo", "n-charlie"],
            "{label}: default updated_at desc + limit"
        );
        assert_eq!(
            query_ids(Some(NodeOrderBy::UpdatedAtDesc), Some(3)),
            vec!["n-alpha", "n-bravo", "n-charlie"],
            "{label}: explicit updated_at_desc + limit"
        );
        assert_eq!(
            query_ids(Some(NodeOrderBy::UpdatedAtAsc), Some(3)),
            vec!["n-echo", "n-delta", "n-bravo"],
            "{label}: updated_at_asc + limit"
        );
        assert_eq!(
            query_ids(Some(NodeOrderBy::IdAsc), Some(2)),
            vec!["n-alpha", "n-bravo"],
            "{label}: id_asc + limit"
        );
        assert_eq!(
            query_ids(Some(NodeOrderBy::IdDesc), Some(2)),
            vec!["n-echo", "n-delta"],
            "{label}: id_desc + limit"
        );

        // JSON wire deserialization forwards `order_by` alongside `limit` and defaults cleanly when omitted.
        let wire: StoreRead = serde_json::from_value(json!({
            "Nodes": {
                "tags": ["message"],
                "exclude_tags": ["archived"],
                "order_by": "updated_at_asc",
                "limit": 2,
            }
        }))
        .unwrap();
        let StoreReadResult::Nodes(wire_rows) = backend.read(wire).unwrap() else {
            panic!("{label}: expected wire Nodes result");
        };
        assert_eq!(
            wire_rows.into_iter().map(|n| n.id).collect::<Vec<_>>(),
            vec!["n-echo", "n-delta"],
            "{label}: wire order_by + limit"
        );
    }

    let mc = Arc::new(AtomicI64::new(0));
    let mc2 = Arc::clone(&mc);
    let mem: Arc<dyn StoreBackend> =
        Arc::new(MemoryBackend::new().with_clock(Arc::new(move || mc2.load(Ordering::Relaxed))));
    run_case(mem, &mc, "memory");

    #[cfg(feature = "sqlite")]
    {
        let sc = Arc::new(AtomicI64::new(0));
        let sc2 = Arc::clone(&sc);
        let dir = tempfile::tempdir().unwrap();
        let sq: Arc<dyn StoreBackend> = Arc::new(
            SqliteBackend::open(dir.path().join("order.db"))
                .unwrap()
                .with_clock(Arc::new(move || sc2.load(Ordering::Relaxed))),
        );
        run_case(sq, &sc, "sqlite");
    }
}

#[test]
fn table_revs_snapshot_preexisting_and_past_5000_rows_parity() {
    use impromptu_store::{ColSpec, ColType, RowData, SqlVal, TableSpec};
    use std::collections::BTreeMap;

    let spec = TableSpec {
        name: "quota_like".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("payload", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: false,
    };
    let seeded = MemoryBackend::from_snapshot(
        Vec::new(),
        Vec::new(),
        vec![(
            spec.clone(),
            vec![RowData {
                columns: BTreeMap::from([
                    ("id".into(), SqlVal::Text("k0".into())),
                    ("payload".into(), SqlVal::Text("old".into())),
                ]),
                version: None,
                updated_at: None,
            }],
        )],
    )
    .unwrap();
    assert_eq!(
        seeded.table_revs(&["quota_like".into(), "missing".into()]).unwrap(),
        Some(BTreeMap::from([("quota_like".into(), 0)]))
    );
    seeded
        .commit(
            &[],
            &[CommitOp::TablePatch {
                table: "quota_like".into(),
                pk: SqlVal::Text("k0".into()),
                fields: BTreeMap::from([("payload".into(), SqlVal::Text("new".into()))]),
                actor: "human:alice".into(),
                silent: true,
            }],
        )
        .unwrap();
    assert_eq!(
        seeded.table_revs(&["quota_like".into()]).unwrap(),
        Some(BTreeMap::from([("quota_like".into(), 1)]))
    );

    let run_large = |store: Store, label: &str| {
        store.ensure_table_spec(&spec).unwrap();
        let ops: Vec<CommitOp> = (0..5_005)
            .map(|i| {
                let id = format!("row-{i:06}");
                CommitOp::TablePut {
                    table: "quota_like".into(),
                    pk: SqlVal::Text(id.clone()),
                    values: BTreeMap::from([
                        ("id".into(), SqlVal::Text(id)),
                        ("payload".into(), SqlVal::Text("p0".into())),
                    ]),
                    actor: "human:alice".into(),
                    silent: true,
                }
            })
            .collect();
        let h0 = store.head_seq().unwrap();
        store.commit(&[], &ops).unwrap();
        assert_eq!(store.head_seq().unwrap(), h0, "{label}: silent seed keeps head_seq");
        assert_eq!(
            store.table_revs(&["quota_like".into()]).unwrap(),
            Some(BTreeMap::from([("quota_like".into(), 1)])),
            "{label}: 5,005-row batch bumps once"
        );

        // Mutate and delete the oldest PK (past the top 5,000 PKs in DESC order).
        store
            .commit(
                &[],
                &[CommitOp::TablePatch {
                    table: "quota_like".into(),
                    pk: SqlVal::Text("row-000000".into()),
                    fields: BTreeMap::from([("payload".into(), SqlVal::Text("p1".into()))]),
                    actor: "human:alice".into(),
                    silent: true,
                }],
            )
            .unwrap();
        assert_eq!(
            store.table_revs(&["quota_like".into()]).unwrap(),
            Some(BTreeMap::from([("quota_like".into(), 2)])),
            "{label}: silent patch past top 5,000 PKs bumps rev"
        );
        store
            .commit(
                &[],
                &[CommitOp::TableDelete {
                    table: "quota_like".into(),
                    pk: SqlVal::Text("row-000000".into()),
                    actor: "human:alice".into(),
                    silent: true,
                }],
            )
            .unwrap();
        assert_eq!(
            store.table_revs(&["quota_like".into()]).unwrap(),
            Some(BTreeMap::from([("quota_like".into(), 3)])),
            "{label}: silent delete past top 5,000 PKs bumps rev"
        );
        assert_eq!(store.head_seq().unwrap(), h0, "{label}: head_seq stayed unchanged");
    };

    run_large(Store::from_backend(Arc::new(MemoryBackend::new())), "memory");
    #[cfg(feature = "sqlite")]
    {
        let dir = tempfile::tempdir().unwrap();
        let sq = SqliteBackend::open(dir.path().join("revs.db")).unwrap();
        run_large(Store::from_backend(Arc::new(sq)), "sqlite");
    }
}

