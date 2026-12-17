//! Behavioral tests for side-effect-free `*scratch*` Store commit/read simulation.
//!
//! Proves exact node/edge/table diffing, CAS precondition fidelity against live versions,
//! follow-up reads against uncommitted state, and zero writes or watcher notifications on the
//! underlying SQLite-backed [`Store`].

use impromptu_store::backend::{CommitOp, Handle, Precondition, StoreRead, StoreReadResult};
use impromptu_store::orm::{ColSpec, ColType, SqlVal, TableQuery, TableSpec};
use impromptu_store::{
    simulate_scratch_commit, ScratchCommitRequest, ScratchErrorKind,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::time::Duration;

fn memo_table() -> TableSpec {
    TableSpec {
        name: "scratch_memos".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec { name: "id".into(), ty: ColType::Text, nullable: false },
            ColSpec { name: "body".into(), ty: ColType::Text, nullable: false },
        ],
        indexes: Vec::new(),
        versioned: true,
    }
}

fn memo_put(id: &str, body: &str) -> CommitOp {
    CommitOp::TablePut {
        table: "scratch_memos".into(),
        pk: SqlVal::Text(id.into()),
        values: BTreeMap::from([
            ("id".into(), SqlVal::Text(id.into())),
            ("body".into(), SqlVal::Text(body.into())),
        ]),
        actor: "seed".into(),
        silent: false,
    }
}

#[tokio::test]
async fn scratch_commit_forks_live_sqlite_store_without_writes_or_watcher_events() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("store.db");
    let live = impromptu_store::open_sqlite_store(&db_path).expect("open sqlite store");
    let spec = memo_table();
    live.ensure_table_spec(&spec).expect("ensure table");

    let seeded = live
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("n-keep".into()),
                    tags: vec!["note".into()],
                    owner: "seed".into(),
                    body: json!({"title": "original"}),
                },
                CommitOp::PutNode {
                    id: Some("n-del".into()),
                    tags: vec!["note".into()],
                    owner: "seed".into(),
                    body: json!({"title": "remove-in-scratch"}),
                },
                CommitOp::PutEdge {
                    actor: "seed".into(),
                    src: "n-keep".into(),
                    dst: Handle::Node("n-del".into()),
                    kind: Some("links".into()),
                },
                memo_put("m1", "v1"),
                memo_put("m2", "delete-me"),
            ],
        )
        .expect("seed live store");
    let seq_before = seeded.head_seq;
    assert!(seq_before > 0);

    // Subscribe to the live store BEFORE simulation — zero events may fire.
    let mut sub = live.subscribe_all().expect("subscribe_all");

    let req = ScratchCommitRequest {
        preconditions: vec![Precondition::NodeVersion { id: "n-keep".into(), expected: 1 }],
        ops: vec![
            CommitOp::PutNode {
                id: Some("n-keep".into()),
                tags: vec!["note".into()],
                owner: "seed".into(),
                body: json!({"title": "mutated-in-scratch"}),
            },
            CommitOp::PutNode {
                id: Some("n-new".into()),
                tags: vec!["note".into()],
                owner: "seed".into(),
                body: json!({"title": "created-in-scratch"}),
            },
            CommitOp::DeleteNode { id: "n-del".into(), actor: "seed".into() },
            CommitOp::PutEdge {
                actor: "seed".into(),
                src: "n-keep".into(),
                dst: Handle::Node("n-new".into()),
                kind: Some("spawns".into()),
            },
            CommitOp::DeleteEdge {
                actor: "seed".into(),
                src: "n-keep".into(),
                dst: Handle::Node("n-del".into()),
                kind: Some("links".into()),
            },
            memo_put("m1", "v2-scratch"),
            memo_put("m3", "brand-new"),
            CommitOp::TableDelete {
                table: spec.name.clone(),
                pk: SqlVal::Text("m2".into()),
                actor: "seed".into(),
                silent: false,
            },
        ],
        reads: vec![
            StoreRead::Node { id: "n-new".into() },
            StoreRead::TableGet { table: spec.name.clone(), pk: SqlVal::Text("m1".into()) },
        ],
        tables: Vec::new(),
        max_rows: None,
    };

    let res = simulate_scratch_commit(Some(&live), std::slice::from_ref(&spec), &req)
        .expect("simulate_scratch_commit");

    assert!(res.ok, "scratch commit failed: {:?}", res.error);
    assert!(res.rolled_back, "scratch commit must always report rolled_back=true");
    assert!(res.fork.seeded_from_store);
    assert_eq!(res.fork.source_head_seq, seq_before);
    assert_eq!(res.fork.nodes_cloned, 2);
    assert_eq!(res.fork.edges_cloned, 1);
    assert_eq!(res.fork.table_rows_cloned, 2);

    assert_eq!(res.diff.nodes_created.len(), 1);
    assert_eq!(res.diff.nodes_created[0].id, "n-new");
    assert_eq!(res.diff.nodes_updated.len(), 1);
    assert_eq!(res.diff.nodes_updated[0].before.body["title"], json!("original"));
    assert_eq!(res.diff.nodes_updated[0].after.body["title"], json!("mutated-in-scratch"));
    assert_eq!(res.diff.nodes_updated[0].after.version, 2);
    assert_eq!(res.diff.nodes_deleted.len(), 1);
    assert_eq!(res.diff.nodes_deleted[0].id, "n-del");
    assert_eq!(res.diff.edges_added.len(), 1);
    assert_eq!(res.diff.edges_added[0].kind, "spawns");
    assert_eq!(res.diff.edges_removed.len(), 1);
    assert_eq!(res.diff.table_rows_upserted.len(), 2);
    assert_eq!(res.diff.table_rows_deleted.len(), 1);
    assert_eq!(res.diff.table_rows_deleted[0].pk, "m2");
    assert!(!res.events.is_empty());

    // Follow-up reads observe uncommitted state.
    assert_eq!(res.reads.len(), 2);
    match res.reads[0].result.as_ref().expect("node read ok") {
        StoreReadResult::Node(Some(n)) => {
            assert_eq!(n.body["title"], json!("created-in-scratch"));
        }
        other => panic!("unexpected read[0]: {other:?}"),
    }
    match res.reads[1].result.as_ref().expect("table read ok") {
        StoreReadResult::TableRow(Some(r)) => {
            assert_eq!(r.columns["body"], SqlVal::Text("v2-scratch".into()));
        }
        other => panic!("unexpected read[1]: {other:?}"),
    }

    // Live SQLite store is 100% untouched and zero watch notifications fired.
    assert_eq!(live.head_seq().expect("head_seq"), seq_before);
    assert!(matches!(live.read(StoreRead::Node { id: "n-new".into() }).unwrap(), StoreReadResult::Node(None)));
    match live.read(StoreRead::Node { id: "n-keep".into() }).unwrap() {
        StoreReadResult::Node(Some(keep)) => {
            assert_eq!(keep.body["title"], json!("original"));
            assert_eq!(keep.version, 1);
        }
        other => panic!("unexpected n-keep: {other:?}"),
    }
    assert!(matches!(live.read(StoreRead::Node { id: "n-del".into() }).unwrap(), StoreReadResult::Node(Some(_))));
    let live_rows = match live
        .read(StoreRead::TableQuery { table: spec.name.clone(), query: TableQuery::default() })
        .expect("read live rows")
    {
        StoreReadResult::TableRows(rs) => rs,
        other => panic!("unexpected: {other:?}"),
    };
    let live_pairs: Vec<(SqlVal, SqlVal)> = live_rows
        .iter()
        .map(|r| (r.columns["id"].clone(), r.columns["body"].clone()))
        .collect();
    assert_eq!(
        live_pairs,
        vec![
            (SqlVal::Text("m1".into()), SqlVal::Text("v1".into())),
            (SqlVal::Text("m2".into()), SqlVal::Text("delete-me".into())),
        ]
    );

    let leaked = tokio::time::timeout(Duration::from_millis(40), sub.recv()).await;
    assert!(leaked.is_err(), "live watcher must receive zero events from scratch simulation");

    // Stale CAS precondition against live version 1 fails cleanly with PreconditionFailed.
    let conflict = simulate_scratch_commit(
        Some(&live),
        &[],
        &ScratchCommitRequest {
            preconditions: vec![Precondition::NodeVersion { id: "n-keep".into(), expected: 99 }],
            ops: vec![CommitOp::DeleteNode { id: "n-keep".into(), actor: "seed".into() }],
            reads: Vec::new(),
            tables: Vec::new(),
            max_rows: None,
        },
    )
    .expect("simulate conflict");
    assert!(!conflict.ok);
    assert!(conflict.rolled_back);
    assert_eq!(conflict.error_kind, Some(ScratchErrorKind::PreconditionFailed));
    assert_eq!(live.head_seq().expect("head_seq"), seq_before);
}

#[test]
fn scratch_commit_clones_unregistered_sqlite_table_rows_and_enforces_table_version_cas() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reopened.db");
    let spec = memo_table();

    {
        let writer = impromptu_store::open_sqlite_store(&db_path).expect("open writer");
        writer.ensure_table_spec(&spec).expect("ensure table");
        writer
            .commit(&[], &[memo_put("m1", "persisted-v1"), memo_put("m2", "persisted-v2")])
            .expect("seed rows");
    }

    // Re-open a fresh SQLite Store handle WITHOUT calling ensure_table_spec(&spec).
    let reopened = impromptu_store::open_sqlite_store(&db_path).expect("reopen sqlite store");
    let seq_before = reopened.head_seq().expect("head_seq before");

    // Matching TableVersion(expected=1) succeeds and diffs m1 as updated (not created!).
    let ok_res = simulate_scratch_commit(
        Some(&reopened),
        std::slice::from_ref(&spec),
        &ScratchCommitRequest {
            preconditions: vec![Precondition::TableVersion {
                table: spec.name.clone(),
                pk: SqlVal::Text("m1".into()),
                expected: 1,
            }],
            ops: vec![memo_put("m1", "updated-in-scratch")],
            reads: vec![StoreRead::TableQuery {
                table: spec.name.clone(),
                query: TableQuery::default(),
            }],
            tables: Vec::new(),
            max_rows: None,
        },
    )
    .expect("simulate on reopened handle");
    assert!(ok_res.ok, "expected CAS=1 to pass against persisted row: {ok_res:?}");
    assert!(ok_res.rolled_back);
    assert_eq!(ok_res.fork.table_rows_cloned, 2, "must clone persisted SQLite rows without DDL");
    assert_eq!(ok_res.diff.table_rows_upserted.len(), 1);
    assert!(
        ok_res.diff.table_rows_upserted[0].before.is_some(),
        "existing persisted SQLite row must appear in `before`: {:?}",
        ok_res.diff.table_rows_upserted[0]
    );

    // Mismatched TableVersion(expected=99) fails with PreconditionFailed.
    let conflict = simulate_scratch_commit(
        Some(&reopened),
        std::slice::from_ref(&spec),
        &ScratchCommitRequest {
            preconditions: vec![Precondition::TableVersion {
                table: spec.name.clone(),
                pk: SqlVal::Text("m1".into()),
                expected: 99,
            }],
            ops: vec![memo_put("m1", "should-conflict")],
            reads: Vec::new(),
            tables: Vec::new(),
            max_rows: None,
        },
    )
    .expect("simulate conflict on reopened handle");
    assert!(!conflict.ok);
    assert!(conflict.rolled_back);
    assert_eq!(conflict.error_kind, Some(ScratchErrorKind::PreconditionFailed));
    assert_eq!(reopened.head_seq().expect("head_seq after"), seq_before);
}

