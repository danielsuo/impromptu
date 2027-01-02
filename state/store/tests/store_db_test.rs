//! Pure SQLite DB, CRUD, and query-plan tests for [`impromptu_store::Store`].

mod common;

use common::{cal, cas, clocked, mem, node_req};
use impromptu_store::{
    commit_fresh_numbered, query_recent_nodes, Caller, CommitOp, Handle, NodePutReq, NodeQuery,
    Store,
};
use rusqlite::{types::Value as SqlValue, Connection};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{atomic::Ordering, mpsc};
use std::time::Duration;

fn hold_lock(p: &Path) {
    let ((s, r), p) = (mpsc::channel(), p.to_path_buf());
    std::thread::spawn(move || {
        let c = Connection::open(p).unwrap();
        c.execute_batch("BEGIN IMMEDIATE;").unwrap();
        let _ = s.send(());
        std::thread::sleep(Duration::from_millis(75));
        c.execute_batch("COMMIT;").unwrap();
    });
    r.recv().unwrap();
}

fn query_strings(conn: &Connection, sql: &str, args: Vec<SqlValue>, col: usize) -> Vec<String> {
    let mut stmt = conn.prepare(sql).unwrap();
    stmt.query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(col))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test] // allow_core_test
fn nodes_crud_query_cas_and_unique_generated_ids() {
    let (s, a, b) = (mem(), cal("alice"), cal("bob"));
    let put = |c, id, v, ev| s.node_put(c, node_req(id, v, ev));
    let (n1, n2) =
        (put(&a, None, json!(1), Some(0)).unwrap(), put(&a, None, json!(2), Some(0)).unwrap());
    assert_ne!(n1.id, n2.id);
    cas(put(&a, Some("t1"), json!({"t": "W"}), Some(1)));
    let t1 = put(&a, Some("t1"), json!({"t": "W", "st": "todo"}), Some(0)).unwrap();
    assert!(t1.version == 1 && t1.owner == "agent:alice");
    cas(put(&b, Some("t1"), json!({"st": "wip"}), Some(0)));
    let v2 = put(&b, Some("t1"), json!({"t": "W", "st": "done"}), Some(1)).unwrap();
    assert!(v2.version == 2 && v2.owner == "agent:alice");
    assert_eq!(s.node_get("t1").unwrap().unwrap().body["st"], "done");
    let nq = |owner, limit| s.node_query(NodeQuery { owner, tags: Vec::new(), limit, ..Default::default() }).unwrap().len();
    assert_eq!((nq(None, None), nq(Some("agent:alice".into()), Some(2))), (3, 2));
    // Non-owner cannot delete alice's node; owner delete enforces CAS.
    assert!(s.node_delete(&b, "t1", Some(2)).is_err());
    cas(s.node_delete(&a, "t1", Some(1)));
    assert!(s.node_delete(&a, "t1", Some(2)).unwrap() && !s.node_delete(&a, "t1", None).unwrap());
    cas(s.node_delete(&a, "t1", Some(2)));
    assert!(s.node_get("t1").unwrap().is_none());
    let last = s.events_since(0, None).unwrap().pop().unwrap();
    assert!(last.kind == "node.deleted" && last.actor == "agent:alice" && last.target == "t1");
}

#[test] // allow_core_test
fn edges_put_list_delete_and_atomic_events() {
    let (s, lead, h) = (mem(), cal("lead"), Handle::Node("t1".into()));
    let e1 = s.edge_put(&lead, "t2", &h).unwrap();
    assert!(e1.src == "t2" && e1.dst == "node:t1");
    assert_eq!(s.edge_put(&lead, "t2", &h).unwrap().dst, "node:t1");
    s.edge_put(&lead, "t2", &Handle::Agent("w1".into())).unwrap();
    let el = |src, dst| s.edge_list(src, dst).unwrap().len();
    assert_eq!((el(Some("t2"), None), el(None, Some("node:t1"))), (2, 1));
    assert!(s.edge_delete(&lead, "t2", &h).unwrap() && !s.edge_delete(&lead, "t2", &h).unwrap());
    assert_eq!(el(Some("t2"), None), 1);
    let evs = s.events_since(0, None).unwrap();
    let cnt = |k| evs.iter().filter(|e| e.kind == k).count();
    assert_eq!((cnt("edge.put"), cnt("edge.deleted")), (3, 1));
}

#[test] // allow_core_test
fn store_concurrent_cold_open_wal_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    for round in 0..4 {
        let (db, b) = (dir.path().join(format!("c_{round}.db")), std::sync::Barrier::new(8));
        std::thread::scope(|sc| {
            for i in 0..8 {
                let (db, b) = (&db, &b);
                sc.spawn(move || {
                    b.wait();
                    let id = format!("n-{i}");
                    impromptu_store::open_sqlite_store(db).unwrap().node_put(&cal(&id), node_req(Some(&id), json!({"i": i}), None)).unwrap();
                });
            }
        });
        assert_eq!(impromptu_store::open_sqlite_store(&db).unwrap().node_query(NodeQuery::default()).unwrap().len(), 8);
    }
    let locked = dir.path().join("contended.db");
    Connection::open(&locked).unwrap().execute_batch("CREATE TABLE _s(x INT);").unwrap();
    hold_lock(&locked);
    assert!(impromptu_store::open_sqlite_store(&locked).is_ok());
}

#[test] // allow_core_test
fn nodes_indexes_explain_query_plan_eliminates_temp_btrees_and_table_scans() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("plan.db");
    let (backend, clock_ms) = clocked(Some(&db_path), 10_000);
    let (alice, bob, store) =
        (Caller::new("alice"), Caller::new("bob"), Store::from_backend(backend));
    for i in 0..120 {
        clock_ms.store(10_000 + (i / 3) as i64, Ordering::SeqCst);
        let c = if i % 2 == 0 { &alice } else { &bob };
        let n = store
            .node_put(c, node_req(Some(&format!("n-{i:03}")), json!({"idx": i}), None))
            .unwrap();
        if i % 7 == 0 {
            store.node_delete(c, &n.id, Some(n.version)).unwrap();
        }
    }
    let conn = Connection::open(&db_path).unwrap();
    let idx_sql = "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'nodes'";
    let idxs: BTreeSet<_> = query_strings(&conn, idx_sql, vec![], 0).into_iter().collect();
    assert!(idxs.contains("idx_nodes_owner_v3") && idxs.contains("idx_nodes_active_updated"));
    assert!(!idxs.contains("idx_nodes_kind_deleted_updated"));
    assert!(!idxs.contains("idx_nodes_kind_v2") && !idxs.contains("idx_nodes_expires"));
    let tag_idx_sql =
        "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'node_tag_index'";
    let tag_idxs: BTreeSet<_> = query_strings(&conn, tag_idx_sql, vec![], 0).into_iter().collect();
    assert!(
        tag_idxs.contains("idx_node_tag_index_node")
            && tag_idxs.contains("idx_node_tag_index_node_tag")
            && tag_idxs.contains("idx_node_tag_index_feed"),
        "tag_idxs={tag_idxs:?}"
    );
    let edge_idx_sql = "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'edges'";
    let edge_idxs: BTreeSet<_> = query_strings(&conn, edge_idx_sql, vec![], 0).into_iter().collect();
    assert!(
        edge_idxs.contains("idx_edges_dst")
            && edge_idxs.contains("idx_edges_dst_created")
            && edge_idxs.contains("idx_edges_kind"),
        "edge_idxs={edge_idxs:?}"
    );
    let ev_idx_sql = "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'events'";
    let ev_idxs: BTreeSet<_> = query_strings(&conn, ev_idx_sql, vec![], 0).into_iter().collect();
    assert!(!ev_idxs.contains("idx_events_target_seq") && !ev_idxs.contains("idx_events_kind_seq"));
    let base = "EXPLAIN QUERY PLAN SELECT id, tags, owner, body, version, updated_at, deleted FROM nodes WHERE deleted = 0";
    for (suffix, args, exp) in [
        (
            "AND EXISTS (SELECT 1 FROM node_tag_index nti WHERE nti.tag = ?1 AND nti.node_id = nodes.id) ORDER BY updated_at DESC, id ASC LIMIT ?2",
            vec![SqlValue::Text("task".into()), SqlValue::Integer(100)],
            "USING COVERING INDEX",
        ),
        (
            "AND owner = ?1 ORDER BY updated_at DESC, id ASC LIMIT ?2",
            vec![SqlValue::Text("agent:alice".into()), SqlValue::Integer(100)],
            "USING INDEX idx_nodes_owner_v3",
        ),
        (
            "ORDER BY updated_at DESC, id ASC LIMIT ?1",
            vec![SqlValue::Integer(100)],
            "USING INDEX idx_nodes_active_updated",
        ),
    ] {
        let plan = query_strings(&conn, &format!("{base} {suffix}"), args, 3);
        assert!(plan.iter().any(|s| s.contains(exp)), "{plan:?}");
        assert!(plan.iter().all(|s| !s.to_ascii_uppercase().contains("TEMP B-TREE")), "{plan:?}");
        assert!(
            plan.iter().all(|s| s != "SCAN nodes"
                && (!s.starts_with("SCAN nodes ") || s.contains("USING INDEX"))),
            "{plan:?}"
        );
    }
    let feed_plan = query_strings(
        &conn,
        "EXPLAIN QUERY PLAN SELECT tag, node_id, source, created_at FROM node_tag_index WHERE tag = ?1 ORDER BY created_at DESC, node_id DESC LIMIT ?2",
        vec![SqlValue::Text("task".into()), SqlValue::Integer(50)],
        3,
    );
    assert!(feed_plan.iter().any(|s| s.contains("USING INDEX idx_node_tag_index_feed")), "{feed_plan:?}");
    assert!(feed_plan.iter().all(|s| !s.to_ascii_uppercase().contains("TEMP B-TREE")), "{feed_plan:?}");
    let excl_plan = query_strings(
        &conn,
        "EXPLAIN QUERY PLAN SELECT m.created_at, m.node_id FROM node_tag_index m WHERE m.tag = ?1 AND m.created_at < ?2 AND NOT EXISTS (SELECT 1 FROM node_tag_index x WHERE x.node_id = m.node_id AND +x.tag IN (?3, ?4)) ORDER BY m.created_at DESC, m.node_id DESC LIMIT ?5",
        vec![
            SqlValue::Text("task".into()),
            SqlValue::Integer(10_000),
            SqlValue::Text("a".into()),
            SqlValue::Text("b".into()),
            SqlValue::Integer(76),
        ],
        3,
    );
    assert!(excl_plan.iter().any(|s| s.contains("idx_node_tag_index_feed")), "{excl_plan:?}");
    assert!(excl_plan.iter().any(|s| s.contains("idx_node_tag_index_node_tag")), "{excl_plan:?}");
    assert!(excl_plan.iter().all(|s| !s.to_ascii_uppercase().contains("TEMP B-TREE")), "{excl_plan:?}");
    let thread_plan = query_strings(
        &conn,
        "EXPLAIN QUERY PLAN SELECT e.src, e.dst, e.kind, e.created_at FROM edges e WHERE e.dst = ?1 AND e.src != ?2 AND +e.kind IN ('', 'reply_to') AND e.created_at < ?3 ORDER BY e.created_at DESC, e.src DESC, e.kind ASC LIMIT ?4",
        vec![
            SqlValue::Text("node:root".into()),
            SqlValue::Text("root".into()),
            SqlValue::Integer(10_000),
            SqlValue::Integer(76),
        ],
        3,
    );
    assert!(thread_plan.iter().any(|s| s.contains("idx_edges_dst_created")), "{thread_plan:?}");
    assert!(thread_plan.iter().all(|s| !s.to_ascii_uppercase().contains("TEMP B-TREE")), "{thread_plan:?}");
}

#[test] // allow_core_test
fn commit_fresh_numbered_skips_stale_snapshot_collisions() {
    let s = mem();
    let stale = query_recent_nodes(&s).unwrap();
    assert!(stale.is_empty());
    s.node_put(&cal("human:owner"), node_req(Some("task-1"), json!({"title": "taken"}), Some(0)))
        .unwrap();
    let (id, seq) = commit_fresh_numbered(&s, "task-", &stale, |tid| {
        vec![
            CommitOp::PutNode {
                id: Some(tid.into()),
                tags: vec!["task".into()],
                owner: "human:owner".into(),
                body: json!({"title": "next"}),
            },
            CommitOp::EmitEvent {
                kind: "handoff".into(),
                actor: "human:owner".into(),
                target: "lead".into(),
                payload: json!({"task_id": tid}),
            },
        ]
    })
    .unwrap();
    assert_eq!(id, "task-2");
    assert!(seq > 0 && s.node_get("task-2").unwrap().unwrap().body["title"] == "next");
}

#[test] // allow_core_test
fn events_drop_legacy_secondary_indexes_and_strip_node_put_body() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("legacy.db");
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE events (seq INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, actor TEXT NOT NULL, target TEXT NOT NULL, payload TEXT NOT NULL, created_at INTEGER NOT NULL);
             CREATE INDEX idx_events_target_seq ON events(target, seq);
             CREATE INDEX idx_events_kind_seq ON events(kind, seq);",
        )
        .unwrap();
    }
    let s = impromptu_store::open_sqlite_store(&db).unwrap();
    let conn = Connection::open(&db).unwrap();
    let ev_idx_sql = "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'events'";
    let ev_idxs: BTreeSet<_> = query_strings(&conn, ev_idx_sql, vec![], 0).into_iter().collect();
    assert!(!ev_idxs.contains("idx_events_target_seq") && !ev_idxs.contains("idx_events_kind_seq"));

    let inline_body = json!({"kind": "task", "title": "Prune", "tags": ["rust"], "prompt": "x".repeat(2048)});
    s.node_put(&cal("lead"), node_req(Some("task-inline"), inline_body.clone(), Some(0))).unwrap();
    let huge = "x".repeat(impromptu_store::MAX_NODE_PUT_INLINE_BODY_BYTES + 1);
    s.node_put(
        &cal("lead"),
        node_req(
            Some("task-big"),
            json!({"kind": "task", "title": "Prune", "tags": ["rust"], "prompt": huge}),
            Some(0),
        ),
    )
    .unwrap();
    let evs = s.events_since(0, None).unwrap();
    assert_eq!(evs.len(), 2);
    assert_eq!(evs[0].kind, "node.put");
    assert_eq!(
        evs[0].payload,
        json!({"id": "task-inline", "tags": [], "owner": "agent:lead", "version": 1, "title": "Prune", "body": inline_body})
    );
    assert_eq!(evs[1].kind, "node.put");
    assert!(evs[1].payload.get("body").is_none());
    assert_eq!(
        evs[1].payload,
        json!({"id": "task-big", "tags": [], "owner": "agent:lead", "version": 1, "title": "Prune", "body_omitted": true})
    );
}

#[test] // allow_core_test
fn nodes_kind_unopinionated_migration_validation_and_query() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("legacy_nodes.db");
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE nodes (id TEXT PRIMARY KEY, owner TEXT NOT NULL, body TEXT NOT NULL, version INTEGER NOT NULL, updated_at INTEGER NOT NULL, deleted INTEGER NOT NULL DEFAULT 0);
             INSERT INTO nodes (id, owner, body, version, updated_at, deleted) VALUES
               ('task-1', 'lead', '{\"prompt\":\"do\"}', 1, 100, 0),
               ('skills:w1', 'human', '{\"disabled\":[]}', 1, 101, 0),
               ('thread-1', 'human', '{\"status\":\"open\"}', 1, 105, 0);",
        )
        .unwrap();
    }
    let s = impromptu_store::open_sqlite_store(&db).unwrap();
    for id in ["task-1", "skills:w1", "thread-1"] {
        assert!(
            s.node_get(id).unwrap().unwrap().tags.is_empty(),
            "no prefix guessing for id={id}"
        );
    }
    // Empty/whitespace tags are rejected, while normalized caller-supplied tags are preserved.
    for bad in ["", "  "] {
        let err = s
            .node_put(
                &cal("human:owner"),
                NodePutReq {
                    id: Some("n-bad".into()),
                    tags: vec![bad.into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap_err();
        assert!(err.contains("tag"), "bad={bad:?}: {err}");
    }
    for custom in ["task", "agent_skills", "custom_plugin_kind"] {
        let nid = format!("n-{custom}");
        let created = s
            .node_put(
                &cal("human:owner"),
                NodePutReq {
                    id: Some(nid.clone()),
                    tags: vec![custom.into()],
                    body: json!({"v": 1}),
                    expected_version: Some(0),
                },
            )
            .unwrap();
        assert_eq!(created.tags, vec![custom]);
    }
    let s2 = impromptu_store::open_sqlite_store(&db).unwrap();
    assert_eq!(
        s2.node_query(NodeQuery { owner: None, tags: vec!["task".into()], limit: None, ..Default::default() })
            .unwrap()
            .into_iter()
            .map(|n| n.id)
            .collect::<Vec<_>>(),
        vec!["n-task"]
    );
    let updated = s
        .node_put(
            &cal("human:owner"),
            NodePutReq {
                id: Some("n-task".into()),
                tags: Vec::new(),
                body: json!({"v": 2}),
                expected_version: Some(1),
            },
        )
        .unwrap();
    assert_eq!(updated.tags, vec!["task"]);
}

#[test] // allow_core_test
fn legacy_agents_fk_table_migrates_cleanly_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("legacy_agents.db");
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE nodes (id TEXT PRIMARY KEY, kind TEXT NOT NULL, owner TEXT NOT NULL, body TEXT NOT NULL, version INTEGER NOT NULL, updated_at INTEGER NOT NULL, deleted INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE agents (id TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE, handles TEXT NOT NULL, working_on TEXT, spec TEXT NOT NULL, meta TEXT NOT NULL, version INTEGER NOT NULL, updated_at INTEGER NOT NULL);
             INSERT INTO nodes (id, kind, owner, body, version, updated_at, deleted) VALUES ('agent:legacy-w', 'agent', 'legacy-w', '{}', 1, 42, 0);
             INSERT INTO agents (id, handles, working_on, spec, meta, version, updated_at)
             VALUES ('agent:legacy-w', '[\"agent:legacy-w\",\"role:worker\"]', 'task-1', '{\"m\":1}', '{\"last_seq\":7}', 3, 42);
             CREATE VIEW v_agents AS SELECT * FROM agents;",
        )
        .unwrap();
    }
    let s2 = impromptu_store::open_sqlite_store(&db).unwrap();
    let actor = s2.node_get("agent:legacy-w").unwrap().expect("migrated actor node");
    assert!(actor.has_tag("actor") && actor.has_tag("agent") && actor.has_tag("role:worker"));
    assert!(!actor.has_tag("offline"));
    assert_eq!(actor.body["spec"], json!({"m": 1}));
    assert_eq!(actor.body["meta"]["last_seq"], json!(7));
    let working =
        s2.edge_list_kind(Some("agent:legacy-w"), None, Some("working_on")).unwrap();
    assert_eq!(working.len(), 1);
    assert_eq!(working[0].dst, "node:task-1");
    let conn = Connection::open(&db).unwrap();
    let dropped: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('agents', 'v_agents', 'tags', 'node_tags', 'edge_tags')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(dropped, 0, "legacy agents/v_agents/tags tables must be dropped");
}


impromptu_store::store_table! {
    #[derive(serde::Serialize)]
    struct WidgetRow {
        table: "widgets",
        pk: id,
        versioned: true,
        columns: {
            id: Text,
            count: Int,
            ratio: Real,
            enabled: Bool,
            raw: Blob,
            meta: Json,
            note: Option<Text>,
            opt_n: Option<Int>,
            opt_r: Option<Real>,
            opt_b: Option<Bool>,
            opt_raw: Option<Blob>,
            opt_meta: Option<Json>,
        },
        indexes: [
            idx_widgets_enabled(enabled, count),
            unique idx_widgets_note(note),
        ],
    }
}

#[test] // allow_core_test
fn orm_store_table_all_types_filters_additive_migration_and_ident_safety() {
    use impromptu_store::{
        validate_sql_ident, ColDef, ColType, Filter, IndexDef, OrderBy, TableQuery, TableSchema,
    };

    // Identifier validation rejects SQL injection, digits-first, uppercase, and sqlite_ reserved names.
    for bad in ["", "BadName", "1abc", "a; DROP TABLE nodes", "sqlite_master", "a-b"] {
        assert!(validate_sql_ident("table", bad).is_err(), "bad={bad:?}");
    }
    assert!(validate_sql_ident("table", "valid_table_1").is_ok());
    assert!(<String as impromptu_store::FromSqlVal>::from_sql_val("x", &impromptu_store::SqlVal::Int(1)).is_err());

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("orm_mig.db");

    // 1. Create v1 table, populate row, then reopen with v2 schema adding NOT NULL + nullable columns + index.
    let s1 = impromptu_store::open_sqlite_store(&db).unwrap();
    const V1_SCHEMA: TableSchema = TableSchema {
        name: "items_mig",
        primary_key: "id",
        columns: &[ColDef::new("id", ColType::Text), ColDef::new("label", ColType::Text)],
        indexes: &[],
        versioned: true,
    };
    s1.ensure_table(&V1_SCHEMA).unwrap();
    s1.commit(
        &[],
        &[CommitOp::TablePut {
            table: "items_mig".into(),
            pk: "k1".into(),
            values: [("label".into(), "first".into())].into_iter().collect(),
            actor: "lead".into(),
            silent: false,
        }],
    )
    .unwrap();
    drop(s1);

    let s2 = impromptu_store::open_sqlite_store(&db).unwrap();
    const V2_SCHEMA: TableSchema = TableSchema {
        name: "items_mig",
        primary_key: "id",
        columns: &[
            ColDef::new("id", ColType::Text),
            ColDef::new("label", ColType::Text),
            ColDef::new("rank", ColType::Int),
            ColDef::nullable("alias", ColType::Text),
        ],
        indexes: &[IndexDef::new("idx_items_rank", &["rank"])],
        versioned: true,
    };
    s2.ensure_table(&V2_SCHEMA).unwrap();
    // Incompatible type drift fails loudly.
    const BAD_SCHEMA: TableSchema = TableSchema {
        name: "items_mig",
        primary_key: "id",
        columns: &[ColDef::new("id", ColType::Text), ColDef::new("label", ColType::Int)],
        indexes: &[],
        versioned: true,
    };
    assert!(s2.ensure_table(&BAD_SCHEMA).unwrap_err().contains("schema drift"));

    // 2. Test store_table! across all 6 ColTypes + Option<...> + all FilterOps + OrderBy + limit.
    let lead = cal("lead");
    s2.ensure_record_table::<WidgetRow>().unwrap();
    let w1 = WidgetRow {
        id: "w1".into(),
        count: 5,
        ratio: 1.5,
        enabled: true,
        raw: vec![1, 2, 3],
        meta: json!({"a": 1}),
        note: Some("one".into()),
        opt_n: Some(10),
        opt_r: Some(2.5),
        opt_b: Some(false),
        opt_raw: Some(vec![9]),
        opt_meta: Some(json!({"z": true})),
    };
    let w2 = WidgetRow {
        id: "w2".into(),
        count: 20,
        ratio: 3.5,
        enabled: false,
        raw: vec![4, 5],
        meta: json!({"a": 2}),
        note: None,
        opt_n: None,
        opt_r: None,
        opt_b: None,
        opt_raw: None,
        opt_meta: None,
    };
    s2.table_put(&lead, &w1, Some(0), false).unwrap();
    s2.table_put(&lead, &w2, Some(0), false).unwrap();
    let got1 = s2.table_get_versioned::<WidgetRow>("w1").unwrap().unwrap();
    assert_eq!((got1.record, got1.version), (w1.clone(), 1));

    let q_gt = s2
        .table_query::<WidgetRow>(
            TableQuery::new()
                .filter(Filter::gt("count", 5i64))
                .filter(Filter::ne("enabled", true))
                .filter(Filter::is_null("note")),
        )
        .unwrap();
    assert_eq!(q_gt, vec![w2.clone()]);

    let q_in = s2
        .table_query::<WidgetRow>(
            TableQuery::new()
                .filter(Filter::is_in("id", ["w1", "w2"]))
                .filter(Filter::lte("count", 20i64))
                .order_by(OrderBy::desc("count"))
                .limit(1),
        )
        .unwrap();
    assert_eq!(q_in, vec![w2]);
    let q_empty_in = s2
        .table_query::<WidgetRow>(TableQuery::new().filter(Filter::is_in::<_, &str>("id", [])))
        .unwrap();
    assert!(q_empty_in.is_empty());
    assert_eq!(
        s2.table_query::<WidgetRow>(
            TableQuery::new().filter(Filter::is_not_null("opt_meta")).filter(Filter::lt("count", 10i64))
        )
        .unwrap(),
        vec![w1]
    );
}

#[test]
fn generic_table_merge_json_touch_upsert_cas_and_raw_introspection() {
    use impromptu_store::{Filter, TableQuery};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("gen.db");
    let st = impromptu_store::open_sqlite_store(&db).unwrap();
    let c = Caller::new("lead");

    let row = st
        .table_upsert_cas::<WidgetRow>(&c, "g1", None, false, |prev| {
            assert!(prev.is_none());
            Ok(WidgetRow {
                id: "g1".into(),
                count: 1,
                ratio: 1.0,
                enabled: true,
                raw: vec![],
                meta: json!({"keep": true, "drop": 1}),
                note: None,
                opt_n: None,
                opt_r: None,
                opt_b: None,
                opt_raw: None,
                opt_meta: None,
            })
        })
        .unwrap();
    assert_eq!((row.id.as_str(), row.version), ("g1", 1));
    assert!(serde_json::to_value(&row).unwrap()["id"] == "g1");

    let merged = st
        .table_merge_json::<WidgetRow>(
            &c,
            "g1",
            "meta",
            [("added".into(), Some(json!(42))), ("drop".into(), None)],
            true,
        )
        .unwrap();
    assert_eq!(merged.meta, json!({"keep": true, "added": 42}));
    let touched = st.table_touch::<WidgetRow>(&c, "g1", "count", None, true).unwrap();
    assert!(touched.count > 0);
    assert_eq!(st.table_list::<WidgetRow>().unwrap().len(), 1);
    assert_eq!(st.table_filter::<WidgetRow>(Filter::eq("id", "g1")).unwrap().len(), 1);

    // A separate Store instance introspects existing SQLite tables without `ensure_table`.
    let st2 = impromptu_store::open_sqlite_store(&db).unwrap();
    assert!(st2.raw_table_get("nonexistent_tbl", "x").unwrap().is_none());
    assert!(st2.raw_table_query("nonexistent_tbl", TableQuery::new()).unwrap().is_empty());
    let raw_rows = st2.raw_table_query("widgets", TableQuery::new()).unwrap();
    assert_eq!(raw_rows.len(), 1);
    assert!(raw_rows[0].get_bool_lenient("enabled").unwrap());
    let patched = st2
        .raw_table_merge_json(
            &c,
            "widgets",
            "g1",
            "meta",
            [("raw".into(), Some(json!("ok")))],
            true,
        )
        .unwrap();
    assert_eq!(patched.get_json("meta").unwrap()["raw"], json!("ok"));
    assert!(st2.raw_table_delete(&c, "widgets", "g1", true).unwrap());
    assert!(st2.raw_table_get("widgets", "g1").unwrap().is_none());

    st2.node_put(&c, NodePutReq { id: Some("legacy:1".into()), tags: vec!["legacy".into()], body: json!({}), ..Default::default() }).unwrap();
    st2.delete_legacy_nodes("legacy", "legacy:").unwrap();
    assert!(st2.node_get("legacy:1").unwrap().is_none());

    // Dynamic owned TableSpec works via ensure_table_spec with zero Box::leak.
    let dyn_spec = impromptu_store::TableSpec::new(
        "dyn_items",
        "id",
        vec![
            impromptu_store::ColSpec::new("id", impromptu_store::ColType::Text),
            impromptu_store::ColSpec::nullable("meta", impromptu_store::ColType::Json),
        ],
    )
    .with_indexes(vec![impromptu_store::IndexSpec::new("idx_dyn_id", vec!["id".into()])])
    .with_versioned(true);
    st2.ensure_table_spec(&dyn_spec).unwrap();
    let bad_spec = impromptu_store::TableSpec::new("bad_dyn", "missing_pk", vec![impromptu_store::ColSpec::new("id", impromptu_store::ColType::Text)]);
    assert!(st2.ensure_table_spec(&bad_spec).is_err());
    st2.commit(
        &[],
        &[impromptu_store::CommitOp::TablePut {
            table: "dyn_items".into(),
            pk: "d1".into(),
            values: std::collections::BTreeMap::from([("meta".into(), json!({"k": "v"}).into())]),
            actor: "test".into(),
            silent: true,
        }],
    )
    .unwrap();
    let got = st2.raw_table_get("dyn_items", "d1").unwrap().unwrap();
    assert_eq!(got.get_json("meta").unwrap(), json!({"k": "v"}));
}

#[test]
fn try_table_queries_are_read_only_without_ddl() {
    use impromptu_store::{Filter, TableQuery};

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("try_ro.db");
    let writer = impromptu_store::open_sqlite_store(&db).unwrap();
    let reader = impromptu_store::open_sqlite_store(&db).unwrap();

    // Unregistered table returns None/empty without creating the SQLite table.
    assert!(reader.try_table_get::<WidgetRow>("w1").unwrap().is_none());
    assert!(reader.try_table_get_versioned::<WidgetRow>("w1").unwrap().is_none());
    assert!(reader.try_table_query::<WidgetRow>(TableQuery::new()).unwrap().is_empty());
    assert!(reader.try_table_query_versioned::<WidgetRow>(TableQuery::new()).unwrap().is_empty());
    assert!(reader.try_table_list::<WidgetRow>().unwrap().is_empty());
    assert!(reader.try_table_list_versioned::<WidgetRow>().unwrap().is_empty());
    assert!(reader.try_table_filter::<WidgetRow>(Filter::eq("enabled", true)).unwrap().is_empty());

    let conn = Connection::open(&db).unwrap();
    let created: Vec<String> = query_strings(
        &conn,
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'widgets'",
        vec![],
        0,
    );
    assert!(created.is_empty(), "try_table_* must not create missing SQLite tables: {created:?}");

    // Once created by a peer writer, a fresh reader Store decodes Bool & Json columns via try_table_* without DDL.
    let c = Caller::new("writer");
    let w = WidgetRow {
        id: "w1".into(),
        count: 7,
        ratio: 2.5,
        enabled: true,
        raw: vec![1, 2],
        meta: json!({"role": "peer"}),
        note: Some("ok".into()),
        opt_n: None,
        opt_r: None,
        opt_b: Some(false),
        opt_raw: None,
        opt_meta: None,
    };
    writer.table_put(&c, &w, Some(0), true).unwrap();

    let fresh_reader = impromptu_store::open_sqlite_store(&db).unwrap();
    assert_eq!(fresh_reader.try_table_get::<WidgetRow>("w1").unwrap().as_ref(), Some(&w));
    assert_eq!(
        fresh_reader.try_table_get_versioned::<WidgetRow>("w1").unwrap().unwrap().version,
        1
    );
    let filtered = fresh_reader
        .try_table_filter::<WidgetRow>(Filter::eq("enabled", true))
        .unwrap();
    assert_eq!(filtered, vec![w.clone()]);
    assert_eq!(fresh_reader.try_table_list::<WidgetRow>().unwrap(), vec![w]);
    assert_eq!(fresh_reader.try_table_list_versioned::<WidgetRow>().unwrap().len(), 1);

    // Older on-disk table missing an additive nullable column reads cleanly without DDL.
    impromptu_store::store_table! {
        struct EvolvedWidgetRow {
            table: "widgets",
            pk: id,
            versioned: true,
            columns: {
                id: Text,
                count: Int,
                enabled: Bool,
                added_note: Option<Text>,
            },
            indexes: [],
        }
    }
    let evolved = fresh_reader
        .try_table_query::<EvolvedWidgetRow>(
            TableQuery::new().filter(Filter::is_null("added_note")),
        )
        .unwrap();
    assert_eq!(
        evolved,
        vec![EvolvedWidgetRow { id: "w1".into(), count: 7, enabled: true, added_note: None }]
    );
    assert_eq!(
        fresh_reader.try_table_get::<EvolvedWidgetRow>("w1").unwrap(),
        Some(EvolvedWidgetRow { id: "w1".into(), count: 7, enabled: true, added_note: None })
    );
    let added_col: Vec<String> = query_strings(&conn, "PRAGMA table_info(widgets)", vec![], 1);
    assert!(!added_col.iter().any(|c| c == "added_note"), "try_table_* must not ALTER TABLE");
}

#[test] // allow_core_test
fn edges_legacy_schema_migrates_kind_and_preserves_rows() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("legacy_edges.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE nodes (id TEXT PRIMARY KEY, owner TEXT NOT NULL, body TEXT NOT NULL, version INTEGER NOT NULL, updated_at INTEGER NOT NULL, deleted INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE edges (src TEXT NOT NULL, dst TEXT NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY (src, dst));
             CREATE TABLE events (seq INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, actor TEXT NOT NULL, target TEXT NOT NULL, payload TEXT NOT NULL, created_at INTEGER NOT NULL);
             INSERT INTO nodes (id, owner, body, version, updated_at, deleted) VALUES ('legacy-1', 'lead', '{}', 1, 10, 0), ('legacy-2', 'lead', '{\"status\":\"todo\"}', 1, 10, 0);
             INSERT INTO edges (src, dst, created_at) VALUES ('legacy-1', 'agent:w1', 42);",
        )
        .unwrap();
    }
    let s = impromptu_store::open_sqlite_store(&db_path).unwrap();
    let existing = s.edge_list(Some("legacy-1"), None).unwrap();
    assert_eq!(existing.len(), 1);
    assert_eq!((existing[0].dst.as_str(), existing[0].kind.as_str(), existing[0].created_at), ("agent:w1", "", 42));

    let lead = cal("lead");
    s.edge_put_kind(&lead, "legacy-1", &Handle::Node("legacy-2".into()), "rel_a").unwrap();
    s.edge_put_kind(&lead, "legacy-1", &Handle::Node("legacy-2".into()), "rel_b").unwrap();
    let after = s.edge_list(Some("legacy-1"), None).unwrap();
    assert_eq!(after.len(), 3);
    assert!(after.iter().any(|e| e.kind == "rel_a") && after.iter().any(|e| e.kind == "rel_b"));
}

#[test] // allow_core_test
fn compact_prunes_events_and_errant_nodes_idempotently_while_preserving_real_data() {
    use impromptu_store::{compact_sqlite_store, CompactOptions, SqliteBackend};
    use std::sync::Arc;

    impromptu_store::store_table! {
        struct SampleOrmRow {
            table: "sample_items",
            pk: id,
            versioned: true,
            columns: {
                id: Text,
                payload: Text,
            },
            indexes: [],
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("compact_test.db");
    let backend = Arc::new(SqliteBackend::open(&db_path).unwrap());
    let store = Store::from_backend(backend.clone());
    let owner = Caller::human_owner();

    // Real nodes: messages, tasks, active non-churn targets, plus a custom ORM table row.
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("post-1".into()),
                tags: vec!["channel:general".into(), "message".into()],
                body: json!({"text": "hello world"}),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("task-1".into()),
                tags: vec!["task".into(), "status:todo".into()],
                body: json!({"title": "Real task"}),
                expected_version: None,
            },
        )
        .unwrap();
    store.edge_put(&owner, "task-1", &Handle::Node("post-1".into())).unwrap();

    // Literal wildcard-character target to ensure `--target-prefix` does not interpret `_`/`%`.
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("p%w_real".into()),
                tags: vec!["literal".into()],
                body: json!({"ok": true}),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("pxwy_other".into()),
                tags: vec!["literal".into()],
                body: json!({"ok": true}),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("agent_noncolon".into()),
                tags: vec!["other".into()],
                body: json!({"ok": true}),
                expected_version: None,
            },
        )
        .unwrap();

    // Soft-deleted node, errant node with tag/edge, and an ORM row.
    let del_n = store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("deleted-1".into()),
                tags: vec!["stale".into()],
                body: json!({"gone": true}),
                expected_version: None,
            },
        )
        .unwrap();
    store.edge_put(&owner, "deleted-1", &Handle::Node("task-1".into())).unwrap();
    store.node_delete(&owner, "deleted-1", Some(del_n.version)).unwrap();

    store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("errant-test".into()),
                tags: vec!["errant".into()],
                body: json!({"bogus": true}),
                expected_version: None,
            },
        )
        .unwrap();
    store.edge_put(&owner, "errant-test", &Handle::Node("post-1".into())).unwrap();

    store
        .table_put(&owner, &SampleOrmRow { id: "row-1".into(), payload: "keep-me".into() }, Some(0), true)
        .unwrap();

    // Simulate 120 noisy `node.put` events across 2 `agent:*` targets.
    for round in 0..60 {
        for id in ["agent:w1", "agent:w2"] {
            store
                .node_put(
                    &cal(id.trim_start_matches("agent:")),
                    NodePutReq {
                        id: Some(id.into()),
                        tags: vec!["actor".into(), "agent".into()],
                        body: json!({"tick": round}),
                        expected_version: None,
                    },
                )
                .unwrap();
        }
    }
    let head_before = store.head_seq().unwrap();
    assert_eq!(store.advance_after_cursor(head_before).unwrap(), head_before);

    // Boundary validations.
    assert!(compact_sqlite_store(
        &db_path,
        &CompactOptions { event_kind: Some("   ".into()), ..Default::default() }
    )
    .is_err());
    assert!(compact_sqlite_store(
        &db_path,
        &CompactOptions { target_prefix: Some("".into()), ..Default::default() }
    )
    .is_err());
    assert!(compact_sqlite_store(
        &db_path,
        &CompactOptions { keep_latest_per_target: Some(1), ..Default::default() }
    )
    .is_err());
    assert!(compact_sqlite_store(
        dir.path().join("missing.db"),
        &CompactOptions { dry_run: true, ..Default::default() }
    )
    .is_err());

    let opts = CompactOptions {
        event_kind: Some("node.put".into()),
        target_prefix: Some("agent:".into()),
        keep_latest_per_target: Some(1),
        prune_node_ids: vec!["errant-test".into()],
        purge_deleted_nodes: true,
        purge_orphan_edges: false,
        drop_empty_tables: Vec::new(),
        vacuum: true,
        dry_run: false,
    };

    // Dry-run executes zero mutations and accurately predicts apply counts.
    let dry = compact_sqlite_store(&db_path, &CompactOptions { dry_run: true, ..opts.clone() }).unwrap();
    assert!(dry.dry_run && !dry.vacuumed);
    assert_eq!(dry.nodes_deleted, 2);
    assert_eq!(dry.events_deleted, 118);
    assert_eq!(dry.edges_deleted, 1);
    assert_eq!(store.events_since(0, Some(500)).unwrap().len(), dry.events_before as usize);

    // Drop the open store handle first so WAL checkpoint truncates cleanly without an active reader.
    drop(store);
    drop(backend);

    let applied = compact_sqlite_store(&db_path, &opts).unwrap();
    assert!(!applied.dry_run && applied.vacuumed && !applied.wal_checkpoint_busy);
    assert_eq!(applied.nodes_before, dry.nodes_before);
    assert_eq!(applied.nodes_deleted, 2);
    assert_eq!(applied.nodes_after, dry.nodes_after);
    assert_eq!(applied.events_deleted, 118);
    assert_eq!(applied.events_after, dry.events_after);
    assert_eq!(applied.edges_deleted, 1);
    assert_eq!(applied.after_cursor, head_before);
    assert_eq!(applied.wal_bytes_after, 0);

    // Idempotent second run changes nothing.
    let repeat = compact_sqlite_store(&db_path, &opts).unwrap();
    assert_eq!(repeat.nodes_deleted, 0);
    assert_eq!(repeat.events_deleted, 0);
    assert_eq!(repeat.edges_deleted, 0);
    assert_eq!(repeat.orphan_tag_index_deleted, 0);
    assert_eq!(repeat.nodes_after, applied.nodes_after);
    assert_eq!(repeat.events_after, applied.events_after);

    // Verify literal `--target-prefix` behavior (`p%w_` only deletes `p%w_real`, not `pxwy_other`).
    let lit = compact_sqlite_store(
        &db_path,
        &CompactOptions {
            event_kind: Some("node.put".into()),
            target_prefix: Some("p%w_".into()),
            keep_latest_per_target: Some(0),
            vacuum: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(lit.events_deleted, 1);

    // Reopen and verify all real data, ORM rows, `after_cursor`, and `sqlite_sequence` monotonicity.
    let reopened = impromptu_store::open_sqlite_store(&db_path).unwrap();
    assert_eq!(reopened.node_get("post-1").unwrap().unwrap().body["text"], "hello world");
    assert_eq!(reopened.node_get("task-1").unwrap().unwrap().tags, vec!["status:todo", "task"]);
    assert!(reopened.node_get("errant-test").unwrap().is_none());
    assert!(reopened.node_get("deleted-1").unwrap().is_none());
    assert_eq!(reopened.node_get("agent:w1").unwrap().unwrap().body["tick"], 59);
    assert_eq!(reopened.node_get("agent_noncolon").unwrap().unwrap().body["ok"], true);
    assert_eq!(reopened.node_get("pxwy_other").unwrap().unwrap().body["ok"], true);
    assert_eq!(
        reopened.try_table_get::<SampleOrmRow>("row-1").unwrap().unwrap().payload,
        "keep-me"
    );
    assert_eq!(reopened.after_cursor().unwrap(), head_before);
    let next_ev = reopened.emit_event(&owner, "check", "post-1", None).unwrap();
    assert!(next_ev.seq > head_before, "seq must stay monotonic past {head_before}, got {}", next_ev.seq);

    // Check orphan edge cleanup only when explicitly enabled.
    drop(reopened);
    let orphan = compact_sqlite_store(
        &db_path,
        &CompactOptions { purge_orphan_edges: true, vacuum: false, ..Default::default() },
    )
    .unwrap();
    assert_eq!(orphan.edges_deleted, 1);

    // Quick SQLite integrity check.
    let raw = Connection::open(&db_path).unwrap();
    let chk: String = raw.query_row("PRAGMA quick_check", [], |r| r.get(0)).unwrap();
    assert_eq!(chk, "ok");
}

#[test] // allow_core_test
fn store_file_action_and_drop_empty_tables_work_safely() {
    use impromptu_store::{compact_sqlite_store, CompactOptions, StoreFileAction};

    impromptu_store::store_table! {
        struct TempOrmRow {
            table: "sample_orm_rows",
            pk: id,
            versioned: false,
            columns: {
                id: Text,
                payload: Text,
            },
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("store.db");
    let store = impromptu_store::open_sqlite_store(&db_path).unwrap();

    // Reject path traversal, top-level files, dotfiles, backslashes, and colons.
    for bad in [
        "",
        "store.db",
        ".hidden/file",
        "blobs/.secret",
        "/etc/passwd",
        "../escape.bin",
        "blobs/../store.db",
        "blobs\\evil",
        "blobs/a:b",
        "blobs/",
    ] {
        assert!(
            store.file_action(bad, StoreFileAction::Read).is_err(),
            "must reject invalid relative path {bad:?}"
        );
    }

    let payload = b"hello-file-action-bytes";
    assert!(!store.file_exists("blobs/abc").unwrap());
    assert_eq!(store.file_read("blobs/abc").unwrap(), None);
    let (wrote, len) = store.file_write("blobs/abc", payload, false).unwrap();
    assert!(wrote);
    assert_eq!(len, payload.len() as u64);
    assert!(dir.path().join("blobs/abc").is_file());
    assert!(store.file_exists("blobs/abc").unwrap());
    assert_eq!(store.file_read("blobs/abc").unwrap().as_deref(), Some(payload.as_slice()));

    // Non-overwrite write preserves original bytes cleanly.
    let (wrote2, len2) = store.file_write("blobs/abc", b"different", false).unwrap();
    assert!(!wrote2);
    assert_eq!(len2, payload.len() as u64);
    assert_eq!(store.file_read("blobs/abc").unwrap().as_deref(), Some(payload.as_slice()));

    // Symlink component is rejected.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.path().join("blobs/abc"), dir.path().join("blobs/link")).unwrap();
        assert!(store.file_read("blobs/link").is_err());
        assert!(store.file_write("blobs/link", b"x", true).is_err());
    }

    assert!(store.file_delete("blobs/abc").unwrap());
    assert!(!store.file_delete("blobs/abc").unwrap());
    assert_eq!(store.file_read("blobs/abc").unwrap(), None);

    // `drop_empty_tables` refuses core tables and non-empty tables, and drops empty ones.
    store.ensure_record_table::<TempOrmRow>().unwrap();
    let owner = Caller::human_owner();
    store
        .table_put(
            &owner,
            &TempOrmRow { id: "r1".into(), payload: "keep".into() },
            None,
            true,
        )
        .unwrap();
    assert!(compact_sqlite_store(
        &db_path,
        &CompactOptions { drop_empty_tables: vec!["nodes".into()], ..Default::default() }
    )
    .is_err());
    assert!(compact_sqlite_store(
        &db_path,
        &CompactOptions {
            drop_empty_tables: vec!["sample_orm_rows".into()],
            ..Default::default()
        }
    )
    .is_err());

    assert!(store.table_delete::<TempOrmRow>(&owner, "r1", None, true).unwrap());
    drop(store);
    let rep = compact_sqlite_store(
        &db_path,
        &CompactOptions {
            drop_empty_tables: vec!["sample_orm_rows".into()],
            vacuum: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(rep.tables_dropped, vec!["sample_orm_rows".to_string()]);
    let raw = Connection::open(&db_path).unwrap();
    let exists: i64 = raw
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='sample_orm_rows'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(exists, 0);
}

#[tokio::test]
async fn table_state_query_does_not_create_missing_sibling_file_and_sibling_cache_is_capped() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("store.db");
    let store = impromptu_store::open_sqlite_store(&db_path).unwrap();

    // Read-only state_fn query against missing sibling MUST NOT create a file on disk.
    let state_fn = store.scoped_state_fn("agent:worker1");
    let res = state_fn("table:quota_profiles?file=missing_sib.db".to_string()).await.unwrap();
    assert_eq!(res, Some(json!([])));
    assert!(
        !dir.path().join("missing_sib.db").exists(),
        "read-only table state query must not create sibling DB on disk"
    );

    // Sibling cache is capped at MAX_SIBLING_STORES (16).
    for i in 0..impromptu_store::backend::MAX_SIBLING_STORES {
        let name = format!("sib_{i:02}.db");
        assert!(store.open_sibling(&name).unwrap().is_some());
    }
    // Re-opening an already-cached sibling succeeds even at cap.
    assert!(store.open_sibling("sib_00.db").unwrap().is_some());
    // Opening a 17th distinct sibling fails cleanly.
    let overflow = store.open_sibling("sib_overflow.db").unwrap_err();
    assert!(overflow.contains("limit"), "unexpected overflow error: {overflow}");
    assert!(!dir.path().join("sib_overflow.db").exists());
}

#[test]
fn reopened_sqlite_table_delete_introspects_non_core_table_and_rejects_core_tables() {
    use impromptu_store::{CommitError, SqlVal, TableQuery};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let c = Caller::new("del-reopen-test");
    {
        let st1 = impromptu_store::open_sqlite_store(&db).unwrap();
        st1.ensure_record_table::<WidgetRow>().unwrap();
        st1.table_put(
            &c,
            &WidgetRow {
                id: "w1".into(),
                count: 7,
                ratio: 1.0,
                enabled: true,
                raw: vec![],
                note: None,
                opt_n: None,
                opt_r: None,
                opt_b: None,
                opt_raw: None,
                opt_meta: None,
                meta: json!({}),
            },
            None,
            true,
        )
        .unwrap();
        st1.table_put(
            &c,
            &WidgetRow {
                id: "w2".into(),
                count: 9,
                ratio: 2.0,
                enabled: false,
                raw: vec![],
                note: None,
                opt_n: None,
                opt_r: None,
                opt_b: None,
                opt_raw: None,
                opt_meta: None,
                meta: json!({}),
            },
            None,
            true,
        )
        .unwrap();
    }

    // Reopen fresh Store without calling `ensure_record_table::<WidgetRow>()`.
    let st2 = impromptu_store::open_sqlite_store(&db).unwrap();
    assert!(st2.table_delete::<WidgetRow>(&c, "w1", Some(1), true).unwrap());
    assert!(st2.table_delete::<WidgetRow>(&c, "w2", None, true).unwrap());
    assert!(st2.try_table_query::<WidgetRow>(TableQuery::new()).unwrap().is_empty());

    // Core store tables cannot be deleted via CommitOp::TableDelete.
    for core_tbl in ["nodes", "edges", "events", "node_tag_index", "store_meta"] {
        let err = st2
            .commit_as(
                &c,
                &[],
                &[CommitOp::TableDelete {
                    table: core_tbl.into(),
                    pk: SqlVal::Text("x".into()),
                    actor: c.principal.clone(),
                    silent: true,
                }],
            )
            .unwrap_err();
        assert!(
            matches!(err, CommitError::Validation(_)),
            "expected validation error deleting core table {core_tbl}, got: {err:?}"
        );
    }
}

#[test] // allow_core_test
fn delete_legacy_nodes_preserves_bare_topic_tagged_and_multi_tagged_nodes() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("delete_legacy_safe.db");
    let st = impromptu_store::open_sqlite_store(&db).unwrap();
    let owner = cal("human:owner");
    let lead = cal("agent:lead");
    let worker = cal("agent:w1");

    let put = |caller: &Caller, id: &str, tags: &[&str], body: serde_json::Value| {
        st.node_put(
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

    put(&lead, "task-1", &["task", "model", "status:todo"], json!({"title": "v1"}));
    let task_v2 = put(&lead, "task-1", &["task", "model", "status:in_progress"], json!({"title": "v2"}));
    assert_eq!(task_v2.version, 2);

    let preserved = vec![
        task_v2,
        put(&lead, "goal-1", &["goal", "model"], json!({"title": "Model goal"})),
        put(&owner, "msg-1", &["message", "model"], json!({"body": "About model"})),
        put(&lead, "kn-1", &["knowledge", "model"], json!({"title": "Model doc"})),
        put(&worker, "agent:w1", &["actor", "agent", "model"], json!({"role": "worker"})),
        put(&owner, "note-model", &["model"], json!({"note": "bare topic tag only"})),
        put(&owner, "model:tagged-task", &["model", "task"], json!({"title": "multi-tagged"})),
        put(&owner, "model:other-tag", &["custom"], json!({"note": "unrelated tag"})),
        put(&owner, "model:", &["model"], json!({"id": "empty-suffix"})),
    ];

    put(&owner, "model:legacy-tagged", &["model"], json!({"id": "legacy-tagged"}));
    put(&owner, "model:legacy-untagged", &[], json!({"id": "legacy-untagged"}));
    put(&lead, "model:legacy-agent-owned", &["model"], json!({"id": "legacy-agent-owned"}));

    st.delete_legacy_nodes("model", "model:").unwrap();
    for before in &preserved {
        let after = st
            .node_get(&before.id)
            .unwrap()
            .unwrap_or_else(|| panic!("node '{}' was unexpectedly deleted", before.id));
        assert_eq!(after.version, before.version, "version changed for {}", before.id);
        assert_eq!(after.tags, before.tags, "tags changed for {}", before.id);
        assert_eq!(after.body, before.body, "body changed for {}", before.id);
        assert_eq!(after.owner, before.owner, "owner changed for {}", before.id);
    }
    for id in ["model:legacy-tagged", "model:legacy-untagged", "model:legacy-agent-owned"] {
        assert!(st.node_get(id).unwrap().is_none(), "legacy node {id} should be deleted");
    }

    // Empty prefix or empty tag fails closed without deleting anything.
    assert!(st.delete_legacy_nodes("model", "").is_err());
    assert!(st.delete_legacy_nodes("model", "   ").is_err());
    assert!(st.delete_legacy_nodes("   ", "model:").is_err());

    let seq = st.events_since(0, Some(1000)).unwrap().last().map_or(0, |e| e.seq);
    st.delete_legacy_nodes("MODEL", "model:").unwrap();
    assert!(st.events_since(seq, Some(100)).unwrap().is_empty());
    assert!(st.node_get("note-model").unwrap().is_some());
}

#[test]
fn wal_reader_pool_empty_db_read_your_writes_schema_ddl_and_mode_ro() {
    use impromptu_store::{
        apply_tags, list_tag_summaries, node_tag_entries, open_sqlite_store, query_tags,
        ApplyTagsReq, ColDef, ColType, Filter, IncomingTreeQuery, QueryTagsReq, SqliteBackend,
        SqlVal, StoreBackend, StoreRead, StoreReadResult, TableQuery, TableSchema, TableSpec,
        TaggedPageQuery,
    };
    use std::collections::BTreeMap;
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("fresh_wal.db");
    let backend = Arc::new(SqliteBackend::open(&db).unwrap());
    assert!((4..=8).contains(&backend.read_pool_capacity()));
    let st = Store::from_backend(Arc::clone(&backend) as Arc<dyn StoreBackend>);
    st.seed_owner("human:owner").unwrap();
    let owner = Caller::new("human:owner");

    let spec_v1 = TableSpec::from(&TableSchema {
        name: "widgets",
        columns: &[
            ColDef { name: "id", ty: ColType::Text, nullable: false },
            ColDef { name: "label", ty: ColType::Text, nullable: false },
        ],
        primary_key: "id",
        indexes: &[],
        versioned: true,
    });
    let spec_v2 = TableSpec::from(&TableSchema {
        name: "widgets",
        columns: &[
            ColDef { name: "id", ty: ColType::Text, nullable: false },
            ColDef { name: "label", ty: ColType::Text, nullable: false },
            ColDef { name: "weight", ty: ColType::Int, nullable: false },
        ],
        primary_key: "id",
        indexes: &[],
        versioned: true,
    });

    // 1. Freshly created/empty DB before first write across all read surfaces.
    assert!(st.node_get("missing").unwrap().is_none());
    assert!(st.node_query(NodeQuery::default()).unwrap().is_empty());
    assert!(st.edge_list(None, None).unwrap().is_empty());
    assert!(st.events_since(0, None).unwrap().is_empty());
    assert_eq!(st.head_seq().unwrap(), 0);
    assert_eq!(st.sync_meta().unwrap().head_seq, 0);
    assert_eq!(st.after_cursor().unwrap(), 0);
    assert!(backend.active_nodes_page(None, 50).unwrap().is_empty());
    assert!(list_tag_summaries(&st, None).unwrap().is_empty());
    assert!(node_tag_entries(&st, None, Some("task"), Some(10)).unwrap().is_empty());
    assert!(backend
        .query_tagged_page(&TaggedPageQuery { tag: "task".into(), ..Default::default() })
        .unwrap()
        .items
        .is_empty());
    assert!(backend
        .query_incoming_tree(&IncomingTreeQuery {
            root_id: "missing".into(),
            edge_kinds: vec!["reply_to".into()],
            ..Default::default()
        })
        .unwrap()
        .items
        .is_empty());
    assert!(backend
        .try_read_table_spec(
            &spec_v1,
            StoreRead::TableQuery { table: "widgets".into(), query: TableQuery::default() },
        )
        .unwrap()
        .is_none());
    match st
        .read(StoreRead::Snapshot {
            reads: vec![
                StoreRead::HeadSeq,
                StoreRead::Nodes {
                    owner: None,
                    tags: vec!["task".into()],
                    any_tags: vec![],
                    exclude_tags: vec![],
                    order_by: None,
                    limit: Some(10),
                },
                StoreRead::Edges { src: None, dst: None, kind: None },
            ],
        })
        .unwrap()
    {
        StoreReadResult::Snapshot(snap) => {
            assert_eq!(snap.seq, 0);
            assert_eq!(snap.results.len(), 3);
        }
        other => panic!("expected Snapshot, got {other:?}"),
    }

    // 2. Strict immediate read-your-own-writes across node_put, edge_put, event_emit, tags,
    //    table_* (including additive migration + drop_table), and Snapshot.
    for i in 1..=24u64 {
        let id = format!("n-{i}");
        st.node_put(
            &owner,
            NodePutReq {
                id: Some(id.clone()),
                tags: vec!["item".into(), format!("batch:{}", i % 3)],
                body: json!({ "i": i }),
                expected_version: Some(0),
            },
        )
        .unwrap();
        let got = st.node_get(&id).unwrap().expect("immediate read-after-node_put");
        assert_eq!(got.body["i"], json!(i));
        let edge =
            st.edge_put_kind(&owner, &id, &Handle::Node("root".into()), "child_of").unwrap();
        assert_eq!(edge.kind, "child_of");
        assert_eq!(st.edge_list(Some(&id), Some("node:root")).unwrap().len(), 1);
        let ev = st.emit_event(&owner, "custom.ping", &id, Some(json!({ "i": i }))).unwrap();
        let tail = st.events_since(ev.seq - 1, Some(10)).unwrap();
        assert_eq!(tail.last().map(|e| e.seq), Some(ev.seq));
        assert_eq!(st.head_seq().unwrap(), ev.seq);
    }

    apply_tags(
        &st,
        &owner,
        ApplyTagsReq {
            node_id: "n-1".into(),
            add: vec!["pinned".into()],
            remove: vec![],
            expected_version: None,
        },
    )
    .unwrap();
    let pinned = query_tags(
        &st,
        QueryTagsReq {
            tags: vec!["pinned".into()],
            match_all: true,
            exclude_tags: vec![],
            node_id: None,
            prefix: None,
            limit: Some(10),
        },
    )
    .unwrap();
    assert_eq!(pinned.node_ids, vec!["n-1".to_string()]);

    // Table create -> write -> pooled read -> additive ALTER TABLE -> pooled read -> drop_table.
    backend.ensure_table_spec(&spec_v1).unwrap();
    backend
        .commit(
            &[],
            &[CommitOp::TablePut {
                actor: "human:owner".into(),
                table: "widgets".into(),
                pk: SqlVal::Text("w1".into()),
                values: BTreeMap::from([
                    ("id".into(), SqlVal::Text("w1".into())),
                    ("label".into(), SqlVal::Text("alpha".into())),
                ]),
                silent: false,
            }],
        )
        .unwrap();
    match st
        .read(StoreRead::TableGet { table: "widgets".into(), pk: SqlVal::Text("w1".into()) })
        .unwrap()
    {
        StoreReadResult::TableRow(Some(r)) => {
            assert_eq!(r.columns.get("label"), Some(&SqlVal::Text("alpha".into())));
        }
        other => panic!("expected w1 row, got {other:?}"),
    }
    backend.ensure_table_spec(&spec_v2).unwrap();
    match st
        .read(StoreRead::TableQuery {
            table: "widgets".into(),
            query: TableQuery {
                filters: vec![Filter::eq("id", SqlVal::Text("w1".into()))],
                ..Default::default()
            },
        })
        .unwrap()
    {
        StoreReadResult::TableRows(rows) => {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].columns.get("weight"), Some(&SqlVal::Int(0)));
        }
        other => panic!("expected migrated w1 row, got {other:?}"),
    }
    assert!(backend.drop_table("widgets").unwrap());
    assert!(backend
        .try_read_table_spec(
            &spec_v2,
            StoreRead::TableGet { table: "widgets".into(), pk: SqlVal::Text("w1".into()) },
        )
        .unwrap()
        .is_none());

    // 3. `mode=ro` URI and `open_read_only`: reads live WAL commits via its own reader pool,
    //    rejects all writes, and never creates missing database or sibling files.
    let missing_ro = dir.path().join("does_not_exist.db");
    let missing_uri = format!("file:{}?mode=ro", missing_ro.display());
    assert!(open_sqlite_store(&missing_uri).is_err());
    assert!(!missing_ro.exists());

    let ro_uri = format!("file:{}?mode=ro", db.display());
    let ro_backend = Arc::new(SqliteBackend::open(&ro_uri).unwrap());
    assert!(ro_backend.is_read_only());
    assert!((4..=8).contains(&ro_backend.read_pool_capacity()));
    let ro_store = Store::from_backend(Arc::clone(&ro_backend) as Arc<dyn StoreBackend>);
    assert_eq!(ro_store.node_get("n-24").unwrap().unwrap().body["i"], json!(24));
    assert!(ro_store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("ro-denied".into()),
                tags: vec!["item".into()],
                body: json!({}),
                expected_version: Some(0),
            },
        )
        .is_err());
    assert!(ro_backend.open_sibling("missing_sib.db").unwrap().is_none());
    assert!(!dir.path().join("missing_sib.db").exists());

    // Live commit on writer is immediately visible to `mode=ro` store.
    st.node_put(
        &owner,
        NodePutReq {
            id: Some("n-live".into()),
            tags: vec!["item".into()],
            body: json!({ "live": true }),
            expected_version: Some(0),
        },
    )
    .unwrap();
    assert_eq!(ro_store.node_get("n-live").unwrap().unwrap().body["live"], json!(true));
}

#[test]
fn wal_reader_pool_concurrent_readers_writer_checkpoints_and_multistore_isolation() {
    use impromptu_store::{
        ColDef, ColType, IncomingTreeQuery, SqliteBackend, SqlVal, StoreBackend, StoreRead,
        StoreReadResult, StoreRouter, StoreSlot, TableQuery, TableSchema, TableSpec,
        TaggedPageQuery,
    };
    use std::collections::BTreeMap;
    use std::sync::{
        atomic::{AtomicBool, AtomicU64},
        Arc,
    };

    let dir = tempfile::tempdir().unwrap();
    let db_a = dir.path().join("primary.db");
    let db_b = dir.path().join("attached.db");
    let back_a = Arc::new(SqliteBackend::open(&db_a).unwrap());
    let back_b = Arc::new(SqliteBackend::open(&db_b).unwrap());
    let store_a = Store::from_backend(Arc::clone(&back_a) as Arc<dyn StoreBackend>);
    let store_b = Store::from_backend(Arc::clone(&back_b) as Arc<dyn StoreBackend>);
    let owner = Caller::new("human:owner");

    let tbl = TableSpec::from(&TableSchema {
        name: "kv_bench",
        columns: &[
            ColDef { name: "k", ty: ColType::Text, nullable: false },
            ColDef { name: "v", ty: ColType::Int, nullable: false },
        ],
        primary_key: "k",
        indexes: &[],
        versioned: true,
    });
    back_a.ensure_table_spec(&tbl).unwrap();

    // Seed primary and attached stores with disjoint markers and graph rows.
    store_a
        .node_put(
            &owner,
            NodePutReq {
                id: Some("root".into()),
                tags: vec!["feed".into(), "scope:primary".into()],
                body: json!({ "store": "primary", "step": 0 }),
                expected_version: Some(0),
            },
        )
        .unwrap();
    store_b
        .node_put(
            &owner,
            NodePutReq {
                id: Some("root".into()),
                tags: vec!["feed".into(), "scope:attached".into()],
                body: json!({ "store": "attached" }),
                expected_version: Some(0),
            },
        )
        .unwrap();

    let router = StoreRouter::from_stores(vec![
        StoreSlot {
            alias: "default".into(),
            store: store_a.clone(),
            default_caller: owner.clone(),
            primary: true,
        },
        StoreSlot {
            alias: "aux".into(),
            store: store_b.clone(),
            default_caller: owner.clone(),
            primary: false,
        },
    ])
    .unwrap();
    assert_eq!(
        router.resolve(None).unwrap().store.node_get("root").unwrap().unwrap().body["store"],
        json!("primary")
    );
    assert_eq!(
        router
            .resolve(Some("aux"))
            .unwrap()
            .store
            .node_get("root")
            .unwrap()
            .unwrap()
            .body["store"],
        json!("attached")
    );
    drop(router);

    // Hammer primary with 10 concurrent reader threads alongside continuous commits, immediate
    // cross-connection read-your-writes assertions, and passive WAL checkpoints.
    let published_step = Arc::new(AtomicU64::new(0));
    let published_seq = Arc::new(AtomicU64::new(store_a.head_seq().unwrap()));
    let done = Arc::new(AtomicBool::new(false));
    let total_reads = Arc::new(AtomicU64::new(0));

    let readers: Vec<_> = (0..10usize)
        .map(|tid| {
            let st = store_a.clone();
            let b = Arc::clone(&back_a);
            let st_aux = store_b.clone();
            let pub_step = Arc::clone(&published_step);
            let pub_seq = Arc::clone(&published_seq);
            let done_flag = Arc::clone(&done);
            let reads_cnt = Arc::clone(&total_reads);
            std::thread::spawn(move || {
                let mut local = 0u64;
                while !done_flag.load(Ordering::Acquire) || local < 20 {
                    // Snapshot committed milestone BEFORE acquiring pooled reader: reader MUST see
                    // at least `min_seq` and `item-{min_step}` (zero stale-snapshot lag).
                    let min_step = pub_step.load(Ordering::Acquire);
                    let min_seq = pub_seq.load(Ordering::Acquire);
                    match st
                        .read(StoreRead::Snapshot {
                            reads: vec![
                                StoreRead::HeadSeq,
                                StoreRead::Nodes {
                                    owner: None,
                                    tags: vec!["feed".into()],
                                    any_tags: vec![],
                                    exclude_tags: vec![],
                                    order_by: None,
                                    limit: Some(25),
                                },
                                StoreRead::Edges {
                                    src: None,
                                    dst: Some("node:root".into()),
                                    kind: Some("reply_to".into()),
                                },
                                StoreRead::EventsSince {
                                    since_seq: min_seq.saturating_sub(5),
                                    limit: Some(16),
                                },
                                StoreRead::TagCounts { prefix: Some("feed".into()) },
                                StoreRead::TableQuery {
                                    table: "kv_bench".into(),
                                    query: TableQuery { limit: Some(10), ..Default::default() },
                                },
                            ],
                        })
                        .unwrap()
                    {
                        StoreReadResult::Snapshot(snap) => {
                            assert!(
                                snap.seq >= min_seq,
                                "reader {tid} saw stale snapshot seq {} < committed {min_seq}",
                                snap.seq
                            );
                            assert_eq!(
                                snap.results[0],
                                StoreReadResult::HeadSeq(snap.seq),
                                "Snapshot must be repeatable-read within transaction"
                            );
                        }
                        other => panic!("expected Snapshot, got {other:?}"),
                    }
                    if min_step > 0 {
                        let must_exist = format!("item-{min_step}");
                        let node = st.node_get(&must_exist).unwrap().unwrap_or_else(|| {
                            panic!("reader {tid} missed committed node {must_exist}")
                        });
                        assert_eq!(node.body["step"], json!(min_step));
                    }
                    if local.is_multiple_of(4) {
                        let page = b
                            .query_tagged_page(&TaggedPageQuery {
                                tag: "feed".into(),
                                limit: Some(15),
                                ..Default::default()
                            })
                            .unwrap();
                        assert!(!page.items.is_empty());
                        let _ = b
                            .query_incoming_tree(&IncomingTreeQuery {
                                root_id: "root".into(),
                                edge_kinds: vec!["reply_to".into()],
                                limit: Some(20),
                                ..Default::default()
                            })
                            .unwrap();
                        // Verify attached store stays strictly isolated under concurrent load.
                        assert_eq!(
                            st_aux.node_get("root").unwrap().unwrap().body["store"],
                            json!("attached")
                        );
                        assert!(st_aux.node_get("item-1").unwrap().is_none());
                    }
                    local += 1;
                }
                reads_cnt.fetch_add(local, Ordering::Relaxed);
            })
        })
        .collect();

    // Separate checkpointer connection running concurrent PASSIVE/RESTART checkpoints.
    let ckpt_db = db_a.clone();
    let ckpt_done = Arc::clone(&done);
    let checkpointer = std::thread::spawn(move || {
        let c = Connection::open(&ckpt_db).unwrap();
        c.busy_timeout(Duration::from_millis(5_000)).unwrap();
        while !ckpt_done.load(Ordering::Acquire) {
            let _: (i64, i64, i64) = c
                .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
    });

    for step in 1..=80u64 {
        let id = format!("item-{step}");
        let res = back_a
            .commit(
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(id.clone()),
                        tags: vec!["feed".into(), format!("mod:{}", step % 4)],
                        owner: "human:owner".into(),
                        body: json!({ "step": step, "payload": "x".repeat(256) }),
                    },
                    CommitOp::PutEdge {
                        actor: "human:owner".into(),
                        src: id.clone(),
                        dst: Handle::Node("root".into()),
                        kind: Some("reply_to".into()),
                    },
                    CommitOp::TablePut {
                        actor: "human:owner".into(),
                        table: "kv_bench".into(),
                        pk: SqlVal::Text(format!("k-{}", step % 8)),
                        values: BTreeMap::from([
                            ("k".into(), SqlVal::Text(format!("k-{}", step % 8))),
                            ("v".into(), SqlVal::Int(step as i64)),
                        ]),
                        silent: false,
                    },
                ],
            )
            .unwrap();
        // Immediate same-thread read-your-own-writes through the pooled reader.
        let got = store_a.node_get(&id).unwrap().expect("writer thread RYW");
        assert_eq!(got.body["step"], json!(step));
        // Publish seq first, then step (or seq alongside step): readers that load step first then
        // check `item-{step}` always see the already-committed WAL frame.
        published_seq.store(res.head_seq, Ordering::Release);
        published_step.store(step, Ordering::Release);
    }

    done.store(true, Ordering::Release);
    checkpointer.join().unwrap();
    for r in readers {
        r.join().unwrap();
    }
    assert!(total_reads.load(Ordering::Relaxed) >= 200);
    assert_eq!(store_a.node_get("item-80").unwrap().unwrap().body["step"], json!(80));

    // Cleanly drop all handles and confirm zero lingering FDs in tempdir.
    drop(store_a);
    drop(store_b);
    drop(back_a);
    drop(back_b);
    #[cfg(target_os = "linux")]
    {
        let leaked: Vec<_> = std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .flatten()
            .filter_map(|e| std::fs::read_link(e.path()).ok())
            .filter(|p| {
                let s = p.to_string_lossy();
                Path::new(s.strip_suffix(" (deleted)").unwrap_or(&s)).starts_with(dir.path())
            })
            .collect();
        assert!(leaked.is_empty(), "leaked FDs after concurrent WAL stress: {leaked:?}");
    }
}

#[test]
fn wal_reader_pool_concurrent_throughput_and_latency_vs_single_mutex_baseline() {
    use impromptu_store::{
        SqliteBackend, StoreBackend, StoreRead, StoreReadResult, TaggedPageQuery,
    };
    use std::sync::{
        atomic::{AtomicBool, AtomicU64},
        Arc, Barrier, Mutex,
    };
    use std::time::Instant;

    const THREADS: usize = 8;
    const ITERS_PER_THREAD: usize = 40;
    const SEED_NODES: usize = 1_500;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("bench.db");
    let backend = Arc::new(SqliteBackend::open(&db).unwrap());
    let payload = "p".repeat(512);
    for chunk in 0..(SEED_NODES / 50) {
        let mut ops = Vec::with_capacity(100);
        for off in 0..50 {
            let idx = chunk * 50 + off;
            let id = format!("node-{idx:05}");
            ops.push(CommitOp::PutNode {
                id: Some(id.clone()),
                tags: vec![
                    "message".into(),
                    format!("chan:{}", idx % 5),
                    format!("topic:{}", idx % 17),
                ],
                owner: if idx.is_multiple_of(2) {
                    "human:owner".into()
                } else {
                    "agent:worker".into()
                },
                body: json!({ "idx": idx, "text": payload }),
            });
            ops.push(CommitOp::PutEdge {
                actor: "human:owner".into(),
                src: id,
                dst: Handle::Node(format!("node-{:05}", idx / 10)),
                kind: Some("reply_to".into()),
            });
        }
        backend.commit(&[], &ops).unwrap();
    }

    let percentile_us = |samples: &mut [u64], pct: usize| -> u64 {
        samples.sort_unstable();
        let idx = ((samples.len() - 1) * pct) / 100;
        samples[idx]
    };

    // Warm pooled readers and checkpoint initial seed WAL into main DB so both baseline and pool
    // run against identical steady-state WAL geometry.
    {
        let ck = Connection::open(&db).unwrap();
        let _: (i64, i64, i64) = ck
            .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
    }

    // Baseline: single `Arc<Mutex<Connection>>` with pre-S1a default PRAGMAs
    // (`synchronous=FULL`, `cache_size=-2000`, `mmap_size=0`) over the same populated WAL DB.
    let (base_wall, base_samples, base_writes) = {
        let base_conn = Connection::open(&db).unwrap();
        base_conn
            .execute_batch(
                "PRAGMA busy_timeout=5000; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; \
                 PRAGMA cache_size=-2000; PRAGMA mmap_size=0;",
            )
            .unwrap();
        base_conn.set_prepared_statement_cache_capacity(64);
        let shared = Arc::new(Mutex::new(base_conn));
        let start_bar = Arc::new(Barrier::new(THREADS + 2));
        let stop_writer = Arc::new(AtomicBool::new(false));
        let writes = Arc::new(AtomicU64::new(0));
        let w_conn = Arc::clone(&shared);
        let w_bar = Arc::clone(&start_bar);
        let w_stop = Arc::clone(&stop_writer);
        let w_cnt = Arc::clone(&writes);
        let writer = std::thread::spawn(move || {
            w_bar.wait();
            let mut n = 0u64;
            while !w_stop.load(Ordering::Acquire) {
                let c = w_conn.lock().unwrap();
                c.execute_batch("BEGIN IMMEDIATE;").unwrap();
                c.execute(
                    "UPDATE nodes SET version = version + 1, updated_at = updated_at + 1 WHERE id = 'node-00000'",
                    [],
                )
                .unwrap();
                c.execute_batch("COMMIT;").unwrap();
                drop(c);
                n += 1;
                std::thread::sleep(Duration::from_millis(2));
            }
            w_cnt.store(n, Ordering::Release);
        });
        let hs: Vec<_> = (0..THREADS)
            .map(|tid| {
                let c = Arc::clone(&shared);
                let bar = Arc::clone(&start_bar);
                std::thread::spawn(move || {
                    let mut lats = Vec::with_capacity(ITERS_PER_THREAD);
                    let chan = format!("chan:{}", tid % 5);
                    bar.wait();
                    for it in 0..ITERS_PER_THREAD {
                        let t0 = Instant::now();
                        let g = c.lock().unwrap();
                        let mut cstmt = g
                            .prepare_cached(
                                "SELECT COUNT(*) FROM (SELECT 1 FROM node_tag_index WHERE tag = ?1 LIMIT 513)",
                            )
                            .unwrap();
                        let _: i64 = cstmt.query_row(["message"], |r| r.get(0)).unwrap();
                        let _: i64 = cstmt.query_row([&chan], |r| r.get(0)).unwrap();
                        let mut stmt = g
                            .prepare_cached(
                                "SELECT n.id,n.tags,n.owner,n.body,n.version,n.updated_at,n.deleted \
                                 FROM node_tag_index d CROSS JOIN nodes n ON n.id = d.node_id AND n.deleted=0 \
                                 WHERE d.tag = ?1 AND EXISTS (SELECT 1 FROM node_tag_index t WHERE t.tag = 'message' AND t.node_id = n.id) \
                                 ORDER BY n.updated_at DESC, n.id ASC LIMIT 100",
                            )
                            .unwrap();
                        let ns: Vec<_> = stmt
                            .query_map([&chan], |r| {
                                Ok(impromptu_store::build_node((
                                    r.get(0)?,
                                    r.get(1)?,
                                    r.get(2)?,
                                    r.get(3)?,
                                    r.get(4)?,
                                    r.get(5)?,
                                    r.get::<_, i64>(6)? != 0,
                                ))
                                .unwrap())
                            })
                            .unwrap()
                            .map(Result::unwrap)
                            .collect();
                        assert_eq!(ns.len(), 100);
                        let mut estmt = g
                            .prepare_cached(
                                "SELECT seq,kind,actor,target,payload,created_at,client_op_id \
                                 FROM events WHERE seq > ?1 ORDER BY seq ASC LIMIT 100",
                            )
                            .unwrap();
                        let es: Vec<_> = estmt
                            .query_map([(it * 10) as i64], |r| {
                                Ok(impromptu_store::build_event_with_op_id((
                                    r.get(0)?,
                                    r.get(1)?,
                                    r.get(2)?,
                                    r.get(3)?,
                                    r.get(4)?,
                                    r.get(5)?,
                                    r.get(6)?,
                                ))
                                .unwrap())
                            })
                            .unwrap()
                            .map(Result::unwrap)
                            .collect();
                        assert_eq!(es.len(), 100);
                        drop(estmt);
                        drop(stmt);
                        drop(cstmt);
                        drop(g);
                        lats.push(t0.elapsed().as_micros() as u64);
                    }
                    lats
                })
            })
            .collect();
        start_bar.wait();
        let t0 = Instant::now();
        let mut all = Vec::with_capacity(THREADS * ITERS_PER_THREAD);
        for h in hs {
            all.extend(h.join().unwrap());
        }
        let wall = t0.elapsed();
        stop_writer.store(true, Ordering::Release);
        writer.join().unwrap();
        (wall, all, writes.load(Ordering::Acquire))
    };

    // Warm pooled readers once, then run identical 8-thread workload + concurrent writer on
    // `SqliteBackend` (WAL read-only pool + tuned PRAGMAs).
    let _ = backend
        .query_tagged_page(&TaggedPageQuery {
            tag: "message".into(),
            limit: Some(5),
            ..Default::default()
        })
        .unwrap();
    let (pool_wall, pool_samples, pool_writes) = {
        let start_bar = Arc::new(Barrier::new(THREADS + 2));
        let stop_writer = Arc::new(AtomicBool::new(false));
        let writes = Arc::new(AtomicU64::new(0));
        let wb = Arc::clone(&backend);
        let w_bar = Arc::clone(&start_bar);
        let w_stop = Arc::clone(&stop_writer);
        let w_cnt = Arc::clone(&writes);
        let writer = std::thread::spawn(move || {
            w_bar.wait();
            let mut n = 0u64;
            while !w_stop.load(Ordering::Acquire) {
                wb.commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("node-00000".into()),
                        tags: vec!["message".into(), "chan:0".into(), "topic:0".into()],
                        owner: "human:owner".into(),
                        body: json!({ "idx": 0, "rev": n }),
                    }],
                )
                .unwrap();
                n += 1;
                std::thread::sleep(Duration::from_millis(2));
            }
            w_cnt.store(n, Ordering::Release);
        });
        let hs: Vec<_> = (0..THREADS)
            .map(|tid| {
                let b = Arc::clone(&backend);
                let bar = Arc::clone(&start_bar);
                std::thread::spawn(move || {
                    let mut lats = Vec::with_capacity(ITERS_PER_THREAD);
                    let chan = format!("chan:{}", tid % 5);
                    bar.wait();
                    for it in 0..ITERS_PER_THREAD {
                        let t0 = Instant::now();
                        match b
                            .read(StoreRead::Nodes {
                                owner: None,
                                tags: vec!["message".into(), chan.clone()],
                                any_tags: vec![],
                                exclude_tags: vec![],
                                order_by: None,
                                limit: Some(100),
                            })
                            .unwrap()
                        {
                            StoreReadResult::Nodes(ns) => assert_eq!(ns.len(), 100),
                            other => panic!("unexpected {other:?}"),
                        }
                        match b
                            .read(StoreRead::EventsSince {
                                since_seq: (it * 10) as u64,
                                limit: Some(100),
                            })
                            .unwrap()
                        {
                            StoreReadResult::Events(es) => assert_eq!(es.len(), 100),
                            other => panic!("unexpected {other:?}"),
                        }
                        lats.push(t0.elapsed().as_micros() as u64);
                    }
                    lats
                })
            })
            .collect();
        start_bar.wait();
        let t0 = Instant::now();
        let mut all = Vec::with_capacity(THREADS * ITERS_PER_THREAD);
        for h in hs {
            all.extend(h.join().unwrap());
        }
        let wall = t0.elapsed();
        stop_writer.store(true, Ordering::Release);
        writer.join().unwrap();
        (wall, all, writes.load(Ordering::Acquire))
    };

    let total_batches = (THREADS * ITERS_PER_THREAD) as f64;
    let mut bs = base_samples;
    let mut ps = pool_samples;
    let (b_p50, b_p95) = (percentile_us(&mut bs, 50), percentile_us(&mut bs, 95));
    let (p_p50, p_p95) = (percentile_us(&mut ps, 50), percentile_us(&mut ps, 95));
    let b_qps = total_batches / base_wall.as_secs_f64();
    let p_qps = total_batches / pool_wall.as_secs_f64();
    let speedup = p_qps / b_qps;
    eprintln!(
        "[wal_read_pool_bench] pool_cap={} threads={THREADS} batches={} | \
         baseline(1-mutex): wall={:.2}ms qps={:.0}/s p50={}us p95={}us writes={base_writes} | \
         pooled(WAL-ro): wall={:.2}ms qps={:.0}/s p50={}us p95={}us writes={pool_writes} | \
         speedup={speedup:.2}x",
        backend.read_pool_capacity(),
        THREADS * ITERS_PER_THREAD,
        base_wall.as_secs_f64() * 1e3,
        b_qps,
        b_p50,
        b_p95,
        pool_wall.as_secs_f64() * 1e3,
        p_qps,
        p_p50,
        p_p95,
    );
    assert_eq!(ps.len(), THREADS * ITERS_PER_THREAD);
}

#[test]
fn sqlite_read_only_export_discovers_registered_and_legacy_tables_and_blobs() {
    use impromptu_store::{
        ColSpec, ColType, IndexSpec, SqlVal, SqliteBackend, StoreBackend, StoreExportRequest,
        StoreExportResult, TableSpec,
    };
    use std::collections::BTreeMap;
    use std::sync::Arc;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("export_src.db");
    let rw_be = Arc::new(SqliteBackend::open(&db_path).unwrap());
    let rw = Store::from_backend(rw_be.clone());

    let reg_spec = TableSpec {
        name: "typed_tbl".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("flag", ColType::Bool),
            ColSpec::new("meta", ColType::Json),
        ],
        indexes: vec![IndexSpec::new("idx_typed_flag", vec!["flag".into()])],
        versioned: true,
    };
    let drop_spec = TableSpec {
        name: "temp_drop".into(),
        primary_key: "id".into(),
        columns: vec![ColSpec::new("id", ColType::Text)],
        indexes: Vec::new(),
        versioned: false,
    };
    rw.ensure_table_spec(&reg_spec).unwrap();
    rw.ensure_table_spec(&drop_spec).unwrap();
    assert!(rw_be.drop_table("temp_drop").unwrap());

    rw_be
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("a".into()),
                    tags: vec!["note".into()],
                    owner: "human:owner".into(),
                body: json!({"v": 1}),
            },
            CommitOp::PutNode {
                id: Some("b".into()),
                tags: vec!["note".into()],
                owner: "human:owner".into(),
                body: json!({"v": 2}),
            },
            CommitOp::DeleteNode { id: "b".into(), actor: "human:owner".into() },
            CommitOp::PutEdge {
                actor: "human:owner".into(),
                src: "a".into(),
                dst: Handle::parse("node:a").unwrap(),
                kind: Some("self_ref".into()),
            },
            CommitOp::TablePut {
                table: "typed_tbl".into(),
                pk: SqlVal::Text("r1".into()),
                values: BTreeMap::from([
                    ("id".into(), SqlVal::Text("r1".into())),
                    ("flag".into(), SqlVal::Bool(true)),
                    ("meta".into(), SqlVal::Json(json!({"x": 1}))),
                ]),
                actor: "human:owner".into(),
                silent: false,
            },
            CommitOp::TablePut {
                table: "typed_tbl".into(),
                pk: SqlVal::Text("r2".into()),
                values: BTreeMap::from([
                    ("id".into(), SqlVal::Text("r2".into())),
                    ("flag".into(), SqlVal::Bool(false)),
                    ("meta".into(), SqlVal::Json(json!({"x": 2}))),
                ]),
                actor: "human:owner".into(),
                silent: false,
            },
        ],
    )
    .unwrap();
    rw_be.commit(
        &[],
        &[CommitOp::TablePatch {
            table: "typed_tbl".into(),
            pk: SqlVal::Text("r1".into()),
            fields: BTreeMap::from([("flag".into(), SqlVal::Bool(false))]),
            actor: "human:owner".into(),
            silent: true,
        }],
    )
    .unwrap();
    rw.prune_events_through(2).unwrap();
    assert_eq!(rw.advance_after_cursor(4).unwrap(), 4);
    rw.file_write("blobs/one.bin", b"abc", true).unwrap();
    rw.file_write("blobs/two.bin", b"defg", true).unwrap();
    std::fs::write(tmp.path().join("blobs/.hidden"), b"skip").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        tmp.path().join("blobs/one.bin"),
        tmp.path().join("blobs/link.bin"),
    )
    .unwrap();
    drop(rw);
    drop(rw_be);

    // Create a legacy ORM table directly via SQL with no persisted __table_spec__ entry.
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE legacy_tbl (
                id TEXT PRIMARY KEY,
                enabled INTEGER NOT NULL,
                doc TEXT NOT NULL,
                version INTEGER NOT NULL DEFAULT 1,
                updated_at INTEGER NOT NULL DEFAULT 0
            );
            CREATE UNIQUE INDEX idx_legacy_doc ON legacy_tbl (doc);
            INSERT INTO legacy_tbl VALUES ('l1', 1, '{\"ok\":true}', 3, 12345);
            INSERT INTO legacy_tbl VALUES ('l2', 0, '{\"ok\":false}', 2, 12399);",
        )
        .unwrap();
        let leftover: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM store_meta WHERE key = ?1",
                [impromptu_store::table_spec_meta_key("temp_drop")],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(leftover, 0, "drop_table must clean persisted table spec");
    }

    // Open strictly read-only without calling ensure_table.
    let ro = SqliteBackend::open_read_only(&db_path).unwrap();
    assert!(ro.is_read_only());
    assert!(ro
        .commit(
            &[],
            &[CommitOp::EmitEvent {
                kind: "nope".into(),
                actor: "human:owner".into(),
                target: "node:a".into(),
                payload: json!({}),
            }]
        )
        .is_err());

    let StoreExportResult::Manifest(m) =
        ro.export(StoreExportRequest::Manifest { include_blobs: true }).unwrap()
    else {
        panic!("expected manifest");
    };
    assert_eq!(m.source_kind, "sqlite");
    assert_eq!(m.active_nodes, 1);
    assert_eq!(m.deleted_nodes, 1);
    assert_eq!(m.edges, 1);
    assert_eq!(m.sync_meta.events_floor_seq, 2);
    assert_eq!(m.min_event_seq, Some(3));
    assert_eq!(m.after_cursor, 4);
    assert_eq!(m.blobs, Some(2));

    let typed = m.tables.iter().find(|t| t.spec.name == "typed_tbl").unwrap();
    assert!(!typed.affinity_inferred);
    assert_eq!(typed.row_count, 2);
    assert_eq!(typed.version_sum, Some(3));
    assert_eq!(typed.spec.find_col("flag").unwrap().ty, ColType::Bool);
    assert_eq!(typed.spec.find_col("meta").unwrap().ty, ColType::Json);

    let legacy = m.tables.iter().find(|t| t.spec.name == "legacy_tbl").unwrap();
    assert!(legacy.affinity_inferred);
    assert_eq!(legacy.row_count, 2);
    assert_eq!(legacy.version_sum, Some(5));
    assert_eq!(legacy.max_updated_at, Some(12399));
    assert!(!legacy.spec.find_col("id").unwrap().nullable);
    assert_eq!(legacy.spec.indexes.len(), 1);
    assert!(legacy.spec.indexes[0].unique);

    // Cursor pagination with limit = 1 over nodes, table rows, table keys, and blobs.
    let StoreExportResult::Nodes { rows: n_p1, next_cursor: n_c1 } = ro
        .export(StoreExportRequest::Nodes { after_id: None, min_updated_at: None, limit: Some(1) })
        .unwrap()
    else {
        panic!("expected nodes");
    };
    assert_eq!(n_p1.len(), 1);
    assert_eq!(n_p1[0].id, "a");
    let StoreExportResult::Nodes { rows: n_p2, next_cursor: n_c2 } = ro
        .export(StoreExportRequest::Nodes { after_id: n_c1, min_updated_at: None, limit: Some(1) })
        .unwrap()
    else {
        panic!("expected nodes");
    };
    assert_eq!(n_p2.len(), 1);
    assert_eq!(n_p2[0].id, "b");
    assert!(n_p2[0].deleted);
    assert!(n_c2.is_none());

    let StoreExportResult::TableKeys { rows: k1, next_cursor: kc } = ro
        .export(StoreExportRequest::TableKeys {
            table: "legacy_tbl".into(),
            after_pk: None,
            limit: Some(1),
        })
        .unwrap()
    else {
        panic!("expected keys");
    };
    assert_eq!(k1[0].version, Some(3));
    assert_eq!(kc, Some(SqlVal::Text("l1".into())));

    let StoreExportResult::Blobs { rows: blobs, next_cursor: bc } = ro
        .export(StoreExportRequest::Blobs { after_path: None, limit: Some(10) })
        .unwrap()
    else {
        panic!("expected blobs");
    };
    assert!(bc.is_none());
    let paths: Vec<&str> = blobs.iter().map(|b| b.path.as_str()).collect();
    assert_eq!(paths, vec!["blobs/one.bin", "blobs/two.bin"]);
}

#[test]
fn sqlite_op_dedupe_unmigrated_read_only_and_idempotent_lease_migration() {
    use impromptu_store::{
        sha256_hex_json, CommitError, OpReserveResult, OpStatusKind, SqliteBackend, StoreBackend,
        OP_DEDUPE_LEASE_TTL_MS,
    };
    use std::sync::{atomic::AtomicI64, Arc};

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("legacy_op_dedupe.db");
    // Bootstrap current schema, then recreate `op_dedupe` without `lease_expires_at_ms`
    // to simulate an existing pre-lease SQLite database.
    drop(SqliteBackend::open(&db_path).unwrap());
    let h = sha256_hex_json(&json!({ "op": "legacy" }));
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "DROP TABLE op_dedupe;
             CREATE TABLE op_dedupe (
                 caller TEXT NOT NULL,
                 client_op_id TEXT NOT NULL,
                 request_hash TEXT NOT NULL,
                 status TEXT NOT NULL,
                 seq INTEGER,
                 outcome_json TEXT,
                 error TEXT,
                 boot_id TEXT NOT NULL DEFAULT '',
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL,
                 PRIMARY KEY (caller, client_op_id)
             );
             CREATE INDEX idx_op_dedupe_created_at ON op_dedupe(created_at ASC, caller ASC, client_op_id ASC);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO op_dedupe (caller, client_op_id, request_hash, status, seq, outcome_json, error, boot_id, created_at, updated_at)
             VALUES ('human:alice', 'legacy-pending', ?1, 'pending', NULL, NULL, NULL, 'boot-1', 1000, 1000),
                    ('human:alice', 'legacy-done', ?1, 'committed', 7, '{\"ok\":true}', NULL, 'boot-1', 1000, 1000)",
            [&h],
        )
        .unwrap();
    }

    // 1. `open_read_only` skips DDL and treats missing `lease_expires_at_ms` as NULL/expired.
    let ro = SqliteBackend::open_read_only(&db_path)
        .unwrap()
        .with_clock(Arc::new(|| 2_000));
    assert_eq!(
        ro.op_status("human:alice", "legacy-pending", "boot-1").unwrap().unwrap().status,
        OpStatusKind::Unknown
    );
    assert_eq!(
        ro.op_status("human:alice", "legacy-pending", "boot-2").unwrap().unwrap().status,
        OpStatusKind::Unknown
    );
    assert_eq!(
        ro.op_status("human:alice", "legacy-done", "boot-2").unwrap().unwrap().status,
        OpStatusKind::Committed
    );
    drop(ro);
    {
        let conn = Connection::open(&db_path).unwrap();
        let has_col: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('op_dedupe') WHERE name = 'lease_expires_at_ms'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(has_col, 0, "open_read_only must not alter unmigrated op_dedupe");
    }

    // 2. Read-write open migrates idempotently; legacy NULL and 0 rows resolve to Unknown,
    //    and explicit-column LKG inserts without `lease_expires_at_ms` still succeed.
    let clock = Arc::new(AtomicI64::new(5_000));
    let c1 = Arc::clone(&clock);
    let rw = SqliteBackend::open(&db_path)
        .unwrap()
        .with_clock(Arc::new(move || c1.load(Ordering::SeqCst)));
    assert_eq!(
        rw.op_status("human:alice", "legacy-pending", "boot-1").unwrap().unwrap().status,
        OpStatusKind::Unknown
    );
    assert_eq!(
        rw.op_status("human:alice", "legacy-done", "boot-2").unwrap().unwrap().status,
        OpStatusKind::Committed
    );
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "INSERT INTO op_dedupe (caller, client_op_id, request_hash, status, seq, outcome_json, error, boot_id, created_at, updated_at, lease_expires_at_ms)
             VALUES ('human:alice', 'legacy-zero', ?1, 'pending', NULL, NULL, NULL, 'boot-1', 5000, 5000, 0)",
            [&h],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO op_dedupe (caller, client_op_id, request_hash, status, seq, outcome_json, error, boot_id, created_at, updated_at)
             VALUES ('human:alice', 'lkg-null', ?1, 'pending', NULL, NULL, NULL, 'boot-1', 5000, 5000)",
            [&h],
        )
        .unwrap();
    }
    for id in ["legacy-pending", "legacy-zero", "lkg-null"] {
        assert_eq!(
            rw.op_status("human:alice", id, "boot-1").unwrap().unwrap().status,
            OpStatusKind::Unknown,
            "{id} must resolve to Unknown"
        );
        assert!(matches!(
            rw.renew_op("human:alice", id, "boot-1"),
            Err(CommitError::IdempotencyConflict(_))
        ));
    }
    assert_eq!(
        rw.reserve_op("human:alice", "fresh-op", "boot-1", &h).unwrap(),
        OpReserveResult::Reserved
    );
    drop(rw);

    // Second open verifies idempotent migration and preserves fresh unexpired lease.
    let c2 = Arc::clone(&clock);
    let rw2 = SqliteBackend::open(&db_path)
        .unwrap()
        .with_clock(Arc::new(move || c2.load(Ordering::SeqCst)));
    assert_eq!(
        rw2.op_status("human:alice", "fresh-op", "boot-2").unwrap().unwrap().status,
        OpStatusKind::Pending
    );
    clock.fetch_add(OP_DEDUPE_LEASE_TTL_MS, Ordering::SeqCst);
    assert_eq!(
        rw2.op_status("human:alice", "fresh-op", "boot-2").unwrap().unwrap().status,
        OpStatusKind::Unknown
    );
}

fn read_table_spec_meta(db_path: &Path, table: &str) -> Option<String> {
    use rusqlite::OptionalExtension;
    let conn = Connection::open(db_path).unwrap();
    conn.query_row(
        "SELECT value FROM store_meta WHERE key = ?1",
        [impromptu_store::table_spec_meta_key(table)],
        |r| r.get(0),
    )
    .optional()
    .unwrap()
}

fn sqlite_schema_version(be: &impromptu_store::SqliteBackend) -> u64 {
    use impromptu_store::{StoreBackend, StoreRead, StoreReadResult};
    match be.read(StoreRead::SyncMeta).unwrap() {
        StoreReadResult::SyncMeta(m) => m.schema_version,
        other => panic!("expected SyncMeta, got {other:?}"),
    }
}

fn sqlite_table_get_row(
    be: &impromptu_store::SqliteBackend,
    table: &str,
    pk: &str,
) -> impromptu_store::RowData {
    use impromptu_store::{SqlVal, StoreBackend, StoreRead, StoreReadResult};
    match be
        .read(StoreRead::TableGet { table: table.into(), pk: SqlVal::Text(pk.into()) })
        .unwrap()
    {
        StoreReadResult::TableRow(Some(row)) => row,
        other => panic!("expected row {table}/{pk}, got {other:?}"),
    }
}

fn sqlite_table_query_rows(
    be: &impromptu_store::SqliteBackend,
    table: &str,
) -> Vec<impromptu_store::RowData> {
    use impromptu_store::{StoreBackend, StoreRead, StoreReadResult, TableQuery};
    match be
        .read(StoreRead::TableQuery { table: table.into(), query: TableQuery::new() })
        .unwrap()
    {
        StoreReadResult::TableRows(rows) => rows,
        other => panic!("expected rows for {table}, got {other:?}"),
    }
}

fn sqlite_export_table(
    be: &impromptu_store::SqliteBackend,
    table: &str,
) -> impromptu_store::ExportTableInfo {
    use impromptu_store::{StoreBackend, StoreExportRequest, StoreExportResult};
    let StoreExportResult::Manifest(m) =
        be.export(StoreExportRequest::Manifest { include_blobs: false }).unwrap()
    else {
        panic!("expected export manifest");
    };
    m.tables
        .into_iter()
        .find(|t| t.spec.name == table)
        .unwrap_or_else(|| panic!("missing {table} in export manifest"))
}

#[test]
fn sqlite_ensure_table_spec_subset_preserves_schema_and_reopen() {
    use impromptu_store::{
        ColSpec, ColType, CommitError, IndexSpec, SqlVal, SqliteBackend, StoreBackend, TableSpec,
    };
    use std::collections::BTreeMap;

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("additive_subset.db");
    let members_spec = TableSpec::new(
        "store_members",
        "principal",
        vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::nullable("external_iss", ColType::Text),
            ColSpec::nullable("external_sub", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
            ColSpec::nullable("invited_by", ColType::Text),
            ColSpec::new("joined_at_ms", ColType::Int),
            ColSpec::new("updated_at_ms", ColType::Int),
        ],
    )
    .with_indexes(vec![IndexSpec::new(
        "idx_store_members_role_status",
        vec!["role".into(), "status".into()],
    )])
    .with_versioned(true);
    let acls_spec = TableSpec::new(
        "channel_acls",
        "channel",
        vec![
            ColSpec::new("channel", ColType::Text),
            ColSpec::new("read_roles", ColType::Json),
            ColSpec::new("write_roles", ColType::Json),
            ColSpec::new("allow_principals", ColType::Json),
            ColSpec::new("deny_principals", ColType::Json),
            ColSpec::new("owner_only_write", ColType::Bool),
            ColSpec::new("updated_by", ColType::Text),
        ],
    )
    .with_versioned(true);

    let be = SqliteBackend::open(&db_path).unwrap();
    be.ensure_table_spec(&members_spec).unwrap();
    be.ensure_table_spec(&acls_spec).unwrap();
    be.commit(
        &[],
        &[
            CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text("human:alice".into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text("human:alice".into())),
                    ("external_iss".into(), SqlVal::Text("https://idp.example".into())),
                    ("external_sub".into(), SqlVal::Text("sub-alice".into())),
                    ("role".into(), SqlVal::Text("owner".into())),
                    ("status".into(), SqlVal::Text("active".into())),
                    ("invited_by".into(), SqlVal::Null),
                    ("joined_at_ms".into(), SqlVal::Int(100)),
                    ("updated_at_ms".into(), SqlVal::Int(100)),
                ]),
                actor: "store".into(),
                silent: false,
            },
            CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text("human:eve".into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text("human:eve".into())),
                    ("role".into(), SqlVal::Text("owner".into())),
                    ("status".into(), SqlVal::Text("suspended".into())),
                    ("joined_at_ms".into(), SqlVal::Int(200)),
                    ("updated_at_ms".into(), SqlVal::Int(250)),
                ]),
                actor: "store".into(),
                silent: false,
            },
            CommitOp::TablePut {
                table: "channel_acls".into(),
                pk: SqlVal::Text("secret-ops".into()),
                values: BTreeMap::from([
                    ("channel".into(), SqlVal::Text("secret-ops".into())),
                    ("read_roles".into(), SqlVal::Json(json!(["admin"]))),
                    ("write_roles".into(), SqlVal::Json(json!(["owner"]))),
                    ("allow_principals".into(), SqlVal::Json(json!([]))),
                    ("deny_principals".into(), SqlVal::Json(json!(["human:eve"]))),
                    ("owner_only_write".into(), SqlVal::Bool(true)),
                    ("updated_by".into(), SqlVal::Text("human:alice".into())),
                ]),
                actor: "store".into(),
                silent: false,
            },
        ],
    )
    .unwrap();

    let sv_before = sqlite_schema_version(&be);
    let members_meta_before = read_table_spec_meta(&db_path, "store_members").unwrap();
    let acls_meta_before = read_table_spec_meta(&db_path, "channel_acls").unwrap();
    let eve_before = sqlite_table_get_row(&be, "store_members", "human:eve");
    let members_rows_before = sqlite_table_query_rows(&be, "store_members");
    let acl_before = sqlite_table_get_row(&be, "channel_acls", "secret-ops");

    // Subset re-ensures (reversed column order, omitted indexes, flipped nullability) must keep
    // all prior columns, types, nullability, indexes, column order, and schema_version.
    let members_subset = TableSpec::new(
        "store_members",
        "principal",
        vec![ColSpec::new("role", ColType::Text), ColSpec::new("principal", ColType::Text)],
    )
    .with_versioned(true);
    let members_null_flip = TableSpec::new(
        "store_members",
        "principal",
        vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::nullable("status", ColType::Text),
            ColSpec::new("invited_by", ColType::Text),
        ],
    )
    .with_versioned(true);
    let acls_subset = TableSpec::new(
        "channel_acls",
        "channel",
        vec![ColSpec::new("channel", ColType::Text), ColSpec::new("updated_by", ColType::Text)],
    )
    .with_versioned(true);
    be.ensure_table_spec(&members_subset).unwrap();
    be.ensure_table_spec(&members_null_flip).unwrap();
    be.ensure_table_spec(&acls_subset).unwrap();

    assert_eq!(sqlite_schema_version(&be), sv_before);
    assert_eq!(read_table_spec_meta(&db_path, "store_members").as_deref(), Some(members_meta_before.as_str()));
    assert_eq!(read_table_spec_meta(&db_path, "channel_acls").as_deref(), Some(acls_meta_before.as_str()));
    assert_eq!(sqlite_table_get_row(&be, "store_members", "human:eve"), eve_before);
    assert_eq!(sqlite_table_query_rows(&be, "store_members"), members_rows_before);
    assert_eq!(sqlite_table_get_row(&be, "channel_acls", "secret-ops"), acl_before);
    assert_eq!(sqlite_table_query_rows(&be, "channel_acls"), vec![acl_before.clone()]);
    assert_eq!(eve_before.version, Some(1));
    assert!(eve_before.updated_at.is_some());

    let exp_m = sqlite_export_table(&be, "store_members");
    assert_eq!(exp_m.spec, members_spec);
    assert!(!exp_m.affinity_inferred);
    let exp_a = sqlite_export_table(&be, "channel_acls");
    assert_eq!(exp_a.spec, acls_spec);
    assert!(!exp_a.affinity_inferred);

    // Full TablePut and subset TablePut omitting nullable columns succeed; omitting or nulling
    // NOT NULL `status` fails validation cleanly.
    be.commit(
        &[],
        &[
            CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text("human:bob".into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text("human:bob".into())),
                    ("external_iss".into(), SqlVal::Text("https://idp.example".into())),
                    ("external_sub".into(), SqlVal::Text("sub-bob".into())),
                    ("role".into(), SqlVal::Text("member".into())),
                    ("status".into(), SqlVal::Text("active".into())),
                    ("invited_by".into(), SqlVal::Text("human:alice".into())),
                    ("joined_at_ms".into(), SqlVal::Int(300)),
                    ("updated_at_ms".into(), SqlVal::Int(300)),
                ]),
                actor: "store".into(),
                silent: false,
            },
            CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text("human:carol".into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text("human:carol".into())),
                    ("role".into(), SqlVal::Text("guest".into())),
                    ("status".into(), SqlVal::Text("active".into())),
                    ("joined_at_ms".into(), SqlVal::Int(400)),
                    ("updated_at_ms".into(), SqlVal::Int(400)),
                ]),
                actor: "store".into(),
                silent: false,
            },
        ],
    )
    .unwrap();
    let carol = sqlite_table_get_row(&be, "store_members", "human:carol");
    assert_eq!(carol.columns.get("external_iss"), Some(&SqlVal::Null));
    assert_eq!(carol.columns.get("external_sub"), Some(&SqlVal::Null));
    assert_eq!(carol.columns.get("invited_by"), Some(&SqlVal::Null));
    let missing_status = be
        .commit(
            &[],
            &[CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text("human:dave".into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text("human:dave".into())),
                    ("role".into(), SqlVal::Text("member".into())),
                    ("joined_at_ms".into(), SqlVal::Int(500)),
                    ("updated_at_ms".into(), SqlVal::Int(500)),
                ]),
                actor: "store".into(),
                silent: false,
            }],
        )
        .unwrap_err();
    assert!(
        matches!(&missing_status, CommitError::Validation(msg) if msg.contains("missing NOT NULL column 'store_members.status'")),
        "unexpected error: {missing_status:?}"
    );
    let null_status = be
        .commit(
            &[],
            &[CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text("human:dave".into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text("human:dave".into())),
                    ("role".into(), SqlVal::Text("member".into())),
                    ("status".into(), SqlVal::Null),
                    ("joined_at_ms".into(), SqlVal::Int(500)),
                    ("updated_at_ms".into(), SqlVal::Int(500)),
                ]),
                actor: "store".into(),
                silent: false,
            }],
        )
        .unwrap_err();
    assert!(matches!(null_status, CommitError::Validation(_)), "{null_status:?}");
    let all_members = sqlite_table_query_rows(&be, "store_members");
    drop(be);

    // Reopened handle with a cold read first: all columns remain readable, export keeps exact
    // persisted specs, and the fast-path cannot let an introspected Text/Int spec bypass drift.
    let reopened_cold = SqliteBackend::open(&db_path).unwrap();
    assert_eq!(sqlite_table_get_row(&reopened_cold, "store_members", "human:eve"), eve_before);
    assert_eq!(sqlite_table_query_rows(&reopened_cold, "store_members"), all_members);
    let cold_acl = sqlite_table_get_row(&reopened_cold, "channel_acls", "secret-ops");
    assert_eq!(cold_acl.columns.len(), acls_spec.columns.len());
    assert_eq!(cold_acl.get_json("read_roles").unwrap(), json!(["admin"]));
    assert!(cold_acl.get_bool_lenient("owner_only_write").unwrap());
    let cold_exp_a = sqlite_export_table(&reopened_cold, "channel_acls");
    assert_eq!(cold_exp_a.spec, acls_spec);
    assert!(!cold_exp_a.affinity_inferred);

    let mut introspected_acl = acls_spec.clone();
    for col in &mut introspected_acl.columns {
        col.ty = match col.ty {
            ColType::Json => ColType::Text,
            ColType::Bool => ColType::Int,
            other => other,
        };
    }
    let bypass_err = reopened_cold.ensure_table_spec(&introspected_acl).unwrap_err();
    assert!(bypass_err.contains("schema drift"), "{bypass_err}");
    reopened_cold.ensure_table_spec(&members_subset).unwrap();
    reopened_cold.ensure_table_spec(&acls_subset).unwrap();
    assert_eq!(sqlite_table_get_row(&reopened_cold, "channel_acls", "secret-ops"), acl_before);
    assert_eq!(sqlite_table_query_rows(&reopened_cold, "channel_acls"), vec![acl_before.clone()]);
    assert_eq!(sqlite_table_query_rows(&reopened_cold, "store_members"), all_members);
    drop(reopened_cold);

    // Reopened handle calling subset ensure_table_spec directly also gets full persisted specs.
    let reopened_direct = SqliteBackend::open(&db_path).unwrap();
    reopened_direct.ensure_table_spec(&members_subset).unwrap();
    reopened_direct.ensure_table_spec(&acls_subset).unwrap();
    assert_eq!(sqlite_table_get_row(&reopened_direct, "store_members", "human:eve"), eve_before);
    assert_eq!(sqlite_table_query_rows(&reopened_direct, "store_members"), all_members);
    assert_eq!(sqlite_table_get_row(&reopened_direct, "channel_acls", "secret-ops"), acl_before);
    assert_eq!(sqlite_table_query_rows(&reopened_direct, "channel_acls"), vec![acl_before]);
}

#[test]
fn sqlite_ensure_table_spec_rejects_drift_and_corrupt_meta_and_upgrades_versioned() {
    use impromptu_store::{
        table_spec_meta_key, ColSpec, ColType, CompactOptions, IndexSpec, SqlVal, SqliteBackend,
        StoreBackend, TableSpec,
    };
    use std::collections::BTreeMap;

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("drift.db");
    let spec = TableSpec::new(
        "typed_acl",
        "id",
        vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("label", ColType::Text),
            ColSpec::new("rules", ColType::Json),
            ColSpec::new("enabled", ColType::Bool),
            ColSpec::new("count", ColType::Int),
            ColSpec::nullable("note", ColType::Text),
        ],
    )
    .with_indexes(vec![IndexSpec::new("idx_typed_acl_label", vec!["label".into()])])
    .with_versioned(true);

    let be = SqliteBackend::open(&db_path).unwrap();
    be.ensure_table_spec(&spec).unwrap();
    be.commit(
        &[],
        &[CommitOp::TablePut {
            table: "typed_acl".into(),
            pk: SqlVal::Text("a1".into()),
            values: BTreeMap::from([
                ("id".into(), SqlVal::Text("a1".into())),
                ("label".into(), SqlVal::Text("ops".into())),
                ("rules".into(), SqlVal::Json(json!({"allow": ["owner"]}))),
                ("enabled".into(), SqlVal::Bool(true)),
                ("count".into(), SqlVal::Int(7)),
                ("note".into(), SqlVal::Null),
            ]),
            actor: "store".into(),
            silent: false,
        }],
    )
    .unwrap();

    let sv_before = sqlite_schema_version(&be);
    let meta_before = read_table_spec_meta(&db_path, "typed_acl").unwrap();
    let row_before = sqlite_table_get_row(&be, "typed_acl", "a1");
    let id = || ColSpec::new("id", ColType::Text);
    let bad_specs = [
        (
            "pk mismatch",
            TableSpec::new("typed_acl", "label", vec![id(), ColSpec::new("label", ColType::Text)])
                .with_versioned(true),
        ),
        (
            "versioned downgrade",
            TableSpec::new("typed_acl", "id", vec![id(), ColSpec::new("label", ColType::Text)])
                .with_versioned(false),
        ),
        (
            "Json->Text with ghost col",
            TableSpec::new(
                "typed_acl",
                "id",
                vec![
                    id(),
                    ColSpec::nullable("ghost", ColType::Text),
                    ColSpec::new("rules", ColType::Text),
                ],
            )
            .with_versioned(true),
        ),
        (
            "Text->Json",
            TableSpec::new("typed_acl", "id", vec![id(), ColSpec::new("label", ColType::Json)])
                .with_versioned(true),
        ),
        (
            "Bool->Int",
            TableSpec::new("typed_acl", "id", vec![id(), ColSpec::new("enabled", ColType::Int)])
                .with_versioned(true),
        ),
        (
            "Int->Bool",
            TableSpec::new("typed_acl", "id", vec![id(), ColSpec::new("count", ColType::Bool)])
                .with_versioned(true),
        ),
    ];
    for (case, bad) in bad_specs {
        let err = be.ensure_table_spec(&bad).expect_err(case);
        assert!(err.contains("schema drift"), "{case}: {err}");
        assert_eq!(sqlite_schema_version(&be), sv_before, "{case}");
        assert_eq!(
            read_table_spec_meta(&db_path, "typed_acl").as_deref(),
            Some(meta_before.as_str()),
            "{case}"
        );
        assert_eq!(sqlite_table_get_row(&be, "typed_acl", "a1"), row_before, "{case}");
    }
    let has_ghost: i64 = Connection::open(&db_path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('typed_acl') WHERE name = 'ghost'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(has_ghost, 0, "rejected ensure_table_spec must not add columns");

    // Corrupt persisted store_meta fails closed without overwriting self.tables, store_meta, or
    // schema_version (both invalid JSON and malformed/mismatched TableSpec payloads).
    let subset = TableSpec::new("typed_acl", "id", vec![id(), ColSpec::new("label", ColType::Text)])
        .with_versioned(true);
    let mut wrong_name = spec.clone();
    wrong_name.name = "other_tbl".into();
    let mut empty_cols = spec.clone();
    empty_cols.columns.clear();
    for bad_raw in [
        "{not-json".to_string(),
        serde_json::to_string(&wrong_name).unwrap(),
        serde_json::to_string(&empty_cols).unwrap(),
    ] {
        Connection::open(&db_path)
            .unwrap()
            .execute(
                "UPDATE store_meta SET value = ?2 WHERE key = ?1",
                [table_spec_meta_key("typed_acl"), bad_raw.clone()],
            )
            .unwrap();
        let err = be.ensure_table_spec(&subset).unwrap_err();
        assert!(err.contains("corrupt persisted table spec for 'typed_acl'"), "{err}");
        assert_eq!(read_table_spec_meta(&db_path, "typed_acl").as_deref(), Some(bad_raw.as_str()));
        assert_eq!(sqlite_schema_version(&be), sv_before);
        assert_eq!(sqlite_table_get_row(&be, "typed_acl", "a1"), row_before);

        let reopened = SqliteBackend::open(&db_path).unwrap();
        let r_err = reopened.ensure_table_spec(&spec).unwrap_err();
        assert!(r_err.contains("corrupt persisted table spec for 'typed_acl'"), "{r_err}");
        assert_eq!(read_table_spec_meta(&db_path, "typed_acl").as_deref(), Some(bad_raw.as_str()));
        assert_eq!(sqlite_schema_version(&reopened), sv_before);
    }

    // Corrupt store_meta on an absent physical table also fails closed without creating it.
    Connection::open(&db_path)
        .unwrap()
        .execute(
            "INSERT INTO store_meta (key, value) VALUES (?1, '{broken')",
            [table_spec_meta_key("absent_corrupt")],
        )
        .unwrap();
    let absent_err = be
        .ensure_table_spec(&TableSpec::new("absent_corrupt", "id", vec![id()]))
        .unwrap_err();
    assert!(absent_err.contains("corrupt persisted table spec for 'absent_corrupt'"), "{absent_err}");
    assert_eq!(sqlite_schema_version(&be), sv_before);
    let absent_exists: i64 = Connection::open(&db_path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'absent_corrupt'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(absent_exists, 0);

    // Upgrading versioned: false -> true preserves prior columns, types, and indexes.
    let notes_v1 = TableSpec::new(
        "notes",
        "id",
        vec![id(), ColSpec::new("body", ColType::Text), ColSpec::new("tags", ColType::Json)],
    )
    .with_indexes(vec![IndexSpec::new("idx_notes_body", vec!["body".into()])]);
    be.ensure_table_spec(&notes_v1).unwrap();
    be.commit(
        &[],
        &[CommitOp::TablePut {
            table: "notes".into(),
            pk: SqlVal::Text("n1".into()),
            values: BTreeMap::from([
                ("id".into(), SqlVal::Text("n1".into())),
                ("body".into(), SqlVal::Text("hello".into())),
                ("tags".into(), SqlVal::Json(json!(["k"]))),
            ]),
            actor: "store".into(),
            silent: false,
        }],
    )
    .unwrap();
    let sv_notes = sqlite_schema_version(&be);
    let notes_v2 = TableSpec::new("notes", "id", vec![id(), ColSpec::new("rank", ColType::Int)])
        .with_indexes(vec![IndexSpec::new("idx_notes_rank", vec!["rank".into()])])
        .with_versioned(true);
    be.ensure_table_spec(&notes_v2).unwrap();
    assert!(sqlite_schema_version(&be) > sv_notes);
    let n1 = sqlite_table_get_row(&be, "notes", "n1");
    assert_eq!(n1.columns.get("body"), Some(&SqlVal::Text("hello".into())));
    assert_eq!(n1.columns.get("tags"), Some(&SqlVal::Json(json!(["k"]))));
    assert_eq!(n1.columns.get("rank"), Some(&SqlVal::Int(0)));
    assert_eq!((n1.version, n1.updated_at), (Some(1), Some(0)));
    let expected_notes = TableSpec::new(
        "notes",
        "id",
        vec![
            id(),
            ColSpec::new("body", ColType::Text),
            ColSpec::new("tags", ColType::Json),
            ColSpec::new("rank", ColType::Int),
        ],
    )
    .with_indexes(vec![
        IndexSpec::new("idx_notes_body", vec!["body".into()]),
        IndexSpec::new("idx_notes_rank", vec!["rank".into()]),
    ])
    .with_versioned(true);
    let persisted_notes: TableSpec =
        serde_json::from_str(&read_table_spec_meta(&db_path, "notes").unwrap()).unwrap();
    assert_eq!(persisted_notes, expected_notes);
    assert!(be.ensure_table_spec(&notes_v1).unwrap_err().contains("schema drift"));

    // Upgrading an unversioned table that already owns a user `updated_at` column fails closed.
    let with_upd =
        TableSpec::new("custom_upd", "id", vec![id(), ColSpec::new("updated_at", ColType::Int)]);
    be.ensure_table_spec(&with_upd).unwrap();
    let sv_upd = sqlite_schema_version(&be);
    let upd_meta = read_table_spec_meta(&db_path, "custom_upd").unwrap();
    let upd_err = be
        .ensure_table_spec(&TableSpec::new("custom_upd", "id", vec![id()]).with_versioned(true))
        .unwrap_err();
    assert!(upd_err.contains("updated_at"), "{upd_err}");
    assert_eq!(sqlite_schema_version(&be), sv_upd);
    assert_eq!(read_table_spec_meta(&db_path, "custom_upd").as_deref(), Some(upd_meta.as_str()));

    // compact(drop_empty_tables) clears persisted table_spec metadata so recreation stays clean.
    let drop_v1 = TableSpec::new("ephem", "id", vec![id(), ColSpec::new("old", ColType::Json)])
        .with_versioned(true);
    be.ensure_table_spec(&drop_v1).unwrap();
    let rep = be
        .compact(&CompactOptions { drop_empty_tables: vec!["ephem".into()], ..Default::default() })
        .unwrap();
    assert_eq!(rep.tables_dropped, vec!["ephem".to_string()]);
    assert_eq!(read_table_spec_meta(&db_path, "ephem"), None);
    let drop_v2 = TableSpec::new("ephem", "id", vec![id(), ColSpec::new("old", ColType::Text)]);
    be.ensure_table_spec(&drop_v2).unwrap();
    let persisted_ephem: TableSpec =
        serde_json::from_str(&read_table_spec_meta(&db_path, "ephem").unwrap()).unwrap();
    assert_eq!(persisted_ephem, drop_v2);
}

#[test]
fn sqlite_ensure_table_spec_legacy_and_import_refinement() {
    use impromptu_store::{
        import_export_ndjson_to_sqlite, write_store_export_ndjson, ColSpec, ColType, SqlVal,
        SqliteBackend, StoreBackend, TableSpec,
    };

    let dir = tempfile::tempdir().unwrap();
    let raw_path = dir.path().join("legacy_raw.db");
    let imported_path = dir.path().join("legacy_imported.db");
    drop(SqliteBackend::open(&raw_path).unwrap());
    Connection::open(&raw_path)
        .unwrap()
        .execute_batch(
            "CREATE TABLE legacy_items (
                id TEXT PRIMARY KEY,
                enabled INTEGER NOT NULL,
                doc TEXT NOT NULL,
                extra_flag INTEGER NOT NULL,
                extra_note TEXT,
                version INTEGER NOT NULL DEFAULT 1,
                updated_at INTEGER NOT NULL DEFAULT 0
            );
            INSERT INTO legacy_items VALUES ('l1', 1, '{\"a\":1}', 0, 'hi', 4, 999);
            CREATE TABLE legacy_unv (
                id TEXT PRIMARY KEY,
                body TEXT NOT NULL,
                flag INTEGER NOT NULL
            );
            INSERT INTO legacy_unv VALUES ('u1', 'plain', 1);",
        )
        .unwrap();

    // Export legacy tables (affinity_inferred = true) and import into a fresh SQLite DB.
    let mut ndjson = Vec::new();
    {
        let ro = SqliteBackend::open_read_only(&raw_path).unwrap();
        let manifest = write_store_export_ndjson(&ro, 16, false, &mut ndjson).unwrap();
        let info = manifest.tables.iter().find(|t| t.spec.name == "legacy_items").unwrap();
        assert!(info.affinity_inferred);
    }
    let mut cursor = std::io::Cursor::new(&ndjson);
    let report = import_export_ndjson_to_sqlite(&mut cursor, &imported_path, false).unwrap();
    assert!(report.parity_ok, "{report:?}");

    let id = || ColSpec::new("id", ColType::Text);
    for (label, db_path) in [("raw", &raw_path), ("imported", &imported_path)] {
        assert_eq!(read_table_spec_meta(db_path, "legacy_items"), None, "{label}");
        let be = SqliteBackend::open(db_path).unwrap();
        let sv0 = sqlite_schema_version(&be);

        for (case, bad) in [
            (
                "pk mismatch",
                TableSpec::new("legacy_items", "doc", vec![id(), ColSpec::new("doc", ColType::Text)])
                    .with_versioned(true),
            ),
            (
                "versioned downgrade",
                TableSpec::new("legacy_items", "id", vec![id(), ColSpec::new("enabled", ColType::Bool)])
                    .with_versioned(false),
            ),
            (
                "int->text affinity",
                TableSpec::new("legacy_items", "id", vec![id(), ColSpec::new("enabled", ColType::Text)])
                    .with_versioned(true),
            ),
            (
                "text->int affinity",
                TableSpec::new("legacy_items", "id", vec![id(), ColSpec::new("doc", ColType::Int)])
                    .with_versioned(true),
            ),
        ] {
            let err = be.ensure_table_spec(&bad).unwrap_err();
            assert!(err.contains("schema drift"), "{label}/{case}: {err}");
            assert_eq!(read_table_spec_meta(db_path, "legacy_items"), None, "{label}/{case}");
            assert_eq!(sqlite_schema_version(&be), sv0, "{label}/{case}");
        }

        // Step 1: refine only `enabled` (Int -> Bool); retain unrequested physical columns in
        // memory while persisting only explicitly declared columns in store_meta.
        be.ensure_table_spec(
            &TableSpec::new("legacy_items", "id", vec![id(), ColSpec::new("enabled", ColType::Bool)])
                .with_versioned(true),
        )
        .unwrap();
        let row1 = sqlite_table_get_row(&be, "legacy_items", "l1");
        assert_eq!(row1.columns.len(), 5, "{label}");
        assert_eq!(row1.columns.get("enabled"), Some(&SqlVal::Bool(true)), "{label}");
        assert_eq!(row1.columns.get("doc"), Some(&SqlVal::Text("{\"a\":1}".into())), "{label}");
        assert_eq!(row1.columns.get("extra_flag"), Some(&SqlVal::Int(0)), "{label}");
        assert_eq!(row1.columns.get("extra_note"), Some(&SqlVal::Text("hi".into())), "{label}");
        assert_eq!((row1.version, row1.updated_at), (Some(4), Some(999)), "{label}");
        assert_eq!(sqlite_table_query_rows(&be, "legacy_items"), vec![row1], "{label}");
        let meta1: TableSpec =
            serde_json::from_str(&read_table_spec_meta(db_path, "legacy_items").unwrap()).unwrap();
        let cols1: Vec<&str> = meta1.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(cols1, vec!["id", "enabled"], "{label}");
        assert!(sqlite_export_table(&be, "legacy_items").affinity_inferred, "{label}");

        // Already-declared `enabled: Bool` cannot flip back to Int.
        assert!(be
            .ensure_table_spec(
                &TableSpec::new(
                    "legacy_items",
                    "id",
                    vec![id(), ColSpec::new("enabled", ColType::Int)],
                )
                .with_versioned(true),
            )
            .unwrap_err()
            .contains("schema drift"));

        // Step 2: refine previously unrequested `doc` (Text -> Json) and `extra_flag` (Int -> Bool).
        be.ensure_table_spec(
            &TableSpec::new(
                "legacy_items",
                "id",
                vec![
                    id(),
                    ColSpec::new("doc", ColType::Json),
                    ColSpec::new("extra_flag", ColType::Bool),
                ],
            )
            .with_versioned(true),
        )
        .unwrap();
        let row2 = sqlite_table_get_row(&be, "legacy_items", "l1");
        assert_eq!(row2.columns.get("enabled"), Some(&SqlVal::Bool(true)), "{label}");
        assert_eq!(row2.columns.get("doc"), Some(&SqlVal::Json(json!({"a": 1}))), "{label}");
        assert_eq!(row2.columns.get("extra_flag"), Some(&SqlVal::Bool(false)), "{label}");
        assert_eq!(row2.columns.get("extra_note"), Some(&SqlVal::Text("hi".into())), "{label}");
        let meta2: TableSpec =
            serde_json::from_str(&read_table_spec_meta(db_path, "legacy_items").unwrap()).unwrap();
        let cols2: Vec<&str> = meta2.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(cols2, vec!["id", "enabled", "doc", "extra_flag"], "{label}");

        // Step 3: explicitly declaring the exact 5-column spec (matching the inferred
        // `extra_note: Text?` in memory) must bypass the fast-path and persist `extra_note`.
        let full = TableSpec::new(
            "legacy_items",
            "id",
            vec![
                id(),
                ColSpec::new("enabled", ColType::Bool),
                ColSpec::new("doc", ColType::Json),
                ColSpec::new("extra_flag", ColType::Bool),
                ColSpec::nullable("extra_note", ColType::Text),
            ],
        )
        .with_versioned(true);
        be.ensure_table_spec(&full).unwrap();
        let meta3: TableSpec =
            serde_json::from_str(&read_table_spec_meta(db_path, "legacy_items").unwrap()).unwrap();
        assert_eq!(meta3, full, "{label}");
        let exp3 = sqlite_export_table(&be, "legacy_items");
        assert_eq!(exp3.spec, full, "{label}");
        assert!(!exp3.affinity_inferred, "{label}");
        assert!(be
            .ensure_table_spec(
                &TableSpec::new(
                    "legacy_items",
                    "id",
                    vec![id(), ColSpec::nullable("extra_note", ColType::Json)],
                )
                .with_versioned(true),
            )
            .unwrap_err()
            .contains("schema drift"));

        // Legacy unversioned -> versioned upgrade retains unrequested `body` in memory only.
        be.ensure_table_spec(
            &TableSpec::new("legacy_unv", "id", vec![id(), ColSpec::new("flag", ColType::Bool)])
                .with_versioned(true),
        )
        .unwrap();
        let u1 = sqlite_table_get_row(&be, "legacy_unv", "u1");
        assert_eq!(u1.columns.get("body"), Some(&SqlVal::Text("plain".into())), "{label}");
        assert_eq!(u1.columns.get("flag"), Some(&SqlVal::Bool(true)), "{label}");
        assert_eq!((u1.version, u1.updated_at), (Some(1), Some(0)), "{label}");
        let unv_meta: TableSpec =
            serde_json::from_str(&read_table_spec_meta(db_path, "legacy_unv").unwrap()).unwrap();
        let unv_cols: Vec<&str> = unv_meta.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(unv_cols, vec!["id", "flag"], "{label}");
        assert!(unv_meta.versioned, "{label}");
    }

    // Composite-PK and PK-less legacy tables are rejected by PRAGMA table_info PK validation.
    Connection::open(&raw_path)
        .unwrap()
        .execute_batch(
            "CREATE TABLE legacy_comp (a TEXT NOT NULL, b TEXT NOT NULL, PRIMARY KEY (a, b));
             CREATE TABLE legacy_nopk (a TEXT NOT NULL);",
        )
        .unwrap();
    let be = SqliteBackend::open(&raw_path).unwrap();
    for tbl in ["legacy_comp", "legacy_nopk"] {
        let err = be
            .ensure_table_spec(&TableSpec::new(tbl, "a", vec![ColSpec::new("a", ColType::Text)]))
            .unwrap_err();
        assert!(err.contains("schema drift") && err.contains("primary key"), "{tbl}: {err}");
        assert_eq!(read_table_spec_meta(&raw_path, tbl), None, "{tbl}");
    }
}
