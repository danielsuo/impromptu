//! Hermetic (and optional live `IMP_TEST_POSTGRES_URL`) tests for streaming, watermarked
//! SQLite / `StoreBackend` -> `PostgresBackend` mirroring and the `impromptu-postgres-store`
//! CLI entrypoint (stdio RPC default + `mirror` subcommand).

mod support;

use impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION;
use impromptu_postgres_store::{
    mirror_meta_scope, mirror_sqlite_to_postgres_with_bin, mirror_store_backend_to_postgres,
    read_mirror_watermark, resolve_mirror_target_config, sanitize_nul_json, sanitize_nul_text,
    validate_argv_url_no_password, MirrorOptions, MirrorReport, MirrorTargetArgs, PostgresBackend,
    PostgresStoreOptions, HAS_POSTGRES_CLIENT, NUL_REPLACEMENT, PLUGIN_NAME,
};
use impromptu_store::{
    Caller, ColSpec, ColType, CommitError, CommitOp, CommitResult, Handle, IndexSpec,
    MemoryBackend, Precondition, RowData, RpcStoreBackend, SqlVal, Store,
    StoreBackend, StoreExportRequest, StoreExportResult, StoreFileAction, StoreFileResult,
    StoreOpenParams, StoreRead, StoreReadResult, StoreSubscription, TableQuery, TableSchema,
    TableSpec,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use support::{open_fake_store, open_live_store_if_configured, FakePgDriver};

fn find_file_under(dir: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    let cand = dir.join(name);
    if cand.is_file() {
        return Some(cand);
    }
    if depth == 0 {
        return None;
    }
    for ent in std::fs::read_dir(dir).ok()?.flatten() {
        let p = ent.path();
        if p.is_dir() {
            if let Some(found) = find_file_under(&p, name, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn find_bin(name: &str, cargo_env: Option<&str>) -> PathBuf {
    let exe = std::env::current_exe().ok();
    cargo_env
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| {
            exe.as_ref().and_then(|e| {
                e.ancestors()
                    .skip(1)
                    .take(6)
                    .map(|d| d.join(name))
                    .find(|p| p.is_file())
            })
        })
        .or_else(|| {
            std::env::var_os("TEST_SRCDIR")
                .and_then(|d| find_file_under(&PathBuf::from(d), name, 8))
        })
        .unwrap_or_else(|| panic!("could not locate test binary '{name}'"))
}

fn store_bin() -> PathBuf {
    find_bin(
        "impromptu-store",
        option_env!("CARGO_BIN_EXE_impromptu-store"),
    )
}

fn open_isolated_sqlite(path: &Path) -> Store {
    let be = RpcStoreBackend::connect_stdio(
        &store_bin(),
        &[],
        &[("IMP_STORE_TARGET", "")],
        StoreOpenParams {
            target: path.to_string_lossy().into_owned(),
            ..Default::default()
        },
    )
    .expect("open isolated sqlite via impromptu-store stdio");
    Store::from_backend(Arc::new(be))
}

fn pg_store_bin() -> PathBuf {
    find_bin(
        "impromptu-postgres-store",
        option_env!("CARGO_BIN_EXE_impromptu-postgres-store"),
    )
}

fn all_types_spec() -> TableSpec {
    TableSpec {
        name: "all_types".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec {
                name: "id".into(),
                ty: ColType::Text,
                nullable: false,
            },
            ColSpec {
                name: "scope".into(),
                ty: ColType::Text,
                nullable: false,
            },
            ColSpec {
                name: "count".into(),
                ty: ColType::Int,
                nullable: false,
            },
            ColSpec {
                name: "ratio".into(),
                ty: ColType::Real,
                nullable: true,
            },
            ColSpec {
                name: "active".into(),
                ty: ColType::Bool,
                nullable: false,
            },
            ColSpec {
                name: "raw".into(),
                ty: ColType::Blob,
                nullable: true,
            },
            ColSpec {
                name: "doc".into(),
                ty: ColType::Json,
                nullable: true,
            },
            ColSpec {
                name: "note".into(),
                ty: ColType::Text,
                nullable: true,
            },
        ],
        indexes: vec![
            IndexSpec {
                name: "idx_all_types_scope".into(),
                columns: vec!["scope".into()],
                unique: false,
            },
            IndexSpec {
                name: "idx_all_types_count".into(),
                columns: vec!["count".into()],
                unique: true,
            },
        ],
        versioned: true,
    }
}

fn int_pk_spec() -> TableSpec {
    TableSpec {
        name: "int_pk_items".into(),
        primary_key: "seq_id".into(),
        columns: vec![
            ColSpec {
                name: "seq_id".into(),
                ty: ColType::Int,
                nullable: false,
            },
            ColSpec {
                name: "label".into(),
                ty: ColType::Text,
                nullable: false,
            },
        ],
        indexes: Vec::new(),
        versioned: true,
    }
}

fn unversioned_spec() -> TableSpec {
    TableSpec {
        name: "unversioned_kv".into(),
        primary_key: "k".into(),
        columns: vec![
            ColSpec {
                name: "k".into(),
                ty: ColType::Text,
                nullable: false,
            },
            ColSpec {
                name: "v".into(),
                ty: ColType::Text,
                nullable: false,
            },
        ],
        indexes: Vec::new(),
        versioned: false,
    }
}

fn empty_spec() -> TableSpec {
    TableSpec {
        name: "empty_tbl".into(),
        primary_key: "id".into(),
        columns: vec![ColSpec {
            name: "id".into(),
            ty: ColType::Text,
            nullable: false,
        }],
        indexes: Vec::new(),
        versioned: true,
    }
}

fn read_table_map(store: &Store, table: &str) -> BTreeMap<String, RowData> {
    let rows = match store
        .read(StoreRead::TableQuery {
            table: table.to_string(),
            query: TableQuery::new().limit(500),
        })
        .unwrap()
    {
        StoreReadResult::TableRows(r) => r,
        other => panic!("expected TableRows for {table}, got {other:?}"),
    };
    let mut out = BTreeMap::new();
    for r in rows {
        let pk = r
            .columns
            .get("id")
            .or_else(|| r.columns.get("seq_id"))
            .or_else(|| r.columns.get("k"))
            .unwrap()
            .display_key();
        out.insert(pk, r);
    }
    out
}

fn read_tag_entries(store: &Store, node_id: &str) -> Vec<(String, String, i64)> {
    let mut out = match store
        .read(StoreRead::NodeTagEntries {
            id: Some(node_id.to_string()),
            tag: None,
            before_ts: None,
            before_id: None,
            limit: Some(100),
        })
        .unwrap()
    {
        StoreReadResult::NodeTagEntries(v) => v
            .into_iter()
            .map(|e| (e.tag, e.source, e.created_at))
            .collect::<Vec<_>>(),
        other => panic!("expected NodeTagEntries, got {other:?}"),
    };
    out.sort();
    out
}

fn read_edges(store: &Store) -> Vec<(String, String, String, i64)> {
    let mut out = match store
        .read(StoreRead::Edges {
            src: None,
            dst: None,
            kind: None,
        })
        .unwrap()
    {
        StoreReadResult::Edges(v) => v
            .into_iter()
            .map(|e| (e.src, e.dst, e.kind, e.created_at))
            .collect::<Vec<_>>(),
        other => panic!("expected Edges, got {other:?}"),
    };
    out.sort();
    out
}

fn run_sqlite_mirror_suite(
    target_store: &Store,
    target: &PostgresBackend,
    sibling_store: &Store,
    sibling: &PostgresBackend,
    secret_pw: Option<&str>,
) {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("source.db");
    let opener = store_bin();
    let src = open_isolated_sqlite(&db_path);
    let owner = Caller::new("human:owner");
    let tagger = Caller::new("agent:tagger");

    // Seed active nodes, patched node, NUL-containing node, and deleted tombstone.
    let mut nul_body = serde_json::Map::new();
    nul_body.insert("text".into(), json!("hello\0world\0!"));
    nul_body.insert("a\0".into(), json!(1));
    nul_body.insert(format!("a{NUL_REPLACEMENT}"), json!(2));
    src.commit_as(
        &owner,
        &[],
        &[
            CommitOp::PutNode {
                id: Some("n1".into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: "human:owner".into(),
                body: json!({"body": "first"}),
            },
            CommitOp::PutNode {
                id: Some("n2".into()),
                tags: vec!["message".into(), "channel:main".into()],
                owner: "human:owner".into(),
                body: json!({"body": "reply"}),
            },
            CommitOp::PutNode {
                id: Some("n_nul".into()),
                tags: vec!["note".into()],
                owner: "human:owner".into(),
                body: Value::Object(nul_body),
            },
            CommitOp::PutNode {
                id: Some("n_gone".into()),
                tags: vec!["task".into(), "status:done".into()],
                owner: "human:owner".into(),
                body: json!({"title": "tombstone"}),
            },
            CommitOp::PutEdge {
                actor: "human:owner".into(),
                src: "n2".into(),
                dst: Handle::parse("node:n1").unwrap(),
                kind: Some("replies_to".into()),
            },
            CommitOp::PutEdge {
                actor: "human:owner".into(),
                src: "n_nul".into(),
                dst: Handle::parse("node:n1").unwrap(),
                kind: Some("relates_to".into()),
            },
        ],
    )
    .unwrap();
    src.commit_as(
        &owner,
        &[],
        &[
            CommitOp::PatchNode {
                id: "n1".into(),
                patch: json!({"edited": true}),
                actor: "human:owner".into(),
            },
            CommitOp::DeleteNode {
                id: "n_gone".into(),
                actor: "human:owner".into(),
            },
        ],
    )
    .unwrap();
    src.commit_as(
        &tagger,
        &[],
        &[CommitOp::AddTags {
            id: "n1".into(),
            tags: vec!["custom_tag".into()],
            actor: "agent:tagger".into(),
        }],
    )
    .unwrap();

    // Seed ORM tables across all ColTypes, logical `scope`, Int PK, unversioned, and empty.
    src.ensure_table_spec(&all_types_spec()).unwrap();
    src.ensure_table_spec(&int_pk_spec()).unwrap();
    src.ensure_table_spec(&unversioned_spec()).unwrap();
    src.ensure_table_spec(&empty_spec()).unwrap();

    let mut ops = Vec::new();
    for i in 0..11i64 {
        let id = format!("row-{i:02}");
        let mut vals = BTreeMap::new();
        vals.insert("id".into(), SqlVal::Text(id.clone()));
        vals.insert(
            "scope".into(),
            SqlVal::Text(if i % 2 == 0 { "session" } else { "once" }.into()),
        );
        vals.insert("count".into(), SqlVal::Int(i * 10));
        vals.insert(
            "ratio".into(),
            if i == 0 {
                SqlVal::Null
            } else {
                SqlVal::Real(i as f64 + 0.25)
            },
        );
        vals.insert("active".into(), SqlVal::Bool(i % 2 == 0));
        vals.insert(
            "raw".into(),
            if i == 0 {
                SqlVal::Null
            } else {
                SqlVal::Blob(vec![0x00, 0xFF, i as u8])
            },
        );
        vals.insert(
            "doc".into(),
            if i == 0 {
                SqlVal::Null
            } else if i == 3 {
                SqlVal::Json(json!({"msg": "x\0y", "arr": [1, true]}))
            } else {
                SqlVal::Json(json!({"idx": i}))
            },
        );
        vals.insert(
            "note".into(),
            if i == 0 {
                SqlVal::Null
            } else if i == 3 {
                SqlVal::Text("note\0nul".into())
            } else {
                SqlVal::Text(format!("note-{i}"))
            },
        );
        ops.push(CommitOp::TablePut {
            table: "all_types".into(),
            pk: SqlVal::Text(id),
            values: vals,
            actor: "human:owner".into(),
            silent: false,
        });
    }
    for i in 1..=5i64 {
        ops.push(CommitOp::TablePut {
            table: "int_pk_items".into(),
            pk: SqlVal::Int(i),
            values: BTreeMap::from([
                ("seq_id".into(), SqlVal::Int(i)),
                ("label".into(), SqlVal::Text(format!("item-{i}"))),
            ]),
            actor: "human:owner".into(),
            silent: false,
        });
    }
    for i in 0..4 {
        ops.push(CommitOp::TablePut {
            table: "unversioned_kv".into(),
            pk: SqlVal::Text(format!("k{i}")),
            values: BTreeMap::from([
                ("k".into(), SqlVal::Text(format!("k{i}"))),
                ("v".into(), SqlVal::Text(format!("v{i}"))),
            ]),
            actor: "human:owner".into(),
            silent: false,
        });
    }
    src.commit_as(&owner, &[], &ops).unwrap();
    src.commit_as(
        &owner,
        &[],
        &[CommitOp::TablePatch {
            table: "all_types".into(),
            pk: SqlVal::Text("row-01".into()),
            fields: BTreeMap::from([("note".into(), SqlVal::Text("patched-v2".into()))]),
            actor: "human:owner".into(),
            silent: false,
        }],
    )
    .unwrap();

    // Compact early events so events_floor_seq > 0.
    let floor1 = 6u64;
    let pruned_src = src.prune_events_through(floor1).unwrap();
    assert!(pruned_src > 0);
    let src_meta1 = src.sync_meta().unwrap();
    assert_eq!(src_meta1.events_floor_seq, floor1);
    assert!(src_meta1.head_seq > floor1 + 10);

    // Seed blobs (plus a file outside blobs/ that must not be mirrored).
    src.file_write("blobs/a.bin", &[1, 2, 0, 4, 5], true)
        .unwrap();
    src.file_write("blobs/sub/b.txt", b"hello blob", true)
        .unwrap();
    src.file_write("other/ignored.txt", b"skip me", true)
        .unwrap();

    // 1. Dry-run against empty target writes nothing and reports parity_ok = false.
    let dry0 = mirror_sqlite_to_postgres_with_bin(
        &db_path,
        &opener,
        target,
        &MirrorOptions {
            dry_run: true,
            include_blobs: true,
            batch_size: 3,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!dry0.parity_ok, "{dry0:?}");
    assert!(!dry0.incremental);
    assert_eq!(dry0.source_nodes, 3);
    assert_eq!(dry0.source_deleted_nodes, 1);
    assert_eq!(dry0.mirrored_nodes, 0);
    assert_eq!(dry0.source_blobs, 2);
    assert_eq!(dry0.delta_blobs, 2);
    assert!(read_mirror_watermark(target).unwrap().is_none());
    assert_eq!(target_store.head_seq().unwrap(), 0);
    if let Some(pw) = secret_pw {
        let rendered = serde_json::to_string(&dry0).unwrap();
        assert!(!rendered.contains(pw), "leaked password: {rendered}");
        assert!(dry0.target.contains("<redacted>"));
    }

    // 2. Full mirror without blobs (batch_size = 3 forces multi-page streaming).
    let full = mirror_sqlite_to_postgres_with_bin(
        &db_path,
        &opener,
        target,
        &MirrorOptions {
            batch_size: 3,
            include_blobs: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(full.parity_ok, "full mirror failed parity: {full:#?}");
    assert!(!full.incremental);
    assert_eq!(full.mirrored_nodes, 3);
    assert_eq!(full.mirrored_deleted_nodes, 1);
    assert_eq!(full.events_floor_seq, floor1);
    assert_eq!(full.events_seq, src_meta1.head_seq);
    assert_eq!(full.after_cursor, full.source_after_cursor);
    assert_eq!(full.mirrored_blobs, 0);
    assert_eq!(full.nul_sanitized.nodes, 3);
    assert_eq!(full.nul_sanitized.table_rows, 2);
    assert!(full.nul_sanitized.total >= 5);
    assert_eq!(full.tables.len(), 4);
    assert!(full
        .tables
        .iter()
        .all(|t| t.in_parity && !t.affinity_inferred));

    // Watermark is isolated from sibling scope.
    let wm1 = read_mirror_watermark(target).unwrap().expect("watermark");
    assert_eq!(wm1.mirror_events_seq, src_meta1.head_seq);
    assert!(!wm1.redact_secrets);
    assert!(read_mirror_watermark(sibling).unwrap().is_none());
    assert_eq!(sibling_store.head_seq().unwrap(), 0);
    assert!(sibling_store.node_get("n1").unwrap().is_none());

    // 3. Follow-up run with include_blobs = true copies blobs and leaves everything else at 0 delta.
    let with_blobs = mirror_sqlite_to_postgres_with_bin(
        &db_path,
        &opener,
        target,
        &MirrorOptions {
            batch_size: 3,
            include_blobs: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(with_blobs.parity_ok, "{with_blobs:#?}");
    assert!(with_blobs.incremental);
    assert_eq!(with_blobs.delta_nodes, 0);
    assert_eq!(with_blobs.delta_events, 0);
    assert_eq!(with_blobs.delta_edges, 0);
    assert_eq!(with_blobs.delta_node_tag_entries, 0);
    assert_eq!(with_blobs.delta_blobs, 2);
    assert_eq!(with_blobs.mirrored_blobs, 2);
    assert_eq!(
        target_store.file_read("blobs/a.bin").unwrap(),
        Some(vec![1, 2, 0, 4, 5])
    );
    assert_eq!(
        target_store.file_read("blobs/sub/b.txt").unwrap(),
        Some(b"hello blob".to_vec())
    );
    assert_eq!(target_store.file_read("other/ignored.txt").unwrap(), None);

    // Verify exact node/tombstone/tag/edge/ORM/NUL parity.
    assert_eq!(
        target_store.node_get("n1").unwrap(),
        src.node_get("n1").unwrap()
    );
    assert!(target_store.node_get("n_gone").unwrap().is_none());
    assert_eq!(
        target.deleted_node_tags("n_gone"),
        Some(vec!["status:done".into(), "task".into()])
    );
    let n_nul = target_store.node_get("n_nul").unwrap().unwrap();
    assert_eq!(
        n_nul.body["text"],
        json!(format!("hello{NUL_REPLACEMENT}world{NUL_REPLACEMENT}!"))
    );
    assert_eq!(n_nul.body[format!("a{NUL_REPLACEMENT}")], json!(2));
    assert_eq!(n_nul.body[format!("a{NUL_REPLACEMENT}_nul1")], json!(1));
    assert_eq!(
        read_tag_entries(target_store, "n1"),
        read_tag_entries(&src, "n1")
    );
    assert_eq!(read_edges(target_store), read_edges(&src));

    let src_all = read_table_map(&src, "all_types");
    let tgt_all = read_table_map(target_store, "all_types");
    assert_eq!(tgt_all.len(), 11);
    assert_eq!(tgt_all["row-00"], src_all["row-00"]);
    assert_eq!(tgt_all["row-01"], src_all["row-01"]);
    assert_eq!(tgt_all["row-01"].version, Some(2));
    assert_eq!(
        tgt_all["row-03"].columns["raw"],
        SqlVal::Blob(vec![0x00, 0xFF, 3])
    );
    assert_eq!(
        tgt_all["row-03"].columns["note"],
        SqlVal::Text(format!("note{NUL_REPLACEMENT}nul"))
    );
    assert_eq!(
        tgt_all["row-03"].columns["doc"],
        SqlVal::Json(json!({"msg": format!("x{NUL_REPLACEMENT}y"), "arr": [1, true]}))
    );
    assert_eq!(
        read_table_map(target_store, "int_pk_items"),
        read_table_map(&src, "int_pk_items")
    );
    assert_eq!(
        read_table_map(target_store, "unversioned_kv"),
        read_table_map(&src, "unversioned_kv")
    );

    // Clean dry-run reports parity_ok = true with zero deltas.
    let dry_clean = mirror_sqlite_to_postgres_with_bin(
        &db_path,
        &opener,
        target,
        &MirrorOptions {
            dry_run: true,
            include_blobs: true,
            batch_size: 3,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(dry_clean.parity_ok, "{dry_clean:#?}");
    assert_eq!(dry_clean.delta_nodes, 0);
    assert_eq!(dry_clean.delta_events, 0);
    assert_eq!(dry_clean.delta_blobs, 0);

    // 4. Incremental catch-up: logged + silent writes, deletes, tag/edge/blob edits, compaction.
    src.commit_as(
        &owner,
        &[],
        &[
            CommitOp::PutNode {
                id: Some("n3".into()),
                tags: vec!["message".into()],
                owner: "human:owner".into(),
                body: json!({"body": "added"}),
            },
            CommitOp::RemoveTags {
                id: "n1".into(),
                tags: vec!["custom_tag".into()],
                actor: "human:owner".into(),
            },
            CommitOp::DeleteNode {
                id: "n2".into(),
                actor: "human:owner".into(),
            },
            CommitOp::DeleteEdge {
                actor: "human:owner".into(),
                src: "n_nul".into(),
                dst: Handle::parse("node:n1").unwrap(),
                kind: Some("relates_to".into()),
            },
            CommitOp::PutEdge {
                actor: "human:owner".into(),
                src: "n3".into(),
                dst: Handle::parse("node:n1").unwrap(),
                kind: Some("replies_to".into()),
            },
            CommitOp::TableDelete {
                table: "all_types".into(),
                pk: SqlVal::Text("row-10".into()),
                actor: "human:owner".into(),
                silent: false,
            },
            // Silent in-place update on versioned table (no event emitted).
            CommitOp::TablePatch {
                table: "all_types".into(),
                pk: SqlVal::Text("row-02".into()),
                fields: BTreeMap::from([("note".into(), SqlVal::Text("silent-v2".into()))]),
                actor: "human:owner".into(),
                silent: true,
            },
            // Silent in-place update on unversioned table (no event emitted, same row count).
            CommitOp::TablePut {
                table: "unversioned_kv".into(),
                pk: SqlVal::Text("k1".into()),
                values: BTreeMap::from([
                    ("k".into(), SqlVal::Text("k1".into())),
                    ("v".into(), SqlVal::Text("v1-silent".into())),
                ]),
                actor: "human:owner".into(),
                silent: true,
            },
        ],
    )
    .unwrap();
    src.file_write("blobs/a.bin", b"updated-a", true).unwrap();
    src.file_delete("blobs/sub/b.txt").unwrap();
    src.file_write("blobs/c.txt", b"new-c", true).unwrap();
    let floor2 = 12u64;
    src.prune_events_through(floor2).unwrap();
    let src_meta2 = src.sync_meta().unwrap();

    let inc = mirror_sqlite_to_postgres_with_bin(
        &db_path,
        &opener,
        target,
        &MirrorOptions {
            batch_size: 3,
            include_blobs: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(inc.parity_ok, "incremental mirror failed: {inc:#?}");
    assert!(inc.incremental);
    assert!(inc.pruned_events > 0);
    assert_eq!(inc.events_floor_seq, floor2);
    assert_eq!(inc.events_seq, src_meta2.head_seq);
    assert_eq!(inc.delta_blobs, 2);
    assert_eq!(inc.deleted_blobs, 1);
    assert_eq!(
        target_store.file_read("blobs/a.bin").unwrap(),
        Some(b"updated-a".to_vec())
    );
    assert_eq!(target_store.file_read("blobs/sub/b.txt").unwrap(), None);
    assert_eq!(
        target_store.file_read("blobs/c.txt").unwrap(),
        Some(b"new-c".to_vec())
    );
    assert_eq!(
        read_tag_entries(target_store, "n1"),
        read_tag_entries(&src, "n1")
    );
    assert_eq!(read_edges(target_store), read_edges(&src));
    let tgt_all2 = read_table_map(target_store, "all_types");
    assert!(!tgt_all2.contains_key("row-10"));
    assert_eq!(
        tgt_all2["row-02"].columns["note"],
        SqlVal::Text("silent-v2".into())
    );
    assert_eq!(
        read_table_map(target_store, "unversioned_kv")["k1"].columns["v"],
        SqlVal::Text("v1-silent".into())
    );
    let int_rep = inc
        .tables
        .iter()
        .find(|t| t.table == "int_pk_items")
        .unwrap();
    assert_eq!((int_rep.delta_rows, int_rep.deleted_rows), (0, 0));

    // 5. Next live commit on Postgres allocates head_seq + 1 (never colliding or resetting to 1).
    let live = target_store
        .commit(
            &[],
            &[CommitOp::EmitEvent {
                kind: "smoke.ping".into(),
                actor: "human:owner".into(),
                target: "node:n1".into(),
                payload: json!({"ok": true}),
            }],
        )
        .unwrap();
    assert_eq!(live.events.len(), 1);
    assert_eq!(live.events[0].seq, src_meta2.head_seq + 1);
    assert_eq!(target_store.head_seq().unwrap(), src_meta2.head_seq + 1);
    assert_eq!(target_store.sync_meta().unwrap().events_floor_seq, floor2);

    // Diverged target reports truthful parity_ok = false and keeps prior watermark.
    let diverged = mirror_sqlite_to_postgres_with_bin(
        &db_path,
        &opener,
        target,
        &MirrorOptions {
            batch_size: 3,
            include_blobs: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!diverged.parity_ok, "diverged target must fail parity");
    assert_eq!(
        read_mirror_watermark(target)
            .unwrap()
            .unwrap()
            .mirror_events_seq,
        src_meta2.head_seq
    );
}

#[test]
fn full_and_incremental_sqlite_mirror_parity() {
    let driver = Arc::new(FakePgDriver::new());
    let (tgt_store, tgt) = open_fake_store(
        driver.clone(),
        "postgres://alice:mirror_secret_pw@db.example.com:5432/app?schema=custom_s&scope=alpha",
    );
    let (sib_store, sib) = open_fake_store(
        driver,
        "postgres://alice:mirror_secret_pw@db.example.com:5432/app?schema=custom_s&scope=beta",
    );
    run_sqlite_mirror_suite(&tgt_store, &tgt, &sib_store, &sib, Some("mirror_secret_pw"));

    if let Some((live_store, live_be)) = open_live_store_if_configured("mirror_sqlite") {
        let sib_be = Arc::new(live_be.with_scope("sibling_beta").unwrap());
        let sib_store = Store::from_backend(sib_be.clone());
        run_sqlite_mirror_suite(&live_store, &live_be, &sib_store, &sib_be, None);
    }
}

#[derive(Default)]
struct ExportStats {
    max_requested_limit: usize,
    max_returned_page: usize,
    table_scans: BTreeMap<String, usize>,
}

struct ObservingBackend {
    inner: Arc<dyn StoreBackend>,
    stats: Mutex<ExportStats>,
    force_affinity_inferred: bool,
}

impl ObservingBackend {
    fn reset_scans(&self) {
        self.stats.lock().unwrap().table_scans.clear();
    }
}

impl StoreBackend for ObservingBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }
    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        self.inner.commit(preconditions, ops)
    }
    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        self.inner.read(req)
    }
    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.inner.try_read_table_spec(spec, req)
    }
    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.inner.subscribe(handles)
    }
    fn subscribe_all(&self) -> StoreSubscription {
        self.inner.subscribe_all()
    }
    fn file_action(&self, path: &str, action: StoreFileAction) -> Result<StoreFileResult, String> {
        self.inner.file_action(path, action)
    }
    fn export(&self, req: StoreExportRequest) -> Result<StoreExportResult, String> {
        {
            let mut st = self.stats.lock().unwrap();
            let lim = match &req {
                StoreExportRequest::Manifest { .. } => None,
                StoreExportRequest::Nodes { limit, .. }
                | StoreExportRequest::NodeTagEntries { limit, .. }
                | StoreExportRequest::Edges { limit, .. }
                | StoreExportRequest::Events { limit, .. }
                | StoreExportRequest::Blobs { limit, .. } => *limit,
                StoreExportRequest::TableRows { table, limit, .. }
                | StoreExportRequest::TableKeys { table, limit, .. } => {
                    *st.table_scans.entry(table.clone()).or_default() += 1;
                    *limit
                }
            };
            if let Some(l) = lim {
                st.max_requested_limit = st.max_requested_limit.max(l);
            }
        }
        let mut res = self.inner.export(req)?;
        if self.force_affinity_inferred {
            if let StoreExportResult::Manifest(ref mut m) = res {
                for t in &mut m.tables {
                    t.affinity_inferred = true;
                }
            }
        }
        let page_len = match &res {
            StoreExportResult::Manifest(_) => 0,
            StoreExportResult::Nodes { rows, .. } => rows.len(),
            StoreExportResult::NodeTagEntries { rows, .. } => rows.len(),
            StoreExportResult::Edges { rows, .. } => rows.len(),
            StoreExportResult::Events { rows, .. } => rows.len(),
            StoreExportResult::TableRows { rows, .. } => rows.len(),
            StoreExportResult::TableKeys { rows, .. } => rows.len(),
            StoreExportResult::Blobs { rows, .. } => rows.len(),
        };
        let mut st = self.stats.lock().unwrap();
        st.max_returned_page = st.max_returned_page.max(page_len);
        Ok(res)
    }
}

#[test]
fn mirror_bounded_pages_after_cursor_and_redact_mode_fencing() {
    let mem = Arc::new(MemoryBackend::new());
    let src = Store::from_backend(mem.clone());
    let secrets_spec = TableSpec {
        name: "creds_tbl".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec {
                name: "id".into(),
                ty: ColType::Text,
                nullable: false,
            },
            ColSpec {
                name: "api_key".into(),
                ty: ColType::Text,
                nullable: false,
            },
            ColSpec {
                name: "meta".into(),
                ty: ColType::Text,
                nullable: false,
            },
            ColSpec {
                name: "payload".into(),
                ty: ColType::Json,
                nullable: false,
            },
        ],
        indexes: Vec::new(),
        versioned: true,
    };
    src.ensure_table_spec(&secrets_spec).unwrap();
    src.ensure_table_spec(&int_pk_spec()).unwrap();

    let mut ops = Vec::new();
    for i in 0..20i64 {
        ops.push(CommitOp::TablePut {
            table: "int_pk_items".into(),
            pk: SqlVal::Int(i),
            values: BTreeMap::from([
                ("seq_id".into(), SqlVal::Int(i)),
                ("label".into(), SqlVal::Text(format!("bulk-{i}"))),
            ]),
            actor: "human:owner".into(),
            silent: false,
        });
    }
    ops.push(CommitOp::PutNode {
        id: Some("sec-node".into()),
        tags: vec!["note".into()],
        owner: "human:owner".into(),
        body: json!({
            "api_key": "raw-api-key-999",
            "cookie": "sid=raw-cookie-999",
            "dsn": "postgres://u:supersecret@db.example.com:5432/app?password=qsecret"
        }),
    });
    ops.push(CommitOp::TablePut {
        table: "creds_tbl".into(),
        pk: SqlVal::Text("pk-keep".into()),
        values: BTreeMap::from([
            ("id".into(), SqlVal::Text("pk-keep".into())),
            ("api_key".into(), SqlVal::Text("raw-col-key-999".into())),
            (
                "meta".into(),
                SqlVal::Text(
                    r#"{"cookie":"sid=raw-meta-cookie","dsn":"postgres://u:metapw@h:5432/db"}"#
                        .into(),
                ),
            ),
            (
                "payload".into(),
                SqlVal::Json(json!({"set_cookie": "raw-json-cookie", "ok": "yes"})),
            ),
        ]),
        actor: "human:owner".into(),
        silent: false,
    });
    ops.push(CommitOp::EmitEvent {
        kind: "audit.log".into(),
        actor: "human:owner".into(),
        target: "node:sec-node".into(),
        payload: json!({"dsn": "postgres://u:evsecret@db.example.com/app", "secret": "ev-tok-999"}),
    });
    mem.commit(&[], &ops).unwrap();
    src.prune_events_through(10).unwrap();
    assert_eq!(src.advance_after_cursor(7).unwrap(), 7);
    let src_head = src.head_seq().unwrap();

    let obs = ObservingBackend {
        inner: mem,
        stats: Mutex::new(ExportStats::default()),
        force_affinity_inferred: false,
    };
    let driver = Arc::new(FakePgDriver::new());
    let (tgt_store, tgt) = open_fake_store(driver, "postgres://u@127.0.0.1:5432/app");

    // 1. Unredacted full mirror with batch_size = 4.
    let r1 = mirror_store_backend_to_postgres(
        &obs,
        &tgt,
        &MirrorOptions {
            batch_size: 4,
            redact_secrets: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r1.parity_ok, "{r1:#?}");
    assert_eq!(r1.after_cursor, 7);
    assert_eq!(tgt_store.after_cursor().unwrap(), 7);
    assert_eq!(tgt_store.sync_meta().unwrap().events_floor_seq, 10);
    assert_eq!(tgt_store.head_seq().unwrap(), src_head);
    {
        let st = obs.stats.lock().unwrap();
        assert_eq!(st.max_requested_limit, 4);
        assert!(st.max_returned_page <= 4);
        assert!(st.table_scans["int_pk_items"] >= 5);
    }
    assert_eq!(
        tgt_store.node_get("sec-node").unwrap().unwrap().body["api_key"],
        json!("raw-api-key-999")
    );

    // 2. Untouched incremental sync skips scanning versioned tables completely.
    obs.reset_scans();
    let r_noop = mirror_store_backend_to_postgres(
        &obs,
        &tgt,
        &MirrorOptions {
            batch_size: 4,
            redact_secrets: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r_noop.parity_ok && r_noop.incremental);
    assert!(
        obs.stats.lock().unwrap().table_scans.is_empty(),
        "untouched versioned tables should fast-skip via (count, version_sum, max_updated_at)"
    );

    // 3. Dry-run flipping --redact-secrets flags redact_mode_changed + parity_ok=false.
    let r_dry_flip = mirror_store_backend_to_postgres(
        &obs,
        &tgt,
        &MirrorOptions {
            batch_size: 4,
            dry_run: true,
            redact_secrets: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r_dry_flip.redact_mode_changed);
    assert!(!r_dry_flip.parity_ok);
    assert!(!read_mirror_watermark(&tgt).unwrap().unwrap().redact_secrets);

    // 4. Real run with --redact-secrets forces full resync and scrubs all historical rows.
    let r_red = mirror_store_backend_to_postgres(
        &obs,
        &tgt,
        &MirrorOptions {
            batch_size: 4,
            redact_secrets: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r_red.parity_ok && r_red.redact_mode_changed, "{r_red:#?}");
    assert!(r_red.delta_nodes >= 1 && r_red.delta_events >= 1);
    assert!(read_mirror_watermark(&tgt).unwrap().unwrap().redact_secrets);

    let node_s = tgt_store
        .node_get("sec-node")
        .unwrap()
        .unwrap()
        .body
        .to_string();
    let cred_row = &read_table_map(&tgt_store, "creds_tbl")["pk-keep"];
    let cred_s = format!("{cred_row:?}");
    let evs = match tgt_store
        .read(StoreRead::EventsSince {
            since_seq: 0,
            limit: Some(100),
        })
        .unwrap()
    {
        StoreReadResult::Events(v) => serde_json::to_string(&v).unwrap(),
        other => panic!("expected Events, got {other:?}"),
    };
    for needle in [
        "raw-api-key-999",
        "raw-cookie-999",
        "supersecret",
        "qsecret",
        "raw-col-key-999",
        "raw-meta-cookie",
        "metapw",
        "raw-json-cookie",
        "evsecret",
        "ev-tok-999",
    ] {
        assert!(!node_s.contains(needle), "node leaked {needle}: {node_s}");
        assert!(!cred_s.contains(needle), "row leaked {needle}: {cred_s}");
        assert!(!evs.contains(needle), "events leaked {needle}: {evs}");
    }
    assert!(node_s.contains("u:<redacted>@"), "{node_s}");
    assert!(cred_s.contains("pk-keep"));

    // 5. Flipping back to redact_secrets = false restores original values.
    let r_unred = mirror_store_backend_to_postgres(
        &obs,
        &tgt,
        &MirrorOptions {
            batch_size: 4,
            redact_secrets: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r_unred.parity_ok && r_unred.redact_mode_changed);
    assert!(!read_mirror_watermark(&tgt).unwrap().unwrap().redact_secrets);
    assert_eq!(
        tgt_store.node_get("sec-node").unwrap().unwrap().body["api_key"],
        json!("raw-api-key-999")
    );
}

#[test]
fn mirror_affinity_inferred_table_refines_int_to_bool_and_text_to_json() {
    let mem = Arc::new(MemoryBackend::new());
    let src = Store::from_backend(mem.clone());
    let legacy_spec = TableSpec {
        name: "legacy_grants".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec {
                name: "id".into(),
                ty: ColType::Text,
                nullable: false,
            },
            ColSpec {
                name: "scope".into(),
                ty: ColType::Text,
                nullable: false,
            },
            ColSpec {
                name: "enabled".into(),
                ty: ColType::Int,
                nullable: false,
            },
            ColSpec {
                name: "payload".into(),
                ty: ColType::Text,
                nullable: false,
            },
        ],
        indexes: vec![IndexSpec {
            name: "idx_legacy_payload".into(),
            columns: vec!["payload".into()],
            unique: false,
        }],
        versioned: true,
    };
    let mut exact_spec = legacy_spec.clone();
    exact_spec.columns[2].ty = ColType::Bool;
    exact_spec.columns[3].ty = ColType::Json;

    src.ensure_table_spec(&legacy_spec).unwrap();
    src.commit(
        &[],
        &[CommitOp::TablePut {
            table: "legacy_grants".into(),
            pk: SqlVal::Text("g1".into()),
            values: BTreeMap::from([
                ("id".into(), SqlVal::Text("g1".into())),
                ("scope".into(), SqlVal::Text("session".into())),
                ("enabled".into(), SqlVal::Int(1)),
                ("payload".into(), SqlVal::Text(r#"{"k":"v\u0000x"}"#.into())),
            ]),
            actor: "human:owner".into(),
            silent: false,
        }],
    )
    .unwrap();

    let obs = ObservingBackend {
        inner: mem,
        stats: Mutex::new(ExportStats::default()),
        force_affinity_inferred: true,
    };
    let driver = Arc::new(FakePgDriver::new());
    let (tgt_store, tgt) = open_fake_store(driver, "postgres://u@127.0.0.1:5432/app");

    let r1 = mirror_store_backend_to_postgres(&obs, &tgt, &MirrorOptions::default()).unwrap();
    assert!(r1.parity_ok, "{r1:#?}");
    assert!(r1.tables[0].affinity_inferred);
    assert_eq!(r1.nul_sanitized.table_rows, 1);

    // Projected read works before DDL refinement.
    let pre = tgt
        .try_read_table_spec(
            &exact_spec,
            StoreRead::TableGet {
                table: "legacy_grants".into(),
                pk: SqlVal::Text("g1".into()),
            },
        )
        .unwrap();
    let Some(StoreReadResult::TableRow(Some(pre_row))) = pre else {
        panic!("expected projected row, got {pre:?}");
    };
    assert_eq!(pre_row.columns["enabled"], SqlVal::Bool(true));
    assert_eq!(pre_row.columns["scope"], SqlVal::Text("session".into()));
    assert_eq!(
        pre_row.columns["payload"],
        SqlVal::Json(json!({"k": format!("v{NUL_REPLACEMENT}x")}))
    );

    // Authoritative ensure_table_spec refines BIGINT -> BOOLEAN and TEXT -> JSONB losslessly.
    tgt_store.ensure_table_spec(&exact_spec).unwrap();
    let after_refine = read_table_map(&tgt_store, "legacy_grants");
    assert_eq!(after_refine["g1"].columns["enabled"], SqlVal::Bool(true));
    assert_eq!(
        after_refine["g1"].columns["payload"],
        SqlVal::Json(json!({"k": format!("v{NUL_REPLACEMENT}x")}))
    );

    // Subsequent incremental mirror from the still-inferred source adopts refined types.
    src.commit(
        &[],
        &[CommitOp::TablePut {
            table: "legacy_grants".into(),
            pk: SqlVal::Text("g2".into()),
            values: BTreeMap::from([
                ("id".into(), SqlVal::Text("g2".into())),
                ("scope".into(), SqlVal::Text("once".into())),
                ("enabled".into(), SqlVal::Int(0)),
                ("payload".into(), SqlVal::Text(r#"{"k":"ok"}"#.into())),
            ]),
            actor: "human:owner".into(),
            silent: false,
        }],
    )
    .unwrap();
    let r2 = mirror_store_backend_to_postgres(&obs, &tgt, &MirrorOptions::default()).unwrap();
    assert!(r2.parity_ok, "{r2:#?}");
    let after_inc = read_table_map(&tgt_store, "legacy_grants");
    assert_eq!(after_inc["g2"].columns["enabled"], SqlVal::Bool(false));
    assert_eq!(
        after_inc["g2"].columns["payload"],
        SqlVal::Json(json!({"k": "ok"}))
    );
}

fn clean_pg_cmd() -> Command {
    let mut cmd = Command::new(pg_store_bin());
    for key in [
        "IMP_POSTGRES_URL",
        "IMP_POSTGRES_DATABASE",
        "IMP_POSTGRES_TARGET",
        "IMP_POSTGRES_DIRECT_URL",
        "IMP_POSTGRES_SCOPE",
        "IMP_POSTGRES_SCHEMA",
        "IMP_STORE_TARGET",
        "IMP_STORE_PATH",
        "IMP_STORE_SCOPE",
        "IMP_CONFIG_PATH",
        "DATABASE_URL",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

#[test]
fn mirror_cli_stdio_default_argv_secret_rejection_and_target_resolution() {
    // Sanitize helpers sanity.
    assert_eq!(
        sanitize_nul_text("a\0b"),
        (format!("a{NUL_REPLACEMENT}b"), 1)
    );
    let mut jv = json!({"nested": ["ok", "z\0"]});
    assert_eq!(sanitize_nul_json(&mut jv), 1);
    assert!(mirror_meta_scope("__mirror__:bad").is_err());

    // Argv password rejection & target resolution.
    for bad in [
        "postgres://u:pw@127.0.0.1:5432/app",
        "postgres://u@127.0.0.1:5432/app?password=pw",
        "postgres://u@pool:6543/app?direct_url=postgres%3A%2F%2Fu%3Apw%40dir%3A5432%2Fapp",
    ] {
        let err = validate_argv_url_no_password("--target", bad, "IMP_POSTGRES_URL").unwrap_err();
        assert!(
            err.contains("IMP_POSTGRES_URL") && !err.contains(":pw@"),
            "{err}"
        );
    }
    assert!(validate_argv_url_no_password(
        "--target",
        "postgresql://pg@/app?host=/var/run/postgresql",
        "IMP_POSTGRES_URL"
    )
    .is_ok());

    let args_dbg = format!(
        "{:?}",
        MirrorTargetArgs {
            target: Some("postgres://u:tsecret@h/db".into()),
            direct_url: Some("postgres://u:dsecret@h/db".into()),
            ..Default::default()
        }
    );
    assert!(!args_dbg.contains("tsecret") && !args_dbg.contains("dsecret"));
    assert!(args_dbg.contains("<redacted>"));

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[store]\nbackend = \"postgres\"\n\n[store.postgres]\nschema = \"cfg_sch\"\nscope = \"cfg_scp\"\nstatement_cache_capacity = 0\n",
    )
    .unwrap();
    let resolved = resolve_mirror_target_config(
        PostgresStoreOptions::from_env_map(&BTreeMap::from([
            (
                "IMP_POSTGRES_URL".into(),
                "postgres://u:envpw@db.example.com:5432/app?sslmode=require".into(),
            ),
            (
                "IMP_POSTGRES_DIRECT_URL".into(),
                "postgres://u:dirpw@direct.example.com:5432/app".into(),
            ),
        ])),
        &MirrorTargetArgs {
            config: Some(cfg_path.clone()),
            schema: Some("cli_sch".into()),
            scope: Some("cli_scp".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(resolved.pg_schema, "cli_sch");
    assert_eq!(resolved.scope, "cli_scp");
    assert_eq!(resolved.statement_cache_capacity, 0);
    assert_eq!(resolved.password(), Some("envpw"));
    assert!(resolved.listen_direct_url.is_some());

    // 1. No-subcommand and `--config <path>` both serve store v1 stdio NDJSON.
    for extra in [
        Vec::<String>::new(),
        vec!["--config".into(), cfg_path.display().to_string()],
    ] {
        let mut child = clean_pg_cmd()
            .args(&extra)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn impromptu-postgres-store");
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let hello = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "plugin/hello",
            "params": { "rpc_version": CORE_PLUGIN_RPC_VERSION, "capabilities": [] }
        });
        writeln!(stdin, "{hello}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        let resp: Value = serde_json::from_str(&line).expect("hello json");
        assert_eq!(resp["result"]["name"], PLUGIN_NAME);
        assert_eq!(resp["result"]["rpc_version"], CORE_PLUGIN_RPC_VERSION);
        drop(stdin);
        let status = child.wait().unwrap();
        assert!(status.success(), "stdio server exited {status}");
    }

    // 2. `mirror --help` documents every supported flag.
    let help = clean_pg_cmd().args(["mirror", "--help"]).output().unwrap();
    assert!(help.status.success());
    let help_out = String::from_utf8_lossy(&help.stdout);
    for flag in [
        "--source-store",
        "--target",
        "--config",
        "--scope",
        "--schema",
        "--direct-url",
        "--batch-size",
        "--dry-run",
        "--redact-secrets",
        "--include-blobs",
        "--json",
    ] {
        assert!(
            help_out.contains(flag),
            "missing {flag} in help:\n{help_out}"
        );
    }

    // 3. Embedded passwords in --target / --direct-url fail closed without echoing secrets.
    let db_path = tmp.path().join("cli_src.db");
    let bad_t = clean_pg_cmd()
        .args([
            "mirror",
            "--source-store",
            &db_path.display().to_string(),
            "--target",
            "postgres://u:argvsecret@127.0.0.1:5432/app",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!bad_t.status.success());
    assert!(bad_t.stdout.is_empty());
    let err_t = String::from_utf8_lossy(&bad_t.stderr);
    assert!(
        err_t.contains("IMP_POSTGRES_URL") && !err_t.contains("argvsecret"),
        "{err_t}"
    );

    let bad_d = clean_pg_cmd()
        .args([
            "mirror",
            "--source-store",
            &db_path.display().to_string(),
            "--direct-url",
            "postgres://u:dirsecret@127.0.0.1:5432/app",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!bad_d.status.success());
    let err_d = String::from_utf8_lossy(&bad_d.stderr);
    assert!(
        err_d.contains("IMP_POSTGRES_DIRECT_URL") && !err_d.contains("dirsecret"),
        "{err_d}"
    );

    let bad_bs = clean_pg_cmd()
        .args([
            "mirror",
            "--source-store",
            &db_path.display().to_string(),
            "--batch-size",
            "0",
        ])
        .output()
        .unwrap();
    assert!(!bad_bs.status.success());

    // 4. Connection / driverless failure never leaks IMP_POSTGRES_URL password.
    let missing_sock = tmp.path().join("no_such_pg_sock");
    let fail_out = clean_pg_cmd()
        .env(
            "IMP_POSTGRES_URL",
            format!(
                "postgresql://u:envsecret_xyz@/app?host={}",
                missing_sock.display()
            ),
        )
        .args([
            "mirror",
            "--source-store",
            &db_path.display().to_string(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!fail_out.status.success());
    assert!(fail_out.stdout.is_empty());
    let fail_err = String::from_utf8_lossy(&fail_out.stderr);
    assert!(
        !fail_err.contains("envsecret_xyz"),
        "leaked env pw: {fail_err}"
    );

    // 5. Live CLI --json round-trip when IMP_TEST_POSTGRES_URL is set.
    if HAS_POSTGRES_CLIENT {
        if let Ok(live_url) = std::env::var("IMP_TEST_POSTGRES_URL") {
            let live_url = live_url.trim().to_string();
            if !live_url.is_empty() {
                let src = open_isolated_sqlite(&db_path);
                src.commit_as(
                    &Caller::new("human:owner"),
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("cli-n1".into()),
                        tags: vec!["note".into()],
                        owner: "human:owner".into(),
                        body: json!({"ok": true}),
                    }],
                )
                .unwrap();
                drop(src);
                let schema = format!("imp_t_cli_{}", std::process::id());
                let dry = clean_pg_cmd()
                    .env("IMP_POSTGRES_URL", &live_url)
                    .env("IMP_STORE_BIN", store_bin())
                    .args([
                        "mirror",
                        "--source-store",
                        &db_path.display().to_string(),
                        "--schema",
                        &schema,
                        "--dry-run",
                        "--json",
                    ])
                    .output()
                    .unwrap();
                assert!(
                    !dry.status.success(),
                    "dry-run !parity_ok must exit non-zero"
                );
                let dry_rep: MirrorReport =
                    serde_json::from_slice(&dry.stdout).expect("pure JSON stdout");
                assert!(!dry_rep.parity_ok && dry_rep.dry_run);

                let ok = clean_pg_cmd()
                    .env("IMP_POSTGRES_URL", &live_url)
                    .env("IMP_STORE_BIN", store_bin())
                    .args([
                        "mirror",
                        "--source-store",
                        &db_path.display().to_string(),
                        "--schema",
                        &schema,
                        "--json",
                    ])
                    .output()
                    .unwrap();
                assert!(
                    ok.status.success(),
                    "stderr: {}",
                    String::from_utf8_lossy(&ok.stderr)
                );
                let ok_rep: MirrorReport =
                    serde_json::from_slice(&ok.stdout).expect("pure JSON stdout");
                assert!(ok_rep.parity_ok && ok_rep.mirrored_nodes == 1);
                assert!(String::from_utf8_lossy(&ok.stderr).contains("[mirror]"));
            }
        }
    }
}

#[test]
fn mirror_bumps_table_revs_on_insert_update_delete_and_skips_noop_and_dry_run() {
    fn run_case(dst: &PostgresBackend, label: &str) {
        let src = MemoryBackend::new();
        let active_spec = TableSpec {
            name: "mir_rev_kv".into(),
            primary_key: "id".into(),
            columns: vec![
                ColSpec::new("id", ColType::Text),
                ColSpec::new("val", ColType::Text),
            ],
            indexes: Vec::new(),
            versioned: false,
        };
        let empty_spec = TableSpec {
            name: "mir_rev_empty".into(),
            primary_key: "id".into(),
            columns: vec![ColSpec::new("id", ColType::Text)],
            indexes: Vec::new(),
            versioned: false,
        };
        src.ensure_table_spec(&active_spec).unwrap();
        src.ensure_table_spec(&empty_spec).unwrap();
        src.commit(
            &[],
            &[
                CommitOp::TablePut {
                    table: "mir_rev_kv".into(),
                    pk: SqlVal::Text("k1".into()),
                    values: BTreeMap::from([
                        ("id".into(), SqlVal::Text("k1".into())),
                        ("val".into(), SqlVal::Text("v1".into())),
                    ]),
                    actor: "human:alice".into(),
                    silent: true,
                },
                CommitOp::TablePut {
                    table: "mir_rev_kv".into(),
                    pk: SqlVal::Text("k2".into()),
                    values: BTreeMap::from([
                        ("id".into(), SqlVal::Text("k2".into())),
                        ("val".into(), SqlVal::Text("v2".into())),
                    ]),
                    actor: "human:alice".into(),
                    silent: true,
                },
            ],
        )
        .unwrap();

        let probe = vec!["mir_rev_kv".to_string(), "mir_rev_empty".to_string()];
        let dry_opts = MirrorOptions {
            dry_run: true,
            ..Default::default()
        };
        let _ = mirror_store_backend_to_postgres(&src, dst, &dry_opts).unwrap();
        assert_eq!(
            dst.table_revs(&probe).unwrap(),
            Some(BTreeMap::new()),
            "{label}: dry-run must not create tables or revs"
        );

        let opts = MirrorOptions {
            batch_size: 16,
            ..Default::default()
        };
        let r1 = mirror_store_backend_to_postgres(&src, dst, &opts).unwrap();
        assert!(r1.parity_ok, "{label}: {r1:?}");
        assert_eq!(
            dst.table_revs(&probe).unwrap(),
            Some(BTreeMap::from([
                ("mir_rev_kv".into(), 1),
                ("mir_rev_empty".into(), 0),
            ])),
            "{label}: initial mirror bumps populated table once per flush and keeps empty at 0"
        );

        // No-op re-mirror leaves revisions unchanged.
        let r2 = mirror_store_backend_to_postgres(&src, dst, &opts).unwrap();
        assert!(r2.parity_ok, "{label}: {r2:?}");
        assert_eq!(
            dst.table_revs(&probe).unwrap(),
            Some(BTreeMap::from([
                ("mir_rev_kv".into(), 1),
                ("mir_rev_empty".into(), 0),
            ])),
            "{label}: unchanged re-mirror keeps revs"
        );

        // Silent update: dry-run keeps rev 1, real mirror bumps to 2.
        src.commit(
            &[],
            &[CommitOp::TablePatch {
                table: "mir_rev_kv".into(),
                pk: SqlVal::Text("k1".into()),
                fields: BTreeMap::from([("val".into(), SqlVal::Text("v1b".into()))]),
                actor: "human:alice".into(),
                silent: true,
            }],
        )
        .unwrap();
        let _ = mirror_store_backend_to_postgres(&src, dst, &dry_opts).unwrap();
        assert_eq!(dst.table_revs(&probe).unwrap().unwrap()["mir_rev_kv"], 1);
        let r3 = mirror_store_backend_to_postgres(&src, dst, &opts).unwrap();
        assert!(r3.parity_ok, "{label}: {r3:?}");
        assert_eq!(dst.table_revs(&probe).unwrap().unwrap()["mir_rev_kv"], 2);

        // Silent delete: mirror bumps to 3.
        src.commit(
            &[],
            &[CommitOp::TableDelete {
                table: "mir_rev_kv".into(),
                pk: SqlVal::Text("k2".into()),
                actor: "human:alice".into(),
                silent: true,
            }],
        )
        .unwrap();
        let r4 = mirror_store_backend_to_postgres(&src, dst, &opts).unwrap();
        assert!(r4.parity_ok, "{label}: {r4:?}");
        assert_eq!(
            dst.table_revs(&probe).unwrap(),
            Some(BTreeMap::from([
                ("mir_rev_kv".into(), 3),
                ("mir_rev_empty".into(), 0),
            ])),
            "{label}: silent delete mirror bumps rev"
        );
    }

    let drv = Arc::new(FakePgDriver::new());
    let (_st, fake_dst) = open_fake_store(drv, "postgres://imp@127.0.0.1:5432/app?scope=mir_rev");
    run_case(&fake_dst, "fake");

    if let Some((_st, live_dst)) = open_live_store_if_configured("mirror_table_revs") {
        run_case(&live_dst, "live");
    }
}

#[test]
fn mirror_filters_and_purges_orphaned_node_tag_index_rows() {
    use impromptu_postgres_store::{PgIsolation, PgValue};
    use impromptu_store::{ExportTagCursor, NodeTagEntry, StoreExportRequest, StoreExportResult};

    /// Wraps a `StoreBackend` and injects orphaned `node_tag_index` rows (pointing to soft-deleted
    /// or absent nodes) into `store/export` responses, simulating an unfiltered SQLite export.
    struct OrphanInjectingSource {
        inner: Arc<dyn StoreBackend>,
        extra_tags: Vec<NodeTagEntry>,
    }

    impl StoreBackend for OrphanInjectingSource {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn commit(
            &self,
            preconditions: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.inner.commit(preconditions, ops)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn file_action(
            &self,
            path: &str,
            action: StoreFileAction,
        ) -> Result<StoreFileResult, String> {
            self.inner.file_action(path, action)
        }
        fn export(&self, req: StoreExportRequest) -> Result<StoreExportResult, String> {
            match req {
                StoreExportRequest::Manifest { include_blobs } => {
                    let mut res = self
                        .inner
                        .export(StoreExportRequest::Manifest { include_blobs })?;
                    if let StoreExportResult::Manifest(ref mut m) = res {
                        m.node_tag_entries = m
                            .node_tag_entries
                            .saturating_add(self.extra_tags.len() as u64);
                    }
                    Ok(res)
                }
                StoreExportRequest::NodeTagEntries { after, limit } => {
                    // Merge real + injected entries in exact `(tag, node_id)` order with paging.
                    let mut all = Vec::new();
                    let mut cur: Option<ExportTagCursor> = None;
                    loop {
                        let StoreExportResult::NodeTagEntries { rows, next_cursor } =
                            self.inner.export(StoreExportRequest::NodeTagEntries {
                                after: cur,
                                limit: Some(1000),
                            })?
                        else {
                            panic!("expected NodeTagEntries");
                        };
                        all.extend(rows);
                        match next_cursor {
                            Some(nc) => cur = Some(nc),
                            None => break,
                        }
                    }
                    all.extend(self.extra_tags.iter().cloned());
                    all.sort_by(|a, b| (&a.tag, &a.node_id).cmp(&(&b.tag, &b.node_id)));
                    let filtered: Vec<NodeTagEntry> = all
                        .into_iter()
                        .filter(|e| {
                            after
                                .as_ref()
                                .is_none_or(|c| (&e.tag, &e.node_id) > (&c.tag, &c.node_id))
                        })
                        .collect();
                    let cap = limit.unwrap_or(500).max(1);
                    let has_more = filtered.len() > cap;
                    let page: Vec<NodeTagEntry> = filtered.into_iter().take(cap).collect();
                    let next_cursor = has_more
                        .then(|| {
                            page.last().map(|e| ExportTagCursor {
                                tag: e.tag.clone(),
                                node_id: e.node_id.clone(),
                            })
                        })
                        .flatten();
                    Ok(StoreExportResult::NodeTagEntries {
                        rows: page,
                        next_cursor,
                    })
                }
                other => self.inner.export(other),
            }
        }
    }

    fn run_case(
        dst_store: &Store,
        dst: &PostgresBackend,
        raw_driver: Arc<dyn impromptu_postgres_store::PgDriver>,
        label: &str,
    ) {
        let mem = Arc::new(MemoryBackend::new());
        let src_store = Store::from_backend(mem.clone());
        src_store
            .commit(
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("live-1".into()),
                        tags: vec!["z_live".into(), "channel:main".into()],
                        owner: "human:alice".into(),
                        body: json!({"ok": true}),
                    },
                    CommitOp::PutNode {
                        id: Some("live-2".into()),
                        tags: vec!["z_other".into()],
                        owner: "human:alice".into(),
                        body: json!({"ok": 2}),
                    },
                    CommitOp::PutNode {
                        id: Some("del-1".into()),
                        tags: vec!["channel:main".into()],
                        owner: "human:alice".into(),
                        body: json!({"gone": true}),
                    },
                ],
            )
            .unwrap();
        src_store
            .commit(
                &[],
                &[CommitOp::DeleteNode {
                    id: "del-1".into(),
                    actor: "human:alice".into(),
                }],
            )
            .unwrap();

        // Inject 3 orphan entries sorted BEFORE the live entries (`a_orphan*`) so with
        // `batch_size = 2` the first exported page is 100% orphans (verifying cursor loop).
        let source = OrphanInjectingSource {
            inner: mem,
            extra_tags: vec![
                NodeTagEntry {
                    tag: "a_orphan_1".into(),
                    node_id: "del-1".into(),
                    source: "human:alice".into(),
                    created_at: 10,
                },
                NodeTagEntry {
                    tag: "a_orphan_2".into(),
                    node_id: "never-existed".into(),
                    source: "human:alice".into(),
                    created_at: 11,
                },
                NodeTagEntry {
                    tag: "channel:main".into(),
                    node_id: "del-1".into(),
                    source: "human:alice".into(),
                    created_at: 12,
                },
            ],
        };

        // Pre-seed a stale orphan row directly into target `node_tag_index` to verify purge too.
        let schema = dst.pg_schema().to_string();
        let scope = dst.scope().to_string();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let mut tx = raw_driver
                .begin_tx(PgIsolation::ReadCommitted)
                .await
                .unwrap();
            tx.execute(
                &format!(
                    "INSERT INTO \"{schema}\".\"node_tag_index\" \
                     (scope, tag, node_id, source, created_at) VALUES ($1, $2, $3, $4, $5)"
                ),
                &[
                    PgValue::text(scope),
                    PgValue::text("a_orphan_preexisting"),
                    PgValue::text("ghost-node"),
                    PgValue::text("legacy"),
                    PgValue::int64(1),
                ],
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
        });

        let opts = MirrorOptions {
            batch_size: 2,
            ..Default::default()
        };
        let rep = mirror_store_backend_to_postgres(&source, dst, &opts).unwrap();
        assert!(
            rep.parity_ok,
            "{label}: mirror with orphans must reach parity: {rep:#?}"
        );
        assert_eq!(
            rep.mirrored_node_tag_entries, 3,
            "{label}: only 3 live tag rows kept"
        );
        assert_eq!(
            rep.deleted_node_tag_entries, 1,
            "{label}: pre-existing orphan purged"
        );

        // Verify neither NodeTagEntries nor TagCounts returns any soft-deleted/absent node.
        let StoreReadResult::NodeTagEntries(all_entries) = dst_store
            .read(StoreRead::NodeTagEntries {
                id: None,
                tag: None,
                before_ts: None,
                before_id: None,
                limit: Some(100),
            })
            .unwrap()
        else {
            panic!("expected NodeTagEntries");
        };
        assert_eq!(all_entries.len(), 3, "{label}: {all_entries:?}");
        assert!(all_entries
            .iter()
            .all(|e| e.node_id == "live-1" || e.node_id == "live-2"));

        let StoreReadResult::TagCounts(counts) = dst_store
            .read(StoreRead::TagCounts { prefix: None })
            .unwrap()
        else {
            panic!("expected TagCounts");
        };
        let count_map: BTreeMap<String, usize> =
            counts.into_iter().map(|c| (c.tag, c.count)).collect();
        assert_eq!(
            count_map,
            BTreeMap::from([
                ("channel:main".into(), 1),
                ("z_live".into(), 1),
                ("z_other".into(), 1),
            ]),
            "{label}: TagCounts must exclude all orphaned/deleted rows"
        );

        // Clean re-mirror (dry-run and real) stays in parity with 0 deltas.
        let dry = mirror_store_backend_to_postgres(
            &source,
            dst,
            &MirrorOptions {
                dry_run: true,
                batch_size: 2,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            dry.parity_ok,
            "{label}: clean dry-run must report parity_ok: {dry:#?}"
        );
        assert_eq!(dry.delta_node_tag_entries, 0);
        assert_eq!(dry.deleted_node_tag_entries, 0);

        let inc = mirror_store_backend_to_postgres(&source, dst, &opts).unwrap();
        assert!(
            inc.parity_ok,
            "{label}: incremental re-mirror parity: {inc:#?}"
        );
        assert_eq!(inc.delta_node_tag_entries, 0);
        assert_eq!(inc.deleted_node_tag_entries, 0);
    }

    let drv = Arc::new(FakePgDriver::new());
    let (fake_st, fake_dst) = open_fake_store(
        drv.clone(),
        "postgres://imp@127.0.0.1:5432/app?scope=mir_orphan",
    );
    run_case(&fake_st, &fake_dst, drv, "fake");

    #[cfg(feature = "postgres-client")]
    if let Some((live_st, live_dst)) = open_live_store_if_configured("mirror_orphan_tags") {
        let raw = Arc::new(
            impromptu_postgres_store::TokioPostgresDriver::new(live_dst.config().clone()).unwrap(),
        );
        run_case(&live_st, &live_dst, raw, "live");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mirror_sqlite_to_postgres_runs_and_drops_cleanly_inside_tokio_runtime() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("async_src.db");
    let src_path = db_path.clone();
    tokio::task::spawn_blocking(move || {
        let src = open_isolated_sqlite(&src_path);
        src.commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("async-n1".into()),
                tags: vec!["item".into()],
                owner: "human:owner".into(),
                body: serde_json::json!({"ok": true}),
            }],
        )
        .unwrap();
    })
    .await
    .unwrap();

    let (_st, dst) = support::open_fake_store(
        Arc::new(support::FakePgDriver::new()),
        "postgres://imp@127.0.0.1:5432/app?scope=async_mir",
    );
    // Directly invoke from an async worker task (exercises StdioStoreClient connect Ok + Err,
    // calls, and Drop runtime teardown without panicking on a Tokio worker thread).
    assert!(
        mirror_sqlite_to_postgres_with_bin(
            &db_path,
            &tmp.path().join("nonexistent-impromptu-store"),
            &dst,
            &MirrorOptions::default(),
        )
        .is_err(),
        "failed connect_stdio inside tokio task must return Err without runtime-drop panic"
    );
    let report = mirror_sqlite_to_postgres_with_bin(
        &db_path,
        &store_bin(),
        &dst,
        &MirrorOptions::default(),
    )
    .expect("mirror inside tokio task");
    assert!(report.parity_ok, "{report:?}");
    assert_eq!(report.mirrored_nodes, 1);
}
