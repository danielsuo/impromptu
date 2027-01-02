//! Deterministic unit and integration tests for the standing `cycle-time-health` and
//! `ui-latency-health` Flywheel health-check suites.

use axum::http::{header, HeaderMap, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use impromptu_flywheel::cycle_time_health::{
    RULE_COLD_REDISPATCH, RULE_CYCLE_TIME_INSUFFICIENT_DATA, RULE_CYCLE_TIME_P50, RULE_HUNG_TURNS,
    RULE_PEEL_RATE, RULE_PROMOTE_WAIT_P50, RULE_VERIFIER_P90, RULE_VERIFIER_SHARE,
};
use impromptu_flywheel::health::{execute_health_suite, HealthSeverity};
use impromptu_flywheel::ui_latency_health::{
    RULE_UI_COLD_TTFE, RULE_UI_FIRST_MSG, RULE_UI_INSUFFICIENT_DATA, RULE_UI_LONG_TASKS,
    RULE_UI_PAYLOAD, RULE_UI_PREPAINT_BLOCK, RULE_UI_PROBE_UNAVAILABLE, RULE_UI_SHELL_CACHE,
    RULE_UI_TRANSITION_P95, RULE_UI_WARM_TTFE,
};
use impromptu_flywheel::{
    commit_binding_cas, cycle_time_health_suite_config, evaluate_cycle_time_health,
    evaluate_cycle_time_sample, evaluate_cycle_time_sqlite_path, evaluate_ui_latency_probe,
    is_readonly_api_request, load_binding_node, parse_health_report_json, query_health_status,
    reconcile_health_run_report, run_health_suites, run_ui_latency_probe,
    ui_latency_health_suite_config, CycleTimeAuditOptions, CycleTimeSample, ExecutionPhase,
    FlywheelConfig, FlywheelSourceConfig, HealthConfig, HealthGateMode, HealthRunReq, HealthStatus,
    HealthSuiteConfig, HungTurnRecord, SuiteExecOutcome, TriageState, UiLatencyAuditOptions,
    UiLatencyProbeResult, UiLoadSample, UiViewTransitionSample, CYCLE_TIME_HEALTH_SUITE_ID,
    UI_LATENCY_HEALTH_SUITE_ID,
};
use impromptu_store::{
    resolve_store_sidecar_path, store_table, Caller, MemoryBackend, NodePutReq, NodeQuery, Store,
    StoreBackend,
};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::tempdir;

const BASE_NOW_MS: i64 = 1_800_000_000_000;
const MIN_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;

store_table! {
    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    struct TestUsageLatencyRow {
        table: "usage_events",
        pk: event_id,
        versioned: false,
        columns: {
            event_id: Text,
            ts_ms: Int,
            source_kind: Text,
            model: Text,
            latency_ms: Option<Int>,
        },
        indexes: [],
    }
}

store_table! {
    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    struct TestTraceRow {
        table: "agent_traces",
        pk: seq,
        versioned: false,
        columns: {
            seq: Int,
            kind: Text,
            payload: Text,
            created_at: Int,
        },
        indexes: [],
    }
}

fn mem_store_with_clock(now_ms: i64) -> (Store, Caller, Arc<AtomicI64>) {
    let clock_val = Arc::new(AtomicI64::new(now_ms));
    let c = Arc::clone(&clock_val);
    let backend: Arc<dyn StoreBackend> =
        Arc::new(MemoryBackend::new().with_clock(Arc::new(move || c.load(Ordering::SeqCst))));
    let store = Store::from_backend_unhooked(backend);
    let caller = Caller::human("alice").expect("human caller");
    (store, caller, clock_val)
}

fn cfg_with_suite(suite: HealthSuiteConfig, with_self_source: bool) -> FlywheelConfig {
    let sources = if with_self_source {
        vec![FlywheelSourceConfig {
            id: "self".to_string(),
            kind: Some("self".to_string()),
            ..Default::default()
        }]
    } else {
        Vec::new()
    };
    FlywheelConfig {
        enabled: true,
        sources,
        health: HealthConfig {
            enabled: true,
            suites: vec![suite],
            ..Default::default()
        },
        ..Default::default()
    }
}

fn put_task(store: &Store, caller: &Caller, id: &str, status: &str, extra_tags: &[&str], body: Value) {
    let mut tags = vec!["task".to_string(), format!("status:{status}")];
    tags.extend(extra_tags.iter().map(|t| (*t).to_string()));
    store
        .node_put(
            caller,
            NodePutReq {
                id: Some(id.to_string()),
                tags,
                body,
                expected_version: None,
            },
        )
        .expect("put task");
}

fn count_suite_bindings(store: &Store, suite_id: &str) -> usize {
    let src = format!("health:{suite_id}");
    store
        .node_query(NodeQuery {
            owner: None,
            tags: vec!["flywheel_binding".to_string()],
            limit: None,
            ..Default::default()
        })
        .expect("query bindings")
        .into_iter()
        .filter(|n| !n.deleted && n.body.get("source_name").and_then(Value::as_str) == Some(&src))
        .count()
}

fn metric_val(report: &impromptu_flywheel::HealthReport, id: &str) -> Option<f64> {
    report.metrics.iter().find(|m| m.id == id).map(|m| m.value)
}

fn healthy_cycle_sample() -> CycleTimeSample {
    CycleTimeSample {
        cycle_times_min: vec![30.0, 40.0, 45.0, 50.0, 80.0],
        peeled_count: 1,
        peeled_distinct_tasks: 1,
        submitted_changes: 10,
        batch_verify_secs: vec![60.0, 90.0, 120.0],
        initial_dispatches: 10,
        fresh_redispatches: 1,
        resumed_redispatches: 9,
        telemetry_has_timed_turns: true,
        traces_available: true,
        trace_span_hours: Some(2.0),
        shell_calls: 12,
        shell_wall_ms: 1_000_000,
        verifier_calls: 4,
        verifier_wall_ms: 250_000,
        doctor_secs: vec![40.0, 55.0],
        pre_push_audit_secs: vec![60.0, 70.0],
        ..Default::default()
    }
}

#[test]
fn cycle_time_healthy_warn_and_wedged_train() {
    let opts = CycleTimeAuditOptions::default();
    let report = evaluate_cycle_time_sample(&healthy_cycle_sample(), None, &opts);
    assert_eq!(report.status, HealthStatus::Pass);
    assert!(report.violations.is_empty(), "violations={:?}", report.violations);
    assert_eq!(metric_val(&report, "cycle_time_p50_min"), Some(45.0));
    assert_eq!(metric_val(&report, "merge_train_peel_rate_pct"), Some(10.0));
    assert_eq!(metric_val(&report, "cold_redispatch_ratio_pct"), Some(10.0));
    assert_eq!(metric_val(&report, "hung_turns_count"), Some(0.0));
    assert_eq!(metric_val(&report, "verifier_shell_wall_share_pct"), Some(25.0));
    assert!(report.metrics.iter().all(|m| m.baseline.is_none()));
    // Round-trips strictly through canonical HealthReport validator.
    let raw = serde_json::to_string(&report).expect("encode");
    parse_health_report_json(&raw, Some(CYCLE_TIME_HEALTH_SUITE_ID)).expect("valid report");

    // Warn band: p50 = 80m (> 75m warn, <= 90m fail).
    let mut warn_sample = healthy_cycle_sample();
    warn_sample.cycle_times_min = vec![60.0, 70.0, 80.0, 90.0, 100.0];
    let warn = evaluate_cycle_time_sample(&warn_sample, None, &opts);
    assert_eq!(warn.status, HealthStatus::Warn);
    assert_eq!(warn.violations.len(), 1);
    assert_eq!(warn.violations[0].gate_id, RULE_CYCLE_TIME_P50);
    assert_eq!(warn.violations[0].severity, HealthSeverity::Warning);

    // Wedged train: 0 submitted, 5 peeled -> 100% (no div-by-zero or silent skip).
    let mut wedged = healthy_cycle_sample();
    wedged.submitted_changes = 0;
    wedged.peeled_count = 5;
    wedged.peeled_distinct_tasks = 4;
    let wrep = evaluate_cycle_time_sample(&wedged, None, &opts);
    assert_eq!(metric_val(&wrep, "merge_train_peel_rate_pct"), Some(100.0));
    assert!(wrep
        .violations
        .iter()
        .any(|v| v.gate_id == RULE_PEEL_RATE && v.severity == HealthSeverity::Warning));

    // All breach gates trigger Warning on first run (1/2 hysteresis).
    let mut all_bad = healthy_cycle_sample();
    all_bad.cycle_times_min = vec![120.0, 150.0, 200.0, 240.0, 300.0];
    all_bad.peeled_count = 4;
    all_bad.submitted_changes = 10;
    all_bad.fresh_redispatches = 8;
    all_bad.resumed_redispatches = 2;
    all_bad.hung_turns = vec![HungTurnRecord {
        model: "model-a".to_string(),
        source_kind: "live_turn".to_string(),
        latency_ms: 450_000,
    }];
    all_bad.verifier_wall_ms = 750_000;
    all_bad.doctor_secs = vec![260.0, 280.0];
    all_bad.pre_push_audit_secs = vec![300.0];
    let bad = evaluate_cycle_time_sample(&all_bad, None, &opts);
    assert_eq!(bad.status, HealthStatus::Warn);
    for gate in [
        RULE_CYCLE_TIME_P50,
        RULE_PEEL_RATE,
        RULE_COLD_REDISPATCH,
        RULE_HUNG_TURNS,
        RULE_VERIFIER_SHARE,
        RULE_VERIFIER_P90,
    ] {
        let v = bad.violations.iter().find(|v| v.gate_id == gate).expect(gate);
        assert_eq!(v.severity, HealthSeverity::Warning, "gate={gate}");
        assert!(v.summary.contains("1/2"), "summary={}", v.summary);
    }
}

#[tokio::test]
async fn cycle_time_low_sample_idle_board_never_files_tasks() {
    let (store, caller, _clock) = mem_store_with_clock(BASE_NOW_MS);
    // Only 4 completed tasks (< default min 5), even though each took 500 minutes.
    for i in 0..4 {
        put_task(
            &store,
            &caller,
            &format!("task-{i}"),
            "done",
            &[],
            json!({
                "title": format!("Slow {i}"),
                "status": "done",
                "created_ms": BASE_NOW_MS - 500 * MIN_MS,
                "promoted_at_ms": BASE_NOW_MS - MIN_MS,
            }),
        );
    }
    let cfg = cfg_with_suite(cycle_time_health_suite_config(HealthGateMode::Triage), true);
    for step in 0..3 {
        let out = run_health_suites(
            &store,
            &caller,
            &cfg,
            &HealthRunReq::default(),
            BASE_NOW_MS + step * MIN_MS,
        )
        .await
        .expect("run");
        assert_eq!(out.results[0].status, "pass");
        assert_eq!(out.triage_emitted, 0);
    }
    assert_eq!(count_suite_bindings(&store, CYCLE_TIME_HEALTH_SUITE_ID), 0);
    let st = query_health_status(&store, &cfg, BASE_NOW_MS + 3 * MIN_MS).expect("status");
    let s = &st.suites[0];
    assert_eq!(s.last_status, "pass");
    assert_eq!(s.violation_counts.error, 0);
    assert_eq!(s.violation_counts.warning, 0);
    assert!(s
        .open_violations
        .iter()
        .any(|v| v.gate_id == RULE_CYCLE_TIME_INSUFFICIENT_DATA
            && v.severity == HealthSeverity::Info
            && v.summary.contains("insufficient_data")));
}

#[tokio::test]
async fn cycle_time_hysteresis_dedup_and_status_trend() {
    let (store, caller, _clock) = mem_store_with_clock(BASE_NOW_MS);
    for i in 0..5 {
        put_task(
            &store,
            &caller,
            &format!("task-slow-{i}"),
            "done",
            &[],
            json!({
                "title": format!("Slow {i}"),
                "status": "done",
                "created_ms": BASE_NOW_MS - 180 * MIN_MS,
                "done_at_ms": BASE_NOW_MS - 10 * MIN_MS,
            }),
        );
    }
    let cfg = cfg_with_suite(cycle_time_health_suite_config(HealthGateMode::Triage), true);

    // Run 1: single breach -> held at warn, 0 triage bindings.
    let r1 = run_health_suites(&store, &caller, &cfg, &HealthRunReq::default(), BASE_NOW_MS)
        .await
        .expect("r1");
    assert_eq!(r1.results[0].status, "warn");
    assert_eq!(r1.triage_emitted, 0);
    assert_eq!(count_suite_bindings(&store, CYCLE_TIME_HEALTH_SUITE_ID), 0);

    // Run 2: 2nd consecutive breach -> fail, exactly 1 triage binding emitted.
    let r2 = run_health_suites(
        &store,
        &caller,
        &cfg,
        &HealthRunReq::default(),
        BASE_NOW_MS + MIN_MS,
    )
    .await
    .expect("r2");
    assert_eq!(r2.results[0].status, "fail");
    assert_eq!(r2.triage_emitted, 1);
    assert_eq!(count_suite_bindings(&store, CYCLE_TIME_HEALTH_SUITE_ID), 1);

    // Run 3: 3rd consecutive breach -> still fail, deduplicated (0 new bindings).
    let r3 = run_health_suites(
        &store,
        &caller,
        &cfg,
        &HealthRunReq::default(),
        BASE_NOW_MS + 2 * MIN_MS,
    )
    .await
    .expect("r3");
    assert_eq!(r3.results[0].status, "fail");
    assert_eq!(r3.triage_emitted, 0);
    assert_eq!(count_suite_bindings(&store, CYCLE_TIME_HEALTH_SUITE_ID), 1);

    let st = query_health_status(&store, &cfg, BASE_NOW_MS + 2 * MIN_MS).expect("status");
    let s = &st.suites[0];
    assert_eq!(s.suite_id, CYCLE_TIME_HEALTH_SUITE_ID);
    assert_eq!(s.last_status, "fail");
    assert_eq!(s.history.len(), 3);
    assert_eq!(s.history[0].metric_values.get("cycle_time_p50_min"), Some(&170.0));
    let p50 = s.metrics.iter().find(|m| m.id == "cycle_time_p50_min").expect("p50");
    assert_eq!(p50.target, Some(60.0));
    assert!(
        p50.description.as_deref().unwrap_or("").contains("trend: flat"),
        "desc={:?}",
        p50.description
    );
}

#[tokio::test]
async fn cycle_time_open_task_fingerprint_suppresses_duplicate_until_closed() {
    let (store, caller, _clock) = mem_store_with_clock(BASE_NOW_MS);
    for i in 0..5 {
        put_task(
            &store,
            &caller,
            &format!("task-s-{i}"),
            "done",
            &[],
            json!({
                "status": "done",
                "created_ms": BASE_NOW_MS - 150 * MIN_MS,
                "done_at_ms": BASE_NOW_MS - 5 * MIN_MS,
            }),
        );
    }
    put_task(
        &store,
        &caller,
        "task-existing-fix",
        "in_progress",
        &["health_fp:cycle-time:p50"],
        json!({ "status": "in_progress", "title": "Fix cycle time" }),
    );
    let cfg = cfg_with_suite(cycle_time_health_suite_config(HealthGateMode::Triage), true);

    let r1 = run_health_suites(&store, &caller, &cfg, &HealthRunReq::default(), BASE_NOW_MS)
        .await
        .expect("r1");
    assert_eq!(r1.triage_emitted, 0);

    let r2 = run_health_suites(
        &store,
        &caller,
        &cfg,
        &HealthRunReq::default(),
        BASE_NOW_MS + MIN_MS,
    )
    .await
    .expect("r2");
    assert_eq!(r2.results[0].status, "fail");
    assert_eq!(r2.triage_emitted, 0, "open task must suppress duplicate binding");
    assert_eq!(count_suite_bindings(&store, CYCLE_TIME_HEALTH_SUITE_ID), 0);

    // Closing the tracking task (exempt so it doesn't shift cycle-time samples) allows filing.
    put_task(
        &store,
        &caller,
        "task-existing-fix",
        "done",
        &["health_fp:cycle-time:p50"],
        json!({ "status": "done", "resolution": "already_shipped" }),
    );
    let r3 = run_health_suites(
        &store,
        &caller,
        &cfg,
        &HealthRunReq::default(),
        BASE_NOW_MS + 2 * MIN_MS,
    )
    .await
    .expect("r3");
    assert_eq!(r3.results[0].status, "fail");
    assert_eq!(r3.triage_emitted, 1);
}

#[test]
fn cycle_time_sqlite_and_store_api_parity_and_missing_siblings() {
    let dir = tempdir().expect("tempdir");
    let store_db = dir.path().join("store.db");
    let tel_db = dir.path().join("telemetry.db");
    let traces_db = dir.path().join("traces.db");

    {
        use impromptu_store::{RpcStoreOpener, StoreOpener, StoreTarget};
        drop(
            RpcStoreOpener::default()
                .open(&StoreTarget::Sqlite(store_db.clone()))
                .expect("init store.db schema"),
        );
    }
    let conn = Connection::open(&store_db).expect("open store.db");

    // Verify missing telemetry.db / traces.db are NOT created and fail open cleanly.
    let opts = CycleTimeAuditOptions {
        now_ms: Some(BASE_NOW_MS),
        min_shell_samples: 4,
        min_verifier_samples: 2,
        extra_verifier_patterns: vec!["custom-ci test".to_string()],
        ..Default::default()
    };
    let empty_rep = evaluate_cycle_time_sqlite_path(&store_db, &impromptu_store::tools::DefaultPluginStoreHost, &opts).expect("empty sqlite");
    assert_eq!(empty_rep.status, HealthStatus::Pass);
    assert!(!tel_db.exists());
    assert!(!traces_db.exists());

    let (mem, caller, clock) = mem_store_with_clock(BASE_NOW_MS - HOUR_MS);
    let insert_task = |id: &str, status: &str, body: Value, updated_at: i64| {
        let tags = json!(["task", format!("status:{status}")]);
        conn.execute(
            "INSERT INTO nodes (id, tags, owner, body, version, updated_at, deleted) VALUES (?1, ?2, 'alice', ?3, 1, ?4, 0)",
            params![id, tags.to_string(), body.to_string(), updated_at],
        )
        .expect("ins node");
        conn.execute(
            "INSERT INTO node_tag_index (tag, node_id) VALUES ('task', ?1)",
            params![id],
        )
        .expect("ins idx");
        clock.store(updated_at, Ordering::SeqCst);
        put_task(&mem, &caller, id, status, &[], body);
    };

    // 5 valid done tasks (30, 40, 50, 60, 100 min), 1 exempt, 1 old consolidated task.
    for (i, dur) in [30i64, 40, 50, 60, 100].into_iter().enumerate() {
        let done = BASE_NOW_MS - 30 * MIN_MS;
        insert_task(
            &format!("task-{i}"),
            "done",
            json!({ "status": "done", "created_ms": done - dur * MIN_MS, "promoted_at_ms": done }),
            done,
        );
    }
    insert_task(
        "task-exempt",
        "done",
        json!({ "status": "done", "resolution": "already_shipped", "created_ms": BASE_NOW_MS - 900 * MIN_MS, "done_at_ms": BASE_NOW_MS - MIN_MS }),
        BASE_NOW_MS - MIN_MS,
    );
    insert_task(
        "task-old",
        "done",
        json!({ "status": "done", "created_ms": BASE_NOW_MS - 50 * HOUR_MS, "promoted_at_ms": BASE_NOW_MS - 30 * HOUR_MS }),
        BASE_NOW_MS - MIN_MS,
    );

    let emit = |kind: &str, target: &str, payload: Value, ts: i64| {
        conn.execute(
            "INSERT INTO events (kind, actor, target, payload, created_at) VALUES (?1, 'alice', ?2, ?3, ?4)",
            params![kind, target, payload.to_string(), ts],
        )
        .expect("ins ev");
        clock.store(ts, Ordering::SeqCst);
        mem.emit_event(&caller, kind, target, Some(payload))
            .expect("emit ev");
    };
    let ev_ts = BASE_NOW_MS - 2 * HOUR_MS;
    emit("flywheel.batch.submitted", "batch:1", json!({ "submitted_cls": [1, 2, 3], "verify_ms": 60_000 }), ev_ts);
    emit("flywheel.batch.submitted", "batch:2", json!({ "submitted_cls": [4, 5], "verify_ms": 120_000 }), ev_ts + 1);
    emit("flywheel.batch.peeled", "batch:2", json!({ "task_id": "task-4" }), ev_ts + 2);
    emit("flywheel.batch.peeled", "batch:3", json!({ "task_id": "task-4" }), ev_ts + 3);
    // Dispatches: 1 initial, 3 fresh re-dispatches, 2 resumed re-dispatches (60% cold).
    emit("task.dispatched", "node:task-0", json!({ "task_id": "task-0", "round": 1, "attempt": 1, "resumed": false }), ev_ts + 4);
    for i in 0..3 {
        emit("task.dispatched", &format!("node:task-{i}"), json!({ "task_id": format!("task-{i}"), "round": 2, "attempt": 2, "resumed": false }), ev_ts + 10 + i);
    }
    for i in 3..5 {
        emit("task.dispatched", &format!("node:task-{i}"), json!({ "task_id": format!("task-{i}"), "round": 2, "attempt": 1, "resumed": true }), ev_ts + 20 + i);
    }
    drop(conn);

    // Telemetry: 1 fast turn + 1 hung turn (350s).
    {
        use impromptu_store::{RpcStoreOpener, StoreOpener, StoreTarget};
        drop(
            RpcStoreOpener::default()
                .open(&StoreTarget::Sqlite(tel_db.clone()))
                .expect("init telemetry.db schema"),
        );
    }
    let tconn = Connection::open(&tel_db).expect("open tel");
    tconn
        .execute_batch("CREATE TABLE usage_events (event_id TEXT PRIMARY KEY, ts_ms INTEGER NOT NULL, source_kind TEXT NOT NULL, model TEXT NOT NULL, latency_ms INTEGER);")
        .expect("tel schema");
    let mem_tel = mem.open_sibling("telemetry.db").expect("sib").expect("some");
    mem_tel.ensure_record_table::<TestUsageLatencyRow>().expect("ensure tel");
    for (id, lat) in [("u1", 12_000i64), ("u2", 350_000i64)] {
        tconn
            .execute(
                "INSERT INTO usage_events VALUES (?1, ?2, 'live_turn', 'model-x', ?3)",
                params![id, ev_ts, lat],
            )
            .expect("ins tel");
        mem_tel
            .table_put(
                &caller,
                &TestUsageLatencyRow {
                    event_id: id.to_string(),
                    ts_ms: ev_ts,
                    source_kind: "live_turn".to_string(),
                    model: "model-x".to_string(),
                    latency_ms: Some(lat),
                },
                None,
                true,
            )
            .expect("put tel");
    }
    drop(tconn);

    // Traces: 4 shell calls (doctor.sh 100s, pre_push_audit.sh 200s, custom-ci 100s, ls 100s -> 80% share).
    let trconn = Connection::open(&traces_db).expect("open traces");
    trconn
        .execute_batch("CREATE TABLE agent_traces (seq INTEGER PRIMARY KEY, agent_id TEXT NOT NULL, turn INTEGER NOT NULL, step INTEGER NOT NULL, kind TEXT NOT NULL, payload TEXT NOT NULL, created_at INTEGER NOT NULL);")
        .expect("tr schema");
    let mem_tr = mem.open_sibling("traces.db").expect("sib").expect("some");
    mem_tr.ensure_record_table::<TestTraceRow>().expect("ensure tr");
    let calls = [
        ("c1", "bash tools/verify/doctor.sh --strict", 100_000i64),
        ("c2", "bash tools/verify/pre_push_audit.sh --fast", 200_000),
        ("c3", "custom-ci test //pkg:all", 100_000),
        ("c4", "ls -la", 100_000),
    ];
    let mut seq = 1i64;
    for (id, cmd, ms) in calls {
        let call_p = json!({ "id": id, "name": "run_shell_command", "args": json!({ "command": cmd }).to_string() }).to_string();
        let done_p = json!({ "id": id, "name": "run_shell_command", "ok": true, "ms": ms, "output": "ok" }).to_string();
        for (kind, p, ts) in [("tool.call", call_p, ev_ts), ("tool.done", done_p, ev_ts + ms)] {
            trconn
                .execute(
                    "INSERT INTO agent_traces VALUES (?1, 'w1', 1, 1, ?2, ?3, ?4)",
                    params![seq, kind, p, ts],
                )
                .expect("ins tr");
            mem_tr
                .table_put(
                    &caller,
                    &TestTraceRow {
                        seq,
                        kind: kind.to_string(),
                        payload: p,
                        created_at: ts,
                    },
                    None,
                    true,
                )
                .expect("put tr");
            seq += 1;
        }
    }
    drop(trconn);

    let sql_rep = evaluate_cycle_time_sqlite_path(&store_db, &impromptu_store::tools::DefaultPluginStoreHost, &opts).expect("sql rep");
    let mem_rep = evaluate_cycle_time_health(&mem, None, &opts).expect("mem rep");
    assert_eq!(sql_rep.status, mem_rep.status);
    assert_eq!(sql_rep.metrics, mem_rep.metrics);
    assert_eq!(sql_rep.violations, mem_rep.violations);
    assert_eq!(metric_val(&sql_rep, "completed_tasks_count"), Some(5.0));
    assert_eq!(metric_val(&sql_rep, "cycle_time_p50_min"), Some(50.0));
    assert_eq!(metric_val(&sql_rep, "merge_train_peel_rate_pct"), Some(40.0));
    assert_eq!(metric_val(&sql_rep, "cold_redispatch_ratio_pct"), Some(60.0));
    assert_eq!(metric_val(&sql_rep, "hung_turns_count"), Some(1.0));
    assert_eq!(metric_val(&sql_rep, "verifier_shell_wall_share_pct"), Some(80.0));
    assert_eq!(metric_val(&sql_rep, "doctor_wall_p90_secs"), Some(100.0));
    assert_eq!(metric_val(&sql_rep, "pre_push_audit_wall_p90_secs"), Some(200.0));
}

fn make_probe(warm_ttfe: f64, trans_ms: f64, blocking: usize) -> UiLatencyProbeResult {
    UiLatencyProbeResult {
        url: "http://127.0.0.1:18080".to_string(),
        ui_version: Some("0.0.1".to_string()),
        boot_id: Some("boot-1".to_string()),
        http_ok: true,
        http_ttfb_ms: Some(25.0),
        http_status: Some(200),
        cdp_available: true,
        cold_loads: vec![UiLoadSample {
            ttfb_ms: Some(30.0),
            fcp_ms: Some(80.0),
            ttfe_ms: Some(80.0),
            interactive_ms: Some(220.0),
            pre_paint_api_awaits: blocking,
            ..Default::default()
        }],
        warm_loads: vec![UiLoadSample {
            ttfb_ms: Some(20.0),
            fcp_ms: Some(warm_ttfe),
            ttfe_ms: Some(warm_ttfe),
            interactive_ms: Some(180.0),
            ..Default::default()
        }],
        transitions: ["chat", "thread", "tasks", "channels", "settings"]
            .into_iter()
            .map(|v| UiViewTransitionSample {
                view: v.to_string(),
                warm: true,
                first_paint_ms: trans_ms,
                interactive_ms: Some(trans_ms + 20.0),
                settled: true,
                long_tasks: 0,
            })
            .collect(),
        ..Default::default()
    }
}

#[test]
fn ui_latency_healthy_warn_and_missing_data_fail_open() {
    let opts = UiLatencyAuditOptions::default();
    let empty_fps = BTreeMap::new();

    let ok = evaluate_ui_latency_probe(&make_probe(60.0, 40.0, 0), None, &opts, &empty_fps);
    assert_eq!(ok.status, HealthStatus::Pass);
    assert!(ok.violations.is_empty(), "violations={:?}", ok.violations);
    assert_eq!(metric_val(&ok, "warm_ttfe_ms"), Some(60.0));
    assert_eq!(metric_val(&ok, "view_transition_p95_ms"), Some(40.0));
    assert_eq!(metric_val(&ok, "view_chat_p95_ms"), Some(40.0));
    assert_eq!(metric_val(&ok, "pre_paint_blocking_count"), Some(0.0));
    let raw = serde_json::to_string(&ok).expect("encode");
    parse_health_report_json(&raw, Some(UI_LATENCY_HEALTH_SUITE_ID)).expect("valid");

    // Warn band + pre-paint blocking first breach.
    let warn = evaluate_ui_latency_probe(&make_probe(140.0, 40.0, 1), None, &opts, &empty_fps);
    assert_eq!(warn.status, HealthStatus::Warn);
    assert!(warn.violations.iter().any(|v| v.gate_id == RULE_UI_WARM_TTFE && v.severity == HealthSeverity::Warning));
    assert!(warn.violations.iter().any(|v| v.gate_id == RULE_UI_PREPAINT_BLOCK && v.severity == HealthSeverity::Warning));

    // Missing CDP + skipped unmounted views -> Pass with Info only, no fabricated view metrics.
    let mut no_cdp = UiLatencyProbeResult {
        url: "http://127.0.0.1:18080".to_string(),
        http_ok: true,
        http_ttfb_ms: Some(15.0),
        http_status: Some(200),
        cdp_available: false,
        cdp_skip_reason: Some("no Chromium".to_string()),
        ..Default::default()
    };
    no_cdp.skipped_views.insert("files".to_string(), "unmounted".to_string());
    let skip_rep = evaluate_ui_latency_probe(&no_cdp, None, &opts, &empty_fps);
    assert_eq!(skip_rep.status, HealthStatus::Pass);
    assert!(metric_val(&skip_rep, "view_files_p95_ms").is_none());
    assert_eq!(skip_rep.violations.len(), 1);
    assert_eq!(skip_rep.violations[0].gate_id, RULE_UI_INSUFFICIENT_DATA);
    assert_eq!(skip_rep.violations[0].severity, HealthSeverity::Info);

    // Unreachable UI -> Warn (never Error, never files regression task).
    let down = UiLatencyProbeResult {
        url: "http://127.0.0.1:18080".to_string(),
        probe_error: Some("connection refused".to_string()),
        ..Default::default()
    };
    let down_rep = evaluate_ui_latency_probe(&down, None, &opts, &empty_fps);
    assert_eq!(down_rep.status, HealthStatus::Warn);
    assert_eq!(down_rep.violations[0].gate_id, RULE_UI_PROBE_UNAVAILABLE);
    assert_eq!(down_rep.violations[0].severity, HealthSeverity::Warning);
}

#[tokio::test]
async fn ui_latency_hysteresis_clean_reset_dedup_and_source_only_intake() {
    let dir = tempdir().expect("tempdir");
    let fixture = dir.path().join("probe.json");
    let write_probe = |p: &UiLatencyProbeResult| {
        fs::write(&fixture, serde_json::to_vec(p).expect("json")).expect("write");
    };

    let (store, caller, _clock) = mem_store_with_clock(BASE_NOW_MS);
    // Open task tracks transition-p95 so only warm-ttfe should file a new binding.
    put_task(
        &store,
        &caller,
        "task-ui-trans",
        "in_progress",
        &[],
        json!({ "status": "in_progress", "health_fingerprint": "ui-latency:transition-p95" }),
    );

    let mut suite = ui_latency_health_suite_config(None, HealthGateMode::Triage);
    suite.check_cmd.push("--probe-json".to_string());
    suite.check_cmd.push(fixture.display().to_string());
    let cfg = cfg_with_suite(suite.clone(), true);

    // 1. Spike -> warn (1/2), 0 emitted.
    write_probe(&make_probe(500.0, 450.0, 0));
    let r1 = run_health_suites(&store, &caller, &cfg, &HealthRunReq::default(), BASE_NOW_MS)
        .await
        .expect("r1");
    assert_eq!(r1.results[0].status, "warn");
    assert_eq!(r1.triage_emitted, 0);

    // 2. Clean -> pass, resets streak.
    write_probe(&make_probe(60.0, 50.0, 0));
    let r2 = run_health_suites(&store, &caller, &cfg, &HealthRunReq::default(), BASE_NOW_MS + MIN_MS)
        .await
        .expect("r2");
    assert_eq!(r2.results[0].status, "pass");
    assert_eq!(r2.triage_emitted, 0);

    // 3. Spike again -> warn (1/2 after reset), 0 emitted.
    write_probe(&make_probe(520.0, 460.0, 0));
    let r3 = run_health_suites(&store, &caller, &cfg, &HealthRunReq::default(), BASE_NOW_MS + 2 * MIN_MS)
        .await
        .expect("r3");
    assert_eq!(r3.results[0].status, "warn");
    assert_eq!(r3.triage_emitted, 0);

    // 4. Second consecutive spike -> fail, emits 1 binding (warm-ttfe); transition-p95 deduped.
    write_probe(&make_probe(600.0, 480.0, 0));
    let r4 = run_health_suites(&store, &caller, &cfg, &HealthRunReq::default(), BASE_NOW_MS + 3 * MIN_MS)
        .await
        .expect("r4");
    assert_eq!(r4.results[0].status, "fail");
    assert_eq!(r4.triage_emitted, 1);
    assert_eq!(count_suite_bindings(&store, UI_LATENCY_HEALTH_SUITE_ID), 1);

    // 5. Third consecutive spike -> fail, 0 new bindings.
    let r5 = run_health_suites(&store, &caller, &cfg, &HealthRunReq::default(), BASE_NOW_MS + 4 * MIN_MS)
        .await
        .expect("r5");
    assert_eq!(r5.results[0].status, "fail");
    assert_eq!(r5.triage_emitted, 0);

    let st = query_health_status(&store, &cfg, BASE_NOW_MS + 4 * MIN_MS).expect("status");
    let s = &st.suites[0];
    assert_eq!(s.history.len(), 5);
    assert_eq!(s.last_revision.as_deref(), Some("0.0.1"));
    assert!(s.open_violations.iter().any(|v| v.gate_id == RULE_UI_WARM_TTFE && v.severity == HealthSeverity::Error && v.binding_id.is_some()));
    assert!(s.open_violations.iter().any(|v| v.gate_id == RULE_UI_TRANSITION_P95 && v.severity == HealthSeverity::Warning && v.summary.contains("task-ui-trans")));

    // Without an enabled `kind = "self"` source, 0 unsolicited bindings are emitted.
    let (store2, caller2, _) = mem_store_with_clock(BASE_NOW_MS);
    let cfg_no_self = cfg_with_suite(suite, false);
    for step in 0..2 {
        let r = run_health_suites(&store2, &caller2, &cfg_no_self, &HealthRunReq::default(), BASE_NOW_MS + step * MIN_MS)
            .await
            .expect("no-self");
        assert_eq!(r.triage_emitted, 0);
    }
    assert_eq!(count_suite_bindings(&store2, UI_LATENCY_HEALTH_SUITE_ID), 0);
}

#[tokio::test]
async fn readonly_guard_and_builtin_config_validation() {
    assert!(is_readonly_api_request("GET", "http://127.0.0.1:8080/api/boot"));
    assert!(is_readonly_api_request("head", "http://127.0.0.1:8080/api/state"));
    assert!(is_readonly_api_request("OPTIONS", "http://127.0.0.1:8080/api/commit"));
    assert!(is_readonly_api_request("POST", "http://127.0.0.1:8080/api/read?store=main"));
    assert!(!is_readonly_api_request("POST", "http://127.0.0.1:8080/api/read/extra"));
    assert!(!is_readonly_api_request("POST", "http://127.0.0.1:8080/api/commit"));
    assert!(!is_readonly_api_request("PUT", "http://127.0.0.1:8080/api/read"));
    assert!(!is_readonly_api_request("PATCH", "http://127.0.0.1:8080/api/tasks/1"));
    assert!(!is_readonly_api_request("DELETE", "http://127.0.0.1:8080/api/tasks/1"));

    // Direct-Store read-only POST routes (bare & single-segment /stores/<id>, http & https, with query).
    for allowed_url in [
        "http://127.0.0.1:7700/api/read",
        "https://example.test/api/read?store=main",
        "http://127.0.0.1:7700/api/v1/read",
        "http://127.0.0.1:7700/api/v1/read?foo=bar",
        "https://example.test/api/v1/table_revs",
        "http://127.0.0.1:7700/api/v1/query?cursor=1",
        "http://127.0.0.1:7700/stores/default/api/v1/read",
        "https://example.test/stores/default/api/v1/read?foo=bar",
        "http://127.0.0.1:7700/stores/team_1-alpha/api/v1/table_revs",
        "https://example.test/stores/Store_09-A/api/v1/query?x=1&y=2",
    ] {
        assert!(
            is_readonly_api_request("POST", allowed_url),
            "expected read-only POST allowed: {allowed_url}"
        );
    }

    // Mutating, DDL, scratch, ops/leases/auth/tokens/relay/traces, traversal, bad <store_id>, and wrong schemes/methods.
    for blocked_url in [
        "http://127.0.0.1:7700/api/v1/commit",
        "http://127.0.0.1:7700/api/v1/tables/ensure",
        "http://127.0.0.1:7700/api/v1/scratch",
        "http://127.0.0.1:7700/api/v1/ops/reserve",
        "http://127.0.0.1:7700/api/v1/leases/acquire",
        "http://127.0.0.1:7700/api/v1/auth/exchange",
        "http://127.0.0.1:7700/api/v1/tokens",
        "http://127.0.0.1:7700/api/v1/invites",
        "http://127.0.0.1:7700/api/v1/scopes",
        "http://127.0.0.1:7700/api/v1/relay/call",
        "http://127.0.0.1:7700/api/v1/traces",
        "http://127.0.0.1:7700/api/v1/admin/export",
        "http://127.0.0.1:7700/api/v1/admin/prune-events",
        "http://127.0.0.1:7700/stores/default/api/v1/commit",
        "http://127.0.0.1:7700/stores/default/api/v1/tables/ensure",
        "http://127.0.0.1:7700/stores/default/api/v1/scratch",
        "http://127.0.0.1:7700/stores/default/api/v1/ops/reserve",
        "http://127.0.0.1:7700/stores/default/api/v1/leases/acquire",
        "http://127.0.0.1:7700/stores/default/api/v1/auth/exchange",
        "http://127.0.0.1:7700/stores/default/api/v1/tokens",
        "http://127.0.0.1:7700/stores/default/api/v1/relay/call",
        "http://127.0.0.1:7700/stores/default/api/v1/traces",
        "http://127.0.0.1:7700/stores/default/api/read",
        "http://127.0.0.1:7700/stores/default/api/v1/read/",
        "http://127.0.0.1:7700/stores/default/api/v1/read/extra",
        "http://127.0.0.1:7700/stores/default/api/v1/query/extra",
        "http://127.0.0.1:7700/stores/default/api/v1/table_revs/",
        "http://127.0.0.1:7700/api/v1/read/",
        "http://127.0.0.1:7700/api/v1/read/extra",
        "http://127.0.0.1:7700/stores//api/v1/read",
        "http://127.0.0.1:7700/stores/a/b/api/v1/read",
        "http://127.0.0.1:7700/stores/./api/v1/read",
        "http://127.0.0.1:7700/stores/../api/v1/read",
        "http://127.0.0.1:7700/stores/..%2f/api/v1/read",
        "http://127.0.0.1:7700/stores/default%2fextra/api/v1/read",
        "http://127.0.0.1:7700/stores/def.ault/api/v1/read",
        "http://127.0.0.1:7700/stores/default/api/v1/read/../commit",
        "http://127.0.0.1:7700/other/default/api/v1/read",
        "http://127.0.0.1:7700/prefix/stores/default/api/v1/read",
        "file:///stores/default/api/v1/read",
        "ws://127.0.0.1:7700/stores/default/api/v1/read",
        "not-a-url",
    ] {
        assert!(
            !is_readonly_api_request("POST", blocked_url),
            "expected POST blocked: {blocked_url}"
        );
    }
    for method in ["PUT", "PATCH", "DELETE", ""] {
        for url in [
            "http://127.0.0.1:7700/api/v1/read",
            "http://127.0.0.1:7700/stores/default/api/v1/read",
            "http://127.0.0.1:7700/stores/default/api/v1/table_revs",
            "http://127.0.0.1:7700/stores/default/api/v1/query",
        ] {
            assert!(
                !is_readonly_api_request(method, url),
                "expected {method} blocked on {url}"
            );
        }
    }

    assert!(cycle_time_health_suite_config(HealthGateMode::Triage).validate().is_ok());
    assert!(cycle_time_health_suite_config(HealthGateMode::Blocking).validate().is_err());
    assert!(ui_latency_health_suite_config(Some("http://127.0.0.1:8080"), HealthGateMode::Triage).validate().is_ok());
    assert!(ui_latency_health_suite_config(Some("http://127.0.0.1:8080"), HealthGateMode::Blocking).validate().is_err());
    assert!(ui_latency_health_suite_config(Some("file:///etc/passwd"), HealthGateMode::Triage).validate().is_err());

    let mut bad_ct = cycle_time_health_suite_config(HealthGateMode::Triage);
    bad_ct.check_cmd.extend(["--p50-warn-min".into(), "100".into(), "--p50-fail-min".into(), "90".into()]);
    assert!(bad_ct.validate().is_err());

    let mut bad_promote_ct = cycle_time_health_suite_config(HealthGateMode::Triage);
    bad_promote_ct.check_cmd.extend([
        "--promote-p50-target-min".into(),
        "70".into(),
        "--promote-p50-warn-min".into(),
        "60".into(),
        "--promote-p50-fail-min".into(),
        "90".into(),
    ]);
    assert!(bad_promote_ct.validate().is_err());

    let mut bad_promote_ct2 = cycle_time_health_suite_config(HealthGateMode::Triage);
    bad_promote_ct2.check_cmd.extend([
        "--promote-p50-warn-min".into(),
        "95".into(),
        "--promote-p50-fail-min".into(),
        "90".into(),
    ]);
    assert!(bad_promote_ct2.validate().is_err());

    let mut ok_promote_ct = cycle_time_health_suite_config(HealthGateMode::Triage);
    ok_promote_ct.check_cmd.extend([
        "--promote-p50-target-min".into(),
        "40".into(),
        "--promote-p50-warn-min".into(),
        "55".into(),
        "--promote-p50-fail-min".into(),
        "85".into(),
    ]);
    assert!(ok_promote_ct.validate().is_ok());

    let mut bad_ui = ui_latency_health_suite_config(None, HealthGateMode::Triage);
    bad_ui.check_cmd.extend(["--views".into(), "chat,bad;view".into()]);
    assert!(bad_ui.validate().is_err());

    let ct = cycle_time_health_suite_config(HealthGateMode::Triage);
    assert!(matches!(
        execute_health_suite(&ct, None, None, 80).await,
        SuiteExecOutcome::Err { .. }
    ));
}

#[tokio::test]
async fn ui_latency_http_probe_and_chrome_timeout_pgid_cleanup() {
    let app = Router::new()
        .route("/readyz", get(|| async { Json(json!({ "ok": true, "ui_version": "0.0.42", "boot_id": "b-42" })) }))
        .route(
            "/",
            get(|headers: HeaderMap| async move {
                const ETAG: &str = "W/\"shell:42\"";
                if headers
                    .get(header::IF_NONE_MATCH)
                    .and_then(|v| v.to_str().ok())
                    == Some(ETAG)
                {
                    (StatusCode::NOT_MODIFIED, [(header::ETAG, ETAG)], "")
                } else {
                    (
                        StatusCode::OK,
                        [(header::ETAG, ETAG)],
                        "<!doctype html><div id=\"imp-root\"></div>",
                    )
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base_url = format!("http://{addr}");

    // 1. HTTP-only probe succeeds cleanly.
    let http_res = run_ui_latency_probe(
        &base_url,
        &UiLatencyAuditOptions {
            http_only: true,
            timeout_secs: 5,
            ..Default::default()
        },
    )
    .await
    .expect("http probe");
    assert!(http_res.http_ok);
    assert_eq!(http_res.http_status, Some(200));
    assert_eq!(http_res.ui_version.as_deref(), Some("0.0.42"));
    assert_eq!(http_res.boot_id.as_deref(), Some("b-42"));
    assert!(!http_res.cdp_available);
    assert!(http_res.http_ttfb_ms.is_some());
    assert_eq!(http_res.http_304_status, Some(304));
    assert_eq!(http_res.http_304_hit, Some(true));
    assert!(http_res.http_304_ttfb_ms.is_some());

    // 2. Explicit missing --chrome fails closed.
    let missing = run_ui_latency_probe(
        &base_url,
        &UiLatencyAuditOptions {
            chrome_bin: Some("/nonexistent/chrome-binary-xyz".to_string()),
            ..Default::default()
        },
    )
    .await;
    assert!(missing.is_err());

    // 3. Fake Chrome spawns a child and hangs -> bounded timeout kills entire PGID & deletes profile.
    let dir = tempdir().expect("tempdir");
    let record = dir.path().join("pids.txt");
    let fake_chrome = dir.path().join("fake-chrome.sh");
    let script = format!(
        "#!/bin/sh\n\
         prof=\"\"\n\
         for a in \"$@\"; do\n\
           case \"$a\" in --user-data-dir=*) prof=\"${{a#--user-data-dir=}}\" ;; esac\n\
         done\n\
         sleep 60 &\n\
         cpid=$!\n\
         printf '%s\\n%s\\n%s\\n' \"$$\" \"$cpid\" \"$prof\" > '{}'\n\
         wait\n",
        record.display()
    );
    fs::write(&fake_chrome, script).expect("write fake chrome");
    fs::set_permissions(&fake_chrome, fs::Permissions::from_mode(0o755)).expect("chmod");

    let t0 = Instant::now();
    let timed = run_ui_latency_probe(
        &base_url,
        &UiLatencyAuditOptions {
            chrome_bin: Some(fake_chrome.display().to_string()),
            timeout_secs: 1,
            ..Default::default()
        },
    )
    .await
    .expect("timeout probe returns Ok");
    assert!(t0.elapsed() < Duration::from_secs(10), "elapsed={:?}", t0.elapsed());
    assert!(
        timed.probe_error.as_deref().unwrap_or("").contains("timed out"),
        "err={:?}",
        timed.probe_error
    );

    let lines: Vec<String> = fs::read_to_string(&record)
        .expect("read pids")
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines.len(), 3);
    let parent_pid: i32 = lines[0].parse().expect("parent pid");
    let child_pid: i32 = lines[1].parse().expect("child pid");
    let prof_dir = Path::new(&lines[2]);
    // Give the kernel a brief moment to reap the killed child process.
    let is_pid_alive = |pid: i32| -> bool {
        #[cfg(unix)]
        {
            pid > 0 && nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
        }
        #[cfg(not(unix))]
        {
            let _ = pid;
            false
        }
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && (is_pid_alive(parent_pid) || is_pid_alive(child_pid)) {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(!is_pid_alive(parent_pid), "parent pid {parent_pid} leaked");
    assert!(!is_pid_alive(child_pid), "child pid {child_pid} leaked");
    assert!(!prof_dir.exists(), "temp profile {} leaked", prof_dir.display());

    // 4. Unreachable UI fails open with probe_error (no Err).
    server.abort();
    let _ = server.await;
    let dead_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let dead_addr = dead_listener.local_addr().expect("addr");
    drop(dead_listener);
    let down = run_ui_latency_probe(
        &format!("http://{dead_addr}"),
        &UiLatencyAuditOptions {
            http_only: true,
            timeout_secs: 2,
            ..Default::default()
        },
    )
    .await
    .expect("down returns Ok");
    assert!(!down.http_ok);
    assert!(down.probe_error.is_some());
}

#[test]
fn ui_latency_unified_eff_kpis_and_taxonomy() {
    for id in [
        RULE_CYCLE_TIME_P50,
        RULE_PEEL_RATE,
        RULE_COLD_REDISPATCH,
        RULE_HUNG_TURNS,
        RULE_VERIFIER_SHARE,
        RULE_VERIFIER_P90,
        RULE_PROMOTE_WAIT_P50,
        RULE_CYCLE_TIME_INSUFFICIENT_DATA,
    ] {
        assert!(id.starts_with("EFF-CYC-"), "unexpected rule id: {id}");
    }
    for id in [
        RULE_UI_COLD_TTFE,
        RULE_UI_WARM_TTFE,
        RULE_UI_TRANSITION_P95,
        RULE_UI_PREPAINT_BLOCK,
        RULE_UI_LONG_TASKS,
        RULE_UI_SHELL_CACHE,
        RULE_UI_FIRST_MSG,
        RULE_UI_PAYLOAD,
        RULE_UI_PROBE_UNAVAILABLE,
        RULE_UI_INSUFFICIENT_DATA,
    ] {
        assert!(id.starts_with("EFF-UI-"), "unexpected rule id: {id}");
    }

    let opts = UiLatencyAuditOptions {
        consecutive_breaches: 2,
        ..Default::default()
    };
    let mut probe = UiLatencyProbeResult {
        url: "http://127.0.0.1:18080".to_string(),
        http_ok: true,
        http_status: Some(200),
        http_ttfb_ms: Some(12.0),
        http_304_status: Some(304),
        http_304_ttfb_ms: Some(2.0),
        http_304_hit: Some(true),
        cdp_available: true,
        cold_loads: vec![UiLoadSample {
            fcp_ms: Some(80.0),
            ttfe_ms: Some(80.0),
            interactive_ms: Some(120.0),
            first_msg_ms: Some(240.0),
            js_wire_bytes: Some(200 * 1024),
            api_wire_bytes: Some(48 * 1024),
            ..Default::default()
        }],
        warm_loads: vec![UiLoadSample {
            fcp_ms: Some(50.0),
            ttfe_ms: Some(50.0),
            interactive_ms: Some(90.0),
            ..Default::default()
        }],
        transitions: vec![UiViewTransitionSample {
            view: "chat".to_string(),
            warm: true,
            first_paint_ms: 14.0,
            interactive_ms: Some(16.0),
            settled: true,
            long_tasks: 0,
        }],
        warm_frozen_views: Some(4),
        ..Default::default()
    };
    let ok = evaluate_ui_latency_probe(&probe, None, &opts, &BTreeMap::new());
    assert_eq!(ok.status, HealthStatus::Pass, "{:?}", ok.violations);
    let mval = |id: &str| ok.metrics.iter().find(|m| m.id == id).map(|m| m.value);
    assert_eq!(mval("http_root_304_hit_pct"), Some(100.0));
    assert_eq!(mval("http_root_304_ttfb_ms"), Some(2.0));
    assert_eq!(mval("cold_fcp_ms"), Some(80.0));
    assert_eq!(mval("warm_fcp_ms"), Some(50.0));
    assert_eq!(mval("cold_first_msg_ms"), Some(240.0));
    assert_eq!(mval("cold_js_wire_kib"), Some(200.0));
    assert_eq!(mval("cold_api_wire_kib"), Some(48.0));
    assert_eq!(mval("warm_frozen_views_count"), Some(4.0));

    // Breaching 304 hit/TTFB, cold 1st message, and JS/API wire ceilings holds at Warning on run 1.
    probe.http_304_status = Some(200);
    probe.http_304_hit = Some(false);
    probe.http_304_ttfb_ms = Some(220.0);
    probe.cold_loads[0].first_msg_ms = Some(5_600.0);
    probe.cold_loads[0].js_wire_bytes = Some(873 * 1024);
    probe.cold_loads[0].api_wire_bytes = Some(900 * 1024);
    let breach = evaluate_ui_latency_probe(&probe, None, &opts, &BTreeMap::new());
    assert_eq!(breach.status, HealthStatus::Warn);
    for (fp, gate) in [
        ("ui-latency:shell-304-miss", RULE_UI_SHELL_CACHE),
        ("ui-latency:shell-304-ttfb", RULE_UI_SHELL_CACHE),
        ("ui-latency:cold-first-msg", RULE_UI_FIRST_MSG),
        ("ui-latency:cold-js-wire", RULE_UI_PAYLOAD),
        ("ui-latency:cold-api-wire", RULE_UI_PAYLOAD),
    ] {
        assert!(
            breach
                .violations
                .iter()
                .any(|v| v.fingerprint == fp && v.gate_id == gate && v.severity == HealthSeverity::Warning),
            "missing {fp}/{gate} in {:?}",
            breach.violations
        );
    }

    // Missing/empty HTTP method must fail closed (P2-3).
    assert!(!is_readonly_api_request("", "http://127.0.0.1:18080/api/tasks"));

    // Nearly-wedged merge train (1 submitted, 20 peeled) must evaluate EFF-CYC-02 (P2-1).
    let wedged = CycleTimeSample {
        submitted_changes: 1,
        peeled_count: 20,
        peeled_distinct_tasks: 6,
        ..Default::default()
    };
    let wedged_rep = evaluate_cycle_time_sample(&wedged, None, &CycleTimeAuditOptions::default());
    assert!(
        wedged_rep.violations.iter().any(|v| v.gate_id == RULE_PEEL_RATE),
        "expected EFF-CYC-02 on nearly-wedged merge train: {:?}",
        wedged_rep.violations
    );
}

#[tokio::test]
async fn dedup_matches_executor_rule_dedup_key_across_pass_and_warn_flaps() {
    // Exercise both `Error -> Pass -> 2x breach` (60 ms) and `Error -> Warn -> 2x breach` (200 ms)
    // when the open task only carries executor.rs's real `body.dedup_key` (no health_fp:* tag or
    // body.health_fingerprint) and the original `occ-1` binding is already `Accepted`.
    for (label, dip_warm_ttfe, expected_dip_status) in [("pass", 60.0, "pass"), ("warn", 200.0, "warn")] {
        let dir = tempdir().expect("tempdir");
        let fixture = dir.path().join("probe.json");
        let write_probe = |p: &UiLatencyProbeResult| {
            fs::write(&fixture, serde_json::to_vec(p).expect("json")).expect("write");
        };

        let (store, caller, _clock) = mem_store_with_clock(BASE_NOW_MS);
        let mut suite = ui_latency_health_suite_config(None, HealthGateMode::Triage);
        suite.check_cmd.push("--probe-json".to_string());
        suite.check_cmd.push(fixture.display().to_string());
        let cfg = cfg_with_suite(suite, true);

        // 1-2. Two consecutive breaches emit `occ-1` for EFF-UI-02.
        write_probe(&make_probe(500.0, 50.0, 0));
        let r1 = run_health_suites(&store, &caller, &cfg, &HealthRunReq::default(), BASE_NOW_MS)
            .await
            .expect("r1");
        assert_eq!(r1.triage_emitted, 0, "{label}");
        let r2 = run_health_suites(&store, &caller, &cfg, &HealthRunReq::default(), BASE_NOW_MS + MIN_MS)
            .await
            .expect("r2");
        assert_eq!(r2.triage_emitted, 1, "{label}");
        assert_eq!(count_suite_bindings(&store, UI_LATENCY_HEALTH_SUITE_ID), 1, "{label}");

        // Accept `occ-1` and materialize an open task matching executor.rs's real shape.
        let st = query_health_status(&store, &cfg, BASE_NOW_MS + MIN_MS).expect("status");
        let bid = st.suites[0]
            .open_violations
            .iter()
            .find(|v| v.gate_id == RULE_UI_WARM_TTFE)
            .and_then(|v| v.binding_id.clone())
            .expect("occ-1 binding id");
        let (bnode, mut binding) = load_binding_node(&store, &bid).expect("load").expect("binding");
        binding.triage_state = TriageState::Accepted {
            accepted_by: "human:owner".to_string(),
            accepted_at: BASE_NOW_MS + MIN_MS + 1_000,
            accepted_revision: binding.revision_fingerprint.clone(),
        };
        binding.execution_id = Some("task-fw-real".to_string());
        binding.execution_phase = ExecutionPhase::InProgress;
        commit_binding_cas(&store, &caller, &binding, Some(bnode.version), None).expect("accept");

        let dedup_key = format!("health:{UI_LATENCY_HEALTH_SUITE_ID}:rule:{RULE_UI_WARM_TTFE}");
        let suite_tag = format!("suite:{UI_LATENCY_HEALTH_SUITE_ID}");
        let gate_tag = format!("gate:{RULE_UI_WARM_TTFE}");
        put_task(
            &store,
            &caller,
            "task-fw-real",
            "in_progress",
            &["health", &suite_tag, &gate_tag, "severity:error"],
            json!({
                "status": "in_progress",
                "binding_id": bid,
                "dedup_key": dedup_key,
                "health_fingerprint": null,
            }),
        );

        // 3. Single dip into Pass or Warn band drops EFF-UI-02 from `prev_error_rules`.
        write_probe(&make_probe(dip_warm_ttfe, 50.0, 0));
        let r3 = run_health_suites(&store, &caller, &cfg, &HealthRunReq::default(), BASE_NOW_MS + 2 * MIN_MS)
            .await
            .expect("r3");
        assert_eq!(r3.results[0].status, expected_dip_status, "{label}");

        // 4-5. Two subsequent breaches MUST dedup against open `task-fw-real` (no `occ-2`).
        write_probe(&make_probe(550.0, 50.0, 0));
        let r4 = run_health_suites(&store, &caller, &cfg, &HealthRunReq::default(), BASE_NOW_MS + 3 * MIN_MS)
            .await
            .expect("r4");
        assert_eq!(r4.results[0].status, "warn", "{label}");
        assert_eq!(r4.triage_emitted, 0, "{label}");

        let mut r5 = run_health_suites(&store, &caller, &cfg, &HealthRunReq::default(), BASE_NOW_MS + 4 * MIN_MS)
            .await
            .expect("r5");
        let _ = reconcile_health_run_report(
            &store,
            &caller,
            &cfg,
            Some(UI_LATENCY_HEALTH_SUITE_ID),
            BASE_NOW_MS + 4 * MIN_MS,
            &mut r5,
        )
        .expect("reconcile");
        assert_eq!(r5.results[0].status, "fail", "{label}");
        assert_eq!(r5.triage_emitted, 0, "{label}: must not mint occ-2 while task-fw-real is open");
        assert_eq!(count_suite_bindings(&store, UI_LATENCY_HEALTH_SUITE_ID), 1, "{label}");

        let st5 = query_health_status(&store, &cfg, BASE_NOW_MS + 4 * MIN_MS).expect("status5");
        assert!(
            st5.suites[0].open_violations.iter().any(|v| {
                v.gate_id == RULE_UI_WARM_TTFE
                    && v.severity == HealthSeverity::Warning
                    && v.summary.contains("task-fw-real")
            }),
            "{label}: expected deduped Warning citing task-fw-real, got {:?}",
            st5.suites[0].open_violations
        );
    }
}

#[tokio::test]
async fn ui_latency_probe_error_preserves_bindings_violations_and_streak() {
    let dir = tempdir().expect("tempdir");
    let fixture = dir.path().join("probe.json");
    let write_probe = |p: &UiLatencyProbeResult| {
        fs::write(&fixture, serde_json::to_vec(p).expect("json")).expect("write");
    };

    let (store, caller, _clock) = mem_store_with_clock(BASE_NOW_MS);
    let mut suite = ui_latency_health_suite_config(None, HealthGateMode::Triage);
    suite.check_cmd.push("--probe-json".to_string());
    suite.check_cmd.push(fixture.display().to_string());
    let cfg = cfg_with_suite(suite, true);

    let unreachable = UiLatencyProbeResult {
        url: "http://127.0.0.1:18080".to_string(),
        http_ok: false,
        probe_error: Some("connection refused (mid-restart)".to_string()),
        ..Default::default()
    };
    let partial_timeout = UiLatencyProbeResult {
        url: "http://127.0.0.1:18080".to_string(),
        http_ok: true,
        http_status: Some(200),
        http_ttfb_ms: Some(40.0),
        cdp_available: true,
        probe_error: Some("CDP probe timed out after 90s".to_string()),
        ..Default::default()
    };

    // (a) Transient probe_error between two breaches maps to RunError and preserves the streak.
    write_probe(&make_probe(500.0, 50.0, 0));
    let r1 = run_health_suites(&store, &caller, &cfg, &HealthRunReq::default(), BASE_NOW_MS)
        .await
        .expect("r1");
    assert_eq!(r1.results[0].status, "warn");
    assert_eq!(r1.triage_emitted, 0);

    write_probe(&unreachable);
    let r_err = run_health_suites(&store, &caller, &cfg, &HealthRunReq::default(), BASE_NOW_MS + MIN_MS)
        .await
        .expect("r_err");
    assert_eq!(r_err.results[0].status, "error");
    assert_eq!(r_err.triage_emitted, 0);

    write_probe(&make_probe(520.0, 50.0, 0));
    let r2 = run_health_suites(&store, &caller, &cfg, &HealthRunReq::default(), BASE_NOW_MS + 2 * MIN_MS)
        .await
        .expect("r2");
    assert_eq!(r2.results[0].status, "fail");
    assert_eq!(r2.triage_emitted, 1, "streak must survive intervening probe_error");

    let st_before = query_health_status(&store, &cfg, BASE_NOW_MS + 2 * MIN_MS).expect("before");
    let metrics_before = st_before.suites[0].metrics.len();
    assert!(metrics_before > 0);
    let bid = st_before.suites[0]
        .open_violations
        .iter()
        .find(|v| v.gate_id == RULE_UI_WARM_TTFE)
        .and_then(|v| v.binding_id.clone())
        .expect("binding id");

    // (b) Two consecutive probe_errors (unreachable + partial CDP timeout) must NOT wipe
    //     open_violations/metrics or auto-resolve the Pending binding via reconcile.
    for (idx, err_probe) in [&unreachable, &partial_timeout].into_iter().enumerate() {
        let now = BASE_NOW_MS + (3 + idx as i64) * MIN_MS;
        write_probe(err_probe);
        let mut rep = run_health_suites(&store, &caller, &cfg, &HealthRunReq::default(), now)
            .await
            .expect("probe err run");
        assert_eq!(rep.results[0].status, "error");
        assert_eq!(rep.triage_emitted, 0);
        let resolved = reconcile_health_run_report(
            &store,
            &caller,
            &cfg,
            Some(UI_LATENCY_HEALTH_SUITE_ID),
            now,
            &mut rep,
        )
        .expect("reconcile");
        assert!(resolved.is_empty(), "probe_error must not auto-resolve bindings: {resolved:?}");
    }
    let st_after = query_health_status(&store, &cfg, BASE_NOW_MS + 4 * MIN_MS).expect("after");
    assert_eq!(st_after.suites[0].metrics.len(), metrics_before);
    assert!(st_after.suites[0]
        .open_violations
        .iter()
        .any(|v| v.gate_id == RULE_UI_WARM_TTFE && v.severity == HealthSeverity::Error));
    let (bnode, mut binding) = load_binding_node(&store, &bid).expect("load").expect("binding");
    assert!(matches!(binding.triage_state, TriageState::Pending { .. }));
    assert!(!binding.execution_phase.is_terminal());

    // (c) Accepted binding with a promoted `done` fix task must NOT be stamped `health_resolved`
    //     on a probe_error, yet DOES resolve once a genuine clean probe succeeds.
    put_task(
        &store,
        &caller,
        "task-ui-fix",
        "done",
        &[],
        json!({ "status": "done", "binding_id": bid, "dev_verified_cl": 301 }),
    );
    binding.triage_state = TriageState::Accepted {
        accepted_by: "human:owner".to_string(),
        accepted_at: BASE_NOW_MS + 4 * MIN_MS + 1_000,
        accepted_revision: binding.revision_fingerprint.clone(),
    };
    binding.execution_id = Some("task-ui-fix".to_string());
    binding.execution_phase = ExecutionPhase::InProgress;
    commit_binding_cas(&store, &caller, &binding, Some(bnode.version), None).expect("accept");

    write_probe(&partial_timeout);
    let mut r_post_err =
        run_health_suites(&store, &caller, &cfg, &HealthRunReq::default(), BASE_NOW_MS + 5 * MIN_MS)
            .await
            .expect("post-promote probe_error");
    assert_eq!(r_post_err.results[0].status, "error");
    let resolved = reconcile_health_run_report(
        &store,
        &caller,
        &cfg,
        Some(UI_LATENCY_HEALTH_SUITE_ID),
        BASE_NOW_MS + 5 * MIN_MS,
        &mut r_post_err,
    )
    .expect("reconcile");
    assert!(resolved.is_empty());
    let (_, still_open) = load_binding_node(&store, &bid).expect("load").expect("binding");
    assert_eq!(still_open.execution_phase, ExecutionPhase::InProgress);
    assert_ne!(still_open.metadata.get("health_resolved"), Some(&json!(true)));

    // Confirm a genuine clean run closes the Accepted binding (proves the oracle above is live).
    write_probe(&make_probe(60.0, 50.0, 0));
    let r_clean =
        run_health_suites(&store, &caller, &cfg, &HealthRunReq::default(), BASE_NOW_MS + 6 * MIN_MS)
            .await
            .expect("clean run");
    assert_eq!(r_clean.results[0].status, "pass");
    let (_, closed) = load_binding_node(&store, &bid).expect("load").expect("binding");
    assert_eq!(closed.execution_phase, ExecutionPhase::Landed);
    assert_eq!(closed.metadata.get("health_resolved"), Some(&json!(true)));
}

#[test]
fn cycle_time_remote_store_telemetry_and_traces_sidecar_and_sqlite_parity() {
    const GUARD: &str = "IMP_TEST_CYCLE_TIME_REMOTE_SIDECAR_CHILD";
    const MARKER: &str = "CYCLE_TIME_REMOTE_SIDECAR_OK";

    if std::env::var_os(GUARD).is_none() {
        let state_tmp = tempdir().expect("state tempdir");
        let mut cmd = std::process::Command::new(std::env::current_exe().expect("current_exe"));
        cmd.args([
            "--exact",
            "cycle_time_remote_store_telemetry_and_traces_sidecar_and_sqlite_parity",
            "--nocapture",
        ])
        .env(GUARD, "1")
        .env("IMP_STATE_DIR", state_tmp.path())
        .env_remove("XML_OUTPUT_FILE")
        .env_remove("TESTBRIDGE_TEST_ONLY")
        .env_remove("TEST_SHARD_INDEX")
        .env_remove("TEST_TOTAL_SHARDS");
        let out = cmd.output().expect("spawn re-exec test");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains(MARKER),
            "re-exec failed ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
            out.status
        );
        return;
    }

    #[cfg(test)]
    struct RemoteSingleNamespaceBackend {
        inner: MemoryBackend,
        path: std::path::PathBuf,
        allow_sibling: bool,
    }

    #[cfg(test)]
    impl StoreBackend for RemoteSingleNamespaceBackend {
        fn ensure_table(&self, schema: &impromptu_store::TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn commit(
            &self,
            pre: &[impromptu_store::Precondition],
            ops: &[impromptu_store::CommitOp],
        ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
            self.inner.commit(pre, ops)
        }
        fn read(
            &self,
            req: impromptu_store::StoreRead,
        ) -> Result<impromptu_store::StoreReadResult, String> {
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &impromptu_store::TableSpec,
            req: impromptu_store::StoreRead,
        ) -> Result<Option<impromptu_store::StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, handles: &[impromptu_store::Handle]) -> impromptu_store::StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
            self.inner.subscribe_all()
        }
        fn path(&self) -> Option<&Path> {
            Some(&self.path)
        }
        fn open_sibling(&self, filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
            if self.allow_sibling {
                self.inner.open_sibling(filename)
            } else {
                Ok(None)
            }
        }
    }

    let caller = Caller::human("alice").expect("caller");
    let opts = CycleTimeAuditOptions {
        now_ms: Some(BASE_NOW_MS),
        min_shell_samples: 2,
        min_verifier_samples: 1,
        ..Default::default()
    };

    // (a) File-backed local store.db with no sibling telemetry.db / traces.db: neither file is
    //     created and primary store.db usage_events is not read as telemetry.db (covering both
    //     the direct read-only SQLite path and the Store-API open_existing_sibling path).
    let dir = tempdir().expect("sqlite dir");
    let store_db = dir.path().join("store.db");
    let sqlite_conn = Connection::open(&store_db).expect("open sqlite store.db");
    sqlite_conn
        .execute_batch(
            "CREATE TABLE nodes (id TEXT PRIMARY KEY, tags TEXT NOT NULL, owner TEXT NOT NULL, body TEXT NOT NULL, version INTEGER NOT NULL, updated_at INTEGER NOT NULL, deleted INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE events (seq INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, actor TEXT NOT NULL, target TEXT NOT NULL, payload TEXT NOT NULL, created_at INTEGER NOT NULL);
             CREATE TABLE usage_events (event_id TEXT PRIMARY KEY, ts_ms INTEGER NOT NULL, source_kind TEXT NOT NULL, model TEXT NOT NULL, latency_ms INTEGER);",
        )
        .expect("sqlite schema");
    sqlite_conn
        .execute(
            "INSERT INTO usage_events VALUES ('local-hung-1', ?1, 'live_turn', 'model-local', 400000)",
            params![BASE_NOW_MS - 10 * MIN_MS],
        )
        .expect("insert usage");
    drop(sqlite_conn);
    let sqlite_store = Store::from_backend_unhooked(Arc::new(RemoteSingleNamespaceBackend {
        inner: MemoryBackend::new(),
        path: store_db,
        allow_sibling: true,
    }));
    let sqlite_rep = evaluate_cycle_time_health(&sqlite_store, None, &opts).expect("sqlite eval");
    assert_eq!(metric_val(&sqlite_rep, "hung_turns_count"), None);
    assert!(!dir.path().join("telemetry.db").exists());
    assert!(!dir.path().join("traces.db").exists());

    // Also exercise the Store-API path (`open_existing_sibling`) for a local file path without
    // sibling files: must return Ok(None) without calling open_sibling or falling back to primary.
    let local_api_db = dir.path().join("api_store.db");
    fs::write(&local_api_db, b"").expect("touch api_store.db");
    let local_api_store = Store::from_backend_unhooked(Arc::new(RemoteSingleNamespaceBackend {
        inner: MemoryBackend::new(),
        path: local_api_db,
        allow_sibling: true,
    }));
    local_api_store
        .ensure_record_table::<TestUsageLatencyRow>()
        .expect("ensure usage");
    local_api_store
        .table_put(
            &caller,
            &TestUsageLatencyRow {
                event_id: "local-api-hung-1".into(),
                ts_ms: BASE_NOW_MS - 10 * MIN_MS,
                source_kind: "live_turn".into(),
                model: "model-local".into(),
                latency_ms: Some(400_000),
            },
            None,
            true,
        )
        .expect("put local api usage");
    let local_api_rep =
        evaluate_cycle_time_health(&local_api_store, None, &opts).expect("local api eval");
    assert_eq!(metric_val(&local_api_rep, "hung_turns_count"), None);
    assert!(!dir.path().join("telemetry.db").exists());
    assert!(!dir.path().join("traces.db").exists());

    // (b) sqlite:// URI with open_sibling -> Ok(None) does NOT fall back to primary store.
    let sqlite_uri_store = Store::from_backend_unhooked(Arc::new(RemoteSingleNamespaceBackend {
        inner: MemoryBackend::new(),
        path: std::path::PathBuf::from("sqlite:///nonexistent/dir/store.db"),
        allow_sibling: false,
    }));
    sqlite_uri_store
        .ensure_record_table::<TestUsageLatencyRow>()
        .expect("ensure usage");
    sqlite_uri_store
        .table_put(
            &caller,
            &TestUsageLatencyRow {
                event_id: "uri-hung-1".into(),
                ts_ms: BASE_NOW_MS - 10 * MIN_MS,
                source_kind: "live_turn".into(),
                model: "model-uri".into(),
                latency_ms: Some(400_000),
            },
            None,
            true,
        )
        .expect("put uri usage");
    let sqlite_uri_rep =
        evaluate_cycle_time_health(&sqlite_uri_store, None, &opts).expect("sqlite:// eval");
    assert_eq!(metric_val(&sqlite_uri_rep, "hung_turns_count"), None);
    let sqlite_uri_info = sqlite_uri_rep
        .violations
        .iter()
        .find(|v| v.gate_id == RULE_CYCLE_TIME_INSUFFICIENT_DATA)
        .map(|v| v.detail.as_str())
        .unwrap_or("");
    assert!(
        sqlite_uri_info.contains("telemetry.db not present"),
        "expected telemetry.db not present on sqlite:// URI, got: {sqlite_uri_info}"
    );

    // (c) Remote postgres:// store with NO usage_events table and NO sidecar traces.db degrades
    //     cleanly without error, DDL, or creating traces.db.
    let remote_uri = "postgres://u:<redacted>@127.0.0.1:5432/db";
    let sidecar_path = resolve_store_sidecar_path(Path::new(remote_uri), "traces.db");
    assert!(!sidecar_path.exists());

    let remote_empty = Store::from_backend_unhooked(Arc::new(RemoteSingleNamespaceBackend {
        inner: MemoryBackend::new(),
        path: std::path::PathBuf::from(remote_uri),
        allow_sibling: false,
    }));
    let remote_empty_rep =
        evaluate_cycle_time_health(&remote_empty, None, &opts).expect("remote empty eval");
    assert_eq!(remote_empty_rep.status, HealthStatus::Pass);
    assert!(!sidecar_path.exists(), "must not create absent sidecar traces.db");
    let empty_info = remote_empty_rep
        .violations
        .iter()
        .find(|v| v.gate_id == RULE_CYCLE_TIME_INSUFFICIENT_DATA)
        .map(|v| v.detail.as_str())
        .unwrap_or("");
    assert!(
        empty_info.contains("usage_events table absent")
            && empty_info.contains("traces.db not present"),
        "unexpected remote empty info: {empty_info}"
    );

    // (d) Remote postgres:// store WITH usage_events in primary store AND sidecar traces.db on disk
    //     reads both cleanly via store fallback + collect_traces_sqlite.
    let remote_populated = Store::from_backend_unhooked(Arc::new(RemoteSingleNamespaceBackend {
        inner: MemoryBackend::new(),
        path: std::path::PathBuf::from(remote_uri),
        allow_sibling: false,
    }));
    remote_populated
        .ensure_record_table::<TestUsageLatencyRow>()
        .expect("ensure usage");
    remote_populated
        .table_put(
            &caller,
            &TestUsageLatencyRow {
                event_id: "pg-hung-1".into(),
                ts_ms: BASE_NOW_MS - 10 * MIN_MS,
                source_kind: "live_turn".into(),
                model: "model-pg".into(),
                latency_ms: Some(450_000),
            },
            None,
            true,
        )
        .expect("put pg usage");

    fs::create_dir_all(sidecar_path.parent().expect("sidecar parent")).expect("mkdir sidecar");
    let tr_conn = Connection::open(&sidecar_path).expect("open sidecar traces.db");
    tr_conn
        .execute_batch(
            "CREATE TABLE agent_traces (seq INTEGER PRIMARY KEY AUTOINCREMENT, agent_id TEXT NOT NULL DEFAULT 'w1', turn INTEGER NOT NULL DEFAULT 1, step INTEGER NOT NULL DEFAULT 1, kind TEXT NOT NULL, payload TEXT NOT NULL, created_at INTEGER NOT NULL);",
        )
        .expect("traces schema");
    for (id, cmd_str, ms, offset) in [
        ("c1", "./tools/verify/doctor.sh --changed-only", 40_000_u64, 20 * MIN_MS),
        ("c2", "ls -la", 60_000_u64, 15 * MIN_MS),
    ] {
        let call_payload = json!({
            "id": id,
            "name": "run_shell_command",
            "args": json!({ "command": cmd_str }).to_string(),
        });
        let done_payload = json!({
            "id": id,
            "name": "run_shell_command",
            "ms": ms,
        });
        tr_conn
            .execute(
                "INSERT INTO agent_traces (kind, payload, created_at) VALUES (?1, ?2, ?3)",
                params!["tool.call", call_payload.to_string(), BASE_NOW_MS - offset],
            )
            .expect("ins call");
        tr_conn
            .execute(
                "INSERT INTO agent_traces (kind, payload, created_at) VALUES (?1, ?2, ?3)",
                params!["tool.done", done_payload.to_string(), BASE_NOW_MS - offset + ms as i64],
            )
            .expect("ins done");
    }
    drop(tr_conn);
    set_path_mtime_ms(&sidecar_path, BASE_NOW_MS - 10 * MIN_MS);

    let remote_pop_rep =
        evaluate_cycle_time_health(&remote_populated, None, &opts).expect("remote populated eval");
    assert_eq!(metric_val(&remote_pop_rep, "hung_turns_count"), Some(1.0));
    assert_eq!(
        metric_val(&remote_pop_rep, "verifier_shell_wall_share_pct"),
        Some(40.0)
    );
    assert_eq!(metric_val(&remote_pop_rep, "doctor_wall_p90_secs"), Some(40.0));
    let pop_info = remote_pop_rep
        .violations
        .iter()
        .find(|v| v.gate_id == RULE_CYCLE_TIME_INSUFFICIENT_DATA)
        .map(|v| v.detail.as_str())
        .unwrap_or("");
    assert!(
        !pop_info.contains("telemetry.db not present")
            && !pop_info.contains("traces.db not present"),
        "remote populated store should read telemetry and traces sidecar: {pop_info}"
    );
    println!("{MARKER}");
}

#[test]
fn cycle_time_queued_vs_active_attribution_clamping_and_parity() {
    let opts = CycleTimeAuditOptions {
        now_ms: Some(BASE_NOW_MS),
        ..Default::default()
    };

    // 1. Pure evaluator: empty queued/active omits split metrics; populated splits preserve
    //    existing IDs/status/ratchets, clamp negative values to 0, and ignore non-finite entries.
    let base_rep = evaluate_cycle_time_sample(&healthy_cycle_sample(), None, &opts);
    assert_eq!(metric_val(&base_rep, "cycle_time_queued_p50_min"), None);
    assert_eq!(metric_val(&base_rep, "cycle_time_active_p50_min"), None);

    let mut sample = healthy_cycle_sample();
    sample.queued_secs = vec![-120.0, 0.0, 600.0, 1_800.0, 3_600.0, f64::NAN];
    sample.active_secs = vec![-30.0, 1_200.0, 1_800.0, 2_400.0, 3_000.0, f64::INFINITY];
    let rep = evaluate_cycle_time_sample(&sample, None, &opts);
    assert_eq!(rep.status, HealthStatus::Pass);
    assert!(rep.violations.is_empty());
    assert_eq!(metric_val(&rep, "cycle_time_p50_min"), Some(45.0));
    assert!(metric_val(&rep, "cycle_time_p90_min").is_some());
    assert_eq!(metric_val(&rep, "cycle_time_queued_p50_min"), Some(10.0));
    assert_eq!(metric_val(&rep, "cycle_time_active_p50_min"), Some(30.0));
    assert!(rep.metrics.iter().all(|m| m.baseline.is_none()));
    let p50_desc = rep
        .metrics
        .iter()
        .find(|m| m.id == "cycle_time_p50_min")
        .and_then(|m| m.description.as_deref())
        .unwrap_or("");
    assert!(
        p50_desc.contains("queued p50 10 min, active p50 30 min"),
        "expected attribution note in p50 description: {p50_desc}"
    );
    let raw = serde_json::to_string(&rep).expect("encode");
    parse_health_report_json(&raw, Some(CYCLE_TIME_HEALTH_SUITE_ID)).expect("valid report");

    // All-negative sample clamps cleanly to 0.0.
    let mut neg = healthy_cycle_sample();
    neg.queued_secs = vec![-5.0, -60.0, -300.0];
    neg.active_secs = vec![-10.0];
    let neg_rep = evaluate_cycle_time_sample(&neg, None, &opts);
    assert_eq!(metric_val(&neg_rep, "cycle_time_queued_p50_min"), Some(0.0));
    assert_eq!(metric_val(&neg_rep, "cycle_time_active_p50_min"), Some(0.0));

    // Legacy serialized CycleTimeSample without queued_secs/active_secs still deserializes.
    let mut legacy = serde_json::to_value(healthy_cycle_sample()).expect("to_value");
    legacy.as_object_mut().unwrap().remove("queued_secs");
    legacy.as_object_mut().unwrap().remove("active_secs");
    let decoded: CycleTimeSample = serde_json::from_value(legacy).expect("decode legacy");
    assert!(decoded.queued_secs.is_empty() && decoded.active_secs.is_empty());

    // 2. SQLite + Store API parity across 6 completed tasks (5 attributed, 1 excluded):
    //    - t-direct: created directly in_progress -> queued 0m, active 20m (total 20m)
    //    - t-resume: dispatched at +10m, resumed at +40m & +50m -> queued 10m, active 50m (total 60m)
    //    - t-update: task.updated(status=in_progress) at +30m -> queued 30m, active 40m (total 70m)
    //    - t-skew-late: body first_in_progress_at_ms > done -> clamped queued 40m, active 0m (total 40m)
    //    - t-pre-body: created 30h ago, body first_in_progress_at_ms +20m, resumed in window
    //                  -> queued 20m, active 1720m (total 1740m)
    //    - t-pre-resume-only: created 30h ago, no body stamp, only resumed dispatch + update in
    //                  window -> counted in cycle_time (total 1740m), excluded from queued/active
    //    Sorted queued (5): [0, 10, 20, 30, 40] -> p50 = 20.0
    //    Sorted active (5): [0, 20, 40, 50, 1720] -> p50 = 40.0
    let dir = tempfile::tempdir().expect("tempdir");
    let store_db = dir.path().join("store.db");
    {
        use impromptu_store::{RpcStoreOpener, StoreOpener, StoreTarget};
        drop(
            RpcStoreOpener::default()
                .open(&StoreTarget::Sqlite(store_db.clone()))
                .expect("init store.db schema"),
        );
    }
    let conn = Connection::open(&store_db).expect("open store.db");
    let (mem, caller, clock) = mem_store_with_clock(BASE_NOW_MS - 30 * HOUR_MS);
    let insert_done = |id: &str, body: Value, updated_at: i64| {
        let tags = json!(["task", "status:done"]);
        conn.execute(
            "INSERT INTO nodes (id, tags, owner, body, version, updated_at, deleted) VALUES (?1, ?2, 'alice', ?3, 1, ?4, 0)",
            params![id, tags.to_string(), body.to_string(), updated_at],
        )
        .expect("ins node");
        conn.execute(
            "INSERT INTO node_tag_index (tag, node_id) VALUES ('task', ?1)",
            params![id],
        )
        .expect("ins idx");
        clock.store(updated_at, Ordering::SeqCst);
        put_task(&mem, &caller, id, "done", &[], body);
    };
    let emit = |kind: &str, target: &str, payload: Value, ts: i64| {
        conn.execute(
            "INSERT INTO events (kind, actor, target, payload, created_at) VALUES (?1, 'alice', ?2, ?3, ?4)",
            params![kind, target, payload.to_string(), ts],
        )
        .expect("ins ev");
        clock.store(ts, Ordering::SeqCst);
        mem.emit_event(&caller, kind, target, Some(payload))
            .expect("emit ev");
    };

    let done = BASE_NOW_MS - HOUR_MS;
    let pre_created = BASE_NOW_MS - 30 * HOUR_MS;
    // Emit in chronological order so event-seq binary search stays monotonic.
    let mut events = vec![
        (
            done - 70 * MIN_MS + 30 * MIN_MS,
            "task.updated",
            "t-update",
            json!({ "task_id": "t-update", "prev_status": "todo", "status": "in_progress" }),
        ),
        (
            done - 70 * MIN_MS + 15 * MIN_MS,
            "task.updated",
            "t-update",
            json!({ "task_id": "t-update", "prev_status": "blocked", "status": "todo" }),
        ),
        (
            done - 60 * MIN_MS + 10 * MIN_MS,
            "task.dispatched",
            "node:t-resume",
            json!({ "task_id": "t-resume", "round": 1, "attempt": 1, "resumed": false }),
        ),
        (
            done - 60 * MIN_MS + 40 * MIN_MS,
            "task.dispatched",
            "node:t-resume",
            json!({ "task_id": "t-resume", "round": 2, "attempt": 2, "resumed": true }),
        ),
        (
            done - 60 * MIN_MS + 50 * MIN_MS,
            "task.updated",
            "t-resume",
            json!({ "task_id": "t-resume", "prev_status": "in_review", "status": "in_progress" }),
        ),
        (
            done - 20 * MIN_MS - 5 * MIN_MS,
            "task.created",
            "t-direct",
            json!({ "task_id": "t-direct", "status": "in_progress" }),
        ),
        (
            done - 30 * MIN_MS,
            "task.dispatched",
            "node:t-pre-body",
            json!({ "task_id": "t-pre-body", "round": 3, "attempt": 3, "resumed": true }),
        ),
        (
            done - 25 * MIN_MS,
            "task.dispatched",
            "node:t-pre-resume-only",
            json!({ "task_id": "t-pre-resume-only", "round": 2, "attempt": 2, "resumed": true }),
        ),
        (
            done - 15 * MIN_MS,
            "task.updated",
            "t-pre-resume-only",
            json!({ "task_id": "t-pre-resume-only", "prev_status": "in_review", "status": "in_progress" }),
        ),
    ];
    events.sort_by_key(|(ts, _, _, _)| *ts);
    for (ts, kind, target, payload) in events {
        emit(kind, target, payload, ts);
    }

    insert_done(
        "t-direct",
        json!({ "status": "done", "created_ms": done - 20 * MIN_MS, "done_at_ms": done }),
        done,
    );
    insert_done(
        "t-resume",
        json!({ "status": "done", "created_ms": done - 60 * MIN_MS, "done_at_ms": done }),
        done,
    );
    insert_done(
        "t-update",
        json!({ "status": "done", "created_ms": done - 70 * MIN_MS, "done_at_ms": done }),
        done,
    );
    insert_done(
        "t-skew-late",
        json!({
            "status": "done",
            "created_ms": done - 40 * MIN_MS,
            "first_in_progress_at_ms": done + 10 * MIN_MS,
            "done_at_ms": done,
        }),
        done,
    );
    insert_done(
        "t-pre-body",
        json!({
            "status": "done",
            "created_ms": pre_created,
            "first_in_progress_at_ms": pre_created + 20 * MIN_MS,
            "done_at_ms": done,
        }),
        done,
    );
    insert_done(
        "t-pre-resume-only",
        json!({ "status": "done", "created_ms": pre_created, "done_at_ms": done }),
        done,
    );
    drop(conn);

    let sql_rep = evaluate_cycle_time_sqlite_path(&store_db, &impromptu_store::tools::DefaultPluginStoreHost, &opts).expect("sql rep");
    let mem_rep = evaluate_cycle_time_health(&mem, None, &opts).expect("mem rep");
    assert_eq!(sql_rep.status, mem_rep.status);
    assert_eq!(sql_rep.metrics, mem_rep.metrics);
    let viol_keys = |r: &impromptu_flywheel::HealthReport| {
        r.violations
            .iter()
            .map(|v| (v.gate_id.clone(), v.severity, v.fingerprint.clone(), v.summary.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(viol_keys(&sql_rep), viol_keys(&mem_rep));
    assert_eq!(metric_val(&sql_rep, "completed_tasks_count"), Some(6.0));
    assert_eq!(metric_val(&sql_rep, "cycle_time_queued_p50_min"), Some(20.0));
    assert_eq!(metric_val(&sql_rep, "cycle_time_active_p50_min"), Some(40.0));
    let q_desc = sql_rep
        .metrics
        .iter()
        .find(|m| m.id == "cycle_time_queued_p50_min")
        .and_then(|m| m.description.as_deref())
        .unwrap_or("");
    assert!(q_desc.contains("n=5/6 attributed"), "unexpected desc: {q_desc}");
}

#[test]
fn cycle_time_store_api_uses_filtered_events_query_past_noise_and_respects_bounds() {
    use impromptu_store::{StoreRead, StoreReadResult};
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex;

    struct EventSpyBackend {
        inner: MemoryBackend,
        bulk_events_since: AtomicUsize,
        events_query_calls: Mutex<Vec<impromptu_store::EventQuery>>,
    }

    impl StoreBackend for EventSpyBackend {
        fn ensure_table(&self, schema: &impromptu_store::TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn commit(
            &self,
            pre: &[impromptu_store::Precondition],
            ops: &[impromptu_store::CommitOp],
        ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
            self.inner.commit(pre, ops)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            match &req {
                StoreRead::EventsSince { limit, .. } if limit.unwrap_or(usize::MAX) > 1 => {
                    self.bulk_events_since.fetch_add(1, Ordering::SeqCst);
                }
                StoreRead::EventsQuery { query } => {
                    self.events_query_calls
                        .lock()
                        .expect("lock")
                        .push(query.clone());
                }
                _ => {}
            }
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &impromptu_store::TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, handles: &[impromptu_store::Handle]) -> impromptu_store::StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    let clock_val = Arc::new(AtomicI64::new(BASE_NOW_MS - 22 * HOUR_MS));
    let clock_fn = {
        let c = Arc::clone(&clock_val);
        Arc::new(move || c.load(Ordering::SeqCst))
    };
    let spy = Arc::new(EventSpyBackend {
        inner: MemoryBackend::new().with_clock(clock_fn),
        bulk_events_since: AtomicUsize::new(0),
        events_query_calls: Mutex::new(Vec::new()),
    });
    let store = Store::from_backend_unhooked(spy.clone());
    let caller = Caller::human("alice").expect("caller");

    let emit = |kind: &str, target: &str, payload: Value, ts: i64| {
        clock_val.store(ts, Ordering::SeqCst);
        store
            .emit_event(&caller, kind, target, Some(payload))
            .expect("emit");
    };

    // Early in the 24h window: 2 fresh re-dispatches + 1 peel + 1 batch of 4 submitted changes.
    let early_ts = BASE_NOW_MS - 22 * HOUR_MS;
    for i in 0..2 {
        emit(
            "task.dispatched",
            &format!("node:task-early-{i}"),
            json!({ "task_id": format!("task-early-{i}"), "round": 2, "attempt": 2, "resumed": false }),
            early_ts + i,
        );
    }
    emit("flywheel.batch.peeled", "batch:early", json!({ "task_id": "task-early-0" }), early_ts + 10);
    emit(
        "flywheel.batch.submitted",
        "batch:early",
        json!({ "submitted_cls": [1, 2, 3, 4], "verify_ms": 30_000 }),
        early_ts + 11,
    );

    // High-volume unrelated event noise (250 events >> max_store_event_scan = 13).
    let mid_ts = BASE_NOW_MS - 14 * HOUR_MS;
    for i in 0..250 {
        emit(
            "noise.heartbeat",
            &format!("agent:worker-{i}"),
            json!({ "body": "x".repeat(128), "tick": i }),
            mid_ts + i,
        );
    }

    // Late in the 24h window: 8 resumed re-dispatches + 1 batch of 1 submitted change.
    // Total matched in-window events = 2 + 1 + 1 + 8 + 1 = 13.
    let late_ts = BASE_NOW_MS - 2 * HOUR_MS;
    for i in 0..8 {
        emit(
            "task.dispatched",
            &format!("node:task-late-{i}"),
            json!({ "task_id": format!("task-late-{i}"), "round": 2, "attempt": 1, "resumed": true }),
            late_ts + i,
        );
    }
    emit(
        "flywheel.batch.submitted",
        "batch:late",
        json!({ "submitted_cls": [5], "verify_ms": 40_000 }),
        late_ts + 20,
    );

    // Post-window events (`created_at > BASE_NOW_MS`) must be excluded and must not flip truncation.
    let future_ts = BASE_NOW_MS + HOUR_MS;
    for i in 0..3 {
        emit(
            "task.dispatched",
            &format!("node:task-future-{i}"),
            json!({ "task_id": format!("task-future-{i}"), "round": 2, "attempt": 2, "resumed": false }),
            future_ts + i,
        );
    }
    emit("flywheel.batch.peeled", "batch:future", json!({ "task_id": "task-future-0" }), future_ts + 10);

    let desc_of = |rep: &impromptu_flywheel::HealthReport, id: &str| -> String {
        rep.metrics
            .iter()
            .find(|m| m.id == id)
            .and_then(|m| m.description.clone())
            .unwrap_or_default()
    };

    // Exact matched-event budget (13) with 250+ noise events: must see full 24h window, 0 truncation.
    let exact_opts = CycleTimeAuditOptions {
        now_ms: Some(BASE_NOW_MS),
        max_store_event_scan: 13,
        ..Default::default()
    };
    let rep = evaluate_cycle_time_health(&store, None, &exact_opts).expect("exact eval");
    assert_eq!(metric_val(&rep, "cold_redispatch_ratio_pct"), Some(20.0));
    assert_eq!(metric_val(&rep, "merge_train_peel_rate_pct"), Some(20.0));
    assert!(
        !desc_of(&rep, "cold_redispatch_ratio_pct").contains("event scan capped"),
        "unexpected cap note on exact boundary: {}",
        desc_of(&rep, "cold_redispatch_ratio_pct")
    );
    assert!(
        !desc_of(&rep, "merge_train_peel_rate_pct").contains("event scan capped"),
        "unexpected cap note on exact boundary: {}",
        desc_of(&rep, "merge_train_peel_rate_pct")
    );
    assert_eq!(
        spy.bulk_events_since.load(Ordering::SeqCst),
        0,
        "collect_from_store_api must not stream unfiltered EventsSince pages"
    );
    let queries = spy.events_query_calls.lock().expect("lock").clone();
    assert!(!queries.is_empty(), "expected server-side filtered EventsQuery calls");
    for q in &queries {
        assert!(q.omit_payload_body, "EventsQuery must set omit_payload_body=true");
        assert!(!q.any_of.is_empty(), "EventsQuery must filter relevant event kinds");
        assert_eq!(q.min_created_at, Some(BASE_NOW_MS - 24 * HOUR_MS));
        assert_eq!(q.max_created_at, Some(BASE_NOW_MS));
    }

    // Tighter matched-event budget (10 < 13 matched): must mark event scan capped on both metrics.
    let capped_opts = CycleTimeAuditOptions {
        now_ms: Some(BASE_NOW_MS),
        max_store_event_scan: 10,
        ..Default::default()
    };
    let capped_rep = evaluate_cycle_time_health(&store, None, &capped_opts).expect("capped eval");
    assert!(
        desc_of(&capped_rep, "cold_redispatch_ratio_pct").contains("event scan capped"),
        "expected cap note on cold_redispatch_ratio_pct: {}",
        desc_of(&capped_rep, "cold_redispatch_ratio_pct")
    );
    assert!(
        desc_of(&capped_rep, "merge_train_peel_rate_pct").contains("event scan capped"),
        "expected cap note on merge_train_peel_rate_pct: {}",
        desc_of(&capped_rep, "merge_train_peel_rate_pct")
    );
}

#[test]
fn cycle_time_store_api_anchors_seek_to_pruned_seq_floor() {
    use impromptu_store::{StoreEvent, StoreRead, StoreReadResult};
    use std::sync::Mutex;

    const SEQ_OFFSET: u64 = 2_499_900;

    struct PrunedSeqBackend {
        inner: MemoryBackend,
        probes: Mutex<Vec<u64>>,
    }

    impl PrunedSeqBackend {
        fn shift_up(mut ev: StoreEvent) -> StoreEvent {
            ev.seq = ev.seq.saturating_add(SEQ_OFFSET);
            ev
        }
    }

    impl StoreBackend for PrunedSeqBackend {
        fn ensure_table(&self, schema: &impromptu_store::TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn commit(
            &self,
            pre: &[impromptu_store::Precondition],
            ops: &[impromptu_store::CommitOp],
        ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
            self.inner.commit(pre, ops)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            match req {
                StoreRead::HeadSeq => match self.inner.read(StoreRead::HeadSeq)? {
                    StoreReadResult::HeadSeq(h) => Ok(StoreReadResult::HeadSeq(
                        if h == 0 { 0 } else { h.saturating_add(SEQ_OFFSET) },
                    )),
                    other => Ok(other),
                },
                StoreRead::EventsSince { since_seq, limit } => {
                    self.probes.lock().expect("lock").push(since_seq);
                    let raw_since = since_seq.saturating_sub(SEQ_OFFSET);
                    match self.inner.read(StoreRead::EventsSince {
                        since_seq: raw_since,
                        limit,
                    })? {
                        StoreReadResult::Events(evs) => Ok(StoreReadResult::Events(
                            evs.into_iter().map(Self::shift_up).collect(),
                        )),
                        other => Ok(other),
                    }
                }
                StoreRead::EventsQuery { mut query } => {
                    query.since_seq = query.since_seq.saturating_sub(SEQ_OFFSET);
                    query.max_seq = query.max_seq.map(|m| m.saturating_sub(SEQ_OFFSET));
                    match self.inner.read(StoreRead::EventsQuery { query })? {
                        StoreReadResult::Events(evs) => Ok(StoreReadResult::Events(
                            evs.into_iter().map(Self::shift_up).collect(),
                        )),
                        other => Ok(other),
                    }
                }
                other => self.inner.read(other),
            }
        }
        fn try_read_table_spec(
            &self,
            spec: &impromptu_store::TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, handles: &[impromptu_store::Handle]) -> impromptu_store::StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    let clock_val = Arc::new(AtomicI64::new(BASE_NOW_MS - 48 * HOUR_MS));
    let clock_fn = {
        let c = Arc::clone(&clock_val);
        Arc::new(move || c.load(Ordering::SeqCst))
    };
    let backend = Arc::new(PrunedSeqBackend {
        inner: MemoryBackend::new().with_clock(clock_fn),
        probes: Mutex::new(Vec::new()),
    });
    let store = Store::from_backend_unhooked(backend.clone());
    let caller = Caller::human("alice").expect("caller");

    let emit = |kind: &str, target: &str, payload: Value, ts: i64| {
        clock_val.store(ts, Ordering::SeqCst);
        store
            .emit_event(&caller, kind, target, Some(payload))
            .expect("emit");
    };

    // 40 older surviving events before the 24h window.
    for i in 0..40 {
        emit(
            "noise.old",
            &format!("agent:old-{i}"),
            json!({ "i": i }),
            BASE_NOW_MS - 36 * HOUR_MS + i * 1_000,
        );
    }
    // 10 in-window re-dispatches: 2 fresh, 8 resumed (20% cold).
    let in_ts = BASE_NOW_MS - 3 * HOUR_MS;
    for i in 0..2 {
        emit(
            "task.dispatched",
            &format!("node:pruned-fresh-{i}"),
            json!({ "task_id": format!("pruned-fresh-{i}"), "round": 2, "attempt": 2, "resumed": false }),
            in_ts + i * 1_000,
        );
    }
    for i in 0..8 {
        emit(
            "task.dispatched",
            &format!("node:pruned-resumed-{i}"),
            json!({ "task_id": format!("pruned-resumed-{i}"), "round": 2, "attempt": 1, "resumed": true }),
            in_ts + (10 + i) * 1_000,
        );
    }

    let opts = CycleTimeAuditOptions {
        now_ms: Some(BASE_NOW_MS),
        ..Default::default()
    };
    let rep = evaluate_cycle_time_health(&store, None, &opts).expect("pruned eval");
    assert_eq!(metric_val(&rep, "cold_redispatch_ratio_pct"), Some(20.0));
    let probes = backend.probes.lock().expect("lock").clone();
    assert!(
        probes.len() <= 12,
        "seek should anchor to pruned floor instead of bisecting 0..2.5M (saw {} probes: {probes:?})",
        probes.len()
    );
    let below_floor: Vec<u64> = probes
        .iter()
        .copied()
        .filter(|&seq| seq > 0 && seq < SEQ_OFFSET)
        .collect();
    assert!(
        below_floor.is_empty(),
        "binary seek should never probe pruned seq gap below floor {SEQ_OFFSET}: {below_floor:?}"
    );
}

#[test]
fn w4_3a_normal_deps_and_tape_rpc_trace_window_and_absent_table() {
    // 1. Structural dependency gate: normal `[dependencies]` in `packages/flywheel/Cargo.toml`
    //    must exclude `rusqlite`, `tokio-tungstenite`, and `futures-util`.
    let manifest = include_str!("../Cargo.toml");
    let mut in_normal_deps = false;
    for raw in manifest.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') {
            in_normal_deps = line == "[dependencies]";
            continue;
        }
        if !in_normal_deps || line.is_empty() {
            continue;
        }
        let key = line.split(['=', '.']).next().unwrap_or("").trim();
        assert!(
            !matches!(
                key,
                "rusqlite" | "tokio-tungstenite" | "tungstenite" | "futures-util"
            ),
            "forbidden normal dependency '{key}' in packages/flywheel/Cargo.toml"
        );
    }

    // 2. Corrupt/unreadable `traces.db` fails open cleanly over `tape/*` JSON-RPC (no panic, Pass).
    let dir = tempdir().expect("tempdir");
    let store_db = dir.path().join("store.db");
    let traces_db = dir.path().join("traces.db");
    use impromptu_store::{StoreOpener, StoreTarget};
    drop(
        impromptu_store::RpcStoreOpener::default()
            .open(&StoreTarget::Sqlite(store_db.clone()))
            .expect("open store"),
    );

    fs::write(&traces_db, b"not-a-sqlite-database").expect("write corrupt traces");

    let base_opts = CycleTimeAuditOptions {
        now_ms: Some(BASE_NOW_MS),
        max_trace_seq_window: 2,
        min_shell_samples: 1,
        min_verifier_samples: 1,
        ..Default::default()
    };
    let bad_rep = evaluate_cycle_time_sqlite_path(&store_db, &impromptu_store::tools::DefaultPluginStoreHost, &base_opts).expect("corrupt rep");
    assert_eq!(bad_rep.status, HealthStatus::Pass);
    assert_eq!(metric_val(&bad_rep, "verifier_shell_wall_share_pct"), None);
    let desc = bad_rep.description.as_deref().unwrap_or("");
    assert!(
        desc.contains("traces.db unavailable"),
        "unexpected report description: {desc}"
    );
    fs::remove_file(&traces_db).expect("remove corrupt traces");

    // 3. `max_trace_seq_window = 2` scans only the trailing `(latest_seq - 2)..=latest_seq` rows
    //    via `tape/latest_seq` + `tape/since_seq` (excluding earlier call `old`).
    let tr = Connection::open(&traces_db).expect("open traces");
    tr.execute_batch(
        "CREATE TABLE agent_traces (seq INTEGER PRIMARY KEY, agent_id TEXT NOT NULL, turn INTEGER NOT NULL, step INTEGER NOT NULL, kind TEXT NOT NULL, payload TEXT NOT NULL, created_at INTEGER NOT NULL);",
    )
    .expect("agent_traces schema");
    let ts = BASE_NOW_MS - HOUR_MS;
    for (seq, id, cmd, ms) in [
        (1i64, "old", "bash tools/verify/doctor.sh --strict", 90_000i64),
        (3i64, "new", "bash tools/verify/pre_push_audit.sh --changed-only", 40_000i64),
    ] {
        let call_p = json!({
            "id": id,
            "name": "run_shell_command",
            "args": { "command": cmd },
        })
        .to_string();
        let done_p = json!({
            "id": id,
            "name": "run_shell_command",
            "ok": true,
            "ms": ms,
        })
        .to_string();
        tr.execute(
            "INSERT INTO agent_traces VALUES (?1, 'w1', 1, 1, 'tool.call', ?2, ?3)",
            params![seq, call_p, ts],
        )
        .expect("ins call");
        tr.execute(
            "INSERT INTO agent_traces VALUES (?1, 'w1', 1, 1, 'tool.done', ?2, ?3)",
            params![seq + 1, done_p, ts + ms],
        )
        .expect("ins done");
    }
    drop(tr);

    let win_rep = evaluate_cycle_time_sqlite_path(&store_db, &impromptu_store::tools::DefaultPluginStoreHost, &base_opts).expect("windowed rep");
    assert_eq!(metric_val(&win_rep, "verifier_shell_wall_share_pct"), Some(100.0));
    assert_eq!(
        metric_val(&win_rep, "doctor_wall_p90_secs"),
        None,
        "old doctor call must be outside max_trace_seq_window"
    );
    assert_eq!(metric_val(&win_rep, "pre_push_audit_wall_p90_secs"), Some(40.0));
}

#[test]
fn tape_rpc_readonly_query_never_creates_or_truncates_trajectory_jsonl() {
    const CHILD_ENV: &str = "IMP_TEST_TAPE_RO_NO_JSONL_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        let exe = std::env::current_exe().expect("current_exe");
        // (a) Clean `IMP_STATE_DIR` with no `trajectories/`: must create zero files/dirs.
        let clean_state = tempdir().expect("clean state");
        let out_clean = std::process::Command::new(&exe)
            .args([
                "--exact",
                "tape_rpc_readonly_query_never_creates_or_truncates_trajectory_jsonl",
                "--nocapture",
            ])
            .env(CHILD_ENV, "clean")
            .env("IMP_STATE_DIR", clean_state.path())
            .env_remove("IMP_TAPE_PATH")
            .env_remove("IMP_TAPE_SESSION")
            .output()
            .expect("spawn clean child");
        assert!(
            out_clean.status.success(),
            "clean child failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out_clean.stdout),
            String::from_utf8_lossy(&out_clean.stderr),
        );
        assert!(
            !clean_state.path().join("trajectories").exists(),
            "read-only tape/* query must never create trajectories/ under IMP_STATE_DIR"
        );

        // (b) `IMP_TAPE_SESSION=victim` with a pre-existing today/yesterday/tomorrow sentinel
        //     `victim.jsonl` (timezone-independent): must never truncate or add `.jsonl` files.
        let sess_state = tempdir().expect("sess state");
        let sentinel = "{\"sentinel\":\"keep-intact\"}\n";
        let traj_root = sess_state.path().join("trajectories");
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("epoch")
            .as_secs() as i64;
        let mut sentinel_files = Vec::new();
        for delta_days in [-1i64, 0, 1] {
            let day = epoch_secs_to_ymd(now_secs + delta_days * 86_400);
            let day_dir = traj_root.join(day);
            fs::create_dir_all(&day_dir).expect("mkdir day");
            let f = day_dir.join("victim.jsonl");
            fs::write(&f, sentinel).expect("write sentinel");
            sentinel_files.push(f);
        }
        for (mode, extra_k, extra_v) in [
            ("session", "IMP_TAPE_SESSION", "victim"),
            ("resume", "IMP_TAPE_RESUME", "victim"),
        ] {
            let out_sess = std::process::Command::new(&exe)
                .args([
                    "--exact",
                    "tape_rpc_readonly_query_never_creates_or_truncates_trajectory_jsonl",
                    "--nocapture",
                ])
                .env(CHILD_ENV, mode)
                .env("IMP_STATE_DIR", sess_state.path())
                .env(extra_k, extra_v)
                .env_remove("IMP_TAPE_PATH")
                .output()
                .expect("spawn session child");
            assert!(
                out_sess.status.success(),
                "{mode} child failed:\nstdout={}\nstderr={}",
                String::from_utf8_lossy(&out_sess.stdout),
                String::from_utf8_lossy(&out_sess.stderr),
            );
        }
        for f in &sentinel_files {
            assert_eq!(
                fs::read_to_string(f).expect("read sentinel"),
                sentinel,
                "read-only tape/* query truncated existing trajectory {}",
                f.display()
            );
            let entries: Vec<_> = fs::read_dir(f.parent().unwrap())
                .expect("read_dir")
                .filter_map(Result::ok)
                .map(|e| e.file_name())
                .collect();
            assert_eq!(
                entries,
                vec![std::ffi::OsString::from("victim.jsonl")],
                "unexpected trajectory files created: {entries:?}"
            );
        }
        return;
    }

    // Child: run `evaluate_cycle_time_sqlite_path` over a populated `traces.db` (including
    // pre-window rows + non-shell tool noise) and assert exact shell metrics.
    use impromptu_store::{RpcStoreOpener, StoreOpener, StoreTarget};
    let dir = tempdir().expect("tempdir");
    let store_db = dir.path().join("store.db");
    let traces_db = dir.path().join("traces.db");
    drop(
        RpcStoreOpener::default()
            .open(&StoreTarget::Sqlite(store_db.clone()))
            .expect("open store"),
    );
    let tr = Connection::open(&traces_db).expect("open traces");
    tr.execute_batch(
        "CREATE TABLE agent_traces (seq INTEGER PRIMARY KEY AUTOINCREMENT, agent_id TEXT NOT NULL, turn INTEGER NOT NULL, step INTEGER NOT NULL, kind TEXT NOT NULL, payload TEXT NOT NULL, created_at INTEGER NOT NULL);",
    )
    .expect("schema");
    // Pre-window shell row (48h before BASE_NOW_MS) must be skipped by binary seek.
    let old_ts = BASE_NOW_MS - 48 * HOUR_MS;
    for (kind, payload, ts) in [
        (
            "tool.call",
            json!({"id":"pre","name":"run_shell_command","args":{"command":"tools/verify/doctor.sh"}}),
            old_ts,
        ),
        (
            "tool.done",
            json!({"id":"pre","name":"run_shell_command","ms":99_000}),
            old_ts + 99_000,
        ),
    ] {
        tr.execute(
            "INSERT INTO agent_traces (agent_id, turn, step, kind, payload, created_at) VALUES ('w1', 1, 1, ?1, ?2, ?3)",
            params![kind, payload.to_string(), ts],
        )
        .expect("ins pre");
    }
    // In-window non-shell `read_file` noise + 1 real `doctor.sh` shell call.
    let in_ts = BASE_NOW_MS - HOUR_MS;
    for i in 0..8 {
        tr.execute(
            "INSERT INTO agent_traces (agent_id, turn, step, kind, payload, created_at) VALUES ('w1', 1, 1, 'tool.call', ?1, ?2)",
            params![json!({"id":format!("rf-{i}"),"name":"read_file"}).to_string(), in_ts + i],
        )
        .expect("ins noise");
    }
    tr.execute(
        "INSERT INTO agent_traces (agent_id, turn, step, kind, payload, created_at) VALUES ('w1', 1, 1, 'tool.call', ?1, ?2)",
        params![
            json!({"id":"live","name":"run_shell_command","args":{"command":"./tools/verify/doctor.sh --strict"}}).to_string(),
            in_ts + 100
        ],
    )
    .expect("ins call");
    tr.execute(
        "INSERT INTO agent_traces (agent_id, turn, step, kind, payload, created_at) VALUES ('w1', 1, 1, 'tool.done', ?1, ?2)",
        params![
            json!({"id":"live","name":"run_shell_command","ms":25_000}).to_string(),
            in_ts + 25_100
        ],
    )
    .expect("ins done");
    drop(tr);

    let rep = evaluate_cycle_time_sqlite_path(&store_db, &impromptu_store::tools::DefaultPluginStoreHost,
        &CycleTimeAuditOptions {
            now_ms: Some(BASE_NOW_MS),
            min_shell_samples: 1,
            min_verifier_samples: 1,
            ..Default::default()
        },
    )
    .expect("eval");
    assert_eq!(metric_val(&rep, "doctor_wall_p90_secs"), Some(25.0));
    assert_eq!(metric_val(&rep, "verifier_shell_wall_share_pct"), Some(100.0));
}

fn epoch_secs_to_ymd(secs: i64) -> String {
    // Howard Hinnant civil-from-days algorithm (UTC YYYY-MM-DD).
    let z = secs.div_euclid(86_400) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

#[test]
fn ui_latency_prepaint_blocking_excludes_canonical_css_bundles_only() {
    use impromptu_flywheel::ui_latency_health::classify_render_blocking_resources;

    let opts = UiLatencyAuditOptions::default();
    let empty_fps = BTreeMap::new();
    let hash_a = "416736f9968e13a1";
    let hash_b = "64f62f2c0d73a075";
    let hash_c = "fddd8944e4bba803";
    let hash_d = "0123456789abcdef";

    // 1. Direct classifier: canonical <head> CSS bundles (core + extra + <=2 distinct 1P plugins,
    //    including base_path prefix and style.bundle.css alias) are excluded when initiator == link.
    let canonical_4 = [
        (format!("/imp/assets/{hash_a}/ui/bundle.css"), "link"),
        (format!("/imp/assets/{hash_a}/ui/components-extra.css"), "link"),
        (format!("/imp/plugin-assets/workbench/{hash_b}/ui/bundle.css"), "link"),
        (format!("/imp/plugin-assets/swarm/{hash_c}/ui/style.bundle.css"), "link"),
    ];
    let canonical_refs: Vec<(&str, &str)> = canonical_4
        .iter()
        .map(|(p, t)| (p.as_str(), *t))
        .collect();
    let (canon_n, unexpected) = classify_render_blocking_resources(&canonical_refs);
    assert_eq!(canon_n, 4);
    assert!(unexpected.is_empty(), "unexpected={unexpected:?}");

    // 2. Non-link initiator, duplicate core bundle, 3rd plugin bundle, unbundled CSS, lazy CSS,
    //    sandboxed <cap> path, bad sha16, and traversal segments all fail closed as unexpected.
    let bad_entries = [
        (format!("/assets/{hash_a}/ui/bundle.css"), "link"),
        (format!("/assets/{hash_a}/ui/bundle.css"), "link"), // duplicate core
        (format!("/plugin-assets/workbench/{hash_b}/ui/bundle.css"), "link"),
        (format!("/plugin-assets/swarm/{hash_c}/ui/bundle.css"), "link"),
        (format!("/plugin-assets/tasks/{hash_d}/ui/bundle.css"), "link"), // 3rd plugin
        (format!("/assets/{hash_a}/ui/bundle.css"), "script"), // wrong initiator
        (format!("/assets/{hash_a}/ui/theme.css"), "link"), // unbundled CSS
        (format!("/assets/{hash_a}/ui/components/diff_view.css"), "link"), // lazy CSS
        (
            format!("/plugin-assets/demo/{hash_d}/0123456789abcdef0123456789abcdef/ui/bundle.css"),
            "link",
        ), // sandboxed <cap>
        ("/assets/NOTHEX1234567890/ui/bundle.css".to_string(), "link"), // invalid sha16
        (format!("/../assets/{hash_a}/ui/bundle.css"), "link"), // traversal prefix
        (format!("https://other.example/assets/{hash_a}/ui/bundle.css"), "link"), // cross-origin
    ];
    let bad_refs: Vec<(&str, &str)> = bad_entries
        .iter()
        .map(|(p, t)| (p.as_str(), *t))
        .collect();
    let (bad_canon, bad_unexpected) = classify_render_blocking_resources(&bad_refs);
    assert_eq!(bad_canon, 3);
    assert_eq!(bad_unexpected.len(), 9, "bad_unexpected={bad_unexpected:?}");
    assert!(bad_unexpected
        .iter()
        .any(|u| u.contains("/plugin-assets/tasks/")));
    assert!(bad_unexpected.iter().any(|u| u.contains("/ui/theme.css")));
    assert!(bad_unexpected
        .iter()
        .any(|u| u.contains("/ui/components/diff_view.css")));

    // 3. Live-equivalent 3 canonical CSS bundles (both explicit critical_css_bundles and legacy
    //    probe.json replay with critical_css_bundles: None) pass EFF-UI-04 with count == 0.
    let mut live_probe = make_probe(60.0, 40.0, 0);
    live_probe.cold_loads[0].render_blocking_resources = 3;
    live_probe.cold_loads[0].critical_css_bundles = Some(3);
    live_probe.warm_loads[0].render_blocking_resources = 3;
    live_probe.warm_loads[0].critical_css_bundles = Some(3);
    let rep = evaluate_ui_latency_probe(&live_probe, None, &opts, &empty_fps);
    assert_eq!(rep.status, HealthStatus::Pass, "violations={:?}", rep.violations);
    assert_eq!(metric_val(&rep, "pre_paint_blocking_count"), Some(0.0));
    let m_desc = rep
        .metrics
        .iter()
        .find(|m| m.id == "pre_paint_blocking_count")
        .and_then(|m| m.description.as_deref())
        .unwrap_or("");
    assert!(
        m_desc.contains("3 canonical zero-FOUC CSS bundle(s) excluded"),
        "expected canonical exclusion note in description, got: {m_desc}"
    );

    // Legacy probe.json replay (critical_css_bundles absent, blocking_urls holds 3 canonical rb:).
    let mut legacy_probe = make_probe(60.0, 40.0, 0);
    legacy_probe.cold_loads[0].render_blocking_resources = 3;
    legacy_probe.cold_loads[0].blocking_urls = vec![
        format!("rb:/assets/{hash_a}/ui/bundle.css"),
        format!("rb:/plugin-assets/swarm/{hash_c}/ui/bundle.css"),
        format!("rb:/plugin-assets/workbench/{hash_b}/ui/bundle.css"),
    ];
    let legacy_rep = evaluate_ui_latency_probe(&legacy_probe, None, &opts, &empty_fps);
    assert_eq!(
        legacy_rep.status,
        HealthStatus::Pass,
        "legacy canonical replay must pass: {:?}",
        legacy_rep.violations
    );
    assert_eq!(metric_val(&legacy_rep, "pre_paint_blocking_count"), Some(0.0));

    // 4. Legacy replay with 3 canonical + 1 excess plugin bundle catches the excess (count == 1)
    //    and reports only the unexpected URL in sample.
    let mut excess_probe = make_probe(60.0, 40.0, 0);
    excess_probe.cold_loads[0].render_blocking_resources = 4;
    excess_probe.cold_loads[0].blocking_urls = vec![
        format!("rb:/assets/{hash_a}/ui/bundle.css"),
        format!("rb:/plugin-assets/workbench/{hash_b}/ui/bundle.css"),
        format!("rb:/plugin-assets/swarm/{hash_c}/ui/bundle.css"),
        format!("rb:/plugin-assets/tasks/{hash_d}/ui/bundle.css"),
    ];
    let excess_rep = evaluate_ui_latency_probe(&excess_probe, None, &opts, &empty_fps);
    assert_eq!(excess_rep.status, HealthStatus::Warn);
    assert_eq!(metric_val(&excess_rep, "pre_paint_blocking_count"), Some(1.0));
    let excess_v = excess_rep
        .violations
        .iter()
        .find(|v| v.gate_id == RULE_UI_PREPAINT_BLOCK)
        .expect("EFF-UI-04 violation on excess plugin CSS");
    assert!(
        excess_v.detail.contains("/plugin-assets/tasks/"),
        "expected tasks bundle in detail: {}",
        excess_v.detail
    );
    assert!(
        !excess_v.detail.contains("/plugin-assets/workbench/"),
        "canonical workbench bundle must not appear in violation sample: {}",
        excess_v.detail
    );

    // 5. Explicit critical_css_bundles: Some(0) (e.g. non-link script initiator) is never excused
    //    even if blocking_urls looks like a CSS bundle path; and empty blocking_urls fails closed.
    let mut script_probe = make_probe(60.0, 40.0, 0);
    script_probe.cold_loads[0].render_blocking_resources = 1;
    script_probe.cold_loads[0].critical_css_bundles = Some(0);
    script_probe.cold_loads[0].blocking_urls =
        vec![format!("rb:/assets/{hash_a}/ui/bundle.css")];
    let script_rep = evaluate_ui_latency_probe(&script_probe, None, &opts, &empty_fps);
    assert_eq!(metric_val(&script_rep, "pre_paint_blocking_count"), Some(1.0));
    assert!(script_rep
        .violations
        .iter()
        .any(|v| v.gate_id == RULE_UI_PREPAINT_BLOCK));

    let mut opaque_probe = make_probe(60.0, 40.0, 0);
    opaque_probe.cold_loads[0].render_blocking_resources = 2;
    let opaque_rep = evaluate_ui_latency_probe(&opaque_probe, None, &opts, &empty_fps);
    assert_eq!(metric_val(&opaque_rep, "pre_paint_blocking_count"), Some(2.0));
    assert!(opaque_rep
        .violations
        .iter()
        .any(|v| v.gate_id == RULE_UI_PREPAINT_BLOCK));

    // 6. Canonical CSS bundles + pre-paint /api/* await still triggers EFF-UI-04 (count == 1).
    let mut api_probe = make_probe(60.0, 40.0, 1);
    api_probe.cold_loads[0].render_blocking_resources = 3;
    api_probe.cold_loads[0].critical_css_bundles = Some(3);
    api_probe.cold_loads[0].blocking_urls = vec!["api:/api/feed".to_string()];
    let api_rep = evaluate_ui_latency_probe(&api_probe, None, &opts, &empty_fps);
    assert_eq!(metric_val(&api_rep, "pre_paint_blocking_count"), Some(1.0));
    let api_v = api_rep
        .violations
        .iter()
        .find(|v| v.gate_id == RULE_UI_PREPAINT_BLOCK)
        .expect("EFF-UI-04 violation on pre-paint /api/feed await");
    assert!(api_v.detail.contains("api:/api/feed"), "detail={}", api_v.detail);
}

#[tokio::test]
async fn ui_latency_cdp_live_probe_classifies_canonical_css_vs_blocking_script() {
    let app = Router::new()
        .route(
            "/readyz",
            get(|| async { Json(json!({ "ok": true, "ui_version": "0.0.99", "boot_id": "b-99" })) }),
        )
        .route(
            "/",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    "<!doctype html><html><head>\
                     <link rel=\"stylesheet\" href=\"/assets/416736f9968e13a1/ui/bundle.css\">\
                     <link rel=\"stylesheet\" href=\"/plugin-assets/workbench/64f62f2c0d73a075/ui/bundle.css\">\
                     <link rel=\"stylesheet\" href=\"/plugin-assets/swarm/fddd8944e4bba803/ui/bundle.css\">\
                     </head><body>\
                     <div id=\"imp-root\"><nav class=\"imp-wb-nav\"></nav><div class=\"imp-wb-topbar\">ok</div><button data-slot-id=\"chat\">Chat</button><div data-widget=\"swarm.feed\"><imp-message>ok</imp-message></div></div>\
                     <script>window.__impWorkbench = {};</script>\
                     </body></html>",
                )
            }),
        )
        .route(
            "/assets/416736f9968e13a1/ui/bundle.css",
            get(|| async { ([(header::CONTENT_TYPE, "text/css")], "body{margin:0}") }),
        )
        .route(
            "/plugin-assets/workbench/64f62f2c0d73a075/ui/bundle.css",
            get(|| async { ([(header::CONTENT_TYPE, "text/css")], ".imp-wb-topbar{display:flex}") }),
        )
        .route(
            "/plugin-assets/swarm/fddd8944e4bba803/ui/bundle.css",
            get(|| async { ([(header::CONTENT_TYPE, "text/css")], ".imp-wb-nav{display:block}") }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let opts = UiLatencyAuditOptions {
        warm_load_samples: 1,
        views: vec!["chat".to_string()],
        timeout_secs: 20,
        ..Default::default()
    };
    let probe = run_ui_latency_probe(&format!("http://{addr}"), &opts)
        .await
        .expect("probe");
    server.abort();
    let _ = server.await;

    if !probe.cdp_available || probe.probe_error.is_some() {
        // Hermetic fallback in Chromium-less sandboxes (covered by unit test above).
        return;
    }
    assert!(!probe.cold_loads.is_empty(), "expected cold load sample");
    let cold = &probe.cold_loads[0];
    assert_eq!(cold.render_blocking_resources, 3, "raw rb count must stay truthful: {cold:?}");
    assert_eq!(cold.critical_css_bundles, Some(3), "expected 3 canonical CSS bundles: {cold:?}");
    assert!(cold.blocking_urls.is_empty(), "unexpected blocking_urls: {:?}", cold.blocking_urls);

    let rep = evaluate_ui_latency_probe(&probe, None, &opts, &BTreeMap::new());
    assert_eq!(metric_val(&rep, "pre_paint_blocking_count"), Some(0.0));
    assert!(
        !rep.violations.iter().any(|v| v.gate_id == RULE_UI_PREPAINT_BLOCK),
        "EFF-UI-04 must not fire on 3 canonical CSS bundles: {:?}",
        rep.violations
    );

    // Now serve an unexpected synchronous <script> in <head> and verify EFF-UI-04 catches it.
    let bad_app = Router::new()
        .route(
            "/readyz",
            get(|| async { Json(json!({ "ok": true, "ui_version": "0.0.99", "boot_id": "b-99" })) }),
        )
        .route(
            "/",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    "<!doctype html><html><head>\
                     <link rel=\"stylesheet\" href=\"/assets/416736f9968e13a1/ui/bundle.css\">\
                     <script src=\"/assets/416736f9968e13a1/ui/blocking.js\"></script>\
                     </head><body>\
                     <div id=\"imp-root\"><nav class=\"imp-wb-nav\"></nav><div class=\"imp-wb-topbar\">ok</div><button data-slot-id=\"chat\">Chat</button><div data-widget=\"swarm.feed\"><imp-message>ok</imp-message></div></div>\
                     <script>window.__impWorkbench = {};</script>\
                     </body></html>",
                )
            }),
        )
        .route(
            "/assets/416736f9968e13a1/ui/bundle.css",
            get(|| async { ([(header::CONTENT_TYPE, "text/css")], "body{margin:0}") }),
        )
        .route(
            "/assets/416736f9968e13a1/ui/blocking.js",
            get(|| async { ([(header::CONTENT_TYPE, "text/javascript")], "window.__rb = 1;") }),
        );
    let bad_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let bad_addr = bad_listener.local_addr().expect("addr");
    let bad_server = tokio::spawn(async move {
        let _ = axum::serve(bad_listener, bad_app).await;
    });
    let bad_probe = run_ui_latency_probe(&format!("http://{bad_addr}"), &opts)
        .await
        .expect("bad probe");
    bad_server.abort();
    let _ = bad_server.await;

    assert!(!bad_probe.cold_loads.is_empty());
    let bad_cold = &bad_probe.cold_loads[0];
    assert_eq!(bad_cold.render_blocking_resources, 2, "{bad_cold:?}");
    assert_eq!(bad_cold.critical_css_bundles, Some(1), "{bad_cold:?}");
    assert_eq!(
        bad_cold.blocking_urls,
        vec!["rb:/assets/416736f9968e13a1/ui/blocking.js".to_string()]
    );
    let bad_rep = evaluate_ui_latency_probe(&bad_probe, None, &opts, &BTreeMap::new());
    assert_eq!(metric_val(&bad_rep, "pre_paint_blocking_count"), Some(1.0));
    assert!(bad_rep
        .violations
        .iter()
        .any(|v| v.gate_id == RULE_UI_PREPAINT_BLOCK
            && v.detail.contains("rb:/assets/416736f9968e13a1/ui/blocking.js")));
}

fn write_test_traces_db(path: &Path, rows: &[(&str, &str, u64, i64)], mtime_ms: i64) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir traces parent");
    }
    let conn = Connection::open(path).expect("open traces.db");
    conn.execute_batch(
        "CREATE TABLE agent_traces (seq INTEGER PRIMARY KEY AUTOINCREMENT, agent_id TEXT NOT NULL DEFAULT 'w1', turn INTEGER NOT NULL DEFAULT 1, step INTEGER NOT NULL DEFAULT 1, kind TEXT NOT NULL, payload TEXT NOT NULL, created_at INTEGER NOT NULL);",
    )
    .expect("create agent_traces");
    for (id, cmd, ms, ts) in rows {
        let call_payload = json!({
            "id": id,
            "name": "run_shell_command",
            "args": { "command": cmd },
        });
        let done_payload = json!({
            "id": id,
            "name": "run_shell_command",
            "ms": ms,
        });
        conn.execute(
            "INSERT INTO agent_traces (kind, payload, created_at) VALUES (?1, ?2, ?3)",
            params!["tool.call", call_payload.to_string(), ts],
        )
        .expect("ins call");
        conn.execute(
            "INSERT INTO agent_traces (kind, payload, created_at) VALUES (?1, ?2, ?3)",
            params!["tool.done", done_payload.to_string(), ts + (*ms as i64)],
        )
        .expect("ins done");
    }
    drop(conn);
    set_path_mtime_ms(path, mtime_ms);
}

fn set_path_mtime_ms(path: &Path, mtime_ms: i64) {
    let ts = std::time::UNIX_EPOCH + Duration::from_millis(mtime_ms.max(0) as u64);
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open for mtime")
        .set_modified(ts)
        .expect("set_modified");
}

#[test]
fn cycle_time_remote_store_path_none_and_per_agent_traces_sidecars() {
    const GUARD: &str = "IMP_TEST_CYCLE_TIME_REMOTE_PATH_NONE_CHILD";
    const MARKER: &str = "CYCLE_TIME_REMOTE_PATH_NONE_OK";
    let remote_uri = "postgres://u:supersecretpw@127.0.0.1:5432/app?sslmode=require&token=tok123";

    if std::env::var_os(GUARD).is_none() {
        let state_tmp = tempdir().expect("state tempdir");
        let out = std::process::Command::new(std::env::current_exe().expect("current_exe"))
            .args([
                "--exact",
                "cycle_time_remote_store_path_none_and_per_agent_traces_sidecars",
                "--nocapture",
            ])
            .env(GUARD, "1")
            .env("IMP_STATE_DIR", state_tmp.path())
            .env(impromptu_store::STORE_BACKEND_ENV_TARGET, remote_uri)
            .env_remove("XML_OUTPUT_FILE")
            .env_remove("TESTBRIDGE_TEST_ONLY")
            .env_remove("TEST_SHARD_INDEX")
            .env_remove("TEST_TOTAL_SHARDS")
            .output()
            .expect("spawn re-exec test");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains(MARKER),
            "re-exec failed ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
            out.status
        );
        return;
    }

    struct DistributedPathNoneBackend {
        inner: MemoryBackend,
    }

    impl StoreBackend for DistributedPathNoneBackend {
        fn ensure_table(&self, schema: &impromptu_store::TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn commit(
            &self,
            pre: &[impromptu_store::Precondition],
            ops: &[impromptu_store::CommitOp],
        ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
            self.inner.commit(pre, ops)
        }
        fn read(
            &self,
            req: impromptu_store::StoreRead,
        ) -> Result<impromptu_store::StoreReadResult, String> {
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &impromptu_store::TableSpec,
            req: impromptu_store::StoreRead,
        ) -> Result<Option<impromptu_store::StoreReadResult>, String> {
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, handles: &[impromptu_store::Handle]) -> impromptu_store::StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
            self.inner.subscribe_all()
        }
        fn path(&self) -> Option<&Path> {
            None
        }
        fn is_distributed(&self) -> bool {
            true
        }
        fn open_sibling(&self, _filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
            Ok(None)
        }
    }

    let root_sidecar = resolve_store_sidecar_path(Path::new(remote_uri), "traces.db");
    let hash_dir = root_sidecar.parent().expect("hash dir");
    let hash = hash_dir.file_name().expect("hash").to_string_lossy().into_owned();
    let state_dir = hash_dir.parent().expect("remote-stores").parent().expect("state_dir");
    let agent_sidecar = state_dir
        .join("agents")
        .join("worker-1")
        .join("impromptu")
        .join("remote-stores")
        .join(&hash)
        .join("traces.db");

    write_test_traces_db(
        &root_sidecar,
        &[("call-1", "./tools/verify/doctor.sh --changed-only", 40_000, BASE_NOW_MS - 20 * MIN_MS)],
        BASE_NOW_MS - 15 * MIN_MS,
    );
    write_test_traces_db(
        &agent_sidecar,
        &[("call-1", "ls -la", 60_000, BASE_NOW_MS - 10 * MIN_MS)],
        BASE_NOW_MS - 5 * MIN_MS,
    );

    let store = Store::from_backend_unhooked(Arc::new(DistributedPathNoneBackend {
        inner: MemoryBackend::new(),
    }));
    let opts = CycleTimeAuditOptions {
        now_ms: Some(BASE_NOW_MS),
        min_shell_samples: 2,
        min_verifier_samples: 1,
        ..Default::default()
    };
    let rep = evaluate_cycle_time_health(&store, None, &opts).expect("remote path-none eval");
    assert_eq!(
        metric_val(&rep, "verifier_shell_wall_share_pct"),
        Some(40.0),
        "expected root + per-agent sidecars to combine (40s / 100s = 40%), rep={rep:?}"
    );
    assert_eq!(metric_val(&rep, "doctor_wall_p90_secs"), Some(40.0));
    let raw_json = serde_json::to_string(&rep).expect("serialize report");
    assert!(
        !raw_json.contains("supersecretpw") && !raw_json.contains("tok123"),
        "report must never leak IMP_STORE_TARGET credentials or query params: {raw_json}"
    );
    println!("{MARKER}");
}

struct FlexibleRemoteBackend {
    inner: MemoryBackend,
    path: Option<std::path::PathBuf>,
    distributed: bool,
    allow_sibling: bool,
    fail_meta_read: bool,
    fail_members_read: bool,
    traces_sibling_err: Option<String>,
    meta_reads: AtomicUsize,
    members_reads: AtomicUsize,
    traces_sibling_opens: AtomicUsize,
}

impl Default for FlexibleRemoteBackend {
    fn default() -> Self {
        Self {
            inner: MemoryBackend::new(),
            path: None,
            distributed: false,
            allow_sibling: false,
            fail_meta_read: false,
            fail_members_read: false,
            traces_sibling_err: None,
            meta_reads: AtomicUsize::new(0),
            members_reads: AtomicUsize::new(0),
            traces_sibling_opens: AtomicUsize::new(0),
        }
    }
}

impl FlexibleRemoteBackend {
    fn reset_counts(&self) {
        self.meta_reads.store(0, Ordering::SeqCst);
        self.members_reads.store(0, Ordering::SeqCst);
        self.traces_sibling_opens.store(0, Ordering::SeqCst);
    }
}

impl StoreBackend for FlexibleRemoteBackend {
    fn ensure_table(&self, schema: &impromptu_store::TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }
    fn ensure_table_spec(&self, spec: &impromptu_store::TableSpec) -> Result<(), String> {
        self.inner.ensure_table_spec(spec)
    }
    fn commit(
        &self,
        pre: &[impromptu_store::Precondition],
        ops: &[impromptu_store::CommitOp],
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        self.inner.commit(pre, ops)
    }
    fn read(
        &self,
        req: impromptu_store::StoreRead,
    ) -> Result<impromptu_store::StoreReadResult, String> {
        if let impromptu_store::StoreRead::Node { ref id } = req {
            if id == impromptu_store::policy::STORE_META_NODE_ID {
                self.meta_reads.fetch_add(1, Ordering::SeqCst);
                if self.fail_meta_read {
                    return Err("simulated store:meta read failure".to_string());
                }
            }
        }
        self.inner.read(req)
    }
    fn try_read_table_spec(
        &self,
        spec: &impromptu_store::TableSpec,
        req: impromptu_store::StoreRead,
    ) -> Result<Option<impromptu_store::StoreReadResult>, String> {
        if spec.name == "store_members" {
            self.members_reads.fetch_add(1, Ordering::SeqCst);
            if self.fail_members_read {
                return Err("simulated store_members read failure".to_string());
            }
        }
        self.inner.try_read_table_spec(spec, req)
    }
    fn subscribe(
        &self,
        handles: &[impromptu_store::Handle],
    ) -> impromptu_store::StoreSubscription {
        self.inner.subscribe(handles)
    }
    fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
        self.inner.subscribe_all()
    }
    fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
    fn is_distributed(&self) -> bool {
        self.distributed
    }
    fn open_sibling(&self, filename: &str) -> Result<Option<Arc<dyn StoreBackend>>, String> {
        if filename == "traces.db" {
            self.traces_sibling_opens.fetch_add(1, Ordering::SeqCst);
            if let Some(ref err) = self.traces_sibling_err {
                return Err(err.clone());
            }
        }
        if self.allow_sibling {
            self.inner.open_sibling(filename)
        } else {
            Ok(None)
        }
    }
}

#[test]
fn cycle_time_remote_traces_edge_cases_isolation_confinement_wal_caps_and_resilience() {
    use impromptu_flywheel::cycle_time_health::{
        evaluate_cycle_time_health_with_remote_traces, RemoteTraceDiscovery, RemoteTraceScanLimits,
    };

    let hash_for = |uri: &str| -> String {
        resolve_store_sidecar_path(Path::new(uri), "traces.db")
            .parent()
            .expect("hash dir")
            .file_name()
            .expect("hash name")
            .to_string_lossy()
            .into_owned()
    };

    let uri_a = "postgres://u:secret-pw-a@127.0.0.1:5432/db_a?token=tok-a";
    let uri_b = "postgres://u:secret-pw-b@127.0.0.1:5432/db_b?token=tok-b";
    let hash_a = hash_for(uri_a);
    let hash_b = hash_for(uri_b);
    assert_ne!(hash_a, hash_b);

    let state_dir = tempdir().expect("state_dir");
    let root_a = state_dir
        .path()
        .join("remote-stores")
        .join(&hash_a)
        .join("traces.db");
    let agent_w1_a = state_dir
        .path()
        .join("agents/w1/impromptu/remote-stores")
        .join(&hash_a)
        .join("traces.db");
    let agent_w2_b = state_dir
        .path()
        .join("agents/w2/impromptu/remote-stores")
        .join(&hash_b)
        .join("traces.db");

    let opts = CycleTimeAuditOptions {
        now_ms: Some(BASE_NOW_MS),
        min_shell_samples: 1,
        min_verifier_samples: 1,
        ..Default::default()
    };
    let since_ms = BASE_NOW_MS - 24 * HOUR_MS;

    // Populate root_a (40s doctor.sh) + agent_w1_a (60s ls -la, SAME call id "call-1")
    // + agent_w2_b (other hash, huge 500s doctor.sh that MUST be excluded).
    write_test_traces_db(
        &root_a,
        &[("call-1", "./tools/verify/doctor.sh --changed-only", 40_000, BASE_NOW_MS - 30 * MIN_MS)],
        BASE_NOW_MS - 20 * MIN_MS,
    );
    write_test_traces_db(
        &agent_w1_a,
        &[("call-1", "ls -la", 60_000, BASE_NOW_MS - 25 * MIN_MS)],
        BASE_NOW_MS - 10 * MIN_MS,
    );
    write_test_traces_db(
        &agent_w2_b,
        &[("call-b", "./tools/verify/doctor.sh --strict", 500_000, BASE_NOW_MS - 15 * MIN_MS)],
        BASE_NOW_MS - 5 * MIN_MS,
    );

    // Add symlinked agent directory AND symlinked traces.db file pointing outside state_dir:
    // both MUST be ignored.
    let outside = tempdir().expect("outside dir");
    let outside_agent_db = outside
        .path()
        .join("impromptu/remote-stores")
        .join(&hash_a)
        .join("traces.db");
    write_test_traces_db(
        &outside_agent_db,
        &[("sym-dir", "./tools/verify/doctor.sh --strict", 900_000, BASE_NOW_MS - 5 * MIN_MS)],
        BASE_NOW_MS - MIN_MS,
    );
    std::os::unix::fs::symlink(outside.path(), state_dir.path().join("agents/sym-agent"))
        .expect("symlink agent dir");

    let sym_file_parent = state_dir
        .path()
        .join("agents/sym-file-agent/impromptu/remote-stores")
        .join(&hash_a);
    fs::create_dir_all(&sym_file_parent).expect("mkdir sym file parent");
    std::os::unix::fs::symlink(&outside_agent_db, sym_file_parent.join("traces.db"))
        .expect("symlink traces.db");

    let discovery = RemoteTraceDiscovery {
        state_dir_override: Some(state_dir.path()),
        remote_target_fallback: Some(uri_a),
        limits: None,
    };

    // Edge case 1a: Multi-user store (Ok(true)) fails closed without reading sidecars.
    let multi_user_store = Store::from_backend_unhooked(Arc::new(FlexibleRemoteBackend {
        distributed: true,
        ..Default::default()
    }));
    multi_user_store.seed_owner("human:alice").unwrap();
    multi_user_store.seed_owner("human:bob").unwrap();
    let mu_rep = evaluate_cycle_time_health_with_remote_traces(
        &multi_user_store,
        None,
        &opts,
        discovery,
    )
    .expect("multi-user eval");
    assert_eq!(metric_val(&mu_rep, "verifier_shell_wall_share_pct"), None);
    let mu_info = mu_rep
        .violations
        .iter()
        .find(|v| v.gate_id == RULE_CYCLE_TIME_INSUFFICIENT_DATA)
        .map(|v| v.detail.as_str())
        .unwrap_or("");
    assert!(
        mu_info.contains("multi-user store"),
        "expected multi-user fail-closed note, got: {mu_info}"
    );

    // Edge case 1b: Tenancy check error (Err(_)) fails closed without reading sidecars.
    let err_tenancy_store = Store::from_backend_unhooked(Arc::new(FlexibleRemoteBackend {
        distributed: true,
        fail_members_read: true,
        ..Default::default()
    }));
    let err_rep = evaluate_cycle_time_health_with_remote_traces(
        &err_tenancy_store,
        None,
        &opts,
        discovery,
    )
    .expect("tenancy-err eval");
    assert_eq!(metric_val(&err_rep, "verifier_shell_wall_share_pct"), None);

    // Edge case 1c: Hermeticity — in-memory or local SQLite stores with ambient fallback target
    // NEVER read remote-store sidecars.
    let mem_no_sib = Store::from_backend_unhooked(Arc::new(FlexibleRemoteBackend::default()));
    let mem_rep =
        evaluate_cycle_time_health_with_remote_traces(&mem_no_sib, None, &opts, discovery)
            .expect("mem eval");
    assert_eq!(metric_val(&mem_rep, "verifier_shell_wall_share_pct"), None);

    let local_dir = tempdir().expect("local dir");
    let local_db = local_dir.path().join("store.db");
    fs::write(&local_db, b"").expect("touch local store.db");
    let local_store = Store::from_backend_unhooked(Arc::new(FlexibleRemoteBackend {
        path: Some(local_db),
        ..Default::default()
    }));
    let local_rep =
        evaluate_cycle_time_health_with_remote_traces(&local_store, None, &opts, discovery)
            .expect("local eval");
    assert_eq!(metric_val(&local_rep, "verifier_shell_wall_share_pct"), None);

    // Edge case 2 & 4a: Same-hash + symlink confinement + cross-file "call-1" independence +
    // secret hygiene (root 40s doctor + w1 60s ls = 40%; w2 hash_b and symlinks excluded).
    // Also add an unmatched tool.call("orphan") in root_a and unmatched tool.done("orphan") in
    // agent_w1_a to prove open call IDs never cross-pair across files.
    {
        let c_root = Connection::open(&root_a).expect("reopen root_a");
        c_root
            .execute(
                "INSERT INTO agent_traces (kind, payload, created_at) VALUES ('tool.call', ?1, ?2)",
                params![
                    json!({"id": "orphan", "name": "run_shell_command", "args": {"command": "./tools/verify/doctor.sh"}}).to_string(),
                    BASE_NOW_MS - 12 * MIN_MS
                ],
            )
            .expect("ins orphan call");
        drop(c_root);
        set_path_mtime_ms(&root_a, BASE_NOW_MS - 20 * MIN_MS);

        let c_w1 = Connection::open(&agent_w1_a).expect("reopen w1_a");
        c_w1.execute(
            "INSERT INTO agent_traces (kind, payload, created_at) VALUES ('tool.done', ?1, ?2)",
            params![
                json!({"id": "orphan", "name": "run_shell_command", "ms": 300_000_u64}).to_string(),
                BASE_NOW_MS - 11 * MIN_MS
            ],
        )
        .expect("ins orphan done");
        drop(c_w1);
        set_path_mtime_ms(&agent_w1_a, BASE_NOW_MS - 10 * MIN_MS);
    }

    let dist_store = Store::from_backend_unhooked(Arc::new(FlexibleRemoteBackend {
        distributed: true,
        ..Default::default()
    }));
    let rep_a = evaluate_cycle_time_health_with_remote_traces(&dist_store, None, &opts, discovery)
        .expect("dist eval");
    assert_eq!(metric_val(&rep_a, "verifier_shell_wall_share_pct"), Some(40.0));
    assert_eq!(metric_val(&rep_a, "doctor_wall_p90_secs"), Some(40.0));
    let rep_a_json = serde_json::to_string(&rep_a).expect("encode rep_a");
    for secret in ["secret-pw-a", "tok-a", "secret-pw-b", "tok-b", "postgres://"] {
        assert!(
            !rep_a_json.contains(secret),
            "report leaked forbidden token '{secret}': {rep_a_json}"
        );
    }

    // Edge case 3a: WAL-only mtime freshness + stale-skip without opening.
    // Make root_a stale (< since_ms) with a fresh root_a-wal (>= since_ms) -> STILL INCLUDED.
    // Add a stale corrupt agent sidecar (both db and no wal < since_ms) -> SKIPPED WITHOUT OPENING
    // (no unreadable-sidecar warning in description).
    set_path_mtime_ms(&root_a, since_ms - HOUR_MS);
    let root_a_wal = root_a.with_file_name("traces.db-wal");
    fs::write(&root_a_wal, b"").expect("create empty wal");
    set_path_mtime_ms(&root_a_wal, BASE_NOW_MS - 2 * MIN_MS);

    let stale_corrupt = state_dir
        .path()
        .join("agents/stale-corrupt/impromptu/remote-stores")
        .join(&hash_a)
        .join("traces.db");
    fs::create_dir_all(stale_corrupt.parent().unwrap()).expect("mkdir stale");
    fs::write(&stale_corrupt, b"corrupt-stale-never-open").expect("write stale corrupt");
    set_path_mtime_ms(&stale_corrupt, since_ms - 2 * HOUR_MS);

    let wal_rep =
        evaluate_cycle_time_health_with_remote_traces(&dist_store, None, &opts, discovery)
            .expect("wal eval");
    assert_eq!(
        metric_val(&wal_rep, "verifier_shell_wall_share_pct"),
        Some(40.0),
        "WAL-fresh root_a must remain included alongside w1: {wal_rep:?}"
    );
    let wal_share_desc = wal_rep
        .metrics
        .iter()
        .find(|m| m.id == "verifier_shell_wall_share_pct")
        .and_then(|m| m.description.as_deref())
        .unwrap_or("");
    assert!(
        !wal_share_desc.contains("unreadable"),
        "stale corrupt sidecar must be skipped without opening: {wal_share_desc}"
    );

    // Edge case 3b: File cap, shell-row cap, and wall-time cap stop cleanly with deterministic notes.
    let agent_w3_a = state_dir
        .path()
        .join("agents/w3/impromptu/remote-stores")
        .join(&hash_a)
        .join("traces.db");
    write_test_traces_db(
        &agent_w3_a,
        &[("call-w3", "echo ok", 100_000, BASE_NOW_MS - 3 * MIN_MS)],
        BASE_NOW_MS - MIN_MS,
    );
    // File cap = 2 selects [root_a (40s verifier), w3 (newest agent, 100s non-verifier)] and skips w1.
    let file_cap_rep = evaluate_cycle_time_health_with_remote_traces(
        &dist_store,
        None,
        &opts,
        RemoteTraceDiscovery {
            state_dir_override: Some(state_dir.path()),
            remote_target_fallback: Some(uri_a),
            limits: Some(RemoteTraceScanLimits {
                max_files: 2,
                ..Default::default()
            }),
        },
    )
    .expect("file cap eval");
    let expected_share = (40.0 / 140.0) * 100.0;
    let got_share = metric_val(&file_cap_rep, "verifier_shell_wall_share_pct").expect("share");
    assert!(
        (got_share - expected_share).abs() < 0.05,
        "expected root + newest agent (w3) ~{expected_share:.2}%, got {got_share}"
    );
    let file_cap_desc = file_cap_rep
        .metrics
        .iter()
        .find(|m| m.id == "verifier_shell_wall_share_pct")
        .and_then(|m| m.description.as_deref())
        .unwrap_or("");
    assert!(
        file_cap_desc.contains("capped at 2/3 recent sidecars"),
        "expected deterministic file-cap note, got: {file_cap_desc}"
    );

    // Shell-row cap = 2 stops after root_a's 2 shell rows (call+done) before scanning remaining rows.
    let row_cap_rep = evaluate_cycle_time_health_with_remote_traces(
        &dist_store,
        None,
        &opts,
        RemoteTraceDiscovery {
            state_dir_override: Some(state_dir.path()),
            remote_target_fallback: Some(uri_a),
            limits: Some(RemoteTraceScanLimits {
                max_shell_rows: 2,
                ..Default::default()
            }),
        },
    )
    .expect("row cap eval");
    let row_cap_desc = row_cap_rep
        .metrics
        .iter()
        .find(|m| m.id == "verifier_shell_wall_share_pct")
        .and_then(|m| m.description.as_deref())
        .unwrap_or("");
    assert!(
        row_cap_desc.contains("capped at 2 shell trace rows"),
        "expected deterministic row-cap note, got: {row_cap_desc}"
    );

    // Wall-time cap = 0 stops immediately without hanging and reports wall-time cap note.
    let time_cap_rep = evaluate_cycle_time_health_with_remote_traces(
        &dist_store,
        None,
        &opts,
        RemoteTraceDiscovery {
            state_dir_override: Some(state_dir.path()),
            remote_target_fallback: Some(uri_a),
            limits: Some(RemoteTraceScanLimits {
                max_wall_time: Duration::ZERO,
                ..Default::default()
            }),
        },
    )
    .expect("time cap eval");
    assert_eq!(metric_val(&time_cap_rep, "verifier_shell_wall_share_pct"), None);
    let time_cap_info = time_cap_rep
        .violations
        .iter()
        .find(|v| v.gate_id == RULE_CYCLE_TIME_INSUFFICIENT_DATA)
        .map(|v| v.detail.as_str())
        .unwrap_or("");
    assert!(
        time_cap_info.contains("capped by wall-time budget"),
        "expected wall-time cap note, got: {time_cap_info}"
    );

    // Edge case 4b: Partial-failure resilience — one fresh corrupt sibling + one fresh empty
    // (missing agent_traces table) sibling alongside valid root/w1/w3 preserves valid samples
    // and traces_available = true.
    let fresh_corrupt = state_dir
        .path()
        .join("agents/w-corrupt/impromptu/remote-stores")
        .join(&hash_a)
        .join("traces.db");
    fs::create_dir_all(fresh_corrupt.parent().unwrap()).expect("mkdir corrupt");
    fs::write(&fresh_corrupt, b"not-a-valid-sqlite-file").expect("write corrupt");
    set_path_mtime_ms(&fresh_corrupt, BASE_NOW_MS - 4 * MIN_MS);

    let fresh_no_table = state_dir
        .path()
        .join("agents/w-empty/impromptu/remote-stores")
        .join(&hash_a)
        .join("traces.db");
    fs::create_dir_all(fresh_no_table.parent().unwrap()).expect("mkdir empty");
    let empty_conn = Connection::open(&fresh_no_table).expect("open empty db");
    empty_conn
        .execute_batch("CREATE TABLE unrelated (id INTEGER PRIMARY KEY);")
        .expect("unrelated schema");
    drop(empty_conn);
    set_path_mtime_ms(&fresh_no_table, BASE_NOW_MS - 4 * MIN_MS);

    let partial_rep =
        evaluate_cycle_time_health_with_remote_traces(&dist_store, None, &opts, discovery)
            .expect("partial failure eval");
    // Valid calls: root_a (40s verifier) + w1 (60s non-verifier) + w3 (100s non-verifier) = 40/200 = 20%.
    assert_eq!(metric_val(&partial_rep, "verifier_shell_wall_share_pct"), Some(20.0));
    let partial_desc = partial_rep
        .metrics
        .iter()
        .find(|m| m.id == "verifier_shell_wall_share_pct")
        .and_then(|m| m.description.as_deref())
        .unwrap_or("");
    assert!(
        partial_desc.contains("2 unreadable sidecar(s) skipped"),
        "expected unreadable sidecar note, got: {partial_desc}"
    );

    // Edge case 4c: Zero readable sidecars (only corrupt/table-less or only stale) keeps
    // traces_available = false with an honest traces_note.
    let bad_only_state = tempdir().expect("bad_only_state");
    let bad_root = bad_only_state
        .path()
        .join("remote-stores")
        .join(&hash_a)
        .join("traces.db");
    fs::create_dir_all(bad_root.parent().unwrap()).expect("mkdir bad_root");
    let bad_conn = Connection::open(&bad_root).expect("open bad_root");
    bad_conn
        .execute_batch("CREATE TABLE unrelated (id INTEGER PRIMARY KEY);")
        .expect("unrelated schema");
    drop(bad_conn);
    set_path_mtime_ms(&bad_root, BASE_NOW_MS - MIN_MS);

    let no_table_rep = evaluate_cycle_time_health_with_remote_traces(
        &dist_store,
        None,
        &opts,
        RemoteTraceDiscovery {
            state_dir_override: Some(bad_only_state.path()),
            remote_target_fallback: Some(uri_a),
            limits: None,
        },
    )
    .expect("no table eval");
    assert_eq!(metric_val(&no_table_rep, "verifier_shell_wall_share_pct"), None);
    let no_table_info = no_table_rep
        .violations
        .iter()
        .find(|v| v.gate_id == RULE_CYCLE_TIME_INSUFFICIENT_DATA)
        .map(|v| v.detail.as_str())
        .unwrap_or("");
    assert!(
        no_table_info.contains("agent_traces table absent"),
        "expected agent_traces table absent note, got: {no_table_info}"
    );

    // Only stale sidecar present -> honest stale-skip note without opening.
    let stale_only_state = tempdir().expect("stale_only_state");
    let stale_only_root = stale_only_state
        .path()
        .join("remote-stores")
        .join(&hash_a)
        .join("traces.db");
    fs::create_dir_all(stale_only_root.parent().unwrap()).expect("mkdir stale_only");
    fs::write(&stale_only_root, b"corrupt-stale").expect("write stale_only");
    set_path_mtime_ms(&stale_only_root, since_ms - HOUR_MS);
    let stale_only_rep = evaluate_cycle_time_health_with_remote_traces(
        &dist_store,
        None,
        &opts,
        RemoteTraceDiscovery {
            state_dir_override: Some(stale_only_state.path()),
            remote_target_fallback: Some(uri_a),
            limits: None,
        },
    )
    .expect("stale only eval");
    let stale_only_info = stale_only_rep
        .violations
        .iter()
        .find(|v| v.gate_id == RULE_CYCLE_TIME_INSUFFICIENT_DATA)
        .map(|v| v.detail.as_str())
        .unwrap_or("");
    assert!(
        stale_only_info.contains("no recent traces.db sidecars in window (1 stale skipped)"),
        "expected honest stale-skip note, got: {stale_only_info}"
    );
}

#[test]
fn cycle_time_traces_gate_on_effective_multi_user_and_memoize_probe() {
    use impromptu_flywheel::cycle_time_health::{
        evaluate_cycle_time_health_with_remote_traces, RemoteTraceDiscovery,
    };
    use impromptu_store::{
        ColSpec, ColType, CommitMeta, CommitOp, SqlVal, TableSpec, STORE_PRINCIPAL,
    };

    let ensure_store_members = |store: &Store| {
        store
            .backend()
            .ensure_table_spec(&TableSpec {
                name: "store_members".into(),
                primary_key: "principal".into(),
                columns: vec![
                    ColSpec::new("principal", ColType::Text),
                    ColSpec::new("role", ColType::Text),
                    ColSpec::new("status", ColType::Text),
                ],
                indexes: vec![],
                versioned: true,
            })
            .expect("ensure store_members");
    };
    let seed_store_member = |store: &Store| {
        ensure_store_members(store);
        store
            .backend()
            .commit_with_meta(
                STORE_PRINCIPAL,
                &[],
                &[
                    CommitOp::TablePut {
                        table: "store_members".into(),
                        pk: SqlVal::Text("human:alice".into()),
                        values: BTreeMap::from([
                            ("principal".into(), SqlVal::Text("human:alice".into())),
                            ("role".into(), SqlVal::Text("owner".into())),
                            ("status".into(), SqlVal::Text("active".into())),
                        ]),
                        actor: STORE_PRINCIPAL.into(),
                        silent: false,
                    },
                    CommitOp::TablePut {
                        table: "store_members".into(),
                        pk: SqlVal::Text("human:bob".into()),
                        values: BTreeMap::from([
                            ("principal".into(), SqlVal::Text("human:bob".into())),
                            ("role".into(), SqlVal::Text("member".into())),
                            ("status".into(), SqlVal::Text("active".into())),
                        ]),
                        actor: STORE_PRINCIPAL.into(),
                        silent: false,
                    },
                ],
                &CommitMeta::default(),
            )
            .expect("seed store_members row");
    };
    let insufficient_note = |rep: &impromptu_flywheel::HealthReport| -> String {
        rep.violations
            .iter()
            .find(|v| v.gate_id == RULE_CYCLE_TIME_INSUFFICIENT_DATA)
            .map(|v| v.detail.clone())
            .unwrap_or_default()
    };

    let uri = "postgres://u:pw@127.0.0.1:5432/effective_mu_db";
    let hash = resolve_store_sidecar_path(Path::new(uri), "traces.db")
        .parent()
        .expect("hash dir")
        .file_name()
        .expect("hash name")
        .to_string_lossy()
        .into_owned();
    let state_dir = tempdir().expect("state_dir");
    let remote_sidecar = state_dir
        .path()
        .join("remote-stores")
        .join(&hash)
        .join("traces.db");
    let trace_rows = [
        (
            "call-1",
            "./tools/verify/doctor.sh --changed-only",
            40_000,
            BASE_NOW_MS - 30 * MIN_MS,
        ),
        ("call-2", "ls -la", 60_000, BASE_NOW_MS - 20 * MIN_MS),
    ];
    write_test_traces_db(&remote_sidecar, &trace_rows, BASE_NOW_MS - 10 * MIN_MS);

    let opts = CycleTimeAuditOptions {
        now_ms: Some(BASE_NOW_MS),
        min_shell_samples: 1,
        min_verifier_samples: 1,
        ..Default::default()
    };
    let discovery = RemoteTraceDiscovery {
        state_dir_override: Some(state_dir.path()),
        remote_target_fallback: Some(uri),
        limits: None,
    };

    let mut failures = Vec::new();

    // Remote store_members-only MultiUser (both path=None distributed and remote URI path) fails
    // closed without scanning host-local sidecars.
    for (label, path, distributed) in [
        ("remote_dist_path_none", None, true),
        ("remote_uri_path", Some(std::path::PathBuf::from(uri)), false),
    ] {
        let populated_be = Arc::new(FlexibleRemoteBackend {
            path: path.clone(),
            distributed,
            ..Default::default()
        });
        let populated = Store::from_backend_unhooked(Arc::clone(&populated_be) as _);
        seed_store_member(&populated);
        populated_be.reset_counts();
        let rep =
            evaluate_cycle_time_health_with_remote_traces(&populated, None, &opts, discovery)
                .expect("remote populated eval");
        let note = insufficient_note(&rep);
        if metric_val(&rep, "verifier_shell_wall_share_pct").is_some()
            || !note.contains("multi-user store")
        {
            failures.push(format!(
                "{label} populated: share={:?} note={note:?}",
                metric_val(&rep, "verifier_shell_wall_share_pct")
            ));
        }

        // store_members probe error fails closed with tenancy check failed note.
        let err_be = Arc::new(FlexibleRemoteBackend {
            path: path.clone(),
            distributed,
            fail_members_read: true,
            ..Default::default()
        });
        let err_store = Store::from_backend_unhooked(Arc::clone(&err_be) as _);
        err_be.reset_counts();
        let rep =
            evaluate_cycle_time_health_with_remote_traces(&err_store, None, &opts, discovery)
                .expect("remote members err eval");
        let note = insufficient_note(&rep);
        if metric_val(&rep, "verifier_shell_wall_share_pct").is_some()
            || !note.contains("tenancy check failed")
        {
            failures.push(format!(
                "{label} members_err: share={:?} note={note:?}",
                metric_val(&rep, "verifier_shell_wall_share_pct")
            ));
        }

        // SingleUser parity: absent and ensured-empty store_members still read the sidecar.
        for ensure_empty in [false, true] {
            let su_be = Arc::new(FlexibleRemoteBackend {
                path: path.clone(),
                distributed,
                ..Default::default()
            });
            let su_store = Store::from_backend_unhooked(Arc::clone(&su_be) as _);
            if ensure_empty {
                ensure_store_members(&su_store);
            }
            su_be.reset_counts();
            let rep =
                evaluate_cycle_time_health_with_remote_traces(&su_store, None, &opts, discovery)
                    .expect("remote single-user eval");
            if metric_val(&rep, "verifier_shell_wall_share_pct") != Some(40.0) {
                failures.push(format!(
                    "{label} single_user(empty={ensure_empty}): share={:?} note={:?}",
                    metric_val(&rep, "verifier_shell_wall_share_pct"),
                    insufficient_note(&rep)
                ));
            }
        }

        // When open_existing_sibling returns Ok(Some(_)) on a remote store, 0 tenancy probes run.
        let sib_be = Arc::new(FlexibleRemoteBackend {
            path,
            distributed,
            allow_sibling: true,
            ..Default::default()
        });
        let sib_store = Store::from_backend_unhooked(Arc::clone(&sib_be) as _);
        sib_be.reset_counts();
        let rep =
            evaluate_cycle_time_health_with_remote_traces(&sib_store, None, &opts, discovery)
                .expect("remote sibling eval");
        let meta_n = sib_be.meta_reads.load(Ordering::SeqCst);
        let mem_n = sib_be.members_reads.load(Ordering::SeqCst);
        let open_n = sib_be.traces_sibling_opens.load(Ordering::SeqCst);
        if open_n != 1 || meta_n != 0 || mem_n != 0 {
            failures.push(format!(
                "{label} sibling_some: opens={open_n} meta={meta_n} members={mem_n} note={:?}",
                insufficient_note(&rep)
            ));
        }
    }

    // Local non-remote store with populated dir/traces.db on disk and store:meta unset.
    let local_dir = tempdir().expect("local_dir");
    let local_db = local_dir.path().join("store.db");
    fs::write(&local_db, b"").expect("touch local store.db");
    write_test_traces_db(
        &local_dir.path().join("traces.db"),
        &trace_rows,
        BASE_NOW_MS - 10 * MIN_MS,
    );

    // Local SingleUser control (absent and ensured-empty store_members) reads dir/traces.db
    // directly without opening the sibling handle.
    for ensure_empty in [false, true] {
        let su_be = Arc::new(FlexibleRemoteBackend {
            path: Some(local_db.clone()),
            ..Default::default()
        });
        let su_store = Store::from_backend_unhooked(Arc::clone(&su_be) as _);
        if ensure_empty {
            ensure_store_members(&su_store);
        }
        su_be.reset_counts();
        let rep = evaluate_cycle_time_health_with_remote_traces(&su_store, None, &opts, discovery)
            .expect("local single-user eval");
        if metric_val(&rep, "verifier_shell_wall_share_pct") != Some(40.0)
            || su_be.traces_sibling_opens.load(Ordering::SeqCst) != 0
        {
            failures.push(format!(
                "local single_user(empty={ensure_empty}): share={:?} opens={} note={:?}",
                metric_val(&rep, "verifier_shell_wall_share_pct"),
                su_be.traces_sibling_opens.load(Ordering::SeqCst),
                insufficient_note(&rep)
            ));
        }
    }

    // Local populated store_members and store_members probe error both skip direct tape RPC,
    // route through open_sibling("traces.db"), and probe tenancy at most once on Ok(None).
    for (mode, populate, fail_members_read) in [
        ("populated", true, false),
        ("members_err", false, true),
    ] {
        for (sib_label, sib_err, expected_note) in [
            ("err", Some("permission denied".to_string()), "traces.db unavailable"),
            ("none", None, "traces.db not present"),
        ] {
            let be = Arc::new(FlexibleRemoteBackend {
                path: Some(local_db.clone()),
                fail_members_read,
                traces_sibling_err: sib_err,
                ..Default::default()
            });
            let store = Store::from_backend_unhooked(Arc::clone(&be) as _);
            if populate {
                seed_store_member(&store);
            }
            be.reset_counts();
            let rep =
                evaluate_cycle_time_health_with_remote_traces(&store, None, &opts, discovery)
                    .expect("local effective multi-user eval");
            let note = insufficient_note(&rep);
            let share = metric_val(&rep, "verifier_shell_wall_share_pct");
            let open_n = be.traces_sibling_opens.load(Ordering::SeqCst);
            let meta_n = be.meta_reads.load(Ordering::SeqCst);
            let mem_n = be.members_reads.load(Ordering::SeqCst);
            if share.is_some()
                || !note.contains(expected_note)
                || open_n != 1
                || meta_n != 0
                || mem_n != 1
            {
                failures.push(format!(
                    "local {mode}/{sib_label}: share={share:?} opens={open_n} meta={meta_n} members={mem_n} note={note:?}"
                ));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "effective multi-user trace gating failed:\n{}",
        failures.join("\n")
    );
}

#[tokio::test]
async fn cycle_time_exec_vs_promote_gate_split_fallback_and_hysteresis() {
    use impromptu_flywheel::build_triage_list_payload;

    let opts = CycleTimeAuditOptions::default();
    assert_eq!(opts.p50_target_min, 60.0);
    assert_eq!(opts.p50_warn_min, 75.0);
    assert_eq!(opts.p50_fail_min, 90.0);
    assert_eq!(opts.promote_p50_target_min, 45.0);
    assert_eq!(opts.promote_p50_warn_min, 60.0);
    assert_eq!(opts.promote_p50_fail_min, 90.0);

    // EC4: CLI flag parsing + validation parity for --promote-p50-{target,warn,fail}-min.
    let parsed = CycleTimeAuditOptions::parse_builtin_args(
        CYCLE_TIME_HEALTH_SUITE_ID,
        &[
            "--p50-target-min".into(),
            "50".into(),
            "--p50-warn-min".into(),
            "65".into(),
            "--p50-fail-min".into(),
            "85".into(),
            "--promote-p50-target-min".into(),
            "30".into(),
            "--promote-p50-warn-min".into(),
            "50".into(),
            "--promote-p50-fail-min".into(),
            "80".into(),
        ],
    )
    .expect("valid promote flags");
    assert_eq!(parsed.p50_target_min, 50.0);
    assert_eq!(parsed.p50_warn_min, 65.0);
    assert_eq!(parsed.p50_fail_min, 85.0);
    assert_eq!(parsed.promote_p50_target_min, 30.0);
    assert_eq!(parsed.promote_p50_warn_min, 50.0);
    assert_eq!(parsed.promote_p50_fail_min, 80.0);
    assert!(CycleTimeAuditOptions::parse_builtin_args(
        CYCLE_TIME_HEALTH_SUITE_ID,
        &["--promote-p50-target-min".into(), "-1".into()]
    )
    .is_err());
    assert!(CycleTimeAuditOptions::parse_builtin_args(
        CYCLE_TIME_HEALTH_SUITE_ID,
        &[
            "--promote-p50-target-min".into(),
            "65".into(),
            "--promote-p50-warn-min".into(),
            "60".into(),
        ]
    )
    .is_err());
    assert!(CycleTimeAuditOptions::parse_builtin_args(
        CYCLE_TIME_HEALTH_SUITE_ID,
        &[
            "--promote-p50-warn-min".into(),
            "95".into(),
            "--promote-p50-fail-min".into(),
            "90".into(),
        ]
    )
    .is_err());

    // EC1: Partial-train fallback (< min_task_samples attributed) keeps EFF-CYC-01 gated on
    // cycle_time_p50_min (`cycle-time:p50`) and skips EFF-CYC-07 cleanly without duplicate EFF-CYC-01.
    let mut partial = healthy_cycle_sample();
    partial.cycle_times_min = vec![100.0, 110.0, 120.0, 130.0, 140.0];
    partial.exec_to_submit_secs = vec![1_200.0, 1_500.0, 1_800.0, 2_100.0];
    partial.promote_wait_secs = vec![6_600.0, 6_900.0, 7_200.0, 7_500.0];
    let partial_rep = evaluate_cycle_time_sample(&partial, None, &opts);
    assert_eq!(partial_rep.status, HealthStatus::Warn);
    assert_eq!(metric_val(&partial_rep, "cycle_time_p50_min"), Some(120.0));
    assert_eq!(metric_val(&partial_rep, "cycle_time_exec_p50_min"), None);
    assert_eq!(metric_val(&partial_rep, "cycle_time_promote_p50_min"), None);
    let cyc01_partial: Vec<_> = partial_rep
        .violations
        .iter()
        .filter(|v| v.gate_id == RULE_CYCLE_TIME_P50)
        .collect();
    assert_eq!(cyc01_partial.len(), 1, "no duplicate EFF-CYC-01: {:?}", partial_rep.violations);
    assert_eq!(cyc01_partial[0].fingerprint, "cycle-time:p50");
    assert!(
        !partial_rep
            .violations
            .iter()
            .any(|v| v.gate_id == RULE_PROMOTE_WAIT_P50),
        "EFF-CYC-07 must be skipped below min_task_samples: {:?}",
        partial_rep.violations
    );

    // EC2a: Clean non-outage cohort (62.9m exec, 34.6m promote, 107.4m create -> done) keeps
    // cycle_time_p50_min = 107.4 (target 60m) reported without failing or warning either gate.
    let mut clean_non_outage = healthy_cycle_sample();
    clean_non_outage.cycle_times_min = vec![95.0, 100.0, 107.4, 115.0, 125.0];
    clean_non_outage.exec_to_submit_secs = vec![50.0, 58.0, 62.9, 68.0, 72.0]
        .into_iter()
        .map(|m| m * 60.0)
        .collect();
    clean_non_outage.promote_wait_secs = vec![28.0, 31.0, 34.6, 40.0, 44.0]
        .into_iter()
        .map(|m| m * 60.0)
        .collect();
    let clean_rep = evaluate_cycle_time_sample(&clean_non_outage, None, &opts);
    assert_eq!(clean_rep.status, HealthStatus::Pass, "violations={:?}", clean_rep.violations);
    assert!(clean_rep.violations.is_empty(), "violations={:?}", clean_rep.violations);
    let p50_metric = clean_rep
        .metrics
        .iter()
        .find(|m| m.id == "cycle_time_p50_min")
        .expect("cycle_time_p50_min");
    assert_eq!(p50_metric.value, 107.4);
    assert_eq!(p50_metric.target, Some(60.0));
    assert_eq!(p50_metric.baseline, None);
    assert_eq!(metric_val(&clean_rep, "cycle_time_exec_p50_min"), Some(62.9));
    assert_eq!(metric_val(&clean_rep, "cycle_time_promote_p50_min"), Some(34.6));
    let raw_clean = serde_json::to_string(&clean_rep).expect("encode clean");
    parse_health_report_json(&raw_clean, Some(CYCLE_TIME_HEALTH_SUITE_ID)).expect("valid clean");

    // EC2b: Fast execution (62m p50) + slow promotion (110m p50) -> EFF-CYC-01 passes,
    // EFF-CYC-07 warns on run 1 and fails after consecutive_breaches = 2 with triage guidance.
    let (store_prom, caller_prom, _clock_prom) = mem_store_with_clock(BASE_NOW_MS);
    for i in 0..5 {
        let done = BASE_NOW_MS - (10 + i) * MIN_MS;
        let sub = done - 110 * MIN_MS;
        let fip = sub - 62 * MIN_MS;
        let created = fip - 15 * MIN_MS;
        put_task(
            &store_prom,
            &caller_prom,
            &format!("task-prom-{i}"),
            "done",
            &[],
            json!({
                "title": format!("Slow promote {i}"),
                "status": "done",
                "created_ms": created,
                "first_in_progress_at_ms": fip,
                "submitted_at_ms": sub,
                "done_at_ms": done,
            }),
        );
    }
    let cfg = cfg_with_suite(cycle_time_health_suite_config(HealthGateMode::Triage), true);
    let r1 = run_health_suites(&store_prom, &caller_prom, &cfg, &HealthRunReq::default(), BASE_NOW_MS)
        .await
        .expect("prom r1");
    assert_eq!(r1.results[0].status, "warn");
    assert_eq!(r1.triage_emitted, 0);
    let r2 = run_health_suites(
        &store_prom,
        &caller_prom,
        &cfg,
        &HealthRunReq::default(),
        BASE_NOW_MS + MIN_MS,
    )
    .await
    .expect("prom r2");
    assert_eq!(r2.results[0].status, "fail");
    assert_eq!(r2.triage_emitted, 1);
    let st_prom = query_health_status(&store_prom, &cfg, BASE_NOW_MS + MIN_MS).expect("st_prom");
    let prom_suite = &st_prom.suites[0];
    assert!(
        !prom_suite
            .open_violations
            .iter()
            .any(|v| v.gate_id == RULE_CYCLE_TIME_P50),
        "EFF-CYC-01 must pass on 62m exec: {:?}",
        prom_suite.open_violations
    );
    assert!(
        prom_suite.open_violations.iter().any(|v| {
            v.gate_id == RULE_PROMOTE_WAIT_P50
                && v.fingerprint == "cycle-time:promote-p50"
                && v.severity == HealthSeverity::Error
        }),
        "expected EFF-CYC-07 error: {:?}",
        prom_suite.open_violations
    );
    let prom_triage =
        build_triage_list_payload(&store_prom, &cfg, Some("pending"), None).expect("prom triage");
    let prom_ctx = &prom_triage["items"][0]["context"];
    assert_eq!(prom_ctx["rule_id"], RULE_PROMOTE_WAIT_P50);
    assert!(
        !prom_ctx["rule_label"].as_str().unwrap_or("").is_empty()
            && !prom_ctx["why_it_matters"].as_str().unwrap_or("").is_empty()
            && !prom_ctx["recommendation"].as_str().unwrap_or("").is_empty(),
        "expected non-empty EFF-CYC-07 triage guidance: {prom_ctx}"
    );

    // EC2c: Slow execution (112m p50) + fast promotion (35m p50) -> EFF-CYC-01 fails after 2 runs
    // with `cycle-time:exec-p50` + triage guidance, while EFF-CYC-07 passes.
    let (store_exec, caller_exec, _clock_exec) = mem_store_with_clock(BASE_NOW_MS);
    for i in 0..5 {
        let done = BASE_NOW_MS - (10 + i) * MIN_MS;
        let sub = done - 35 * MIN_MS;
        let fip = sub - 112 * MIN_MS;
        let created = fip - 10 * MIN_MS;
        put_task(
            &store_exec,
            &caller_exec,
            &format!("task-exec-{i}"),
            "done",
            &[],
            json!({
                "title": format!("Slow exec {i}"),
                "status": "done",
                "created_ms": created,
                "first_in_progress_at_ms": fip,
                "submitted_at_ms": sub,
                "done_at_ms": done,
            }),
        );
    }
    let e1 = run_health_suites(&store_exec, &caller_exec, &cfg, &HealthRunReq::default(), BASE_NOW_MS)
        .await
        .expect("exec e1");
    assert_eq!(e1.results[0].status, "warn");
    assert_eq!(e1.triage_emitted, 0);
    let e2 = run_health_suites(
        &store_exec,
        &caller_exec,
        &cfg,
        &HealthRunReq::default(),
        BASE_NOW_MS + MIN_MS,
    )
    .await
    .expect("exec e2");
    assert_eq!(e2.results[0].status, "fail");
    assert_eq!(e2.triage_emitted, 1);
    let st_exec = query_health_status(&store_exec, &cfg, BASE_NOW_MS + MIN_MS).expect("st_exec");
    let exec_suite = &st_exec.suites[0];
    assert!(
        exec_suite.open_violations.iter().any(|v| {
            v.gate_id == RULE_CYCLE_TIME_P50
                && v.fingerprint == "cycle-time:exec-p50"
                && v.severity == HealthSeverity::Error
        }),
        "expected EFF-CYC-01 exec-p50 error: {:?}",
        exec_suite.open_violations
    );
    assert!(
        !exec_suite
            .open_violations
            .iter()
            .any(|v| v.gate_id == RULE_PROMOTE_WAIT_P50),
        "EFF-CYC-07 must pass on 35m promote: {:?}",
        exec_suite.open_violations
    );
    let exec_triage =
        build_triage_list_payload(&store_exec, &cfg, Some("pending"), None).expect("exec triage");
    let exec_ctx = &exec_triage["items"][0]["context"];
    assert_eq!(exec_ctx["rule_id"], RULE_CYCLE_TIME_P50);
    assert!(
        exec_ctx["why_it_matters"]
            .as_str()
            .unwrap_or("")
            .contains("first in_progress -> submitted"),
        "expected updated EFF-CYC-01 guidance: {exec_ctx}"
    );
    assert!(
        !exec_ctx["recommendation"].as_str().unwrap_or("").is_empty(),
        "expected EFF-CYC-01 recommendation: {exec_ctx}"
    );

    // Non-goal check: binary promote cooldown remains 1800s untouched.
    assert_eq!(
        impromptu_flywheel::config::DEFAULT_BINARY_PROMOTE_COOLDOWN_SECS,
        1_800
    );
}

#[test]
fn cycle_time_exec_promote_ready_invalid_timestamps_containers_and_parity() {
    let opts = CycleTimeAuditOptions {
        now_ms: Some(BASE_NOW_MS),
        ..Default::default()
    };

    // Pure evaluator: negative and non-finite exec/promote/ready spans are excluded (never 0).
    let mut dirty = healthy_cycle_sample();
    dirty.exec_to_submit_secs = vec![
        -600.0,
        f64::NAN,
        f64::INFINITY,
        20.0 * 60.0,
        30.0 * 60.0,
        40.0 * 60.0,
        50.0 * 60.0,
        60.0 * 60.0,
    ];
    dirty.promote_wait_secs = vec![
        -120.0,
        f64::NEG_INFINITY,
        10.0 * 60.0,
        20.0 * 60.0,
        30.0 * 60.0,
        40.0 * 60.0,
        50.0 * 60.0,
    ];
    dirty.ready_to_done_secs = vec![-300.0, f64::NAN, 70.0 * 60.0, 90.0 * 60.0, 110.0 * 60.0];
    let dirty_rep = evaluate_cycle_time_sample(&dirty, None, &opts);
    assert_eq!(dirty_rep.status, HealthStatus::Pass);
    assert_eq!(metric_val(&dirty_rep, "cycle_time_exec_p50_min"), Some(40.0));
    assert_eq!(metric_val(&dirty_rep, "cycle_time_promote_p50_min"), Some(30.0));
    assert_eq!(metric_val(&dirty_rep, "cycle_time_ready_p50_min"), Some(90.0));

    // Legacy CycleTimeSample JSON without new fields still deserializes cleanly.
    let mut legacy = serde_json::to_value(healthy_cycle_sample()).expect("to_value");
    for key in ["ready_to_done_secs", "exec_to_submit_secs", "promote_wait_secs"] {
        legacy.as_object_mut().unwrap().remove(key);
    }
    let decoded: CycleTimeSample = serde_json::from_value(legacy).expect("decode legacy");
    assert!(decoded.ready_to_done_secs.is_empty());
    assert!(decoded.exec_to_submit_secs.is_empty());
    assert!(decoded.promote_wait_secs.is_empty());

    // Store API + SQLite parity across 11 completed tasks:
    // - 5 valid train tasks (t-ok-0..4):
    //     exec (min):    [20, 30, 40, 50, 60] -> p50 = 40.0 (n=5/11)
    //     promote (min): [10, 20, 30, 40, 50] -> p50 = 30.0 (plus t-sub-before-fip = 50 -> 6 valid)
    //     ready->done:   t-ok-0 (ready before created -> clamped to created: 40m),
    //                    t-ok-1 (ready between created & fip: 55m),
    //                    t-ok-2 (ready after fip -> clamped to fip: 70m) -> [40, 55, 70] p50 = 55.0 (n=3/11)
    // - t-sub-before-fip: submitted_at_ms < first_in_progress -> excluded from exec (never negative/0),
    //     valid promote (created <= submitted <= done, 50m -> sorted promote [10,20,30,40,50,50], p50 = 35.0, n=6/11)
    // - t-sub-after-done: submitted_at_ms > done_at -> excluded from both exec & promote
    // - t-sub-missing:    no submitted_at_ms -> excluded from both
    // - t-sub-zero:       submitted_at_ms = 0 -> excluded from both
    // - t-sub-neg:        submitted_at_ms = -5000 -> excluded from both
    // - t-container:      task:container with rollup and unpromoted -> excluded from both
    let dir = tempdir().expect("tempdir");
    let store_db = dir.path().join("store.db");
    {
        use impromptu_store::{RpcStoreOpener, StoreOpener, StoreTarget};
        drop(
            RpcStoreOpener::default()
                .open(&StoreTarget::Sqlite(store_db.clone()))
                .expect("init store.db schema"),
        );
    }
    let conn = Connection::open(&store_db).expect("open store.db");
    let (mem, caller, clock) = mem_store_with_clock(BASE_NOW_MS - 4 * HOUR_MS);
    let insert_done = |id: &str, extra_tags: &[&str], body: Value, updated_at: i64| {
        let mut tags = vec!["task".to_string(), "status:done".to_string()];
        tags.extend(extra_tags.iter().map(|t| (*t).to_string()));
        conn.execute(
            "INSERT INTO nodes (id, tags, owner, body, version, updated_at, deleted) VALUES (?1, ?2, 'alice', ?3, 1, ?4, 0)",
            params![id, json!(tags).to_string(), body.to_string(), updated_at],
        )
        .expect("ins node");
        conn.execute(
            "INSERT INTO node_tag_index (tag, node_id) VALUES ('task', ?1)",
            params![id],
        )
        .expect("ins idx");
        clock.store(updated_at, Ordering::SeqCst);
        put_task(&mem, &caller, id, "done", extra_tags, body);
    };

    let done = BASE_NOW_MS - 30 * MIN_MS;
    for (idx, (exec_m, prom_m)) in [(20, 10), (30, 20), (40, 30), (50, 40), (60, 50)]
        .into_iter()
        .enumerate()
    {
        let sub = done - prom_m * MIN_MS;
        let fip = sub - exec_m * MIN_MS;
        let created = fip - 10 * MIN_MS;
        let mut body = json!({
            "status": "done",
            "created_ms": created,
            "first_in_progress_at_ms": fip,
            "submitted_at_ms": sub,
            "done_at_ms": done,
        });
        match idx {
            // ready_at_ms < created -> clamped to created => ready->done = 10 + 20 + 10 = 40m
            0 => {
                body["ready_at_ms"] = json!(created - 5 * MIN_MS);
            }
            // ready_at_ms in [created, fip] => ready->done = 5 + 30 + 20 = 55m
            1 => {
                body["ready_at_ms"] = json!(fip - 5 * MIN_MS);
            }
            // ready_at_ms > fip -> clamped to fip => ready->done = 40 + 30 = 70m
            2 => {
                body["ready_at_ms"] = json!(fip + 15 * MIN_MS);
            }
            // invalid ready_at_ms <= 0 ignored
            3 => {
                body["ready_at_ms"] = json!(0);
            }
            _ => {}
        }
        insert_done(&format!("t-ok-{idx}"), &[], body, done);
    }

    // Invalid spans & unpromoted container:
    insert_done(
        "t-sub-before-fip",
        &[],
        json!({
            "status": "done",
            "created_ms": done - 60 * MIN_MS,
            "first_in_progress_at_ms": done - 20 * MIN_MS,
            "submitted_at_ms": done - 50 * MIN_MS,
            "done_at_ms": done,
        }),
        done,
    );
    insert_done(
        "t-sub-after-done",
        &[],
        json!({
            "status": "done",
            "created_ms": done - 60 * MIN_MS,
            "first_in_progress_at_ms": done - 50 * MIN_MS,
            "submitted_at_ms": done + 15 * MIN_MS,
            "done_at_ms": done,
        }),
        done,
    );
    insert_done(
        "t-sub-missing",
        &[],
        json!({
            "status": "done",
            "created_ms": done - 60 * MIN_MS,
            "first_in_progress_at_ms": done - 40 * MIN_MS,
            "done_at_ms": done,
        }),
        done,
    );
    insert_done(
        "t-sub-zero",
        &[],
        json!({
            "status": "done",
            "created_ms": done - 60 * MIN_MS,
            "first_in_progress_at_ms": done - 40 * MIN_MS,
            "submitted_at_ms": 0,
            "done_at_ms": done,
        }),
        done,
    );
    insert_done(
        "t-sub-neg",
        &[],
        json!({
            "status": "done",
            "created_ms": done - 60 * MIN_MS,
            "first_in_progress_at_ms": done - 40 * MIN_MS,
            "submitted_at_ms": -5_000,
            "done_at_ms": done,
        }),
        done,
    );
    insert_done(
        "t-container",
        &["task:container"],
        json!({
            "status": "done",
            "is_container": true,
            "rollup": { "total": 2, "done": 2 },
            "created_ms": done - 120 * MIN_MS,
            "first_in_progress_at_ms": done - 110 * MIN_MS,
            "submitted_at_ms": done - 5 * MIN_MS,
            "done_at_ms": done,
        }),
        done,
    );
    drop(conn);

    let sql_rep = evaluate_cycle_time_sqlite_path(&store_db, &impromptu_store::tools::DefaultPluginStoreHost, &opts).expect("sql rep");
    let mem_rep = evaluate_cycle_time_health(&mem, None, &opts).expect("mem rep");
    assert_eq!(sql_rep.status, mem_rep.status);
    assert_eq!(sql_rep.metrics, mem_rep.metrics);
    assert_eq!(metric_val(&sql_rep, "completed_tasks_count"), Some(11.0));
    assert_eq!(metric_val(&sql_rep, "cycle_time_exec_p50_min"), Some(40.0));
    assert_eq!(metric_val(&sql_rep, "cycle_time_promote_p50_min"), Some(35.0));
    assert_eq!(metric_val(&sql_rep, "cycle_time_ready_p50_min"), Some(55.0));

    let desc_of = |id: &str| -> String {
        sql_rep
            .metrics
            .iter()
            .find(|m| m.id == id)
            .and_then(|m| m.description.clone())
            .unwrap_or_default()
    };
    assert!(
        desc_of("cycle_time_exec_p50_min").contains("n=5/11"),
        "expected n=5/11 in exec desc: {}",
        desc_of("cycle_time_exec_p50_min")
    );
    assert!(
        desc_of("cycle_time_promote_p50_min").contains("n=6/11"),
        "expected n=6/11 in promote desc: {}",
        desc_of("cycle_time_promote_p50_min")
    );
    assert!(
        desc_of("cycle_time_ready_p50_min").contains("n=3/11"),
        "expected n=3/11 in ready desc: {}",
        desc_of("cycle_time_ready_p50_min")
    );
}

#[tokio::test]
async fn direct_store_cdp_probe_allows_readonly_v1_posts_and_counts_api_wire_excluding_sse() {
    use axum::routing::post;
    use std::sync::atomic::AtomicUsize;

    let read_hits = Arc::new(AtomicUsize::new(0));
    let table_revs_hits = Arc::new(AtomicUsize::new(0));
    let query_hits = Arc::new(AtomicUsize::new(0));
    let commit_hits = Arc::new(AtomicUsize::new(0));

    let rh = Arc::clone(&read_hits);
    let th = Arc::clone(&table_revs_hits);
    let qh = Arc::clone(&query_hits);
    let ch = Arc::clone(&commit_hits);

    let read_payload = "x".repeat(2048);
    let query_payload = "q".repeat(1024);
    let sse_payload = format!("data: {}\n\n", "e".repeat(8192));
    let trace_payload = format!("data: {}\n\n", "t".repeat(8192));

    let app = Router::new()
        .route(
            "/readyz",
            get(|| async { Json(json!({ "ok": true, "ui_version": "0.0.99", "boot_id": "b-ds" })) }),
        )
        .route(
            "/",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    r#"<!doctype html><html><head></head><body>
<div id="imp-root"><nav class="imp-wb-nav"></nav><div class="imp-wb-topbar">ok</div><button data-slot-id="chat">Chat</button><div data-widget="swarm.feed"></div></div>
<script>
window.__impWorkbench = {};
(async () => {
  const r1 = await fetch('/stores/default/api/v1/read?t=1', { method: 'POST', body: '{}' }).then(r => r.json());
  await fetch('/stores/default/api/v1/table_revs', { method: 'POST', body: '{}' }).then(r => r.json());
  await fetch('/stores/default/api/v1/query', { method: 'POST', body: '{}' }).then(r => r.json());
  await fetch('/stores/default/api/v1/events', { method: 'GET' }).then(r => r.text());
  await fetch('/stores/default/api/v1/traces/stream', { method: 'GET' }).then(r => r.text());
  await fetch('/api/v1/events', { method: 'GET' }).then(r => r.text());
  await fetch('/api/v1/traces/stream', { method: 'GET' }).then(r => r.text());
  await fetch('/stores/default/api/v1/commit', { method: 'POST', body: '{}' }).then(r => r.json());
  if (r1 && r1.ok === true) {
    const feed = document.querySelector('[data-widget="swarm.feed"]');
    const m = document.createElement('imp-message');
    m.textContent = 'hello direct-store';
    feed.appendChild(m);
  }
})();
</script>
</body></html>"#,
                )
            }),
        )
        .route(
            "/stores/default/api/v1/read",
            post(move || {
                let p = read_payload.clone();
                let h = Arc::clone(&rh);
                async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    Json(json!({ "ok": true, "pad": p }))
                }
            }),
        )
        .route(
            "/stores/default/api/v1/table_revs",
            post(move || {
                let h = Arc::clone(&th);
                async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    Json(json!({ "revs": {} }))
                }
            }),
        )
        .route(
            "/stores/default/api/v1/query",
            post(move || {
                let p = query_payload.clone();
                let h = Arc::clone(&qh);
                async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    Json(json!({ "result": p }))
                }
            }),
        )
        .route(
            "/stores/default/api/v1/commit",
            post(move || {
                let h = Arc::clone(&ch);
                async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    Json(json!({ "mutated": true }))
                }
            }),
        )
        .route(
            "/stores/default/api/v1/events",
            get({
                let p = sse_payload.clone();
                move || {
                    let body = p.clone();
                    async move { ([(header::CONTENT_TYPE, "text/event-stream")], body) }
                }
            }),
        )
        .route(
            "/stores/default/api/v1/traces/stream",
            get({
                let p = trace_payload.clone();
                move || {
                    let body = p.clone();
                    async move { ([(header::CONTENT_TYPE, "text/event-stream")], body) }
                }
            }),
        )
        .route(
            "/api/v1/events",
            get({
                let p = sse_payload.clone();
                move || {
                    let body = p.clone();
                    async move { ([(header::CONTENT_TYPE, "text/event-stream")], body) }
                }
            }),
        )
        .route(
            "/api/v1/traces/stream",
            get({
                let p = trace_payload.clone();
                move || {
                    let body = p.clone();
                    async move { ([(header::CONTENT_TYPE, "text/event-stream")], body) }
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let opts = UiLatencyAuditOptions {
        warm_load_samples: 0,
        views: vec![],
        timeout_secs: 20,
        ..Default::default()
    };
    let probe = run_ui_latency_probe(&format!("http://{addr}"), &opts)
        .await
        .expect("probe");
    server.abort();
    let _ = server.await;

    if !probe.cdp_available || probe.probe_error.is_some() {
        return;
    }

    assert!(read_hits.load(Ordering::SeqCst) >= 1, "POST /stores/default/api/v1/read must pass through");
    assert!(table_revs_hits.load(Ordering::SeqCst) >= 1, "POST /stores/default/api/v1/table_revs must pass through");
    assert!(query_hits.load(Ordering::SeqCst) >= 1, "POST /stores/default/api/v1/query must pass through");
    assert_eq!(commit_hits.load(Ordering::SeqCst), 0, "POST /stores/default/api/v1/commit must be blocked");
    assert_eq!(probe.blocked_mutations, 1, "only commit must be blocked: {probe:?}");

    let cold = probe.cold_loads.first().expect("cold load");
    assert!(cold.first_msg_ms.is_some(), "first_msg_ms must populate once /stores/default/api/v1/read passes through: {cold:?}");
    let wire = cold.api_wire_bytes.expect("api_wire_bytes");
    assert!(
        (3_000..8_000).contains(&wire),
        "apiWireBytes must count /stores/default/api/v1/{{read,table_revs,query}} (~3.1 KiB) and exclude 8 KiB SSE/trace streams, got {wire}"
    );
}

#[test]
fn init_probe_js_api_resource_classification_handles_stores_prefix_and_sse_exclusions() {
    let cdp_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ui_latency_health/cdp.rs");
    let Ok(cdp_src) = fs::read_to_string(&cdp_path) else {
        // Hermetic remote test sandboxes may omit `src/` from integration-test runfiles;
        // the INIT_PROBE_JS contract is also checked in `cdp.rs` unit tests and live CDP.
        return;
    };
    let start = cdp_src
        .find("const INIT_PROBE_JS: &str = r#\"")
        .expect("INIT_PROBE_JS start")
        + "const INIT_PROBE_JS: &str = r#\"".len();
    let end = cdp_src[start..]
        .find("\"#;")
        .expect("INIT_PROBE_JS end")
        + start;
    let probe_js = &cdp_src[start..end];

    let mut node_cands: Vec<std::path::PathBuf> = vec![
        std::path::PathBuf::from("node"),
        std::path::PathBuf::from("/usr/bin/node"),
        std::path::PathBuf::from("/usr/local/bin/node"),
    ];
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let home = std::path::PathBuf::from(home);
        node_cands.push(home.join(".linuxbrew/bin/node"));
        node_cands.push(home.join(".linuxbrew/opt/node/bin/node"));
    }
    let node_bin = node_cands
        .into_iter()
        .find(|b| std::process::Command::new(b).arg("--version").output().is_ok());
    let Some(node) = node_bin else {
        return;
    };

    let harness = r#"
const probeSrc = process.env.PROBE_JS;
const resources = JSON.parse(process.env.RESOURCES_JSON);
const fcpMs = Number(process.env.FCP_MS);
const listeners = {};
globalThis.location = { origin: 'http://127.0.0.1:7700', href: 'http://127.0.0.1:7700/' };
globalThis.window = globalThis;
globalThis.addEventListener = (k, fn) => { listeners[k] = fn; };
globalThis.requestAnimationFrame = (fn) => { fn(fcpMs); return 1; };
globalThis.MutationObserver = class { observe() {} };
globalThis.document = {
  getElementById: () => null,
  querySelector: () => null,
  querySelectorAll: () => [],
};
globalThis.performance = {
  now: () => fcpMs + 50,
  getEntriesByType: (t) => {
    if (t === 'navigation') return [{ responseStart: 5 }];
    if (t === 'paint') return [{ name: 'first-contentful-paint', startTime: fcpMs }];
    if (t === 'resource') return resources;
    return [];
  },
};
new Function(probeSrc)();
const snap = window.__impLatProbe.snapshot();
process.stdout.write(JSON.stringify({
  apiWireBytes: snap.apiWireBytes,
  prePaintApiAwaits: snap.prePaintApiAwaits,
  prePaintApiUrls: snap.prePaintApiUrls,
}));
"#;

    let resources = json!([
        { "name": "http://127.0.0.1:7700/stores/default/api/v1/read?x=1", "initiatorType": "fetch", "encodedBodySize": 1200, "transferSize": 1200, "responseEnd": 40 },
        { "name": "http://127.0.0.1:7700/stores/team_1-a/api/v1/query", "initiatorType": "fetch", "encodedBodySize": 800, "transferSize": 800, "responseEnd": 120 },
        { "name": "http://127.0.0.1:7700/api/v1/table_revs", "initiatorType": "xmlhttprequest", "encodedBodySize": 300, "transferSize": 300, "responseEnd": 150 },
        { "name": "http://127.0.0.1:7700/api/mvp/plugins", "initiatorType": "fetch", "encodedBodySize": 500, "transferSize": 500, "responseEnd": 30 },
        { "name": "http://127.0.0.1:7700/api/events", "initiatorType": "fetch", "encodedBodySize": 9000, "transferSize": 9000, "responseEnd": 20 },
        { "name": "http://127.0.0.1:7700/api/v1/events", "initiatorType": "fetch", "encodedBodySize": 9000, "transferSize": 9000, "responseEnd": 20 },
        { "name": "http://127.0.0.1:7700/api/v1/traces/stream", "initiatorType": "fetch", "encodedBodySize": 9000, "transferSize": 9000, "responseEnd": 20 },
        { "name": "http://127.0.0.1:7700/stores/default/api/events", "initiatorType": "fetch", "encodedBodySize": 9000, "transferSize": 9000, "responseEnd": 20 },
        { "name": "http://127.0.0.1:7700/stores/default/api/v1/events", "initiatorType": "fetch", "encodedBodySize": 9000, "transferSize": 9000, "responseEnd": 20 },
        { "name": "http://127.0.0.1:7700/stores/default/api/v1/traces/stream", "initiatorType": "fetch", "encodedBodySize": 9000, "transferSize": 9000, "responseEnd": 20 },
        { "name": "http://127.0.0.1:7700/stores/a/b/api/v1/read", "initiatorType": "fetch", "encodedBodySize": 7777, "transferSize": 7777, "responseEnd": 20 },
        { "name": "http://127.0.0.1:7700/assets/app.js", "initiatorType": "fetch", "encodedBodySize": 4444, "transferSize": 4444, "responseEnd": 20 }
    ]);

    let out = std::process::Command::new(node)
        .arg("-e")
        .arg(harness)
        .env("PROBE_JS", probe_js)
        .env("RESOURCES_JSON", resources.to_string())
        .env("FCP_MS", "50")
        .output()
        .expect("run node harness");
    assert!(
        out.status.success(),
        "node harness failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("parse harness output");
    // 1200 (/stores/default/api/v1/read) + 800 (/stores/team_1-a/api/v1/query) + 300 (/api/v1/table_revs) + 500 (/api/mvp/plugins) = 2800.
    assert_eq!(parsed["apiWireBytes"].as_u64(), Some(2800), "parsed={parsed}");
    // Pre-paint (responseEnd <= 50) non-SSE API fetches: /stores/default/api/v1/read (40) + /api/mvp/plugins (30) = 2.
    assert_eq!(parsed["prePaintApiAwaits"].as_u64(), Some(2), "parsed={parsed}");
    let urls: Vec<&str> = parsed["prePaintApiUrls"]
        .as_array()
        .expect("prePaintApiUrls")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(
        urls,
        vec![
            "api:/stores/default/api/v1/read",
            "api:/api/mvp/plugins"
        ]
    );
}
