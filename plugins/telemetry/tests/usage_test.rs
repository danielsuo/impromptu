//! Behavioral & index-plan tests for the canonical [`UsageEvent`] Store table (`usage_events`)
//! and offline legacy `usage` table migration.

use impromptu_store::{open_store_path, store_table, Caller, TableQuery};
use impromptu_telemetry::{
    ensure_usage_events_tables, ingest_usage, migrate_legacy_usage_to_events, prune_usage_events,
    query_usage_events_filtered, CallOutcome, ContextTier, ModelTargetRef, ObservationProvenance,
    SourceKind, TokenUsage, UsageEvent, UsageEventQuery, UsageEventRecord,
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

    let t0 = std::time::Instant::now();
    let sliced = query_usage_events_filtered(
        &store,
        &UsageEventQuery {
            since_ms: now_ms - 20 * h_ms,
            endpoint: Some("cloud_a:prod".into()),
            limit: None,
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
