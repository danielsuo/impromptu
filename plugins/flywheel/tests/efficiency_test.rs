//! Behavioral tests for `plugins/flywheel::efficiency` (`runtime-efficiency` suite):
//! - low-sample guard (`N < min_samples`) and empty-store no-op,
//! - `Unavailable` capability honesty (missing `cache_read` / `requests_429_tracked == 0` never coerced to `0%`),
//! - disjoint token split (`input_uncached`, `cache_write`, `cache_read`, `output_visible`, `output_thought`),
//! - sub-5m mid-session cache bust & role/fleet cache hit drop (`EFF-KV-01`, `EFF-KV-02`),
//! - compaction thrash & post-compaction cooldown exemption (`EFF-KV-03`),
//! - R2+ rework/abandoned-task waste & per-landed-CL tokens (`EFF-KV-04`) + oversized `>=30k` step churn (`EFF-KV-05`),
//! - landing-time stage bottlenecks, review bounce, batch coalescing & repeated shift-left (`EFF-LAND-01..03`),
//! - provider/slot burn concentration, 429 retry amplification, TTFT miss penalty, failover hop bust & frontier mismatch (`EFF-PROV-01..05`),
//! - end-to-end `HealthReport` parity -> `run_health_suites` -> `FlywheelTriage` dedup & closed-loop resolution.

use impromptu_flywheel::{
    evaluate_runtime_efficiency, query_health_status, run_health_suites, EfficiencyAuditOptions,
    FlywheelConfig, HealthGateMode, HealthRunReq, HealthStatus, HealthSuiteConfig, HealthSuiteKind,
    RUNTIME_EFFICIENCY_KIND, RUNTIME_EFFICIENCY_SUITE_ID,
};
use impromptu_store::{
    store_table, Caller, MemoryBackend, NodePutReq, Store, StoreBackend,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;

store_table! {
    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    struct TestUsageRow {
        table: "usage_events",
        pk: event_id,
        versioned: false,
        columns: {
            event_id: Text,
            dedup_key: Option<Text>,
            ts_ms: Int,
            source_kind: Text,
            source_id: Text,
            precedence: Int,
            host: Text,
            agent_id: Text,
            session_id: Option<Text>,
            task_id: Option<Text>,
            provider: Text,
            endpoint: Text,
            bucket_key: Text,
            rollup_group: Option<Text>,
            model: Text,
            context_tier: Text,
            http_attempts: Int,
            completed_turns: Int,
            errors_429: Int,
            errors_other: Int,
            requests_429_tracked: Int,
            input_uncached: Option<Int>,
            cache_read: Option<Int>,
            cache_write_total: Option<Int>,
            input_tool_use: Option<Int>,
            output_visible: Option<Int>,
            output_thought: Option<Int>,
            billed_usd: Option<Real>,
            shadow_usd: Option<Real>,
            latency_ms: Option<Int>,
            ttft_ms: Option<Int>,
            payload: Json,
        },
        indexes: [
            unique idx_usage_events_dedup(dedup_key),
            idx_usage_events_ts(ts_ms, event_id),
        ],
    }
}

store_table! {
    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    struct TestQuotaProfileRow {
        table: "quota_profiles",
        pk: bucket_key,
        versioned: true,
        columns: {
            bucket_key: Text,
            provider: Option<Text>,
            surface: Option<Text>,
            bucket_id: Option<Text>,
            rollup_group: Option<Text>,
            display_name: Text,
            pool_kind: Text,
            sharing_scope: Text,
            stale_after_ms: Int,
            updated_ms: Int,
            errors_429_tracked: Bool,
            circuit_open_until_ms: Option<Int>,
            constraints: Json,
            health_signals: Option<Json>,
            meta: Option<Json>,
        },
        indexes: [],
    }
}

store_table! {
    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    struct TestModelRow {
        table: "models",
        pk: id,
        versioned: true,
        columns: {
            id: Text,
            provider: Text,
            tier: Text,
            display_name: Text,
            status: Text,
            available: Bool,
            cooldown_until: Option<Int>,
            last_error: Option<Text>,
            quota_pct: Option<Real>,
            bucket_id: Option<Text>,
            bucket_display_name: Option<Text>,
            surface: Option<Text>,
            sharing_scope: Option<Text>,
            reset_time: Option<Text>,
            capacity: Option<Int>,
            capacity_unit: Option<Text>,
            window: Option<Text>,
            no_limit: Bool,
            remaining_units_est: Option<Int>,
            max_tokens: Option<Int>,
            max_output_tokens: Option<Int>,
            metering: Option<Text>,
            probe_detail: Option<Text>,
            ttl_ms: Option<Int>,
            meta: Json,
        },
        indexes: [],
    }
}

fn mem_store() -> (Store, Caller) {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let store = Store::from_backend_unhooked(backend);
    let caller = Caller::human("alice").unwrap();
    (store, caller)
}

fn put_usage(tel: &Store, caller: &Caller, mut row: TestUsageRow) {
    if row.source_kind.is_empty() {
        row.source_kind = "live_turn".into();
    }
    if row.source_id.is_empty() {
        row.source_id = "live".into();
    }
    if row.precedence == 0 {
        row.precedence = 3;
    }
    if row.host.is_empty() {
        row.host = "local".into();
    }
    if row.session_id.is_none() {
        row.session_id = Some(row.agent_id.clone());
    }
    if row.provider.is_empty() {
        row.provider = "acme_provider".into();
    }
    if row.endpoint.is_empty() {
        row.endpoint = row.provider.clone();
    }
    if row.context_tier.is_empty() {
        row.context_tier = "standard".into();
    }
    if row.payload.is_null() {
        row.payload = json!({});
    }
    tel.ensure_record_table::<TestUsageRow>().unwrap();
    tel.table_put(caller, &row, None, true).unwrap();
}

fn insert_usage(
    tel: &Store,
    caller: &Caller,
    id: &str,
    ts_ms: i64,
    agent_id: &str,
    model_and_bucket: (&str, &str),
    tokens: (Option<i64>, Option<i64>, Option<i64>),
) {
    put_usage(
        tel,
        caller,
        TestUsageRow {
            event_id: id.into(),
            ts_ms,
            agent_id: agent_id.into(),
            model: model_and_bucket.0.into(),
            bucket_key: model_and_bucket.1.into(),
            http_attempts: 1,
            completed_turns: 1,
            requests_429_tracked: 1,
            input_uncached: tokens.0,
            cache_read: tokens.1,
            cache_write_total: tokens.2,
            output_visible: Some(200),
            output_thought: Some(400),
            ttft_ms: Some(2000),
            ..Default::default()
        },
    );
}

fn insert_model(store: &Store, caller: &Caller, row: TestModelRow) {
    store.ensure_record_table::<TestModelRow>().unwrap();
    store.table_put(caller, &row, None, true).unwrap();
}

fn current_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[test]
fn low_sample_and_empty_store_produce_honest_pass_with_no_fabricated_metrics() {
    let (store, caller) = mem_store();
    let now = current_now_ms();
    let tel = store.open_sibling("telemetry.db").unwrap().unwrap();
    // Only 3 samples (< default min_samples=20).
    for i in 0..3 {
        insert_usage(
            &tel,
            &caller,
            &format!("ev-{i}"),
            now - 10_000 + i * 1_000,
            "worker-t1",
            ("model-a-high", "b1"),
            (Some(50_000), Some(0), None),
        );
    }

    let report = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            now_ms: Some(now),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(report.schema_version, 1);
    assert_eq!(report.suite_id, RUNTIME_EFFICIENCY_SUITE_ID);
    assert_eq!(report.kind, RUNTIME_EFFICIENCY_KIND);
    assert_eq!(report.status, HealthStatus::Pass);
    assert!(report.violations.is_empty(), "low sample must emit 0 violations: {:?}", report.violations);
    assert!(
        report.metrics.iter().all(|m| m.id != "cache_hit_rate_pct" && m.id != "rate_429_pct"),
        "low-sample / unavailable metrics must be omitted, not fabricated: {:?}",
        report.metrics
    );
}

#[test]
fn unavailable_cache_and_429_fields_never_coerce_to_zero() {
    let (store, caller) = mem_store();
    let now = current_now_ms();
    let tel = store.open_sibling("telemetry.db").unwrap().unwrap();
    for i in 0..25 {
        put_usage(
            &tel,
            &caller,
            TestUsageRow {
                event_id: format!("unavail-{i}"),
                ts_ms: now - 50_000 + i * 1_000,
                agent_id: "worker-t1".into(),
                provider: "transcript_provider".into(),
                bucket_key: "b-untracked".into(),
                model: "model-x".into(),
                http_attempts: 1,
                completed_turns: 1,
                requests_429_tracked: 0,
                input_uncached: Some(10_000),
                cache_read: None,
                output_visible: Some(100),
                ..Default::default()
            },
        );
    }

    let report = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            now_ms: Some(now),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(report.status, HealthStatus::Pass);
    assert!(report.violations.is_empty(), "{:?}", report.violations);
    assert!(
        report
            .metrics
            .iter()
            .all(|m| m.id != "cache_hit_rate_pct" && m.id != "rate_429_pct"),
        "must never coerce missing cache_read or untracked 429s to 0%: {:?}",
        report.metrics
    );
}

#[test]
fn detects_sub5m_cache_bust_cache_hit_drop_compaction_thrash_and_step_churn() {
    let (store, caller) = mem_store();
    let now = current_now_ms() + 1_000;
    let tel = store.open_sibling("telemetry.db").unwrap().unwrap();

    // Prior window (~30h ago): healthy 96% cache hit rate (25 calls).
    for i in 0..25 {
        insert_usage(
            &tel,
            &caller,
            &format!("prior-{i}"),
            now - 30 * 3_600_000 + i * 20_000,
            "worker-prior",
            ("slot-a-high", "b-slot-a"),
            (Some(4_000), Some(96_000), None),
        );
    }

    // Current window: 24 calls with sub-5m cache busts + >=30k uncached spikes + disjoint cache_write.
    // Call 0 sets 100k prefix; Call 1..12 bust (< 80k cache_read within 300s) and have >=30k uncached.
    for i in 0..24 {
        let tokens = if i % 3 == 0 {
            (Some(4_000), Some(96_000), Some(0))
        } else {
            // Bust: cache_read = 20_000 (< 80% of 100k), uncached = 40_000, cache_write = 10_000
            (Some(40_000), Some(20_000), Some(10_000))
        };
        insert_usage(
            &tel,
            &caller,
            &format!("cur-{i}"),
            now - 1_200_000 + i * 30_000,
            if i < 12 { "worker-a" } else { "worker-b" },
            ("slot-a-high", "b-slot-a"),
            tokens,
        );
    }

    // Emit compaction thrash on worker-a / worker-b (4 compactions / 2 agents = 2.0x > 1.5x,
    // placed outside the 60s window before call steps or checking limit_reached).
    for i in 0..4 {
        store
            .emit_event(
                &caller,
                "compaction.done",
                "agent:worker-a",
                Some(json!({ "agent_id": "worker-a", "freed_tokens": 20_000 })),
            )
            .unwrap();
        let _ = i;
    }

    let report = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            window_hours: 24,
            min_samples: 10,
            min_task_samples: 2,
            now_ms: Some(now),
        },
    )
    .unwrap();
    assert_eq!(report.status, HealthStatus::Fail);
    let fps: Vec<&str> = report.violations.iter().map(|v| v.fingerprint.as_str()).collect();
    assert!(fps.contains(&"eff:kv:cache_hit_drop:fleet"), "fps={fps:?}");
    assert!(fps.contains(&"eff:kv:sub5m_cache_bust:slot-a-high"), "fps={fps:?}");
    assert!(fps.contains(&"eff:kv:compaction_thrash"), "fps={fps:?}");
    assert!(fps.contains(&"eff:kv:oversized_step_churn"), "fps={fps:?}");

    // Disjoint verification: cache_hit = 1,088,000 / (1,088,000 + 864,000) = 55.738%
    let hit = report
        .metrics
        .iter()
        .find(|m| m.id == "cache_hit_rate_pct")
        .unwrap();
    assert!(hit.value > 50.0 && hit.value < 60.0, "unexpected disjoint hit={}", hit.value);
}

#[test]
fn detects_rework_waste_landing_bottlenecks_review_bounce_and_provider_imbalance() {
    let (store, caller) = mem_store();
    let now = current_now_ms() + 1_000;
    let tel = store.open_sibling("telemetry.db").unwrap().unwrap();

    // Seed 2 available models in the same provider: slot-a-high + slot-b-medium (idle!).
    insert_model(
        &store,
        &caller,
        TestModelRow {
            id: "slot-a-high".into(),
            provider: "acme".into(),
            tier: "frontier".into(),
            display_name: "slot-a-high".into(),
            status: "ready".into(),
            available: true,
            quota_pct: Some(100.0),
            bucket_id: Some("b-slot-a".into()),
            no_limit: true,
            ..Default::default()
        },
    );
    insert_model(
        &store,
        &caller,
        TestModelRow {
            id: "slot-b-medium".into(),
            provider: "acme".into(),
            tier: "medium".into(),
            display_name: "slot-b-medium".into(),
            status: "ready".into(),
            available: true,
            quota_pct: Some(100.0),
            bucket_id: Some("b-slot-b".into()),
            no_limit: true,
            ..Default::default()
        },
    );
    tel.ensure_record_table::<TestQuotaProfileRow>().unwrap();
    tel.table_put(
        &caller,
        &TestQuotaProfileRow {
            bucket_key: "b-slot-b".into(),
            provider: Some("acme".into()),
            surface: Some("api".into()),
            bucket_id: Some("b-slot-b".into()),
            display_name: "Slot B".into(),
            pool_kind: "model".into(),
            sharing_scope: "shared_pool".into(),
            stale_after_ms: 900_000,
            constraints: json!([{ "kind": "unmetered", "id": "unmetered" }]),
            updated_ms: now,
            ..Default::default()
        },
        None,
        true,
    )
    .unwrap();

    // Create 6 lightweight UI tasks pinned to slot-a-high:
    // - 5 landed CLs with slow queue/promote bottlenecks (> 45m p90)
    // - 1 blocked task with heavy wasted tokens (> 12% waste)
    for i in 0..6 {
        let tid = format!("task-{i}");
        let created = now - 150 * 60_000;
        let dispatched = created + 60 * 60_000; // 60m queue!
        let approved = dispatched + 20 * 60_000;
        let submitted = approved + 55 * 60_000; // 55m promote!
        let is_blocked = i == 5;
        let body = if is_blocked {
            json!({
                "title": format!("UI css polish #{i}"),
                "status": "blocked",
                "created_ms": created,
                "dispatched_at_ms": dispatched,
                "updated_at_ms": now - 1_000,
                "dispatched_model": "slot-a-high",
                "dispatched_workers": [format!("worker-{tid}")],
            })
        } else {
            json!({
                "title": format!("UI css polish #{i}"),
                "status": "done",
                "created_ms": created,
                "dispatched_at_ms": dispatched,
                "approved_at_ms": approved,
                "submitted_at_ms": submitted,
                "submitted_cl": 1000 + i,
                "updated_at_ms": submitted,
                "dispatched_model": "slot-a-high",
                "dispatched_workers": [format!("worker-{tid}"), format!("worker-{tid}-a2")],
            })
        };
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(tid),
                    tags: vec!["task".into(), "ui".into()],
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    }

    // Seed 5 reviews with 2 changes verdicts (40% bounce rate > 20%).
    for i in 0..5 {
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(format!("review-{i}")),
                    tags: vec!["review".into()],
                    body: json!({
                        "task_id": format!("task-{i}"),
                        "verdict": if i < 2 { "changes" } else { "approve" },
                        "created_ms": now - 30 * 60_000,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    // Seed 3 repeated `task_dispatch.failed` events with same toolchain failure signature.
    for i in 0..3 {
        store
            .emit_event(
                &caller,
                "task_dispatch.failed",
                "role:lead",
                Some(json!({ "task_id": format!("task-{i}"), "reason": "env: 'node': No such file or directory" })),
            )
            .unwrap();
    }

    // Seed usage: 100% on slot-a-high (slot-b-medium idle!), including:
    // - warm vs cold TTFT miss penalty (2000ms vs 20000ms = 10x)
    // - 429s + retry amplification (2 errors_429 / 20 tracked = 10%)
    // - retry -a2 waste + blocked task-5 waste (> 12%)
    // - failover hop from slot-a-high -> slot-b-medium -> back? Keep slot-b at <10%!
    for i in 0..24 {
        let is_cold = i < 4;
        let is_429 = i < 2;
        let is_retry = i < 4;
        let agent = if i < 4 {
            "worker-task-0-a2"
        } else if i < 8 {
            "worker-task-5"
        } else {
            "worker-task-1"
        };
        put_usage(
            &tel,
            &caller,
            TestUsageRow {
                event_id: format!("u-{i}"),
                ts_ms: now - 1_000_000 + i * 20_000,
                agent_id: agent.into(),
                provider: "acme".into(),
                bucket_key: "b-slot-a".into(),
                model: "slot-a-high".into(),
                http_attempts: if is_retry { 2 } else { 1 },
                completed_turns: 1,
                errors_429: i64::from(is_429),
                requests_429_tracked: 1,
                input_uncached: Some(if is_cold { 80_000 } else { 2_000 }),
                cache_read: Some(if is_cold { 2_000 } else { 98_000 }),
                output_visible: Some(200),
                output_thought: Some(400),
                ttft_ms: Some(if is_cold { 20_000 } else { 2_000 }),
                ..Default::default()
            },
        );
    }
    // Also test failover hop cache bust on a separate small session (< 5% share so slot-b stays <10%).
    put_usage(
        &tel,
        &caller,
        TestUsageRow {
            event_id: "hop-0".into(),
            ts_ms: now - 200_000,
            agent_id: "agent-hop".into(),
            provider: "acme".into(),
            bucket_key: "b-slot-a".into(),
            model: "slot-a-high".into(),
            http_attempts: 1,
            completed_turns: 1,
            requests_429_tracked: 1,
            input_uncached: Some(2_000),
            cache_read: Some(98_000),
            output_visible: Some(100),
            output_thought: Some(100),
            ttft_ms: Some(2000),
            ..Default::default()
        },
    );
    put_usage(
        &tel,
        &caller,
        TestUsageRow {
            event_id: "hop-1".into(),
            ts_ms: now - 150_000,
            agent_id: "agent-hop".into(),
            provider: "acme".into(),
            bucket_key: "b-slot-b".into(),
            model: "slot-b-medium".into(),
            http_attempts: 1,
            completed_turns: 1,
            requests_429_tracked: 1,
            input_uncached: Some(90_000),
            cache_read: Some(10_000),
            output_visible: Some(100),
            output_thought: Some(100),
            ttft_ms: Some(20000),
            ..Default::default()
        },
    );

    let report = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            window_hours: 24,
            min_samples: 10,
            min_task_samples: 5,
            now_ms: Some(now),
        },
    )
    .unwrap();
    let fps: Vec<&str> = report.violations.iter().map(|v| v.fingerprint.as_str()).collect();
    assert!(fps.contains(&"eff:kv:rework_and_abandoned_waste"), "fps={fps:?}");
    assert!(fps.contains(&"eff:land:stage_bottleneck:queue"), "fps={fps:?}");
    assert!(fps.contains(&"eff:land:stage_bottleneck:promote"), "fps={fps:?}");
    assert!(fps.contains(&"eff:land:review_bounce_spike"), "fps={fps:?}");
    assert!(fps.contains(&"eff:land:repeated_shift_left:missing_toolchain_or_binary"), "fps={fps:?}");
    assert!(fps.contains(&"eff:prov:slot_imbalance:slot-a-high"), "fps={fps:?}");
    assert!(fps.contains(&"eff:prov:rate_429_spike:b-slot-a"), "fps={fps:?}");
    assert!(fps.contains(&"eff:prov:ttft_miss_penalty:slot-a-high"), "fps={fps:?}");
    assert!(fps.contains(&"eff:prov:failover_cache_bust"), "fps={fps:?}");
    assert!(fps.contains(&"eff:prov:frontier_tier_mismatch"), "fps={fps:?}");
    assert_eq!(report.status, HealthStatus::Fail);
}

#[tokio::test]
async fn health_report_feeds_flywheel_triage_dedup_and_closed_loop_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let report_path = dir.path().join("report.json");
    let script_path = dir.path().join("emit_report.sh");
    std::fs::write(
        &script_path,
        format!("#!/bin/sh\ncat \"{}\"\n", report_path.display()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script_path, perms).unwrap();
    }

    let (store, caller) = mem_store();
    let now = current_now_ms() + 1_000;
    let tel = store.open_sibling("telemetry.db").unwrap().unwrap();
    for i in 0..20 {
        insert_usage(
            &tel,
            &caller,
            &format!("bad-{i}"),
            now - 100_000 + i * 1_000,
            "worker-x",
            ("slot-a-high", "b-slot-a"),
            (Some(40_000), Some(10_000), None),
        );
    }

    // Generate failing HealthReport from evaluate_runtime_efficiency and feed into run_health_suites.
    let bad_report = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            min_samples: 10,
            now_ms: Some(now),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(bad_report.status, HealthStatus::Fail);
    assert!(!bad_report.violations.is_empty());
    std::fs::write(&report_path, serde_json::to_string_pretty(&bad_report).unwrap()).unwrap();

    let cfg = FlywheelConfig {
        enabled: true,
        sources: vec![impromptu_flywheel::FlywheelSourceConfig {
            id: "self".into(),
            kind: Some("self".into()),
            ..Default::default()
        }],
        health: impromptu_flywheel::HealthConfig {
            enabled: true,
            suites: vec![HealthSuiteConfig {
                id: RUNTIME_EFFICIENCY_SUITE_ID.into(),
                label: Some("Runtime Efficiency".into()),
                kind: HealthSuiteKind::Runtime,
                check_cmd: vec![script_path.display().to_string(), "--store".into(), "<store>".into()],
                gate: HealthGateMode::Triage,
                schedule_cron: Some("0 */6 * * *".into()),
                ..HealthSuiteConfig::default()
            }],
            ..Default::default()
        },
        ..Default::default()
    };

    // Run 1 with explicit req.store_path (exercises `<store>` placeholder resolution): emits triage bindings.
    let r1 = run_health_suites(
        &store,
        &caller,
        &cfg,
        &HealthRunReq {
            force: true,
            store_path: Some(dir.path().join("store.db").display().to_string()),
            ..Default::default()
        },
        now,
    )
    .await
    .unwrap();
    let expected_error_rules: usize = bad_report
        .violations
        .iter()
        .filter(|v| v.severity == impromptu_flywheel::HealthSeverity::Error)
        .map(|v| v.gate_id.trim())
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    assert!(
        expected_error_rules >= 1,
        "expected >= 1 error rule in bad_report: {:?}",
        bad_report.violations
    );
    assert_eq!(r1.suites_run, 1);
    assert_eq!(r1.triage_emitted, expected_error_rules);

    // Run 2 with identical violations -> ZERO duplicate triage findings.
    let r2 = run_health_suites(
        &store,
        &caller,
        &cfg,
        &HealthRunReq {
            force: true,
            store_path: Some(dir.path().join("store.db").display().to_string()),
            ..Default::default()
        },
        now + 60_000,
    )
    .await
    .unwrap();
    assert_eq!(r2.triage_emitted, 0);
    assert_eq!(r2.triage_resolved, 0);

    // Simulate efficiency fix landing: subsequent window has healthy 96% cache hit rate -> 0 violations!
    let later = now + 25 * 3_600_000;
    for i in 0..20 {
        insert_usage(
            &tel,
            &caller,
            &format!("good-{i}"),
            later - 100_000 + i * 1_000,
            "worker-y",
            ("slot-a-high", "b-slot-a"),
            (Some(2_000), Some(98_000), None),
        );
    }
    let good_report = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            min_samples: 10,
            now_ms: Some(later),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(good_report.status, HealthStatus::Pass);
    assert!(good_report.violations.is_empty(), "{:?}", good_report.violations);
    std::fs::write(&report_path, serde_json::to_string_pretty(&good_report).unwrap()).unwrap();

    // Run 3: closes all previously opened triage bindings cleanly!
    let r3 = run_health_suites(
        &store,
        &caller,
        &cfg,
        &HealthRunReq {
            force: true,
            store_path: Some(dir.path().join("store.db").display().to_string()),
            ..Default::default()
        },
        later,
    )
    .await
    .unwrap();
    assert_eq!(r3.triage_resolved, expected_error_rules);

    let status = query_health_status(&store, &cfg, later).unwrap();
    assert_eq!(status.suites[0].last_status, "pass");
    assert_eq!(status.suites[0].open_triage_count, 0);
}

store_table! {
    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    struct TestQuotaSnapshotRow {
        table: "quota_snapshots",
        pk: id,
        versioned: false,
        columns: {
            id: Text,
            bucket_key: Text,
            constraint_id: Text,
            ts_ms: Int,
            remaining_fraction: Option<Real>,
            remaining_units: Option<Real>,
            limit_units: Option<Real>,
            errors_429: Int,
            meta: Option<Json>,
        },
        indexes: [idx_quota_snapshots_ts(ts_ms, id)],
    }
}

#[test]
fn mixed_cache_capable_and_unavailable_calls_do_not_deflate_hit_rate() {
    let (store, caller) = mem_store();
    let now = current_now_ms() + 1_000;
    let tel = store.open_sibling("telemetry.db").unwrap().unwrap();

    for i in 0..25 {
        insert_usage(
            &tel,
            &caller,
            &format!("cap-{i}"),
            now - 500_000 + i * 1_000,
            "worker-cap",
            ("slot-a", "b-a"),
            (Some(5_000), Some(95_000), None),
        );
    }
    for i in 0..25 {
        insert_usage(
            &tel,
            &caller,
            &format!("nocap-{i}"),
            now - 400_000 + i * 1_000,
            "worker-nocap",
            ("slot-b", "b-b"),
            (Some(20_000), None, None),
        );
    }

    let report = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            min_samples: 10,
            now_ms: Some(now),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(report.status, HealthStatus::Pass, "{:?}", report.violations);
    assert!(report.violations.is_empty(), "{:?}", report.violations);
    let hit = report
        .metrics
        .iter()
        .find(|m| m.id == "cache_hit_rate_pct")
        .unwrap();
    assert!((hit.value - 95.0).abs() < 0.01, "expected 95.0%, got {}", hit.value);
}

#[tokio::test]
async fn slight_drift_and_91_pct_pass_windows_do_not_fail_run_health_suites_ratchet() {
    let dir = tempfile::tempdir().unwrap();
    let report_path = dir.path().join("report.json");
    let script_path = dir.path().join("emit_report.sh");
    std::fs::write(
        &script_path,
        format!("#!/bin/sh\ncat \"{}\"\n", report_path.display()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script_path, perms).unwrap();
    }

    let (store, caller) = mem_store();
    let now = current_now_ms() + 1_000;
    let tel = store.open_sibling("telemetry.db").unwrap().unwrap();
    // Prior window: 97.0%; current window: 91.5% (above EFF-KV-01 warn floor, wait: delta is 5.5pp,
    // so test 97.0% -> 96.9% first, then isolated 91.5% without prior).
    for i in 0..15 {
        insert_usage(
            &tel,
            &caller,
            &format!("prior-{i}"),
            now - 30 * 3_600_000 + i * 1_000,
            "worker-x",
            ("slot-a", "b-a"),
            (Some(3_000), Some(97_000), None),
        );
    }
    for i in 0..15 {
        insert_usage(
            &tel,
            &caller,
            &format!("cur-{i}"),
            now - 100_000 + i * 1_000,
            "worker-x",
            ("slot-a", "b-a"),
            (Some(3_100), Some(96_900), None),
        );
    }
    let drift_report = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            min_samples: 10,
            now_ms: Some(now),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(drift_report.status, HealthStatus::Pass);
    assert!(
        drift_report
            .metrics
            .iter()
            .find(|m| m.id == "cache_hit_rate_pct")
            .unwrap()
            .baseline
            .is_none()
    );
    std::fs::write(&report_path, serde_json::to_string_pretty(&drift_report).unwrap()).unwrap();

    let cfg = FlywheelConfig {
        enabled: true,
        health: impromptu_flywheel::HealthConfig {
            enabled: true,
            suites: vec![HealthSuiteConfig {
                id: RUNTIME_EFFICIENCY_SUITE_ID.into(),
                kind: HealthSuiteKind::Runtime,
                check_cmd: vec![script_path.display().to_string()],
                gate: HealthGateMode::Triage,
                ..HealthSuiteConfig::default()
            }],
            ..Default::default()
        },
        ..Default::default()
    };
    let res = run_health_suites(&store, &caller, &cfg, &HealthRunReq { force: true, ..Default::default() }, now)
        .await
        .unwrap();
    assert_eq!(res.failures, 0);
    assert!(res.results[0].ratchet_ok);

    // Also verify a cold-start 91.5% window passes without a hardcoded 92.0 baseline failure.
    let (store2, caller2) = mem_store();
    let tel2 = store2.open_sibling("telemetry.db").unwrap().unwrap();
    for i in 0..15 {
        insert_usage(
            &tel2,
            &caller2,
            &format!("c91-{i}"),
            now - 100_000 + i * 1_000,
            "worker-y",
            ("slot-a", "b-a"),
            (Some(8_500), Some(91_500), None),
        );
    }
    let rep91 = evaluate_runtime_efficiency(
        &store2,
        &EfficiencyAuditOptions {
            min_samples: 10,
            now_ms: Some(now),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(rep91.status, HealthStatus::Pass);
    std::fs::write(&report_path, serde_json::to_string_pretty(&rep91).unwrap()).unwrap();
    let res91 = run_health_suites(&store2, &caller2, &cfg, &HealthRunReq { force: true, ..Default::default() }, now)
        .await
        .unwrap();
    assert_eq!(res91.failures, 0);
    assert!(res91.results[0].ratchet_ok);
}

#[test]
fn models_bucket_key_join_multi_constraint_snapshots_and_unknown_quota_honesty() {
    let (store, caller) = mem_store();
    let now = current_now_ms() + 1_000;
    let tel = store.open_sibling("telemetry.db").unwrap().unwrap();
    tel.ensure_record_table::<TestQuotaSnapshotRow>().unwrap();

    // Primary busy model + 2 non-headroom siblings (multi-constraint depleted + unknown quota).
    insert_model(
        &store,
        &caller,
        TestModelRow {
            id: "slot-a-high".into(),
            provider: "acme".into(),
            tier: "frontier".into(),
            available: true,
            no_limit: true,
            meta: json!({ "bucket_key": "acme:api:b-a" }),
            ..Default::default()
        },
    );
    insert_model(
        &store,
        &caller,
        TestModelRow {
            id: "slot-b-depleted".into(),
            provider: "acme".into(),
            tier: "medium".into(),
            available: true,
            bucket_id: Some("b-depleted".into()),
            surface: Some("api".into()),
            no_limit: false,
            meta: json!({ "bucket_key": "acme:api:b-depleted" }),
            ..Default::default()
        },
    );
    insert_model(
        &store,
        &caller,
        TestModelRow {
            id: "slot-c-unknown".into(),
            provider: "acme".into(),
            tier: "medium".into(),
            available: true,
            quota_pct: None,
            no_limit: false,
            meta: json!({ "bucket_key": "acme:api:b-unknown" }),
            ..Default::default()
        },
    );

    // Depleted sibling has TWO constraints: `rpm` = 0.90 AND `daily` = 0/100 (0.0).
    tel.table_put(
        &caller,
        &TestQuotaSnapshotRow {
            id: "acme:api:b-depleted:rpm:1".into(),
            bucket_key: "acme:api:b-depleted".into(),
            constraint_id: "rpm".into(),
            ts_ms: now - 10_000,
            remaining_fraction: Some(0.90),
            ..Default::default()
        },
        None,
        true,
    )
    .unwrap();
    tel.table_put(
        &caller,
        &TestQuotaSnapshotRow {
            id: "acme:api:b-depleted:daily:1".into(),
            bucket_key: "acme:api:b-depleted".into(),
            constraint_id: "daily".into(),
            ts_ms: now - 5_000,
            remaining_fraction: None,
            remaining_units: Some(0.0),
            limit_units: Some(100.0),
            ..Default::default()
        },
        None,
        true,
    )
    .unwrap();

    for i in 0..15 {
        put_usage(
            &tel,
            &caller,
            TestUsageRow {
                event_id: format!("u-{i}"),
                ts_ms: now - 200_000 + i * 1_000,
                agent_id: format!("worker-task-{i}"),
                provider: "acme".into(),
                bucket_key: "acme:api:b-a".into(),
                model: "slot-a-high".into(),
                http_attempts: 1,
                completed_turns: 1,
                requests_429_tracked: 1,
                input_uncached: Some(2_000),
                cache_read: Some(98_000),
                ..Default::default()
            },
        );
    }
    for i in 0..6 {
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(format!("task-{i}")),
                    tags: vec!["task".into(), "ui".into()],
                    body: json!({
                        "title": format!("UI polish {i}"),
                        "status": "done",
                        "updated_at_ms": now - 5_000,
                        "dispatched_model": "slot-a-high",
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    // Neither EFF-PROV-01 nor EFF-PROV-05 may fire when siblings are depleted or unknown!
    let rep1 = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            min_samples: 10,
            min_task_samples: 5,
            now_ms: Some(now),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        rep1.violations.iter().all(|v| v.gate_id != "EFF-PROV-01" && v.gate_id != "EFF-PROV-05"),
        "depleted/unknown siblings must not count as idle headroom: {:?}",
        rep1.violations
    );

    // Now add a genuinely healthy sibling backed ONLY by `remaining_units / limit_units` in snapshot.
    insert_model(
        &store,
        &caller,
        TestModelRow {
            id: "slot-d-healthy".into(),
            provider: "acme".into(),
            tier: "medium".into(),
            available: true,
            no_limit: false,
            meta: json!({ "bucket_key": "acme:api:b-healthy" }),
            ..Default::default()
        },
    );
    tel.table_put(
        &caller,
        &TestQuotaSnapshotRow {
            id: "acme:api:b-healthy:daily:1".into(),
            bucket_key: "acme:api:b-healthy".into(),
            constraint_id: "daily".into(),
            ts_ms: now - 5_000,
            remaining_fraction: None,
            remaining_units: Some(80.0),
            limit_units: Some(100.0),
            ..Default::default()
        },
        None,
        true,
    )
    .unwrap();

    let rep2 = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            min_samples: 10,
            min_task_samples: 5,
            now_ms: Some(now),
            ..Default::default()
        },
    )
    .unwrap();
    let prov01 = rep2
        .violations
        .iter()
        .find(|v| v.gate_id == "EFF-PROV-01")
        .expect("EFF-PROV-01 should fire with healthy sibling");
    assert!(prov01.detail.contains("slot-d-healthy"));
    assert!(!prov01.detail.contains("slot-b-depleted"));
    assert!(!prov01.detail.contains("slot-c-unknown"));
    assert!(rep2.violations.iter().any(|v| v.gate_id == "EFF-PROV-05"));
}

#[test]
fn queue_wait_share_pct_pairs_only_landed_tasks_and_never_exceeds_100() {
    let (store, caller) = mem_store();
    let now = current_now_ms() + 1_000;

    // 5 fast landed tasks: 5m queue / 20m total = 25% queue share.
    for i in 0..5 {
        let created = now - 30 * 60_000;
        let dispatched = created + 5 * 60_000;
        let submitted = created + 20 * 60_000;
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(format!("landed-{i}")),
                    tags: vec!["task".into()],
                    body: json!({
                        "title": format!("Landed {i}"),
                        "status": "done",
                        "created_ms": created,
                        "dispatched_at_ms": dispatched,
                        "submitted_at_ms": submitted,
                        "submitted_cl": 2000 + i,
                        "updated_at_ms": submitted,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    // 10 slow in-progress tasks (120m queue wait, unlanded).
    for i in 0..10 {
        let created = now - 130 * 60_000;
        let dispatched = created + 120 * 60_000;
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(format!("wip-{i}")),
                    tags: vec!["task".into()],
                    body: json!({
                        "title": format!("WIP {i}"),
                        "status": "in_progress",
                        "created_ms": created,
                        "dispatched_at_ms": dispatched,
                        "updated_at_ms": now - 1_000,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    let report = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            min_task_samples: 5,
            now_ms: Some(now),
            ..Default::default()
        },
    )
    .unwrap();
    let qshare = report
        .metrics
        .iter()
        .find(|m| m.id == "queue_wait_share_pct")
        .unwrap()
        .value;
    assert!((qshare - 25.0).abs() < 0.01, "expected 25%, got {qshare}");
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.fingerprint == "eff:land:stage_bottleneck:queue"),
        "all 15 dispatched tasks must still trigger EFF-LAND-01 queue bottleneck"
    );
}

#[test]
fn efficiency_counts_canonical_submitted_change_forms_as_landed_not_waste() {
    let (store, caller) = mem_store();
    let tel = store.open_sibling("telemetry.db").unwrap().unwrap();
    let base = store.now_ms();
    let cases = [
        ("t-num", json!(3001)),
        ("t-str", json!("3002")),
        ("t-pref", json!("cl/3003")),
        ("t-obj", json!({ "id": "cl/3004", "url": "https://example.invalid/3004" })),
        ("t-oss", json!("deadbeef1234")),
    ];
    for (i, (tid, sub_val)) in cases.iter().enumerate() {
        let worker = format!("worker-{tid}");
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some((*tid).into()),
                    tags: vec!["task".into(), "status:approved".into()],
                    body: json!({
                        "title": format!("Canonical {tid}"),
                        "status": "approved",
                        "created_ms": base - 20 * 60_000,
                        "dispatched_at_ms": base - 15 * 60_000,
                        "dispatched_workers": [worker],
                        "submitted_cl": 99,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        let updated = impromptu_tasks::update_task_in_store(
            &store,
            &caller,
            &impromptu_tasks::TasksConfig::default(),
            impromptu_tasks::TaskUpdateReq {
                task_id: (*tid).into(),
                status: Some(impromptu_tasks::TaskStatus::Done),
                submitted_change: Some(sub_val.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(updated.node.body.get("submitted_cl").is_none());
        assert_eq!(updated.node.body.get("submitted_change"), Some(sub_val));
        insert_usage(
            &tel,
            &caller,
            &format!("u-canon-{i}"),
            base - 5_000 + i as i64 * 100,
            &worker,
            ("slot-a", "b-a"),
            (Some(1_000), Some(9_000), None),
        );
    }
    let now = store.now_ms() + 1_000;
    let report = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            window_hours: 24,
            min_samples: 5,
            min_task_samples: 5,
            now_ms: Some(now),
        },
    )
    .unwrap();
    let metric = |id: &str| report.metrics.iter().find(|m| m.id == id).map(|m| m.value);
    assert_eq!(metric("uncached_tokens_per_landed_cl"), Some(1_000.0));
    assert_eq!(metric("non_productive_waste_pct"), Some(0.0));
    assert!(
        metric("queue_wait_share_pct").is_some_and(|v| v > 0.0 && v < 100.0),
        "done tasks with submitted_change (no submitted_at_ms) must count as landed: {:?}",
        report.metrics
    );
    assert!(!report.violations.iter().any(|v| v.gate_id == "EFF-KV-04"));
}

#[test]
fn binary_seek_finds_window_events_past_25k_tail() {
    let (store, caller) = mem_store();
    let tel = store.open_sibling("telemetry.db").unwrap().unwrap();
    for _ in 0..6 {
        store
            .emit_event(
                &caller,
                "compaction.done",
                "agent:worker-a",
                Some(json!({ "agent_id": "worker-a" })),
            )
            .unwrap();
    }
    // Emit 26,000 unrelated noise events in a single transaction so seq > 25,000 past compactions.
    let ops: Vec<impromptu_store::CommitOp> = (0..26_000)
        .map(|i| impromptu_store::CommitOp::EmitEvent {
            actor: caller.principal.clone(),
            kind: "noise.heartbeat".into(),
            target: "system".into(),
            payload: json!({ "i": i }),
        })
        .collect();
    store.commit(&[], &ops).unwrap();
    let now = store.now_ms() + 1_000;
    for i in 0..10 {
        insert_usage(
            &tel,
            &caller,
            &format!("u-{i}"),
            now - 10_000 + i * 100,
            if i < 5 { "worker-a" } else { "worker-b" },
            ("slot-a", "b-a"),
            (Some(2_000), Some(98_000), None),
        );
    }

    let report = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            window_hours: 24,
            min_samples: 5,
            min_task_samples: 2,
            now_ms: Some(now),
        },
    )
    .unwrap();
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.fingerprint == "eff:kv:compaction_thrash"),
        "binary seek must find window compactions past 25k tail: {:?}",
        report.violations
    );
}

#[tokio::test]
async fn unresolved_store_placeholder_fails_explicitly_in_execute_health_suite() {
    let suite = HealthSuiteConfig {
        id: "runtime-efficiency".into(),
        kind: HealthSuiteKind::Runtime,
        check_cmd: vec!["imp".into(), "inspect".into(), "efficiency".into(), "--store".into(), "<store>".into()],
        ..Default::default()
    };
    let out = impromptu_flywheel::health::execute_health_suite(&suite, None, None, 10).await;
    match out {
        impromptu_flywheel::health::SuiteExecOutcome::Err { error, .. } => {
            assert!(error.contains("unresolved <store>"), "unexpected err: {error}");
        }
        other => panic!("expected Err for unresolved <store>, got {other:?}"),
    }
}

#[test]
fn non_shipped_resolutions_are_excluded_from_landed_cl_and_landing_time_metrics() {
    let (store, caller) = mem_store();
    let now = current_now_ms() + 1_000;
    let tel = store.open_sibling("telemetry.db").unwrap().unwrap();

    // 2 genuine landed code tasks: 10m landing time, 1000 uncached tokens each.
    for i in 0..2 {
        let tid = format!("task-real-{i}");
        let created = now - 20 * 60_000;
        let submitted = created + 10 * 60_000;
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(tid.clone()),
                    tags: vec!["task".into(), "status:done".into()],
                    body: json!({
                        "title": format!("Real {i}"),
                        "status": "done",
                        "created_ms": created,
                        "submitted_at_ms": submitted,
                        "submitted_cl": 3000 + i,
                        "updated_at_ms": submitted,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        put_usage(
            &tel,
            &caller,
            TestUsageRow {
                event_id: format!("u-real-{i}"),
                ts_ms: submitted - 1_000,
                agent_id: format!("worker-{tid}"),
                task_id: Some(tid),
                model: "m1".into(),
                bucket_key: "b1".into(),
                http_attempts: 1,
                completed_turns: 1,
                input_uncached: Some(1_000),
                cache_read: Some(9_000),
                ..Default::default()
            },
        );
    }

    // 3 non-shipped terminal-done tasks (even with legacy promoted_at_ms or submitted_cl)
    // must NOT be counted as shipped code landings or skew landing_time_p50_mins.
    for (idx, res) in ["superseded", "already_shipped", "duplicate"].into_iter().enumerate() {
        let tid = format!("task-skip-{idx}");
        let created = now - 300 * 60_000;
        let closed = created + 240 * 60_000;
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(tid.clone()),
                    tags: vec!["task".into(), "status:done".into()],
                    body: json!({
                        "title": format!("Skip {res}"),
                        "status": "done",
                        "resolution": res,
                        "created_ms": created,
                        "promoted_at_ms": closed,
                        "submitted_cl": 3000,
                        "updated_at_ms": closed,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
        put_usage(
            &tel,
            &caller,
            TestUsageRow {
                event_id: format!("u-skip-{idx}"),
                ts_ms: closed - 1_000,
                agent_id: format!("worker-{tid}"),
                task_id: Some(tid),
                model: "m1".into(),
                bucket_key: "b1".into(),
                http_attempts: 1,
                completed_turns: 1,
                input_uncached: Some(50_000),
                cache_read: Some(0),
                ..Default::default()
            },
        );
    }

    let report = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            min_samples: 1,
            min_task_samples: 2,
            now_ms: Some(now),
            ..Default::default()
        },
    )
    .unwrap();
    let p50 = report
        .metrics
        .iter()
        .find(|m| m.id == "landing_time_p50_mins")
        .unwrap()
        .value;
    assert!((p50 - 10.0).abs() < 0.01, "expected 10m p50, got {p50}");
    let tok_per_cl = report
        .metrics
        .iter()
        .find(|m| m.id == "uncached_tokens_per_landed_cl")
        .unwrap();
    assert!((tok_per_cl.value - 1_000.0).abs() < 0.01, "expected 1000 tok/CL, got {}", tok_per_cl.value);
    assert!(
        report.description.as_deref().is_some_and(|d| d.contains("trailing 24h")),
        "expected suite description to state its own 24h window: {:?}",
        report.description
    );
    assert!(
        tok_per_cl.description.as_deref().is_some_and(|d| d.contains("this suite's own audit window")),
        "expected metric description to distinguish suite audit window: {:?}",
        tok_per_cl.description
    );
}

#[test]
fn eff_prov_01_keys_by_provider_and_bare_model_never_exceeds_100_and_eff_land_cites_slowest() {
    let (store, caller) = mem_store();
    let now = current_now_ms() + 1_000;
    let tel = store.open_sibling("telemetry.db").unwrap().unwrap();

    // Provider-prefixed self row plus one healthy idle sibling on `alpha`, and two models on `beta`.
    insert_model(
        &store,
        &caller,
        TestModelRow {
            id: "alpha:shared-high".into(),
            provider: "alpha".into(),
            tier: "frontier".into(),
            available: true,
            no_limit: true,
            ..Default::default()
        },
    );
    insert_model(
        &store,
        &caller,
        TestModelRow {
            id: "alpha:idle-sib".into(),
            provider: "alpha".into(),
            tier: "medium".into(),
            available: true,
            no_limit: true,
            ..Default::default()
        },
    );
    insert_model(
        &store,
        &caller,
        TestModelRow {
            id: "shared-high".into(),
            provider: "beta".into(),
            tier: "frontier".into(),
            available: true,
            no_limit: true,
            ..Default::default()
        },
    );
    insert_model(
        &store,
        &caller,
        TestModelRow {
            id: "beta:shared-high".into(),
            provider: "beta".into(),
            tier: "frontier".into(),
            available: true,
            no_limit: true,
            ..Default::default()
        },
    );
    insert_model(
        &store,
        &caller,
        TestModelRow {
            id: "beta:peer-idle".into(),
            provider: "beta".into(),
            tier: "medium".into(),
            available: true,
            no_limit: true,
            ..Default::default()
        },
    );

    // First-seen sample is on `alpha` (small total = 100k), followed by `beta` (large total = 400k)
    // for the SAME model name `shared-high`, plus 50k on `beta` `other-model`.
    // Previously `by_model` summed 500k against `alpha`'s 100k -> 500.0%!
    for i in 0..2 {
        put_usage(
            &tel,
            &caller,
            TestUsageRow {
                event_id: format!("ua-{i}"),
                ts_ms: now - 300_000 + i * 1_000,
                agent_id: "worker-a".into(),
                provider: "alpha".into(),
                bucket_key: "alpha:b1".into(),
                model: "shared-high".into(),
                http_attempts: 1,
                completed_turns: 1,
                input_uncached: Some(50_000),
                cache_read: Some(0),
                ..Default::default()
            },
        );
    }
    for i in 0..4 {
        put_usage(
            &tel,
            &caller,
            TestUsageRow {
                event_id: format!("ub-{i}"),
                ts_ms: now - 200_000 + i * 1_000,
                agent_id: "worker-b".into(),
                provider: "beta".into(),
                bucket_key: "beta:b1".into(),
                model: "shared-high".into(),
                http_attempts: 1,
                completed_turns: 1,
                input_uncached: Some(100_000),
                cache_read: Some(0),
                ..Default::default()
            },
        );
    }
    put_usage(
        &tel,
        &caller,
        TestUsageRow {
            event_id: "ub-other".into(),
            ts_ms: now - 100_000,
            agent_id: "worker-b".into(),
            provider: "beta".into(),
            bucket_key: "beta:b2".into(),
            model: "other-model".into(),
            http_attempts: 1,
            completed_turns: 1,
            input_uncached: Some(50_000),
            cache_read: Some(0),
            ..Default::default()
        },
    );

    // 5 tasks with slow promote stage so EFF-LAND-01 reports window + top-3 slowest task IDs.
    for (idx, mins) in [(1, 20_i64), (2, 120), (3, 300), (4, 180), (5, 240)] {
        let approved = now - (mins + 5) * 60_000;
        let submitted = approved + mins * 60_000;
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(format!("task-slow-{idx}")),
                    tags: vec!["task".into()],
                    body: json!({
                        "title": format!("Slow {idx}"),
                        "status": "done",
                        "created_ms": approved - 10 * 60_000,
                        "dispatched_at_ms": approved - 9 * 60_000,
                        "approved_at_ms": approved,
                        "submitted_at_ms": submitted,
                        "submitted_cl": 5000 + idx,
                        "updated_at_ms": submitted,
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    let rep = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            window_hours: 24,
            min_samples: 5,
            min_task_samples: 5,
            now_ms: Some(now),
        },
    )
    .unwrap();

    let conc = rep
        .metrics
        .iter()
        .find(|m| m.id == "provider_concentration_pct")
        .expect("provider_concentration_pct metric")
        .value;
    assert!(
        conc <= 100.0 && (conc - (400.0 / 450.0 * 100.0)).abs() < 0.1,
        "expected ~88.9% on beta (<= 100%), got {conc}"
    );
    let prov01 = rep
        .violations
        .iter()
        .find(|v| v.gate_id == "EFF-PROV-01")
        .expect("EFF-PROV-01 should fire on beta");
    assert!(prov01.summary.contains("of beta input"), "summary={}", prov01.summary);
    assert!(prov01.detail.contains("window=24h"), "detail={}", prov01.detail);
    assert!(prov01.detail.contains("beta:peer-idle"), "detail={}", prov01.detail);
    assert!(
        !prov01.detail.contains("beta:shared-high") && !prov01.detail.contains("alpha:shared-high"),
        "prefixed self row must not be listed as idle sibling: {}",
        prov01.detail
    );

    let land01 = rep
        .violations
        .iter()
        .find(|v| v.gate_id == "EFF-LAND-01" && v.fingerprint.ends_with(":promote"))
        .expect("EFF-LAND-01 promote bottleneck");
    assert!(land01.detail.contains("window=24h"), "detail={}", land01.detail);
    assert!(
        land01.detail.contains("task-slow-3")
            && land01.detail.contains("task-slow-5")
            && land01.detail.contains("task-slow-4"),
        "expected top-3 slowest task IDs in detail: {}",
        land01.detail
    );
    assert!(!land01.detail.contains("task-slow-1"), "detail={}", land01.detail);
}

fn clocked_mem_store(
    start_ms: i64,
) -> (Store, Caller, Arc<std::sync::atomic::AtomicI64>) {
    use std::sync::atomic::{AtomicI64, Ordering};
    let clock = Arc::new(AtomicI64::new(start_ms));
    let reader = Arc::clone(&clock);
    let backend: Arc<dyn StoreBackend> =
        Arc::new(MemoryBackend::new().with_clock(Arc::new(move || reader.load(Ordering::SeqCst))));
    let store = Store::from_backend_unhooked(backend);
    let caller = Caller::human("alice").unwrap();
    (store, caller, clock)
}

fn set_clock(clock: &std::sync::atomic::AtomicI64, ts_ms: i64) {
    clock.store(ts_ms, std::sync::atomic::Ordering::SeqCst);
}

fn put_task_node(
    store: &Store,
    caller: &Caller,
    id: &str,
    tags: &[&str],
    body: serde_json::Value,
) {
    let mut all_tags = vec!["task".to_string()];
    all_tags.extend(tags.iter().map(|t| (*t).to_string()));
    store
        .node_put(
            caller,
            NodePutReq {
                id: Some(id.to_string()),
                tags: all_tags,
                body,
                expected_version: None,
            },
        )
        .unwrap();
}

fn emit_task_updated(
    store: &Store,
    caller: &Caller,
    tid: &str,
    prev_status: &str,
    status: &str,
) {
    store
        .emit_event(
            caller,
            "task.updated",
            tid,
            Some(json!({
                "task_id": tid,
                "prev_status": prev_status,
                "status": status,
            })),
        )
        .unwrap();
}

fn emit_dispatched(
    store: &Store,
    caller: &Caller,
    tid: &str,
    worker_id: &str,
    attempt: Option<u64>,
    round: Option<u64>,
) {
    let mut payload = json!({
        "task_id": tid,
        "worker_id": worker_id,
        "role": "worker",
    });
    if let Some(a) = attempt {
        payload["attempt"] = json!(a);
    }
    if let Some(r) = round {
        payload["round"] = json!(r);
    }
    store
        .emit_event(caller, "task.dispatched", &format!("node:{tid}"), Some(payload))
        .unwrap();
}

fn metric_val(rep: &impromptu_flywheel::HealthReport, id: &str) -> Option<f64> {
    rep.metrics.iter().find(|m| m.id == id).map(|m| m.value)
}

#[test]
fn eff_land_01_queue_reads_created_at_and_subtracts_holds_and_depends_on() {
    use impromptu_store::{CommitOp, Handle};
    const MIN: i64 = 60_000;
    let now = 1_800_000_000_000_i64;
    let t0 = now - 500 * MIN;

    // Store A: all 5 tasks sit held for hours (blocked, parked, live depends_on,
    // deleted unsatisfied depends_on, and depends_on deleted post-dispatch) and are
    // dispatched 1m after becoming ready. They also exercise created_at (int + float),
    // created_ms (float), created_at_ms, and task.created fallback with invalid values.
    let (store, caller, clock) = clocked_mem_store(t0);
    let dep_live = Handle::Node("task-dep-live".into());
    let dep_drop = Handle::Node("task-dep-drop".into());
    let dep_clean = Handle::Node("task-dep-clean".into());

    put_task_node(&store, &caller, "task-dep-live", &["status:in_progress"], json!({ "status": "in_progress", "created_at": t0 }));
    put_task_node(&store, &caller, "task-dep-drop", &["status:in_progress"], json!({ "status": "in_progress", "created_at": t0 }));
    put_task_node(&store, &caller, "task-dep-clean", &["status:in_progress"], json!({ "status": "in_progress", "created_at": t0 }));

    // 1. created_at-only (int), created blocked for 300m -> todo -> dispatched +1m.
    put_task_node(&store, &caller, "task-q-blocked", &["status:blocked"], json!({ "status": "blocked", "created_at": t0 }));
    store
        .emit_event(&caller, "task.created", "task-q-blocked", Some(json!({ "task_id": "task-q-blocked", "status": "blocked" })))
        .unwrap();

    // 2. created_at exact integral float (with invalid created_ms = 0), blocked + parked overlapping.
    put_task_node(&store, &caller, "task-q-parked", &["status:blocked"], json!({ "status": "blocked", "created_ms": 0, "created_at": t0 as f64 }));
    store
        .emit_event(&caller, "task.created", "task-q-parked", Some(json!({ "task_id": "task-q-parked", "status": "blocked" })))
        .unwrap();
    store
        .commit(
            &[],
            &[CommitOp::AddTags {
                id: "task-q-parked".into(),
                tags: vec!["parked".into()],
                actor: caller.principal.clone(),
            }],
        )
        .unwrap();

    // 3. created_ms exact integral float, gated by live depends_on finishing at t0 + 400m.
    put_task_node(&store, &caller, "task-q-dep", &["status:todo"], json!({ "status": "todo", "created_ms": t0 as f64 }));
    store.edge_put_kind(&caller, "task-q-dep", &dep_live, "depends_on").unwrap();

    // 4. created_at_ms (with fractional created_ms and >2^53 created_at ignored),
    //    gated by unsatisfied depends_on deleted at t0 + 140m.
    put_task_node(
        &store,
        &caller,
        "task-q-dep-del",
        &["status:todo"],
        json!({
            "status": "todo",
            "created_ms": (t0 as f64) + 0.5,
            "created_at": 1.0e17_f64,
            "created_at_ms": t0,
        }),
    );
    store.edge_put_kind(&caller, "task-q-dep-del", &dep_drop, "depends_on").unwrap();

    // 5. task.created-only fallback (non-numeric/negative body fields),
    //    gated by depends_on completed at t0 + 250m and deleted AFTER dispatch.
    put_task_node(
        &store,
        &caller,
        "task-q-dep-postdel",
        &["status:todo"],
        json!({ "status": "todo", "created_ms": "bad", "created_at": -5 }),
    );
    store
        .emit_event(&caller, "task.created", "task-q-dep-postdel", Some(json!({ "task_id": "task-q-dep-postdel", "status": "todo" })))
        .unwrap();
    store.edge_put_kind(&caller, "task-q-dep-postdel", &dep_clean, "depends_on").unwrap();

    // Unblock task-q-parked status at +100m while still parked until +200m.
    set_clock(&clock, t0 + 100 * MIN);
    emit_task_updated(&store, &caller, "task-q-parked", "blocked", "todo");

    // Delete unsatisfied dep on task-q-dep-del at +140m, dispatch at +141m.
    set_clock(&clock, t0 + 140 * MIN);
    store.edge_delete_kind(&caller, "task-q-dep-del", &dep_drop, "depends_on").unwrap();
    set_clock(&clock, t0 + 141 * MIN);
    emit_dispatched(&store, &caller, "task-q-dep-del", "worker-task-q-dep-del", Some(1), Some(1));

    // Remove parked tag at +200m, dispatch at +201m.
    set_clock(&clock, t0 + 200 * MIN);
    store
        .commit(
            &[],
            &[CommitOp::RemoveTags {
                id: "task-q-parked".into(),
                tags: vec!["parked".into()],
                actor: caller.principal.clone(),
            }],
        )
        .unwrap();
    set_clock(&clock, t0 + 201 * MIN);
    emit_dispatched(&store, &caller, "task-q-parked", "worker-task-q-parked", Some(1), Some(1));

    // Complete dep-clean at +250m, dispatch at +251m, delete edge at +260m.
    set_clock(&clock, t0 + 250 * MIN);
    emit_task_updated(&store, &caller, "task-dep-clean", "in_progress", "done");
    put_task_node(&store, &caller, "task-dep-clean", &["status:done"], json!({ "status": "done", "created_at": t0, "updated_at_ms": t0 + 250 * MIN }));
    set_clock(&clock, t0 + 251 * MIN);
    emit_dispatched(&store, &caller, "task-q-dep-postdel", "worker-task-q-dep-postdel", Some(1), Some(1));
    set_clock(&clock, t0 + 260 * MIN);
    store.edge_delete_kind(&caller, "task-q-dep-postdel", &dep_clean, "depends_on").unwrap();

    // Unblock task-q-blocked at +300m, dispatch at +301m.
    set_clock(&clock, t0 + 300 * MIN);
    emit_task_updated(&store, &caller, "task-q-blocked", "blocked", "todo");
    set_clock(&clock, t0 + 301 * MIN);
    emit_dispatched(&store, &caller, "task-q-blocked", "worker-task-q-blocked", Some(1), Some(1));

    // Promote dep-live at +400m, dispatch task-q-dep at +401m.
    set_clock(&clock, t0 + 400 * MIN);
    store
        .emit_event(&caller, "task.promoted", "task-dep-live", Some(json!({ "task_id": "task-dep-live", "promoted_rev": 10 })))
        .unwrap();
    put_task_node(&store, &caller, "task-dep-live", &["status:done"], json!({ "status": "done", "created_at": t0, "promoted_at_ms": t0 + 400 * MIN }));
    set_clock(&clock, t0 + 401 * MIN);
    emit_dispatched(&store, &caller, "task-q-dep", "worker-task-q-dep", Some(1), Some(1));

    // Mark all 5 landed at t0 + 450m (so each has 1m queue / 450m total = 0.222% share).
    let landed = t0 + 450 * MIN;
    set_clock(&clock, landed);
    for (tid, body) in [
        ("task-q-blocked", json!({ "status": "done", "created_at": t0, "promoted_at_ms": landed, "submitted_change": 101 })),
        ("task-q-parked", json!({ "status": "done", "created_ms": 0, "created_at": t0 as f64, "promoted_at_ms": landed, "submitted_change": 102 })),
        ("task-q-dep", json!({ "status": "done", "created_ms": t0 as f64, "promoted_at_ms": landed, "submitted_change": 103 })),
        ("task-q-dep-del", json!({ "status": "done", "created_ms": (t0 as f64) + 0.5, "created_at": 1.0e17_f64, "created_at_ms": t0, "promoted_at_ms": landed, "submitted_change": 104 })),
        ("task-q-dep-postdel", json!({ "status": "done", "created_ms": "bad", "created_at": -5, "promoted_at_ms": landed, "submitted_change": 105 })),
    ] {
        put_task_node(&store, &caller, tid, &["status:done"], body);
    }

    let rep_a = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            window_hours: 24,
            min_task_samples: 5,
            now_ms: Some(now),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        !rep_a.violations.iter().any(|v| v.fingerprint == "eff:land:stage_bottleneck:queue"),
        "held/dep-gated tasks dispatched 1m after ready must not trigger queue EFF-LAND-01: {:?}",
        rep_a.violations
    );
    assert_eq!(metric_val(&rep_a, "landing_time_p50_mins"), Some(450.0));
    let qshare = metric_val(&rep_a, "queue_wait_share_pct")
        .expect("all 5 created_at/float/fallback tasks must count toward queue_wait_share_pct");
    assert!(
        (qshare - (100.0 / 450.0)).abs() < 0.01,
        "expected 1m/450m = 0.222% ready queue share, got {qshare}"
    );

    // Store B: interval subtraction preserves genuine ready wait before a hold,
    // and already-done / post-dispatch depends_on edges subtract 0m.
    let (store_b, caller_b, clock_b) = clocked_mem_store(t0 - 10 * MIN);
    put_task_node(
        &store_b,
        &caller_b,
        "task-already-done",
        &["status:done"],
        json!({ "status": "done", "created_at": t0 - 10 * MIN, "promoted_at_ms": t0 - 5 * MIN }),
    );
    put_task_node(
        &store_b,
        &caller_b,
        "task-later-done",
        &["status:done"],
        json!({ "status": "done", "created_at": t0 - 10 * MIN, "promoted_at_ms": t0 + 50 * MIN }),
    );
    set_clock(&clock_b, t0);
    // Ready 60m -> blocked 10m -> todo -> dispatched +1m => 61m (not 1m, not 71m).
    put_task_node(&store_b, &caller_b, "task-partial", &["status:todo"], json!({ "status": "todo", "created_at": t0 }));
    store_b
        .emit_event(&caller_b, "task.created", "task-partial", Some(json!({ "task_id": "task-partial", "status": "todo" })))
        .unwrap();
    // Ready 60m with already-done dep at t0 and post-dispatch dep added at t0 + 65m => 60m.
    put_task_node(&store_b, &caller_b, "task-noop-deps", &["status:todo"], json!({ "status": "todo", "created_at": t0 }));
    store_b
        .edge_put_kind(&caller_b, "task-noop-deps", &Handle::Node("task-already-done".into()), "depends_on")
        .unwrap();

    set_clock(&clock_b, t0 + 60 * MIN);
    store_b
        .commit(
            &[],
            &[
                CommitOp::RemoveTags {
                    id: "task-partial".into(),
                    tags: vec!["status:todo".into()],
                    actor: caller_b.principal.clone(),
                },
                CommitOp::AddTags {
                    id: "task-partial".into(),
                    tags: vec!["status:blocked".into()],
                    actor: caller_b.principal.clone(),
                },
            ],
        )
        .unwrap();
    emit_task_updated(&store_b, &caller_b, "task-partial", "todo", "blocked");
    emit_dispatched(&store_b, &caller_b, "task-noop-deps", "worker-task-noop-deps", Some(1), Some(1));

    set_clock(&clock_b, t0 + 65 * MIN);
    store_b
        .edge_put_kind(&caller_b, "task-noop-deps", &Handle::Node("task-later-done".into()), "depends_on")
        .unwrap();

    set_clock(&clock_b, t0 + 70 * MIN);
    store_b
        .commit(
            &[],
            &[
                CommitOp::RemoveTags {
                    id: "task-partial".into(),
                    tags: vec!["status:blocked".into()],
                    actor: caller_b.principal.clone(),
                },
                CommitOp::AddTags {
                    id: "task-partial".into(),
                    tags: vec!["status:todo".into()],
                    actor: caller_b.principal.clone(),
                },
            ],
        )
        .unwrap();
    emit_task_updated(&store_b, &caller_b, "task-partial", "blocked", "todo");
    set_clock(&clock_b, t0 + 71 * MIN);
    emit_dispatched(&store_b, &caller_b, "task-partial", "worker-task-partial", Some(1), Some(1));

    let rep_b = evaluate_runtime_efficiency(
        &store_b,
        &EfficiencyAuditOptions {
            window_hours: 24,
            min_task_samples: 2,
            now_ms: Some(now),
            ..Default::default()
        },
    )
    .unwrap();
    let q_viol = rep_b
        .violations
        .iter()
        .find(|v| v.fingerprint == "eff:land:stage_bottleneck:queue")
        .expect("genuine 60m/61m ready waits must trigger queue EFF-LAND-01");
    assert!(
        q_viol.detail.contains("task-partial (61.0m)")
            && q_viol.detail.contains("task-noop-deps (60.0m)"),
        "unexpected queue detail: {}",
        q_viol.detail
    );
}

#[test]
fn eff_land_01_splits_work_and_review_at_in_review_entry_and_handles_legacy_r1() {
    use impromptu_flywheel::HealthSeverity;
    use impromptu_store::CommitOp;
    const MIN: i64 = 60_000;
    let now = 1_800_000_000_000_i64;
    let t0 = now - 400 * MIN;
    let (store, caller, clock) = clocked_mem_store(t0);

    // 3 tasks: 30m work, 120m waiting in_review, then atomic 1/1 review + task.approved.
    for i in 0..3 {
        let tid = format!("task-rev-{i}");
        set_clock(&clock, t0);
        put_task_node(&store, &caller, &tid, &["status:todo"], json!({ "status": "todo", "created_at": t0 }));
        emit_dispatched(&store, &caller, &tid, &format!("worker-{tid}"), Some(1), Some(1));

        set_clock(&clock, t0 + 30 * MIN);
        emit_task_updated(&store, &caller, &tid, "in_progress", "in_review");

        set_clock(&clock, t0 + 150 * MIN);
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(format!("rev-{i}")),
                    tags: vec!["review".into()],
                    body: json!({ "task_id": tid, "verdict": "approve", "created_ms": t0 + 150 * MIN }),
                    expected_version: None,
                },
            )
            .unwrap();
        store
            .emit_event(&caller, "task.approved", &tid, Some(json!({ "task_id": tid })))
            .unwrap();
        put_task_node(&store, &caller, &tid, &["status:approved"], json!({ "status": "approved", "created_at": t0, "updated_at_ms": t0 + 150 * MIN }));
    }

    // Legacy R1 task (no task.updated on R1): node.tags_added carries status:in_review
    // in `tags` at +20m, approved at +25m, then peeled and R2 task.updated(in_review) at +300m.
    set_clock(&clock, t0);
    put_task_node(&store, &caller, "task-leg-tag", &["status:in_review"], json!({ "status": "in_review", "created_ms": t0 }));
    emit_dispatched(&store, &caller, "task-leg-tag", "worker-task-leg-tag", Some(1), Some(1));
    set_clock(&clock, t0 + 20 * MIN);
    store
        .commit(
            &[],
            &[CommitOp::AddTags {
                id: "task-leg-tag".into(),
                tags: vec!["needs-eyes".into()],
                actor: caller.principal.clone(),
            }],
        )
        .unwrap();
    set_clock(&clock, t0 + 25 * MIN);
    store
        .emit_event(&caller, "task.approved", "task-leg-tag", Some(json!({ "task_id": "task-leg-tag" })))
        .unwrap();
    set_clock(&clock, t0 + 300 * MIN);
    emit_task_updated(&store, &caller, "task-leg-tag", "in_progress", "in_review");

    // Legacy R1 task with ONLY task.approved at +20m (no R1 in_review event or review node),
    // followed by R2 task.updated(in_review) at +320m: work must be 20m, not 320m.
    set_clock(&clock, t0);
    put_task_node(&store, &caller, "task-leg-app", &["status:in_review"], json!({ "status": "in_review", "created_ms": t0 }));
    emit_dispatched(&store, &caller, "task-leg-app", "worker-task-leg-app", Some(1), Some(1));
    set_clock(&clock, t0 + 20 * MIN);
    store
        .emit_event(&caller, "task.approved", "task-leg-app", Some(json!({ "task_id": "task-leg-app" })))
        .unwrap();
    set_clock(&clock, t0 + 320 * MIN);
    emit_task_updated(&store, &caller, "task-leg-app", "in_progress", "in_review");

    let rep = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            window_hours: 24,
            min_task_samples: 3,
            now_ms: Some(now),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        !rep.violations.iter().any(|v| v.fingerprint == "eff:land:stage_bottleneck:work"),
        "review wait and R2 in_review must not inflate work stage: {:?}",
        rep.violations
    );
    let rev = rep
        .violations
        .iter()
        .find(|v| v.fingerprint == "eff:land:stage_bottleneck:review")
        .expect("120m 1/1 review wait must trigger review EFF-LAND-01");
    assert_eq!(rev.severity, HealthSeverity::Error);
    assert!(rev.summary.contains("p90=120.0m"), "summary={}", rev.summary);
    assert!(rev.detail.contains("N=4"), "detail={}", rev.detail);
}

#[test]
fn eff_land_01_promote_excludes_peel_rework_and_captures_post_submit_stalls_and_recent_4h() {
    use impromptu_store::CommitOp;
    const MIN: i64 = 60_000;
    const HOUR: i64 = 60 * MIN;
    let now = 1_800_000_000_000_i64;

    // Store A: 3 tasks peeled after 3m approved, 120m worker rework/re-review,
    // re-approved, submitted +4m, promoted +5m => 12m promote dwell (not 127m).
    let t0 = now - 4 * HOUR;
    let (store_a, caller_a, clock_a) = clocked_mem_store(t0);
    for (idx, tid) in ["task-peel-tags", "task-peel-upd", "task-peel-disp"]
        .into_iter()
        .enumerate()
    {
        set_clock(&clock_a, t0);
        put_task_node(&store_a, &caller_a, tid, &["status:approved"], json!({ "status": "approved", "created_at": t0 }));
        store_a
            .emit_event(&caller_a, "task.approved", tid, Some(json!({ "task_id": tid })))
            .unwrap();

        set_clock(&clock_a, t0 + 3 * MIN);
        match idx {
            0 => {
                store_a
                    .commit(
                        &[],
                        &[
                            CommitOp::RemoveTags {
                                id: tid.into(),
                                tags: vec!["status:approved".into()],
                                actor: caller_a.principal.clone(),
                            },
                            CommitOp::AddTags {
                                id: tid.into(),
                                tags: vec!["status:in_progress".into()],
                                actor: caller_a.principal.clone(),
                            },
                        ],
                    )
                    .unwrap();
            }
            1 => emit_task_updated(&store_a, &caller_a, tid, "approved", "in_progress"),
            _ => emit_dispatched(&store_a, &caller_a, tid, &format!("worker-{tid}-a2"), Some(2), Some(2)),
        }

        set_clock(&clock_a, t0 + 123 * MIN);
        emit_task_updated(&store_a, &caller_a, tid, "in_review", "approved");
        store_a
            .emit_event(&caller_a, "task.approved", tid, Some(json!({ "task_id": tid })))
            .unwrap();

        let sub = t0 + 127 * MIN;
        let prom = t0 + 132 * MIN;
        set_clock(&clock_a, prom);
        put_task_node(
            &store_a,
            &caller_a,
            tid,
            &["status:done"],
            json!({
                "status": "done",
                "created_at": t0,
                "submitted_at_ms": sub,
                "promoted_at_ms": prom,
                "submitted_change": 200 + idx,
                "updated_at_ms": t0 + 123 * MIN,
            }),
        );
        store_a
            .emit_event(&caller_a, "task.promoted", tid, Some(json!({ "task_id": tid, "promoted_rev": 200 + idx })))
            .unwrap();
    }
    let rep_a = evaluate_runtime_efficiency(
        &store_a,
        &EfficiencyAuditOptions {
            window_hours: 24,
            min_task_samples: 3,
            now_ms: Some(now),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        !rep_a.violations.iter().any(|v| v.fingerprint == "eff:land:stage_bottleneck:promote"),
        "post-peel rework must not be billed to promote: {:?}",
        rep_a.violations
    );

    // Store B: 3 older tasks (landed 10h ago) with 5m pre-submit + 180m post-submit
    // canary stall (including status:blocked while awaiting promote), 3 recent tasks
    // (landed 1h ago) with 4m pre-submit + 6m post-submit, and 1 still-approved task
    // with submitted_at_ms but no promoted_at_ms (must be excluded until promoted).
    let (store_b, caller_b, clock_b) = clocked_mem_store(now - 15 * HOUR);
    for i in 0..3 {
        let tid = format!("task-stall-{i}");
        let app = now - 10 * HOUR - 185 * MIN;
        let sub = app + 5 * MIN;
        let prom = sub + 180 * MIN;
        set_clock(&clock_b, app);
        put_task_node(&store_b, &caller_b, &tid, &["status:approved"], json!({ "status": "approved", "created_at": app - MIN }));
        store_b
            .emit_event(&caller_b, "task.approved", &tid, Some(json!({ "task_id": tid })))
            .unwrap();
        set_clock(&clock_b, sub + 10 * MIN);
        store_b
            .commit(
                &[],
                &[
                    CommitOp::RemoveTags {
                        id: tid.clone(),
                        tags: vec!["status:approved".into()],
                        actor: caller_b.principal.clone(),
                    },
                    CommitOp::AddTags {
                        id: tid.clone(),
                        tags: vec!["status:blocked".into()],
                        actor: caller_b.principal.clone(),
                    },
                ],
            )
            .unwrap();
        set_clock(&clock_b, prom - MIN);
        emit_task_updated(&store_b, &caller_b, &tid, "blocked", "approved");
        set_clock(&clock_b, prom);
        put_task_node(
            &store_b,
            &caller_b,
            &tid,
            &["status:done"],
            json!({
                "status": "done",
                "created_at": app - MIN,
                "submitted_at_ms": sub,
                "promoted_at_ms": prom,
                "submitted_change": 300 + i,
                "updated_at_ms": app,
            }),
        );
    }
    for i in 0..3 {
        let tid = format!("task-fast-{i}");
        let app = now - HOUR - 10 * MIN;
        let sub = app + 4 * MIN;
        let prom = sub + 6 * MIN;
        set_clock(&clock_b, app);
        store_b
            .emit_event(&caller_b, "task.approved", &tid, Some(json!({ "task_id": tid })))
            .unwrap();
        set_clock(&clock_b, prom);
        put_task_node(
            &store_b,
            &caller_b,
            &tid,
            &["status:done"],
            json!({
                "status": "done",
                "created_at": app - MIN,
                "submitted_at_ms": sub,
                "promoted_at_ms": prom,
                "submitted_change": 400 + i,
                "updated_at_ms": app,
            }),
        );
    }
    // Still awaiting promotion (status=approved, submitted_at_ms set, no promoted_at_ms).
    let pending_app = now - HOUR;
    set_clock(&clock_b, pending_app);
    put_task_node(
        &store_b,
        &caller_b,
        "task-awaiting-promote",
        &["status:approved"],
        json!({
            "status": "approved",
            "created_at": pending_app - MIN,
            "approved_at_ms": pending_app,
            "submitted_at_ms": pending_app + 2 * MIN,
            "submitted_change": 499,
            "updated_at_ms": pending_app,
        }),
    );

    let rep_b = evaluate_runtime_efficiency(
        &store_b,
        &EfficiencyAuditOptions {
            window_hours: 24,
            min_task_samples: 3,
            now_ms: Some(now),
            ..Default::default()
        },
    )
    .unwrap();
    let prom_v = rep_b
        .violations
        .iter()
        .find(|v| v.fingerprint == "eff:land:stage_bottleneck:promote")
        .expect("180m post-submit canary stall must trigger promote EFF-LAND-01");
    assert!(
        prom_v.summary.contains("p90=185.0m") && prom_v.summary.contains("N=6"),
        "summary={}",
        prom_v.summary
    );
    assert!(
        prom_v.detail.contains("pre_submit_p90=5.0m post_submit_p90=180.0m")
            && prom_v.detail.contains("recent_4h_p90=10.0m (N=3)"),
        "detail={}",
        prom_v.detail
    );

    // Sub-12h window omits recent_4h_p90.
    let rep_short = evaluate_runtime_efficiency(
        &store_b,
        &EfficiencyAuditOptions {
            window_hours: 6,
            min_task_samples: 3,
            now_ms: Some(now - 9 * HOUR),
            ..Default::default()
        },
    )
    .unwrap();
    let short_v = rep_short
        .violations
        .iter()
        .find(|v| v.fingerprint == "eff:land:stage_bottleneck:promote")
        .expect("6h window ending at now-9h captures stalled tasks");
    assert!(!short_v.detail.contains("recent_4h_p90"), "detail={}", short_v.detail);
}

#[test]
fn eff_land_01_lookback_prevents_retry_truncation_and_gates_by_stage_completion_and_now_ms() {
    const MIN: i64 = 60_000;
    const HOUR: i64 = 60 * MIN;
    const DAY: i64 = 24 * HOUR;
    let now = 1_800_000_000_000_i64;
    let (store, caller, clock) = clocked_mem_store(now - 10 * DAY);

    // 1. Pre-lookback tasks (created 10d ago, before 7d lookback): prior approve review
    //    at -9d, retry dispatches at -2h (one explicit attempt=2, one legacy -a2 worker_id).
    for tid in ["task-ancient-1", "task-ancient-2"] {
        set_clock(&clock, now - 10 * DAY);
        put_task_node(&store, &caller, tid, &["status:todo"], json!({ "status": "todo", "created_ms": now - 10 * DAY }));
        emit_dispatched(&store, &caller, tid, &format!("worker-{tid}"), Some(1), Some(1));
        set_clock(&clock, now - 9 * DAY);
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(format!("rev-{tid}")),
                    tags: vec!["review".into()],
                    body: json!({ "task_id": tid, "verdict": "approve", "created_ms": now - 9 * DAY }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    // 2. Old task (created 40h ago, 120m queue, promoted 36h ago) touched by migration at -10m.
    set_clock(&clock, now - 40 * HOUR);
    put_task_node(&store, &caller, "task-migrated", &["status:todo"], json!({ "status": "todo", "created_ms": now - 40 * HOUR }));
    set_clock(&clock, now - 38 * HOUR);
    emit_dispatched(&store, &caller, "task-migrated", "worker-task-migrated", Some(1), Some(1));
    set_clock(&clock, now - 37 * HOUR);
    store
        .emit_event(&caller, "task.approved", "task-migrated", Some(json!({ "task_id": "task-migrated" })))
        .unwrap();

    // 3. Lookback-only failure/compaction events at -35h must NOT leak into 24h findings.
    set_clock(&clock, now - 35 * HOUR);
    for i in 0..4 {
        store
            .emit_event(
                &caller,
                "task_dispatch.failed",
                "role:lead",
                Some(json!({ "task_id": format!("task-old-{i}"), "reason": "env: 'node': No such file or directory" })),
            )
            .unwrap();
    }
    store
        .emit_event(&caller, "compaction.limit_reached", "agent:worker-old", Some(json!({ "agent_id": "worker-old" })))
        .unwrap();

    // 4. Cross-boundary task (created 30h ago, inside 7d lookback, outside 24h window):
    //    R1 dispatched +1m, in_review at -29h, approved at -29h+2m, peeled at -29h+4m,
    //    retry-dispatched at -2h, re-approved at -1h, submitted -55m, promoted -50m (12m promote).
    set_clock(&clock, now - 30 * HOUR);
    put_task_node(&store, &caller, "task-cross", &["status:todo"], json!({ "status": "todo", "created_ms": now - 30 * HOUR }));
    set_clock(&clock, now - 30 * HOUR + MIN);
    emit_dispatched(&store, &caller, "task-cross", "worker-task-cross", Some(1), Some(1));
    set_clock(&clock, now - 29 * HOUR);
    emit_task_updated(&store, &caller, "task-cross", "in_progress", "in_review");
    set_clock(&clock, now - 29 * HOUR + 2 * MIN);
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("rev-cross".into()),
                tags: vec!["review".into()],
                body: json!({ "task_id": "task-cross", "verdict": "approve", "created_ms": now - 29 * HOUR + 2 * MIN }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .emit_event(&caller, "task.approved", "task-cross", Some(json!({ "task_id": "task-cross" })))
        .unwrap();
    set_clock(&clock, now - 29 * HOUR + 4 * MIN);
    emit_task_updated(&store, &caller, "task-cross", "approved", "in_progress");

    // 5. In-window retry events for ancient + cross tasks, plus in-lookback first dispatch
    //    with attempt=2, round=1 (e.g. after a failed pre-dispatch spawn) that MUST be kept.
    set_clock(&clock, now - 2 * HOUR);
    emit_dispatched(&store, &caller, "task-ancient-1", "worker-task-ancient-1-a2", Some(2), Some(2));
    emit_dispatched(&store, &caller, "task-ancient-2", "worker-task-ancient-2-a2", None, None);
    emit_dispatched(&store, &caller, "task-cross", "worker-task-cross-a2", Some(2), Some(2));
    put_task_node(&store, &caller, "task-a2-first", &["status:todo"], json!({ "status": "todo", "created_at": now - 2 * HOUR }));

    set_clock(&clock, now - 2 * HOUR + 60 * MIN);
    emit_dispatched(&store, &caller, "task-a2-first", "worker-task-a2-first-a2", Some(2), Some(1));
    for tid in ["task-ancient-1", "task-ancient-2", "task-cross"] {
        store
            .emit_event(&caller, "task.approved", tid, Some(json!({ "task_id": tid })))
            .unwrap();
    }

    set_clock(&clock, now - 50 * MIN);
    for (idx, (tid, created)) in [
        ("task-ancient-1", now - 10 * DAY),
        ("task-ancient-2", now - 10 * DAY),
        ("task-cross", now - 30 * HOUR),
    ]
    .into_iter()
    .enumerate()
    {
        put_task_node(
            &store,
            &caller,
            tid,
            &["status:done"],
            json!({
                "status": "done",
                "created_ms": created,
                "submitted_at_ms": now - 55 * MIN,
                "promoted_at_ms": now - 50 * MIN,
                "submitted_change": 500 + idx,
                "updated_at_ms": now - HOUR,
            }),
        );
    }

    // Bump task-migrated's updated_at_ms into the 24h window without changing its old lifecycle.
    set_clock(&clock, now - 10 * MIN);
    put_task_node(
        &store,
        &caller,
        "task-migrated",
        &["status:done"],
        json!({
            "status": "done",
            "created_ms": now - 40 * HOUR,
            "submitted_at_ms": now - 36 * HOUR,
            "promoted_at_ms": now - 36 * HOUR,
            "submitted_change": 599,
            "updated_at_ms": now - 10 * MIN,
        }),
    );

    let rep = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            window_hours: 24,
            min_task_samples: 1,
            now_ms: Some(now),
            ..Default::default()
        },
    )
    .unwrap();
    let fps: Vec<&str> = rep.violations.iter().map(|v| v.fingerprint.as_str()).collect();
    assert!(!fps.contains(&"eff:land:stage_bottleneck:review"), "violations={:?}", rep.violations);
    assert!(!fps.contains(&"eff:land:stage_bottleneck:promote"), "violations={:?}", rep.violations);
    assert!(!fps.contains(&"eff:land:stage_bottleneck:work"), "violations={:?}", rep.violations);
    assert!(!fps.iter().any(|f| f.starts_with("eff:land:repeated_shift_left:")), "fps={fps:?}");
    assert!(!fps.contains(&"eff:kv:compaction_thrash"), "fps={fps:?}");
    let q_v = rep
        .violations
        .iter()
        .find(|v| v.fingerprint == "eff:land:stage_bottleneck:queue")
        .expect("in-lookback attempt=2 first dispatch (60m) must be kept");
    assert!(
        q_v.detail.contains("N=1") && q_v.detail.contains("task-a2-first (60.0m)"),
        "only task-a2-first should appear in 24h queue samples: {}",
        q_v.detail
    );

    // 6. Stale body.updated_at_ms (approved 25h ago, promoted 10m ago) MUST be included,
    //    while --now-ms replay ignores future promoted_at_ms and future submitted_at_ms.
    let (store_r, caller_r, clock_r) = clocked_mem_store(now - 25 * HOUR);
    let tel_r = store_r.open_sibling("telemetry.db").unwrap().unwrap();
    put_task_node(
        &store_r,
        &caller_r,
        "task-stale-upd",
        &["status:done"],
        json!({
            "status": "done",
            "created_at": now - 25 * HOUR - 5 * MIN,
            "approved_at_ms": now - 25 * HOUR,
            "submitted_at_ms": now - 20 * MIN,
            "promoted_at_ms": now - 10 * MIN,
            "submitted_change": 701,
            "updated_at_ms": now - 25 * HOUR,
        }),
    );
    // Submitted before `now`, promoted AFTER `now` -> not yet landed at `now`.
    set_clock(&clock_r, now - 10 * MIN);
    put_task_node(
        &store_r,
        &caller_r,
        "task-future-prom",
        &["status:done"],
        json!({
            "status": "done",
            "created_at": now - 30 * MIN,
            "approved_at_ms": now - 20 * MIN,
            "submitted_at_ms": now - 10 * MIN,
            "promoted_at_ms": now + 60 * MIN,
            "submitted_change": 702,
            "updated_at_ms": now - 20 * MIN,
        }),
    );
    // Submitted AFTER `now` -> must not count in landed_ids / uncached_tokens_per_landed_cl.
    put_task_node(
        &store_r,
        &caller_r,
        "task-future-sub",
        &["status:done"],
        json!({
            "status": "done",
            "created_at": now - 30 * MIN,
            "approved_at_ms": now - 20 * MIN,
            "submitted_at_ms": now + 30 * MIN,
            "submitted_change": 703,
            "updated_at_ms": now - 20 * MIN,
        }),
    );
    insert_usage(
        &tel_r,
        &caller_r,
        "u-future-sub",
        now - 25 * MIN,
        "worker-task-future-sub",
        ("slot-a", "b-a"),
        (Some(5_000), Some(0), None),
    );
    let rep_r = evaluate_runtime_efficiency(
        &store_r,
        &EfficiencyAuditOptions {
            window_hours: 24,
            min_samples: 1,
            min_task_samples: 1,
            now_ms: Some(now),
        },
    )
    .unwrap();
    let prom_r = rep_r
        .violations
        .iter()
        .find(|v| v.fingerprint == "eff:land:stage_bottleneck:promote")
        .expect("task with stale updated_at_ms promoted in-window must be included");
    assert!(
        prom_r.detail.contains("N=1") && prom_r.detail.contains("task-stale-upd (1490.0m)"),
        "future-promoted/submitted tasks must be excluded on replay: {}",
        prom_r.detail
    );
    assert_eq!(metric_val(&rep_r, "uncached_tokens_per_landed_cl"), None);
}

#[test]
fn eff_land_01_tracks_node_put_holds_and_task_lifecycle_events() {
    use impromptu_store::Handle;
    const MIN: i64 = 60_000;
    const DAY: i64 = 24 * 60 * MIN;
    let now = 1_800_000_000_000_i64;
    let t0 = now - 500 * MIN;
    let (store, caller, clock) = clocked_mem_store(now - 10 * DAY);

    // 1. Pre-lookback task created blocked 10d ago (outside 7d lookback), later unblocked
    //    in one commit via node.put(status:todo) followed by task.unblocked at the same ts.
    put_task_node(
        &store,
        &caller,
        "task-prelb-unblock",
        &["status:blocked", "parked"],
        json!({ "status": "blocked", "created_ms": now - 10 * DAY }),
    );

    set_clock(&clock, t0);
    // 2. Legacy node.put-only blocked+parked task (no task.created/task.updated/tags delta),
    //    unblocked via node.put(status:todo) + task.unblocked at +300m, dispatched +1m.
    put_task_node(
        &store,
        &caller,
        "task-np-unblock",
        &["status:blocked"],
        json!({ "status": "blocked", "created_ms": t0 }),
    );
    // 3. Legacy node.put-only blocked+parked task unblocked strictly via node.put (no
    //    task.unblocked): status flips to todo at +100m while parked until +200m, dispatch +1m.
    put_task_node(
        &store,
        &caller,
        "task-np-parked",
        &["status:blocked", "parked"],
        json!({ "status": "blocked", "created_ms": t0 }),
    );
    // 4. Prerequisite closed via task.done (not task.updated) at +250m and later bumped by
    //    migration at +400m; dependent dispatched at +251m => 1m queue wait (not 251m).
    put_task_node(
        &store,
        &caller,
        "task-dep-done-ev",
        &["status:in_progress"],
        json!({ "status": "in_progress", "created_at": t0 }),
    );
    put_task_node(
        &store,
        &caller,
        "task-q-done-ev",
        &["status:todo"],
        json!({ "status": "todo", "created_at": t0 }),
    );
    store
        .edge_put_kind(
            &caller,
            "task-q-done-ev",
            &Handle::Node("task-dep-done-ev".into()),
            "depends_on",
        )
        .unwrap();
    // 5. Ready 60m, then task.needs_decision (no status field in payload) for 200m, then
    //    task.decided(status=todo), dispatched +1m => 61m queue wait.
    put_task_node(
        &store,
        &caller,
        "task-q-decide",
        &["status:todo"],
        json!({ "status": "todo", "created_at": t0 }),
    );
    // 6. Legacy node.put-only in_review (30m work, 100m review) and approved -> blocked
    //    (200m) -> approved (5m) before submit (3m + 5m + 5m = 13m promote, not 213m).
    put_task_node(
        &store,
        &caller,
        "task-np-stages",
        &["status:in_progress"],
        json!({ "status": "in_progress", "created_ms": t0 }),
    );
    emit_dispatched(&store, &caller, "task-np-stages", "worker-task-np-stages", Some(1), Some(1));

    set_clock(&clock, t0 + 10 * MIN);
    put_task_node(
        &store,
        &caller,
        "task-np-unblock",
        &["status:blocked", "parked"],
        json!({ "status": "blocked", "created_ms": t0 }),
    );

    set_clock(&clock, t0 + 30 * MIN);
    put_task_node(
        &store,
        &caller,
        "task-np-stages",
        &["status:in_review"],
        json!({ "status": "in_review", "created_ms": t0 }),
    );

    set_clock(&clock, t0 + 60 * MIN);
    store
        .emit_event(
            &caller,
            "task.needs_decision",
            "task-q-decide",
            Some(json!({ "task_id": "task-q-decide", "decision_id": "d1", "question": "ok?" })),
        )
        .unwrap();

    set_clock(&clock, t0 + 100 * MIN);
    put_task_node(
        &store,
        &caller,
        "task-np-parked",
        &["status:todo", "parked"],
        json!({ "status": "todo", "created_ms": t0 }),
    );

    set_clock(&clock, t0 + 130 * MIN);
    put_task_node(
        &store,
        &caller,
        "task-np-stages",
        &["status:approved"],
        json!({ "status": "approved", "created_ms": t0 }),
    );
    store
        .emit_event(
            &caller,
            "task.approved",
            "task-np-stages",
            Some(json!({ "task_id": "task-np-stages" })),
        )
        .unwrap();

    set_clock(&clock, t0 + 133 * MIN);
    put_task_node(
        &store,
        &caller,
        "task-np-stages",
        &["status:blocked"],
        json!({ "status": "blocked", "created_ms": t0 }),
    );

    set_clock(&clock, t0 + 200 * MIN);
    put_task_node(
        &store,
        &caller,
        "task-np-parked",
        &["status:todo"],
        json!({ "status": "todo", "created_ms": t0 }),
    );
    set_clock(&clock, t0 + 201 * MIN);
    emit_dispatched(&store, &caller, "task-np-parked", "worker-task-np-parked", Some(1), Some(1));

    set_clock(&clock, t0 + 250 * MIN);
    store
        .emit_event(
            &caller,
            "task.done",
            "task-dep-done-ev",
            Some(json!({
                "task_id": "task-dep-done-ev",
                "prev_status": "in_progress",
                "status": "done",
                "resolution": "already_shipped",
            })),
        )
        .unwrap();
    set_clock(&clock, t0 + 251 * MIN);
    emit_dispatched(&store, &caller, "task-q-done-ev", "worker-task-q-done-ev", Some(1), Some(1));

    set_clock(&clock, t0 + 260 * MIN);
    store
        .emit_event(
            &caller,
            "task.decided",
            "task-q-decide",
            Some(json!({ "task_id": "task-q-decide", "decision_id": "d1", "status": "todo" })),
        )
        .unwrap();
    set_clock(&clock, t0 + 261 * MIN);
    emit_dispatched(&store, &caller, "task-q-decide", "worker-task-q-decide", Some(1), Some(1));

    set_clock(&clock, t0 + 300 * MIN);
    for (tid, created) in [
        ("task-np-unblock", t0),
        ("task-prelb-unblock", now - 10 * DAY),
    ] {
        put_task_node(
            &store,
            &caller,
            tid,
            &["status:todo"],
            json!({ "status": "todo", "created_ms": created }),
        );
        store
            .emit_event(
                &caller,
                "task.unblocked",
                tid,
                Some(json!({ "task_id": tid, "node_id": tid, "status": "todo" })),
            )
            .unwrap();
    }
    set_clock(&clock, t0 + 301 * MIN);
    emit_dispatched(&store, &caller, "task-np-unblock", "worker-task-np-unblock", Some(1), Some(1));
    emit_dispatched(
        &store,
        &caller,
        "task-prelb-unblock",
        "worker-task-prelb-unblock",
        Some(1),
        Some(1),
    );

    set_clock(&clock, t0 + 333 * MIN);
    put_task_node(
        &store,
        &caller,
        "task-np-stages",
        &["status:approved"],
        json!({ "status": "approved", "created_ms": t0 }),
    );
    let sub = t0 + 338 * MIN;
    let prom = t0 + 343 * MIN;
    set_clock(&clock, prom);
    put_task_node(
        &store,
        &caller,
        "task-np-stages",
        &["status:done"],
        json!({
            "status": "done",
            "created_ms": t0,
            "submitted_at_ms": sub,
            "promoted_at_ms": prom,
            "submitted_change": 801,
        }),
    );

    // Migration touch bumps task-dep-done-ev's updated_at_ms past task-q-done-ev's dispatch.
    set_clock(&clock, t0 + 400 * MIN);
    put_task_node(
        &store,
        &caller,
        "task-dep-done-ev",
        &["status:done"],
        json!({ "status": "done", "created_at": t0, "updated_at_ms": t0 + 400 * MIN }),
    );

    let rep = evaluate_runtime_efficiency(
        &store,
        &EfficiencyAuditOptions {
            window_hours: 24,
            min_task_samples: 1,
            now_ms: Some(now),
            ..Default::default()
        },
    )
    .unwrap();
    let q_v = rep
        .violations
        .iter()
        .find(|v| v.fingerprint == "eff:land:stage_bottleneck:queue")
        .expect("task-q-decide (61m) must be the sole slow queue sample");
    assert!(
        q_v.detail.contains("N=6")
            && q_v.detail.contains("p90=61.0m")
            && q_v.detail.contains(
                "slowest=[task-q-decide (61.0m), task-np-parked (1.0m), task-np-unblock (1.0m)]"
            ),
        "unexpected queue detail: {}",
        q_v.detail
    );
    assert!(
        !rep.violations.iter().any(|v| v.fingerprint == "eff:land:stage_bottleneck:work"),
        "node.put in_review must keep work at 30m: {:?}",
        rep.violations
    );
    assert!(
        !rep.violations.iter().any(|v| v.fingerprint == "eff:land:stage_bottleneck:promote"),
        "node.put approved->blocked->approved must keep promote at 13m: {:?}",
        rep.violations
    );
    let rev_v = rep
        .violations
        .iter()
        .find(|v| v.fingerprint == "eff:land:stage_bottleneck:review")
        .expect("node.put in_review must attribute 100m to review");
    assert!(rev_v.detail.contains("task-np-stages (100.0m)"), "detail={}", rev_v.detail);
}
