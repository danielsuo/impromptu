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
    assert_eq!(driver.applied_migration_versions("imp_test"), vec![1]);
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
    for (idx, empty_caller) in ["", OMITTED_ACTOR].into_iter().enumerate() {
        let id = format!("pg-solo-meta-{idx}");
        pg_single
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
            .unwrap();
        assert_eq!(
            single_store.node_get(&id).unwrap().unwrap().owner,
            DEFAULT_HUMAN_PRINCIPAL
        );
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
    drop(backend);
}
