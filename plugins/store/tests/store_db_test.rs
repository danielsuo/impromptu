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

    let big = "x".repeat(2048);
    s.node_put(
        &cal("lead"),
        node_req(
            Some("task-big"),
            json!({"kind": "task", "title": "Prune", "tags": ["rust"], "prompt": big}),
            Some(0),
        ),
    )
    .unwrap();
    let evs = s.events_since(0, None).unwrap();
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].kind, "node.put");
    assert!(evs[0].payload.get("body").is_none());
    assert_eq!(
        evs[0].payload,
        json!({"id": "task-big", "tags": [], "owner": "agent:lead", "version": 1, "title": "Prune"})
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
