//! Behavioral & index-plan tests for the canonical [`UsageEvent`] Store table (`usage_events`)
//! and offline legacy `usage` table migration.

use impromptu_store::{open_store_path, store_table, Caller, TableQuery};
use impromptu_telemetry::{
    ensure_usage_events_tables, ingest_usage, migrate_legacy_usage_to_events, prune_usage_events,
    query_live_turn_dedup_keys, query_usage_events_filtered, scan_usage_events_filtered,
    CallOutcome, ContextTier, ModelTargetRef, ObservationProvenance, SourceKind, TokenUsage,
    UsageEvent, UsageEventQuery, UsageEventRecord, MAX_USAGE_QUERY_LIMIT,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

store_table! {
    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    struct LegacyUsageRow {
        table: "usage",
        pk: id,
        versioned: false,
        columns: {
            id: Text,
            ts_ms: Int,
            agent_id: Text,
            provider: Text,
            endpoint: Text,
            bucket_key: Text,
            model: Text,
            requests: Int,
            tokens_in: Int,
            tokens_cached: Int,
            tokens_cache_write: Int,
            tokens_out: Int,
            tokens_thought: Int,
            weighted_units: Option<Real>,
            billed_usd: Option<Real>,
            shadow_usd: Option<Real>,
            latency_ms: Option<Int>,
            http_status: Option<Int>,
            errors_429: Int,
            source: Text,
        },
        indexes: [
            idx_usage_ts(ts_ms, id),
            idx_usage_endpoint_ts(endpoint, ts_ms, id),
            idx_usage_bucket_ts(bucket_key, ts_ms, id),
            idx_usage_agent_ts(agent_id, ts_ms, id)
        ],
    }
}

fn mk_ev(
    id: &str,
    ts_ms: i64,
    agent_id: &str,
    target: (&str, &str, &str, &str),
    tokens: (u64, u64),
) -> UsageEvent {
    let (provider, endpoint, bucket_key, model) = target;
    let (tokens_in, tokens_out) = tokens;
    UsageEvent {
        event_id: id.into(),
        dedup_key: None,
        ts_ms,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu".into(),
            precedence: SourceKind::LiveTurn.default_precedence(),
            host: "local".into(),
            agent_id: agent_id.into(),
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: provider.into(),
            endpoint: endpoint.into(),
            bucket_key: bucket_key.into(),
            model: model.into(),
            context_tier: ContextTier::Unknown,
            ..Default::default()
        },
        tokens: Some(TokenUsage {
            input_uncached: Some(tokens_in),
            output_visible: Some(tokens_out),
            ..Default::default()
        }),
        cost: None,
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            requests_429_tracked: 1,
            ..Default::default()
        },
    }
}

#[test]
fn usage_events_slicing_pagination_and_pruning() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("usage.db");
    let store = open_store_path(&db).unwrap();
    let caller = Caller::new("usage-test");
    ensure_usage_events_tables(&store).unwrap();

    // Negative timestamps rejected.
    assert!(ingest_usage(
        &store,
        &caller,
        &[mk_ev("neg", -5, "w1", ("cloud_a", "cloud_a:prod", "b", "m"), (10, 5))]
    )
    .is_err());

    let now_ms = 1_800_000_000_000i64;
    let h_ms = 3_600_000i64;
    let mut e2 = mk_ev(
        "ev2",
        now_ms - 19 * h_ms,
        "worker1",
        ("cloud_a", "cloud_a:prod", "cloud_a:prod:3p-units-daily", "model-pro-high"),
        (1500, 300),
    );
    e2.tokens.as_mut().unwrap().cache_read = Some(500);
    e2.outcome.errors_429 = 1;
    e2.outcome.http_status = Some(429);
    e2.outcome.completed_turns = 0;

    let mut e3 = mk_ev(
        "ev3",
        now_ms - 2 * h_ms,
        "worker2",
        ("cloud_a", "cloud_a:canary", "cloud_a:canary:shared-dynamic", "claude-sonnet-4-6"),
        (500, 100),
    );
    e3.outcome.latency_ms = Some(140);

    let mut e4 = mk_ev(
        "ev4",
        now_ms - 60_000,
        "worker2",
        ("cloud_a", "cloud_a:canary", "cloud_a:canary:shared-dynamic", "claude-sonnet-4-6"),
        (800, 150),
    );
    e4.outcome.latency_ms = Some(90);

    let events = vec![
        mk_ev(
            "ev1",
            now_ms - 25 * h_ms,
            "worker1",
            ("cloud_a", "cloud_a:prod", "cloud_a:prod:3p-units-daily", "model-pro-high"),
            (1000, 200),
        ),
        e2,
        e3,
        e4,
    ];
    assert_eq!(ingest_usage(&store, &caller, &events).unwrap().inserted, 4);

    // 20h slice on cloud_a:prod returns only the 19h-old record, excluding 25h-old & canary.
    let prod_20h = query_usage_events_filtered(
        &store,
        &UsageEventQuery {
            since_ms: now_ms - 20 * h_ms,
            endpoint: Some("cloud_a:prod".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(prod_20h.len(), 1);
    assert_eq!(prod_20h[0].tokens.as_ref().unwrap().input_uncached, Some(1500));
    assert_eq!(prod_20h[0].outcome.errors_429, 1);

    // 4h slice on bucket cloud_a:canary:shared-dynamic returns both recent canary records.
    let auto_4h = query_usage_events_filtered(
        &store,
        &UsageEventQuery {
            since_ms: now_ms - 4 * h_ms,
            bucket_key: Some("cloud_a:canary:shared-dynamic".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(auto_4h.len(), 2);

    // Agent filter + until_ms slice.
    let w2_early = query_usage_events_filtered(
        &store,
        &UsageEventQuery {
            since_ms: now_ms - 10 * h_ms,
            until_ms: Some(now_ms - h_ms),
            agent_id: Some("worker2".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(w2_early.len(), 1);
    assert_eq!(w2_early[0].tokens.as_ref().unwrap().input_uncached, Some(500));

    // Verify SQLite uses composite indexes (never full table scan) on sibling `telemetry.db`
    // and that primary `store.db` does NOT hold `usage_events`.
    let primary_conn = Connection::open(&db).unwrap();
    let primary_tables: i64 = primary_conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('usage', 'usage_events')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(primary_tables, 0, "primary store.db must not create usage tables");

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
        "EXPLAIN QUERY PLAN SELECT event_id, ts_ms FROM usage_events WHERE ts_ms >= ?1 ORDER BY ts_ms ASC, event_id ASC LIMIT 5000",
        &["0"],
    );
    assert!(p1.contains("idx_usage_events_ts"), "expected idx_usage_events_ts, got: {p1}");
    for (sql, idx) in [
        ("EXPLAIN QUERY PLAN SELECT event_id, ts_ms FROM usage_events WHERE provider = ?2 AND ts_ms >= ?1 ORDER BY ts_ms ASC, event_id ASC LIMIT 5000", "idx_usage_events_provider_ts"),
        ("EXPLAIN QUERY PLAN SELECT event_id, ts_ms FROM usage_events WHERE bucket_key = ?2 AND ts_ms >= ?1 ORDER BY ts_ms ASC, event_id ASC LIMIT 5000", "idx_usage_events_bucket_ts"),
        ("EXPLAIN QUERY PLAN SELECT event_id, ts_ms FROM usage_events WHERE agent_id = ?2 AND ts_ms >= ?1 ORDER BY ts_ms ASC, event_id ASC LIMIT 5000", "idx_usage_events_agent_ts"),
        ("EXPLAIN QUERY PLAN SELECT event_id, ts_ms FROM usage_events WHERE endpoint = ?2 AND ts_ms >= ?1 ORDER BY ts_ms DESC, event_id DESC LIMIT 5000", "idx_usage_events_endpoint_ts"),
    ] {
        let joined = explain(sql, &["0", "x"]);
        assert!(joined.contains(idx), "expected `{idx}` for `{sql}`, got: {joined}");
    }

    // Prune older than 20h removes the 25h-old record cleanly.
    let pruned = prune_usage_events(&store, &caller, now_ms - 20 * h_ms).unwrap();
    assert_eq!(pruned, 1);
    let remaining = query_usage_events_filtered(&store, &UsageEventQuery::default()).unwrap();
    assert_eq!(remaining.len(), 3);
}

#[test]
fn usage_events_query_paginates_past_sqlite_page_cap_without_duplicates() {
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("page-test");
    let base_ts = 1_800_000_000_000i64;
    let bulk: Vec<UsageEvent> = (0..5_400)
        .map(|i| {
            mk_ev(
                &format!("bulk:{i:05}"),
                base_ts + (i / 10) * 1000,
                &format!("w{}", i % 3),
                ("cloud_a", "cloud_a:prod", "cloud_a:prod:b", "m"),
                (10, 0),
            )
        })
        .collect();
    assert_eq!(ingest_usage(&store, &caller, &bulk).unwrap().inserted, 5_400);

    let all = query_usage_events_filtered(
        &store,
        &UsageEventQuery {
            since_ms: base_ts,
            endpoint: Some("cloud_a:prod".into()),
            limit: None,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(all.len(), 5_400);
}

#[test]
fn usage_events_endpoint_window_slice_latency_stays_fast_across_10k_rows() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("usage_bench.db");
    let store = open_store_path(&db).unwrap();
    let caller = Caller::new("bench-test");
    ensure_usage_events_tables(&store).unwrap();

    let now_ms = 1_800_000_000_000i64;
    let h_ms = 3_600_000i64;
    let rows: Vec<UsageEvent> = (0..10_000)
        .map(|i| {
            let age_h = (i % 72) as i64;
            let ep = if i % 20 == 0 { "cloud_a:prod" } else { "cloud_a:canary" };
            mk_ev(
                &format!("bench:{i:05}"),
                now_ms - age_h * h_ms,
                &format!("w{}", i % 8),
                ("cloud_a", ep, &format!("{ep}:b"), "m"),
                (100, 0),
            )
        })
        .collect();
    assert_eq!(ingest_usage(&store, &caller, &rows).unwrap().inserted, 10_000);

    // Take the best of 3 runs so a single scheduler/I/O stall from concurrent
    // sibling SQLite tests on shared CI runners does not trip the 500ms budget.
    let query = UsageEventQuery {
        since_ms: now_ms - 20 * h_ms,
        endpoint: Some("cloud_a:prod".into()),
        limit: None,
        ..Default::default()
    };
    let mut samples_ms = Vec::with_capacity(3);
    for _ in 0..3 {
        let t0 = std::time::Instant::now();
        let sliced = query_usage_events_filtered(&store, &query).unwrap();
        samples_ms.push(t0.elapsed().as_millis());
        assert!(!sliced.is_empty() && sliced.len() < 200);
    }
    let best_ms = *samples_ms.iter().min().unwrap();
    assert!(
        best_ms < 500,
        "20h endpoint slice across 10k rows took best {best_ms}ms (samples {samples_ms:?}ms, > 500ms budget)",
    );
}

#[test]
fn usage_events_query_paginates_past_5000_rows_sharing_identical_ts_ms() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("same_ts.db");
    let sqlite_store = open_store_path(&db).unwrap();
    for store in [impromptu_store::in_memory_store(), sqlite_store] {
        let caller = Caller::new("same-ts-test");
        let same_ts = 1_800_000_000_000i64;
        let mut bulk: Vec<UsageEvent> = (0..5_150)
            .map(|i| {
                mk_ev(
                    &format!("same:{i:05}"),
                    same_ts,
                    "w1",
                    ("cloud_a", "cloud_a:prod", "cloud_a:prod:b", "m"),
                    (10, 0),
                )
            })
            .collect();
        bulk.push(mk_ev(
            "after:00001",
            same_ts + 1,
            "w1",
            ("cloud_a", "cloud_a:prod", "cloud_a:prod:b", "m"),
            (20, 0),
        ));
        assert_eq!(ingest_usage(&store, &caller, &bulk).unwrap().inserted, 5_151);

        let all = query_usage_events_filtered(
            &store,
            &UsageEventQuery {
                since_ms: same_ts,
                endpoint: Some("cloud_a:prod".into()),
                limit: None,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(all.len(), 5_151);
        assert_eq!(all.last().unwrap().event_id, "after:00001");
    }
}

#[test]
fn migrate_legacy_usage_to_events_moves_primary_rows_and_drops_legacy_table() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let store = open_store_path(&db).unwrap();
    let caller = Caller::new("migrate-usage-test");

    // 1. Clean store with no legacy `usage` table -> zero DDL, zero sibling creation.
    assert_eq!(migrate_legacy_usage_to_events(&store, &caller).unwrap(), 0);
    assert!(!dir.path().join("telemetry.db").exists());

    // 2. Seed >500 legacy rows sharing identical `ts_ms` directly in primary `store.db`.
    store.ensure_record_table::<LegacyUsageRow>().unwrap();
    let same_ts = 1_800_000_000_000i64;
    for i in 0..550usize {
        store
            .table_put(
                &caller,
                &LegacyUsageRow {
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
                },
                None,
                true,
            )
            .unwrap();
    }

    let moved = migrate_legacy_usage_to_events(&store, &caller).unwrap();
    assert_eq!(moved, 550);
    assert!(dir.path().join("telemetry.db").exists());
    assert!(store.try_table_query::<LegacyUsageRow>(TableQuery::new()).unwrap().is_empty());

    let migrated = query_usage_events_filtered(
        &store,
        &UsageEventQuery { since_ms: same_ts, limit: None, ..Default::default() },
    )
    .unwrap();
    assert_eq!(migrated.len(), 550);

    // 3. Subsequent usage writes land in `telemetry.db` without bumping primary `store.db` seq.
    let seq_before = store.head_seq().unwrap();
    ingest_usage(
        &store,
        &caller,
        &[mk_ev(
            "post-mig:0",
            same_ts + 1_000,
            "w1",
            ("cloud_a", "cloud_a:prod", "cloud_a:prod:b", "m"),
            (120, 0),
        )],
    )
    .unwrap();
    assert_eq!(store.head_seq().unwrap(), seq_before);
    assert_eq!(
        query_usage_events_filtered(
            &store,
            &UsageEventQuery { since_ms: same_ts, limit: None, ..Default::default() },
        )
        .unwrap()
        .len(),
        551
    );
    // Idempotent second migration call.
    assert_eq!(migrate_legacy_usage_to_events(&store, &caller).unwrap(), 0);
}

#[test]
fn concurrent_telemetry_writes_do_not_block_core_store_writes() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let store = open_store_path(&db).unwrap();
    ensure_usage_events_tables(&store).unwrap();

    let now_ms = 1_800_000_000_000i64;
    let store_a = store.clone();
    let store_b = store.clone();

    let t_tel = std::thread::spawn(move || {
        let caller = Caller::new("telemetry-writer");
        for batch in 0..10 {
            let rows: Vec<UsageEvent> = (0..50)
                .map(|i| {
                    mk_ev(
                        &format!("conc:{batch}:{i:03}"),
                        now_ms + (batch as i64) * 1_000 + i,
                        "w1",
                        ("cloud_a", "cloud_a:prod", "cloud_a:prod:b", "m"),
                        (10, 0),
                    )
                })
                .collect();
            ingest_usage(&store_a, &caller, &rows).unwrap();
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
    assert!(store.try_table_query::<UsageEventRecord>(TableQuery::new()).unwrap().is_empty());
    assert_eq!(
        query_usage_events_filtered(
            &store,
            &UsageEventQuery { since_ms: now_ms, limit: None, ..Default::default() },
        )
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
        s1.ensure_record_table::<LegacyUsageRow>().unwrap();
        s1.table_put(
            &caller,
            &LegacyUsageRow {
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
    assert_eq!(migrate_legacy_usage_to_events(&s2, &caller).unwrap(), 1);
    assert!(s2.try_table_query::<LegacyUsageRow>(TableQuery::new()).unwrap().is_empty());
    assert_eq!(query_usage_events_filtered(&s2, &UsageEventQuery::default()).unwrap().len(), 1);
    assert_eq!(migrate_legacy_usage_to_events(&s2, &caller).unwrap(), 0);
}

#[test]
fn ingest_strips_dedup_key_on_ineligible_429_and_zero_token_events() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store_path(dir.path().join("store.db")).unwrap();
    let caller = Caller::new("dedup-gate-test");
    ensure_usage_events_tables(&store).unwrap();

    let mut ev_429_a =
        mk_ev("e429a", 1_700_000_001_000, "w1", ("p", "ep", "bk", "m1"), (0, 0));
    ev_429_a.dedup_key = Some("turn:t1:1:1".into());
    ev_429_a.outcome.completed_turns = 0;
    ev_429_a.outcome.errors_429 = 1;
    assert!(!ev_429_a.dedup_eligible());

    let mut ev_429_b = ev_429_a.clone();
    ev_429_b.event_id = "e429b".into();
    ev_429_b.ts_ms += 1;

    let mut ev_zero =
        mk_ev("ezero", 1_700_000_002_000, "w1", ("p", "ep", "bk", "m1"), (0, 0));
    ev_zero.dedup_key = Some("turn:t1:1:2".into());
    assert!(!ev_zero.dedup_eligible());

    let mut ev_ok =
        mk_ev("eok", 1_700_000_003_000, "w1", ("p", "ep", "bk", "m1"), (10, 5));
    ev_ok.dedup_key = Some("turn:t1:1:1".into());
    assert!(ev_ok.dedup_eligible());

    let stats = ingest_usage(&store, &caller, &[ev_429_a, ev_429_b, ev_zero, ev_ok]).unwrap();
    assert_eq!(stats.inserted, 4);
    assert_eq!(stats.deduped, 0);

    let rows = query_usage_events_filtered(&store, &UsageEventQuery::default()).unwrap();
    assert_eq!(rows.len(), 4);
    for r in &rows {
        if r.event_id == "eok" {
            assert_eq!(r.dedup_key.as_deref(), Some("turn:t1:1:1"));
        } else {
            assert_eq!(
                r.dedup_key, None,
                "ineligible row {} must not persist dedup_key",
                r.event_id
            );
        }
    }
}

#[test]
fn scan_telemetry_incremental_skips_errored_step_done_and_gates_dedup_key() {
    use impromptu_telemetry::ingest::{
        collect_usage_samples_incremental_with_managed, TraceRecord, UsageBackfillCursor,
    };
    use std::collections::{HashMap, HashSet};

    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("store.db");
    let p = dir.path().join("telemetry.jsonl");
    let lines = concat!(
        r#"{"kind":"step.done","ts_ms":1700000001000,"agent":"worker1","model":"m1","trace_id":"tr-1","turn":1,"step":1,"tokens_in":100,"tokens_out":10,"error":"rate_limited"}"#,
        "\n",
        r#"{"kind":"model.error","ts_ms":1700000001100,"agent":"worker1","model":"m1","trace_id":"tr-1","turn":1,"step":1,"error":"429 RESOURCE_EXHAUSTED","dedup_key":"turn:tr-1:1:1"}"#,
        "\n",
        r#"{"kind":"step.done","ts_ms":1700000002000,"agent":"worker1","model":"m1","trace_id":"tr-1","turn":1,"step":1,"tokens_in":100,"tokens_out":10}"#,
        "\n",
    );
    std::fs::write(&p, lines).unwrap();

    let mut agents = HashSet::new();
    agents.insert("worker1".to_string());
    let mut managed = HashSet::new();
    managed.insert("tr-managed".to_string());
    let models = HashMap::new();
    let empty_traces: Vec<(u64, TraceRecord<'_>)> = Vec::new();

    let (samples, _) = collect_usage_samples_incremental_with_managed(
        &store_path,
        &agents,
        &models,
        &empty_traces,
        &UsageBackfillCursor::default(),
        &managed,
    );
    assert_eq!(samples.len(), 2, "errored step.done must be skipped");
    assert_eq!(samples[0].sample.errors_429, 1);
    assert_eq!(samples[0].dedup_key, None, "429 sample must not carry dedup_key");
    assert_eq!(samples[1].sample.requests, 1);
    assert_eq!(samples[1].dedup_key.as_deref(), Some("turn:tr-1:1:1"));
}

#[test]
fn usage_events_query_limit_keeps_most_recent_rows_in_ascending_order() {
    let dir = tempfile::tempdir().unwrap();
    let sqlite_store = open_store_path(dir.path().join("recent_limit.db")).unwrap();
    for store in [impromptu_store::in_memory_store(), sqlite_store] {
        let caller = Caller::new("recent-limit-test");
        let base_ts = 1_800_000_000_000i64;
        let rows: Vec<UsageEvent> = (0..12)
            .map(|i| {
                mk_ev(
                    &format!("ev:{i:02}"),
                    base_ts + (i / 3) * 1_000,
                    "w1",
                    ("cloud_a", "cloud_a:prod", "cloud_a:prod:b", "m"),
                    (10 + i as u64, 1),
                )
            })
            .collect();
        assert_eq!(ingest_usage(&store, &caller, &rows).unwrap().inserted, 12);

        let tail = query_usage_events_filtered(
            &store,
            &UsageEventQuery {
                since_ms: base_ts,
                limit: Some(5),
                ..Default::default()
            },
        )
        .unwrap();
        let ids: Vec<&str> = tail.iter().map(|e| e.event_id.as_str()).collect();
        assert_eq!(ids, vec!["ev:07", "ev:08", "ev:09", "ev:10", "ev:11"]);

        // Inverted window returns empty without error.
        let empty = query_usage_events_filtered(
            &store,
            &UsageEventQuery {
                since_ms: base_ts + 5_000,
                until_ms: Some(base_ts + 1_000),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(empty.is_empty());
    }
}

#[test]
fn usage_events_desc_keyset_handles_over_5000_ties_at_ts_zero_and_dedup_lookup() {
    let dir = tempfile::tempdir().unwrap();
    let sqlite_store = open_store_path(dir.path().join("ties_zero.db")).unwrap();

    // Empty / blank candidate list performs zero Store calls and never creates `telemetry.db`.
    assert!(query_live_turn_dedup_keys(&sqlite_store, ["", "   "]).unwrap().is_empty());
    assert!(!dir.path().join("telemetry.db").exists());

    for store in [impromptu_store::in_memory_store(), sqlite_store] {
        let caller = Caller::new("ties-zero-test");
        let total = 5_025usize;
        let rows: Vec<UsageEvent> = (0..total)
            .map(|i| {
                let mut ev = mk_ev(
                    &format!("z:{i:05}"),
                    0,
                    "w1",
                    ("cloud_a", "cloud_a:prod", "cloud_a:prod:b", "m"),
                    (10, 1),
                );
                if i < 450 {
                    ev.dedup_key = Some(format!("dk:{i:04}"));
                    if i % 2 == 1 {
                        ev.provenance.source_kind = SourceKind::HarnessTranscript;
                        ev.provenance.precedence =
                            SourceKind::HarnessTranscript.default_precedence();
                    }
                }
                ev
            })
            .collect();
        assert_eq!(ingest_usage(&store, &caller, &rows).unwrap().inserted, total);

        // Full read of > 5,000 ties at `ts_ms == 0` terminates without looping or duplicating.
        let all = query_usage_events_filtered(&store, &UsageEventQuery::default()).unwrap();
        assert_eq!(all.len(), total);
        for (i, ev) in all.iter().enumerate() {
            assert_eq!(ev.event_id, format!("z:{i:05}"));
        }

        // `limit` > 5,000 and `limit` < 5,000 both keep the exact newest suffix in ASC order.
        for k in [7usize, 5_010usize] {
            let got = query_usage_events_filtered(
                &store,
                &UsageEventQuery {
                    limit: Some(k),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(got.len(), k);
            assert_eq!(got.first().unwrap().event_id, format!("z:{:05}", total - k));
            assert_eq!(got.last().unwrap().event_id, format!("z:{:05}", total - 1));
        }

        // Indexed `query_live_turn_dedup_keys` spans > 400 candidates and ignores non-LiveTurn.
        let mut cands: Vec<String> = (0..500).map(|i| format!("dk:{i:04}")).collect();
        cands.push("  dk:0000 ".into());
        cands.push("".into());
        let matched = query_live_turn_dedup_keys(&store, &cands).unwrap();
        assert_eq!(matched.len(), 225);
        assert!(matched.contains("dk:0000"));
        assert!(matched.contains("dk:0448"));
        assert!(!matched.contains("dk:0001"));
        assert!(!matched.contains("dk:0450"));
    }
}

#[test]
fn usage_events_past_max_limit_keeps_newest_tail_and_scan_is_uncapped() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store_path(dir.path().join("past_max.db")).unwrap();
    let caller = Caller::new("past-max-test");
    ensure_usage_events_tables(&store).unwrap();

    let base_ts = 1_800_000_000_000i64;
    let bulk = MAX_USAGE_QUERY_LIMIT + 5;
    let conn = Connection::open(dir.path().join("telemetry.db")).unwrap();
    conn.execute_batch("PRAGMA synchronous=OFF;").unwrap();
    conn.execute(
        "WITH RECURSIVE cnt(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM cnt WHERE x < ?1)
         INSERT INTO usage_events (
           event_id, dedup_key, ts_ms, source_kind, source_id, precedence, host, agent_id,
           provider, endpoint, bucket_key, model, context_tier, http_attempts, completed_turns,
           errors_429, errors_other, requests_429_tracked, payload, version, updated_at
         )
         SELECT 'b:'||x, NULL, ?2 + x, 'legacy_backfill', 'harness', 0, 'local', 'w0',
           'p', 'ep', 'bk', 'old-m', 'unknown', 1, 1, 0, 0, 0,
           '{\"event_id\":\"b:'||x||'\",\"ts_ms\":'||(?2 + x)||'}', 1, ?2
         FROM cnt",
        rusqlite::params![bulk as i64, base_ts],
    )
    .unwrap();
    drop(conn);

    let mut newest = mk_ev(
        "live:newest",
        base_ts + (bulk as i64) + 1_000,
        "w-new",
        ("cloud_a", "cloud_a:prod", "cloud_a:prod:b", "new-m"),
        (500, 50),
    );
    newest.dedup_key = Some("dk:newest".into());
    assert_eq!(ingest_usage(&store, &caller, &[newest]).unwrap().inserted, 1);

    let total = bulk + 1;
    let found = query_live_turn_dedup_keys(&store, ["dk:newest", "dk:missing"]).unwrap();
    assert_eq!(found.len(), 1);
    assert!(found.contains("dk:newest"));

    // Multi-page DESC query on the real 250k+ SQLite DB keeps the newest 5,010 rows in ASC order.
    let sql_tail = query_usage_events_filtered(
        &store,
        &UsageEventQuery {
            limit: Some(5_010),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(sql_tail.len(), 5_010);
    assert_eq!(sql_tail.first().unwrap().event_id, format!("b:{}", bulk - 5_008));
    assert_eq!(sql_tail.last().unwrap().event_id, "live:newest");
    assert!(
        sql_tail
            .windows(2)
            .all(|w| (w[0].ts_ms, &w[0].event_id) < (w[1].ts_ms, &w[1].event_id))
    );

    // Exercise the exact `MAX_USAGE_QUERY_LIMIT` boundary, uncapped `scan_usage_events_filtered`,
    // and `query_usage_summary` `partial_data` warning in-process (avoiding 500k-row OOP JSON-RPC
    // round-trips in unoptimized debug/fastbuild runs).
    use impromptu_store::{
        CommitError, CommitOp, CommitResult, FilterOp, Handle, MemoryBackend, Precondition,
        RowData, SqlVal, Store, StoreBackend, StoreRead, StoreReadResult, StoreRecord,
        StoreSubscription, TableSchema, TableSpec,
    };
    use impromptu_telemetry::{query_usage_summary, ModelMetaLookup, UsageQuery};
    use std::collections::{BTreeMap, HashMap};
    use std::sync::Arc;

    struct RangeUsageBackend {
        inner: MemoryBackend,
        base_ts: i64,
        total: i64,
        template: BTreeMap<String, SqlVal>,
        newest_cols: BTreeMap<String, SqlVal>,
    }

    impl RangeUsageBackend {
        fn row_at(&self, idx: i64) -> RowData {
            if idx == self.total {
                return RowData {
                    columns: self.newest_cols.clone(),
                    version: Some(1),
                    updated_at: Some(self.base_ts + idx),
                };
            }
            let ts = self.base_ts + idx;
            let id = format!("b:{idx}");
            let mut columns = self.template.clone();
            columns.insert("event_id".into(), SqlVal::Text(id.clone()));
            columns.insert("ts_ms".into(), SqlVal::Int(ts));
            columns.insert(
                "payload".into(),
                SqlVal::Json(serde_json::json!({ "event_id": id, "ts_ms": ts })),
            );
            RowData {
                columns,
                version: Some(1),
                updated_at: Some(ts),
            }
        }

        fn query_events(&self, q: &TableQuery) -> Vec<RowData> {
            let mut lo = 1i64;
            let mut hi = self.total;
            let mut id_gt: Option<&str> = None;
            let mut id_lt: Option<&str> = None;
            for f in &q.filters {
                match (f.column.as_str(), &f.op) {
                    ("ts_ms", FilterOp::Gte(SqlVal::Int(v))) => lo = lo.max(v - self.base_ts),
                    ("ts_ms", FilterOp::Gt(SqlVal::Int(v))) => lo = lo.max(v - self.base_ts + 1),
                    ("ts_ms", FilterOp::Lte(SqlVal::Int(v))) => hi = hi.min(v - self.base_ts),
                    ("ts_ms", FilterOp::Lt(SqlVal::Int(v))) => hi = hi.min(v - self.base_ts - 1),
                    ("ts_ms", FilterOp::Eq(SqlVal::Int(v))) => {
                        let i = v - self.base_ts;
                        lo = lo.max(i);
                        hi = hi.min(i);
                    }
                    ("event_id", FilterOp::Gt(SqlVal::Text(s))) => id_gt = Some(s.as_str()),
                    ("event_id", FilterOp::Lt(SqlVal::Text(s))) => id_lt = Some(s.as_str()),
                    other => panic!("unexpected filter in RangeUsageBackend: {other:?}"),
                }
            }
            if lo > hi {
                return Vec::new();
            }
            let limit = q.limit.unwrap_or(5_000).min(5_000);
            let desc = q.order_by.first().is_some_and(|o| o.desc);
            let mut out = Vec::with_capacity(limit.min((hi - lo + 1) as usize));
            let mut push_idx = |idx: i64| -> bool {
                if out.len() >= limit {
                    return false;
                }
                let id = if idx == self.total {
                    "live:newest".to_string()
                } else {
                    format!("b:{idx}")
                };
                if id_gt.is_some_and(|b| id.as_str() <= b)
                    || id_lt.is_some_and(|b| id.as_str() >= b)
                {
                    return true;
                }
                out.push(self.row_at(idx));
                out.len() < limit
            };
            if desc {
                for idx in (lo..=hi).rev() {
                    if !push_idx(idx) {
                        break;
                    }
                }
            } else {
                for idx in lo..=hi {
                    if !push_idx(idx) {
                        break;
                    }
                }
            }
            out
        }
    }

    impl StoreBackend for RangeUsageBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(spec)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            match &req {
                StoreRead::TableQuery { table, query } if table == "usage_events" => {
                    Ok(StoreReadResult::TableRows(self.query_events(query)))
                }
                _ => self.inner.read(req),
            }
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
    }

    let template_ev = UsageEvent {
        event_id: "b:0".into(),
        ts_ms: base_ts,
        ..Default::default()
    };
    let mut newest_ev = mk_ev(
        "live:newest",
        base_ts + total as i64,
        "w-new",
        ("cloud_a", "cloud_a:prod", "cloud_a:prod:b", "new-m"),
        (500, 50),
    );
    newest_ev.provenance.task_id = Some("t-newest".into());
    let range_store = Store::from_backend(Arc::new(RangeUsageBackend {
        inner: MemoryBackend::new(),
        base_ts,
        total: total as i64,
        template: UsageEventRecord::from_event(&template_ev).unwrap().to_columns().unwrap(),
        newest_cols: UsageEventRecord::from_event(&newest_ev).unwrap().to_columns().unwrap(),
    }));

    // Bounded query drops the oldest 6 rows (b:1..=b:6) and keeps `live:newest` in ASC order.
    let capped = query_usage_events_filtered(&range_store, &UsageEventQuery::default()).unwrap();
    assert_eq!(capped.len(), MAX_USAGE_QUERY_LIMIT);
    assert_eq!(capped.first().unwrap().event_id, "b:7");
    assert_eq!(capped.last().unwrap().event_id, "live:newest");
    assert!(capped.windows(2).all(|w| (w[0].ts_ms, &w[0].event_id) < (w[1].ts_ms, &w[1].event_id)));

    // Uncapped scan yields every single row from `b:1` through `live:newest`.
    let mut count = 0usize;
    let mut first_id = None;
    let mut last_id = None;
    scan_usage_events_filtered(&range_store, &UsageEventQuery::default(), |ev| {
        if first_id.is_none() {
            first_id = Some(ev.event_id.clone());
        }
        last_id = Some(ev.event_id);
        count += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(count, total);
    assert_eq!(first_id.as_deref(), Some("b:1"));
    assert_eq!(last_id.as_deref(), Some("live:newest"));

    // Event-only `query_usage_summary` within 14d retention surfaces `partial_data` + warning
    // when capped at `MAX_USAGE_QUERY_LIMIT` while still retaining the newest matching event.
    let agent_models = HashMap::new();
    let model_lookup = ModelMetaLookup::default();
    let report = query_usage_summary(UsageQuery {
        store: &range_store,
        since_ms: base_ts,
        until_ms: None,
        now_ms: base_ts + total as i64 + 1_000,
        is_all: false,
        is_peak_hour: false,
        fixed_step_ms: None,
        endpoint_filter: None,
        bucket_filter: None,
        agent_filter: None,
        model_filter: None,
        slot_filter: None,
        query_filter: Some("task_id:t-newest"),
        group_by: None,
        group_focus: None,
        rank_by: None,
        fallback_earliest_ms: None,
        agent_models: &agent_models,
        model_lookup: &model_lookup,
    })
    .unwrap();
    assert!(report.partial_data);
    assert_eq!(report.summary["requests"], 1);
    assert!(
        report
            .summary_report
            .warnings
            .iter()
            .any(|w| w.contains(&format!("capped to newest {MAX_USAGE_QUERY_LIMIT}"))),
        "warnings={:?}",
        report.summary_report.warnings
    );
}

