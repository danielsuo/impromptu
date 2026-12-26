//! Deterministic unit and integration tests for the standing `cycle-time-health` and
//! `ui-latency-health` Flywheel health-check suites.

use axum::http::{header, HeaderMap, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use impromptu_core::child::is_pid_alive;
use impromptu_flywheel::cycle_time_health::{
    RULE_COLD_REDISPATCH, RULE_CYCLE_TIME_INSUFFICIENT_DATA, RULE_CYCLE_TIME_P50, RULE_HUNG_TURNS,
    RULE_PEEL_RATE, RULE_VERIFIER_P90, RULE_VERIFIER_SHARE,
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
    store_table, Caller, MemoryBackend, NodePutReq, NodeQuery, Store, StoreBackend,
};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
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

    let conn = Connection::open(&store_db).expect("open store.db");
    conn.execute_batch(
        "CREATE TABLE nodes (id TEXT PRIMARY KEY, tags TEXT NOT NULL, owner TEXT NOT NULL, body TEXT NOT NULL, version INTEGER NOT NULL, updated_at INTEGER NOT NULL, deleted INTEGER NOT NULL DEFAULT 0);
         CREATE TABLE node_tag_index (tag TEXT NOT NULL, node_id TEXT NOT NULL, PRIMARY KEY (tag, node_id));
         CREATE TABLE events (seq INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, actor TEXT NOT NULL, target TEXT NOT NULL, payload TEXT NOT NULL, created_at INTEGER NOT NULL);",
    )
    .expect("schema");

    // Verify missing telemetry.db / traces.db are NOT created and fail open cleanly.
    let opts = CycleTimeAuditOptions {
        now_ms: Some(BASE_NOW_MS),
        min_shell_samples: 4,
        min_verifier_samples: 2,
        extra_verifier_patterns: vec!["custom-ci test".to_string()],
        ..Default::default()
    };
    let empty_rep = evaluate_cycle_time_sqlite_path(&store_db, &opts).expect("empty sqlite");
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
        ("c1", "bash verifiers/doctor.sh --strict", 100_000i64),
        ("c2", "bash verifiers/pre_push_audit.sh --fast", 200_000),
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

    let sql_rep = evaluate_cycle_time_sqlite_path(&store_db, &opts).expect("sql rep");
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

    assert!(cycle_time_health_suite_config(HealthGateMode::Triage).validate().is_ok());
    assert!(cycle_time_health_suite_config(HealthGateMode::Blocking).validate().is_err());
    assert!(ui_latency_health_suite_config(Some("http://127.0.0.1:8080"), HealthGateMode::Triage).validate().is_ok());
    assert!(ui_latency_health_suite_config(Some("http://127.0.0.1:8080"), HealthGateMode::Blocking).validate().is_err());
    assert!(ui_latency_health_suite_config(Some("file:///etc/passwd"), HealthGateMode::Triage).validate().is_err());

    let mut bad_ct = cycle_time_health_suite_config(HealthGateMode::Triage);
    bad_ct.check_cmd.extend(["--p50-warn-min".into(), "100".into(), "--p50-fail-min".into(), "90".into()]);
    assert!(bad_ct.validate().is_err());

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
