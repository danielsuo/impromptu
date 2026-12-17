//! Behavioral & index-plan tests for the time-indexed [`UsageRecord`] Store table.

use impromptu_store::{open_store_path, Caller, CommitOp, TableQuery};
use impromptu_telemetry::{
    append_usage_batch, append_usage_record, ensure_usage_tables,
    migrate_legacy_usage_from_primary, prune_usage_records, query_usage_window, UsageQuery,
    UsageRecord,
};
use rusqlite::Connection;

#[test]
fn usage_table_slicing_pagination_and_pruning() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("usage.db");
    let store = open_store_path(&db).unwrap();
    let caller = Caller::new("usage-test");
    ensure_usage_tables(&store).unwrap();

    // Negative timestamps rejected.
    assert!(append_usage_record(
        &store,
        &caller,
        UsageRecord { ts_ms: -5, ..Default::default() }
    )
    .is_err());

    let now_ms = 1_800_000_000_000i64;
    let h_ms = 3_600_000i64;
    let records = vec![
        UsageRecord {
            ts_ms: now_ms - 25 * h_ms,
            agent_id: "worker1".into(),
            provider: "cloud_a".into(),
            endpoint: "cloud_a:prod".into(),
            bucket_key: "cloud_a:prod:3p-units-daily".into(),
            model: "model-pro-high".into(),
            requests: 1,
            tokens_in: 1000,
            tokens_out: 200,
            weighted_units: Some(4000.0),
            ..Default::default()
        },
        UsageRecord {
            ts_ms: now_ms - 19 * h_ms,
            agent_id: "worker1".into(),
            provider: "cloud_a".into(),
            endpoint: "cloud_a:prod".into(),
            bucket_key: "cloud_a:prod:3p-units-daily".into(),
            model: "model-pro-high".into(),
            requests: 1,
            tokens_in: 2000,
            tokens_cached: 500,
            tokens_out: 300,
            weighted_units: Some(7500.0),
            errors_429: 1,
            http_status: Some(429),
            ..Default::default()
        },
        UsageRecord {
            ts_ms: now_ms - 2 * h_ms,
            agent_id: "worker2".into(),
            provider: "cloud_a".into(),
            endpoint: "cloud_a:canary".into(),
            bucket_key: "cloud_a:canary:shared-dynamic".into(),
            model: "claude-sonnet-4-6".into(),
            requests: 1,
            tokens_in: 500,
            tokens_out: 100,
            latency_ms: Some(140),
            ..Default::default()
        },
        UsageRecord {
            ts_ms: now_ms - 60_000,
            agent_id: "worker2".into(),
            provider: "cloud_a".into(),
            endpoint: "cloud_a:canary".into(),
            bucket_key: "cloud_a:canary:shared-dynamic".into(),
            model: "claude-sonnet-4-6".into(),
            requests: 1,
            tokens_in: 800,
            tokens_out: 150,
            latency_ms: Some(90),
            ..Default::default()
        },
    ];
    assert_eq!(append_usage_batch(&store, &caller, &records).unwrap(), 4);

    // 20h slice on cloud_a:prod returns only the 19h-old record, excluding 25h-old & canary.
    let prod_20h = query_usage_window(
        &store,
        &UsageQuery {
            since_ms: now_ms - 20 * h_ms,
            endpoint: Some("cloud_a:prod".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(prod_20h.len(), 1);
    assert_eq!(prod_20h[0].tokens_in, 2000);
    assert_eq!(prod_20h[0].errors_429, 1);

    // 4h slice on bucket cloud_a:canary:shared-dynamic returns both recent canary records.
    let auto_4h = query_usage_window(
        &store,
        &UsageQuery {
            since_ms: now_ms - 4 * h_ms,
            bucket_key: Some("cloud_a:canary:shared-dynamic".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(auto_4h.len(), 2);

    // Agent filter + until_ms slice.
    let w2_early = query_usage_window(
        &store,
        &UsageQuery {
            since_ms: now_ms - 10 * h_ms,
            until_ms: Some(now_ms - h_ms),
            agent_id: Some("worker2".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(w2_early.len(), 1);
    assert_eq!(w2_early[0].tokens_in, 500);

    // Verify SQLite uses composite indexes (never full table scan) on sibling `telemetry.db`
    // and that primary `store.db` does NOT hold the `usage` table.
    let primary_conn = Connection::open(&db).unwrap();
    let primary_usage_tables: i64 = primary_conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='usage'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(primary_usage_tables, 0, "primary store.db must not create `usage` table");

    let tel_db = dir.path().join("telemetry.db");
    let conn = Connection::open(&tel_db).unwrap();
    let explain = |sql: &str, params: &[&str]| -> String {
        let mut stmt = conn.prepare(sql).unwrap();
        let details: Vec<String> = stmt
            .query_map(rusqlite::params_from_iter(params.iter().copied()), |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        details.join(" | ")
    };
    let p1 = explain(
        "EXPLAIN QUERY PLAN SELECT id, ts_ms FROM usage WHERE ts_ms >= ?1 ORDER BY ts_ms ASC, id ASC LIMIT 5000",
        &["0"],
    );
    assert!(p1.contains("idx_usage_ts"), "expected idx_usage_ts, got: {p1}");
    for (sql, idx) in [
        ("EXPLAIN QUERY PLAN SELECT id, ts_ms FROM usage WHERE ts_ms >= ?1 AND endpoint = ?2 ORDER BY ts_ms ASC, id ASC LIMIT 5000", "idx_usage_endpoint_ts"),
        ("EXPLAIN QUERY PLAN SELECT id, ts_ms FROM usage WHERE ts_ms >= ?1 AND bucket_key = ?2 ORDER BY ts_ms ASC, id ASC LIMIT 5000", "idx_usage_bucket_ts"),
        ("EXPLAIN QUERY PLAN SELECT id, ts_ms FROM usage WHERE ts_ms >= ?1 AND agent_id = ?2 ORDER BY ts_ms ASC, id ASC LIMIT 5000", "idx_usage_agent_ts"),
    ] {
        let joined = explain(sql, &["0", "x"]);
        assert!(joined.contains(idx), "expected `{idx}` for `{sql}`, got: {joined}");
    }

    // Prune older than 20h removes the 25h-old record cleanly.
    let pruned = prune_usage_records(&store, &caller, now_ms - 20 * h_ms).unwrap();
    assert_eq!(pruned, 1);
    let remaining = query_usage_window(&store, &UsageQuery::default()).unwrap();
    assert_eq!(remaining.len(), 3);
}

#[test]
fn usage_query_paginates_past_sqlite_page_cap_without_duplicates() {
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("page-test");
    let base_ts = 1_800_000_000_000i64;
    let bulk: Vec<UsageRecord> = (0..5_400)
        .map(|i| UsageRecord {
            id: format!("bulk:{i:05}"),
            ts_ms: base_ts + (i / 10) * 1000,
            agent_id: format!("w{}", i % 3),
            provider: "cloud_a".into(),
            endpoint: "cloud_a:prod".into(),
            bucket_key: "cloud_a:prod:b".into(),
            model: "m".into(),
            requests: 1,
            tokens_in: 10,
            source: "live".into(),
            ..Default::default()
        })
        .collect();
    assert_eq!(append_usage_batch(&store, &caller, &bulk).unwrap(), 5_400);

    let all = query_usage_window(
        &store,
        &UsageQuery { since_ms: base_ts, endpoint: Some("cloud_a:prod".into()), ..Default::default() },
    )
    .unwrap();
    assert_eq!(all.len(), 5_400);
}

#[test]
fn usage_endpoint_window_slice_latency_stays_fast_across_10k_rows() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("usage_bench.db");
    let store = open_store_path(&db).unwrap();
    let caller = Caller::new("bench-test");
    ensure_usage_tables(&store).unwrap();

    let now_ms = 1_800_000_000_000i64;
    let h_ms = 3_600_000i64;
    let rows: Vec<UsageRecord> = (0..10_000)
        .map(|i| {
            let age_h = (i % 72) as i64;
            let ep = if i % 20 == 0 { "cloud_a:prod" } else { "cloud_a:canary" };
            UsageRecord {
                id: format!("bench:{i:05}"),
                ts_ms: now_ms - age_h * h_ms,
                agent_id: format!("w{}", i % 8),
                provider: "cloud_a".into(),
                endpoint: ep.into(),
                bucket_key: format!("{ep}:b"),
                model: "m".into(),
                requests: 1,
                tokens_in: 100,
                source: "live".into(),
                ..Default::default()
            }
        })
        .collect();
    assert_eq!(append_usage_batch(&store, &caller, &rows).unwrap(), 10_000);

    let t0 = std::time::Instant::now();
    let sliced = query_usage_window(
        &store,
        &UsageQuery {
            since_ms: now_ms - 20 * h_ms,
            endpoint: Some("cloud_a:prod".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let elapsed = t0.elapsed();
    assert!(!sliced.is_empty() && sliced.len() < 200);
    assert!(
        elapsed.as_millis() < 500,
        "20h endpoint slice across 10k rows took {}ms (> 500ms budget)",
        elapsed.as_millis()
    );
}

#[test]
fn usage_query_paginates_past_5000_rows_sharing_identical_ts_ms() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("same_ts.db");
    let sqlite_store = open_store_path(&db).unwrap();
    for store in [impromptu_store::in_memory_store(), sqlite_store] {
        let caller = Caller::new("same-ts-test");
        let same_ts = 1_800_000_000_000i64;
        let mut bulk: Vec<UsageRecord> = (0..5_150)
            .map(|i| UsageRecord {
                id: format!("same:{i:05}"),
                ts_ms: same_ts,
                agent_id: "w1".into(),
                provider: "cloud_a".into(),
                endpoint: "cloud_a:prod".into(),
                bucket_key: "cloud_a:prod:b".into(),
                model: "m".into(),
                requests: 1,
                tokens_in: 10,
                source: "live".into(),
                ..Default::default()
            })
            .collect();
        bulk.push(UsageRecord {
            id: "after:00001".into(),
            ts_ms: same_ts + 1,
            agent_id: "w1".into(),
            provider: "cloud_a".into(),
            endpoint: "cloud_a:prod".into(),
            bucket_key: "cloud_a:prod:b".into(),
            model: "m".into(),
            requests: 1,
            tokens_in: 20,
            source: "live".into(),
            ..Default::default()
        });
        assert_eq!(append_usage_batch(&store, &caller, &bulk).unwrap(), 5_151);

        let all = query_usage_window(
            &store,
            &UsageQuery { since_ms: same_ts, endpoint: Some("cloud_a:prod".into()), ..Default::default() },
        )
        .unwrap();
        assert_eq!(all.len(), 5_151);
        assert_eq!(all.last().unwrap().id, "after:00001");
    }
}

#[test]
fn migrate_legacy_usage_from_primary_moves_tied_batches_and_drops_empty() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let store = open_store_path(&db).unwrap();
    let caller = Caller::new("migrate-usage-test");

    // 1. Clean store with no legacy `usage` table -> zero DDL, zero sibling creation.
    assert_eq!(migrate_legacy_usage_from_primary(&store, &caller).unwrap(), 0);
    assert!(!dir.path().join("telemetry.db").exists());

    // 2. Seed >500 legacy rows sharing identical `ts_ms` directly in primary `store.db`.
    store.ensure_record_table::<UsageRecord>().unwrap();
    let same_ts = 1_800_000_000_000i64;
    let mut ops = Vec::with_capacity(550);
    for i in 0..550usize {
        let r = UsageRecord {
            id: format!("legacy:{i:04}"),
            ts_ms: same_ts,
            agent_id: "w1".into(),
            provider: "cloud_a".into(),
            endpoint: "cloud_a:prod".into(),
            bucket_key: "cloud_a:prod:b".into(),
            model: "m".into(),
            requests: 1,
            tokens_in: 50,
            source: "live".into(),
            ..Default::default()
        }
        .normalized()
        .unwrap();
        ops.push(CommitOp::table_put(&caller.principal, &r, true).unwrap());
    }
    for chunk in ops.chunks(500) {
        store.commit_as(&caller, &[], chunk).unwrap();
    }

    let moved = migrate_legacy_usage_from_primary(&store, &caller).unwrap();
    assert_eq!(moved, 550);
    assert!(dir.path().join("telemetry.db").exists());
    assert!(store.try_table_query::<UsageRecord>(TableQuery::new()).unwrap().is_empty());

    let migrated = query_usage_window(
        &store,
        &UsageQuery { since_ms: same_ts, ..Default::default() },
    )
    .unwrap();
    assert_eq!(migrated.len(), 550);

    // 3. Subsequent usage writes land in `telemetry.db` without bumping primary `store.db` seq.
    let seq_before = store.head_seq().unwrap();
    append_usage_record(
        &store,
        &caller,
        UsageRecord {
            id: "post-mig:0".into(),
            ts_ms: same_ts + 1_000,
            agent_id: "w1".into(),
            provider: "cloud_a".into(),
            endpoint: "cloud_a:prod".into(),
            bucket_key: "cloud_a:prod:b".into(),
            model: "m".into(),
            requests: 2,
            tokens_in: 120,
            source: "live".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(store.head_seq().unwrap(), seq_before);
    assert_eq!(
        query_usage_window(&store, &UsageQuery { since_ms: same_ts, ..Default::default() })
            .unwrap()
            .len(),
        551
    );
    // Idempotent second migration call.
    assert_eq!(migrate_legacy_usage_from_primary(&store, &caller).unwrap(), 0);
}

#[test]
fn migrate_legacy_usage_from_primary_preserves_fresher_telemetry_rows() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let store = open_store_path(&db).unwrap();
    let caller = Caller::new("migrate-usage-preserve-test");
    let same_ts = 1_800_000_000_000i64;
    let bucket_id = format!("collector_1m:acme:prod:acme:prod:daily:m:{same_ts}");

    // 1. Seed a fresher deterministic rollup directly in `telemetry.db`.
    ensure_usage_tables(&store).unwrap();
    append_usage_record(
        &store,
        &caller,
        UsageRecord {
            id: bucket_id.clone(),
            ts_ms: same_ts,
            agent_id: "w1".into(),
            provider: "acme".into(),
            endpoint: "acme:prod".into(),
            bucket_key: "acme:prod:daily".into(),
            model: "m".into(),
            requests: 5,
            tokens_in: 400,
            tokens_out: 100,
            source: "collector".into(),
            ..Default::default()
        },
    )
    .unwrap();

    // 2. Seed an older/smaller legacy row with the same deterministic PK in primary `store.db`.
    store.ensure_record_table::<UsageRecord>().unwrap();
    let stale = UsageRecord {
        id: bucket_id.clone(),
        ts_ms: same_ts,
        agent_id: "w1".into(),
        provider: "acme".into(),
        endpoint: "acme:prod".into(),
        bucket_key: "acme:prod:daily".into(),
        model: "m".into(),
        requests: 2,
        tokens_in: 150,
        tokens_out: 50,
        source: "collector".into(),
        ..Default::default()
    }
    .normalized()
    .unwrap();
    let legacy_only = UsageRecord {
        id: "legacy_only:1".into(),
        ts_ms: same_ts + 1,
        agent_id: "w1".into(),
        provider: "acme".into(),
        endpoint: "acme:prod".into(),
        bucket_key: "acme:prod:daily".into(),
        model: "m".into(),
        requests: 1,
        tokens_in: 10,
        source: "live".into(),
        ..Default::default()
    }
    .normalized()
    .unwrap();
    store
        .commit_as(
            &caller,
            &[],
            &[
                CommitOp::table_put(&caller.principal, &stale, true).unwrap(),
                CommitOp::table_put(&caller.principal, &legacy_only, true).unwrap(),
            ],
        )
        .unwrap();

    // 3. Migrate: only `legacy_only:1` is written; fresher `bucket_id` in `telemetry.db` is preserved;
    //    both legacy rows are deleted and legacy primary `usage` table is dropped.
    let written = migrate_legacy_usage_from_primary(&store, &caller).unwrap();
    assert_eq!(written, 1);
    assert!(store.try_table_query::<UsageRecord>(TableQuery::new()).unwrap().is_empty());

    let rows = query_usage_window(
        &store,
        &UsageQuery { since_ms: same_ts, ..Default::default() },
    )
    .unwrap();
    assert_eq!(rows.len(), 2);
    let kept = rows.iter().find(|r| r.id == bucket_id).unwrap();
    assert_eq!(kept.requests, 5);
    assert_eq!(kept.tokens_in, 400);
    assert_eq!(kept.tokens_out, 100);
}

#[test]
fn concurrent_telemetry_writes_do_not_block_core_store_writes() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let store = open_store_path(&db).unwrap();
    ensure_usage_tables(&store).unwrap();

    let now_ms = 1_800_000_000_000i64;
    let store_a = store.clone();
    let store_b = store.clone();

    let t_tel = std::thread::spawn(move || {
        let caller = Caller::new("telemetry-writer");
        for batch in 0..10 {
            let rows: Vec<UsageRecord> = (0..50)
                .map(|i| UsageRecord {
                    id: format!("conc:{batch}:{i:03}"),
                    ts_ms: now_ms + (batch as i64) * 1_000 + i,
                    agent_id: "w1".into(),
                    provider: "cloud_a".into(),
                    endpoint: "cloud_a:prod".into(),
                    bucket_key: "cloud_a:prod:b".into(),
                    model: "m".into(),
                    requests: 1,
                    tokens_in: 10,
                    source: "live".into(),
                    ..Default::default()
                })
                .collect();
            append_usage_batch(&store_a, &caller, &rows).unwrap();
        }
    });

    let t_core = std::thread::spawn(move || {
        let caller = Caller::new("core-writer");
        for i in 0..50usize {
            store_b
                .node_put(
                    &caller,
                    impromptu_store::NodePutReq {
                        id: Some(format!("task:conc-{i}")),
                        tags: vec!["task".into()],
                        body: serde_json::json!({ "idx": i }),
                        expected_version: None,
                    },
                )
                .unwrap();
        }
    });

    t_tel.join().unwrap();
    t_core.join().unwrap();

    assert!(dir.path().join("telemetry.db").exists());
    assert!(store.try_table_query::<UsageRecord>(TableQuery::new()).unwrap().is_empty());
    assert_eq!(
        query_usage_window(&store, &UsageQuery { since_ms: now_ms, ..Default::default() })
            .unwrap()
            .len(),
        500
    );
    assert_eq!(store.head_seq().unwrap(), 50);
}

#[test]
fn migrate_legacy_usage_works_on_reopened_store_without_ensure_table() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let caller = Caller::new("usage-reopen-mig");
    {
        let s1 = open_store_path(&db).unwrap();
        s1.ensure_record_table::<UsageRecord>().unwrap();
        s1.table_put(
            &caller,
            &UsageRecord {
                id: "reopen:u1".into(),
                ts_ms: 1_700_000_000_000,
                agent_id: "w1".into(),
                provider: "cloud_a".into(),
                endpoint: "cloud_a:prod".into(),
                bucket_key: "cloud_a:prod:b".into(),
                model: "m".into(),
                requests: 1,
                tokens_in: 5,
                source: "live".into(),
                ..Default::default()
            },
            None,
            true,
        )
        .unwrap();
    }

    let s2 = open_store_path(&db).unwrap();
    assert_eq!(migrate_legacy_usage_from_primary(&s2, &caller).unwrap(), 1);
    assert!(s2.try_table_query::<UsageRecord>(TableQuery::new()).unwrap().is_empty());
    assert_eq!(query_usage_window(&s2, &UsageQuery::default()).unwrap().len(), 1);
    assert_eq!(migrate_legacy_usage_from_primary(&s2, &caller).unwrap(), 0);
}
