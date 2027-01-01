//! Full `StoreBackend` parity, atomic CAS + monotonic `events.seq`, typed ORM (`store_table!`),
//! `GraphSchemaRegistry` + `ProtectedWrites`, idempotent `client_op_id` dedupe, multi-tenant
//! `scope` isolation, and transient `40001`/`40P01` retry tests for `PostgresBackend`.
//!
//! Always runs hermetically (zero network / external binaries, Forge-safe) and automatically runs
//! the identical parity suite against a real live PostgreSQL instance whenever
//! `IMP_TEST_POSTGRES_URL` is exported.

mod support;

use impromptu_postgres_store::{PostgresBackend, POSTGRES_SCHEMA_VERSION};
use impromptu_store::{
    store_table, Caller, ColSpec, ColType, CommitError, CommitMeta, CommitOp, EdgeKind, EdgeSchema,
    Filter, Handle, IndexSpec, NodeKind, NodePutReq, NodeQuery, NodeSchema, OrderBy, Precondition,
    ProtectedWrites, SqlVal, Store, StoreBackend, StoreRead, StoreReadResult, StoreRecord,
    TableQuery, TableSpec, TypedEdge, TypedNode,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Barrier};
use std::thread;
use support::{open_fake_store, open_live_store_if_configured, FakePgDriver};

store_table! {
    struct QuotaRow {
        table: "quota_ledger",
        pk: bucket_id,
        versioned: true,
        columns: {
            bucket_id: Text,
            provider: Text,
            remaining: Int,
            ratio: Real,
            active: Bool,
            note: Option<Text>,
            meta: Json,
        },
        indexes: [
            idx_quota_provider(provider),
        ],
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
struct TicketNode {
    title: String,
    priority: u32,
}

impl TypedNode for TicketNode {
    const KIND: &'static str = "ticket";
    fn schema() -> NodeSchema {
        NodeSchema::new(NodeKind::new(Self::KIND).unwrap())
            .with_required_fields(["title", "priority"])
    }
}

struct DependsOnEdge;

impl TypedEdge for DependsOnEdge {
    const KIND: &'static str = "depends_on";
    fn schema() -> EdgeSchema {
        let tk = NodeKind::new(TicketNode::KIND).unwrap();
        EdgeSchema::new(EdgeKind::new(Self::KIND).unwrap(), [tk.clone()], [tk])
    }
}

fn exercise_full_parity_suite(store: &Store, backend: &PostgresBackend) {
    let alice = Caller::new("human:alice");
    let worker = Caller::new("agent:worker1");

    // 1. Idempotent migrations + initial SyncMeta (`migrate()` returns current `head_seq`).
    assert_eq!(backend.migrate().unwrap(), 0);
    assert_eq!(backend.migrate().unwrap(), 0);
    let meta0 = store.sync_meta().unwrap();
    assert!(!meta0.store_uid.is_empty());
    assert_eq!(meta0.schema_version, POSTGRES_SCHEMA_VERSION);
    assert_eq!(meta0.head_seq, 0);
    assert_eq!(store.head_seq().unwrap(), 0);

    // 2. Nodes CRUD, RFC 7396 patch, tag normalization/index/keyset pagination, JSONB @>, and CAS.
    let n1 = store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("doc-1".into()),
                tags: vec!["Doc".into(), "lang:rust".into(), "doc".into()],
                body: json!({"title": "Postgres Store", "meta": {"tier": 1, "oss": true}}),
                expected_version: Some(0),
            },
        )
        .unwrap();
    assert_eq!(n1.id, "doc-1");
    assert_eq!(n1.version, 1);
    assert_eq!(n1.owner, "human:alice");
    assert_eq!(n1.tags, vec!["doc", "lang:rust"]);

    // Create-only CAS (`expected_version: Some(0)`) rejects duplicate live IDs fail-closed.
    assert!(
        store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some("doc-1".into()),
                    tags: vec!["doc".into()],
                    body: json!({"title": "clobber"}),
                    expected_version: Some(0),
                },
            )
            .is_err(),
        "Some(0) CAS on existing live node must conflict"
    );

    // Version-matched CAS update succeeds; stale CAS fails without mutating body or version.
    let n1_v2 = store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("doc-1".into()),
                tags: vec!["doc".into(), "lang:rust".into(), "verified".into()],
                body: json!({"title": "Postgres Store v2", "meta": {"tier": 1, "oss": true}, "drop_me": 1}),
                expected_version: Some(1),
            },
        )
        .unwrap();
    assert_eq!(n1_v2.version, 2);
    assert!(store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("doc-1".into()),
                tags: vec!["doc".into()],
                body: json!({"title": "stale"}),
                expected_version: Some(1),
            },
        )
        .is_err());

    // Partial RFC 7396 merge patch preserves sibling fields and removes null keys.
    let n1_v3 = store
        .node_patch(
            &alice,
            "doc-1",
            json!({"meta": {"tier": 2}, "drop_me": null}),
            Some(2),
        )
        .unwrap();
    assert_eq!(n1_v3.version, 3);
    assert_eq!(
        n1_v3.body,
        json!({"title": "Postgres Store v2", "meta": {"tier": 2, "oss": true}})
    );

    // Tag add/remove & tag counts / keyset tag-feed entries.
    let n2 = store
        .node_put(
            &worker,
            NodePutReq {
                id: Some("doc-2".into()),
                tags: vec!["doc".into(), "lang:sql".into(), "draft".into()],
                body: json!({"title": "DDL Migrations", "meta": {"tier": 1, "oss": true}}),
                expected_version: Some(0),
            },
        )
        .unwrap();
    assert_eq!(n2.version, 1);
    let tagged = store
        .node_add_tags(
            &worker,
            "doc-2",
            vec![String::from("lang:postgres")],
            Some(1),
        )
        .unwrap();
    assert!(tagged.tags.contains(&"lang:postgres".to_string()));

    let all_docs = store
        .node_query(NodeQuery {
            tags: vec!["doc".into()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(all_docs.len(), 2);

    let filtered = store
        .node_query(NodeQuery {
            tags: vec!["doc".into()],
            any_tags: vec!["lang:rust".into(), "lang:sql".into()],
            exclude_tags: vec!["draft".into()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].id, "doc-1");

    // Native PostgreSQL JSONB `@>` containment query (backed by GIN `jsonb_path_ops`).
    let tier2 = backend
        .query_nodes_jsonb_contains(
            &json!({"meta": {"tier": 2, "oss": true}}),
            &[String::from("doc")],
            Some(10),
        )
        .unwrap();
    assert_eq!(tier2.len(), 1);
    assert_eq!(tier2[0].id, "doc-1");

    let lang_counts = store.tag_counts(Some("lang:")).unwrap();
    let lang_names: Vec<&str> = lang_counts.iter().map(|c| c.tag.as_str()).collect();
    assert_eq!(lang_names, vec!["lang:postgres", "lang:rust", "lang:sql"]);

    let feed_p1 = store.tag_entries_page("doc", None, None, Some(1)).unwrap();
    assert_eq!(feed_p1.len(), 1);
    let feed_p2 = store
        .tag_entries_page(
            "doc",
            Some(feed_p1[0].created_at),
            Some(&feed_p1[0].node_id),
            Some(10),
        )
        .unwrap();
    assert_eq!(feed_p2.len(), 1);
    assert_ne!(feed_p1[0].node_id, feed_p2[0].node_id);

    // Tombstone delete + `Some(0)` CAS re-creation increments version monotonically past tombstone.
    let tmp = store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("ephemeral".into()),
                tags: vec!["scratch".into()],
                body: json!({"gen": 1}),
                expected_version: Some(0),
            },
        )
        .unwrap();
    assert_eq!(tmp.version, 1);
    assert!(store.node_delete(&alice, "ephemeral", Some(1)).unwrap());
    assert!(store.node_get("ephemeral").unwrap().is_none());
    let recreated = store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("ephemeral".into()),
                tags: vec!["scratch".into()],
                body: json!({"gen": 2}),
                expected_version: Some(0),
            },
        )
        .unwrap();
    assert_eq!(recreated.version, 3, "tombstone(v2) -> recreated(v3)");

    // 3. Edges (put, filter by kind, delete).
    let dst_doc2 = Handle::Node("doc-2".into());
    let edge = store
        .edge_put_kind(&alice, "doc-1", &dst_doc2, "cites")
        .unwrap();
    assert_eq!(edge.kind, "cites");
    let edges = store
        .edge_list_by_kind(Some("doc-1"), None, Some("cites"))
        .unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].dst, "node:doc-2");
    assert!(store
        .edge_delete_kind(&alice, "doc-1", &dst_doc2, "cites")
        .unwrap());
    assert!(store.edge_list(Some("doc-1"), None).unwrap().is_empty());

    // 4. Keyed Blobs (`blobs` BYTEA: write, if-absent CAS, read, exists, delete).
    let payload = b"\x00\x01binary-postgres-blob-\xff".to_vec();
    let (written, sz) = store.file_write("artifacts/a.bin", &payload, true).unwrap();
    assert!(written);
    assert_eq!(sz, payload.len() as u64);
    assert!(store.file_exists("artifacts/a.bin").unwrap());
    assert_eq!(
        store.file_read("artifacts/a.bin").unwrap(),
        Some(payload.clone())
    );
    let (written_again, _) = store
        .file_write("artifacts/a.bin", b"other", false)
        .unwrap();
    assert!(
        !written_again,
        "overwrite=false must keep existing blob intact"
    );
    assert_eq!(store.file_read("artifacts/a.bin").unwrap(), Some(payload));
    assert!(store.file_delete("artifacts/a.bin").unwrap());
    assert!(!store.file_exists("artifacts/a.bin").unwrap());

    // 5. Typed ORM (`store_table!`) + `Precondition::TableVersion` CAS + additive schema evolution
    //    + secondary UNIQUE index enforcement + full filter/order query coverage.
    store.ensure_table(&QuotaRow::SCHEMA).unwrap();
    let v1 = store
        .table_put(
            &alice,
            &QuotaRow {
                bucket_id: "claude-opus".into(),
                provider: "anthropic".into(),
                remaining: 900,
                ratio: 0.9,
                active: true,
                note: Some("healthy".into()),
                meta: json!({"tier": "pro"}),
            },
            Some(0),
            false,
        )
        .unwrap();
    assert_eq!(v1.version, 1);

    // Duplicate `Some(0)` insert fails closed; `Some(1)` CAS increments to version 2.
    assert!(store
        .table_put(
            &alice,
            &QuotaRow {
                bucket_id: "claude-opus".into(),
                provider: "anthropic".into(),
                remaining: 100,
                ratio: 0.1,
                active: true,
                note: None,
                meta: json!({}),
            },
            Some(0),
            false,
        )
        .is_err());

    let v2 = store
        .table_put(
            &alice,
            &QuotaRow {
                bucket_id: "claude-opus".into(),
                provider: "anthropic".into(),
                remaining: 750,
                ratio: 0.75,
                active: true,
                note: None,
                meta: json!({"tier": "pro", "window_m": 60}),
            },
            Some(1),
            false,
        )
        .unwrap();
    assert_eq!(v2.version, 2);

    let fetched = store
        .table_get_versioned::<QuotaRow>("claude-opus")
        .unwrap()
        .expect("row present");
    assert_eq!(fetched.version, 2);
    assert_eq!(fetched.record.remaining, 750);
    assert!((fetched.record.ratio - 0.75).abs() < 1e-9);
    assert_eq!(fetched.record.note, None);
    assert_eq!(fetched.record.meta, json!({"tier": "pro", "window_m": 60}));

    // Insert additional rows and verify filters (In, Gt, IsNull) & OrderBy.
    for (id, prov, rem, note) in [
        ("gemini-pro", "google", 1200_i64, Some("primary")),
        ("gemini-flash", "google", 4000_i64, None),
        ("gpt-5", "openai", 200_i64, Some("low")),
    ] {
        store
            .table_put(
                &alice,
                &QuotaRow {
                    bucket_id: id.into(),
                    provider: prov.into(),
                    remaining: rem,
                    ratio: (rem as f64) / 5000.0,
                    active: rem >= 500,
                    note: note.map(str::to_string),
                    meta: json!({"id": id}),
                },
                Some(0),
                false,
            )
            .unwrap();
    }

    let high_rows = store
        .try_table_query::<QuotaRow>(TableQuery {
            filters: vec![
                Filter::is_in("provider", ["google", "anthropic"]),
                Filter::gt("remaining", 800_i64),
            ],
            order_by: vec![OrderBy::desc("remaining")],
            limit: Some(10),
        })
        .unwrap();
    let high_ids: Vec<&str> = high_rows.iter().map(|r| r.bucket_id.as_str()).collect();
    assert_eq!(high_ids, vec!["gemini-flash", "gemini-pro"]);

    let null_notes = store
        .try_table_query::<QuotaRow>(TableQuery {
            filters: vec![Filter::is_null("note")],
            order_by: vec![OrderBy::asc("bucket_id")],
            limit: Some(10),
        })
        .unwrap();
    let null_ids: Vec<&str> = null_notes.iter().map(|r| r.bucket_id.as_str()).collect();
    assert_eq!(null_ids, vec!["claude-opus", "gemini-flash"]);

    // Atomic multi-op transaction with `Precondition::TableVersion`: a failing precondition must
    // roll back the ENTIRE commit (zero partial node/event/table writes!).
    let head_before_abort = store.head_seq().unwrap();
    let aborted = backend.commit_with_meta(
        &alice.principal,
        &[Precondition::TableVersion {
            table: "quota_ledger".into(),
            pk: SqlVal::Text("claude-opus".into()),
            expected: 99, // stale! actual is 2
        }],
        &[
            CommitOp::PutNode {
                id: Some("must-not-exist".into()),
                tags: vec!["ghost".into()],
                owner: alice.principal.clone(),
                body: json!({"partial": true}),
            },
            CommitOp::PutNode {
                id: Some("must-not-exist-2".into()),
                tags: vec!["ghost".into()],
                owner: alice.principal.clone(),
                body: json!({"partial": 2}),
            },
        ],
        &CommitMeta::default(),
    );
    match aborted {
        Err(CommitError::PreconditionFailed(msg)) => {
            assert!(msg.contains("claude-opus"), "unexpected CAS message: {msg}");
        }
        other => panic!("expected PreconditionFailed, got {other:?}"),
    }
    assert_eq!(
        store.head_seq().unwrap(),
        head_before_abort,
        "head_seq must not advance on abort"
    );
    assert!(
        store.node_get("must-not-exist").unwrap().is_none(),
        "partial PutNode must roll back on TableVersion conflict"
    );

    // Matching multi-op `Precondition::TableVersion` + `TablePatch` + `PutNode` commits atomically.
    let mut patch_fields = BTreeMap::new();
    patch_fields.insert("remaining".into(), SqlVal::Int(600));
    let atomic_pre = [Precondition::TableVersion {
        table: "quota_ledger".into(),
        pk: SqlVal::Text("claude-opus".into()),
        expected: 2,
    }];
    let atomic_ops = [
        CommitOp::TablePatch {
            table: "quota_ledger".into(),
            pk: SqlVal::Text("claude-opus".into()),
            fields: patch_fields,
            actor: alice.principal.clone(),
            silent: false,
        },
        CommitOp::PutNode {
            id: Some("audit-1".into()),
            tags: vec!["audit".into()],
            owner: alice.principal.clone(),
            body: json!({"delta": -150}),
        },
    ];
    let dedupe_meta = CommitMeta::with_client_op_id("op-atomic-1");
    let committed = backend
        .commit_with_meta(&alice.principal, &atomic_pre, &atomic_ops, &dedupe_meta)
        .unwrap();
    assert_eq!(committed.events.len(), 2);
    assert_eq!(committed.events[1].seq, committed.events[0].seq + 1);
    assert_eq!(
        store
            .table_get_versioned::<QuotaRow>("claude-opus")
            .unwrap()
            .unwrap()
            .version,
        3
    );

    // Idempotent `client_op_id` replay returns the exact original outcome without re-applying ops
    // or allocating duplicate events; reusing the same `client_op_id` with a different payload
    // fails closed with `IdempotencyConflict`.
    let replay = backend
        .commit_with_meta(&alice.principal, &atomic_pre, &atomic_ops, &dedupe_meta)
        .unwrap();
    assert_eq!(replay.head_seq, committed.head_seq);
    assert_eq!(
        store
            .table_get_versioned::<QuotaRow>("claude-opus")
            .unwrap()
            .unwrap()
            .version,
        3
    );

    let mismatch = backend.commit_with_meta(
        &alice.principal,
        &[],
        &[CommitOp::PutNode {
            id: Some("different".into()),
            tags: vec!["audit".into()],
            owner: alice.principal.clone(),
            body: json!({}),
        }],
        &dedupe_meta,
    );
    assert!(
        matches!(mismatch, Err(CommitError::IdempotencyConflict { .. })),
        "expected IdempotencyConflict, got {mismatch:?}"
    );

    // Additive ORM schema evolution + secondary UNIQUE index + TableDelete + drop_table.
    let uniq_v1 = TableSpec {
        name: "aliases".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("slug", ColType::Text),
        ],
        indexes: vec![IndexSpec::unique(
            "idx_aliases_slug_uniq",
            vec!["slug".into()],
        )],
        versioned: true,
    };
    backend.ensure_table_spec(&uniq_v1).unwrap();
    let mut r1 = BTreeMap::new();
    r1.insert("slug".into(), SqlVal::Text("primary".into()));
    backend
        .commit(
            &[Precondition::TableVersion {
                table: "aliases".into(),
                pk: SqlVal::Text("a1".into()),
                expected: 0,
            }],
            &[CommitOp::TablePut {
                table: "aliases".into(),
                pk: SqlVal::Text("a1".into()),
                values: r1,
                actor: alice.principal.clone(),
                silent: false,
            }],
        )
        .unwrap();
    let mut r2_dup = BTreeMap::new();
    r2_dup.insert("slug".into(), SqlVal::Text("primary".into()));
    let uniq_err = backend.commit(
        &[Precondition::TableVersion {
            table: "aliases".into(),
            pk: SqlVal::Text("a2".into()),
            expected: 0,
        }],
        &[CommitOp::TablePut {
            table: "aliases".into(),
            pk: SqlVal::Text("a2".into()),
            values: r2_dup,
            actor: alice.principal.clone(),
            silent: false,
        }],
    );
    assert!(
        matches!(&uniq_err, Err(CommitError::Backend(msg)) if msg.contains("UNIQUE constraint failed")),
        "secondary UNIQUE violation must match StoreBackend parity (`UNIQUE constraint failed`): {uniq_err:?}"
    );

    let mut uniq_v2 = uniq_v1.clone();
    uniq_v2.columns.push(ColSpec::new("weight", ColType::Int));
    backend.ensure_table_spec(&uniq_v2).unwrap();
    let evolved = match backend
        .read(StoreRead::TableGet {
            table: "aliases".into(),
            pk: SqlVal::Text("a1".into()),
        })
        .unwrap()
    {
        StoreReadResult::TableRow(Some(row)) => row,
        other => panic!("expected evolved aliases row, got {other:?}"),
    };
    assert_eq!(evolved.get::<i64>("weight").unwrap(), 0);
    assert!(store
        .table_delete::<QuotaRow>(&alice, "gpt-5", Some(1), false)
        .unwrap());
    assert!(backend.drop_table("aliases").unwrap());

    // 6. Verify entire `events` stream has strictly contiguous gap-free monotonic `seq` `1..=head`.
    let head = store.head_seq().unwrap();
    let all_events = store.events_since(0, Some(5000)).unwrap();
    assert_eq!(all_events.len() as u64, head);
    for (idx, ev) in all_events.iter().enumerate() {
        assert_eq!(
            ev.seq,
            (idx as u64) + 1,
            "events.seq must be strictly monotonic 1..=head"
        );
    }

    // 7. Fail-closed NUL byte rejection (never panics or corrupts state).
    assert!(store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("nul-node".into()),
                tags: vec!["doc".into()],
                body: json!({"bad": "hello\0world"}),
                expected_version: None,
            },
        )
        .is_err());
    assert_eq!(store.head_seq().unwrap(), head);
}

#[test]
fn postgres_backend_full_store_parity_hermetic_and_optional_live() {
    let driver = Arc::new(FakePgDriver::new());
    let (store, backend) = open_fake_store(
        driver.clone(),
        "postgres://imp:secret@localhost:5432/impromptu?schema=imp_test&scope=parity",
    );
    assert_eq!(backend.scope(), "parity");
    assert_eq!(backend.pg_schema(), "imp_test");
    assert!(!backend.redacted_url().contains("secret"));
    assert_eq!(driver.applied_migration_versions("imp_test"), vec![1, 2]);
    assert!(
        driver.advisory_lock_count() >= 1,
        "migrations must acquire pg_advisory_xact_lock"
    );

    exercise_full_parity_suite(&store, &backend);

    if let Some((live_store, live_backend)) = open_live_store_if_configured("parity") {
        exercise_full_parity_suite(&live_store, &live_backend);
    }
}

fn exercise_concurrent_cas_and_seq_ordering(store: &Store, backend: &Arc<PostgresBackend>) {
    let admin = Caller::new("human:admin");
    store.ensure_table(&QuotaRow::SCHEMA).unwrap();
    store
        .table_put(
            &admin,
            &QuotaRow {
                bucket_id: "contended".into(),
                provider: "anthropic".into(),
                remaining: 0,
                ratio: 1.0,
                active: true,
                note: None,
                meta: json!({}),
            },
            Some(0),
            false,
        )
        .unwrap();

    // Round 1: 12 concurrent writers all race with `Precondition::TableVersion { expected: 1 }`.
    // Exactly ONE must win (version -> 2), all 11 losers must fail closed with
    // `PreconditionFailed`, zero partial `side-effect-*` nodes may leak from losers, and
    // `events.seq` must remain strictly monotonic without duplicates.
    let contenders = 12usize;
    let barrier = Arc::new(Barrier::new(contenders));
    let mut handles = Vec::with_capacity(contenders);
    for idx in 0..contenders {
        let b = backend.clone();
        let bar = barrier.clone();
        handles.push(thread::spawn(move || {
            let actor = format!("agent:w{idx}");
            let mut fields = BTreeMap::new();
            fields.insert("remaining".into(), SqlVal::Int((idx as i64) + 100));
            bar.wait();
            b.commit_with_meta(
                &actor,
                &[Precondition::TableVersion {
                    table: "quota_ledger".into(),
                    pk: SqlVal::Text("contended".into()),
                    expected: 1,
                }],
                &[
                    CommitOp::TablePatch {
                        table: "quota_ledger".into(),
                        pk: SqlVal::Text("contended".into()),
                        fields,
                        actor: actor.clone(),
                        silent: false,
                    },
                    CommitOp::PutNode {
                        id: Some(format!("side-effect-{idx}")),
                        tags: vec!["cas_side_effect".into()],
                        owner: actor.clone(),
                        body: json!({"worker": idx}),
                    },
                ],
                &CommitMeta::default(),
            )
        }));
    }

    let mut winners = Vec::new();
    let mut conflicts = 0usize;
    for (idx, h) in handles.into_iter().enumerate() {
        match h.join().unwrap() {
            Ok(out) => winners.push((idx, out)),
            Err(CommitError::PreconditionFailed(_)) => conflicts += 1,
            Err(other) => panic!("unexpected error in contender {idx}: {other:?}"),
        }
    }
    assert_eq!(
        winners.len(),
        1,
        "exactly 1 contender may win TableVersion=1 CAS"
    );
    assert_eq!(conflicts, contenders - 1);
    let (win_idx, _) = &winners[0];

    let cur = store
        .table_get_versioned::<QuotaRow>("contended")
        .unwrap()
        .unwrap();
    assert_eq!(cur.version, 2);
    assert_eq!(cur.record.remaining, (*win_idx as i64) + 100);

    let side_effects = store
        .node_query(NodeQuery {
            tags: vec!["cas_side_effect".into()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        side_effects.len(),
        1,
        "losing CAS transactions must leave 0 partial nodes"
    );
    assert_eq!(side_effects[0].id, format!("side-effect-{win_idx}"));

    // Round 2: 8 concurrent optimistic CAS increment loops (each increments 3 times = +24 total).
    let workers = 8usize;
    let incs_per_worker = 3usize;
    let bar2 = Arc::new(Barrier::new(workers));
    let mut inc_handles = Vec::with_capacity(workers);
    for idx in 0..workers {
        let s = store.clone();
        let bar = bar2.clone();
        inc_handles.push(thread::spawn(move || {
            let caller = Caller::new(format!("agent:inc{idx}"));
            bar.wait();
            for _ in 0..incs_per_worker {
                loop {
                    let vrow = s
                        .table_get_versioned::<QuotaRow>("contended")
                        .unwrap()
                        .unwrap();
                    let mut next = vrow.record;
                    next.remaining += 1;
                    if s.table_put(&caller, &next, Some(vrow.version), false)
                        .is_ok()
                    {
                        break;
                    }
                }
            }
        }));
    }
    for h in inc_handles {
        h.join().unwrap();
    }
    let final_row = store
        .table_get_versioned::<QuotaRow>("contended")
        .unwrap()
        .unwrap();
    let total_incs = (workers * incs_per_worker) as u64;
    assert_eq!(final_row.version, 2 + total_incs);
    assert_eq!(
        final_row.record.remaining,
        (*win_idx as i64) + 100 + (total_incs as i64)
    );

    // Verify zero duplicate or out-of-order `events.seq` across all concurrent commits.
    let events = store.events_since(0, Some(5000)).unwrap();
    let mut seen = BTreeSet::new();
    let mut prev = 0u64;
    for ev in &events {
        assert!(
            ev.seq > prev,
            "non-monotonic events.seq: {} after {}",
            ev.seq,
            prev
        );
        assert!(seen.insert(ev.seq), "duplicate events.seq: {}", ev.seq);
        prev = ev.seq;
    }
    assert_eq!(prev, store.head_seq().unwrap());
}

#[test]
fn concurrent_table_version_cas_and_monotonic_events_seq() {
    let driver = Arc::new(FakePgDriver::new());
    let (store, backend) = open_fake_store(driver, "postgres://localhost/impromptu?scope=cas_race");
    exercise_concurrent_cas_and_seq_ordering(&store, &backend);

    if let Some((live_store, live_backend)) = open_live_store_if_configured("cas_race") {
        exercise_concurrent_cas_and_seq_ordering(&live_store, &live_backend);
    }
}

fn exercise_graph_schema_registry_and_protected_writes(backend: Arc<PostgresBackend>) {
    let policy_kind = NodeKind::new("policy").unwrap();
    let governs_edge = EdgeSchema::new(
        EdgeKind::new("governs").unwrap(),
        [policy_kind.clone()],
        [NodeKind::new(TicketNode::KIND).unwrap()],
    );
    let mut pw = ProtectedWrites::default();
    pw.protected_node_tags.insert("policy".into());
    pw.register_typed_node::<TicketNode>().unwrap();
    pw.register_typed_edge::<DependsOnEdge>().unwrap();
    pw.register_node_schema(NodeSchema::new(policy_kind.clone()))
        .unwrap();
    pw.register_edge_schema(governs_edge.clone()).unwrap();

    let store = Store::from_backend(backend).with_protected_writes(pw);
    store.register_typed_node::<TicketNode>().unwrap();
    store.register_typed_edge::<DependsOnEdge>().unwrap();
    store
        .register_node_schema(NodeSchema::new(policy_kind))
        .unwrap();
    store.register_edge_schema(governs_edge).unwrap();
    store.set_enforce_registered_schemas(true).unwrap();
    store.set_require_non_empty_edge_kinds(true).unwrap();

    let human = Caller::new("human:alice");
    let agent = Caller::new("agent:worker1");

    // Typed nodes validate against registered schema; unregistered kinds fail closed.
    let t1 = store
        .node_put(
            &agent,
            NodePutReq {
                id: Some("t-1".into()),
                tags: vec!["ticket".into()],
                body: json!({"title": "Build postgres_store", "priority": 1}),
                expected_version: Some(0),
            },
        )
        .unwrap();
    assert_eq!(t1.version, 1);

    let t2 = store
        .node_put(
            &agent,
            NodePutReq {
                id: Some("t-2".into()),
                tags: vec!["ticket".into()],
                body: json!({"title": "Write tests", "priority": 2}),
                expected_version: Some(0),
            },
        )
        .unwrap();
    assert_eq!(t2.version, 1);

    // Unregistered node kind rejected fail-closed.
    assert!(store
        .node_put(
            &agent,
            NodePutReq {
                id: Some("u-1".into()),
                tags: vec!["kind:unregistered_widget".into()],
                body: json!({}),
                expected_version: Some(0),
            },
        )
        .is_err());

    // Schema-invalid `ticket` body (missing `priority`) rejected fail-closed.
    assert!(store
        .node_put(
            &agent,
            NodePutReq {
                id: Some("t-bad".into()),
                tags: vec!["ticket".into()],
                body: json!({"title": "missing priority"}),
                expected_version: Some(0),
            },
        )
        .is_err());

    // Registered typed edge succeeds; unregistered or empty edge kind rejected fail-closed.
    let dst_t1 = Handle::Node("t-1".into());
    let dep_kind = EdgeKind::new(DependsOnEdge::KIND).unwrap();
    store
        .edge_put_typed(&agent, "t-2", &dst_t1, &dep_kind)
        .unwrap();
    assert!(store
        .edge_put_kind(&agent, "t-2", &dst_t1, "unregistered_rel")
        .is_err());
    assert!(store.edge_put(&agent, "t-2", &dst_t1).is_err());

    // `ProtectedWrites` denies agent write on protected `policy` tag while allowing human write.
    assert!(store
        .node_put(
            &agent,
            NodePutReq {
                id: Some("pol-1".into()),
                tags: vec!["kind:policy".into(), "policy".into()],
                body: json!({"strict": true}),
                expected_version: Some(0),
            },
        )
        .is_err());
    let pol = store
        .node_put(
            &human,
            NodePutReq {
                id: Some("pol-1".into()),
                tags: vec!["kind:policy".into(), "policy".into()],
                body: json!({"strict": true}),
                expected_version: Some(0),
            },
        )
        .unwrap();
    assert_eq!(pol.version, 1);
}

#[test]
fn graph_schema_registry_and_protected_writes_enforce_on_postgres_backend() {
    let driver = Arc::new(FakePgDriver::new());
    let (_, backend) = open_fake_store(driver, "postgres://localhost/impromptu?scope=schemas");
    exercise_graph_schema_registry_and_protected_writes(backend);

    if let Some((_, live_backend)) = open_live_store_if_configured("schemas") {
        exercise_graph_schema_registry_and_protected_writes(live_backend);
    }
}

#[test]
fn multi_tenant_scope_isolation_and_transient_40001_40p01_retry() {
    let driver = Arc::new(FakePgDriver::new());
    let (store_a, backend_a) = open_fake_store(
        driver.clone(),
        "postgres://localhost/impromptu?scope=tenant_a",
    );
    let backend_b = Arc::new(backend_a.with_scope("tenant_b").unwrap());
    let store_b = Store::from_backend(backend_b);
    let caller = Caller::new("human:alice");

    // Inject transient 40001 + 40P01 commit failures and verify automatic retry lands cleanly once.
    driver.fail_next_commits_serialization(2);
    driver.fail_next_commits_deadlock(1);
    let rollbacks_before = driver.rollbacks.load(Ordering::SeqCst);
    let node_a = store_a
        .node_put(
            &caller,
            NodePutReq {
                id: Some("shared-id".into()),
                tags: vec!["item".into()],
                body: json!({"tenant": "a"}),
                expected_version: Some(0),
            },
        )
        .unwrap();
    assert_eq!(node_a.version, 1);
    assert!(driver.rollbacks.load(Ordering::SeqCst) >= rollbacks_before + 3);

    // Tenant B sees zero nodes/events/blobs from Tenant A and can create `shared-id` at v1.
    assert!(store_b.node_get("shared-id").unwrap().is_none());
    assert_eq!(store_b.head_seq().unwrap(), 0);
    let node_b = store_b
        .node_put(
            &caller,
            NodePutReq {
                id: Some("shared-id".into()),
                tags: vec!["item".into()],
                body: json!({"tenant": "b"}),
                expected_version: Some(0),
            },
        )
        .unwrap();
    assert_eq!(node_b.version, 1);
    assert_eq!(
        store_a.node_get("shared-id").unwrap().unwrap().body,
        json!({"tenant": "a"})
    );
    assert_eq!(
        store_b.node_get("shared-id").unwrap().unwrap().body,
        json!({"tenant": "b"})
    );

    store_a.file_write("tenant/k.bin", b"alpha", true).unwrap();
    assert_eq!(store_b.file_read("tenant/k.bin").unwrap(), None);
    store_b.file_write("tenant/k.bin", b"beta", true).unwrap();
    assert_eq!(
        store_a.file_read("tenant/k.bin").unwrap(),
        Some(b"alpha".to_vec())
    );
    assert_eq!(
        store_b.file_read("tenant/k.bin").unwrap(),
        Some(b"beta".to_vec())
    );
}

#[test]
fn multi_scope_ensure_table_evolves_shared_physical_table_and_rejects_conflicts() {
    let driver = Arc::new(FakePgDriver::new());
    let (_, pg_a) = open_fake_store(driver.clone(), "postgres://localhost/imp?scope=ms_a");
    run_multi_scope_orm_evolution_suite(&pg_a);

    if let Some((_, live_backend)) = open_live_store_if_configured("multi_scope_orm") {
        run_multi_scope_orm_evolution_suite(&live_backend);
    }
}

fn table_put_cas(
    backend: &PostgresBackend,
    actor: &str,
    table: &str,
    pk: &str,
    values: BTreeMap<String, SqlVal>,
    expected: u64,
) -> Result<impromptu_store::CommitResult, CommitError> {
    backend.commit(
        &[Precondition::TableVersion {
            table: table.into(),
            pk: SqlVal::Text(pk.into()),
            expected,
        }],
        &[CommitOp::TablePut {
            table: table.into(),
            pk: SqlVal::Text(pk.into()),
            values,
            actor: actor.into(),
            silent: false,
        }],
    )
}

fn table_row_get(
    backend: &PostgresBackend,
    table: &str,
    pk: &str,
) -> Option<impromptu_store::RowData> {
    match backend
        .read(StoreRead::TableGet {
            table: table.into(),
            pk: SqlVal::Text(pk.into()),
        })
        .unwrap()
    {
        StoreReadResult::TableRow(r) => r,
        other => panic!("expected TableRow, got {other:?}"),
    }
}

fn run_multi_scope_orm_evolution_suite(seed_backend: &Arc<PostgresBackend>) {
    let actor = "human:tenant";
    let backend_a = Arc::new(seed_backend.with_scope("orm_scope_a").unwrap());
    let backend_b = Arc::new(seed_backend.with_scope("orm_scope_b").unwrap());
    let backend_c = Arc::new(seed_backend.with_scope("orm_scope_c").unwrap());

    // 1. Scope A creates v1 `(id, c1)`; Scope B creates additive superset v2 `(id, c1, c2, c3)` +
    //    index on `c2`. Both scopes insert & read cleanly without `42703` or `23502`.
    let v1 = TableSpec {
        name: "shared_widgets".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("c1", ColType::Text),
        ],
        indexes: vec![],
        versioned: true,
    };
    let v2 = TableSpec {
        name: "shared_widgets".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("c1", ColType::Text),
            ColSpec::new("c2", ColType::Text),
            ColSpec::nullable("c3", ColType::Int),
        ],
        indexes: vec![IndexSpec::new("idx_shared_widgets_c2", vec!["c2".into()])],
        versioned: true,
    };

    backend_a.ensure_table_spec(&v1).unwrap();
    table_put_cas(
        &backend_a,
        actor,
        &v1.name,
        "r1",
        BTreeMap::from([("c1".into(), SqlVal::Text("a-one".into()))]),
        0,
    )
    .unwrap();

    backend_b.ensure_table_spec(&v2).unwrap();
    table_put_cas(
        &backend_b,
        actor,
        &v2.name,
        "r1",
        BTreeMap::from([
            ("c1".into(), SqlVal::Text("b-one".into())),
            ("c2".into(), SqlVal::Text("b-two".into())),
            ("c3".into(), SqlVal::Int(77)),
        ]),
        0,
    )
    .unwrap();
    // Scope A remains at v1 and continues inserting without `c2`/`c3`.
    table_put_cas(
        &backend_a,
        actor,
        &v1.name,
        "r2",
        BTreeMap::from([("c1".into(), SqlVal::Text("a-two".into()))]),
        0,
    )
    .unwrap();

    let row_b = table_row_get(&backend_b, &v2.name, "r1").unwrap();
    assert_eq!(row_b.columns.get("c2"), Some(&SqlVal::Text("b-two".into())));
    assert_eq!(row_b.columns.get("c3"), Some(&SqlVal::Int(77)));
    let row_a = table_row_get(&backend_a, &v1.name, "r1").unwrap();
    assert_eq!(row_a.columns.get("c1"), Some(&SqlVal::Text("a-one".into())));
    assert!(!row_a.columns.contains_key("c2"));

    // 2. Reverse order: Scope B registers superset first (`NOT NULL` extra columns `c2`, `n`),
    //    then Scope A registers subset `(id, c1)` and inserts multiple rows without `23502`, while
    //    Scope B still rejects missing `c2` via per-scope NOT NULL validation.
    let rev_v2 = TableSpec {
        name: "shared_reverse".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("c1", ColType::Text),
            ColSpec::new("c2", ColType::Text),
            ColSpec::new("n", ColType::Int),
        ],
        indexes: vec![],
        versioned: true,
    };
    let rev_v1 = TableSpec {
        name: "shared_reverse".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("c1", ColType::Text),
        ],
        indexes: vec![],
        versioned: true,
    };
    backend_b.ensure_table_spec(&rev_v2).unwrap();
    assert!(matches!(
        table_put_cas(
            &backend_b,
            actor,
            &rev_v2.name,
            "bad",
            BTreeMap::from([("c1".into(), SqlVal::Text("missing-c2".into()))]),
            0,
        ),
        Err(CommitError::Validation(_))
    ));
    backend_a.ensure_table_spec(&rev_v1).unwrap();
    for id in ["sub-1", "sub-2"] {
        table_put_cas(
            &backend_a,
            actor,
            &rev_v1.name,
            id,
            BTreeMap::from([("c1".into(), SqlVal::Text(format!("val-{id}")))]),
            0,
        )
        .unwrap();
    }
    assert_eq!(
        table_row_get(&backend_a, &rev_v1.name, "sub-2")
            .unwrap()
            .columns
            .get("c1"),
        Some(&SqlVal::Text("val-sub-2".into()))
    );

    // 3. Incompatible sibling declarations fail closed (column type, nullability, PK, versioned,
    //    conflicting index definition, and unique index over missing NOT NULL column).
    let bad_col_ty = TableSpec {
        name: "shared_widgets".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("c1", ColType::Int),
        ],
        indexes: vec![],
        versioned: true,
    };
    assert!(backend_c.ensure_table_spec(&bad_col_ty).is_err());

    let bad_nullable = TableSpec {
        name: "shared_widgets".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::nullable("c1", ColType::Text),
        ],
        indexes: vec![],
        versioned: true,
    };
    assert!(backend_c.ensure_table_spec(&bad_nullable).is_err());

    let bad_pk = TableSpec {
        name: "shared_widgets".into(),
        primary_key: "other_pk".into(),
        columns: vec![
            ColSpec::new("other_pk", ColType::Text),
            ColSpec::new("c1", ColType::Text),
        ],
        indexes: vec![],
        versioned: true,
    };
    assert!(backend_c.ensure_table_spec(&bad_pk).is_err());

    let mut bad_versioned = v1.clone();
    bad_versioned.versioned = false;
    assert!(backend_c.ensure_table_spec(&bad_versioned).is_err());

    let mut bad_idx = v2.clone();
    bad_idx.indexes = vec![IndexSpec::new("idx_shared_widgets_c2", vec!["c1".into()])];
    assert!(backend_c.ensure_table_spec(&bad_idx).is_err());

    let mut bad_uniq_missing = v2.clone();
    bad_uniq_missing.indexes = vec![IndexSpec::unique(
        "uniq_shared_widgets_c2",
        vec!["c2".into()],
    )];
    assert!(backend_c.ensure_table_spec(&bad_uniq_missing).is_err());
}

#[test]
fn peer_schema_evolution_is_visible_to_try_read_table_spec_and_with_scope_drop_keeps_pool_live() {
    use impromptu_postgres_store::PostgresConfig;

    // Hermetic driver with strict close enforcement (post-close ops fail with ConnectionClosed).
    let driver = Arc::new(FakePgDriver::new());
    driver.arm_close_enforcement();
    let cfg = PostgresConfig::parse("postgres://localhost/imp?scope=peer_sync").unwrap();
    let client_a = Arc::new(PostgresBackend::from_driver(driver.clone(), cfg).unwrap());
    let client_b = Arc::new(client_a.with_scope("peer_sync").unwrap());
    run_peer_try_read_table_suite(&client_a, &client_b);

    // Verify dropping a `with_scope` sibling never closes the parent or other siblings' pool,
    // and dropping the final handle closes the driver exactly once.
    let child_1 = client_a.with_scope("ephemeral_1").unwrap();
    let child_2 = client_a.with_scope("ephemeral_2").unwrap();
    child_1
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("c1".into()),
                tags: vec![],
                owner: "human:test".into(),
                body: json!({"ok": 1}),
            }],
        )
        .unwrap();
    drop(child_1);
    drop(client_b);
    assert_eq!(driver.close_calls.load(Ordering::SeqCst), 0);

    // Parent and surviving sibling continue committing & reading cleanly after child drop.
    client_a
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("after-child-drop".into()),
                tags: vec![],
                owner: "human:test".into(),
                body: json!({"alive": true}),
            }],
        )
        .unwrap();
    drop(client_a);
    assert_eq!(driver.close_calls.load(Ordering::SeqCst), 0);
    child_2
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("after-parent-drop".into()),
                tags: vec![],
                owner: "human:test".into(),
                body: json!({"still_alive": true}),
            }],
        )
        .unwrap();
    drop(child_2);
    assert_eq!(driver.close_calls.load(Ordering::SeqCst), 1);

    // Repeat both checks on live PostgreSQL when `IMP_TEST_POSTGRES_URL` is configured.
    if let Some((_, live_parent)) = open_live_store_if_configured("peer_sync_live") {
        let live_peer = Arc::new(PostgresBackend::open(live_parent.config().clone()).unwrap());
        run_peer_try_read_table_suite(&live_parent, &live_peer);

        let scoped_child = live_parent.with_scope("ephemeral_live_child").unwrap();
        scoped_child
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("child-node".into()),
                    tags: vec![],
                    owner: "human:live".into(),
                    body: json!({"child": true}),
                }],
            )
            .unwrap();
        drop(scoped_child);
        // Parent's shared `TokioPostgresDriver` pool must remain open and usable.
        let res = live_parent
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("parent-after-child-drop".into()),
                    tags: vec![],
                    owner: "human:live".into(),
                    body: json!({"parent": true}),
                }],
            )
            .expect("parent pool must survive dropping with_scope child");
        assert!(res.head_seq >= 1);
    }
}

fn run_peer_try_read_table_suite(client_a: &Arc<PostgresBackend>, client_b: &Arc<PostgresBackend>) {
    let v1 = TableSpec {
        name: "peer_evolved".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("c1", ColType::Text),
        ],
        indexes: vec![],
        versioned: true,
    };
    let v2 = TableSpec {
        name: "peer_evolved".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("c1", ColType::Text),
            ColSpec::nullable("c2", ColType::Text),
            ColSpec::new("c3", ColType::Int),
        ],
        indexes: vec![],
        versioned: true,
    };

    // Client A ensures v1 and reads once; then peer Client B adds `c2` + `c3` and writes a row.
    client_a.ensure_table_spec(&v1).unwrap();
    let warm = client_a
        .try_read_table_spec(
            &v1,
            StoreRead::TableGet {
                table: v1.name.clone(),
                pk: SqlVal::Text("k1".into()),
            },
        )
        .unwrap();
    assert!(matches!(warm, Some(StoreReadResult::TableRow(None))));

    client_b.ensure_table_spec(&v2).unwrap();
    table_put_cas(
        client_b,
        "human:peer",
        &v2.name,
        "k1",
        BTreeMap::from([
            ("c1".into(), SqlVal::Text("from-b".into())),
            ("c2".into(), SqlVal::Text("new-col-visible".into())),
            ("c3".into(), SqlVal::Int(99)),
        ]),
        0,
    )
    .unwrap();

    // Client A's `try_read_table_spec(&v2, ...)` must immediately read `c2` & `c3` (not NULL/0).
    let got = client_a
        .try_read_table_spec(
            &v2,
            StoreRead::TableGet {
                table: v2.name.clone(),
                pk: SqlVal::Text("k1".into()),
            },
        )
        .unwrap();
    let Some(StoreReadResult::TableRow(Some(row))) = got else {
        panic!("expected TableRow(Some), got {got:?}");
    };
    assert_eq!(
        row.columns.get("c2"),
        Some(&SqlVal::Text("new-col-visible".into()))
    );
    assert_eq!(row.columns.get("c3"), Some(&SqlVal::Int(99)));

    // Peer drop is also immediately observed as `Ok(None)`.
    assert!(client_b.drop_table(&v2.name).unwrap());
    assert!(client_a
        .try_read_table_spec(
            &v2,
            StoreRead::TableGet {
                table: v2.name.clone(),
                pk: SqlVal::Text("k1".into()),
            },
        )
        .unwrap()
        .is_none());
}

#[test]
fn mid_op_serialization_and_deadlock_errors_retry_across_precondition_mutation_dedupe_and_snapshot()
{
    use impromptu_store::{OpCompletion, OpReserveResult, OpStatusKind};

    let driver = Arc::new(FakePgDriver::new());
    let (store, backend) = open_fake_store(driver.clone(), "postgres://localhost/imp?scope=retry");

    let spec = TableSpec {
        name: "retry_items".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("val", ColType::Int),
        ],
        indexes: vec![],
        versioned: true,
    };
    backend.ensure_table_spec(&spec).unwrap();

    // 1. Mid-tx `40P01` inside `check_table_version_tx` (`FOR UPDATE`) retries cleanly.
    driver.fail_next_statements_matching(
        "FROM \"public\".\"retry_items\" WHERE \"scope\" = $1 AND \"id\" = $2 FOR UPDATE",
        2,
        "simulated 40P01 deadlock during check_table_version_tx",
    );
    table_put_cas(
        &backend,
        "human:retry",
        &spec.name,
        "k1",
        BTreeMap::from([("val".into(), SqlVal::Int(10))]),
        0,
    )
    .unwrap();
    assert_eq!(
        table_row_get(&backend, &spec.name, "k1").unwrap().version,
        Some(1)
    );

    // 2. Mid-tx `40001` inside `apply_op_tx` (`PutNode` + `TablePut` UPDATE CAS) retries without
    //    partial commit or skipped `events.seq`.
    let seq_before = store.head_seq().unwrap();
    driver.fail_next_statements_matching(
        "INSERT INTO \"public\".\"nodes\"",
        2,
        "simulated 40001 serialization failure during write_node_cas_tx",
    );
    let res = backend
        .commit(
            &[
                Precondition::NodeVersion {
                    id: "n-mid".into(),
                    expected: 0,
                },
                Precondition::TableVersion {
                    table: spec.name.clone(),
                    pk: SqlVal::Text("k1".into()),
                    expected: 1,
                },
            ],
            &[
                CommitOp::TablePut {
                    table: spec.name.clone(),
                    pk: SqlVal::Text("k1".into()),
                    values: BTreeMap::from([("val".into(), SqlVal::Int(20))]),
                    actor: "human:retry".into(),
                    silent: false,
                },
                CommitOp::PutNode {
                    id: Some("n-mid".into()),
                    tags: vec!["ok".into()],
                    owner: "human:retry".into(),
                    body: json!({"attempt": "retried"}),
                },
            ],
        )
        .unwrap();
    assert_eq!(res.head_seq, seq_before + 2);
    assert_eq!(
        table_row_get(&backend, &spec.name, "k1").unwrap().version,
        Some(2)
    );
    assert_eq!(store.node_get("n-mid").unwrap().unwrap().version, 1);

    // 3. Mid-tx `40P01` during `reserve_op` and `complete_op` retries cleanly.
    let hash = "a".repeat(64);
    driver.fail_next_statements_matching(
        "INSERT INTO \"public\".\"op_dedupe\"",
        2,
        "simulated 40P01 deadlock during reserve_op",
    );
    assert_eq!(
        backend
            .reserve_op("human:retry", "op-retry-1", "boot-1", &hash)
            .unwrap(),
        OpReserveResult::Reserved
    );
    driver.fail_next_statements_matching(
        "UPDATE \"public\".\"op_dedupe\"",
        2,
        "simulated 40001 serialization failure during complete_op",
    );
    let done = backend
        .complete_op(
            "human:retry",
            "op-retry-1",
            "boot-1",
            OpCompletion::Committed {
                seq: Some(res.head_seq),
                outcome: json!({"done": true}),
            },
        )
        .unwrap();
    assert_eq!(done.status, OpStatusKind::Committed);

    // 4. Mid-tx `40001` inside `StoreRead::Snapshot` (`RepeatableRead` `read_single_tx`) retries.
    driver.fail_next_statements_matching(
        "FROM \"public\".\"nodes\" WHERE scope = $1 AND id = $2 AND NOT deleted",
        2,
        "simulated 40001 during RepeatableRead snapshot sub-read",
    );
    let snap = backend
        .read(StoreRead::Snapshot {
            reads: vec![StoreRead::Node { id: "n-mid".into() }],
        })
        .unwrap();
    assert!(matches!(snap, StoreReadResult::Snapshot(ref s) if s.seq == res.head_seq));

    // 5. Exhausting retries (> 4) still fails closed cleanly without mutating state.
    driver.fail_next_statements_matching(
        "INSERT INTO \"public\".\"nodes\"",
        8,
        "persistent 40001 exhaustion",
    );
    assert!(backend
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("n-exhausted".into()),
                tags: vec![],
                owner: "human:retry".into(),
                body: json!({}),
            }],
        )
        .is_err());
    assert!(store.node_get("n-exhausted").unwrap().is_none());
}

#[test]
fn node_deleted_stamps_pre_delete_tags_and_supports_watch_filter_across_recreate() {
    use impromptu_store::{Precondition, StoreBackend, StoreEvent, WatchFilter};

    let (store, backend) = open_fake_store(
        Arc::new(FakePgDriver::new()),
        "postgres://localhost/imp?scope=del_tags",
    );
    let put = |id: &str, tags: &[&str]| CommitOp::PutNode {
        id: Some(id.into()),
        tags: tags.iter().map(|s| (*s).to_string()).collect(),
        owner: "human:owner".into(),
        body: json!({}),
    };
    let del = |id: &str| CommitOp::DeleteNode {
        id: id.into(),
        actor: "human:owner".into(),
    };

    // Non-CAS and CAS `DeleteNode` both stamp pre-delete `tags` onto `node.deleted`.
    backend
        .commit(
            &[],
            &[
                put("card-1", &["task", "status:open"]),
                put("worker-7", &["agent"]),
                put("legacy-t", &["task"]),
            ],
        )
        .unwrap();
    let r1 = backend.commit(&[], &[del("card-1")]).unwrap();
    assert_eq!(r1.events[0].payload["tags"], json!(["status:open", "task"]));
    let r2 = backend
        .commit(
            &[Precondition::NodeVersion {
                id: "worker-7".into(),
                expected: 1,
            }],
            &[del("worker-7")],
        )
        .unwrap();
    assert_eq!(r2.events[0].payload["tags"], json!(["agent"]));
    backend.commit(&[], &[del("legacy-t")]).unwrap();
    assert_eq!(
        backend.deleted_node_tags("legacy-t"),
        Some(vec!["task".to_string()])
    );

    // Recreate with swapped tags and verify both `include_tags` and `exclude_tags` stay exact.
    backend
        .commit(&[], &[put("card-1", &["note"]), put("worker-7", &["task"])])
        .unwrap();
    assert_eq!(backend.deleted_node_tags("card-1"), None);

    let inc = WatchFilter {
        include_tags: vec!["task".into()],
        ..Default::default()
    }
    .normalized()
    .unwrap();
    let exc = WatchFilter {
        exclude_tags: vec!["agent".into()],
        ..Default::default()
    }
    .normalized()
    .unwrap();
    let evs = store.events_since(0, None).unwrap();
    let inc_del: Vec<&str> = evs
        .iter()
        .filter(|e| {
            e.kind == "node.deleted" && inc.matches_event_with_backend(backend.as_ref(), e, &[])
        })
        .map(|e| e.target.as_str())
        .collect();
    assert_eq!(inc_del, vec!["card-1", "legacy-t"]);
    let exc_del: Vec<&str> = evs
        .iter()
        .filter(|e| {
            e.kind == "node.deleted" && exc.matches_event_with_backend(backend.as_ref(), e, &[])
        })
        .map(|e| e.target.as_str())
        .collect();
    assert_eq!(exc_del, vec!["card-1", "legacy-t"]);

    // Legacy event omitting `payload.tags` resolves via `PostgresStoreBackend::deleted_node_tags`.
    let legacy = StoreEvent {
        seq: 99,
        kind: "node.deleted".into(),
        actor: "human:owner".into(),
        target: "legacy-t".into(),
        payload: json!({ "id": "legacy-t" }),
        created_at: 1,
        client_op_id: None,
    };
    assert!(inc.matches_event_with_backend(backend.as_ref(), &legacy, &[]));

    // Multi-principal deleted-private-node (CAS + non-CAS, actor != owner) and
    // missing-metadata `Node(None)` fail-closed visibility.
    backend
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("priv-pg".into()),
                    tags: vec!["note".into()],
                    owner: "agent:w1".into(),
                    body: json!({"visibility": " Private ", "channel": "sec"}),
                },
                CommitOp::PutNode {
                    id: Some("own-pg".into()),
                    tags: vec!["note".into()],
                    owner: "human:owner".into(),
                    body: json!({"visibility": "owner-only"}),
                },
            ],
        )
        .unwrap();
    let del_priv = backend
        .commit(
            &[],
            &[CommitOp::DeleteNode {
                id: "priv-pg".into(),
                actor: "store".into(),
            }],
        )
        .unwrap();
    let del_own = backend
        .commit(
            &[Precondition::NodeVersion {
                id: "own-pg".into(),
                expected: 1,
            }],
            &[del("own-pg")],
        )
        .unwrap();
    assert_eq!(del_priv.events[0].payload["owner"], json!("agent:w1"));
    assert_eq!(del_priv.events[0].payload["visibility"], json!(["private"]));
    assert_eq!(del_priv.events[0].payload["channel"], json!("sec"));
    assert_eq!(del_own.events[0].payload["owner"], json!("human:owner"));
    assert_eq!(
        del_own.events[0].payload["visibility"],
        json!(["owner_only"])
    );
    let pol = |p: &str| {
        impromptu_store::StoreSessionAuth::for_principal(
            impromptu_store::StoreServerAuth::unarmed(),
            p,
        )
        .unwrap()
        .read_policy()
    };
    let mut cache = std::collections::HashMap::new();
    let (w1, w2, owner) = (pol("agent:w1"), pol("agent:w2"), pol("human:owner"));
    assert!(w1
        .is_event_visible(backend.as_ref(), &del_priv.events[0], &mut cache)
        .unwrap());
    assert!(!w1
        .is_event_visible(backend.as_ref(), &del_own.events[0], &mut cache)
        .unwrap());
    assert!(!w1
        .is_event_visible(backend.as_ref(), &legacy, &mut cache)
        .unwrap());
    cache.clear();
    assert!(!w2
        .is_event_visible(backend.as_ref(), &del_priv.events[0], &mut cache)
        .unwrap());
    assert!(!w2
        .is_event_visible(backend.as_ref(), &legacy, &mut cache)
        .unwrap());
    cache.clear();
    assert!(!owner
        .is_event_visible(backend.as_ref(), &del_priv.events[0], &mut cache)
        .unwrap());
    assert!(owner
        .is_event_visible(backend.as_ref(), &del_own.events[0], &mut cache)
        .unwrap());
    assert!(!owner
        .is_event_visible(backend.as_ref(), &legacy, &mut cache)
        .unwrap());
}

#[test]
fn m0_2_postgres_multi_user_rejects_omitted_bare_human_and_owner_zero_owner_rows() {
    use impromptu_store::{DEFAULT_HUMAN_PRINCIPAL, OMITTED_ACTOR, STORE_PRINCIPAL};

    let driver = Arc::new(FakePgDriver::new());
    let (_s0, pg) = open_fake_store(driver.clone(), "postgres://localhost/imp?scope=mu_pg_root");
    let scoped = pg.with_scope("mu-pg-tenant").unwrap();
    scoped.migrate().unwrap();

    let scoped = Arc::new(scoped);
    let store = Store::from_backend_unhooked(scoped.clone())
        .with_multi_user(true)
        .unwrap();
    assert!(store.is_multi_user().unwrap());
    let alice = Caller::human("alice").unwrap();
    let bob = Caller::human("bob").unwrap();

    // 1. Omitted actor, bare "human", and "human:owner" fail closed.
    let err_omitted = store
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("pg-omitted".into()),
                tags: vec!["note".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({}),
            }],
        )
        .unwrap_err();
    assert!(
        matches!(err_omitted, CommitError::PermissionDenied(_)),
        "{err_omitted:?}"
    );

    for bad in [OMITTED_ACTOR, "", "human", DEFAULT_HUMAN_PRINCIPAL] {
        let err = store
            .commit_as(
                &Caller::raw(bad),
                &[],
                &[CommitOp::PutNode {
                    id: Some("pg-bad".into()),
                    tags: vec!["note".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                }],
            )
            .unwrap_err();
        assert!(
            matches!(err, CommitError::PermissionDenied(_)),
            "expected PermissionDenied for '{bad}', got {err:?}"
        );
    }

    // 2. Internal "store" + canonical human:alice / human:bob commits succeed with zero human:owner.
    store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some("state:store:pg.boot".into()),
                tags: vec!["state".into()],
                owner: STORE_PRINCIPAL.into(),
                body: json!({ "ok": true }),
            }],
        )
        .unwrap();
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("pg-doc-1".into()),
                tags: vec!["note".into()],
                body: json!({ "v": 1 }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .commit_as(
            &bob,
            &[Precondition::NodeVersion {
                id: "pg-doc-patch".into(),
                expected: 0,
            }],
            &[
                CommitOp::PutNode {
                    id: Some("pg-doc-1".into()),
                    tags: vec!["note".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "v": 2 }),
                },
                CommitOp::PatchNode {
                    id: "pg-doc-patch".into(),
                    patch: json!({ "patched": true }),
                    actor: OMITTED_ACTOR.into(),
                },
            ],
        )
        .unwrap();
    assert_eq!(
        store.node_get("pg-doc-1").unwrap().unwrap().owner,
        "human:alice"
    );
    assert_eq!(
        store.node_get("pg-doc-patch").unwrap().unwrap().owner,
        "human:bob"
    );

    for n in store.node_query(NodeQuery::default()).unwrap() {
        assert_ne!(
            n.owner, DEFAULT_HUMAN_PRINCIPAL,
            "unexpected human:owner node: {n:?}"
        );
    }
    for ev in store.events_since(0, None).unwrap() {
        assert_ne!(
            ev.actor, DEFAULT_HUMAN_PRINCIPAL,
            "unexpected human:owner event: {ev:?}"
        );
    }

    // 3. Fault-injection: canonical commit performs zero store:meta reads, while a store:meta
    //    read failure fails closed on omitted / human:owner commits (never falling back to
    //    SingleUser) and on set_multi_user (never clobbering existing store:meta).
    let meta_select = "SELECT id, tags, owner, body, version, updated_at, deleted \
                       FROM \"public\".\"nodes\" WHERE scope = $1 AND id = $2 AND NOT deleted";
    // 5 failures exhaust `0..=MAX_PG_SERIALIZATION_RETRIES` (4 retries) on the single
    // `store:meta` read; arm before Alice's canonical commit to prove it never queries it.
    driver.fail_next_statements_matching(meta_select, 5, "simulated store:meta read error");
    store
        .commit_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("pg-canon-no-meta-read".into()),
                tags: vec!["note".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "ok": true }),
            }],
        )
        .expect("canonical commit must succeed without reading store:meta");
    let fault_omitted = scoped
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("pg-fault-omitted".into()),
                tags: vec!["note".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({}),
            }],
        )
        .unwrap_err();
    assert!(
        matches!(fault_omitted, CommitError::Backend(ref m) if m.contains("simulated store:meta read error")),
        "expected fail-closed Backend error on omitted commit, got {fault_omitted:?}"
    );
    assert!(store.node_get("pg-fault-omitted").unwrap().is_none());

    driver.fail_next_statements_matching(meta_select, 5, "simulated store:meta owner read error");
    let fault_owner = store
        .commit_as(
            &Caller::raw(DEFAULT_HUMAN_PRINCIPAL),
            &[],
            &[CommitOp::PutNode {
                id: Some("pg-fault-owner".into()),
                tags: vec!["note".into()],
                owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                body: json!({}),
            }],
        )
        .unwrap_err();
    assert!(
        matches!(fault_owner, CommitError::Backend(ref m) if m.contains("simulated store:meta owner read error")),
        "expected fail-closed Backend error on human:owner commit, got {fault_owner:?}"
    );
    assert!(store.node_get("pg-fault-owner").unwrap().is_none());

    driver.fail_next_statements_matching(meta_select, 5, "simulated store:meta set read error");
    let fault_set = store.set_multi_user(false).unwrap_err();
    assert!(
        matches!(fault_set, CommitError::Backend(ref m) if m.contains("simulated store:meta set read error")),
        "expected fail-closed Backend error on set_multi_user, got {fault_set:?}"
    );
    assert!(store.is_multi_user().unwrap());

    // 4. SingleUser parity on PostgresBackend (including empty/OMITTED_ACTOR commit_with_meta).
    let (single_store, pg_single) = open_fake_store(
        Arc::new(FakePgDriver::new()),
        "postgres://localhost/imp?scope=su_pg_root",
    );
    assert!(!single_store.is_multi_user().unwrap());
    pg_single.migrate().unwrap();
    pg_single
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("pg-solo".into()),
                tags: vec!["note".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "solo": true }),
            }],
        )
        .unwrap();
    assert_eq!(
        single_store.node_get("pg-solo").unwrap().unwrap().owner,
        DEFAULT_HUMAN_PRINCIPAL
    );
    for (idx, empty_caller) in ["", OMITTED_ACTOR, "human"].into_iter().enumerate() {
        let id = format!("pg-solo-meta-{idx}");
        let err = pg_single
            .commit_with_meta(
                empty_caller,
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.clone()),
                    tags: vec!["note".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                }],
                &CommitMeta::default(),
            )
            .expect_err("omitted and bare human callers must be rejected for all N");
        assert!(matches!(err, CommitError::PermissionDenied(_)), "{empty_caller:?}: {err:?}");
        assert!(single_store.node_get(&id).unwrap().is_none());
    }
}

fn seed_tagged_page_and_tree_fixture(
    backend: &dyn StoreBackend,
    clock: &std::sync::atomic::AtomicI64,
) {
    let put_n = |id: &str, tags: &[&str], owner: &str| CommitOp::PutNode {
        id: Some(id.into()),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: owner.into(),
        body: json!({"id": id}),
    };
    let put_e = |src: &str, dst: Handle, kind: &str| CommitOp::PutEdge {
        actor: "human:alice".into(),
        src: src.into(),
        dst,
        kind: Some(kind.into()),
    };

    // ts=100: same-timestamp binary COLLATE "C" ties + late-tagged sparse node + target nodes.
    clock.store(100, Ordering::SeqCst);
    backend
        .commit(
            &[],
            &[
                put_n("id-A", &["feed", "grp:main"], "human:alice"),
                put_n("id-B", &["feed", "grp:main"], "human:bob"),
                put_n("id-Z", &["feed", "grp:main"], "human:carol"),
                put_n("id-_", &["feed", "grp:main"], "human:dave"),
                put_n("id-a", &["feed", "grp:main"], "human:alice"),
                put_n("id-b", &["feed", "grp:main"], "human:bob"),
                put_n("sp-late", &["feed", "grp:main"], "human:alice"),
                put_n("tgt-mark", &["marker"], "human:alice"),
                put_n("tgt-mark-exempt", &["marker", "allow"], "human:alice"),
                put_n("tgt-alt", &["alt-marker"], "human:alice"),
                put_n("tgt-del", &["marker"], "human:alice"),
                put_n("root-del", &["feed", "grp:main"], "human:alice"),
            ],
        )
        .unwrap();

    // ts=200: exclusion & out-edge filter cases (self-loop, deleted target, missing target,
    // non-node handle, target_exclude_tags, multiple filters, conditional exclusion).
    clock.store(200, Ordering::SeqCst);
    backend
        .commit(
            &[],
            &[
                put_n("n-hide", &["feed", "grp:main", "hide"], "human:alice"),
                put_n("n-cond", &["feed", "grp:main", "cond"], "human:alice"),
                put_n(
                    "n-cond-keep",
                    &["feed", "grp:main", "cond", "exempt"],
                    "human:alice",
                ),
                put_n("n-self", &["feed", "grp:main", "marker"], "human:alice"),
                put_e("n-self", Handle::Node("n-self".into()), "replies_to"),
                put_e("n-self", Handle::Node("n-self".into()), "refs"),
                put_n("n-to-del", &["feed", "grp:main"], "human:alice"),
                put_e("n-to-del", Handle::Node("tgt-del".into()), "replies_to"),
                put_e("n-to-del", Handle::Node("tgt-del".into()), "refs"),
                put_n("n-to-missing", &["feed", "grp:main"], "human:alice"),
                put_e("n-to-missing", Handle::Node("ghost".into()), "replies_to"),
                put_n("n-to-agent", &["feed", "grp:main"], "human:alice"),
                put_e("n-to-agent", Handle::Agent("bot".into()), "replies_to"),
                put_n("n-to-mark", &["feed", "grp:main"], "human:alice"),
                put_e("n-to-mark", Handle::Node("tgt-mark".into()), "refs"),
                put_n("n-to-exempt", &["feed", "grp:main"], "human:alice"),
                put_e(
                    "n-to-exempt",
                    Handle::Node("tgt-mark-exempt".into()),
                    "refs",
                ),
                put_n("n-to-alt", &["feed", "grp:main"], "human:alice"),
                put_e("n-to-alt", Handle::Node("tgt-alt".into()), "links"),
                put_n("n-reply-live", &["feed", "grp:main"], "human:alice"),
                put_e("n-reply-live", Handle::Node("id-A".into()), "replies_to"),
            ],
        )
        .unwrap();

    // ts=300: incoming tree under `id-A` with COLLATE "C" ties, duplicate multi-kind edges,
    // excluded/deleted intermediate parents, and diamond/cycle topology.
    clock.store(300, Ordering::SeqCst);
    backend
        .commit(
            &[],
            &[
                put_n("ch-A", &["item"], "agent:o1"),
                put_n("ch-_", &["item"], "agent:o2"),
                put_n("ch-a", &["item"], "agent:o1"),
                put_n("ch-hide", &["item", "hide"], "agent:hidden"),
                put_n("ch-del", &["item"], "agent:deleted"),
                put_n("ch-cond", &["item", "cond"], "agent:cond"),
                put_n("ch-cond-ok", &["item", "cond", "exempt"], "agent:o3"),
                put_e("ch-A", Handle::Node("id-A".into()), "replies_to"),
                put_e("ch-A", Handle::Node("id-A".into()), "alt_child"),
                put_e("ch-_", Handle::Node("id-A".into()), "replies_to"),
                put_e("ch-a", Handle::Node("id-A".into()), "replies_to"),
                put_e("ch-hide", Handle::Node("id-A".into()), "replies_to"),
                put_e("ch-del", Handle::Node("id-A".into()), "replies_to"),
                put_e("ch-cond", Handle::Node("id-A".into()), "replies_to"),
                put_e("ch-cond-ok", Handle::Node("id-A".into()), "replies_to"),
                put_e("id-A", Handle::Node("id-A".into()), "replies_to"),
                put_e("ch-A", Handle::Node("ch-A".into()), "replies_to"),
            ],
        )
        .unwrap();

    // ts=350: later duplicate edge of a second kind on `ch-a` (earliest ts=300 must win),
    // plus an earlier-timestamp diamond edge to the SECOND parent `ch-_` (BFS visits `ch-A`
    // before `ch-_`, so `ch-A`'s edge wins for `dia-shared`).
    clock.store(350, Ordering::SeqCst);
    backend
        .commit(
            &[],
            &[
                put_e("ch-a", Handle::Node("id-A".into()), "alt_child"),
                put_n("dia-shared", &["item"], "agent:o4"),
                put_e("dia-shared", Handle::Node("ch-_".into()), "replies_to"),
                put_n("dia-only-b", &["item"], "agent:o5"),
                put_n("dia-only-a", &["item"], "agent:o6"),
                put_n("under-hide", &["item"], "agent:hidden2"),
                put_n("under-del", &["item"], "agent:deleted2"),
                put_e("under-hide", Handle::Node("ch-hide".into()), "replies_to"),
                put_e("under-del", Handle::Node("ch-del".into()), "replies_to"),
                put_n("under-root-del", &["item"], "agent:o7"),
                put_e(
                    "under-root-del",
                    Handle::Node("root-del".into()),
                    "replies_to",
                ),
            ],
        )
        .unwrap();

    // ts=400: diamond edge from `dia-shared` to earlier parent `ch-A`, cycles back to `id-A`
    // and `ch-A`, and depth-3 descendant.
    clock.store(400, Ordering::SeqCst);
    backend
        .commit(
            &[],
            &[
                put_e("dia-shared", Handle::Node("ch-A".into()), "replies_to"),
                put_e("dia-only-a", Handle::Node("ch-A".into()), "replies_to"),
                put_e("dia-only-b", Handle::Node("ch-_".into()), "replies_to"),
                put_e("id-A", Handle::Node("dia-shared".into()), "replies_to"),
                put_e("ch-A", Handle::Node("dia-shared".into()), "replies_to"),
                put_n("deep-3", &["item"], "agent:o8"),
                put_e("deep-3", Handle::Node("dia-shared".into()), "replies_to"),
                put_e("dia-shared", Handle::Node("deep-3".into()), "replies_to"),
            ],
        )
        .unwrap();

    // ts=500: sparse tag added late to `sp-late` (must keep primary `feed` ts=100), plus deletes.
    clock.store(500, Ordering::SeqCst);
    backend
        .commit(
            &[],
            &[
                put_n("sp-new", &["feed", "grp:sparse"], "human:alice"),
                CommitOp::AddTags {
                    id: "sp-late".into(),
                    tags: vec!["grp:sparse".into()],
                    actor: "human:alice".into(),
                },
                CommitOp::DeleteNode {
                    id: "tgt-del".into(),
                    actor: "human:alice".into(),
                },
                CommitOp::DeleteNode {
                    id: "ch-del".into(),
                    actor: "human:alice".into(),
                },
                CommitOp::DeleteNode {
                    id: "root-del".into(),
                    actor: "human:alice".into(),
                },
            ],
        )
        .unwrap();

    // ts=600: heavy same-level diamond under `id-B` (3 parents sharing 5 children + 1 unique child
    // on the third parent) so 5 + 5 + 6 = 16 rows exceed `outer_lim = 2 * rem` (12 at max_nodes=9)
    // and exercise bounded LATERAL cursor resumption without starving `max_nodes`.
    clock.store(600, Ordering::SeqCst);
    let mut d_ops = vec![
        put_n("dp-1", &["item"], "agent:d1"),
        put_n("dp-2", &["item"], "agent:d2"),
        put_n("dp-3", &["item"], "agent:d3"),
        put_e("dp-1", Handle::Node("id-B".into()), "replies_to"),
        put_e("dp-2", Handle::Node("id-B".into()), "replies_to"),
        put_e("dp-3", Handle::Node("id-B".into()), "replies_to"),
    ];
    for i in 0..5 {
        let id = format!("ds-{i}");
        d_ops.push(put_n(&id, &["item"], &format!("agent:s{i}")));
        d_ops.push(put_e(&id, Handle::Node("dp-1".into()), "replies_to"));
        d_ops.push(put_e(&id, Handle::Node("dp-2".into()), "replies_to"));
        d_ops.push(put_e(&id, Handle::Node("dp-3".into()), "replies_to"));
    }
    d_ops.push(put_n("ds-tail", &["item"], "agent:tail"));
    d_ops.push(put_e("ds-tail", Handle::Node("dp-3".into()), "replies_to"));
    backend.commit(&[], &d_ops).unwrap();
}

fn assert_tagged_page_and_tree_parity(label: &str, mem: &dyn StoreBackend, pg: &dyn StoreBackend) {
    use impromptu_store::{
        IncomingSummarySpec, IncomingTreeQuery, OutEdgeTargetFilter, TagExclusion, TaggedPageQuery,
    };

    // Validation & empty-input parity.
    for bad in [
        TaggedPageQuery {
            tag: "feed".into(),
            before_id: Some("id-A".into()),
            ..Default::default()
        },
        TaggedPageQuery {
            tag: "   ".into(),
            ..Default::default()
        },
        TaggedPageQuery {
            tag: "feed".into(),
            exclude_out_edge_kinds: vec!["BAD KIND".into()],
            ..Default::default()
        },
    ] {
        assert!(mem.query_tagged_page(&bad).is_err(), "{label}: mem {bad:?}");
        assert!(pg.query_tagged_page(&bad).is_err(), "{label}: pg {bad:?}");
    }
    assert!(
        pg.query_tagged_page(&TaggedPageQuery {
            tag: "feed".into(),
            before_ts: Some(200),
            before_id: Some("bad\0id".into()),
            ..Default::default()
        })
        .is_err(),
        "{label}: NUL before_id must fail closed"
    );
    for bad_tree in [
        IncomingTreeQuery {
            root_id: "".into(),
            ..Default::default()
        },
        IncomingTreeQuery {
            root_id: "id-A".into(),
            before_id: Some("ch-A".into()),
            ..Default::default()
        },
        IncomingTreeQuery {
            root_id: "id-A".into(),
            edge_kinds: vec!["UPPER".into()],
            ..Default::default()
        },
    ] {
        assert!(
            mem.query_incoming_tree(&bad_tree).is_err(),
            "{label}: mem {bad_tree:?}"
        );
        assert!(
            pg.query_incoming_tree(&bad_tree).is_err(),
            "{label}: pg {bad_tree:?}"
        );
    }

    let excl_with_unless = TagExclusion {
        exclude_tags: vec!["hide".into()],
        unless_tag: Some("exempt".into()),
        conditional_exclude_tags: vec!["cond".into()],
    };
    let excl_no_unless = TagExclusion {
        exclude_tags: vec!["hide".into()],
        unless_tag: None,
        conditional_exclude_tags: vec!["cond".into()],
    };
    let page_queries = vec![
        // Missing tag.
        TaggedPageQuery {
            tag: "nonexistent".into(),
            ..Default::default()
        },
        // Conflicting exclude_tags (primary tag and required tag).
        TaggedPageQuery {
            tag: "feed".into(),
            exclusion: TagExclusion {
                exclude_tags: vec!["feed".into()],
                ..Default::default()
            },
            ..Default::default()
        },
        TaggedPageQuery {
            tag: "feed".into(),
            require_tags: vec!["grp:main".into()],
            exclusion: TagExclusion {
                exclude_tags: vec!["grp:main".into()],
                ..Default::default()
            },
            ..Default::default()
        },
        // Whitespace-only before_id without before_ts is treated as None.
        TaggedPageQuery {
            tag: "feed".into(),
            require_tags: vec!["grp:sparse".into(), "feed".into()],
            before_id: Some("   ".into()),
            ..Default::default()
        },
        // before_ts-only cursor (and whitespace before_id).
        TaggedPageQuery {
            tag: "feed".into(),
            before_ts: Some(200),
            before_id: Some("  ".into()),
            ..Default::default()
        },
        // Full filter + multi out-edge target filters + no-op empty filters + summary.
        TaggedPageQuery {
            tag: "feed".into(),
            require_tags: vec!["grp:main".into()],
            exclusion: excl_with_unless.clone(),
            exclude_out_edge_kinds: vec!["replies_to".into()],
            exclude_out_edge_to_tagged: vec![
                OutEdgeTargetFilter {
                    kinds: Vec::new(),
                    target_any_tags: vec!["marker".into()],
                    target_exclude_tags: Vec::new(),
                },
                OutEdgeTargetFilter {
                    kinds: vec!["refs".into()],
                    target_any_tags: vec!["marker".into()],
                    target_exclude_tags: vec!["allow".into()],
                },
                OutEdgeTargetFilter {
                    kinds: vec!["links".into()],
                    target_any_tags: vec!["alt-marker".into()],
                    target_exclude_tags: Vec::new(),
                },
                OutEdgeTargetFilter {
                    kinds: vec!["refs".into()],
                    target_any_tags: Vec::new(),
                    target_exclude_tags: Vec::new(),
                },
            ],
            include_out_edges: true,
            include_tag_entries: true,
            incoming_summary: Some(IncomingSummarySpec {
                edge_kinds: vec!["replies_to".into(), "alt_child".into()],
                exclusion: excl_with_unless.clone(),
                max_owners: 3,
                max_descendants: Some(50),
            }),
            ..Default::default()
        },
        // Conditional exclusion with unless_tag = None, max_owners = 0, small max_descendants.
        TaggedPageQuery {
            tag: "feed".into(),
            exclusion: excl_no_unless.clone(),
            incoming_summary: Some(IncomingSummarySpec {
                edge_kinds: vec!["replies_to".into()],
                exclusion: excl_no_unless.clone(),
                max_owners: 0,
                max_descendants: Some(2),
            }),
            ..Default::default()
        },
        // Empty summary edge_kinds and max_owners > 16 clamp.
        TaggedPageQuery {
            tag: "feed".into(),
            incoming_summary: Some(IncomingSummarySpec {
                edge_kinds: vec!["replies_to".into(), "alt_child".into()],
                exclusion: TagExclusion::default(),
                max_owners: 32,
                max_descendants: Some(1),
            }),
            ..Default::default()
        },
        TaggedPageQuery {
            tag: "feed".into(),
            incoming_summary: Some(IncomingSummarySpec::default()),
            ..Default::default()
        },
    ];

    for (qi, base) in page_queries.iter().enumerate() {
        for lim in [Some(0), Some(1), Some(2), Some(3), Some(100)] {
            let (mut bts, mut bid) = (base.before_ts, base.before_id.clone());
            for step in 0..40 {
                let mut q = base.clone();
                q.limit = lim;
                q.before_ts = bts;
                q.before_id = bid.clone();
                let want = mem.query_tagged_page(&q).unwrap();
                let got = pg.query_tagged_page(&q).unwrap();
                assert_eq!(
                    got, want,
                    "{label}: tagged_page q={qi} lim={lim:?} step={step}"
                );
                if want.exhausted {
                    break;
                }
                bts = want.next_before_ts;
                bid = want.next_before_id;
            }
        }
    }

    // Explicitly verify binary COLLATE "C" descending order at ts=100.
    let ts100 = pg
        .query_tagged_page(&TaggedPageQuery {
            tag: "feed".into(),
            before_ts: Some(101),
            ..Default::default()
        })
        .unwrap();
    let ts100_ids: Vec<&str> = ts100.items.iter().map(|i| i.node.id.as_str()).collect();
    assert_eq!(
        ts100_ids,
        vec!["sp-late", "id-b", "id-a", "id-_", "id-Z", "id-B", "id-A"],
        "{label}: COLLATE C DESC tie-break order"
    );

    // Incoming tree parity across roots, exclusions, edge_kinds, max_nodes, and pagination.
    let tree_cases = vec![
        ("id-A", vec![], TagExclusion::default(), true),
        (
            "id-A",
            vec!["replies_to".into(), "alt_child".into()],
            excl_with_unless,
            true,
        ),
        ("id-A", vec!["replies_to".into()], excl_no_unless, false),
        (
            "id-B",
            vec!["replies_to".into()],
            TagExclusion::default(),
            false,
        ),
        (
            "root-del",
            vec!["replies_to".into()],
            TagExclusion::default(),
            true,
        ),
        (
            "missing-root",
            vec!["replies_to".into()],
            TagExclusion::default(),
            true,
        ),
    ];
    for (root, kinds, excl, inc_tags) in tree_cases {
        for max_nodes in [
            Some(0),
            Some(1),
            Some(2),
            Some(3),
            Some(5),
            Some(7),
            Some(8),
            Some(9),
            Some(100),
        ] {
            for lim in [Some(0), Some(1), Some(2), Some(50)] {
                let (mut bts, mut bid) = (None, None);
                for step in 0..30 {
                    let q = IncomingTreeQuery {
                        root_id: root.into(),
                        edge_kinds: kinds.clone(),
                        exclusion: excl.clone(),
                        before_ts: bts,
                        before_id: bid.clone(),
                        limit: lim,
                        max_nodes,
                        include_tag_entries: inc_tags,
                    };
                    let want = mem.query_incoming_tree(&q).unwrap();
                    let got = pg.query_incoming_tree(&q).unwrap();
                    assert_eq!(
                        got, want,
                        "{label}: incoming_tree root={root} max={max_nodes:?} lim={lim:?} step={step}"
                    );
                    if !want.has_more {
                        break;
                    }
                    bts = want.next_before_ts;
                    bid = want.next_before_id;
                }
            }
        }
    }
    // before_ts-only cursor on incoming tree + verify earliest kind & diamond parent.
    let q_bts = IncomingTreeQuery {
        root_id: "id-A".into(),
        edge_kinds: vec!["replies_to".into(), "alt_child".into()],
        before_ts: Some(400),
        before_id: Some("  ".into()),
        ..Default::default()
    };
    assert_eq!(
        pg.query_incoming_tree(&q_bts).unwrap(),
        mem.query_incoming_tree(&q_bts).unwrap(),
        "{label}: incoming_tree before_ts-only"
    );
}

#[test]
fn native_tagged_page_and_incoming_tree_parity_and_query_budget() {
    use impromptu_postgres_store::PostgresConfig;
    use impromptu_store::{IncomingSummarySpec, IncomingTreeQuery, MemoryBackend, TaggedPageQuery};
    use std::sync::atomic::AtomicI64;

    let mem_clock = Arc::new(AtomicI64::new(100));
    let mc = Arc::clone(&mem_clock);
    let mem = MemoryBackend::new().with_clock(Arc::new(move || mc.load(Ordering::SeqCst)));
    seed_tagged_page_and_tree_fixture(&mem, &mem_clock);

    let driver = Arc::new(FakePgDriver::new());
    let pg_clock = Arc::new(AtomicI64::new(100));
    let pc = Arc::clone(&pg_clock);
    let cfg = PostgresConfig::parse("postgres://imp@127.0.0.1:5432/app?scope=q_parity").unwrap();
    let pg = PostgresBackend::from_driver(driver.clone(), cfg)
        .unwrap()
        .with_clock(Arc::new(move || pc.load(Ordering::SeqCst)));
    seed_tagged_page_and_tree_fixture(&pg, &pg_clock);
    assert_tagged_page_and_tree_parity("hermetic", &mem, &pg);

    // Query-count budget: proves native batched SQL instead of default_query_* N+1 reads.
    let budget = pg.with_scope("q_budget").unwrap();
    let mut ops = Vec::new();
    for i in 0..30 {
        ops.push(CommitOp::PutNode {
            id: Some(format!("r-{i:02}")),
            tags: vec!["bulk".into()],
            owner: "human:alice".into(),
            body: json!({"i": i}),
        });
    }
    ops.push(CommitOp::PutNode {
        id: Some("hub".into()),
        tags: vec!["tree".into()],
        owner: "human:alice".into(),
        body: json!({}),
    });
    for i in 0..25 {
        let id = format!("leaf-{i:02}");
        ops.push(CommitOp::PutNode {
            id: Some(id.clone()),
            tags: vec!["leaf".into()],
            owner: "human:bob".into(),
            body: json!({"i": i}),
        });
        ops.push(CommitOp::PutEdge {
            actor: "human:bob".into(),
            src: id,
            dst: Handle::Node("hub".into()),
            kind: Some("replies_to".into()),
        });
    }
    budget.commit(&[], &ops).unwrap();

    let q0 = driver.query_count.load(Ordering::SeqCst);
    let p_plain = budget
        .query_tagged_page(&TaggedPageQuery {
            tag: "bulk".into(),
            limit: Some(20),
            ..Default::default()
        })
        .unwrap();
    let q_plain = driver.query_count.load(Ordering::SeqCst) - q0;
    assert_eq!(p_plain.items.len(), 20);
    assert!(!p_plain.exhausted);
    assert_eq!(
        q_plain, 1,
        "plain query_tagged_page must execute 1 native SQL query (got {q_plain})"
    );

    let q1 = driver.query_count.load(Ordering::SeqCst);
    let p_full = budget
        .query_tagged_page(&TaggedPageQuery {
            tag: "bulk".into(),
            limit: Some(20),
            include_out_edges: true,
            include_tag_entries: true,
            incoming_summary: Some(IncomingSummarySpec {
                edge_kinds: vec!["replies_to".into()],
                max_owners: 4,
                ..Default::default()
            }),
            ..Default::default()
        })
        .unwrap();
    let q_full = driver.query_count.load(Ordering::SeqCst) - q1;
    assert_eq!(p_full.items.len(), 20);
    assert!(
        q_full <= 4,
        "hydrated query_tagged_page (0 active roots) must use <= 4 SQL queries (got {q_full})"
    );

    let q2 = driver.query_count.load(Ordering::SeqCst);
    let tree = budget
        .query_incoming_tree(&IncomingTreeQuery {
            root_id: "hub".into(),
            edge_kinds: vec!["replies_to".into()],
            limit: Some(10),
            include_tag_entries: true,
            ..Default::default()
        })
        .unwrap();
    let q_tree = driver.query_count.load(Ordering::SeqCst) - q2;
    assert_eq!(tree.items.len(), 10);
    assert!(tree.has_more);
    // depth-1 frontier + empty depth-2 frontier + batched node hydration + batched tag entries.
    assert!(
        q_tree <= 4,
        "flat query_incoming_tree (25 leaves) must use <= 4 SQL queries (got {q_tree})"
    );

    // Batched incoming_summary across 75 active flat roots (300 depth-1 replies) plus 1 nested root:
    // must avoid the 1 + 2*N per-root BFS query loop while matching MemoryBackend identically.
    let assert_batched_feed_summaries = |label: &str, target: &dyn StoreBackend| {
        let mut feed_ops = Vec::new();
        for i in 0..75 {
            let rid = format!("fr-{i:02}");
            feed_ops.push(CommitOp::PutNode {
                id: Some(rid.clone()),
                tags: vec!["feed_root".into()],
                owner: "human:alice".into(),
                body: json!({"i": i}),
            });
            for j in 0..4 {
                let cid = format!("fc-{i:02}-{j}");
                let owner = if j % 2 == 0 {
                    "human:alice"
                } else {
                    "human:bob"
                };
                feed_ops.push(CommitOp::PutNode {
                    id: Some(cid.clone()),
                    tags: vec!["feed_reply".into()],
                    owner: owner.into(),
                    body: json!({}),
                });
                feed_ops.push(CommitOp::PutEdge {
                    actor: owner.into(),
                    src: cid,
                    dst: Handle::Node(rid.clone()),
                    kind: Some("replies_to".into()),
                });
            }
        }
        // Attach a depth-2 reply under fr-00 only, plus an excluded depth-1 reply under fr-01
        // whose child must not leak into fr-01's summary.
        feed_ops.push(CommitOp::PutNode {
            id: Some("fg-00".into()),
            tags: vec!["feed_reply".into()],
            owner: "human:carol".into(),
            body: json!({}),
        });
        feed_ops.push(CommitOp::PutEdge {
            actor: "human:carol".into(),
            src: "fg-00".into(),
            dst: Handle::Node("fc-00-0".into()),
            kind: Some("replies_to".into()),
        });
        feed_ops.push(CommitOp::PutNode {
            id: Some("fx-01".into()),
            tags: vec!["feed_reply".into(), "superseded".into()],
            owner: "human:carol".into(),
            body: json!({}),
        });
        feed_ops.push(CommitOp::PutEdge {
            actor: "human:carol".into(),
            src: "fx-01".into(),
            dst: Handle::Node("fr-01".into()),
            kind: Some("replies_to".into()),
        });
        feed_ops.push(CommitOp::PutNode {
            id: Some("fx-01-child".into()),
            tags: vec!["feed_reply".into()],
            owner: "human:carol".into(),
            body: json!({}),
        });
        feed_ops.push(CommitOp::PutEdge {
            actor: "human:carol".into(),
            src: "fx-01-child".into(),
            dst: Handle::Node("fx-01".into()),
            kind: Some("replies_to".into()),
        });
        target.commit(&[], &feed_ops).unwrap();

        let ref_mem = MemoryBackend::new();
        ref_mem.commit(&[], &feed_ops).unwrap();
        let req = TaggedPageQuery {
            tag: "feed_root".into(),
            limit: Some(75),
            include_out_edges: true,
            incoming_summary: Some(IncomingSummarySpec {
                edge_kinds: vec!["replies_to".into()],
                exclusion: impromptu_store::TagExclusion {
                    exclude_tags: vec!["superseded".into()],
                    ..Default::default()
                },
                max_owners: 3,
                max_descendants: Some(200),
            }),
            ..Default::default()
        };
        let got = target.query_tagged_page(&req).unwrap();
        let want = ref_mem.query_tagged_page(&req).unwrap();
        assert_eq!(got.items.len(), 75, "{label}");
        for (g, w) in got.items.iter().zip(&want.items) {
            assert_eq!(g.node.id, w.node.id, "{label}");
            let gs = g.incoming_summary.as_ref().expect("got summary");
            let ws = w.incoming_summary.as_ref().expect("want summary");
            assert_eq!(gs.count, ws.count, "{label}: {}", g.node.id);
            assert_eq!(gs.last_id, ws.last_id, "{label}: {}", g.node.id);
            assert_eq!(gs.owners, ws.owners, "{label}: {}", g.node.id);
        }
        // max_descendants == 4 saturates every root at depth 1 (skips depth-2 probe & nested BFS).
        let cap_req = TaggedPageQuery {
            incoming_summary: Some(IncomingSummarySpec {
                edge_kinds: vec!["replies_to".into()],
                exclusion: impromptu_store::TagExclusion {
                    exclude_tags: vec!["superseded".into()],
                    ..Default::default()
                },
                max_owners: 3,
                max_descendants: Some(4),
            }),
            ..req
        };
        let got_cap = target.query_tagged_page(&cap_req).unwrap();
        assert!(
            got_cap
                .items
                .iter()
                .all(|it| it.incoming_summary.as_ref().map(|s| s.count) == Some(4)),
            "{label}: expected all 75 roots capped at 4"
        );
    };
    let feed_budget = pg.with_scope("q_feed_budget").unwrap();
    assert_batched_feed_summaries("hermetic_feed", &feed_budget);
    let q3 = driver.query_count.load(Ordering::SeqCst);
    let feed_req = TaggedPageQuery {
        tag: "feed_root".into(),
        limit: Some(75),
        include_out_edges: true,
        incoming_summary: Some(IncomingSummarySpec {
            edge_kinds: vec!["replies_to".into()],
            exclusion: impromptu_store::TagExclusion {
                exclude_tags: vec!["superseded".into()],
                ..Default::default()
            },
            max_owners: 3,
            max_descendants: Some(200),
        }),
        ..Default::default()
    };
    let _ = feed_budget.query_tagged_page(&feed_req).unwrap();
    let q_feed = driver.query_count.load(Ordering::SeqCst) - q3;
    // page (1) + out_edges (1) + root probe (1) + depth-1 LATERAL (1) + depth-2 probe (2 chunks
    // for 300 children) + 1 nested root BFS (3) = 9 (vs 1 + 1 + 1 + 74*2 + 3 = 154).
    assert!(
        q_feed <= 10,
        "75-root query_tagged_page (74 flat + 1 nested) must use <= 10 SQL queries (got {q_feed})"
    );
    let q4 = driver.query_count.load(Ordering::SeqCst);
    let _ = feed_budget
        .query_tagged_page(&TaggedPageQuery {
            incoming_summary: Some(IncomingSummarySpec {
                max_descendants: Some(4),
                ..feed_req.incoming_summary.clone().unwrap()
            }),
            ..feed_req
        })
        .unwrap();
    let q_cap = driver.query_count.load(Ordering::SeqCst) - q4;
    // Saturated at depth 1: page (1) + out_edges (1) + root probe (1) + depth-1 LATERAL (1) = 4.
    assert!(
        q_cap <= 4,
        "depth-1-saturated 75-root query_tagged_page must use <= 4 SQL queries (got {q_cap})"
    );

    if let Some((_, live_seed)) = open_live_store_if_configured("q_parity") {
        for (mode, cap) in [("live_cached", 16), ("live_pooler", 0)] {
            let lclock = Arc::new(AtomicI64::new(100));
            let lc = Arc::clone(&lclock);
            let lcfg = live_seed
                .config()
                .clone()
                .with_scope(format!("qp_{mode}"))
                .unwrap()
                .with_statement_cache_capacity(cap)
                .unwrap()
                .with_listen_enabled(false);
            let lpg = PostgresBackend::open(lcfg)
                .unwrap()
                .with_clock(Arc::new(move || lc.load(Ordering::SeqCst)));
            seed_tagged_page_and_tree_fixture(&lpg, &lclock);
            assert_tagged_page_and_tree_parity(mode, &mem, &lpg);
            let lfeed = lpg.with_scope(&format!("qp_feed_{mode}")).unwrap();
            assert_batched_feed_summaries(mode, &lfeed);
        }
    }
}

#[cfg(feature = "postgres-client")]
#[test]
fn live_postgres_tagged_page_and_incoming_tree_explain_and_pooler_if_configured() {
    use async_trait::async_trait;
    use impromptu_postgres_store::{
        PgDriver, PgError, PgIsolation, PgListener, PgRow, PgTx, PgValue, TokioPostgresDriver,
    };
    use impromptu_store::{IncomingTreeQuery, TagExclusion, TaggedPageQuery};
    use std::sync::Mutex;

    type SqlLog = Arc<Mutex<Vec<(String, Vec<PgValue>)>>>;

    struct RecordingDriver {
        inner: Arc<TokioPostgresDriver>,
        log: SqlLog,
    }
    struct RecordingTx {
        inner: Box<dyn PgTx>,
        log: SqlLog,
    }

    #[async_trait]
    impl PgTx for RecordingTx {
        async fn query(&mut self, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
            self.log
                .lock()
                .unwrap()
                .push((sql.to_string(), params.to_vec()));
            self.inner.query(sql, params).await
        }
        async fn execute(&mut self, sql: &str, params: &[PgValue]) -> Result<u64, PgError> {
            self.inner.execute(sql, params).await
        }
        async fn batch_execute(&mut self, sql: &str) -> Result<(), PgError> {
            self.inner.batch_execute(sql).await
        }
        async fn commit(self: Box<Self>) -> Result<(), PgError> {
            self.inner.commit().await
        }
        async fn rollback(self: Box<Self>) -> Result<(), PgError> {
            self.inner.rollback().await
        }
    }

    #[async_trait]
    impl PgDriver for RecordingDriver {
        async fn query(&self, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
            self.log
                .lock()
                .unwrap()
                .push((sql.to_string(), params.to_vec()));
            self.inner.query(sql, params).await
        }
        async fn execute(&self, sql: &str, params: &[PgValue]) -> Result<u64, PgError> {
            self.inner.execute(sql, params).await
        }
        async fn begin_tx(&self, isolation: PgIsolation) -> Result<Box<dyn PgTx>, PgError> {
            let inner = self.inner.begin_tx(isolation).await?;
            Ok(Box::new(RecordingTx {
                inner,
                log: Arc::clone(&self.log),
            }))
        }
        async fn listen(&self, channel: &str) -> Result<Box<dyn PgListener>, PgError> {
            self.inner.listen(channel).await
        }
        async fn close(&self) {
            self.inner.close().await;
        }
    }

    let Some((_, seed)) = open_live_store_if_configured("q_explain") else {
        return;
    };
    let schema = seed.pg_schema().to_string();
    let cfg = seed
        .config()
        .clone()
        .with_scope("explain_scope")
        .unwrap()
        .with_statement_cache_capacity(0)
        .unwrap()
        .with_max_connections(1)
        .unwrap()
        .with_listen_enabled(false);
    let raw = Arc::new(TokioPostgresDriver::new(cfg.clone()).unwrap());
    let log: SqlLog = Arc::new(Mutex::new(Vec::new()));
    let rec = Arc::new(RecordingDriver {
        inner: Arc::clone(&raw),
        log: Arc::clone(&log),
    });
    let backend = PostgresBackend::from_driver(rec, cfg).unwrap();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let qs = format!("\"{schema}\"");
    rt.block_on(async {
        let mut tx = raw.begin_tx(PgIsolation::ReadCommitted).await.unwrap();
        tx.batch_execute(&format!(
            "INSERT INTO {qs}.\"nodes\" (scope, id, tags, owner, body, version, updated_at, deleted) \
             SELECT 'explain_scope', 'n-' || g, ARRAY['message','channel:main'], 'human:a', '{{}}'::jsonb, 1, 1000 + (g / 3), false \
             FROM generate_series(1, 5000) g; \
             INSERT INTO {qs}.\"node_tag_index\" (scope, tag, node_id, source, created_at) \
             SELECT 'explain_scope', 'message', 'n-' || g, '', 1000 + (g / 3) \
             FROM generate_series(1, 5000) g; \
             INSERT INTO {qs}.\"edges\" (scope, src, dst, kind, created_at) \
             SELECT 'explain_scope', 'n-' || g, 'node:n-' || (1 + (g % 10)), 'replies_to', 2000 + (g / 2) \
             FROM generate_series(11, 5000) g; \
             ANALYZE {qs}.\"nodes\"; \
             ANALYZE {qs}.\"node_tag_index\"; \
             ANALYZE {qs}.\"edges\";"
        ))
        .await
        .unwrap();
        tx.commit().await.unwrap();
    });

    log.lock().unwrap().clear();
    let p1 = backend
        .query_tagged_page(&TaggedPageQuery {
            tag: "message".into(),
            exclusion: TagExclusion {
                exclude_tags: vec!["hide".into()],
                ..Default::default()
            },
            limit: Some(25),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(p1.items.len(), 25);
    let p1_sql = std::mem::take(&mut *log.lock().unwrap());
    assert_eq!(p1_sql.len(), 1, "expected 1 SQL query for p1: {p1_sql:?}");

    let p2 = backend
        .query_tagged_page(&TaggedPageQuery {
            tag: "message".into(),
            before_ts: p1.next_before_ts,
            before_id: p1.next_before_id,
            limit: Some(25),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(p2.items.len(), 25);
    let p2_sql = std::mem::take(&mut *log.lock().unwrap());
    assert_eq!(p2_sql.len(), 1, "expected 1 SQL query for p2: {p2_sql:?}");

    let tr = backend
        .query_incoming_tree(&IncomingTreeQuery {
            root_id: "n-1".into(),
            edge_kinds: vec!["replies_to".into()],
            limit: Some(25),
            max_nodes: Some(50),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(tr.items.len(), 25);
    assert!(tr.has_more);
    let tr_sql = std::mem::take(&mut *log.lock().unwrap());
    assert!(
        tr_sql.len() <= 3,
        "expected <= 3 SQL queries for tree: {tr_sql:?}"
    );

    rt.block_on(async {
        let prep = raw
            .query("SELECT COUNT(*) FROM pg_prepared_statements", &[])
            .await
            .unwrap()[0]
            .get_i64(0)
            .unwrap();
        assert_eq!(
            prep, 0,
            "pooler mode must register 0 named prepared statements"
        );

        for (label, (sql, params), expected_idx) in [
            ("tagged_page_head", &p1_sql[0], "idx_node_tag_index_feed"),
            ("tagged_page_cursor", &p2_sql[0], "idx_node_tag_index_feed"),
            (
                "incoming_tree_frontier",
                &tr_sql[0],
                "idx_edges_incoming_chrono",
            ),
        ] {
            assert!(
                !sql.contains("NULLS LAST") && !sql.contains("NULLS FIRST"),
                "{label} must omit NULLS FIRST/LAST on NOT NULL columns: {sql}"
            );
            let rows = raw
                .query(&format!("EXPLAIN (COSTS OFF) {sql}"), params)
                .await
                .unwrap();
            let plan: String = rows
                .iter()
                .map(|r| r.get_text(0).unwrap())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                plan.contains(expected_idx),
                "{label} EXPLAIN must use {expected_idx}:\n{plan}\nSQL: {sql}"
            );
            assert!(
                !plan.contains("Seq Scan"),
                "{label} EXPLAIN must not use Seq Scan:\n{plan}\nSQL: {sql}"
            );
        }
    });

    // Verify `NodeTagEntries` (head, cursor, single-node, coalesced multi-ID `tag: None` and
    // `tag: Some`) and `TagCounts` execute with zero `nodes` table/index scans.
    rt.block_on(async {
        let mut tx = raw.begin_tx(PgIsolation::ReadCommitted).await.unwrap();
        tx.batch_execute(&format!(
            "INSERT INTO {qs}.\"node_tag_index\" (scope, tag, node_id, source, created_at) \
             SELECT 'explain_scope', 'channel:main', 'n-' || g, '', 1000 + (g / 3) \
             FROM generate_series(1, 5000) g \
             ON CONFLICT DO NOTHING; \
             INSERT INTO {qs}.\"node_tag_index\" (scope, tag, node_id, source, created_at) \
             SELECT 'explain_scope', 'channel:ops', 'n-' || g, '', 1000 + (g / 3) \
             FROM generate_series(1, 250) g \
             ON CONFLICT DO NOTHING; \
             ANALYZE {qs}.\"node_tag_index\";"
        ))
        .await
        .unwrap();
        tx.commit().await.unwrap();
    });

    log.lock().unwrap().clear();
    let StoreReadResult::NodeTagEntries(nte_head) = backend
        .read(StoreRead::NodeTagEntries {
            id: None,
            tag: Some("message".into()),
            before_ts: None,
            before_id: None,
            limit: Some(5000),
        })
        .unwrap()
    else {
        panic!("expected NodeTagEntries");
    };
    assert_eq!(nte_head.len(), 5000);
    let nte_head_sql = std::mem::take(&mut *log.lock().unwrap());
    assert_eq!(nte_head_sql.len(), 1);

    let last = &nte_head[24];
    let StoreReadResult::NodeTagEntries(nte_cur) = backend
        .read(StoreRead::NodeTagEntries {
            id: None,
            tag: Some("message".into()),
            before_ts: Some(last.created_at),
            before_id: Some(last.node_id.clone()),
            limit: Some(25),
        })
        .unwrap()
    else {
        panic!("expected NodeTagEntries cursor page");
    };
    assert_eq!(nte_cur.len(), 25);
    let nte_cur_sql = std::mem::take(&mut *log.lock().unwrap());
    assert_eq!(nte_cur_sql.len(), 1);

    let StoreReadResult::NodeTagEntries(nte_one) = backend
        .read(StoreRead::NodeTagEntries {
            id: Some("n-1".into()),
            tag: None,
            before_ts: None,
            before_id: None,
            limit: Some(10),
        })
        .unwrap()
    else {
        panic!("expected single-node NodeTagEntries");
    };
    assert!(!nte_one.is_empty());
    let nte_one_sql = std::mem::take(&mut *log.lock().unwrap());
    assert_eq!(nte_one_sql.len(), 1);

    let StoreReadResult::TagCounts(tc) = backend
        .read(StoreRead::TagCounts {
            prefix: Some("channel:".into()),
        })
        .unwrap()
    else {
        panic!("expected TagCounts");
    };
    assert_eq!(tc.len(), 2);
    let tc_sql = std::mem::take(&mut *log.lock().unwrap());
    assert_eq!(tc_sql.len(), 1);

    let StoreReadResult::Snapshot(snap) = backend
        .read(StoreRead::Snapshot {
            reads: vec![
                StoreRead::NodeTagEntries {
                    id: Some("n-1".into()),
                    tag: None,
                    before_ts: None,
                    before_id: None,
                    limit: Some(2),
                },
                StoreRead::NodeTagEntries {
                    id: Some("n-1".into()),
                    tag: None,
                    before_ts: None,
                    before_id: None,
                    limit: Some(5),
                },
                StoreRead::NodeTagEntries {
                    id: Some("n-2".into()),
                    tag: None,
                    before_ts: None,
                    before_id: None,
                    limit: Some(5),
                },
                StoreRead::NodeTagEntries {
                    id: Some("missing-id".into()),
                    tag: None,
                    before_ts: None,
                    before_id: None,
                    limit: Some(5),
                },
                StoreRead::NodeTagEntries {
                    id: Some("n-1".into()),
                    tag: Some("message".into()),
                    before_ts: None,
                    before_id: None,
                    limit: Some(1),
                },
                StoreRead::NodeTagEntries {
                    id: Some("n-2".into()),
                    tag: Some("message".into()),
                    before_ts: None,
                    before_id: None,
                    limit: Some(1),
                },
            ],
        })
        .unwrap()
    else {
        panic!("expected Snapshot");
    };
    assert_eq!(snap.results.len(), 6);
    let snap_tag_sqls: Vec<(String, Vec<PgValue>)> = std::mem::take(&mut *log.lock().unwrap())
        .into_iter()
        .filter(|(s, _)| s.contains("node_tag_index"))
        .collect();
    assert_eq!(
        snap_tag_sqls.len(),
        2,
        "expected 2 coalesced node_tag_index queries (tag: None + tag: Some), got: {snap_tag_sqls:?}"
    );
    let lateral_sql = snap_tag_sqls
        .iter()
        .find(|(s, _)| s.contains("CROSS JOIN LATERAL"))
        .expect("coalesced tag: None LATERAL query");
    assert!(
        lateral_sql.0.contains("FROM unnest($2::TEXT[]) AS u(id)"),
        "coalesced tag: None must drive LATERAL from unnest: {}",
        lateral_sql.0
    );
    let any_tag_sql = snap_tag_sqls
        .iter()
        .find(|(s, _)| !s.contains("CROSS JOIN LATERAL"))
        .expect("coalesced tag: Some ANY query");

    rt.block_on(async {
        for (label, (sql, params), expected_idx) in [
            (
                "node_tag_entries_head",
                &nte_head_sql[0],
                Some("idx_node_tag_index_feed"),
            ),
            (
                "node_tag_entries_cursor",
                &nte_cur_sql[0],
                Some("idx_node_tag_index_feed"),
            ),
            ("node_tag_entries_single_id", &nte_one_sql[0], None),
            ("tag_counts_prefix", &tc_sql[0], None),
            ("snapshot_coalesced_lateral", lateral_sql, None),
            ("snapshot_coalesced_tag_any", any_tag_sql, None),
        ] {
            assert!(
                !sql.contains("INNER JOIN") && !sql.contains("NOT n.deleted"),
                "{label} must not join nodes or filter NOT n.deleted: {sql}"
            );
            let rows = raw
                .query(&format!("EXPLAIN (COSTS OFF) {sql}"), params)
                .await
                .unwrap();
            let plan: String = rows
                .iter()
                .map(|r| r.get_text(0).unwrap())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                !plan.contains("nodes_pkey")
                    && !plan.contains("idx_nodes_")
                    && !plan.contains("on nodes")
                    && !plan.contains(".\"nodes\""),
                "{label} EXPLAIN must have zero nodes scans:\n{plan}\nSQL: {sql}"
            );
            if let Some(idx) = expected_idx {
                assert!(
                    plan.contains(idx),
                    "{label} EXPLAIN must use {idx}:\n{plan}\nSQL: {sql}"
                );
            }
        }
    });
    drop(backend);
}

#[test]
fn single_reads_drop_begin_commit_and_snapshot_coalesces_subreads_with_parity() {
    use impromptu_store::{EventQuery, MemoryBackend, TaggedPageQuery, MAX_SNAPSHOT_READS};
    use std::sync::atomic::AtomicI64;

    let clock = Arc::new(AtomicI64::new(1_000));
    let mem_clock = Arc::clone(&clock);
    let pg_clock = Arc::clone(&clock);

    let mem = MemoryBackend::new().with_clock(Arc::new(move || mem_clock.load(Ordering::SeqCst)));
    let driver = Arc::new(FakePgDriver::new());
    let cfg = impromptu_postgres_store::PostgresConfig::parse(
        "postgres://localhost/imp?scope=s1_coalesce",
    )
    .unwrap()
    .with_listen_enabled(false);
    let pg = PostgresBackend::from_driver(driver.clone(), cfg)
        .unwrap()
        .with_clock(Arc::new(move || pg_clock.load(Ordering::SeqCst)));
    let other_scope = pg.with_scope("s1_other_scope").unwrap();

    // Seed identical graph + ORM table into MemoryBackend and PostgresBackend, plus a cross-scope
    // node with a colliding ID to verify scope isolation in batched queries.
    let spec = TableSpec {
        name: "s1_items".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("val", ColType::Int),
        ],
        indexes: vec![],
        versioned: true,
    };
    mem.ensure_table_spec(&spec).unwrap();
    pg.ensure_table_spec(&spec).unwrap();

    other_scope
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("cross-only".into()),
                    tags: vec!["msg".into(), "extra".into()],
                    owner: "human:other".into(),
                    body: json!({"scope": "other"}),
                },
                CommitOp::PutNode {
                    id: Some("n-00".into()),
                    tags: vec!["other-scope-tag".into()],
                    owner: "human:other".into(),
                    body: json!({"scope": "other"}),
                },
                CommitOp::PutEdge {
                    actor: "human:other".into(),
                    src: "n-00".into(),
                    dst: Handle::Node("hub".into()),
                    kind: Some("replies_to".into()),
                },
            ],
        )
        .unwrap();

    // Seed 64 live nodes + 1 soft-deleted node + varied tags & edges at deterministic timestamps.
    for i in 0..MAX_SNAPSHOT_READS {
        clock.store(1_000 + i as i64 * 10, Ordering::SeqCst);
        let id = format!("n-{i:02}");
        let mut tags = vec!["bulk".to_string()];
        if i % 2 == 0 {
            tags.push("even".to_string());
        }
        let op = CommitOp::PutNode {
            id: Some(id.clone()),
            tags,
            owner: "human:alice".into(),
            body: json!({"idx": i}),
        };
        mem.commit(&[], std::slice::from_ref(&op)).unwrap();
        pg.commit(&[], &[op]).unwrap();
    }
    // Give `n-00` 6 distinct tags at different timestamps (noisy node) and `n-01` 3 tags.
    for (step, tag) in ["t1", "t2", "t3", "t4", "t5"].iter().enumerate() {
        clock.store(3_000 + step as i64 * 5, Ordering::SeqCst);
        let op = CommitOp::AddTags {
            id: "n-00".into(),
            tags: vec![(*tag).to_string()],
            actor: "human:alice".into(),
        };
        mem.commit(&[], std::slice::from_ref(&op)).unwrap();
        pg.commit(&[], &[op]).unwrap();
    }
    for (step, tag) in ["a1", "a2"].iter().enumerate() {
        clock.store(3_100 + step as i64 * 5, Ordering::SeqCst);
        let op = CommitOp::AddTags {
            id: "n-01".into(),
            tags: vec![(*tag).to_string()],
            actor: "human:alice".into(),
        };
        mem.commit(&[], std::slice::from_ref(&op)).unwrap();
        pg.commit(&[], &[op]).unwrap();
    }

    // Soft-deleted node `n-del`.
    clock.store(4_000, Ordering::SeqCst);
    let create_del = CommitOp::PutNode {
        id: Some("n-del".into()),
        tags: vec!["bulk".into(), "even".into()],
        owner: "human:alice".into(),
        body: json!({"deleted": true}),
    };
    let delete_del = CommitOp::DeleteNode {
        id: "n-del".into(),
        actor: "human:alice".into(),
    };
    mem.commit(&[], std::slice::from_ref(&create_del)).unwrap();
    pg.commit(&[], &[create_del]).unwrap();
    mem.commit(&[], std::slice::from_ref(&delete_del)).unwrap();
    pg.commit(&[], &[delete_del]).unwrap();

    // Edges across kinds (typed, different kind, and untyped `""`) + src/dst directions.
    let edge_ops = [
        ("n-00", "hub", Some("replies_to"), 5_001),
        ("n-00", "hub", Some("mentions"), 5_002),
        ("n-00", "other", Some("replies_to"), 5_003),
        ("n-01", "hub", Some("replies_to"), 5_004),
        ("n-01", "hub", None, 5_005),
        ("n-02", "other", Some("mentions"), 5_006),
    ];
    for (src, dst, kind, ts) in edge_ops {
        clock.store(ts, Ordering::SeqCst);
        let op = CommitOp::PutEdge {
            actor: "human:alice".into(),
            src: src.into(),
            dst: Handle::Node(dst.into()),
            kind: kind.map(str::to_string),
        };
        mem.commit(&[], std::slice::from_ref(&op)).unwrap();
        pg.commit(&[], &[op]).unwrap();
    }

    // Seed ORM table rows.
    clock.store(6_000, Ordering::SeqCst);
    let tbl_ops = [
        CommitOp::TablePut {
            table: "s1_items".into(),
            pk: SqlVal::Text("k1".into()),
            values: BTreeMap::from([("val".into(), SqlVal::Int(42))]),
            actor: "human:alice".into(),
            silent: false,
        },
        CommitOp::TablePut {
            table: "s1_items".into(),
            pk: SqlVal::Text("k2".into()),
            values: BTreeMap::from([("val".into(), SqlVal::Int(99))]),
            actor: "human:alice".into(),
            silent: false,
        },
    ];
    mem.commit(&[], &tbl_ops).unwrap();
    pg.commit(&[], &tbl_ops).unwrap();

    // --- 1. Single-statement non-snapshot reads execute with 0 begin_tx / 0 commit ---
    let single_reads = vec![
        ("Node", StoreRead::Node { id: "n-00".into() }),
        (
            "Nodes",
            StoreRead::Nodes {
                owner: None,
                tags: vec!["even".into()],
                any_tags: vec![],
                exclude_tags: vec![],
                order_by: None,
                limit: Some(10),
            },
        ),
        ("TagCounts", StoreRead::TagCounts { prefix: None }),
        (
            "NodeTagEntries",
            StoreRead::NodeTagEntries {
                id: Some("n-00".into()),
                tag: None,
                before_ts: None,
                before_id: None,
                limit: Some(3),
            },
        ),
        (
            "Edges",
            StoreRead::Edges {
                src: Some("n-00".into()),
                dst: None,
                kind: Some("replies_to".into()),
            },
        ),
        (
            "EventsSince",
            StoreRead::EventsSince {
                since_seq: 0,
                limit: Some(5),
            },
        ),
        ("HeadSeq", StoreRead::HeadSeq),
        ("AfterCursor", StoreRead::AfterCursor),
        ("SyncMeta", StoreRead::SyncMeta),
    ];

    for (label, req) in single_reads {
        let tx_before = driver.begin_tx_calls.load(Ordering::SeqCst);
        let commits_before = driver.commits.load(Ordering::SeqCst);
        let direct_before = driver.direct_query_calls.load(Ordering::SeqCst);
        let pg_res = pg.read(req.clone()).unwrap();
        assert_eq!(
            driver.begin_tx_calls.load(Ordering::SeqCst) - tx_before,
            0,
            "{label} must execute with 0 begin_tx calls"
        );
        assert_eq!(
            driver.commits.load(Ordering::SeqCst) - commits_before,
            0,
            "{label} must execute with 0 tx.commit calls"
        );
        assert_eq!(
            driver.direct_query_calls.load(Ordering::SeqCst) - direct_before,
            1,
            "{label} must execute via 1 PgDriver::query call"
        );
        if !matches!(req, StoreRead::SyncMeta) {
            assert_eq!(pg_res, mem.read(req).unwrap(), "{label} parity mismatch");
        }
    }

    // Plain `query_tagged_page` (no hydration) uses 0 `begin_tx`, while hydrated uses 1 tx.
    let tx0 = driver.begin_tx_calls.load(Ordering::SeqCst);
    let plain_page = pg
        .query_tagged_page(&TaggedPageQuery {
            tag: "bulk".into(),
            limit: Some(5),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(plain_page.items.len(), 5);
    assert_eq!(
        driver.begin_tx_calls.load(Ordering::SeqCst) - tx0,
        0,
        "unhydrated query_tagged_page must not open BEGIN/COMMIT"
    );

    let tx1 = driver.begin_tx_calls.load(Ordering::SeqCst);
    let hyd_page = pg
        .query_tagged_page(&TaggedPageQuery {
            tag: "bulk".into(),
            limit: Some(5),
            include_out_edges: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(hyd_page.items.len(), 5);
    assert_eq!(
        driver.begin_tx_calls.load(Ordering::SeqCst) - tx1,
        1,
        "hydrated query_tagged_page must retain REPEATABLE READ transaction"
    );

    // `try_read_table_spec` runs with 0 `begin_tx` while still reading fresh `store_tables` + rows.
    let tx2 = driver.begin_tx_calls.load(Ordering::SeqCst);
    let got_tbl = pg
        .try_read_table_spec(
            &spec,
            StoreRead::TableGet {
                table: "s1_items".into(),
                pk: SqlVal::Text("k1".into()),
            },
        )
        .unwrap();
    assert!(matches!(got_tbl, Some(StoreReadResult::TableRow(Some(_)))));
    assert_eq!(
        driver.begin_tx_calls.load(Ordering::SeqCst) - tx2,
        0,
        "try_read_table_spec must not wrap READ COMMITTED queries in BEGIN/COMMIT"
    );

    // Multi-page `EventsQuery` and `TableGet`/`TableQuery` via `read()` retain explicit tx.
    let tx3 = driver.begin_tx_calls.load(Ordering::SeqCst);
    let _ = pg
        .read(StoreRead::EventsQuery {
            query: EventQuery {
                since_seq: 0,
                limit: Some(5),
                ..Default::default()
            },
        })
        .unwrap();
    assert_eq!(
        driver.begin_tx_calls.load(Ordering::SeqCst) - tx3,
        1,
        "EventsQuery must retain explicit transaction"
    );

    // --- 2. 64-Node Snapshot executes in 1 REPEATABLE READ tx + 1 batched Node query (+1 SyncMeta) ---
    let reads_64: Vec<StoreRead> = (0..MAX_SNAPSHOT_READS)
        .map(|i| StoreRead::Node {
            id: format!("n-{i:02}"),
        })
        .collect();
    let tx_b = driver.begin_tx_calls.load(Ordering::SeqCst);
    let q_b = driver.query_count.load(Ordering::SeqCst);
    let snap_64_pg = pg
        .read(StoreRead::Snapshot {
            reads: reads_64.clone(),
        })
        .unwrap();
    let snap_64_mem = mem.read(StoreRead::Snapshot { reads: reads_64 }).unwrap();
    assert_eq!(
        driver.begin_tx_calls.load(Ordering::SeqCst) - tx_b,
        1,
        "64-Node Snapshot must run in 1 REPEATABLE READ tx"
    );
    assert_eq!(
        driver.query_count.load(Ordering::SeqCst) - q_b,
        2,
        "64-Node Snapshot must issue exactly 2 SQL queries (1 SyncMeta + 1 batched Node ANY)"
    );
    let (StoreReadResult::Snapshot(pg_s64), StoreReadResult::Snapshot(mem_s64)) =
        (snap_64_pg, snap_64_mem)
    else {
        panic!("expected Snapshot");
    };
    assert_eq!(pg_s64.results, mem_s64.results);
    assert_eq!(pg_s64.seq, mem_s64.seq);

    // --- 3. Edge Case 2: Duplicate, missing, soft-deleted, and cross-scope IDs in Snapshot ---
    let dup_reads = vec![
        StoreRead::Node { id: "n-00".into() },
        StoreRead::Node {
            id: "missing-id".into(),
        },
        StoreRead::Node { id: "n-00".into() },
        StoreRead::Node { id: "n-del".into() },
        StoreRead::Node {
            id: "cross-only".into(),
        },
    ];
    let q_dup = driver.query_count.load(Ordering::SeqCst);
    let dup_pg = pg
        .read(StoreRead::Snapshot {
            reads: dup_reads.clone(),
        })
        .unwrap();
    assert_eq!(
        driver.query_count.load(Ordering::SeqCst) - q_dup,
        2,
        "duplicate/missing/deleted Snapshot must issue 1 SyncMeta + 1 batched Node query"
    );
    let dup_mem = mem.read(StoreRead::Snapshot { reads: dup_reads }).unwrap();
    let (StoreReadResult::Snapshot(pg_dup), StoreReadResult::Snapshot(mem_dup)) = (dup_pg, dup_mem)
    else {
        panic!("expected Snapshot");
    };
    assert_eq!(pg_dup.results, mem_dup.results);
    assert!(matches!(&pg_dup.results[0], StoreReadResult::Node(Some(n)) if n.id == "n-00"));
    assert!(matches!(&pg_dup.results[1], StoreReadResult::Node(None)));
    assert!(matches!(&pg_dup.results[2], StoreReadResult::Node(Some(n)) if n.id == "n-00"));
    assert!(matches!(&pg_dup.results[3], StoreReadResult::Node(None)));
    assert!(matches!(&pg_dup.results[4], StoreReadResult::Node(None)));

    // --- 4. Edge Case 3: Coalesced NodeTagEntries (distinct limits, noisy node, dup IDs, tag groups)
    //        and Edges (src vs dst, kind: None vs Some(k) vs Some("")) ---
    let batch_reads = vec![
        // NodeTagEntries tag: None (noisy n-00 with limit 1 and limit 256, plus n-01 limit 2, deleted, missing)
        StoreRead::NodeTagEntries {
            id: Some("n-00".into()),
            tag: None,
            before_ts: None,
            before_id: None,
            limit: Some(1),
        },
        StoreRead::NodeTagEntries {
            id: Some("n-01".into()),
            tag: None,
            before_ts: None,
            before_id: None,
            limit: Some(2),
        },
        StoreRead::NodeTagEntries {
            id: Some("n-00".into()),
            tag: None,
            before_ts: None,
            before_id: None,
            limit: Some(256),
        },
        StoreRead::NodeTagEntries {
            id: Some("n-del".into()),
            tag: None,
            before_ts: None,
            before_id: None,
            limit: Some(10),
        },
        StoreRead::NodeTagEntries {
            id: Some("cross-only".into()),
            tag: None,
            before_ts: None,
            before_id: None,
            limit: Some(10),
        },
        // NodeTagEntries tag: Some("EVEN") / Some("even") (case-normalized into 1 group)
        StoreRead::NodeTagEntries {
            id: Some("n-00".into()),
            tag: Some("EVEN".into()),
            before_ts: None,
            before_id: None,
            limit: Some(1),
        },
        StoreRead::NodeTagEntries {
            id: Some("n-01".into()),
            tag: Some("even".into()),
            before_ts: None,
            before_id: None,
            limit: Some(1),
        },
        StoreRead::NodeTagEntries {
            id: Some("n-02".into()),
            tag: Some("even".into()),
            before_ts: None,
            before_id: None,
            limit: Some(1),
        },
        // Edges: (src, kind: None), (src, kind: Some("replies_to")), (dst, kind: None),
        //        (dst, kind: Some("replies_to")), (dst, kind: Some(""))
        StoreRead::Edges {
            src: Some("n-00".into()),
            dst: None,
            kind: None,
        },
        StoreRead::Edges {
            src: Some("n-01".into()),
            dst: None,
            kind: None,
        },
        StoreRead::Edges {
            src: Some("n-00".into()),
            dst: None,
            kind: Some("replies_to".into()),
        },
        StoreRead::Edges {
            src: Some("n-01".into()),
            dst: None,
            kind: Some("replies_to".into()),
        },
        StoreRead::Edges {
            src: None,
            dst: Some("node:hub".into()),
            kind: None,
        },
        StoreRead::Edges {
            src: None,
            dst: Some("node:other".into()),
            kind: None,
        },
        StoreRead::Edges {
            src: None,
            dst: Some("node:hub".into()),
            kind: Some("replies_to".into()),
        },
        StoreRead::Edges {
            src: None,
            dst: Some("node:other".into()),
            kind: Some("replies_to".into()),
        },
        StoreRead::Edges {
            src: None,
            dst: Some("node:hub".into()),
            kind: Some(String::new()),
        },
    ];
    let q_batch = driver.query_count.load(Ordering::SeqCst);
    let batch_pg = pg
        .read(StoreRead::Snapshot {
            reads: batch_reads.clone(),
        })
        .unwrap();
    let q_batch_used = driver.query_count.load(Ordering::SeqCst) - q_batch;
    // 1 SyncMeta + 2 NodeTagEntries groups (None, Some("even")) + 5 Edges groups = 8 SQL queries
    // (vs 18 unbatched).
    assert_eq!(
        q_batch_used, 8,
        "17 sub-reads across 7 groups must coalesce to 1 SyncMeta + 7 group queries (got {q_batch_used})"
    );
    let batch_mem = mem
        .read(StoreRead::Snapshot { reads: batch_reads })
        .unwrap();
    let (StoreReadResult::Snapshot(pg_b), StoreReadResult::Snapshot(mem_b)) = (batch_pg, batch_mem)
    else {
        panic!("expected Snapshot");
    };
    assert_eq!(pg_b.results, mem_b.results);
    assert!(matches!(&pg_b.results[0], StoreReadResult::NodeTagEntries(v) if v.len() == 1));
    assert!(matches!(&pg_b.results[1], StoreReadResult::NodeTagEntries(v) if v.len() == 2));
    assert!(matches!(&pg_b.results[2], StoreReadResult::NodeTagEntries(v) if v.len() == 7));

    // --- 5. Edge Case 5: Empty Snapshot, 1-element group, and mixed-variant Snapshot ---
    let q_empty = driver.query_count.load(Ordering::SeqCst);
    let empty_pg = pg.read(StoreRead::Snapshot { reads: vec![] }).unwrap();
    assert_eq!(
        driver.query_count.load(Ordering::SeqCst) - q_empty,
        1,
        "empty Snapshot must issue only 1 SyncMeta query and 0 batched queries"
    );
    assert!(matches!(empty_pg, StoreReadResult::Snapshot(ref s) if s.results.is_empty()));

    let mixed_reads = vec![
        StoreRead::Node { id: "n-00".into() },
        StoreRead::EventsQuery {
            query: EventQuery {
                since_seq: 0,
                limit: Some(3),
                ..Default::default()
            },
        },
        StoreRead::TableGet {
            table: "s1_items".into(),
            pk: SqlVal::Text("k1".into()),
        },
        StoreRead::Node { id: "n-01".into() },
        StoreRead::TableQuery {
            table: "s1_items".into(),
            query: TableQuery::new(),
        },
        StoreRead::Edges {
            src: Some("n-00".into()),
            dst: Some("node:hub".into()),
            kind: None,
        },
        StoreRead::HeadSeq,
    ];
    let mixed_pg = pg
        .read(StoreRead::Snapshot {
            reads: mixed_reads.clone(),
        })
        .unwrap();
    let mixed_mem = mem
        .read(StoreRead::Snapshot { reads: mixed_reads })
        .unwrap();
    let (StoreReadResult::Snapshot(pg_m), StoreReadResult::Snapshot(mem_m)) = (mixed_pg, mixed_mem)
    else {
        panic!("expected Snapshot");
    };
    assert_eq!(pg_m.seq, mem_m.seq);
    assert_eq!(pg_m.results, mem_m.results);

    // --- 6. Edge Case 1: Fail-closed invalid ID / edge-kind / NUL validation in mixed Snapshot ---
    let invalid_cases: Vec<(&str, Vec<StoreRead>)> = vec![
        (
            "empty node id",
            vec![
                StoreRead::Node { id: "n-00".into() },
                StoreRead::Node { id: "   ".into() },
            ],
        ),
        (
            "whitespace node id",
            vec![
                StoreRead::Node { id: "n-00".into() },
                StoreRead::Node {
                    id: "bad id".into(),
                },
            ],
        ),
        (
            "invalid edge kind",
            vec![
                StoreRead::Node { id: "n-00".into() },
                StoreRead::Edges {
                    src: Some("n-00".into()),
                    dst: None,
                    kind: Some("BAD KIND".into()),
                },
            ],
        ),
        (
            "nul in edge endpoint",
            vec![
                StoreRead::Edges {
                    src: Some("n-00".into()),
                    dst: None,
                    kind: None,
                },
                StoreRead::Edges {
                    src: Some("bad\0src".into()),
                    dst: None,
                    kind: None,
                },
            ],
        ),
        (
            "nul in tag entry id",
            vec![
                StoreRead::NodeTagEntries {
                    id: Some("n-00".into()),
                    tag: None,
                    before_ts: None,
                    before_id: None,
                    limit: Some(5),
                },
                StoreRead::NodeTagEntries {
                    id: Some("bad\0id".into()),
                    tag: None,
                    before_ts: None,
                    before_id: None,
                    limit: Some(5),
                },
            ],
        ),
    ];
    for (label, reads) in invalid_cases {
        let tx_inv = driver.begin_tx_calls.load(Ordering::SeqCst);
        let q_inv = driver.query_count.load(Ordering::SeqCst);
        let err = pg
            .read(StoreRead::Snapshot { reads })
            .expect_err(&format!("{label}: Snapshot must fail closed"));
        assert!(!err.is_empty(), "{label}: expected non-empty error");
        assert_eq!(
            driver.begin_tx_calls.load(Ordering::SeqCst) - tx_inv,
            0,
            "{label}: validation failure must reject before opening a transaction"
        );
        assert_eq!(
            driver.query_count.load(Ordering::SeqCst) - q_inv,
            0,
            "{label}: validation failure must issue 0 SQL queries"
        );
    }

    // --- 7. Edge Case 4: Retryable errors retry on autocommit reads & Snapshot; fatal SQL does not ---
    let node_sel = "FROM \"public\".\"nodes\" WHERE scope = $1 AND id = $2 AND NOT deleted";
    driver.fail_next_statements_connection_closed(node_sel, 2, "simulated transient drop");
    let q_r1 = driver.query_count.load(Ordering::SeqCst);
    let tx_r1 = driver.begin_tx_calls.load(Ordering::SeqCst);
    let got_r1 = pg.read(StoreRead::Node { id: "n-00".into() }).unwrap();
    assert!(matches!(got_r1, StoreReadResult::Node(Some(ref n)) if n.id == "n-00"));
    assert_eq!(driver.query_count.load(Ordering::SeqCst) - q_r1, 3);
    assert_eq!(driver.begin_tx_calls.load(Ordering::SeqCst) - tx_r1, 0);

    driver.fail_next_statements_matching(node_sel, 1, "simulated 40001 on autocommit read");
    let q_r2 = driver.query_count.load(Ordering::SeqCst);
    let got_r2 = pg.read(StoreRead::Node { id: "n-00".into() }).unwrap();
    assert!(matches!(got_r2, StoreReadResult::Node(Some(ref n)) if n.id == "n-00"));
    assert_eq!(driver.query_count.load(Ordering::SeqCst) - q_r2, 2);

    // Fatal SQL error must fail on the very first attempt with 0 retries.
    driver.fail_next_statements_query_error(node_sel, 5, "simulated fatal syntax error");
    let q_f = driver.query_count.load(Ordering::SeqCst);
    let fatal_err = pg
        .read(StoreRead::Node { id: "n-00".into() })
        .expect_err("fatal SQL error must fail closed");
    assert!(fatal_err.contains("simulated fatal syntax error"));
    assert_eq!(
        driver.query_count.load(Ordering::SeqCst) - q_f,
        1,
        "fatal SQL error must not be retried"
    );

    // Batched Snapshot `ANY($2::TEXT[])` retries cleanly on transient `40001`/`40P01`.
    driver.fail_next_statements_matching(
        "AND id = ANY($2::TEXT[]) AND NOT deleted",
        2,
        "simulated 40001 during coalesced Snapshot Node batch",
    );
    let retried_snap = pg
        .read(StoreRead::Snapshot {
            reads: vec![
                StoreRead::Node { id: "n-00".into() },
                StoreRead::Node { id: "n-01".into() },
            ],
        })
        .unwrap();
    assert!(matches!(
        retried_snap,
        StoreReadResult::Snapshot(ref s) if s.results.len() == 2
    ));

    // Concurrent peer `drop_table` between catalog lookup and table scan on `try_read_table_spec`:
    // if catalog still exists, `UndefinedTable` fails closed; if table was dropped, returns `Ok(None)`.
    driver.fail_next_statements_undefined_table(
        "FROM \"public\".\"s1_items\"",
        1,
        "relation \"s1_items\" does not exist",
    );
    let still_registered = pg.try_read_table_spec(
        &spec,
        StoreRead::TableGet {
            table: "s1_items".into(),
            pk: SqlVal::Text("k1".into()),
        },
    );
    assert!(
        still_registered.is_err(),
        "UndefinedTable while store_tables still lists the table must fail closed"
    );

    // Repeat core Snapshot coalescing parity on live PostgreSQL when `IMP_TEST_POSTGRES_URL` is set.
    if let Some((_, live_seed)) = open_live_store_if_configured("s1_coalesce_live") {
        let lclock = Arc::new(AtomicI64::new(1_000));
        let lc = Arc::clone(&lclock);
        let lcfg = live_seed
            .config()
            .clone()
            .with_scope("s1_live")
            .unwrap()
            .with_listen_enabled(false);
        let lpg = PostgresBackend::open(lcfg)
            .unwrap()
            .with_clock(Arc::new(move || lc.load(Ordering::SeqCst)));
        let lmem = MemoryBackend::new().with_clock(Arc::new({
            let c = Arc::clone(&lclock);
            move || c.load(Ordering::SeqCst)
        }));
        for i in 0..4 {
            lclock.store(1_000 + i * 10, Ordering::SeqCst);
            let op = CommitOp::PutNode {
                id: Some(format!("ln-{i}")),
                tags: vec!["live".into(), format!("t{i}")],
                owner: "human:live".into(),
                body: json!({"i": i}),
            };
            lmem.commit(&[], std::slice::from_ref(&op)).unwrap();
            lpg.commit(&[], &[op]).unwrap();
        }
        let eop = CommitOp::PutEdge {
            actor: "human:live".into(),
            src: "ln-0".into(),
            dst: Handle::Node("ln-1".into()),
            kind: Some("replies_to".into()),
        };
        lmem.commit(&[], std::slice::from_ref(&eop)).unwrap();
        lpg.commit(&[], &[eop]).unwrap();

        let live_reads = vec![
            StoreRead::Node { id: "ln-0".into() },
            StoreRead::Node {
                id: "missing".into(),
            },
            StoreRead::Node { id: "ln-0".into() },
            StoreRead::NodeTagEntries {
                id: Some("ln-0".into()),
                tag: None,
                before_ts: None,
                before_id: None,
                limit: Some(1),
            },
            StoreRead::NodeTagEntries {
                id: Some("ln-1".into()),
                tag: None,
                before_ts: None,
                before_id: None,
                limit: Some(10),
            },
            StoreRead::NodeTagEntries {
                id: Some("ln-0".into()),
                tag: Some("live".into()),
                before_ts: None,
                before_id: None,
                limit: Some(1),
            },
            StoreRead::NodeTagEntries {
                id: Some("ln-2".into()),
                tag: Some("live".into()),
                before_ts: None,
                before_id: None,
                limit: Some(1),
            },
            StoreRead::Edges {
                src: Some("ln-0".into()),
                dst: None,
                kind: Some("replies_to".into()),
            },
            StoreRead::Edges {
                src: Some("ln-1".into()),
                dst: None,
                kind: Some("replies_to".into()),
            },
            StoreRead::Edges {
                src: None,
                dst: Some("node:ln-1".into()),
                kind: None,
            },
            StoreRead::Edges {
                src: None,
                dst: Some("node:ln-2".into()),
                kind: None,
            },
        ];
        let StoreReadResult::Snapshot(ls_pg) = lpg
            .read(StoreRead::Snapshot {
                reads: live_reads.clone(),
            })
            .unwrap()
        else {
            panic!("expected Snapshot");
        };
        let StoreReadResult::Snapshot(ls_mem) = lmem
            .read(StoreRead::Snapshot { reads: live_reads })
            .unwrap()
        else {
            panic!("expected Snapshot");
        };
        assert_eq!(ls_pg.results, ls_mem.results);
    }
}

#[test]
fn node_tag_entries_and_tag_counts_live_index_parity_across_lifecycle_and_coalescing() {
    use impromptu_store::MemoryBackend;
    use std::sync::atomic::AtomicI64;

    fn run_lifecycle_suite(
        label: &str,
        pg: &PostgresBackend,
        other_scope: &PostgresBackend,
        clock: &Arc<AtomicI64>,
    ) {
        let mc = Arc::clone(clock);
        let mem = MemoryBackend::new().with_clock(Arc::new(move || mc.load(Ordering::SeqCst)));

        // Seed colliding node IDs and tags in a sibling scope to verify tenant isolation.
        other_scope
            .commit(
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("n-a".into()),
                        tags: vec![
                            "state".into(),
                            "channel:other".into(),
                            "sibling-only".into(),
                        ],
                        owner: "human:other".into(),
                        body: json!({"s": "other"}),
                    },
                    CommitOp::PutNode {
                        id: Some("other-only".into()),
                        tags: vec!["channel:alpha".into(), "state".into()],
                        owner: "human:other".into(),
                        body: json!({"s": "other"}),
                    },
                ],
            )
            .unwrap();

        let apply = |ts: i64, pre: &[Precondition], ops: &[CommitOp]| {
            clock.store(ts, Ordering::SeqCst);
            mem.commit(pre, ops).unwrap();
            pg.commit(pre, ops).unwrap();
        };

        let assert_reads_match = |phase: &str| {
            let probes = vec![
                StoreRead::TagCounts { prefix: None },
                StoreRead::TagCounts {
                    prefix: Some("channel:".into()),
                },
                StoreRead::TagCounts {
                    prefix: Some("CHANNEL:".into()),
                },
                StoreRead::TagCounts {
                    prefix: Some("no-match:".into()),
                },
                StoreRead::NodeTagEntries {
                    id: None,
                    tag: None,
                    before_ts: None,
                    before_id: None,
                    limit: Some(100),
                },
                StoreRead::NodeTagEntries {
                    id: None,
                    tag: Some("state".into()),
                    before_ts: None,
                    before_id: None,
                    limit: Some(100),
                },
                StoreRead::NodeTagEntries {
                    id: None,
                    tag: Some("state".into()),
                    before_ts: Some(2_500),
                    before_id: None,
                    limit: Some(100),
                },
                StoreRead::NodeTagEntries {
                    id: Some("n-a".into()),
                    tag: None,
                    before_ts: None,
                    before_id: None,
                    limit: Some(100),
                },
                StoreRead::NodeTagEntries {
                    id: Some("n-b".into()),
                    tag: None,
                    before_ts: None,
                    before_id: None,
                    limit: Some(100),
                },
                StoreRead::NodeTagEntries {
                    id: Some("n-c".into()),
                    tag: None,
                    before_ts: None,
                    before_id: None,
                    limit: Some(100),
                },
                // Coalesced Snapshot: duplicate IDs with distinct & equal limits, deleted, missing,
                // empty-tag live node, sibling-scope-only ID, plus tag: Some group.
                StoreRead::Snapshot {
                    reads: vec![
                        StoreRead::NodeTagEntries {
                            id: Some("n-a".into()),
                            tag: None,
                            before_ts: None,
                            before_id: None,
                            limit: Some(1),
                        },
                        StoreRead::NodeTagEntries {
                            id: Some("n-a".into()),
                            tag: None,
                            before_ts: None,
                            before_id: None,
                            limit: Some(10),
                        },
                        StoreRead::NodeTagEntries {
                            id: Some("n-a".into()),
                            tag: None,
                            before_ts: None,
                            before_id: None,
                            limit: Some(10),
                        },
                        StoreRead::NodeTagEntries {
                            id: Some("n-b".into()),
                            tag: None,
                            before_ts: None,
                            before_id: None,
                            limit: Some(10),
                        },
                        StoreRead::NodeTagEntries {
                            id: Some("n-c".into()),
                            tag: None,
                            before_ts: None,
                            before_id: None,
                            limit: Some(10),
                        },
                        StoreRead::NodeTagEntries {
                            id: Some("n-empty".into()),
                            tag: None,
                            before_ts: None,
                            before_id: None,
                            limit: Some(10),
                        },
                        StoreRead::NodeTagEntries {
                            id: Some("missing-node".into()),
                            tag: None,
                            before_ts: None,
                            before_id: None,
                            limit: Some(10),
                        },
                        StoreRead::NodeTagEntries {
                            id: Some("other-only".into()),
                            tag: None,
                            before_ts: None,
                            before_id: None,
                            limit: Some(10),
                        },
                        StoreRead::NodeTagEntries {
                            id: Some("n-a".into()),
                            tag: Some("STATE".into()),
                            before_ts: None,
                            before_id: None,
                            limit: Some(1),
                        },
                        StoreRead::NodeTagEntries {
                            id: Some("n-b".into()),
                            tag: Some("state".into()),
                            before_ts: None,
                            before_id: None,
                            limit: Some(1),
                        },
                        StoreRead::NodeTagEntries {
                            id: Some("n-a".into()),
                            tag: Some("state".into()),
                            before_ts: None,
                            before_id: None,
                            limit: Some(1),
                        },
                    ],
                },
                // Empty snapshot.
                StoreRead::Snapshot { reads: vec![] },
            ];
            for probe in probes {
                let got_pg = pg.read(probe.clone()).unwrap();
                let got_mem = mem.read(probe.clone()).unwrap();
                match (got_pg, got_mem) {
                    (StoreReadResult::Snapshot(ps), StoreReadResult::Snapshot(ms)) => {
                        assert_eq!(
                            ps.seq, ms.seq,
                            "{label}/{phase}: snapshot seq mismatch for {probe:?}"
                        );
                        assert_eq!(
                            ps.events_floor_seq, ms.events_floor_seq,
                            "{label}/{phase}: snapshot floor mismatch for {probe:?}"
                        );
                        assert_eq!(
                            ps.results, ms.results,
                            "{label}/{phase}: snapshot results mismatch for {probe:?}"
                        );
                    }
                    (gp, gm) => {
                        assert_eq!(gp, gm, "{label}/{phase}: parity mismatch for {probe:?}");
                    }
                }
            }
        };

        // 1. Create nodes (including shared timestamps for cursor tie-breaking + empty-tag node).
        apply(
            1_000,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("n-a".into()),
                    tags: vec![
                        "state".into(),
                        "channel:alpha".into(),
                        "channel:beta".into(),
                        "keep".into(),
                    ],
                    owner: "human:alice".into(),
                    body: json!({"v": 1}),
                },
                CommitOp::PutNode {
                    id: Some("n-b".into()),
                    tags: vec!["state".into(), "channel:alpha".into()],
                    owner: "human:alice".into(),
                    body: json!({"v": 1}),
                },
                CommitOp::PutNode {
                    id: Some("n-c".into()),
                    tags: vec!["state".into(), "channel:gamma".into()],
                    owner: "human:alice".into(),
                    body: json!({"v": 1}),
                },
                CommitOp::PutNode {
                    id: Some("n-empty".into()),
                    tags: vec![],
                    owner: "human:alice".into(),
                    body: json!({"v": 1}),
                },
            ],
        );
        assert_reads_match("after_create");

        // 2. Cursor pagination across identical `created_at` timestamps (before_ts + before_id
        //    and before_ts-only).
        let mut cursor: Option<(i64, String)> = None;
        let mut pg_pages = Vec::new();
        let mut mem_pages = Vec::new();
        for _ in 0..10 {
            let req = StoreRead::NodeTagEntries {
                id: None,
                tag: Some("state".into()),
                before_ts: cursor.as_ref().map(|(ts, _)| *ts),
                before_id: cursor.as_ref().map(|(_, id)| id.clone()),
                limit: Some(1),
            };
            let StoreReadResult::NodeTagEntries(p) = pg.read(req.clone()).unwrap() else {
                panic!("expected NodeTagEntries");
            };
            let StoreReadResult::NodeTagEntries(m) = mem.read(req).unwrap() else {
                panic!("expected NodeTagEntries");
            };
            assert_eq!(p, m, "{label}: cursor page mismatch at {cursor:?}");
            if let Some(last) = p.last() {
                cursor = Some((last.created_at, last.node_id.clone()));
                pg_pages.extend(p);
                mem_pages.extend(m);
            } else {
                break;
            }
        }
        assert_eq!(pg_pages.len(), 3, "{label}: expected 3 paged state entries");
        assert_eq!(pg_pages, mem_pages);

        // 3. Tag replace via PutNode (overwrite drops channel:beta & keep, adds channel:delta) +
        //    AddTags + RemoveTags.
        apply(
            2_000,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("n-a".into()),
                    tags: vec![
                        "state".into(),
                        "channel:alpha".into(),
                        "channel:delta".into(),
                    ],
                    owner: "human:alice".into(),
                    body: json!({"v": 2}),
                },
                CommitOp::AddTags {
                    id: "n-b".into(),
                    tags: vec!["channel:delta".into(), "ephemeral".into()],
                    actor: "human:bob".into(),
                },
                CommitOp::RemoveTags {
                    id: "n-b".into(),
                    tags: vec!["ephemeral".into()],
                    actor: "human:bob".into(),
                },
            ],
        );
        assert_reads_match("after_tag_replace_add_remove");

        // 4. Soft-delete n-a and n-b; verify NodeTagEntries & TagCounts immediately purge them.
        apply(
            3_000,
            &[],
            &[
                CommitOp::DeleteNode {
                    id: "n-a".into(),
                    actor: "human:alice".into(),
                },
                CommitOp::DeleteNode {
                    id: "n-b".into(),
                    actor: "human:alice".into(),
                },
            ],
        );
        assert_reads_match("after_soft_delete");

        // 5. Undelete n-a via PutNode (new tags), undelete n-b via PutNode (empty tags), and
        //    soft-delete + recreate n-c via PatchNode create-if-absent over tombstone.
        apply(
            4_000,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("n-a".into()),
                    tags: vec!["state".into(), "channel:revived".into()],
                    owner: "human:alice".into(),
                    body: json!({"v": 3}),
                },
                CommitOp::PutNode {
                    id: Some("n-b".into()),
                    tags: vec![],
                    owner: "human:alice".into(),
                    body: json!({"v": 3}),
                },
                CommitOp::DeleteNode {
                    id: "n-c".into(),
                    actor: "human:alice".into(),
                },
            ],
        );
        assert_reads_match("after_undelete_put");

        apply(
            5_000,
            &[Precondition::NodeVersion {
                id: "n-c".into(),
                expected: 0,
            }],
            &[CommitOp::PatchNode {
                id: "n-c".into(),
                patch: json!({"revived_by_patch": true}),
                actor: "human:alice".into(),
            }],
        );
        assert_reads_match("after_undelete_patch");
    }

    let clock = Arc::new(AtomicI64::new(1_000));
    let pc = Arc::clone(&clock);
    let drv = Arc::new(FakePgDriver::new());
    let cfg = impromptu_postgres_store::PostgresConfig::parse(
        "postgres://localhost/imp?scope=nte_live_idx",
    )
    .unwrap()
    .with_listen_enabled(false);
    let pg = PostgresBackend::from_driver(drv, cfg)
        .unwrap()
        .with_clock(Arc::new(move || pc.load(Ordering::SeqCst)));
    let other = pg.with_scope("nte_other_scope").unwrap();
    run_lifecycle_suite("fake", &pg, &other, &clock);

    if let Some((_, live_seed)) = open_live_store_if_configured("nte_live_idx") {
        let lclock = Arc::new(AtomicI64::new(1_000));
        let lpc = Arc::clone(&lclock);
        let lcfg = live_seed
            .config()
            .clone()
            .with_scope("nte_live_a")
            .unwrap()
            .with_listen_enabled(false);
        let lpg = PostgresBackend::open(lcfg)
            .unwrap()
            .with_clock(Arc::new(move || lpc.load(Ordering::SeqCst)));
        let lother = lpg.with_scope("nte_live_b").unwrap();
        run_lifecycle_suite("live", &lpg, &lother, &lclock);
    }
}

#[test]
fn events_query_sql_pushdown_parity_and_edge_cases() {
    use impromptu_store::{
        EventFilter, EventQuery, MemoryBackend, MAX_EVENT_QUERY_CLAUSES, MAX_EVENT_QUERY_KINDS,
        MAX_EVENT_QUERY_TARGETS,
    };
    use std::sync::atomic::AtomicI64;

    fn seed_edge_events(backend: &dyn StoreBackend, clock: &AtomicI64) {
        let cases: &[(&str, &str, i64, serde_json::Value)] = &[
            (
                "k_obj",
                "t-0",
                1_000,
                json!({"kind": "alpha", "body": "strip-me", "nested": {"body": 1}, "keep": true}),
            ),
            (
                "k_num_kind",
                "t-1",
                1_100,
                json!({"kind": 1, "body": "num-body"}),
            ),
            (
                "k_bool_kind",
                "t-2",
                1_200,
                json!({"kind": true, "body": "bool-body"}),
            ),
            (
                "k_null_kind",
                "t-3",
                1_300,
                json!({"kind": null, "body": "null-body"}),
            ),
            ("k_arr", "t-4", 1_400, json!(["body", "keep", {"body": 2}])),
            ("k_str", "t-5", 1_500, json!("body")),
            ("k_int", "t-6", 1_600, json!(42)),
            ("k_bool", "t-7", 1_700, json!(true)),
            ("k_null", "t-8", 1_800, json!(null)),
            (
                "k_dup_target",
                "t-dup",
                1_900,
                json!({"kind": "alpha", "body": "dup-target-body"}),
            ),
            (
                "k_bulk",
                "t-20",
                2_000,
                json!({"kind": "beta", "body": "bulk-20"}),
            ),
            (
                "k_bulk",
                "t-4095",
                2_500,
                json!({"kind": "beta", "body": "bulk-4095"}),
            ),
        ];
        for (kind, target, ts, payload) in cases {
            clock.store(*ts, Ordering::SeqCst);
            let op = CommitOp::EmitEvent {
                kind: (*kind).into(),
                actor: "agent:eq".into(),
                target: (*target).into(),
                payload: payload.clone(),
            };
            backend.commit(&[], &[op]).unwrap();
        }
    }

    fn assert_eq_parity(label: &str, mem: &dyn StoreBackend, pg: &dyn StoreBackend, q: EventQuery) {
        let m = mem
            .read(StoreRead::EventsQuery { query: q.clone() })
            .unwrap_or_else(|e| panic!("{label}: mem failed: {e}"));
        let p = pg
            .read(StoreRead::EventsQuery { query: q })
            .unwrap_or_else(|e| panic!("{label}: pg failed: {e}"));
        assert_eq!(p, m, "{label}: EventsQuery parity mismatch");
    }

    fn assert_edge_case_suite(mem: &dyn StoreBackend, pg: &dyn StoreBackend) {
        // 1. JSONB dialect traps: omit_payload_body on objects, arrays with "body", scalars, null, nested body.
        assert_eq_parity(
            "all_omit_body_true_asc",
            mem,
            pg,
            EventQuery {
                omit_payload_body: true,
                ..Default::default()
            },
        );
        assert_eq_parity(
            "all_omit_body_true_desc",
            mem,
            pg,
            EventQuery {
                omit_payload_body: true,
                descending: true,
                ..Default::default()
            },
        );
        assert_eq_parity(
            "all_omit_body_false",
            mem,
            pg,
            EventQuery {
                omit_payload_body: false,
                ..Default::default()
            },
        );
        // Spot-check that array/scalar/null/nested body survived omit_payload_body intact.
        let StoreReadResult::Events(stripped) = pg
            .read(StoreRead::EventsQuery {
                query: EventQuery {
                    omit_payload_body: true,
                    ..Default::default()
                },
            })
            .unwrap()
        else {
            panic!("expected Events");
        };
        let by_kind: BTreeMap<&str, &serde_json::Value> = stripped
            .iter()
            .map(|e| (e.kind.as_str(), &e.payload))
            .collect();
        assert_eq!(
            by_kind["k_obj"],
            &json!({"kind": "alpha", "nested": {"body": 1}, "keep": true})
        );
        assert_eq!(by_kind["k_arr"], &json!(["body", "keep", {"body": 2}]));
        assert_eq!(by_kind["k_str"], &json!("body"));
        assert_eq!(by_kind["k_int"], &json!(42));
        assert_eq!(by_kind["k_bool"], &json!(true));
        assert_eq!(by_kind["k_null"], &json!(null));

        // 2. payload_kind string-type guard: "1", "true", "null" must not match non-string JSONB values.
        for pk in ["alpha", "beta", "1", "true", "null", "missing"] {
            assert_eq_parity(
                &format!("payload_kind_{pk}"),
                mem,
                pg,
                EventQuery {
                    any_of: vec![EventFilter {
                        payload_kind: Some(pk.into()),
                        ..Default::default()
                    }],
                    omit_payload_body: true,
                    ..Default::default()
                },
            );
        }

        // 3. Clause & bound combinations.
        assert_eq_parity(
            "empty_filter_clause_matches_all",
            mem,
            pg,
            EventQuery {
                any_of: vec![
                    EventFilter {
                        kinds: vec!["never_matches".into()],
                        ..Default::default()
                    },
                    EventFilter::default(),
                ],
                ..Default::default()
            },
        );
        assert_eq_parity(
            "mixed_clauses_and_created_at_bounds",
            mem,
            pg,
            EventQuery {
                since_seq: 1,
                max_seq: Some(11),
                min_created_at: Some(1_100),
                max_created_at: Some(2_000),
                any_of: vec![
                    EventFilter {
                        kinds: vec!["k_dup_target".into(), "k_obj".into()],
                        targets: vec![
                            "".into(),
                            "".into(),
                            "t-dup".into(),
                            "t-dup".into(),
                            "t-0".into(),
                        ],
                        payload_kind: Some("alpha".into()),
                        min_created_at: Some(1_800),
                    },
                    EventFilter {
                        kinds: vec!["k_arr".into(), "k_bulk".into()],
                        targets: vec!["t-4".into(), "t-20".into()],
                        min_created_at: Some(1_400),
                        ..Default::default()
                    },
                ],
                omit_payload_body: true,
                descending: true,
                limit: Some(50),
            },
        );

        // Empty-string target filter ("") and duplicates must match cleanly without SQL error.
        assert_eq_parity(
            "empty_string_target_only",
            mem,
            pg,
            EventQuery {
                any_of: vec![EventFilter {
                    targets: vec!["".into(), "".into()],
                    ..Default::default()
                }],
                ..Default::default()
            },
        );

        // 4. Bulk targets (> 16 and exact MAX_EVENT_QUERY_TARGETS = 4_096, with duplicates and "").
        let mut targets_25: Vec<String> = (0..22).map(|i| format!("t-{i}")).collect();
        targets_25.push("t-20".into());
        targets_25.push("".into());
        targets_25.push("t-missing".into());
        assert_eq_parity(
            "bulk_targets_25",
            mem,
            pg,
            EventQuery {
                any_of: vec![EventFilter {
                    targets: targets_25,
                    ..Default::default()
                }],
                omit_payload_body: true,
                ..Default::default()
            },
        );

        let targets_4096: Vec<String> = (0..MAX_EVENT_QUERY_TARGETS)
            .map(|i| format!("t-{i}"))
            .collect();
        assert_eq_parity(
            "bulk_targets_4096",
            mem,
            pg,
            EventQuery {
                any_of: vec![EventFilter {
                    targets: targets_4096,
                    ..Default::default()
                }],
                omit_payload_body: true,
                descending: true,
                ..Default::default()
            },
        );

        // 5. Boundary ranges and limit clamping.
        for (label, q) in [
            (
                "since_seq_i64_max",
                EventQuery {
                    since_seq: i64::MAX as u64,
                    ..Default::default()
                },
            ),
            (
                "since_seq_u64_max",
                EventQuery {
                    since_seq: u64::MAX,
                    ..Default::default()
                },
            ),
            (
                "empty_range_seq",
                EventQuery {
                    since_seq: 5,
                    max_seq: Some(5),
                    ..Default::default()
                },
            ),
            (
                "empty_range_created_at",
                EventQuery {
                    min_created_at: Some(2_000),
                    max_created_at: Some(1_500),
                    ..Default::default()
                },
            ),
            (
                "limit_zero_clamps_to_1",
                EventQuery {
                    limit: Some(0),
                    ..Default::default()
                },
            ),
            (
                "limit_huge_clamps_to_5000",
                EventQuery {
                    limit: Some(99_999),
                    ..Default::default()
                },
            ),
        ] {
            assert_eq_parity(label, mem, pg, q);
        }

        // 6. validate() bounds fail closed.
        let too_many_clauses = EventQuery {
            any_of: vec![EventFilter::default(); MAX_EVENT_QUERY_CLAUSES + 1],
            ..Default::default()
        };
        assert!(pg
            .read(StoreRead::EventsQuery {
                query: too_many_clauses
            })
            .is_err());
        let too_many_kinds = EventQuery {
            any_of: vec![EventFilter {
                kinds: (0..=MAX_EVENT_QUERY_KINDS)
                    .map(|i| format!("k-{i}"))
                    .collect(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(pg
            .read(StoreRead::EventsQuery {
                query: too_many_kinds
            })
            .is_err());
        let too_many_targets = EventQuery {
            any_of: vec![EventFilter {
                targets: (0..=MAX_EVENT_QUERY_TARGETS)
                    .map(|i| format!("t-{i}"))
                    .collect(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(pg
            .read(StoreRead::EventsQuery {
                query: too_many_targets
            })
            .is_err());

        // 7. NUL byte rejection (direct and inside Snapshot).
        let nul_queries = [
            (
                "nul_in_kinds",
                EventQuery {
                    any_of: vec![EventFilter {
                        kinds: vec!["ok".into(), "bad\0kind".into()],
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ),
            (
                "nul_in_targets",
                EventQuery {
                    any_of: vec![EventFilter {
                        targets: vec!["t-0".into(), "bad\0target".into()],
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ),
            (
                "nul_in_payload_kind",
                EventQuery {
                    any_of: vec![EventFilter {
                        payload_kind: Some("bad\0pk".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ),
        ];
        for (label, nq) in nul_queries {
            assert!(
                pg.read(StoreRead::EventsQuery { query: nq.clone() })
                    .is_err(),
                "{label}: direct EventsQuery must reject NUL"
            );
            assert!(
                pg.read(StoreRead::Snapshot {
                    reads: vec![StoreRead::HeadSeq, StoreRead::EventsQuery { query: nq },],
                })
                .is_err(),
                "{label}: Snapshot EventsQuery must reject NUL"
            );
        }
    }

    // --- A. Hermetic FakePgDriver parity, multi-scope isolation, NUL pre-validation & query counts ---
    let clock = Arc::new(AtomicI64::new(1_000));
    let mem_clock = Arc::clone(&clock);
    let pg_clock = Arc::clone(&clock);
    let mem = MemoryBackend::new().with_clock(Arc::new(move || mem_clock.load(Ordering::SeqCst)));
    let driver = Arc::new(FakePgDriver::new());
    let cfg = impromptu_postgres_store::PostgresConfig::parse(
        "postgres://localhost/imp?scope=eq_primary",
    )
    .unwrap()
    .with_listen_enabled(false);
    let pg = PostgresBackend::from_driver(driver.clone(), cfg)
        .unwrap()
        .with_clock(Arc::new(move || pg_clock.load(Ordering::SeqCst)));

    let other_cfg =
        impromptu_postgres_store::PostgresConfig::parse("postgres://localhost/imp?scope=eq_other")
            .unwrap()
            .with_listen_enabled(false);
    let pg_other = PostgresBackend::from_driver(driver.clone(), other_cfg).unwrap();
    // Seed overlapping events in another scope; primary queries must never see them.
    seed_edge_events(&pg_other, &AtomicI64::new(1_000));

    seed_edge_events(&mem, &clock);
    seed_edge_events(&pg, &clock);
    assert_edge_case_suite(&mem, &pg);

    // Snapshot NUL rejection must fail before opening a transaction or issuing SQL.
    for (label, bad_q) in [
        (
            "snap_nul_kind",
            EventQuery {
                any_of: vec![EventFilter {
                    kinds: vec!["bad\0k".into()],
                    ..Default::default()
                }],
                ..Default::default()
            },
        ),
        (
            "snap_nul_target",
            EventQuery {
                any_of: vec![EventFilter {
                    targets: vec!["bad\0t".into()],
                    ..Default::default()
                }],
                ..Default::default()
            },
        ),
        (
            "snap_nul_payload_kind",
            EventQuery {
                any_of: vec![EventFilter {
                    payload_kind: Some("bad\0pk".into()),
                    ..Default::default()
                }],
                ..Default::default()
            },
        ),
    ] {
        let tx0 = driver.begin_tx_calls.load(Ordering::SeqCst);
        let q0 = driver.query_count.load(Ordering::SeqCst);
        assert!(
            pg.read(StoreRead::Snapshot {
                reads: vec![StoreRead::HeadSeq, StoreRead::EventsQuery { query: bad_q }],
            })
            .is_err(),
            "{label}: expected Snapshot error"
        );
        assert_eq!(
            driver.begin_tx_calls.load(Ordering::SeqCst) - tx0,
            0,
            "{label}: Snapshot must reject before BEGIN"
        );
        assert_eq!(
            driver.query_count.load(Ordering::SeqCst) - q0,
            0,
            "{label}: Snapshot must reject with 0 SQL queries"
        );
    }

    // --- B. 1-query SQL pushdown over >1,000 non-matching rows & multi-page >1,000 matching rows ---
    let mut noise_ops = Vec::with_capacity(1_250);
    for i in 0..1_250 {
        noise_ops.push(CommitOp::EmitEvent {
            kind: "noise.put".into(),
            actor: "agent:eq".into(),
            target: format!("noise-{i}"),
            payload: json!({"body": "heavy-noise-body", "idx": i}),
        });
    }
    clock.store(3_000, Ordering::SeqCst);
    mem.commit(&[], &noise_ops).unwrap();
    pg.commit(&[], &noise_ops).unwrap();

    let mut match_ops = Vec::with_capacity(1_350);
    for i in 0..1_350 {
        match_ops.push(CommitOp::EmitEvent {
            kind: "signal.match".into(),
            actor: "agent:eq".into(),
            target: format!("sig-{i}"),
            payload: json!({"kind": "sig", "body": format!("b-{i}"), "idx": i}),
        });
    }
    clock.store(4_000, Ordering::SeqCst);
    mem.commit(&[], &match_ops).unwrap();
    pg.commit(&[], &match_ops).unwrap();

    // 0 matching rows across >2,600 total events must execute in exactly 1 SQL query & 1 explicit tx.
    let eq0 = driver.event_query_count("public", "eq_primary");
    let tx0 = driver.begin_tx_calls.load(Ordering::SeqCst);
    let StoreReadResult::Events(empty_res) = pg
        .read(StoreRead::EventsQuery {
            query: EventQuery {
                any_of: vec![EventFilter {
                    kinds: vec!["compaction.done".into()],
                    ..Default::default()
                }],
                omit_payload_body: true,
                limit: Some(500),
                ..Default::default()
            },
        })
        .unwrap()
    else {
        panic!("expected Events");
    };
    assert!(empty_res.is_empty());
    assert_eq!(
        driver.event_query_count("public", "eq_primary") - eq0,
        1,
        "0-match EventsQuery across >1,000 non-matching rows must issue exactly 1 SQL query"
    );
    assert_eq!(
        driver.begin_tx_calls.load(Ordering::SeqCst) - tx0,
        1,
        "EventsQuery must retain 1 explicit transaction"
    );

    // Small match set (1 row) after >1,250 non-matching rows must execute in 1 SQL query.
    let eq1 = driver.event_query_count("public", "eq_primary");
    assert_eq_parity(
        "single_match_after_noise",
        &mem,
        &pg,
        EventQuery {
            any_of: vec![EventFilter {
                kinds: vec!["signal.match".into()],
                targets: vec!["sig-1349".into()],
                ..Default::default()
            }],
            omit_payload_body: true,
            limit: Some(50),
            ..Default::default()
        },
    );
    assert_eq!(
        driver.event_query_count("public", "eq_primary") - eq1,
        1,
        "<= 1,000 matches across >1,000 non-matching rows must issue exactly 1 SQL query"
    );

    // Exactly 1,000 matches requested from 1,350 matching rows must issue 1 SQL query.
    let eq_exact = driver.event_query_count("public", "eq_primary");
    assert_eq_parity(
        "exact_page_1000",
        &mem,
        &pg,
        EventQuery {
            any_of: vec![EventFilter {
                kinds: vec!["signal.match".into()],
                ..Default::default()
            }],
            omit_payload_body: false,
            limit: Some(1_000),
            ..Default::default()
        },
    );
    assert_eq!(
        driver.event_query_count("public", "eq_primary") - eq_exact,
        1,
        "limit=1000 with >=1000 matches must stop after 1 bounded page query"
    );

    // Multi-page >1,000 matching rows in both ASC and DESC, with omit_payload_body true and false.
    for omit in [false, true] {
        for descending in [false, true] {
            let eq_p = driver.event_query_count("public", "eq_primary");
            let tx_p = driver.begin_tx_calls.load(Ordering::SeqCst);
            let q = EventQuery {
                any_of: vec![EventFilter {
                    kinds: vec!["signal.match".into()],
                    payload_kind: Some("sig".into()),
                    ..Default::default()
                }],
                omit_payload_body: omit,
                descending,
                limit: Some(2_500),
                ..Default::default()
            };
            assert_eq_parity(
                &format!("multipage_omit_{omit}_desc_{descending}"),
                &mem,
                &pg,
                q,
            );
            assert_eq!(
                driver.event_query_count("public", "eq_primary") - eq_p,
                2,
                "1,350 matches with page cap 1,000 must issue exactly 2 SQL queries"
            );
            assert_eq!(
                driver.begin_tx_calls.load(Ordering::SeqCst) - tx_p,
                1,
                "multi-page EventsQuery must stay in 1 explicit transaction"
            );
        }
    }

    // --- C. Repeat full parity, NUL rejection, 4,096 targets & multi-page against live PG ---
    if let Some((_, live_seed)) = open_live_store_if_configured("eq_parity_live") {
        let lclock = Arc::new(AtomicI64::new(1_000));
        let lc_pg = Arc::clone(&lclock);
        let lc_mem = Arc::clone(&lclock);
        let lcfg = live_seed
            .config()
            .clone()
            .with_scope("eq_live_a")
            .unwrap()
            .with_listen_enabled(false);
        let lpg = PostgresBackend::open(lcfg)
            .unwrap()
            .with_clock(Arc::new(move || lc_pg.load(Ordering::SeqCst)));
        let lcfg_other = live_seed
            .config()
            .clone()
            .with_scope("eq_live_b")
            .unwrap()
            .with_listen_enabled(false);
        let lpg_other = PostgresBackend::open(lcfg_other).unwrap();
        seed_edge_events(&lpg_other, &AtomicI64::new(1_000));

        let lmem = MemoryBackend::new().with_clock(Arc::new(move || lc_mem.load(Ordering::SeqCst)));
        seed_edge_events(&lmem, &lclock);
        seed_edge_events(&lpg, &lclock);
        assert_edge_case_suite(&lmem, &lpg);

        lclock.store(4_000, Ordering::SeqCst);
        lmem.commit(&[], &match_ops).unwrap();
        lpg.commit(&[], &match_ops).unwrap();
        for omit in [false, true] {
            for descending in [false, true] {
                assert_eq_parity(
                    &format!("live_multipage_omit_{omit}_desc_{descending}"),
                    &lmem,
                    &lpg,
                    EventQuery {
                        any_of: vec![EventFilter {
                            kinds: vec!["signal.match".into()],
                            payload_kind: Some("sig".into()),
                            ..Default::default()
                        }],
                        omit_payload_body: omit,
                        descending,
                        limit: Some(2_500),
                        ..Default::default()
                    },
                );
            }
        }
    }
}

#[cfg(feature = "postgres-client")]
#[test]
fn live_postgres_events_query_bulk_targets_explain_if_configured() {
    use async_trait::async_trait;
    use impromptu_postgres_store::{
        PgDriver, PgError, PgIsolation, PgListener, PgRow, PgTx, PgValue, TokioPostgresDriver,
    };
    use impromptu_store::{EventFilter, EventQuery, MAX_EVENT_QUERY_TARGETS};
    use std::sync::Mutex;

    type SqlLog = Arc<Mutex<Vec<(String, Vec<PgValue>)>>>;

    struct RecordingDriver {
        inner: Arc<TokioPostgresDriver>,
        log: SqlLog,
    }
    struct RecordingTx {
        inner: Box<dyn PgTx>,
        log: SqlLog,
    }

    #[async_trait]
    impl PgTx for RecordingTx {
        async fn query(&mut self, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
            self.log
                .lock()
                .unwrap()
                .push((sql.to_string(), params.to_vec()));
            self.inner.query(sql, params).await
        }
        async fn execute(&mut self, sql: &str, params: &[PgValue]) -> Result<u64, PgError> {
            self.inner.execute(sql, params).await
        }
        async fn batch_execute(&mut self, sql: &str) -> Result<(), PgError> {
            self.inner.batch_execute(sql).await
        }
        async fn commit(self: Box<Self>) -> Result<(), PgError> {
            self.inner.commit().await
        }
        async fn rollback(self: Box<Self>) -> Result<(), PgError> {
            self.inner.rollback().await
        }
    }

    #[async_trait]
    impl PgDriver for RecordingDriver {
        async fn query(&self, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
            self.log
                .lock()
                .unwrap()
                .push((sql.to_string(), params.to_vec()));
            self.inner.query(sql, params).await
        }
        async fn execute(&self, sql: &str, params: &[PgValue]) -> Result<u64, PgError> {
            self.inner.execute(sql, params).await
        }
        async fn begin_tx(&self, isolation: PgIsolation) -> Result<Box<dyn PgTx>, PgError> {
            let inner = self.inner.begin_tx(isolation).await?;
            Ok(Box::new(RecordingTx {
                inner,
                log: Arc::clone(&self.log),
            }))
        }
        async fn listen(&self, channel: &str) -> Result<Box<dyn PgListener>, PgError> {
            self.inner.listen(channel).await
        }
        async fn close(&self) {
            self.inner.close().await;
        }
    }

    let Some((_, seed)) = open_live_store_if_configured("eq_explain") else {
        return;
    };
    let schema = seed.pg_schema().to_string();
    let cfg = seed
        .config()
        .clone()
        .with_scope("eq_explain_scope")
        .unwrap()
        .with_statement_cache_capacity(0)
        .unwrap()
        .with_max_connections(1)
        .unwrap()
        .with_listen_enabled(false);
    let raw = Arc::new(TokioPostgresDriver::new(cfg.clone()).unwrap());
    let log: SqlLog = Arc::new(Mutex::new(Vec::new()));
    let rec = Arc::new(RecordingDriver {
        inner: Arc::clone(&raw),
        log: Arc::clone(&log),
    });
    let backend = PostgresBackend::from_driver(rec, cfg).unwrap();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let qs = format!("\"{schema}\"");
    rt.block_on(async {
        let mut tx = raw.begin_tx(PgIsolation::ReadCommitted).await.unwrap();
        tx.batch_execute(&format!(
            "INSERT INTO {qs}.\"events\" (scope, seq, kind, actor, target, payload, created_at, client_op_id) \
             SELECT 'eq_explain_scope', g, \
                    CASE WHEN g % 50 = 0 THEN 'task.update' ELSE 'node.put' END, \
                    'agent:bench', \
                    't-' || (g % 5000), \
                    jsonb_build_object('kind', CASE WHEN g % 50 = 0 THEN 'state' ELSE 'noise' END, 'body', repeat('x', 200)), \
                    10000 + g, \
                    NULL \
             FROM generate_series(1, 5000) g; \
             ANALYZE {qs}.\"events\";"
        ))
        .await
        .unwrap();
        tx.commit().await.unwrap();
    });

    for (label, target_count, omit_body, extra_or_clause) in [
        ("bulk_1000_targets_multi_clause", 1_000usize, true, true),
        (
            "bulk_4096_targets_multi_clause",
            MAX_EVENT_QUERY_TARGETS,
            false,
            true,
        ),
        ("bulk_1000_targets_single_clause", 1_000usize, true, false),
    ] {
        log.lock().unwrap().clear();
        let targets: Vec<String> = (0..target_count).map(|i| format!("t-{i}")).collect();
        let mut any_of = vec![EventFilter {
            kinds: vec!["task.update".into()],
            targets,
            payload_kind: if extra_or_clause {
                Some("state".into())
            } else {
                None
            },
            min_created_at: Some(10_000),
        }];
        if extra_or_clause {
            any_of.push(EventFilter {
                kinds: vec!["compaction.done".into()],
                ..Default::default()
            });
        }
        let StoreReadResult::Events(evs) = backend
            .read(StoreRead::EventsQuery {
                query: EventQuery {
                    since_seq: 0,
                    max_seq: Some(5_000),
                    min_created_at: Some(10_000),
                    max_created_at: Some(20_000),
                    any_of,
                    omit_payload_body: omit_body,
                    descending: false,
                    limit: Some(500),
                },
            })
            .unwrap()
        else {
            panic!("expected Events");
        };
        assert!(!evs.is_empty(), "{label}: expected matching events");
        let captured = std::mem::take(&mut *log.lock().unwrap());
        assert_eq!(
            captured.len(),
            1,
            "{label}: expected 1 SQL query, got {}",
            captured.len()
        );
        let (sql, params) = &captured[0];
        assert!(
            sql.contains("target IN (SELECT unnest("),
            "{label}: expected unnest SubPlan SQL, got: {sql}"
        );
        rt.block_on(async {
            let rows = raw
                .query(&format!("EXPLAIN (COSTS OFF) {sql}"), params)
                .await
                .unwrap();
            let plan: String = rows
                .iter()
                .map(|r| r.get_text(0).unwrap())
                .collect::<Vec<_>>()
                .join("\n");
            if extra_or_clause {
                assert!(
                    plan.contains("hashed SubPlan"),
                    "{label}: EXPLAIN must use hashed SubPlan for bulk targets:\n{plan}\nSQL: {sql}"
                );
            } else {
                assert!(
                    plan.contains("hashed SubPlan") || plan.contains("Hash Join"),
                    "{label}: EXPLAIN must use hashed SubPlan or Hash Join for bulk targets:\n{plan}\nSQL: {sql}"
                );
            }
            assert!(
                !plan.contains("target = ANY"),
                "{label}: EXPLAIN must not fall back to linear target = ANY:\n{plan}\nSQL: {sql}"
            );
            assert!(
                !plan.contains("idx_events_payload_gin"),
                "{label}: EXPLAIN must not misuse idx_events_payload_gin:\n{plan}\nSQL: {sql}"
            );
        });
    }
    drop(backend);
}

#[test]
fn fake_pg_driver_readonly_queries_avoid_deep_clones_phantom_schemas_and_tx_gate_blocking() {
    use impromptu_postgres_store::{PgDriver, PgError, PgIsolation, PgValue};
    use std::time::Duration;

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio rt");

    rt.block_on(async {
        // --- EC1: Zero phantom schemas & UndefinedTable parity on missing schema ---
        let driver = Arc::new(FakePgDriver::new());
        let missing = "ghost_ro_schema";
        assert!(!driver.has_schema(missing));
        assert_eq!(driver.db_state_clones.load(Ordering::SeqCst), 0);

        let sync_meta_sql = format!(
            "SELECT \
             (SELECT value FROM \"{missing}\".\"store_meta\" WHERE scope = $1 AND key = 'store_uid'), \
             (SELECT value FROM \"{missing}\".\"store_meta\" WHERE scope = $1 AND key = 'schema_version'), \
             (SELECT value FROM \"{missing}\".\"store_meta\" WHERE scope = $1 AND key = 'head_seq'), \
             (SELECT value FROM \"{missing}\".\"store_meta\" WHERE scope = $1 AND key = 'events_floor_seq'), \
             COALESCE((SELECT MAX(seq) FROM \"{missing}\".\"events\" WHERE scope = $1), 0)"
        );
        let rows = driver
            .query(&sync_meta_sql, &[PgValue::text("s1")])
            .await
            .expect("SyncMeta subquery on missing schema");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get_i64(4).unwrap(), 0);
        assert!(
            !driver.has_schema(missing),
            "SyncMeta SELECT materialized phantom schema"
        );

        let head_seq_sql = format!(
            "SELECT \
             (SELECT value FROM \"{missing}\".\"store_meta\" WHERE scope = $1 AND key = 'head_seq'), \
             (SELECT value FROM \"{missing}\".\"store_meta\" WHERE scope = $1 AND key = 'events_floor_seq'), \
             COALESCE((SELECT MAX(seq) FROM \"{missing}\".\"events\" WHERE scope = $1), 0)"
        );
        let rows = driver
            .query(&head_seq_sql, &[PgValue::text("s1")])
            .await
            .expect("HeadSeq subquery on missing schema");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get_i64(2).unwrap(), 0);
        assert!(
            !driver.has_schema(missing),
            "HeadSeq SELECT materialized phantom schema"
        );

        let probe_sql = format!(
            "SELECT f.dst FROM unnest($2::TEXT[]) AS f(dst) \
             WHERE EXISTS (SELECT 1 FROM \"{missing}\".\"edges\" e \
             WHERE e.scope = $1 AND e.dst = f.dst AND e.kind = ANY($3::TEXT[]))"
        );
        let rows = driver
            .query(
                &probe_sql,
                &[
                    PgValue::text("s1"),
                    PgValue::text_array(vec!["node:n1".into()]),
                    PgValue::text_array(vec!["subtask_of".into()]),
                ],
            )
            .await
            .expect("unnest probe on missing schema");
        assert!(rows.is_empty());
        assert!(
            !driver.has_schema(missing),
            "unnest probe materialized phantom schema"
        );

        let frontier_sql = format!(
            "SELECT f.ord, e.src, e.dst, e.kind, e.created_at, e.owner \
             FROM unnest($2::TEXT[]) WITH ORDINALITY AS f(dst, ord) \
             CROSS JOIN LATERAL (\
               SELECT e.src, e.dst, e.kind, e.created_at, n.owner FROM \"{missing}\".\"edges\" e \
               JOIN \"{missing}\".\"nodes\" n ON n.scope = e.scope AND n.id = e.src \
               WHERE e.scope = $1 AND e.dst = f.dst AND e.kind = ANY($3::TEXT[]) \
               AND NOT (e.src = ANY($4::TEXT[])) LIMIT $5\
             ) e ORDER BY f.ord ASC LIMIT $6"
        );
        let rows = driver
            .query(
                &frontier_sql,
                &[
                    PgValue::text("s1"),
                    PgValue::text_array(vec!["node:n1".into()]),
                    PgValue::text_array(vec!["subtask_of".into()]),
                    PgValue::text_array(Vec::new()),
                    PgValue::int64(10),
                    PgValue::int64(10),
                ],
            )
            .await
            .expect("frontier query on missing schema");
        assert!(rows.is_empty());
        assert!(
            !driver.has_schema(missing),
            "frontier SELECT materialized phantom schema"
        );

        let lateral_tags_sql = format!(
            "SELECT e.tag, e.node_id, e.source, e.created_at FROM \
             (SELECT DISTINCT id FROM unnest($2::TEXT[]) AS u(id)) u \
             CROSS JOIN LATERAL (\
               SELECT i.tag, i.node_id, i.source, i.created_at FROM \"{missing}\".\"node_tag_index\" i \
               WHERE i.scope = $1 AND i.node_id = u.id LIMIT $3\
             ) e"
        );
        let rows = driver
            .query(
                &lateral_tags_sql,
                &[
                    PgValue::text("s1"),
                    PgValue::text_array(vec!["n1".into()]),
                    PgValue::int64(10),
                ],
            )
            .await
            .expect("LATERAL tag query on missing schema");
        assert!(rows.is_empty());
        assert!(
            !driver.has_schema(missing),
            "LATERAL tag SELECT materialized phantom schema"
        );

        let std_node_sql = format!(
            "SELECT id, tags, owner, body, version, updated_at, deleted \
             FROM \"{missing}\".\"nodes\" WHERE scope = $1 AND id = $2"
        );
        let rows = driver
            .query(&std_node_sql, &[PgValue::text("s1"), PgValue::text("n1")])
            .await
            .expect("standard SELECT FROM nodes on missing schema");
        assert!(rows.is_empty());
        assert!(
            !driver.has_schema(missing),
            "standard SELECT materialized phantom schema"
        );

        let mig_err = driver
            .query(
                &format!("SELECT version FROM \"{missing}\".\"store_migrations\""),
                &[],
            )
            .await
            .expect_err("store_migrations on missing schema must fail with UndefinedTable");
        assert!(
            matches!(mig_err, PgError::UndefinedTable(_)),
            "expected UndefinedTable for store_migrations, got {mig_err:?}"
        );
        assert!(!driver.has_schema(missing));

        let meta_any_err = driver
            .query(
                &format!(
                    "SELECT key, value FROM \"{missing}\".\"store_meta\" \
                     WHERE scope = $1 AND key = ANY($2::TEXT[])"
                ),
                &[
                    PgValue::text("s1"),
                    PgValue::text_array(vec!["store_uid".into()]),
                ],
            )
            .await
            .expect_err("store_meta ANY probe on missing schema must fail with UndefinedTable");
        assert!(
            matches!(meta_any_err, PgError::UndefinedTable(_)),
            "expected UndefinedTable for store_meta ANY probe, got {meta_any_err:?}"
        );
        assert!(!driver.has_schema(missing));
        assert_eq!(
            driver.db_state_clones.load(Ordering::SeqCst),
            0,
            "missing-schema read-only SELECTs must perform 0 DbState deep clones"
        );

        // --- Seed a migrated schema via direct DDL + DML ---
        let mut init_tx = driver
            .begin_tx(PgIsolation::ReadCommitted)
            .await
            .expect("begin init tx");
        init_tx
            .batch_execute("CREATE SCHEMA IF NOT EXISTS \"ro_test\";")
            .await
            .unwrap();
        init_tx
            .batch_execute("CREATE TABLE IF NOT EXISTS \"ro_test\".\"nodes\" (id TEXT);")
            .await
            .unwrap();
        init_tx
            .batch_execute("CREATE TABLE IF NOT EXISTS \"ro_test\".\"events\" (seq BIGINT);")
            .await
            .unwrap();
        init_tx
            .query(
                "INSERT INTO \"ro_test\".\"nodes\" (scope, id, tags, owner, body, version, updated_at, deleted) \
                 VALUES ($1, $2, $3, $4, $5, 1, $6, FALSE) ON CONFLICT (scope, id) DO NOTHING RETURNING version",
                &[
                    PgValue::text("s1"),
                    PgValue::text("n-1"),
                    PgValue::text_array(vec!["doc".into()]),
                    PgValue::text("human:alice"),
                    PgValue::jsonb(json!({"v": 1})),
                    PgValue::int64(100),
                ],
            )
            .await
            .unwrap();
        init_tx.commit().await.unwrap();
        assert!(driver.has_schema("ro_test"));

        let forked = driver.fork_pool();
        let select_n1_sql = "SELECT id, tags, owner, body, version, updated_at, deleted \
                             FROM \"ro_test\".\"nodes\" WHERE scope = $1 AND id = $2";

        // --- EC2: Zero deep clones on direct SELECTs & read-only FakeTx; 1 clone on write FakeTx ---
        let clones_before = driver.db_state_clones.load(Ordering::SeqCst);
        assert_eq!(
            forked.db_state_clones.load(Ordering::SeqCst),
            clones_before,
            "fork_pool must share db_state_clones counter"
        );
        for _ in 0..5 {
            let rows = driver
                .query(select_n1_sql, &[PgValue::text("s1"), PgValue::text("n-1")])
                .await
                .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].get_i64(4).unwrap(), 1);
        }
        let rows = forked
            .query(select_n1_sql, &[PgValue::text("s1"), PgValue::text("n-1")])
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            driver.db_state_clones.load(Ordering::SeqCst),
            clones_before,
            "direct read-only SELECTs must perform 0 DbState deep clones"
        );

        let mut ro_tx = driver
            .begin_tx(PgIsolation::RepeatableRead)
            .await
            .expect("begin ro tx");
        let rows = ro_tx
            .query(select_n1_sql, &[PgValue::text("s1"), PgValue::text("n-1")])
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        ro_tx.commit().await.unwrap();
        assert_eq!(
            driver.db_state_clones.load(Ordering::SeqCst),
            clones_before,
            "read-only FakeTx (begin_tx -> SELECT -> commit) must perform 0 DbState deep clones"
        );

        // Write FakeTx performs multiple writes + commit, cloning DbState exactly once (CoW, no clone on commit).
        let mut rw_tx = driver
            .begin_tx(PgIsolation::ReadCommitted)
            .await
            .expect("begin rw tx");
        assert_eq!(
            driver.db_state_clones.load(Ordering::SeqCst),
            clones_before,
            "begin_tx itself must not deep-clone before a write"
        );
        let ins_rows = rw_tx
            .query(
                "INSERT INTO \"ro_test\".\"nodes\" (scope, id, tags, owner, body, version, updated_at, deleted) \
                 VALUES ($1, $2, $3, $4, $5, 1, $6, FALSE) ON CONFLICT (scope, id) DO NOTHING RETURNING version",
                &[
                    PgValue::text("s1"),
                    PgValue::text("n-rw"),
                    PgValue::text_array(vec!["doc".into()]),
                    PgValue::text("human:alice"),
                    PgValue::jsonb(json!({"v": 1})),
                    PgValue::int64(101),
                ],
            )
            .await
            .unwrap();
        assert_eq!(ins_rows.len(), 1);
        let upd_rows = rw_tx
            .query(
                "UPDATE \"ro_test\".\"nodes\" \
                 SET tags = $3, owner = $4, body = $5, version = version + 1, updated_at = $6, deleted = FALSE \
                 WHERE scope = $1 AND id = $2 AND NOT deleted AND version = $7 RETURNING version",
                &[
                    PgValue::text("s1"),
                    PgValue::text("n-rw"),
                    PgValue::text_array(vec!["doc".into()]),
                    PgValue::text("human:alice"),
                    PgValue::jsonb(json!({"v": 2})),
                    PgValue::int64(102),
                    PgValue::int64(1),
                ],
            )
            .await
            .unwrap();
        assert_eq!(upd_rows[0].get_i64(0).unwrap(), 2);
        rw_tx.commit().await.unwrap();
        assert_eq!(
            driver.db_state_clones.load(Ordering::SeqCst),
            clones_before + 1,
            "multi-write FakeTx + commit must deep-clone DbState exactly once"
        );

        // --- EC3: MVCC isolation & non-blocking read-only SELECT while FakeTx holds tx_gate ---
        let mut open_tx = driver
            .begin_tx(PgIsolation::ReadCommitted)
            .await
            .expect("begin open tx");
        let upd = open_tx
            .query(
                "UPDATE \"ro_test\".\"nodes\" \
                 SET tags = $3, owner = $4, body = $5, version = version + 1, updated_at = $6, deleted = FALSE \
                 WHERE scope = $1 AND id = $2 AND NOT deleted AND version = $7 RETURNING version",
                &[
                    PgValue::text("s1"),
                    PgValue::text("n-1"),
                    PgValue::text_array(vec!["doc".into()]),
                    PgValue::text("human:alice"),
                    PgValue::jsonb(json!({"v": 99})),
                    PgValue::int64(200),
                    PgValue::int64(1),
                ],
            )
            .await
            .unwrap();
        assert_eq!(upd[0].get_i64(0).unwrap(), 2);
        open_tx
            .query(
                "SELECT pg_notify($1, $2)",
                &[PgValue::text("ch_mvcc"), PgValue::text("uncommitted")],
            )
            .await
            .unwrap();

        // Concurrent read-only query completes promptly and observes pre-tx committed snapshot only.
        let mvcc_rows = tokio::time::timeout(
            Duration::from_millis(500),
            driver.query(select_n1_sql, &[PgValue::text("s1"), PgValue::text("n-1")]),
        )
        .await
        .expect("read-only SELECT must not block on open FakeTx holding tx_gate")
        .expect("read-only SELECT result");
        assert_eq!(mvcc_rows[0].get_i64(4).unwrap(), 1);
        assert_eq!(mvcc_rows[0].get_jsonb(3).unwrap(), json!({"v": 1}));
        assert!(driver.recorded_notifications().is_empty());

        // Inside the open tx, reads see its own uncommitted writes.
        let in_tx_rows = open_tx
            .query(select_n1_sql, &[PgValue::text("s1"), PgValue::text("n-1")])
            .await
            .unwrap();
        assert_eq!(in_tx_rows[0].get_i64(4).unwrap(), 2);

        // EC4 check while open_tx holds tx_gate: mutating / locking queries stay serialized on tx_gate.
        let mutating_blocked = tokio::time::timeout(
            Duration::from_millis(50),
            driver.query("SELECT pg_advisory_xact_lock($1)", &[PgValue::int64(42)]),
        )
        .await;
        assert!(
            mutating_blocked.is_err(),
            "pg_advisory_xact_lock must serialize on tx_gate"
        );
        let for_update_blocked = tokio::time::timeout(
            Duration::from_millis(50),
            driver.query(
                "SELECT id, tags, owner, body, version, updated_at, deleted \
                 FROM \"ro_test\".\"nodes\" WHERE scope = $1 AND id = $2 FOR UPDATE",
                &[PgValue::text("s1"), PgValue::text("n-1")],
            ),
        )
        .await;
        assert!(
            for_update_blocked.is_err(),
            "SELECT ... FOR UPDATE must serialize on tx_gate"
        );
        let delete_blocked = tokio::time::timeout(
            Duration::from_millis(50),
            driver.query(
                "DELETE FROM \"ro_test\".\"nodes\" WHERE scope = $1 AND id = $2",
                &[PgValue::text("s1"), PgValue::text("n-1")],
            ),
        )
        .await;
        assert!(
            delete_blocked.is_err(),
            "DELETE query must serialize on tx_gate"
        );

        // Rollback discards uncommitted writes and buffered pg_notify.
        open_tx.rollback().await.unwrap();
        let after_rb = driver
            .query(select_n1_sql, &[PgValue::text("s1"), PgValue::text("n-1")])
            .await
            .unwrap();
        assert_eq!(after_rb[0].get_i64(4).unwrap(), 1);
        assert!(driver.recorded_notifications().is_empty());

        // Uncommitted drop and injected 40001 / 40P01 commit failures leave committed state & notifies untouched.
        for mode in ["drop", "40001", "40P01"] {
            let rb_before = driver.rollbacks.load(Ordering::SeqCst);
            let mut tx = driver
                .begin_tx(PgIsolation::ReadCommitted)
                .await
                .unwrap();
            tx.query(
                "UPDATE \"ro_test\".\"nodes\" \
                 SET tags = $3, owner = $4, body = $5, version = version + 1, updated_at = $6, deleted = FALSE \
                 WHERE scope = $1 AND id = $2 AND NOT deleted AND version = $7 RETURNING version",
                &[
                    PgValue::text("s1"),
                    PgValue::text("n-1"),
                    PgValue::text_array(vec!["doc".into()]),
                    PgValue::text("human:alice"),
                    PgValue::jsonb(json!({"v": 777})),
                    PgValue::int64(250),
                    PgValue::int64(1),
                ],
            )
            .await
            .unwrap();
            tx.query(
                "SELECT pg_notify($1, $2)",
                &[PgValue::text("ch_mvcc"), PgValue::text(mode)],
            )
            .await
            .unwrap();
            match mode {
                "drop" => drop(tx),
                "40001" => {
                    driver.fail_next_commits_serialization(1);
                    let err = tx.commit().await.expect_err("expected 40001");
                    assert!(matches!(err, PgError::SerializationFailure(_)));
                }
                "40P01" => {
                    driver.fail_next_commits_deadlock(1);
                    let err = tx.commit().await.expect_err("expected 40P01");
                    assert!(matches!(err, PgError::SerializationFailure(_)));
                }
                _ => unreachable!(),
            }
            assert_eq!(driver.rollbacks.load(Ordering::SeqCst), rb_before + 1);
            let rows = driver
                .query(select_n1_sql, &[PgValue::text("s1"), PgValue::text("n-1")])
                .await
                .unwrap();
            assert_eq!(rows[0].get_i64(4).unwrap(), 1, "{mode} leaked mutation");
            assert!(
                driver.recorded_notifications().is_empty(),
                "{mode} leaked buffered pg_notify"
            );
        }

        // Subsequent commit becomes visible to read-only SELECT and delivers pg_notify.
        let mut commit_tx = driver
            .begin_tx(PgIsolation::ReadCommitted)
            .await
            .unwrap();
        commit_tx
            .query(
                "UPDATE \"ro_test\".\"nodes\" \
                 SET tags = $3, owner = $4, body = $5, version = version + 1, updated_at = $6, deleted = FALSE \
                 WHERE scope = $1 AND id = $2 AND NOT deleted AND version = $7 RETURNING version",
                &[
                    PgValue::text("s1"),
                    PgValue::text("n-1"),
                    PgValue::text_array(vec!["doc".into()]),
                    PgValue::text("human:alice"),
                    PgValue::jsonb(json!({"v": 2})),
                    PgValue::int64(300),
                    PgValue::int64(1),
                ],
            )
            .await
            .unwrap();
        commit_tx
            .query(
                "SELECT pg_notify($1, $2)",
                &[PgValue::text("ch_mvcc"), PgValue::text("committed")],
            )
            .await
            .unwrap();
        commit_tx.commit().await.unwrap();
        let after_commit = driver
            .query(select_n1_sql, &[PgValue::text("s1"), PgValue::text("n-1")])
            .await
            .unwrap();
        assert_eq!(after_commit[0].get_i64(4).unwrap(), 2);
        assert_eq!(driver.recorded_notifications().len(), 1);
        assert_eq!(driver.recorded_notifications()[0].payload, "committed");

        // --- EC4: Mutating direct query atomicity, oversized pg_notify error, counters & faults ---
        let locks_before = driver.advisory_lock_count();
        driver
            .query("SELECT pg_advisory_xact_lock($1)", &[PgValue::int64(99)])
            .await
            .unwrap();
        assert_eq!(driver.advisory_lock_count(), locks_before + 1);

        let big_payload = "x".repeat(8_000);
        let notify_err = driver
            .query(
                "SELECT pg_notify($1, $2)",
                &[PgValue::text("ch_mvcc"), PgValue::text(big_payload)],
            )
            .await
            .expect_err("8000B pg_notify payload must fail");
        assert!(matches!(notify_err, PgError::Query(_)));
        assert_eq!(driver.recorded_notifications().len(), 1);

        // Mutating direct INSERT ... RETURNING that errors must not leak a phantom schema or partial write.
        let bad_insert = driver
            .query(
                "INSERT INTO \"err_schema\".\"missing_dyn\" (\"scope\", \"id\") VALUES ($1, $2) RETURNING \"version\"",
                &[PgValue::text("s1"), PgValue::text("k1")],
            )
            .await;
        assert!(bad_insert.is_err());
        assert!(
            !driver.has_schema("err_schema"),
            "failed mutating query must not leak phantom schema into committed state"
        );

        // Failed direct execute also isolates errors without leaking phantom schema or partial mutations.
        let bad_exec = driver
            .execute(
                "UPDATE \"err_exec_schema\".\"missing_dyn\" SET \"v\" = $2 WHERE \"scope\" = $1",
                &[PgValue::text("s1"), PgValue::int64(1)],
            )
            .await;
        assert!(bad_exec.is_err());
        assert!(
            !driver.has_schema("err_exec_schema"),
            "failed direct execute must not leak phantom schema into committed state"
        );

        // SELECT ... FOR UPDATE serializes on tx_gate (checked above) without deep-cloning DbState.
        let clones_before_for_update = driver.db_state_clones.load(Ordering::SeqCst);
        let fu_rows = driver
            .query(
                "SELECT id, tags, owner, body, version, updated_at, deleted \
                 FROM \"ro_test\".\"nodes\" WHERE scope = $1 AND id = $2 FOR UPDATE",
                &[PgValue::text("s1"), PgValue::text("n-1")],
            )
            .await
            .unwrap();
        assert_eq!(fu_rows.len(), 1);
        assert_eq!(
            driver.db_state_clones.load(Ordering::SeqCst),
            clones_before_for_update,
            "SELECT ... FOR UPDATE must not deep-clone DbState"
        );

        // Counters, record_query (event_query_count), take_mid_tx_fault, and enforce_close on read-only query.
        let direct_before = driver.direct_query_calls.load(Ordering::SeqCst);
        let qcount_before = driver.query_count.load(Ordering::SeqCst);
        let ev_q_before = driver.event_query_count("ro_test", "s1");
        let ev_rows = driver
            .query(
                "SELECT seq, kind, actor, target, payload, created_at, client_op_id \
                 FROM \"ro_test\".\"events\" WHERE scope = $1 AND seq > $2 ORDER BY seq ASC LIMIT $3",
                &[PgValue::text("s1"), PgValue::int64(0), PgValue::int64(10)],
            )
            .await
            .unwrap();
        assert!(ev_rows.is_empty());
        assert_eq!(
            driver.direct_query_calls.load(Ordering::SeqCst),
            direct_before + 1
        );
        assert_eq!(driver.query_count.load(Ordering::SeqCst), qcount_before + 1);
        assert_eq!(driver.event_query_count("ro_test", "s1"), ev_q_before + 1);

        driver.fail_next_statements_query_error(
            "FROM \"ro_test\".\"nodes\"",
            1,
            "injected ro fault",
        );
        let fault_err = driver
            .query(select_n1_sql, &[PgValue::text("s1"), PgValue::text("n-1")])
            .await
            .expect_err("mid_tx_fault must still fire on read-only query");
        assert!(matches!(fault_err, PgError::Query(ref m) if m.contains("injected ro fault")));

        forked.close().await;
        let closed_err = forked
            .query(select_n1_sql, &[PgValue::text("s1"), PgValue::text("n-1")])
            .await
            .expect_err("enforce_close must reject read-only query on closed forked pool");
        assert!(matches!(closed_err, PgError::ConnectionClosed(_)));
    });
}

mod conflicting_cas_preconditions {
    use super::*;
    use async_trait::async_trait;
    use impromptu_postgres_store::{
        PgDriver, PgError, PgIsolation, PgListener, PgRow, PgTx, PgValue, PostgresConfig,
        StatementCacheStats,
    };
    use impromptu_store::compute_commit_request_hash;
    use std::sync::atomic::AtomicU64;
    use std::sync::Mutex;

    const CALLER: &str = "human:alice";
    const SCOPE: &str = "cas_pins";
    const SCHEMA: &str = "public";
    const TBL_ITEMS: &str = "cas_items";
    const TBL_ITEMS_B: &str = "cas_items_b";
    const TBL_INT_ITEMS: &str = "cas_int_items";
    const TBL_UNVER: &str = "cas_unver";

    struct PendingInsert {
        sql: String,
        params: Vec<PgValue>,
    }

    #[derive(Default)]
    struct ProbeState {
        watch_from: Option<String>,
        pending_insert: Option<PendingInsert>,
    }

    struct InjectingDriver {
        inner: Arc<FakePgDriver>,
        probe: Mutex<ProbeState>,
        for_update_matches: AtomicU64,
        injections_fired: AtomicU64,
        caller_dml_calls: AtomicU64,
        tx_commits: AtomicU64,
    }

    impl InjectingDriver {
        fn new(inner: Arc<FakePgDriver>) -> Self {
            Self {
                inner,
                probe: Mutex::new(ProbeState::default()),
                for_update_matches: AtomicU64::new(0),
                injections_fired: AtomicU64::new(0),
                caller_dml_calls: AtomicU64::new(0),
                tx_commits: AtomicU64::new(0),
            }
        }

        fn reset_counters(&self) {
            self.for_update_matches.store(0, Ordering::SeqCst);
            self.injections_fired.store(0, Ordering::SeqCst);
            self.caller_dml_calls.store(0, Ordering::SeqCst);
            self.tx_commits.store(0, Ordering::SeqCst);
        }

        fn disarm(&self) {
            *self.probe.lock().unwrap() = ProbeState::default();
            self.reset_counters();
        }

        fn watch_table(&self, table: &str) {
            *self.probe.lock().unwrap() = ProbeState {
                watch_from: Some(format!("FROM \"{SCHEMA}\".\"{table}\"")),
                pending_insert: None,
            };
            self.reset_counters();
        }

        fn arm_insert(&self, table: &str, insert: PendingInsert) {
            *self.probe.lock().unwrap() = ProbeState {
                watch_from: Some(format!("FROM \"{SCHEMA}\".\"{table}\"")),
                pending_insert: Some(insert),
            };
            self.reset_counters();
        }
    }

    fn is_dml(sql: &str) -> bool {
        let trimmed = sql.trim_start();
        trimmed.starts_with("INSERT ")
            || trimmed.starts_with("UPDATE ")
            || trimmed.starts_with("DELETE ")
    }

    struct InjectingTx {
        inner: Box<dyn PgTx>,
        driver: Arc<InjectingDriver>,
    }

    #[async_trait]
    impl PgTx for InjectingTx {
        async fn query(&mut self, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
            if is_dml(sql) {
                self.driver.caller_dml_calls.fetch_add(1, Ordering::SeqCst);
            }
            let rows = self.inner.query(sql, params).await?;
            let to_inject = if sql.contains("FOR UPDATE") {
                let mut probe = self.driver.probe.lock().unwrap();
                let matched = probe
                    .watch_from
                    .as_deref()
                    .is_some_and(|needle| sql.contains(needle));
                if matched {
                    self.driver
                        .for_update_matches
                        .fetch_add(1, Ordering::SeqCst);
                    if rows.is_empty() {
                        probe.pending_insert.take()
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(ins) = to_inject {
                let affected = self.inner.execute(&ins.sql, &ins.params).await?;
                assert_eq!(affected, 1, "injected insert must add exactly 1 row");
                self.driver.injections_fired.fetch_add(1, Ordering::SeqCst);
            }
            Ok(rows)
        }

        async fn execute(&mut self, sql: &str, params: &[PgValue]) -> Result<u64, PgError> {
            if is_dml(sql) {
                self.driver.caller_dml_calls.fetch_add(1, Ordering::SeqCst);
            }
            self.inner.execute(sql, params).await
        }

        async fn batch_execute(&mut self, sql: &str) -> Result<(), PgError> {
            self.inner.batch_execute(sql).await
        }

        async fn commit(self: Box<Self>) -> Result<(), PgError> {
            self.driver.tx_commits.fetch_add(1, Ordering::SeqCst);
            self.inner.commit().await
        }

        async fn rollback(self: Box<Self>) -> Result<(), PgError> {
            self.inner.rollback().await
        }
    }

    struct InjectingDriverHandle(Arc<InjectingDriver>);

    #[async_trait]
    impl PgDriver for InjectingDriverHandle {
        async fn query(&self, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
            self.0.inner.query(sql, params).await
        }

        async fn execute(&self, sql: &str, params: &[PgValue]) -> Result<u64, PgError> {
            self.0.inner.execute(sql, params).await
        }

        async fn begin_tx(&self, isolation: PgIsolation) -> Result<Box<dyn PgTx>, PgError> {
            let inner = self.0.inner.begin_tx(isolation).await?;
            Ok(Box::new(InjectingTx {
                inner,
                driver: Arc::clone(&self.0),
            }))
        }

        async fn listen(&self, channel: &str) -> Result<Box<dyn PgListener>, PgError> {
            self.0.inner.listen(channel).await
        }

        fn statement_cache_stats(&self) -> StatementCacheStats {
            self.0.inner.statement_cache_stats()
        }

        async fn close(&self) {
            self.0.inner.close().await;
        }
    }

    struct Harness {
        raw: Arc<FakePgDriver>,
        probe: Arc<InjectingDriver>,
        backend: PostgresBackend,
    }

    impl Harness {
        fn new() -> Self {
            let raw = Arc::new(FakePgDriver::new());
            let probe = Arc::new(InjectingDriver::new(Arc::clone(&raw)));
            let handle = Arc::new(InjectingDriverHandle(Arc::clone(&probe)));
            let cfg = PostgresConfig::parse(&format!("postgres://localhost/imp?scope={SCOPE}"))
                .unwrap()
                .with_listen_enabled(false);
            let backend = PostgresBackend::from_driver(handle, cfg).unwrap();
            for name in [TBL_ITEMS, TBL_ITEMS_B] {
                backend
                    .ensure_table_spec(&text_table_spec(name, true))
                    .unwrap();
            }
            backend.ensure_table_spec(&int_table_spec()).unwrap();
            backend
                .ensure_table_spec(&text_table_spec(TBL_UNVER, false))
                .unwrap();
            probe.disarm();
            Self {
                raw,
                probe,
                backend,
            }
        }

        fn head_seq(&self) -> u64 {
            match self.backend.read(StoreRead::HeadSeq).unwrap() {
                StoreReadResult::HeadSeq(seq) => seq,
                other => panic!("expected HeadSeq, got {other:?}"),
            }
        }

        fn assert_node_absent(&self, id: &str) {
            let res = self
                .backend
                .read(StoreRead::Node { id: id.to_string() })
                .unwrap();
            assert!(
                matches!(res, StoreReadResult::Node(None)),
                "expected node '{id}' to remain absent, got {res:?}"
            );
        }

        fn assert_rejected_no_side_effects(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
            sentinel_id: &str,
            op_id: &str,
            expected_dedupe_len: usize,
        ) -> CommitError {
            let raw_commits_before = self.raw.commits.load(Ordering::SeqCst);
            let head_before = self.head_seq();
            let err = self
                .backend
                .commit_with_meta(CALLER, pre, ops, &CommitMeta::with_client_op_id(op_id))
                .expect_err("commit must be rejected");
            assert_eq!(
                self.probe.tx_commits.load(Ordering::SeqCst),
                0,
                "rejected commit must never call tx.commit()"
            );
            assert_eq!(
                self.raw.commits.load(Ordering::SeqCst),
                raw_commits_before,
                "underlying driver commit count must not advance"
            );
            assert_eq!(
                self.probe.caller_dml_calls.load(Ordering::SeqCst),
                0,
                "rejected commit must execute 0 caller DML statements"
            );
            self.assert_node_absent(sentinel_id);
            assert_eq!(self.head_seq(), head_before);
            assert_eq!(
                self.backend.op_dedupe_len().unwrap(),
                expected_dedupe_len,
                "rejected commit must store 0 op_dedupe entries"
            );
            let req_hash = compute_commit_request_hash(pre, ops, None);
            assert!(
                self.backend
                    .lookup_commit_dedupe(CALLER, op_id, &req_hash)
                    .unwrap()
                    .is_none(),
                "rejected client_op_id '{op_id}' must not be recorded in op_dedupe"
            );
            err
        }

        fn assert_race_precondition_failed(
            &self,
            table: &str,
            insert: PendingInsert,
            pre: &[Precondition],
            ops: &[CommitOp],
            sentinel_id: &str,
            op_id: &str,
        ) -> String {
            self.probe.arm_insert(table, insert);
            let err = self.assert_rejected_no_side_effects(pre, ops, sentinel_id, op_id, 0);
            assert_eq!(
                self.probe.injections_fired.load(Ordering::SeqCst),
                1,
                "simulated concurrent insert must fire once after first empty FOR UPDATE"
            );
            assert_eq!(
                self.probe.for_update_matches.load(Ordering::SeqCst),
                2,
                "both precondition SELECT ... FOR UPDATE queries must run"
            );
            self.probe.disarm();
            match err {
                CommitError::PreconditionFailed(msg) => msg,
                other => panic!("expected PreconditionFailed, got {other:?}"),
            }
        }
    }

    fn text_table_spec(name: &str, versioned: bool) -> TableSpec {
        TableSpec::new(
            name,
            "id",
            vec![
                ColSpec::new("id", ColType::Text),
                ColSpec::new("label", ColType::Text),
            ],
        )
        .with_versioned(versioned)
    }

    fn int_table_spec() -> TableSpec {
        TableSpec::new(
            TBL_INT_ITEMS,
            "id",
            vec![
                ColSpec::new("id", ColType::Int),
                ColSpec::new("label", ColType::Text),
            ],
        )
        .with_versioned(true)
    }

    fn sentinel_op(id: &str) -> CommitOp {
        CommitOp::PutNode {
            id: Some(id.to_string()),
            tags: vec!["sentinel".into()],
            owner: CALLER.into(),
            body: json!({"sentinel": id}),
        }
    }

    fn table_put_op(table: &str, pk: SqlVal, label: &str) -> CommitOp {
        let mut values = BTreeMap::new();
        values.insert("label".into(), SqlVal::Text(label.into()));
        CommitOp::TablePut {
            table: table.into(),
            pk,
            values,
            actor: CALLER.into(),
            silent: false,
        }
    }

    fn node_pre(id: &str, expected: u64) -> Precondition {
        Precondition::NodeVersion {
            id: id.into(),
            expected,
        }
    }

    fn edge_pre(src: &str, dst: Handle, kind: Option<&str>, exists: bool) -> Precondition {
        Precondition::EdgeExists {
            src: src.into(),
            dst,
            kind: kind.map(str::to_owned),
            exists,
        }
    }

    fn table_pre(table: &str, pk: SqlVal, expected: u64) -> Precondition {
        Precondition::TableVersion {
            table: table.into(),
            pk,
            expected,
        }
    }

    fn insert_node(id: &str) -> PendingInsert {
        PendingInsert {
            sql: format!(
                "INSERT INTO \"{SCHEMA}\".\"nodes\" \
                 (scope, id, tags, owner, body, version, updated_at, deleted) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"
            ),
            params: vec![
                PgValue::text(SCOPE),
                PgValue::text(id),
                PgValue::text_array(Vec::new()),
                PgValue::text("human:bob"),
                PgValue::jsonb(json!({"raced": true})),
                PgValue::int64(1),
                PgValue::int64(1_000),
                PgValue::bool(false),
            ],
        }
    }

    fn insert_edge(src: &str, dst: &str, kind: &str) -> PendingInsert {
        PendingInsert {
            sql: format!(
                "INSERT INTO \"{SCHEMA}\".\"edges\" \
                 (scope, src, dst, kind, created_at) \
                 VALUES ($1, $2, $3, $4, $5)"
            ),
            params: vec![
                PgValue::text(SCOPE),
                PgValue::text(src),
                PgValue::text(dst),
                PgValue::text(kind),
                PgValue::int64(1_000),
            ],
        }
    }

    fn insert_versioned_row(table: &str, pk: PgValue) -> PendingInsert {
        PendingInsert {
            sql: format!(
                "INSERT INTO \"{SCHEMA}\".\"{table}\" \
                 (\"scope\", \"id\", \"label\", \"version\", \"updated_at\") \
                 VALUES ($1, $2, $3, 1, $4)"
            ),
            params: vec![
                PgValue::text(SCOPE),
                pk,
                PgValue::text("raced"),
                PgValue::int64(1_000),
            ],
        }
    }

    fn insert_unversioned_row(table: &str, pk: &str) -> PendingInsert {
        PendingInsert {
            sql: format!(
                "INSERT INTO \"{SCHEMA}\".\"{table}\" \
                 (\"scope\", \"id\", \"label\") \
                 VALUES ($1, $2, $3)"
            ),
            params: vec![
                PgValue::text(SCOPE),
                PgValue::text(pk),
                PgValue::text("raced"),
            ],
        }
    }

    #[test]
    fn ec1_node_version_race_rejects_conflicting_pins() {
        let h = Harness::new();
        let msg = h.assert_race_precondition_failed(
            "nodes",
            insert_node("n1"),
            &[node_pre("n1", 0), node_pre("n1", 1)],
            &[sentinel_op("s-ec1-n1")],
            "s-ec1-n1",
            "op-ec1-n1",
        );
        assert_eq!(msg, "CAS conflict on node 'n1': expected version 0, got 1");

        // Companion write targeting the raced node itself must also abort rather than
        // overwriting the prior `expected: 0` pin with `1` and advancing to version 2.
        let msg2 = h.assert_race_precondition_failed(
            "nodes",
            insert_node("n2"),
            &[node_pre("n2", 0), node_pre("n2", 1)],
            &[
                CommitOp::PutNode {
                    id: Some("n2".into()),
                    tags: vec!["doc".into()],
                    owner: CALLER.into(),
                    body: json!({"clobber": true}),
                },
                sentinel_op("s-ec1-n2"),
            ],
            "s-ec1-n2",
            "op-ec1-n2",
        );
        assert_eq!(msg2, "CAS conflict on node 'n2': expected version 0, got 1");
        h.assert_node_absent("n2");
    }

    #[test]
    fn ec1_table_version_race_rejects_conflicting_pins() {
        let h = Harness::new();
        let msg = h.assert_race_precondition_failed(
            TBL_ITEMS,
            insert_versioned_row(TBL_ITEMS, PgValue::text("k1")),
            &[
                table_pre(TBL_ITEMS, SqlVal::Text("k1".into()), 0),
                table_pre(TBL_ITEMS, SqlVal::Text("k1".into()), 1),
            ],
            &[sentinel_op("s-ec1-t1")],
            "s-ec1-t1",
            "op-ec1-t1",
        );
        assert_eq!(
            msg,
            "CAS conflict on cas_items 'k1': expected version 0, got 1"
        );

        // Hard-deleted versioned row also locks zero rows on the first FOR UPDATE.
        h.backend
            .commit(
                &[table_pre(TBL_ITEMS, SqlVal::Text("k-del".into()), 0)],
                &[table_put_op(
                    TBL_ITEMS,
                    SqlVal::Text("k-del".into()),
                    "initial",
                )],
            )
            .unwrap();
        h.backend
            .commit(
                &[table_pre(TBL_ITEMS, SqlVal::Text("k-del".into()), 1)],
                &[CommitOp::TableDelete {
                    table: TBL_ITEMS.into(),
                    pk: SqlVal::Text("k-del".into()),
                    actor: CALLER.into(),
                    silent: false,
                }],
            )
            .unwrap();
        let msg2 = h.assert_race_precondition_failed(
            TBL_ITEMS,
            insert_versioned_row(TBL_ITEMS, PgValue::text("k-del")),
            &[
                table_pre(TBL_ITEMS, SqlVal::Text("k-del".into()), 0),
                table_pre(TBL_ITEMS, SqlVal::Text("k-del".into()), 1),
            ],
            &[
                table_put_op(TBL_ITEMS, SqlVal::Text("k-del".into()), "clobber"),
                sentinel_op("s-ec1-t2"),
            ],
            "s-ec1-t2",
            "op-ec1-t2",
        );
        assert_eq!(
            msg2,
            "CAS conflict on cas_items 'k-del': expected version 0, got 1"
        );
        let row = h
            .backend
            .read(StoreRead::TableGet {
                table: TBL_ITEMS.into(),
                pk: SqlVal::Text("k-del".into()),
            })
            .unwrap();
        assert!(matches!(row, StoreReadResult::TableRow(None)));
    }

    #[test]
    fn ec1_edge_exists_race_rejects_conflicting_pins() {
        let h = Harness::new();
        let dst = Handle::Node("b".into());
        let msg = h.assert_race_precondition_failed(
            "edges",
            insert_edge("a", "node:b", "depends_on"),
            &[
                edge_pre("a", dst.clone(), Some("depends_on"), false),
                edge_pre("a", dst, Some("depends_on"), true),
            ],
            &[sentinel_op("s-ec1-e1")],
            "s-ec1-e1",
            "op-ec1-e1",
        );
        assert_eq!(
            msg,
            "edge a -> node:b (depends_on) exists=true, expected false"
        );
    }

    #[test]
    fn ec2_normalized_node_key_race_rejects_conflicting_pins() {
        let h = Harness::new();
        for (first, second, canonical, tag) in
            [("n1", " n1 ", "n1", "fwd"), (" n2 ", "n2", "n2", "rev")]
        {
            let sentinel = format!("s-ec2-n-{tag}");
            let op_id = format!("op-ec2-n-{tag}");
            let msg = h.assert_race_precondition_failed(
                "nodes",
                insert_node(canonical),
                &[node_pre(first, 0), node_pre(second, 1)],
                &[sentinel_op(&sentinel)],
                &sentinel,
                &op_id,
            );
            assert_eq!(
                msg,
                format!("CAS conflict on node '{canonical}': expected version 0, got 1")
            );
        }
    }

    #[test]
    fn ec2_normalized_edge_key_race_rejects_conflicting_pins() {
        let h = Harness::new();
        let cases = [
            (
                "a",
                " a ",
                "a",
                Handle::Node("b".into()),
                Handle::Node("b".into()),
                None,
                Some(""),
                "",
                "none-empty",
            ),
            (
                " a2 ",
                "a2",
                "a2",
                Handle::Node("b".into()),
                Handle::Node("b".into()),
                Some(""),
                None,
                "",
                "empty-none",
            ),
            (
                "a3",
                " a3 ",
                "a3",
                Handle::Node("b".into()),
                Handle::parse(" node:b ").unwrap(),
                Some("relates_to"),
                Some("relates_to"),
                "relates_to",
                "trimmed-dst",
            ),
        ];
        for (src1, src2, canon_src, dst1, dst2, k1, k2, canon_k, tag) in cases {
            let sentinel = format!("s-ec2-e-{tag}");
            let op_id = format!("op-ec2-e-{tag}");
            let msg = h.assert_race_precondition_failed(
                "edges",
                insert_edge(canon_src, "node:b", canon_k),
                &[
                    edge_pre(src1, dst1, k1, false),
                    edge_pre(src2, dst2, k2, true),
                ],
                &[sentinel_op(&sentinel)],
                &sentinel,
                &op_id,
            );
            assert_eq!(
                msg,
                format!("edge {canon_src} -> node:b ({canon_k}) exists=true, expected false")
            );
        }
    }

    #[test]
    fn ec2_normalized_table_key_race_rejects_conflicting_pins() {
        let h = Harness::new();
        let text_spec = text_table_spec(TBL_ITEMS, true);
        let raw_text_pk = SqlVal::from(" k-pad ");
        let norm_text_pk = text_spec.validate_pk(raw_text_pk.clone()).unwrap();
        assert_eq!(norm_text_pk.display_key(), " k-pad ");
        let msg_text = h.assert_race_precondition_failed(
            TBL_ITEMS,
            insert_versioned_row(TBL_ITEMS, PgValue::text(norm_text_pk.display_key())),
            &[
                table_pre(TBL_ITEMS, raw_text_pk, 0),
                table_pre(TBL_ITEMS, norm_text_pk, 1),
            ],
            &[sentinel_op("s-ec2-t-text")],
            "s-ec2-t-text",
            "op-ec2-t-text",
        );
        assert_eq!(
            msg_text,
            "CAS conflict on cas_items ' k-pad ': expected version 0, got 1"
        );

        let int_spec = int_table_spec();
        let pk_i32 = SqlVal::from(42_i32);
        let pk_i64 = int_spec.validate_pk(SqlVal::from(42_i64)).unwrap();
        assert_eq!(
            int_spec.validate_pk(pk_i32.clone()).unwrap().display_key(),
            pk_i64.display_key()
        );
        let msg_int = h.assert_race_precondition_failed(
            TBL_INT_ITEMS,
            insert_versioned_row(TBL_INT_ITEMS, PgValue::int64(42)),
            &[
                table_pre(TBL_INT_ITEMS, pk_i32, 0),
                table_pre(TBL_INT_ITEMS, pk_i64, 1),
            ],
            &[sentinel_op("s-ec2-t-int")],
            "s-ec2-t-int",
            "op-ec2-t-int",
        );
        assert_eq!(
            msg_int,
            "CAS conflict on cas_int_items '42': expected version 0, got 1"
        );
    }

    #[test]
    fn ec3_validation_precedence_and_unversioned_tables() {
        let h = Harness::new();
        let dst = Handle::Node("b".into());
        let long_kind = "a".repeat(65);

        // Unversioned [0, 1] with an injected insert after the first empty FOR UPDATE
        // must still return Validation rather than PreconditionFailed.
        h.probe
            .arm_insert(TBL_UNVER, insert_unversioned_row(TBL_UNVER, "u-race"));
        let err = h.assert_rejected_no_side_effects(
            &[
                table_pre(TBL_UNVER, SqlVal::Text("u-race".into()), 0),
                table_pre(TBL_UNVER, SqlVal::Text("u-race".into()), 1),
            ],
            &[sentinel_op("s-ec3-unver-race")],
            "s-ec3-unver-race",
            "op-ec3-unver-race",
            0,
        );
        assert_eq!(h.probe.injections_fired.load(Ordering::SeqCst), 1);
        assert!(
            matches!(&err, CommitError::Validation(m) if m.contains("is not versioned")),
            "expected unversioned Validation error, got {err:?}"
        );

        // Wrong PK type whose display_key() matches the first pin ("42") passes
        // upfront input validation and must still fail Validation inside
        // check_table_version_tx even when a row is injected in between.
        h.probe.arm_insert(
            TBL_ITEMS,
            insert_versioned_row(TBL_ITEMS, PgValue::text("42")),
        );
        let err = h.assert_rejected_no_side_effects(
            &[
                table_pre(TBL_ITEMS, SqlVal::Text("42".into()), 0),
                table_pre(TBL_ITEMS, SqlVal::Int(42), 1),
            ],
            &[sentinel_op("s-ec3-pk-race")],
            "s-ec3-pk-race",
            "op-ec3-pk-race",
            0,
        );
        assert_eq!(h.probe.injections_fired.load(Ordering::SeqCst), 1);
        assert!(
            matches!(&err, CommitError::Validation(_)),
            "expected PK-type Validation error, got {err:?}"
        );

        let static_cases: Vec<(&str, Vec<Precondition>, Option<&str>)> = vec![
            (
                "unver-0-1",
                vec![
                    table_pre(TBL_UNVER, SqlVal::Text("u1".into()), 0),
                    table_pre(TBL_UNVER, SqlVal::Text("u1".into()), 1),
                ],
                Some("is not versioned"),
            ),
            (
                "unver-1-0",
                vec![
                    table_pre(TBL_UNVER, SqlVal::Text("u2".into()), 1),
                    table_pre(TBL_UNVER, SqlVal::Text("u2".into()), 0),
                ],
                Some("is not versioned"),
            ),
            (
                "int-pk-mismatch",
                vec![
                    table_pre(TBL_INT_ITEMS, SqlVal::Int(7), 0),
                    table_pre(TBL_INT_ITEMS, SqlVal::Text("7".into()), 1),
                ],
                None,
            ),
            (
                "pk-leading-ctrl",
                vec![
                    table_pre(TBL_ITEMS, SqlVal::Text("k1".into()), 0),
                    table_pre(TBL_ITEMS, SqlVal::Text("\tk1".into()), 1),
                ],
                Some("control chars"),
            ),
            (
                "pk-blank",
                vec![
                    table_pre(TBL_ITEMS, SqlVal::Text("   ".into()), 0),
                    table_pre(TBL_ITEMS, SqlVal::Text("   ".into()), 1),
                ],
                None,
            ),
            (
                "pk-null",
                vec![
                    table_pre(TBL_ITEMS, SqlVal::Null, 0),
                    table_pre(TBL_ITEMS, SqlVal::Null, 1),
                ],
                None,
            ),
            (
                "unreg-pair",
                vec![
                    table_pre("no_such_tbl", SqlVal::Text("k1".into()), 0),
                    table_pre("no_such_tbl", SqlVal::Text("k1".into()), 1),
                ],
                Some("is not registered"),
            ),
            (
                "unreg-after-valid",
                vec![
                    table_pre(TBL_ITEMS, SqlVal::Text("k1".into()), 0),
                    table_pre("no_such_tbl", SqlVal::Text("k1".into()), 1),
                ],
                Some("is not registered"),
            ),
            (
                "edge-kind-upper",
                vec![
                    edge_pre("a", dst.clone(), Some("BAD_KIND"), false),
                    edge_pre("a", dst.clone(), Some("BAD_KIND"), true),
                ],
                None,
            ),
            (
                "edge-kind-space",
                vec![
                    edge_pre("a", dst.clone(), None, false),
                    edge_pre("a", dst.clone(), Some(" "), true),
                ],
                None,
            ),
            (
                "edge-kind-long",
                vec![
                    edge_pre("a", dst.clone(), None, false),
                    edge_pre("a", dst, Some(&long_kind), true),
                ],
                None,
            ),
        ];

        for (tag, pre, needle) in static_cases {
            h.probe.disarm();
            let sentinel = format!("s-ec3-{tag}");
            let op_id = format!("op-ec3-{tag}");
            let err = h.assert_rejected_no_side_effects(
                &pre,
                &[sentinel_op(&sentinel)],
                &sentinel,
                &op_id,
                0,
            );
            match (&err, needle) {
                (CommitError::Validation(msg), Some(sub)) => {
                    assert!(
                        msg.contains(sub),
                        "case {tag}: expected Validation containing '{sub}', got '{msg}'"
                    );
                }
                (CommitError::Validation(_), None) => {}
                _ => panic!("case {tag}: expected Validation, got {err:?}"),
            }
        }
    }

    #[test]
    fn ec4_duplicate_identical_distinct_keys_and_live_conflicts() {
        let h = Harness::new();
        let dst_b = Handle::Node("b".into());
        let dst_c = Handle::Node("c".into());

        // Duplicate-identical pins succeed when state is unchanged and still issue
        // both SELECT ... FOR UPDATE reads.
        h.probe.watch_table("nodes");
        h.backend
            .commit(&[node_pre("n-dup", 0), node_pre("n-dup", 0)], &[])
            .unwrap();
        assert_eq!(h.probe.for_update_matches.load(Ordering::SeqCst), 2);

        h.probe.disarm();
        let created_n = h
            .backend
            .commit(
                &[node_pre("n-dup", 0), node_pre(" n-dup ", 0)],
                &[CommitOp::PutNode {
                    id: Some("n-dup".into()),
                    tags: vec!["doc".into()],
                    owner: CALLER.into(),
                    body: json!({"v": 1}),
                }],
            )
            .unwrap();
        assert_eq!(created_n.nodes[0].version, 1);

        h.probe.watch_table("nodes");
        h.backend
            .commit(&[node_pre("n-dup", 1), node_pre("n-dup", 1)], &[])
            .unwrap();
        assert_eq!(h.probe.for_update_matches.load(Ordering::SeqCst), 2);

        h.probe.watch_table(TBL_ITEMS);
        let created_t = h
            .backend
            .commit(
                &[
                    table_pre(TBL_ITEMS, SqlVal::Text("42".into()), 0),
                    table_pre(TBL_ITEMS, SqlVal::Text("42".into()), 0),
                ],
                &[table_put_op(TBL_ITEMS, SqlVal::Text("42".into()), "v1")],
            )
            .unwrap();
        assert_eq!(created_t.table_rows[0].row.version, Some(1));
        assert_eq!(h.probe.for_update_matches.load(Ordering::SeqCst), 2);

        h.probe.watch_table(TBL_ITEMS);
        h.backend
            .commit(
                &[
                    table_pre(TBL_ITEMS, SqlVal::Text("42".into()), 1),
                    table_pre(TBL_ITEMS, SqlVal::Text("42".into()), 1),
                ],
                &[],
            )
            .unwrap();
        assert_eq!(h.probe.for_update_matches.load(Ordering::SeqCst), 2);

        h.probe.watch_table(TBL_UNVER);
        h.backend
            .commit(
                &[
                    table_pre(TBL_UNVER, SqlVal::Text("u-dup".into()), 0),
                    table_pre(TBL_UNVER, SqlVal::Text("u-dup".into()), 0),
                ],
                &[table_put_op(TBL_UNVER, SqlVal::Text("u-dup".into()), "ok")],
            )
            .unwrap();
        assert_eq!(h.probe.for_update_matches.load(Ordering::SeqCst), 2);

        h.probe.watch_table("edges");
        h.backend
            .commit(
                &[
                    edge_pre("ea", dst_b.clone(), Some("links"), false),
                    edge_pre("ea", dst_b.clone(), Some("links"), false),
                ],
                &[CommitOp::PutEdge {
                    actor: CALLER.into(),
                    src: "ea".into(),
                    dst: dst_b.clone(),
                    kind: Some("links".into()),
                }],
            )
            .unwrap();
        assert_eq!(h.probe.for_update_matches.load(Ordering::SeqCst), 2);

        h.probe.watch_table("edges");
        h.backend
            .commit(
                &[
                    edge_pre("ea", dst_b.clone(), Some("links"), true),
                    edge_pre("ea", dst_b.clone(), Some("links"), true),
                ],
                &[],
            )
            .unwrap();
        assert_eq!(h.probe.for_update_matches.load(Ordering::SeqCst), 2);

        h.probe.watch_table("edges");
        h.backend
            .commit(
                &[
                    edge_pre("eb", dst_b.clone(), None, false),
                    edge_pre(" eb ", dst_b.clone(), Some(""), false),
                ],
                &[],
            )
            .unwrap();
        assert_eq!(h.probe.for_update_matches.load(Ordering::SeqCst), 2);

        // Distinct node IDs, edge src/dst/kind, table names, and untrimmed text PKs
        // remain independent in a single batch.
        h.probe.disarm();
        h.backend
            .commit(
                &[
                    node_pre("n-dup", 1),
                    node_pre("n-absent", 0),
                    edge_pre("ea", dst_b.clone(), Some("links"), true),
                    edge_pre("ea", dst_b.clone(), Some("other"), false),
                    edge_pre("ea", dst_c, Some("links"), false),
                    edge_pre("other-src", dst_b.clone(), Some("links"), false),
                    table_pre(TBL_ITEMS, SqlVal::Text("42".into()), 1),
                    table_pre(TBL_ITEMS, SqlVal::Text("43".into()), 0),
                    table_pre(TBL_ITEMS, SqlVal::Text(" 42 ".into()), 0),
                    table_pre(TBL_ITEMS_B, SqlVal::Text("42".into()), 0),
                    table_pre(TBL_INT_ITEMS, SqlVal::Int(42), 0),
                ],
                &[sentinel_op("s-ec4-distinct-ok")],
            )
            .unwrap();

        // Injected insert between two identical expected: 0 / exists: false pins
        // must still fail closed on the second SELECT ... FOR UPDATE.
        h.assert_race_precondition_failed(
            "nodes",
            insert_node("n-dup-race"),
            &[node_pre("n-dup-race", 0), node_pre("n-dup-race", 0)],
            &[sentinel_op("s-ec4-nr")],
            "s-ec4-nr",
            "op-ec4-nr",
        );
        h.assert_race_precondition_failed(
            TBL_ITEMS,
            insert_versioned_row(TBL_ITEMS, PgValue::text("t-dup-race")),
            &[
                table_pre(TBL_ITEMS, SqlVal::Text("t-dup-race".into()), 0),
                table_pre(TBL_ITEMS, SqlVal::Text("t-dup-race".into()), 0),
            ],
            &[sentinel_op("s-ec4-tr")],
            "s-ec4-tr",
            "op-ec4-tr",
        );
        h.assert_race_precondition_failed(
            TBL_UNVER,
            insert_unversioned_row(TBL_UNVER, "u-dup-race"),
            &[
                table_pre(TBL_UNVER, SqlVal::Text("u-dup-race".into()), 0),
                table_pre(TBL_UNVER, SqlVal::Text("u-dup-race".into()), 0),
            ],
            &[sentinel_op("s-ec4-ur")],
            "s-ec4-ur",
            "op-ec4-ur",
        );
        h.assert_race_precondition_failed(
            "edges",
            insert_edge("er", "node:b", "links"),
            &[
                edge_pre("er", dst_b.clone(), Some("links"), false),
                edge_pre("er", dst_b.clone(), Some("links"), false),
            ],
            &[sentinel_op("s-ec4-er")],
            "s-ec4-er",
            "op-ec4-er",
        );

        // Static conflicting pairs without injection fail on both absent and live rows.
        let static_conflicts: Vec<(&str, Vec<Precondition>)> = vec![
            (
                "n-abs-0-1",
                vec![node_pre("n-abs", 0), node_pre("n-abs", 1)],
            ),
            (
                "n-abs-1-0",
                vec![node_pre("n-abs", 1), node_pre("n-abs", 0)],
            ),
            (
                "n-live-0-1",
                vec![node_pre("n-dup", 0), node_pre("n-dup", 1)],
            ),
            (
                "n-live-1-0",
                vec![node_pre("n-dup", 1), node_pre("n-dup", 0)],
            ),
            (
                "t-abs-0-1",
                vec![
                    table_pre(TBL_ITEMS, SqlVal::Text("t-abs".into()), 0),
                    table_pre(TBL_ITEMS, SqlVal::Text("t-abs".into()), 1),
                ],
            ),
            (
                "t-abs-1-0",
                vec![
                    table_pre(TBL_ITEMS, SqlVal::Text("t-abs".into()), 1),
                    table_pre(TBL_ITEMS, SqlVal::Text("t-abs".into()), 0),
                ],
            ),
            (
                "t-live-0-1",
                vec![
                    table_pre(TBL_ITEMS, SqlVal::Text("42".into()), 0),
                    table_pre(TBL_ITEMS, SqlVal::Text("42".into()), 1),
                ],
            ),
            (
                "t-live-1-0",
                vec![
                    table_pre(TBL_ITEMS, SqlVal::Text("42".into()), 1),
                    table_pre(TBL_ITEMS, SqlVal::Text("42".into()), 0),
                ],
            ),
            (
                "e-abs-f-t",
                vec![
                    edge_pre("e-abs", dst_b.clone(), Some("links"), false),
                    edge_pre("e-abs", dst_b.clone(), Some("links"), true),
                ],
            ),
            (
                "e-abs-t-f",
                vec![
                    edge_pre("e-abs", dst_b.clone(), Some("links"), true),
                    edge_pre("e-abs", dst_b.clone(), Some("links"), false),
                ],
            ),
            (
                "e-live-f-t",
                vec![
                    edge_pre("ea", dst_b.clone(), Some("links"), false),
                    edge_pre("ea", dst_b.clone(), Some("links"), true),
                ],
            ),
            (
                "e-live-t-f",
                vec![
                    edge_pre("ea", dst_b.clone(), Some("links"), true),
                    edge_pre("ea", dst_b, Some("links"), false),
                ],
            ),
        ];
        for (tag, pre) in static_conflicts {
            h.probe.disarm();
            let sentinel = format!("s-ec4-st-{tag}");
            let op_id = format!("op-ec4-st-{tag}");
            let err = h.assert_rejected_no_side_effects(
                &pre,
                &[sentinel_op(&sentinel)],
                &sentinel,
                &op_id,
                0,
            );
            assert!(
                matches!(err, CommitError::PreconditionFailed(_)),
                "case {tag}: expected PreconditionFailed, got {err:?}"
            );
        }

        // Duplicate-identical expected: 1 pins still advance rows cleanly, and
        // op_dedupe replay returns the committed result after the version moves to 2.
        h.probe.disarm();
        let upd_pre = [
            node_pre("n-dup", 1),
            node_pre("n-dup", 1),
            table_pre(TBL_ITEMS, SqlVal::Text("42".into()), 1),
            table_pre(TBL_ITEMS, SqlVal::Text("42".into()), 1),
        ];
        let upd_ops = [
            CommitOp::PutNode {
                id: Some("n-dup".into()),
                tags: vec!["doc".into()],
                owner: CALLER.into(),
                body: json!({"v": 2}),
            },
            table_put_op(TBL_ITEMS, SqlVal::Text("42".into()), "v2"),
        ];
        let meta = CommitMeta::with_client_op_id("op-ec4-upd");
        let first = h
            .backend
            .commit_with_meta(CALLER, &upd_pre, &upd_ops, &meta)
            .unwrap();
        assert!(!first.deduped);
        assert_eq!(first.nodes[0].version, 2);
        assert_eq!(first.table_rows[0].row.version, Some(2));
        let replay = h
            .backend
            .commit_with_meta(CALLER, &upd_pre, &upd_ops, &meta)
            .unwrap();
        assert!(replay.deduped);
        assert_eq!(replay.head_seq, first.head_seq);
        assert_eq!(h.backend.op_dedupe_len().unwrap(), 1);
    }
}

#[test]
fn phase1a_postgres_tenancy_migration_v1_is_existing() {
    use impromptu_core::state::{
        canonical_store_members_table_spec, inspect_sovereign_roster, PolicyRbacDoc,
        SovereignRosterSummary, LEGACY_MULTI_USER_META_TAG, POLICY_RBAC, STORE_MEMBERS_TABLE,
        STORE_META_NODE_ID, STORE_PRINCIPAL, TENANCY_MIGRATION_VERSION_KEY,
        TENANCY_MIGRATION_VERSION_V1,
    };
    use impromptu_postgres_store::{PgDriver, PgIsolation, PgValue};

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio rt");
    let driver = Arc::new(FakePgDriver::new());
    let dsn = |scope: &str| format!("postgres://localhost/impromptu?scope={scope}");
    let clear_marker = |scope: &str| {
        let d = Arc::clone(&driver);
        rt.block_on(async move {
            let mut tx = d.begin_tx(PgIsolation::ReadCommitted).await.unwrap();
            tx.execute(
                "DELETE FROM \"public\".\"store_meta\" WHERE scope = $1 AND key = $2",
                &[PgValue::text(scope), PgValue::text(TENANCY_MIGRATION_VERSION_KEY)],
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
        });
    };
    let read_marker = |scope: &str| -> Option<String> {
        let d = Arc::clone(&driver);
        rt.block_on(async move {
            let mut tx = d.begin_tx(PgIsolation::ReadCommitted).await.unwrap();
            let rows = tx
                .query(
                    "SELECT value FROM \"public\".\"store_meta\" WHERE scope = $1 AND key = $2",
                    &[PgValue::text(scope), PgValue::text(TENANCY_MIGRATION_VERSION_KEY)],
                )
                .await
                .unwrap();
            let _ = tx.rollback().await;
            rows.first().map(|r| r.get_text(0).unwrap())
        })
    };

    // 1. Fresh scope records marker '1' and stays S = 0.
    {
        let (_, be) = open_fake_store(Arc::clone(&driver), &dsn("p1a_fresh"));
        assert_eq!(inspect_sovereign_roster(be.as_ref()).unwrap(), SovereignRosterSummary::Empty);
    }
    assert_eq!(read_marker("p1a_fresh").as_deref(), Some(TENANCY_MIGRATION_VERSION_V1));

    // 2. Existing solo scope seeds `human:owner` once (S = 1) and stays idempotent on Boot 2.
    {
        let (st, _) = open_fake_store(Arc::clone(&driver), &dsn("p1a_solo"));
        st.commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some(STORE_META_NODE_ID.into()),
                tags: vec!["kind:policy".into()],
                owner: STORE_PRINCIPAL.into(),
                body: json!({ "profile": "personal", "keep": 1 }),
            }],
        )
        .unwrap();
    }
    clear_marker("p1a_solo");
    for boot in [1, 2] {
        let (st, be) = open_fake_store(Arc::clone(&driver), &dsn("p1a_solo"));
        assert_eq!(
            inspect_sovereign_roster(be.as_ref()).unwrap().sole_active_owner(),
            Some("human:owner"),
            "boot {boot}"
        );
        assert_eq!(st.node_get(STORE_META_NODE_ID).unwrap().unwrap().body, json!({ "keep": 1 }));
    }
    assert_eq!(read_marker("p1a_solo").as_deref(), Some(TENANCY_MIGRATION_VERSION_V1));

    // 3. Empty-roster previously-shared scope strips markers and stays S = 0 across Boot 1 & 2.
    {
        let (st, _) = open_fake_store(Arc::clone(&driver), &dsn("p1a_shared"));
        st.commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some(STORE_META_NODE_ID.into()),
                tags: vec!["kind:policy".into(), "MODE:MULTI-USER".into()],
                owner: STORE_PRINCIPAL.into(),
                body: json!({
                    "profile": "SHARED",
                    "tenancy": { "mode": "multi_user" },
                    "multi_user": true,
                    "keep": "yes"
                }),
            }],
        )
        .unwrap();
    }
    clear_marker("p1a_shared");
    for boot in [1, 2] {
        let (st, be) = open_fake_store(Arc::clone(&driver), &dsn("p1a_shared"));
        assert_eq!(
            inspect_sovereign_roster(be.as_ref()).unwrap(),
            SovereignRosterSummary::Empty,
            "boot {boot}"
        );
        let meta = st.node_get(STORE_META_NODE_ID).unwrap().unwrap();
        assert_eq!(meta.body, json!({ "keep": "yes" }), "boot {boot}");
        assert!(
            !meta
                .tags
                .iter()
                .any(|t| t.trim().eq_ignore_ascii_case(LEGACY_MULTI_USER_META_TAG)),
            "boot {boot}: {:?}",
            meta.tags
        );
    }
    assert_eq!(read_marker("p1a_shared").as_deref(), Some(TENANCY_MIGRATION_VERSION_V1));

    // 4. Populated store_members scope never auto-seeds `human:owner`.
    {
        let (st, _) = open_fake_store(Arc::clone(&driver), &dsn("p1a_pop"));
        st.ensure_table_spec(&canonical_store_members_table_spec()).unwrap();
        st.commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::TablePut {
                table: STORE_MEMBERS_TABLE.into(),
                pk: SqlVal::Text("human:alice".into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text("human:alice".into())),
                    ("role".into(), SqlVal::Text("owner".into())),
                    ("status".into(), SqlVal::Text("active".into())),
                    ("joined_at_ms".into(), SqlVal::Int(1)),
                    ("updated_at_ms".into(), SqlVal::Int(1)),
                ]),
                actor: STORE_PRINCIPAL.into(),
                silent: false,
            }],
        )
        .unwrap();
    }
    clear_marker("p1a_pop");
    {
        let (_, be) = open_fake_store(Arc::clone(&driver), &dsn("p1a_pop"));
        assert_eq!(
            inspect_sovereign_roster(be.as_ref()).unwrap().sole_active_owner(),
            Some("human:alice")
        );
    }

    // 5. Legacy policy:rbac normalizes to `roster` and seeds configured solo owner.
    {
        let (st, _) = open_fake_store(Arc::clone(&driver), &dsn("p1a_rbac"));
        st.commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some(POLICY_RBAC.into()),
                tags: vec!["policy".into()],
                owner: STORE_PRINCIPAL.into(),
                body: json!({
                    "enabled": true,
                    "enforce_owner_only_in_multi_user": true,
                    "tenancy": { "mode": "single_user", "owner": "human:alice" }
                }),
            }],
        )
        .unwrap();
    }
    clear_marker("p1a_rbac");
    {
        let (st, be) = open_fake_store(Arc::clone(&driver), &dsn("p1a_rbac"));
        assert_eq!(
            inspect_sovereign_roster(be.as_ref()).unwrap().sole_active_owner(),
            Some("human:alice")
        );
        let body = st.node_get(POLICY_RBAC).unwrap().unwrap().body;
        assert!(body.get("enforce_owner_only_in_multi_user").is_none());
        assert!(body.get("tenancy").is_none());
        let parsed: PolicyRbacDoc = serde_json::from_value(body).unwrap();
        assert!(parsed.effective_roster().unwrap().is_owner("human:alice"));
    }

    // 6. Unsupported marker '99' fails closed.
    {
        let d = Arc::clone(&driver);
        rt.block_on(async move {
            let mut tx = d.begin_tx(PgIsolation::ReadCommitted).await.unwrap();
            tx.execute(
                "INSERT INTO \"public\".\"store_meta\" (scope, key, value) VALUES ($1, $2, $3) \
                 ON CONFLICT (scope, key) DO UPDATE SET value = EXCLUDED.value",
                &[
                    PgValue::text("p1a_fresh"),
                    PgValue::text(TENANCY_MIGRATION_VERSION_KEY),
                    PgValue::text("99"),
                ],
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
        });
    }
    let err = support::open_fake_backend(Arc::clone(&driver), &dsn("p1a_fresh"))
        .err()
        .expect("unsupported tenancy_migration_version must fail closed");
    assert!(err.contains(TENANCY_MIGRATION_VERSION_KEY), "{err}");
}
