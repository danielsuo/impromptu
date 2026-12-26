use crate::common::*;
use impromptu_models::{
    ensure_model_tables, model_from_json, upsert_models_for_provider, ModelMeta,
};
use impromptu_telemetry::{
    ensure_usage_events_tables, ingest_quota, ingest_usage, query_usage_events_filtered,
    telemetry_store, CallOutcome, CapabilityValue, GuardrailAxis, GuardrailAxisKind,
    GuardrailCompleteness, ModelTargetRef, ObservationProvenance,
    QuotaConstraint, QuotaPoolKind, QuotaProfile, QuotaProfileRecord, QuotaSnapshot,
    QuotaSnapshotRecord, SharingScope, SourceKind, TokenUsage, UnavailableReason, UnmeteredReason,
    UsageEvent, UsageEventQuery,
};
use impromptu_store::{epoch_now_ms, human_caller, Caller, Store};
use impromptu_tape::{traces_db_path_for_store, TraceDb};
use impromptu_ui::{start_server, ServerConfig};
use serde_json::{json, Value};

#[derive(Default)]
struct TestRollingProfile {
    bucket_key: String,
    provider: String,
    surface: String,
    bucket_id: String,
    display_name: String,
    pool_kind: QuotaPoolKind,
    sharing_scope: SharingScope,
    window_ms: i64,
    unit: String,
    limit_units: Option<f64>,
    remaining_units: Option<f64>,
    remaining_fraction: Option<f64>,
    reset_at_ms: Option<i64>,
    burn_pct_per_hr: Option<f64>,
    unmetered: bool,
    extra_constraints: Vec<QuotaConstraint>,
    meta: Option<Value>,
    updated_ms: i64,
}

impl TestRollingProfile {
    fn into_profile(self) -> QuotaProfile {
        let mut constraints = Vec::new();
        if self.unmetered {
            constraints.push(QuotaConstraint::Unmetered {
                id: "unmetered".into(),
                reason: UnmeteredReason::default(),
            });
        } else if self.remaining_fraction.is_some()
            || self.remaining_units.is_some()
            || self.limit_units.is_some()
            || self.reset_at_ms.is_some()
            || self.burn_pct_per_hr.is_some()
        {
            let unit = if self.unit.is_empty() { "percent".into() } else { self.unit };
            let win = if self.window_ms > 0 { self.window_ms } else { 72_000_000 };
            constraints.push(QuotaConstraint::RollingBudget {
                id: "default".into(),
                window_ms: win,
                unit,
                remaining_fraction: self.remaining_fraction,
                remaining_units: self.remaining_units,
                limit_units: self.limit_units,
                reset_at_ms: self.reset_at_ms,
                burn_pct_per_hr: self.burn_pct_per_hr,
                eta_to_exhaust_ms: None,
                scopes_sharing_cap: vec![],
            });
        }
        constraints.extend(self.extra_constraints);
        QuotaProfile {
            bucket_key: self.bucket_key,
            provider: self.provider,
            surface: self.surface,
            bucket_id: self.bucket_id,
            display_name: self.display_name,
            pool_kind: self.pool_kind,
            sharing_scope: self.sharing_scope,
            constraints,
            meta: self.meta,
            updated_ms: self.updated_ms,
            ..Default::default()
        }
    }
}

fn put_profile(store: &Store, caller: &Caller, spec: TestRollingProfile) {
    ingest_quota(store, caller, &[spec.into_profile()], &[]).unwrap();
}

fn put_snapshot(
    store: &Store,
    caller: &Caller,
    bucket_key: &str,
    ts_ms: i64,
    remaining_fraction: Option<f64>,
    errors_429: u64,
) {
    ingest_quota(
        store,
        caller,
        &[],
        &[QuotaSnapshot {
            bucket_key: bucket_key.into(),
            constraint_id: "default".into(),
            ts_ms,
            remaining_fraction,
            errors_429,
            ..Default::default()
        }],
    )
    .unwrap();
}

fn seed_model_and_bucket(store: &Store, now_ms: i64) {
    ensure_model_tables(store).unwrap();
    let caller = human_caller();
    put_profile(
        store,
        &caller,
        TestRollingProfile {
            bucket_key: "primary:bucket-low".into(),
            provider: "provider-a".into(),
            surface: "api-v1".into(),
            bucket_id: "bucket-low".into(),
            display_name: "Low Bucket".into(),
            sharing_scope: SharingScope::SharedPool,
            window_ms: 72_000_000,
            unit: "units".into(),
            limit_units: Some(1_000_000.0),
            remaining_units: Some(40_000.0),
            remaining_fraction: Some(0.04),
            reset_at_ms: Some(now_ms + 3_600_000),
            burn_pct_per_hr: Some(18.5),
            meta: Some(json!({
                "tier": "pro",
                "source_links": [
                    { "label": "Bucket Monitor", "kind": "monitoring", "url": "https://example.invalid/mon/bucket", "surface": "api-v1" }
                ]
            })),
            updated_ms: now_ms,
            ..Default::default()
        },
    );

    put_profile(
        store,
        &caller,
        TestRollingProfile {
            bucket_key: "primary:bucket-healthy".into(),
            provider: "provider-a".into(),
            surface: "api-v1".into(),
            bucket_id: "bucket-healthy".into(),
            display_name: "Healthy Bucket".into(),
            sharing_scope: SharingScope::Isolated,
            window_ms: 72_000_000,
            unit: "requests".into(),
            limit_units: Some(5_000.0),
            remaining_units: Some(4_600.0),
            remaining_fraction: Some(0.92),
            reset_at_ms: Some(now_ms + 7_200_000),
            burn_pct_per_hr: Some(1.2),
            meta: Some(json!({"tier": "flash"})),
            updated_ms: now_ms,
            ..Default::default()
        },
    );

    let mut meta_low = json!({
        "source_links": [
            { "label": "Model Monitor", "kind": "monitoring", "url": "https://example.invalid/mon/alpha-pro", "surface": "api-v1" },
            { "label": "Local Store", "kind": "local", "path": "~/.local/state/usage.json", "surface": "local" }
        ]
    });
    ModelMeta {
        bucket_key: Some("primary:bucket-low".into()),
        in_config: true,
        ..Default::default()
    }
    .merge_into(&mut meta_low);

    let mut meta_healthy = json!({});
    ModelMeta {
        bucket_key: Some("primary:bucket-healthy".into()),
        in_config: true,
        ..Default::default()
    }
    .merge_into(&mut meta_healthy);

    let m_low = model_from_json(&json!({
        "id": "alpha-pro",
        "provider": "provider-a",
        "bucket_id": "bucket-low",
        "status": "live",
        "available": true,
        "meta": meta_low,
    }))
    .unwrap();
    let m_healthy = model_from_json(&json!({
        "id": "alpha-flash",
        "provider": "provider-a",
        "bucket_id": "bucket-healthy",
        "status": "live",
        "available": true,
        "meta": meta_healthy,
    }))
    .unwrap();
    upsert_models_for_provider(store, &caller, "provider-a", &[m_low, m_healthy], now_ms).unwrap();

    put_snapshot(store, &caller, "primary:bucket-low", now_ms - 600_000, Some(0.10), 0);
    put_snapshot(store, &caller, "primary:bucket-low", now_ms, Some(0.04), 1);
}

fn seed_usage(store: &Store, now_ms: i64) {
    ensure_usage_events_tables(store).unwrap();
    ingest_usage(
        store,
        &human_caller(),
        &[
            UsageEvent {
                event_id: "obs-u1".into(),
                ts_ms: now_ms - 120_000,
                provenance: ObservationProvenance {
                    source_kind: SourceKind::LiveTurn,
                    source_id: "live".into(),
                    precedence: SourceKind::LiveTurn.default_precedence(),
                    agent_id: "worker1".into(),
                    ..Default::default()
                },
                target: ModelTargetRef {
                    provider: "provider-a".into(),
                    endpoint: "api-v1".into(),
                    bucket_key: "primary:bucket-low".into(),
                    model: "alpha-pro".into(),
                    ..Default::default()
                },
                tokens: Some(TokenUsage {
                    input_uncached: Some(400),
                    cache_read: Some(800),
                    output_visible: Some(300),
                    output_thought: Some(150),
                    ..Default::default()
                }),
                outcome: CallOutcome {
                    http_attempts: 1,
                    completed_turns: 1,
                    requests_429_tracked: 1,
                    latency_ms: Some(420),
                    ..Default::default()
                },
                ..Default::default()
            },
            UsageEvent {
                event_id: "obs-u2".into(),
                ts_ms: now_ms - 90_000,
                provenance: ObservationProvenance {
                    source_kind: SourceKind::LiveTurn,
                    source_id: "live".into(),
                    precedence: SourceKind::LiveTurn.default_precedence(),
                    agent_id: "worker1".into(),
                    ..Default::default()
                },
                target: ModelTargetRef {
                    provider: "provider-a".into(),
                    endpoint: "api-v1".into(),
                    bucket_key: "primary:bucket-low".into(),
                    model: "alpha-pro".into(),
                    ..Default::default()
                },
                outcome: CallOutcome {
                    http_attempts: 1,
                    completed_turns: 0,
                    errors_429: 1,
                    requests_429_tracked: 1,
                    latency_ms: Some(950),
                    http_status: Some(429),
                    ..Default::default()
                },
                ..Default::default()
            },
            UsageEvent {
                event_id: "obs-u3".into(),
                ts_ms: now_ms - 60_000,
                provenance: ObservationProvenance {
                    source_kind: SourceKind::LiveTurn,
                    source_id: "live".into(),
                    precedence: SourceKind::LiveTurn.default_precedence(),
                    agent_id: "worker2".into(),
                    ..Default::default()
                },
                target: ModelTargetRef {
                    provider: "provider-b".into(),
                    endpoint: "api-v2".into(),
                    bucket_key: "primary:bucket-healthy".into(),
                    model: "alpha-flash".into(),
                    ..Default::default()
                },
                tokens: Some(TokenUsage {
                    input_uncached: Some(400),
                    cache_read: Some(100),
                    output_visible: Some(200),
                    output_thought: Some(50),
                    ..Default::default()
                }),
                outcome: CallOutcome {
                    http_attempts: 1,
                    completed_turns: 1,
                    requests_429_tracked: 1,
                    latency_ms: Some(180),
                    ..Default::default()
                },
                ..Default::default()
            },
        ],
    )
    .unwrap();
}

#[tokio::test]
async fn observatory_state_probe_history_bulk_and_layouts() {
    let dir = tempfile::tempdir().unwrap();
    let main_db = dir.path().join("obs_main.db");
    let extra_db = dir.path().join("extra.db");
    let main_store = impromptu_store::open_store_path(&main_db).unwrap();
    let extra_store = impromptu_store::open_store_path(&extra_db).unwrap();
    ensure_model_tables(&main_store).unwrap();
    ensure_model_tables(&extra_store).unwrap();
    upsert_agent(
        &extra_store,
        "worker-extra",
        "worker",
        None,
        Some(json!({"model": "alpha-pro"})),
        None,
    );

    let mut cfg = ServerConfig::new(&main_db)
        .with_store("extra", &extra_db);
    cfg.port = 0;
    cfg.poll_ms = 15;
    let srv = start_server(with_tape_plugin(cfg)).await.unwrap();
    let u = Ui::from_parts(dir, main_db.clone(), main_store, srv);

    // Empty observatory fields degrade gracefully before seeding.
    let empty_state = u.req("GET", "/api/state", None, 200).await;
    assert!(empty_state["quota_profiles"].is_array());
    assert!(empty_state["switch_plan"].is_array());
    assert_eq!(empty_state["usage_summary"]["requests"], 0);

    let now_ms = epoch_now_ms();
    seed_model_and_bucket(&u.store, now_ms);
    seed_model_and_bucket(&extra_store, now_ms);
    seed_usage(&u.store, now_ms);
    // Write an un-backfilled TraceDb entry and prove /api/state, /api/quota/summary, /api/usage/series do NOT scan traces.db.
    {
        let tdb = TraceDb::open(traces_db_path_for_store(&main_db)).unwrap();
        tdb.append(
            "worker1",
            99,
            1,
            "step.done",
            json!({"model": "alpha-pro", "tokens_in": 99_999, "tokens_out": 9_999, "ms": 1}),
        )
        .unwrap();
    }
    upsert_agent(
        &u.store,
        "worker1",
        "worker",
        Some("node-1"),
        Some(json!({"model": "alpha-pro"})),
        Some(json!({"runtime_model": "alpha-pro", "recent_429_count": 1})),
    );
    upsert_agent(
        &u.store,
        "worker2",
        "worker",
        None,
        Some(json!({"model": "alpha-flash"})),
        Some(json!({"runtime_model": "alpha-flash"})),
    );

    // 1. /api/state, /api/quota/summary, /api/usage/series, and /api/models/catalog include quota_profiles, switch_plan, usage_summary.
    let state = u.req("GET", "/api/state", None, 200).await;
    let buckets = state["quota_profiles"].as_array().unwrap();
    assert_eq!(buckets.len(), 2);
    let low_b = buckets.iter().find(|b| b["bucket_key"] == "primary:bucket-low").unwrap();
    assert_eq!(low_b["active_agents"], 1);
    assert_eq!(low_b["constraints"][0]["kind"], "rolling_budget");
    assert_eq!(low_b["constraints"][0]["remaining_fraction"], 0.04);
    assert_eq!(low_b["constraints"][0]["remaining_units"], 40_000.0);
    assert_eq!(low_b["constraints"][0]["limit_units"], 1_000_000.0);

    let plan = state["switch_plan"].as_array().unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0]["agent_id"], "worker1");
    assert_eq!(plan[0]["severity"], "P0");
    assert_eq!(plan[0]["recommended_model"], "alpha-flash");
    assert_eq!(plan[0]["recommended_bucket"], "primary:bucket-healthy");

    assert_eq!(state["usage_summary"]["effective_window_mins"], 1440.0);
    assert_eq!(state["usage_summary"]["requests"], 3);
    assert_eq!(state["usage_summary"]["tokens_in"], 1700);
    assert_eq!(state["usage_summary"]["uncached_input_tokens"], 800);
    assert_eq!(state["usage_summary"]["tokens_cached"], 900);
    assert_eq!(state["usage_summary"]["tokens_out"], 500);
    assert_eq!(state["usage_summary"]["tokens_thought"], 200);
    assert_eq!(state["usage_summary"]["generated_tokens"], 700);
    assert_eq!(state["usage_summary"]["non_cached_tokens"], 1500);
    assert_eq!(state["usage_summary"]["total_tokens"], 2400);
    assert_eq!(state["usage_summary"]["avg_input_per_req"], 566.67);
    assert_eq!(state["usage_summary"]["cache_hit_ratio"], 0.5294);
    assert!(state["usage_summary"]["requests_per_min"].as_f64().unwrap() > 0.0);
    assert!(state["usage_summary"]["requests_per_hr"].as_f64().unwrap() > 0.0);
    assert!(state["usage_summary"]["tokens_per_min"].as_f64().unwrap() > 0.0);
    assert!(state["usage_summary"]["non_cached_tokens_per_min"].as_f64().unwrap() > 0.0);
    assert_eq!(state["usage_summary"]["share_of_total_tokens_pct"], 100.0);
    assert_eq!(state["usage_summary"]["last_model"], "alpha-flash");
    assert_eq!(state["usage_summary"]["errors_429"], 1);
    assert_eq!(state["usage_summary"]["latency_p50_ms"], 420);
    assert_eq!(state["usage_summary"]["latency_p95_ms"], 950);
    assert_eq!(state["usage_summary"]["per_agent"]["worker1"]["errors_429"], 1);
    assert_eq!(state["usage_summary"]["per_agent"]["worker1"]["last_model"], "alpha-pro");
    assert_eq!(state["usage_summary"]["per_model"]["alpha-flash"]["requests"], 1);
    assert_eq!(state["usage_summary"]["per_model"]["alpha-flash"]["non_cached_tokens"], 650);
    assert!(
        low_b["constraints"][0]["eta_to_exhaust_ms"]
            .as_i64()
            .is_some_and(|v| v > 700_000 && v < 850_000)
    );

    let qsum_res = u.req("GET", "/api/quota/summary", None, 200).await;
    assert_eq!(qsum_res["quota_profiles"].as_array().unwrap().len(), 2);
    assert_eq!(qsum_res["switch_plan"].as_array().unwrap().len(), 1);
    let useries_res = u.req("GET", "/api/usage/series?window=24h", None, 200).await;
    assert_eq!(useries_res["usage_summary"]["requests"], 3);
    let models_res = u.req("GET", "/api/models/catalog", None, 200).await;
    assert!(
        models_res["models"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["source_links"].as_array().is_none_or(Vec::is_empty)),
        "default slim /api/models/catalog should omit per-model source_links: {}",
        models_res["models"]
    );
    let models_full_res = u.req("GET", "/api/models/catalog?detail=full", None, 200).await;
    assert!(
        models_full_res["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == "alpha-pro" && m["source_links"].as_array().is_some_and(|a| a.len() == 1)),
        "expected URL source_links on alpha-pro model in /api/models/catalog?detail=full: {}",
        models_full_res["models"]
    );
    assert!(
        useries_res["mine_usage_summary"]["source_links"]
            .as_array()
            .is_some_and(|a| a.len() >= 2),
        "expected source_links on mine_usage_summary: {}",
        useries_res["mine_usage_summary"]
    );

    // Federated state also includes observatory fields.
    let fed = u.req("GET", "/api/state?stores=all", None, 200).await;
    assert_eq!(fed["quota_profiles"].as_array().unwrap().len(), 2);
    assert!(fed["usage_summary"]["requests"].as_u64().unwrap() >= 3);

    // 2. POST /api/models/probe is removed (404); /api/models/refresh emits models.refresh.
    u.req("POST", "/api/models/probe", None, 404).await;
    let ref_res = u.req("POST", "/api/models/refresh", None, 202).await;
    assert_eq!(ref_res["ok"], true);
    assert_eq!(ref_res["event"]["kind"], "models.refresh");

    // 3. GET /api/usage/series validates windows (incl. window=all, 20h, bucket/endpoint), agent filter, and by_agent_series.
    u.req("GET", "/api/usage/series?window=2h", None, 400).await;
    let hist_bucket =
        u.req("GET", "/api/usage/series?window=1h&bucket=primary:bucket-low", None, 200).await;
    assert_eq!(hist_bucket["ok"], true);
    assert_eq!(hist_bucket["window"], "1h");
    assert_eq!(hist_bucket["quota_profiles"].as_array().unwrap().len(), 1);
    assert!(
        hist_bucket["quota_profiles"][0]["meta"]["source_links"]
            .as_array()
            .is_some_and(|a| a.len() == 1),
        "expected profile meta.source_links in /api/usage/series: {}",
        hist_bucket["quota_profiles"][0]
    );
    assert_eq!(hist_bucket["quota_snapshots"].as_array().unwrap().len(), 2);
    assert_eq!(hist_bucket["usage_summary"]["requests"], 2);
    assert_eq!(hist_bucket["usage_summary"]["errors_429"], 1);

    let hist = u.req("GET", "/api/usage/series?window=1h", None, 200).await;
    let tb_arr = hist["trace_buckets"].as_array().unwrap();
    assert!(tb_arr.len() >= 60, "expected dense 1h grid >= 60 buckets, got {}", tb_arr.len());
    assert!(tb_arr.iter().any(|b| b["requests"].as_u64() == Some(0)), "expected zero-filled empty buckets");
    assert_eq!(hist["usage_summary"]["requests"], 3);
    assert_eq!(hist["usage_summary"]["effective_window_mins"], 60.0);
    let tb0 = tb_arr
        .iter()
        .fold((0u64, 0u64, 0u64, 0u64, 0u64), |acc, b| {
            (
                acc.0 + b["requests"].as_u64().unwrap_or(0),
                acc.1 + b["uncached_input_tokens"].as_u64().unwrap_or(0),
                acc.2 + b["generated_tokens"].as_u64().unwrap_or(0),
                acc.3 + b["non_cached_tokens"].as_u64().unwrap_or(0),
                acc.4 + b["total_tokens"].as_u64().unwrap_or(0),
            )
        });
    assert_eq!(tb0, (3, 800, 700, 1500, 2400));
    assert!(tb_arr.iter().any(|b| b["requests_per_hr"].as_f64().unwrap_or(0.0) > 0.0));

    // Reset-epoch burn_pct_per_hr + eta_to_exhaust_ms hydrated from quota_snapshots when omitted on QuotaProfile.
    put_profile(
        &u.store,
        &human_caller(),
        TestRollingProfile {
            bucket_key: "primary:bucket-derived".into(),
            provider: "provider-a".into(),
            surface: "api-v1".into(),
            bucket_id: "bucket-derived".into(),
            display_name: "Derived Burn Bucket".into(),
            sharing_scope: SharingScope::SharedPool,
            window_ms: 72_000_000,
            unit: "requests".into(),
            limit_units: Some(10_000.0),
            remaining_units: Some(6_000.0),
            remaining_fraction: Some(0.60),
            reset_at_ms: Some(now_ms + 7_200_000),
            updated_ms: now_ms,
            ..Default::default()
        },
    );
    put_snapshot(&u.store, &human_caller(), "primary:bucket-derived", now_ms - 1_800_000, Some(0.80), 0);
    put_snapshot(&u.store, &human_caller(), "primary:bucket-derived", now_ms, Some(0.60), 0);
    let derived_state = u.req("GET", "/api/state", None, 200).await;
    let derived_b = derived_state["quota_profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["bucket_key"] == "primary:bucket-derived")
        .unwrap();
    assert_eq!(derived_b["constraints"][0]["burn_pct_per_hr"], 40.0);
    assert_eq!(derived_b["constraints"][0]["eta_to_exhaust_ms"], 5_400_000);

    // Explicit positive stored burn_pct_per_hr populates eta_to_exhaust_ms on the RollingBudget constraint.
    put_profile(
        &u.store,
        &human_caller(),
        TestRollingProfile {
            bucket_key: "primary:bucket-neg".into(),
            provider: "provider-a".into(),
            surface: "api-v1".into(),
            bucket_id: "bucket-neg".into(),
            display_name: "Neg Burn Bucket".into(),
            sharing_scope: SharingScope::SharedPool,
            window_ms: 72_000_000,
            unit: "requests".into(),
            limit_units: Some(10_000.0),
            remaining_units: Some(5_000.0),
            remaining_fraction: Some(0.50),
            reset_at_ms: Some(now_ms + 36_000_000),
            burn_pct_per_hr: Some(10.0),
            updated_ms: now_ms,
            ..Default::default()
        },
    );
    let neg_state = u.req("GET", "/api/state", None, 200).await;
    let neg_b = neg_state["quota_profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["bucket_key"] == "primary:bucket-neg")
        .unwrap();
    assert_eq!(neg_b["constraints"][0]["burn_pct_per_hr"], 10.0);
    assert_eq!(neg_b["constraints"][0]["eta_to_exhaust_ms"], 18_000_000);

    // Seed 10 more agents (>10 total) to test by_agent_series Top-10 + "Others", window=all, 20h, endpoint, and agent filter.
    {
        let fleet: Vec<UsageEvent> = (1..=10)
            .map(|i| UsageEvent {
                event_id: format!("fleet-{i:02}"),
                ts_ms: now_ms - 30_000,
                provenance: ObservationProvenance {
                    source_kind: SourceKind::LiveTurn,
                    source_id: "live".into(),
                    precedence: SourceKind::LiveTurn.default_precedence(),
                    agent_id: format!("fleet-{i:02}"),
                    ..Default::default()
                },
                target: ModelTargetRef {
                    provider: "provider-b".into(),
                    endpoint: "api-v2".into(),
                    bucket_key: "primary:bucket-healthy".into(),
                    model: "alpha-flash".into(),
                    ..Default::default()
                },
                tokens: Some(TokenUsage {
                    input_uncached: Some(((15 - i) * 100 - 100) as u64),
                    cache_read: Some(100),
                    output_visible: Some(50),
                    output_thought: Some(10),
                    ..Default::default()
                }),
                outcome: CallOutcome {
                    http_attempts: 1,
                    completed_turns: 1,
                    requests_429_tracked: 1,
                    latency_ms: Some(120),
                    ..Default::default()
                },
                ..Default::default()
            })
            .collect();
        ingest_usage(&u.store, &human_caller(), &fleet).unwrap();
    }
    let hist_6h_ep = u
        .req("GET", "/api/usage/series?window=6h&endpoint=api-v1", None, 200)
        .await;
    assert_eq!(hist_6h_ep["window"], "6h");
    assert_eq!(hist_6h_ep["endpoint"], "api-v1");
    assert_eq!(hist_6h_ep["usage_summary"]["requests"], 2);
    assert_eq!(hist_6h_ep["usage_summary"]["errors_429"], 1);
    let hist_all = u.req("GET", "/api/usage/series?window=all", None, 200).await;
    assert_eq!(hist_all["window"], "all");
    assert!(hist_all["step_ms"].as_i64().unwrap() >= 60_000);
    let series = hist_all["by_agent_series"].as_array().unwrap();
    assert_eq!(series.len(), 11);
    assert_eq!(series[10]["agent"], "Others");
    assert_eq!(series[10]["is_others"], true);
    assert_eq!(series[10]["others_count"], 2);
    let grid_len = hist_all["trace_buckets"].as_array().unwrap().len();
    for s in series {
        assert_eq!(s["points"].as_array().unwrap().len(), grid_len);
    }

    let hist_agent = u.req("GET", "/api/usage/series?window=all&agent=worker1", None, 200).await;
    assert_eq!(hist_agent["agent"], "worker1");
    assert_eq!(hist_agent["usage_summary"]["requests"], 2);
    assert_eq!(hist_agent["by_agent_series"].as_array().unwrap().len(), 1);
    assert_eq!(hist_agent["by_agent_series"][0]["agent"], "worker1");

    // 4. POST /api/agents/bulk validates inputs and executes multi-store / partial batches.
    u.req("POST", "/api/agents/bulk", Some(r#"{"action":"set_model","targets":[]}"#), 400).await;
    u.req(
        "POST",
        "/api/agents/bulk",
        Some(r#"{"action":"set_model","targets":[{"agent_id":"worker1"}]}"#),
        400,
    )
    .await;
    u.req(
        "POST",
        "/api/agents/bulk",
        Some(r#"{"action":"bogus","targets":[{"agent_id":"worker1"}]}"#),
        400,
    )
    .await;

    let bulk_ok = u
        .req(
            "POST",
            "/api/agents/bulk",
            Some(
                r#"{"action":"set_model","model":"alpha-flash","targets":[{"agent_id":"worker1"},{"store_id":"extra","agent_id":"worker-extra"}]}"#,
            ),
            200,
        )
        .await;
    assert_eq!(bulk_ok["ok"], true);
    assert_eq!(bulk_ok["succeeded"], 2);
    assert_eq!(bulk_ok["failed"], 0);

    let bulk_partial = u
        .req(
            "POST",
            "/api/agents/bulk",
            Some(
                r#"{"action":"stop","targets":[{"agent_id":"worker1"},{"agent_id":"missing-agent"}]}"#,
            ),
            200,
        )
        .await;
    assert_eq!(bulk_partial["ok"], false);
    assert_eq!(bulk_partial["succeeded"], 1);
    assert_eq!(bulk_partial["failed"], 1);
    assert_eq!(bulk_partial["results"][0]["ok"], true);
    assert_eq!(bulk_partial["results"][1]["ok"], false);

    // 5. Strict store scoping + watermarked backfill: external usage_store.json, non-store
    //    `ext-*.jsonl` trajectories, and unregistered telemetry.jsonl entries must NOT leak into
    //    `usage`, while store-registered trajectories, telemetry, and traces DO backfill idempotently.
    let u_scoped = Ui::start_seeded(
        "obs_scoped.db",
        |store, db_path| {
            let tdb = TraceDb::open(traces_db_path_for_store(db_path)).unwrap();
            tdb.append(
                "worker1",
                1,
                1,
                "step.done",
                json!({
                    "model": "alpha-pro",
                    "tokens_in": 1200,
                    "tokens_cached": 800,
                    "tokens_out": 300,
                    "tokens_thought": 150,
                    "ms": 420
                }),
            )
            .unwrap();
            tdb.append(
                "worker1",
                2,
                1,
                "model.error",
                json!({"model": "alpha-pro", "error": "HTTP 429 rate limit exhausted", "ms": 950}),
            )
            .unwrap();
            tdb.append(
                "worker2",
                1,
                1,
                "step.done",
                json!({
                    "model": "alpha-flash",
                    "tokens_in": 500,
                    "tokens_cached": 100,
                    "tokens_out": 200,
                    "tokens_thought": 50,
                    "ms": 180
                }),
            )
            .unwrap();
            upsert_agent(
                store,
                "worker1",
                "worker",
                None,
                Some(json!({"model": "alpha-pro"})),
                Some(json!({"runtime_model": "alpha-pro"})),
            );
            upsert_agent(
                store,
                "worker2",
                "worker",
                None,
                Some(json!({"model": "alpha-flash"})),
                Some(json!({"runtime_model": "alpha-flash"})),
            );
            upsert_agent(
                store,
                "worker-traj",
                "worker",
                None,
                Some(json!({"model": "alpha-flash"})),
                Some(json!({"runtime_model": "alpha-flash"})),
            );
            let dir = db_path.parent().unwrap();
            let now_sec = ((epoch_now_ms() / 60_000) * 60_000) / 1000;
            std::fs::write(
                dir.join("usage_store.json"),
                serde_json::to_vec(&json!({
                    "minute_buckets": {
                        now_sec.to_string(): {
                            "ext13\0alpha-flash": {
                                "agent": "ext13",
                                "model": "alpha-flash",
                                "requests": 5,
                                "in_tok": 2500,
                                "out_tok": 250
                            }
                        }
                    }
                }))
                .unwrap(),
            )
            .unwrap();
            let traj_day = dir.join("trajectories").join("2026-12-02");
            let traj_reg = dir.join("trajectories").join("worker-traj");
            std::fs::create_dir_all(&traj_day).unwrap();
            std::fs::create_dir_all(&traj_reg).unwrap();
            std::fs::write(
                traj_day.join("ext-9999-1.jsonl"),
                format!(
                    "{}\n{}\n",
                    json!({"header": {"init_state": {"plugin_state": {"model_hint": {"model": "alpha-pro"}}}}}),
                    json!({"kind": "model", "ts_ms": 1500, "output": {"Ok": {"tokens_in": 9999, "tokens_out": 999}}})
                ),
            )
            .unwrap();
            std::fs::write(
                traj_reg.join("sess-1.jsonl"),
                format!(
                    "{}\n{}\n",
                    json!({"header": {"init_state": {"plugin_state": {"model_hint": {"model": "alpha-flash"}}}}}),
                    json!({"kind": "model", "ts_ms": 1500, "output": {"Ok": {"tokens_in": 400, "tokens_out": 40, "ms": 90}}})
                ),
            )
            .unwrap();
            std::fs::write(
                dir.join("telemetry.jsonl"),
                format!(
                    "{}\n",
                    json!({"kind": "step.done", "agent": "unregistered-worker", "model": "alpha-pro", "ts_ms": epoch_now_ms(), "tokens_in": 7777, "tokens_out": 777})
                ),
            )
            .unwrap();
            let now_ev = epoch_now_ms();
            ensure_usage_events_tables(store).unwrap();
            let evs = vec![
                UsageEvent {
                    event_id: "scoped-w1-1".into(),
                    ts_ms: now_ev,
                    provenance: ObservationProvenance {
                        source_kind: SourceKind::LiveTurn,
                        source_id: "live".into(),
                        precedence: SourceKind::LiveTurn.default_precedence(),
                        agent_id: "worker1".into(),
                        ..Default::default()
                    },
                    target: ModelTargetRef {
                        model: "alpha-pro".into(),
                        ..Default::default()
                    },
                    tokens: Some(TokenUsage {
                        input_uncached: Some(400),
                        cache_read: Some(800),
                        output_visible: Some(300),
                        output_thought: Some(150),
                        ..Default::default()
                    }),
                    outcome: CallOutcome {
                        http_attempts: 1,
                        completed_turns: 1,
                        latency_ms: Some(420),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                UsageEvent {
                    event_id: "scoped-w1-2".into(),
                    ts_ms: now_ev,
                    provenance: ObservationProvenance {
                        source_kind: SourceKind::LiveTurn,
                        source_id: "live".into(),
                        precedence: SourceKind::LiveTurn.default_precedence(),
                        agent_id: "worker1".into(),
                        ..Default::default()
                    },
                    target: ModelTargetRef {
                        model: "alpha-pro".into(),
                        ..Default::default()
                    },
                    outcome: CallOutcome {
                        http_attempts: 1,
                        requests_429_tracked: 1,
                        latency_ms: Some(950),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                UsageEvent {
                    event_id: "scoped-w2-1".into(),
                    ts_ms: now_ev,
                    provenance: ObservationProvenance {
                        source_kind: SourceKind::LiveTurn,
                        source_id: "live".into(),
                        precedence: SourceKind::LiveTurn.default_precedence(),
                        agent_id: "worker2".into(),
                        ..Default::default()
                    },
                    target: ModelTargetRef {
                        model: "alpha-flash".into(),
                        ..Default::default()
                    },
                    tokens: Some(TokenUsage {
                        input_uncached: Some(400),
                        cache_read: Some(100),
                        output_visible: Some(200),
                        output_thought: Some(50),
                        ..Default::default()
                    }),
                    outcome: CallOutcome {
                        http_attempts: 1,
                        completed_turns: 1,
                        latency_ms: Some(180),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                UsageEvent {
                    event_id: "scoped-wtraj-1".into(),
                    ts_ms: now_ev,
                    provenance: ObservationProvenance {
                        source_kind: SourceKind::HarnessTranscript,
                        source_id: "transcript".into(),
                        precedence: SourceKind::HarnessTranscript.default_precedence(),
                        agent_id: "worker-traj".into(),
                        ..Default::default()
                    },
                    target: ModelTargetRef {
                        model: "alpha-flash".into(),
                        ..Default::default()
                    },
                    tokens: Some(TokenUsage {
                        input_uncached: Some(400),
                        output_visible: Some(40),
                        ..Default::default()
                    }),
                    outcome: CallOutcome {
                        http_attempts: 1,
                        completed_turns: 1,
                        latency_ms: Some(90),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ];
            let stats = ingest_usage(store, &human_caller(), &evs).unwrap();
            assert_eq!(stats.inserted, 4);
            // Re-ingesting identical event_ids is a no-op (zero duplicates).
            let second = ingest_usage(store, &human_caller(), &evs).unwrap();
            assert_eq!(second.inserted, 0);
            assert_eq!(query_usage_events_filtered(store, &UsageEventQuery::default()).unwrap().len(), 4);
        },
        with_tape_plugin,
    )
    .await;
    let hist_scoped = u_scoped.req("GET", "/api/usage/series?window=1h", None, 200).await;
    let per_agent = hist_scoped["usage_summary"]["per_agent"].as_object().unwrap();
    assert_eq!(per_agent["worker1"]["requests"], 2);
    assert_eq!(per_agent["worker2"]["requests"], 1);
    assert_eq!(per_agent["worker-traj"]["requests"], 1);
    assert_eq!(per_agent["worker-traj"]["tokens_in"], 400);
    assert!(!per_agent.contains_key("ext"));
    assert!(!per_agent.contains_key("ext13"));
    assert!(!per_agent.contains_key("unregistered-worker"));
    u_scoped.end().await;
}

#[tokio::test]
async fn quota_history_all_downsamples_and_bounds_payload() {
    fn seed_dense_history(store: &Store, now_ms: i64) {
        let caller = human_caller();
        ensure_usage_events_tables(store).unwrap();
        let mut dense_profiles = Vec::with_capacity(15);
        let mut dense_ops = Vec::with_capacity(6_000);
        for b in 0..15 {
            let bkey = format!("cloud_a:prod:pool-{b:02}");
            dense_profiles.push(
                TestRollingProfile {
                    bucket_key: bkey.clone(),
                    provider: "cloud_a".into(),
                    surface: "cloud_a:prod".into(),
                    bucket_id: format!("pool-{b:02}"),
                    display_name: format!("Pool {b:02}"),
                    sharing_scope: SharingScope::SharedPool,
                    window_ms: 72_000_000,
                    unit: "reqs".into(),
                    limit_units: Some(100_000.0),
                    remaining_units: Some(62_000.0),
                    remaining_fraction: Some(0.62),
                    reset_at_ms: Some(now_ms + 3_600_000),
                    burn_pct_per_hr: Some(2.5),
                    updated_ms: now_ms,
                    ..Default::default()
                }
                .into_profile(),
            );
            // 400 samples over ~6 days per bucket (6,000 samples total), with sharp trough & reset peak.
            for i in 0..400_i64 {
                let ts = now_ms - (400 - i) * 1_250_000;
                let frac = if i == 133 {
                    0.05 // sharp burn trough
                } else if i == 266 {
                    1.0 // quota reset peak
                } else if i == 399 {
                    0.62 // latest sample
                } else {
                    0.85 - ((i % 50) as f64) * 0.01
                };
                let rec = QuotaSnapshotRecord::from_snapshot(&QuotaSnapshot {
                    bucket_key: bkey.clone(),
                    constraint_id: "default".into(),
                    ts_ms: ts,
                    remaining_fraction: Some(frac),
                    ..Default::default()
                })
                .unwrap();
                dense_ops.push(
                    impromptu_store::CommitOp::table_put(&caller.principal, &rec, true).unwrap(),
                );
            }
        }
        ingest_quota(store, &caller, &dense_profiles, &[]).unwrap();
        telemetry_store(store).unwrap().commit(&[], &dense_ops).unwrap();
        // Seed 12 agents across 6 days so trace_buckets + by_agent_series span full window=all.
        let mut usage = Vec::new();
        for a in 0..12 {
            let ag = format!("agent-{a:02}");
            for step in 0..50_i64 {
                usage.push(UsageEvent {
                    event_id: format!("u-{a}-{step}"),
                    ts_ms: now_ms - (50 - step) * 8_640_000,
                    provenance: ObservationProvenance {
                        source_kind: SourceKind::LiveTurn,
                        source_id: "live".into(),
                        precedence: SourceKind::LiveTurn.default_precedence(),
                        agent_id: ag.clone(),
                        ..Default::default()
                    },
                    target: ModelTargetRef {
                        provider: "cloud_a".into(),
                        endpoint: "cloud_a:prod".into(),
                        bucket_key: format!("cloud_a:prod:pool-{:02}", a % 15),
                        model: "model-alpha-pro".into(),
                        ..Default::default()
                    },
                    tokens: Some(TokenUsage {
                        input_uncached: Some(600),
                        cache_read: Some(400),
                        output_visible: Some(150),
                        output_thought: Some(50),
                        ..Default::default()
                    }),
                    outcome: CallOutcome {
                        http_attempts: 2,
                        completed_turns: 2,
                        requests_429_tracked: 2,
                        latency_ms: Some(120),
                        ..Default::default()
                    },
                    ..Default::default()
                });
            }
        }
        ingest_usage(store, &caller, &usage).unwrap();
    }

    let now_ms = epoch_now_ms();
    let u = Ui::start_seeded("quota_downsample.db", |s, _| seed_dense_history(s, now_ms), with_tape_plugin).await;

    let raw_all = agent_test_common::http::raw_http(
        u.addr,
        "GET",
        "/api/usage/series?window=all",
        &[],
        None,
    )
    .await;
    assert_eq!(raw_all.status, 200);
    let body_bytes = raw_all.body().len();
    assert!(
        body_bytes < 300 * 1024,
        "expected /api/usage/series?window=all payload < 300 KB, got {body_bytes} bytes"
    );

    let parsed: serde_json::Value = serde_json::from_str(raw_all.body()).unwrap();
    // Window totals must remain 100% exact despite series downsampling (12 agents * 50 * 2 = 1200 reqs).
    assert_eq!(parsed["usage_summary"]["requests"], 1200);
    assert_eq!(parsed["usage_summary"]["tokens_in"], 600_000);
    assert_eq!(parsed["usage_summary"]["non_cached_tokens"], 480_000);

    let tb_len = parsed["trace_buckets"].as_array().unwrap().len();
    assert!((100..=140).contains(&tb_len), "expected ~121 trace buckets for window=all, got {tb_len}");

    let samples = parsed["quota_snapshots"].as_array().unwrap();
    let pool0: Vec<&serde_json::Value> = samples
        .iter()
        .filter(|s| s["bucket_key"] == "cloud_a:prod:pool-00")
        .collect();
    assert!(
        pool0.len() <= 140 && pool0.len() >= 40,
        "expected pool-00 downsampled to 40..=140 pts, got {}",
        pool0.len()
    );
    // Chronological order, burn trough (0.05), reset peak (1.0), and latest sample preserved.
    for w in pool0.windows(2) {
        assert!(w[0]["ts_ms"].as_i64().unwrap() <= w[1]["ts_ms"].as_i64().unwrap());
    }
    let min_frac = pool0
        .iter()
        .filter_map(|s| s["remaining_fraction"].as_f64())
        .fold(f64::INFINITY, f64::min);
    let max_frac = pool0
        .iter()
        .filter_map(|s| s["remaining_fraction"].as_f64())
        .fold(f64::NEG_INFINITY, f64::max);
    assert!((min_frac - 0.05).abs() < 1e-6, "burn trough lost: {min_frac}");
    assert!((max_frac - 1.0).abs() < 1e-6, "reset peak lost: {max_frac}");
    assert_eq!(pool0.last().unwrap()["ts_ms"], now_ms - 1_250_000);
    assert!((pool0.last().unwrap()["remaining_fraction"].as_f64().unwrap() - 0.62).abs() < 1e-6);

    // Single-bucket filter keeps up to ~180 points and remains < 300 KB.
    let single = u
        .req("GET", "/api/usage/series?window=all&bucket=cloud_a:prod:pool-00", None, 200)
        .await;
    let single_len = single["quota_snapshots"].as_array().unwrap().len();
    assert!((120..=180).contains(&single_len), "expected 120..=180 pts for single bucket, got {single_len}");

    // 24h & 6h payloads also stay well under 300 KB.
    for win in ["24h", "6h"] {
        let r = agent_test_common::http::raw_http(u.addr, "GET", &format!("/api/usage/series?window={win}"), &[], None).await;
        assert_eq!(r.status, 200);
        assert!(r.body().len() < 300 * 1024, "window={win} payload too large: {} bytes", r.body().len());
    }

    u.end().await;
}

#[tokio::test] // allow_core_test
async fn wave0a_ram_cache_eliminates_24h_scan_and_invalidates_cleanly() {
    use impromptu_models::{record_model_status, upsert_models_for_provider, Model};
    use impromptu_store::Caller;

    let now_ms = epoch_now_ms();
    let u = Ui::start_seeded(
        "wave0a_obs_cache.db",
        |store, _| {
            ensure_model_tables(store).unwrap();
            let caller = Caller::new("wave0a");
            upsert_models_for_provider(
                store,
                &caller,
                "primary",
                &[Model {
                    id: "primary/fast-1".into(),
                    display_name: "Fast 1".into(),
                    available: true,
                    status: "live".into(),
                    ..Default::default()
                }],
                now_ms,
            )
            .unwrap();
            // 27 profiles with 12h-old snapshots only (>1h ago) and null burn_pct_per_hr.
            let mut sample_ops = Vec::new();
            for i in 0..27usize {
                let bkey = format!("primary:old-{i:02}");
                let prec = QuotaProfileRecord::from_profile(
                    &TestRollingProfile {
                        bucket_key: bkey.clone(),
                        provider: "primary".into(),
                        surface: "prod".into(),
                        bucket_id: format!("old-{i:02}"),
                        remaining_fraction: Some(0.90),
                        updated_ms: now_ms,
                        ..Default::default()
                    }
                    .into_profile(),
                )
                .unwrap();
                sample_ops.push(
                    impromptu_store::CommitOp::table_put(&caller.principal, &prec, false).unwrap(),
                );
                for step in 0..40i64 {
                    let ts_ms = now_ms - (12 * 3_600_000) + step * 60_000;
                    let srec = QuotaSnapshotRecord::from_snapshot(&QuotaSnapshot {
                        bucket_key: bkey.clone(),
                        constraint_id: "default".into(),
                        ts_ms,
                        remaining_fraction: Some(1.0 - (step as f64) * 0.002),
                        ..Default::default()
                    })
                    .unwrap();
                    sample_ops.push(
                        impromptu_store::CommitOp::table_put(&caller.principal, &srec, true)
                            .unwrap(),
                    );
                }
            }
            ensure_usage_events_tables(store).unwrap();
            telemetry_store(store).unwrap().commit(&[], &sample_ops).unwrap();
            // 1 profile with recent 30m snapshots inside the bounded 1h reset-epoch burn window.
            put_profile(
                store,
                &caller,
                TestRollingProfile {
                    bucket_key: "primary:recent-burn".into(),
                    provider: "primary".into(),
                    surface: "prod".into(),
                    bucket_id: "recent-burn".into(),
                    remaining_fraction: Some(0.60),
                    updated_ms: now_ms,
                    ..Default::default()
                },
            );
            put_snapshot(store, &caller, "primary:recent-burn", now_ms - 1_800_000, Some(0.80), 0);
            put_snapshot(store, &caller, "primary:recent-burn", now_ms, Some(0.60), 0);
        },
        with_tape_plugin,
    )
    .await;

    // 1. Cold/first read computes bounded 1h burn (40.0) without scanning >1h history.
    let st1 = u.req("GET", "/api/state", None, 200).await;
    let buckets = st1["quota_profiles"].as_array().unwrap();
    let recent = buckets.iter().find(|b| b["bucket_key"] == "primary:recent-burn").unwrap();
    assert!((recent["constraints"][0]["burn_pct_per_hr"].as_f64().unwrap() - 40.0).abs() < 0.1);
    let old0 = buckets.iter().find(|b| b["bucket_key"] == "primary:old-00").unwrap();
    assert!(
        old0["constraints"][0]["burn_pct_per_hr"].is_null(),
        "expected bounded 1h lookback to skip 12h-old snapshots: {old0}"
    );

    // 2. Warm RAM cache serves /api/state and /api/quota/summary rapidly (< 40ms median even in debug builds).
    let mut state_times = Vec::new();
    let mut model_times = Vec::new();
    for _ in 0..5 {
        let t0 = std::time::Instant::now();
        let st_warm = u.req("GET", "/api/state", None, 200).await;
        state_times.push(t0.elapsed().as_millis());
        assert_eq!(st_warm["models"].as_array().unwrap().len(), 1);

        let t1 = std::time::Instant::now();
        let m_warm = u.req("GET", "/api/quota/summary?window=24h", None, 200).await;
        model_times.push(t1.elapsed().as_millis());
        assert_eq!(m_warm["quota_profiles"].as_array().unwrap().len(), 28);
    }
    state_times.sort();
    model_times.sort();
    let state_budget_ms = if cfg!(debug_assertions) { 100 } else { 40 };
    let models_budget_ms = if cfg!(debug_assertions) { 40 } else { 15 };
    eprintln!("[wave0a] warm /api/state ms={state_times:?} /api/quota/summary ms={model_times:?}");
    assert!(
        state_times[2] < state_budget_ms,
        "warm /api/state median {}ms (expected <{state_budget_ms}ms)",
        state_times[2]
    );
    assert!(
        model_times[2] < models_budget_ms,
        "warm /api/quota/summary median {}ms (expected <{models_budget_ms}ms)",
        model_times[2]
    );

    // 3. /api/state strips heavy guardrail_bounds.series_24h chart payloads while /api/usage/series keeps them,
    //    and SWR /api/state serves warm cached observatory data rapidly even after TTL elapses.
    for sr in st1["slot_rollups"].as_array().into_iter().flatten() {
        if let Some(gb) = sr.get("guardrail_bounds").and_then(|v| v.as_object()) {
            assert!(
                !gb.contains_key("series_24h"),
                "/api/state must omit heavy series_24h chart payload: {sr}"
            );
        }
    }
    let qh = u
        .req("GET", "/api/usage/series?window=24h&bucket=primary:old-00", None, 200)
        .await;
    assert_eq!(qh["quota_profiles"].as_array().unwrap().len(), 1);
    assert_eq!(qh["quota_profiles"][0]["bucket_key"], "primary:old-00");
    assert_eq!(qh["quota_snapshots"].as_array().unwrap().len(), 40);
    assert!(
        qh["quota_profiles"][0]["constraints"][0]["burn_pct_per_hr"].is_null(),
        "expected /api/usage/series?window=24h to match 1h burn helper and return null for 12h-old snapshots: {}",
        qh["quota_profiles"][0]
    );

    let qh_recent = u
        .req("GET", "/api/usage/series?window=24h&bucket=primary:recent-burn", None, 200)
        .await;
    let qh_recent_burn =
        qh_recent["quota_profiles"][0]["constraints"][0]["burn_pct_per_hr"].as_f64().unwrap();
    assert!((qh_recent_burn - 40.0).abs() < 0.01, "expected 40.0, got {qh_recent_burn}");

    // Stale persisted burn_pct_per_hr (>1h old updated_ms with no recent 1h snapshots) decays to null
    // identically on /api/quota/summary and /api/usage/series?window=24h.
    put_profile(
        &u.store,
        &human_caller(),
        TestRollingProfile {
            bucket_key: "primary:stale-burn".into(),
            provider: "primary".into(),
            surface: "prod".into(),
            bucket_id: "stale-burn".into(),
            display_name: "Stale Burn".into(),
            remaining_fraction: Some(0.50),
            burn_pct_per_hr: Some(25.0),
            updated_ms: now_ms - 2 * 3_600_000,
            ..Default::default()
        },
    );
    let _ = u.req("POST", "/api/models/refresh", Some("{}"), 202).await;
    let m_stale = u.req("GET", "/api/quota/summary?window=24h", None, 200).await;
    let stale_in_models = m_stale["quota_profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["bucket_key"] == "primary:stale-burn")
        .unwrap();
    assert!(
        stale_in_models["constraints"][0]["burn_pct_per_hr"].is_null(),
        "expected stale burn_pct_per_hr to decay on /api/quota/summary: {stale_in_models}"
    );
    let qh_stale = u
        .req("GET", "/api/usage/series?window=24h&bucket=primary:stale-burn", None, 200)
        .await;
    assert!(
        qh_stale["quota_profiles"][0]["constraints"][0]["burn_pct_per_hr"].is_null(),
        "expected stale burn_pct_per_hr to decay on /api/usage/series: {}",
        qh_stale["quota_profiles"][0]
    );

    // 4. Direct Store mutations invalidate ObservatorySnapshot immediately.
    record_model_status(
        &u.store,
        &Caller::new("wave0a"),
        "primary/fast-1",
        false,
        Some(now_ms + 120_000),
        Some("exhausted"),
    )
    .unwrap();
    let m_after = u.req("GET", "/api/models/catalog?include_unavailable=1", None, 200).await;
    assert_eq!(m_after["models"][0]["available"], false);
    assert_eq!(m_after["models"][0]["status"], "429_exhausted");

    // 5. Explicit POST /api/models/refresh invalidates cleanly.
    let _ = u.req("POST", "/api/models/refresh", Some("{}"), 202).await;
    let m_rollups = u.req("GET", "/api/usage/series?window=24h", None, 200).await;
    assert!(m_rollups["slot_rollups"].is_array());
    assert!(m_rollups["endpoint_rollups"].is_array());
    assert!(m_rollups["mine_usage_summary"].is_object());
    let qh_ep = u
        .req("GET", "/api/usage/series?window=24h&endpoint=primary", None, 200)
        .await;
    assert_eq!(qh_ep["endpoint"], "primary");
    assert!(qh_ep["endpoint_rollups"].is_array());

    // 6. Incremental local usage sync (`silent = true` in-place upsert on an existing minute
    //    bucket + `usage.synced` event, or piggybacked on an unrelated event) invalidates both
    //    `/api/usage/series` and `/api/models` immediately.
    ensure_usage_events_tables(&u.store).unwrap();
    let min_ms = ((now_ms - 60_000) / 60_000) * 60_000;
    let mut ev = UsageEvent {
        event_id: format!("col1m:{min_ms}:collector:worker1:primary/fast-1:primary"),
        ts_ms: min_ms,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "collector".into(),
            precedence: SourceKind::LiveTurn.default_precedence(),
            agent_id: "worker1".into(),
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: "primary".into(),
            endpoint: "primary".into(),
            model: "primary/fast-1".into(),
            ..Default::default()
        },
        tokens: Some(TokenUsage {
            input_uncached: Some(1_000),
            output_visible: Some(200),
            ..Default::default()
        }),
        outcome: CallOutcome {
            http_attempts: 3,
            completed_turns: 3,
            requests_429_tracked: 3,
            ..Default::default()
        },
        ..Default::default()
    };
    let sync_caller = Caller::new("usage-collector");
    ingest_usage(&u.store, &sync_caller, std::slice::from_ref(&ev)).unwrap();
    u.store
        .emit_event(&sync_caller, "usage.synced", "usage", Some(json!({ "ts_ms": now_ms })))
        .unwrap();
    let qh_v1 = u.req("GET", "/api/usage/series?window=1h", None, 200).await;
    let m_v1 = u.req("GET", "/api/usage/summary?window=1h", None, 200).await;
    let base_qh_reqs = qh_v1["usage_summary"]["requests"].as_u64().unwrap_or(0);
    let base_m_reqs = m_v1["usage_summary"]["requests"].as_u64().unwrap_or(0);

    ev.outcome.http_attempts = 11;
    ev.outcome.completed_turns = 11;
    ev.outcome.requests_429_tracked = 11;
    ev.tokens.as_mut().unwrap().input_uncached = Some(5_000);
    ingest_usage(&u.store, &sync_caller, std::slice::from_ref(&ev)).unwrap();
    u.store
        .emit_event(
            &sync_caller,
            "usage.synced",
            "usage",
            Some(json!({ "ts_ms": now_ms + 1_000 })),
        )
        .unwrap();
    let qh_v2 = u.req("GET", "/api/usage/series?window=1h", None, 200).await;
    let m_v2 = u.req("GET", "/api/usage/summary?window=1h", None, 200).await;
    assert_eq!(qh_v2["usage_summary"]["requests"].as_u64(), Some(base_qh_reqs + 8));
    assert_eq!(m_v2["usage_summary"]["requests"].as_u64(), Some(base_m_reqs + 8));

    // Same `(ts_ms, event_id)` in-place silent update followed only by an unrelated event (verifies
    // counter-fingerprinted `query_silent_usage_marker` on `usage_events` + `usage_rollups` rows).
    ev.outcome.http_attempts = 16;
    ev.outcome.completed_turns = 16;
    ev.outcome.requests_429_tracked = 16;
    ev.tokens.as_mut().unwrap().input_uncached = Some(8_000);
    ingest_usage(&u.store, &sync_caller, std::slice::from_ref(&ev)).unwrap();
    u.store
        .emit_event(&sync_caller, "unrelated.ping", "*", None)
        .unwrap();
    let qh_v3 = u.req("GET", "/api/usage/series?window=1h", None, 200).await;
    assert_eq!(qh_v3["usage_summary"]["requests"].as_u64(), Some(base_qh_reqs + 13));

    // Silent `ingest_usage` without any Store event also invalidates immediately via telemetry db stamp.
    ev.outcome.http_attempts = 20;
    ev.outcome.completed_turns = 20;
    ev.outcome.requests_429_tracked = 20;
    ev.tokens.as_mut().unwrap().input_uncached = Some(10_000);
    ingest_usage(&u.store, &sync_caller, &[ev]).unwrap();
    let qh_v4 = u.req("GET", "/api/usage/series?window=1h", None, 200).await;
    assert_eq!(qh_v4["usage_summary"]["requests"].as_u64(), Some(base_qh_reqs + 17));

    u.end().await;
}

#[tokio::test] // allow_core_test
async fn quota_history_real_windows_and_rpm_no_w1h_fabrication() {
    use impromptu_models::{upsert_models_for_provider, Model};
    use impromptu_store::Caller;
    use impromptu_telemetry::{
        ensure_usage_events_tables, ingest_usage, CallOutcome, ModelTargetRef,
        ObservationProvenance, SourceKind, TokenUsage, UsageEvent,
    };

    let now_ms = epoch_now_ms();
    let u = Ui::start_seeded(
        "obs_real_windows_rpm.db",
        |store, _| {
            ensure_model_tables(store).unwrap();
            ensure_usage_events_tables(store).unwrap();
            let caller = Caller::new("win-check");
            upsert_models_for_provider(
                store,
                &caller,
                "primary",
                &[Model {
                    id: "primary/window-check".into(),
                    display_name: "Window Check".into(),
                    available: true,
                    status: "live".into(),
                    ..Default::default()
                }],
                now_ms,
            )
            .unwrap();
            let mut records = Vec::new();
            // Seed distinct counts per age bucket:
            // - 5m ago: 3 reqs (1 x 429) -> 15m = 3 (0.2000 req/min, NOT w1h/15)
            // - 30m ago: 12 reqs -> 1h = 15 (0.2500 req/min)
            // - 3h ago: 60 reqs -> 6h = 75 (0.2083 req/min)
            // - 12h ago: 120 reqs -> 24h = 195 (0.1354 req/min)
            // - 48h ago: 240 reqs -> all = 435
            for (dt_ms, count, errs_429) in [
                (5 * 60_000i64, 3usize, 1u64),
                (30 * 60_000, 12, 0),
                (3 * 3_600_000, 60, 0),
                (12 * 3_600_000, 120, 0),
                (48 * 3_600_000, 240, 0),
            ] {
                for i in 0..count {
                    let e429 = if i == 0 { errs_429 } else { 0 };
                    records.push(UsageEvent {
                        event_id: format!("win-{dt_ms}-{i}"),
                        ts_ms: now_ms - dt_ms + (i as i64 * 10),
                        provenance: ObservationProvenance {
                            source_kind: SourceKind::LiveTurn,
                            source_id: "live".into(),
                            precedence: SourceKind::LiveTurn.default_precedence(),
                            agent_id: "worker-win".into(),
                            ..Default::default()
                        },
                        target: ModelTargetRef {
                            provider: "primary".into(),
                            endpoint: "primary:edge".into(),
                            bucket_key: "primary:edge:pool".into(),
                            model: "primary/window-check".into(),
                            ..Default::default()
                        },
                        tokens: Some(TokenUsage {
                            input_uncached: Some(600),
                            cache_read: Some(400),
                            output_visible: Some(100),
                            ..Default::default()
                        }),
                        outcome: CallOutcome {
                            http_attempts: 1,
                            completed_turns: u64::from(e429 == 0),
                            errors_429: e429,
                            requests_429_tracked: 1,
                            ..Default::default()
                        },
                        ..Default::default()
                    });
                }
            }
            ingest_usage(store, &caller, &records).unwrap();
        },
        with_tape_plugin,
    )
    .await;

    let cases = [
        ("15m", 900_000i64, 3u64, 1u64, 3.0 / 15.0),
        ("1h", 3_600_000, 15, 1, 15.0 / 60.0),
        ("6h", 21_600_000, 75, 1, 75.0 / 360.0),
        ("24h", 86_400_000, 195, 1, 195.0 / 1440.0),
    ];
    for (win, want_win_ms, want_reqs, want_429, want_rpm) in cases {
        let resp = u
            .req(
                "GET",
                &format!("/api/usage/series?window={win}&model=primary/window-check"),
                None,
                200,
            )
            .await;
        assert_eq!(resp["window"], win);
        assert_eq!(resp["window_ms"].as_i64(), Some(want_win_ms), "{win} window_ms");
        assert_eq!(
            resp["usage_summary"]["requests"].as_u64(),
            Some(want_reqs),
            "{win} requests"
        );
        assert_eq!(
            resp["usage_summary"]["errors_429"].as_u64(),
            Some(want_429),
            "{win} errors_429"
        );
        let got_rpm = resp["usage_summary"]["requests_per_min"].as_f64().unwrap();
        assert!(
            (got_rpm - want_rpm).abs() < 1e-3,
            "{win} requests_per_min={got_rpm} != expected {want_rpm} (must not fabricate w1h/15)"
        );
    }

    let resp_all = u
        .req("GET", "/api/usage/series?window=all&model=primary/window-check", None, 200)
        .await;
    assert_eq!(resp_all["usage_summary"]["requests"].as_u64(), Some(435));
    assert!(resp_all["window_ms"].as_i64().unwrap_or(0) >= 48 * 3_600_000);
    assert!(
        !resp_all["trace_buckets"].as_array().unwrap().is_empty(),
        "all window must emit trace_buckets"
    );

    u.end().await;
}

#[tokio::test]
async fn quota_history_collector_1m_dedup_group_by_and_multi_filter_q() {
    use impromptu_models::{ensure_model_tables, model_from_json, upsert_models_for_provider};
    use impromptu_store::Caller;
    use impromptu_telemetry::{
        ensure_usage_events_tables, ingest_usage, CallOutcome, ModelTargetRef,
        ObservationProvenance, SourceKind, TokenUsage, UsageEvent,
    };

    let now_ms = epoch_now_ms();
    let u = Ui::start_seeded(
        "quota_collector_dedup.db",
        |store, _| {
            let caller = Caller::new("test");
            ensure_model_tables(store).unwrap();
            ensure_usage_events_tables(store).unwrap();
            upsert_models_for_provider(
                store,
                &caller,
                "primary",
                &[
                    model_from_json(&json!({
                        "id": "primary/alpha-fast",
                        "provider": "primary",
                        "surface": "primary:east",
                        "bucket_id": "pool-a",
                        "slot_family": "slot-fast",
                        "status": "available",
                        "available": true,
                        "meta": { "bucket_key": "primary:east:pool-a", "slot_family": "slot-fast" }
                    }))
                    .unwrap(),
                    model_from_json(&json!({
                        "id": "primary/beta-deep",
                        "provider": "primary",
                        "surface": "primary:west",
                        "bucket_id": "pool-b",
                        "slot_family": "slot-deep",
                        "status": "available",
                        "available": true,
                        "meta": { "bucket_key": "primary:west:pool-b", "slot_family": "slot-deep" }
                    }))
                    .unwrap(),
                ],
                now_ms,
            )
            .unwrap();

            let c_min = ((now_ms - 30 * 60_000) / 60_000) * 60_000;
            let c_mid = c_min + 10 * 60_000;
            let c_max = ((now_ms - 5 * 60_000) / 60_000) * 60_000;
            let live_tail_ts = c_max + 120_000;
            let old_backfill_ts = c_min - 6 * 3_600_000;

            ingest_usage(
                store,
                &caller,
                &[
                    // Lower-precedence HarnessTranscript + higher-precedence LiveTurn sharing `dedup_key`:
                    // LiveTurn (`precedence = 3`) wins, preserving latency_ms = 250 without double-counting!
                    UsageEvent {
                        event_id: format!("transcript:{c_min}:ag1:alpha"),
                        dedup_key: Some("dk:ag1:alpha".into()),
                        ts_ms: c_min,
                        provenance: ObservationProvenance {
                            source_kind: SourceKind::HarnessTranscript,
                            source_id: "claude".into(),
                            precedence: SourceKind::HarnessTranscript.default_precedence(),
                            agent_id: "agent-1".into(),
                            ..Default::default()
                        },
                        target: ModelTargetRef {
                            provider: "primary".into(),
                            endpoint: "primary:east".into(),
                            bucket_key: "primary:east:pool-a".into(),
                            model: "primary/alpha-fast".into(),
                            ..Default::default()
                        },
                        tokens: Some(TokenUsage {
                            input_uncached: Some(600),
                            cache_read: Some(400),
                            output_visible: Some(200),
                            output_thought: Some(50),
                            ..Default::default()
                        }),
                        outcome: CallOutcome {
                            http_attempts: 10,
                            completed_turns: 10,
                            errors_429: 0,
                            requests_429_tracked: 10,
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                    UsageEvent {
                        event_id: "live:overlap:ag1".into(),
                        dedup_key: Some("dk:ag1:alpha".into()),
                        ts_ms: c_min + 15_000,
                        provenance: ObservationProvenance {
                            source_kind: SourceKind::LiveTurn,
                            source_id: "live".into(),
                            precedence: SourceKind::LiveTurn.default_precedence(),
                            agent_id: "agent-1".into(),
                            ..Default::default()
                        },
                        target: ModelTargetRef {
                            provider: "primary".into(),
                            endpoint: "primary:east".into(),
                            bucket_key: "primary:east:pool-a".into(),
                            model: "primary/alpha-fast".into(),
                            ..Default::default()
                        },
                        tokens: Some(TokenUsage {
                            input_uncached: Some(600),
                            cache_read: Some(400),
                            output_visible: Some(200),
                            output_thought: Some(50),
                            ..Default::default()
                        }),
                        outcome: CallOutcome {
                            http_attempts: 10,
                            completed_turns: 10,
                            errors_429: 0,
                            requests_429_tracked: 10,
                            latency_ms: Some(250),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                    UsageEvent {
                        event_id: format!("transcript:{c_max}:ag2:beta"),
                        ts_ms: c_max,
                        provenance: ObservationProvenance {
                            source_kind: SourceKind::HarnessTranscript,
                            source_id: "claude".into(),
                            precedence: SourceKind::HarnessTranscript.default_precedence(),
                            agent_id: "agent-2".into(),
                            ..Default::default()
                        },
                        target: ModelTargetRef {
                            provider: "primary".into(),
                            endpoint: "primary:west".into(),
                            bucket_key: "primary:west:pool-b".into(),
                            model: "primary/beta-deep".into(),
                            ..Default::default()
                        },
                        tokens: Some(TokenUsage {
                            input_uncached: Some(1_500),
                            cache_read: Some(500),
                            output_visible: Some(400),
                            output_thought: Some(100),
                            ..Default::default()
                        }),
                        outcome: CallOutcome {
                            http_attempts: 20,
                            completed_turns: 20,
                            requests_429_tracked: 20,
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                    // Uncovered `live` row with empty bucket_key resolved via ModelMetaLookup::bucket_for: MUST be retained (+3 reqs)!
                    UsageEvent {
                        event_id: "live:uncovered_mid:ag4".into(),
                        ts_ms: c_mid,
                        provenance: ObservationProvenance {
                            source_kind: SourceKind::LiveTurn,
                            source_id: "live".into(),
                            precedence: SourceKind::LiveTurn.default_precedence(),
                            agent_id: "agent-4".into(),
                            ..Default::default()
                        },
                        target: ModelTargetRef {
                            provider: "primary".into(),
                            endpoint: "primary:east".into(),
                            bucket_key: String::new(),
                            model: "primary/alpha-fast".into(),
                            ..Default::default()
                        },
                        tokens: Some(TokenUsage {
                            input_uncached: Some(300),
                            output_visible: Some(30),
                            ..Default::default()
                        }),
                        outcome: CallOutcome {
                            http_attempts: 3,
                            completed_turns: 3,
                            requests_429_tracked: 3,
                            latency_ms: Some(180),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                    // Newer `live` tail: MUST be counted (+5 reqs).
                    UsageEvent {
                        event_id: "live:tail:ag1".into(),
                        ts_ms: live_tail_ts,
                        provenance: ObservationProvenance {
                            source_kind: SourceKind::LiveTurn,
                            source_id: "live".into(),
                            precedence: SourceKind::LiveTurn.default_precedence(),
                            agent_id: "agent-1".into(),
                            ..Default::default()
                        },
                        target: ModelTargetRef {
                            provider: "primary".into(),
                            endpoint: "primary:east".into(),
                            bucket_key: "primary:east:pool-a".into(),
                            model: "primary/alpha-fast".into(),
                            ..Default::default()
                        },
                        tokens: Some(TokenUsage {
                            input_uncached: Some(400),
                            cache_read: Some(100),
                            output_visible: Some(80),
                            output_thought: Some(20),
                            ..Default::default()
                        }),
                        outcome: CallOutcome {
                            http_attempts: 5,
                            completed_turns: 5,
                            requests_429_tracked: 5,
                            latency_ms: Some(150),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                    // Older backfill: MUST be counted (+7 reqs in 24h).
                    UsageEvent {
                        event_id: "backfill:old:ag3".into(),
                        ts_ms: old_backfill_ts,
                        provenance: ObservationProvenance {
                            source_kind: SourceKind::LegacyBackfill,
                            source_id: "backfill".into(),
                            precedence: SourceKind::LegacyBackfill.default_precedence(),
                            agent_id: "agent-3".into(),
                            ..Default::default()
                        },
                        target: ModelTargetRef {
                            provider: "primary".into(),
                            endpoint: "primary:east".into(),
                            bucket_key: "primary:east:pool-a".into(),
                            model: "primary/alpha-fast".into(),
                            ..Default::default()
                        },
                        tokens: Some(TokenUsage {
                            input_uncached: Some(700),
                            output_visible: Some(70),
                            ..Default::default()
                        }),
                        outcome: CallOutcome {
                            http_attempts: 7,
                            completed_turns: 7,
                            requests_429_tracked: 7,
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                ],
            )
            .unwrap();
        },
        with_tape_plugin,
    )
    .await;

    // 1. Default 24h: 30 (collector_1m) + 3 (uncovered mid live) + 5 (newer live tail) + 7 (older backfill) = 45 reqs (NOT 55!).
    //    Latencies from superseded overlap (250ms), uncovered mid (180ms), and live tail (150ms) are preserved!
    let r24 = u.req("GET", "/api/usage/series?window=24h", None, 200).await;
    assert_eq!(r24["usage_summary"]["requests"], 45);
    assert_eq!(r24["usage_summary"]["tokens_in"], 4_500);
    assert_eq!(r24["usage_summary"]["latency_p50_ms"], 180);
    assert_eq!(r24["usage_summary"]["latency_p95_ms"], 250);
    assert_eq!(r24["usage_summary"]["latency_p99_ms"], 250);
    assert_eq!(r24["usage_summary"]["per_endpoint"]["primary:east"]["requests"], 25);
    assert_eq!(r24["usage_summary"]["per_slot"]["slot-fast"]["requests"], 25);
    assert!(r24["usage_summary"]["per_slot"]["slot-fast"]["latency_p99_ms"].as_u64().is_some());
    assert_eq!(r24["usage_summary"]["per_slot"]["slot-deep"]["requests"], 20);
    assert_eq!(r24["usage_summary"]["by_token_type"]["uncached_input"], 3_500);
    assert_eq!(r24["usage_summary"]["by_token_type"]["cached_input"], 1_000);

    // 2. `/api/usage/series` alias + all 6 `group_by` dimensions.
    for (gb, expected_keys) in [
        ("model", vec!["primary/beta-deep", "primary/alpha-fast"]),
        ("agent", vec!["agent-2", "agent-1", "agent-3", "agent-4"]),
        ("bucket", vec!["primary:west:pool-b", "primary:east:pool-a"]),
        ("slot", vec!["slot-deep", "slot-fast"]),
        ("endpoint", vec!["primary:west", "primary:east"]),
        ("token_type", vec!["uncached_input", "cached_input", "output", "thought"]),
    ] {
        let path = format!("/api/usage/series?window=24h&group_by={gb}");
        let resp = u.req("GET", &path, None, 200).await;
        assert_eq!(resp["group_by"], gb);
        let keys: Vec<&str> = resp["grouped_series"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["key"].as_str())
            .collect();
        for ek in expected_keys {
            assert!(keys.contains(&ek), "group_by={gb} missing key '{ek}': {keys:?}");
        }
        if gb == "slot" || gb == "model" || gb == "bucket" || gb == "endpoint" || gb == "agent" {
            let pts_with_lat = resp["grouped_series"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|s| s["points"].as_array().into_iter().flatten())
                .filter(|pt| pt.get("latency_p95_ms").and_then(|v| v.as_u64()).is_some()
                    && pt.get("latency_p99_ms").and_then(|v| v.as_u64()).is_some())
                .count();
            assert!(pts_with_lat >= 1, "group_by={gb} should emit per-bucket latency_p95_ms & latency_p99_ms");
        }
        if gb == "token_type" {
            for s in resp["grouped_series"].as_array().unwrap() {
                let k = s["key"].as_str().unwrap();
                for pt in s["points"].as_array().unwrap() {
                    let cached = pt["tokens_cached"].as_u64().unwrap_or(0);
                    let tin = pt["tokens_in"].as_u64().unwrap_or(0);
                    assert!(cached <= tin, "token_type={k} cached={cached} > tokens_in={tin}");
                }
            }
        }
    }

    // 3. Single bare `?bucket=pool-a` matches both `primary:east:pool-a` AND empty `bucket_key` resolved via ModelMetaLookup!
    let r_bare_bucket = u
        .req("GET", "/api/usage/series?window=24h&bucket=pool-a", None, 200)
        .await;
    assert_eq!(r_bare_bucket["usage_summary"]["requests"], 25);

    // Case-insensitive single `?agent=AGENT-1` and `?endpoint=PRIMARY:EAST`.
    let r_ci_agent = u
        .req("GET", "/api/usage/series?window=24h&agent=AGENT-1", None, 200)
        .await;
    assert_eq!(r_ci_agent["usage_summary"]["requests"], 15);
    let r_ci_ep = u
        .req("GET", "/api/usage/series?window=24h&endpoint=PRIMARY:EAST", None, 200)
        .await;
    assert_eq!(r_ci_ep["usage_summary"]["requests"], 25);

    // 4. Multi-entity `q` filter, boolean AST (`OR`, `NOT`, `-term`), `!=`, `=~`, `!~`, and `*` wildcards.
    let rq = u
        .req("GET", "/api/usage/series?window=24h&q=agent:agent-1,agent-3+slot:slot-fast", None, 200)
        .await;
    assert_eq!(rq["usage_summary"]["requests"], 22);

    let r_ast = u
        .req(
            "GET",
            "/api/usage/series?window=24h&q=(agent:agent-1+OR+model:*beta*)+AND+-slot:nonexistent+AND+agent!=agent-3+AND+model=~alpha",
            None,
            200,
        )
        .await;
    assert_eq!(r_ast["usage_summary"]["requests"], 15);

    let r_not_rx = u
        .req(
            "GET",
            "/api/usage/series?window=24h&q=agent:agent-*+AND+agent!~-3+AND+agent!~-4",
            None,
            200,
        )
        .await;
    assert_eq!(r_not_rx["usage_summary"]["requests"], 35);

    let r_csv = u
        .req("GET", "/api/usage/series?window=24h&agent=agent-1,agent-2&group_by=slot", None, 200)
        .await;
    assert_eq!(r_csv["usage_summary"]["requests"], 35);

    // 5. Deeply nested parens in `?q=` fail safely without stack overflow.
    let deep_q = format!("{}agent:agent-1{}", "(".repeat(64), ")".repeat(64));
    let r_deep = u
        .req("GET", &format!("/api/usage/series?window=24h&q={deep_q}"), None, 200)
        .await;
    assert_eq!(r_deep["usage_summary"]["requests"], 45);

    // 5b. `q=constraint:...` filters using ModelMetaLookup constraint kinds (all seeded models here are unmetered).
    let r_reg_inc = u
        .req("GET", "/api/usage/series?window=24h&q=constraint:unmetered", None, 200)
        .await;
    assert_eq!(r_reg_inc["usage_summary"]["requests"], 45);
    let r_reg_exc = u
        .req("GET", "/api/usage/series?window=24h&q=-constraint:unmetered", None, 200)
        .await;
    assert_eq!(r_reg_exc["usage_summary"]["requests"], 0);

    // 6. Invalid group_by -> 400.
    u.req("GET", "/api/usage/series?window=24h&group_by=invalid_dim", None, 400).await;

    u.end().await;
}

#[tokio::test]
async fn grouped_series_rank_by_focus_and_slot_regime_parity() {
    use impromptu_models::{ensure_model_tables, model_from_json, upsert_models_for_provider};
    use impromptu_store::Caller;
    use impromptu_telemetry::{
        ensure_usage_events_tables, ingest_usage, CallOutcome, ModelTargetRef,
        ObservationProvenance, SourceKind, TokenUsage, UsageEvent,
    };

    let now_ms = epoch_now_ms();
    let u = Ui::start_seeded(
        "grouped_rank_focus.db",
        |store, _| {
            let caller = Caller::new("test");
            ensure_model_tables(store).unwrap();
            ensure_usage_events_tables(store).unwrap();

            // Seed two models sharing `slot_family = "slot-shared"` where only one carries `guardrail_bounds`.
            let models = vec![
                model_from_json(&json!({
                    "id": "shared-a",
                    "provider": "primary",
                    "surface": "primary:east",
                    "slot_family": "slot-shared",
                    "no_limit": true,
                    "meta": {
                        "slot_family": "slot-shared",
                        "guardrail_bounds": { "slot_id": "slot-shared", "endpoint": "primary:east" }
                    }
                }))
                .unwrap(),
                model_from_json(&json!({
                    "id": "shared-b",
                    "provider": "primary",
                    "surface": "primary:east",
                    "slot_family": "slot-shared",
                    "no_limit": true,
                    "meta": { "slot_family": "slot-shared" }
                }))
                .unwrap(),
            ];
            upsert_models_for_provider(store, &caller, "primary", &models, now_ms).unwrap();

            // Seed 36 agents: `ag-01..ag-34` with descending tokens, `ag-req-king` with fewest tokens but highest requests,
            // and `ag-36` as rank #36 tail agent.
            let t0 = ((now_ms - 600_000) / 60_000) * 60_000;
            let mut recs = Vec::new();
            for i in 1..=34i64 {
                recs.push(UsageEvent {
                    event_id: format!("r:ag:{i}"),
                    ts_ms: t0,
                    provenance: ObservationProvenance {
                        source_kind: SourceKind::LiveTurn,
                        source_id: "live".into(),
                        precedence: SourceKind::LiveTurn.default_precedence(),
                        agent_id: format!("ag-{i:02}"),
                        ..Default::default()
                    },
                    target: ModelTargetRef {
                        provider: "primary".into(),
                        endpoint: "primary:east".into(),
                        model: "shared-b".into(),
                        ..Default::default()
                    },
                    tokens: Some(TokenUsage {
                        input_uncached: Some(((40 - i) * 1000) as u64),
                        output_visible: Some(100),
                        ..Default::default()
                    }),
                    outcome: CallOutcome {
                        http_attempts: 2,
                        completed_turns: 2,
                        requests_429_tracked: 2,
                        latency_ms: Some(50),
                        ..Default::default()
                    },
                    ..Default::default()
                });
            }
            recs.push(UsageEvent {
                event_id: "r:ag:req-king".into(),
                ts_ms: t0,
                provenance: ObservationProvenance {
                    source_kind: SourceKind::LiveTurn,
                    source_id: "live".into(),
                    precedence: SourceKind::LiveTurn.default_precedence(),
                    agent_id: "ag-req-king".into(),
                    ..Default::default()
                },
                target: ModelTargetRef {
                    provider: "primary".into(),
                    endpoint: "primary:east".into(),
                    model: "shared-b".into(),
                    ..Default::default()
                },
                tokens: Some(TokenUsage {
                    input_uncached: Some(500),
                    output_visible: Some(50),
                    ..Default::default()
                }),
                outcome: CallOutcome {
                    http_attempts: 500,
                    completed_turns: 500,
                    requests_429_tracked: 500,
                    latency_ms: Some(15),
                    ..Default::default()
                },
                ..Default::default()
            });
            recs.push(UsageEvent {
                event_id: "r:ag:36".into(),
                ts_ms: t0,
                provenance: ObservationProvenance {
                    source_kind: SourceKind::LiveTurn,
                    source_id: "live".into(),
                    precedence: SourceKind::LiveTurn.default_precedence(),
                    agent_id: "ag-36".into(),
                    ..Default::default()
                },
                target: ModelTargetRef {
                    provider: "primary".into(),
                    endpoint: "primary:east".into(),
                    model: "shared-a".into(),
                    ..Default::default()
                },
                tokens: Some(TokenUsage {
                    input_uncached: Some(100),
                    output_visible: Some(10),
                    ..Default::default()
                }),
                outcome: CallOutcome {
                    http_attempts: 1,
                    completed_turns: 1,
                    requests_429_tracked: 1,
                    latency_ms: Some(90),
                    ..Default::default()
                },
                ..Default::default()
            });
            ingest_usage(store, &caller, &recs).unwrap();
        },
        |c| c,
    )
    .await;

    // 1. Slot-level constraint propagation: `shared-b` inherits `shared_pool_guardrail` from `slot-shared`.
    let r_sg = u
        .req("GET", "/api/usage/series?window=24h&q=constraint:shared_pool_guardrail", None, 200)
        .await;
    assert_eq!(r_sg["usage_summary"]["requests"], 34 * 2 + 500 + 1);

    // 2. `rank_by=requests` puts `ag-req-king` at rank #0 even though its total_tokens=550 < ag-01..ag-34.
    let r_rank = u
        .req("GET", "/api/usage/series?window=24h&group_by=agent&rank_by=requests&focus=ag-36", None, 200)
        .await;
    let gs = r_rank["grouped_series"].as_array().unwrap();
    assert_eq!(gs[0]["key"], "ag-req-king");
    assert!(gs.iter().any(|s| s["key"] == "ag-36" && s["is_others"] == false), "focus=ag-36 must be promoted");
    let others = gs.iter().find(|s| s["is_others"] == true).expect("Others expected for 36 agents");
    let sum_selected: u64 = gs.iter().filter(|s| s["is_others"] == false).map(|s| s["total_tokens"].as_u64().unwrap()).sum();
    let total_all = r_rank["usage_summary"]["total_tokens"].as_u64().unwrap();
    assert_eq!(sum_selected + others["total_tokens"].as_u64().unwrap(), total_all);

    u.end().await;
}

#[tokio::test]
async fn per_store_agent_excludes_external_collector_and_tracks_recent_window() {
    use impromptu_models::{ensure_model_tables, model_from_json, upsert_models_for_provider};
    use impromptu_store::Caller;
    use impromptu_telemetry::{
        ensure_usage_events_tables, ingest_usage, CallOutcome, ModelTargetRef,
        ObservationProvenance, SourceKind, TokenUsage, UsageEvent,
    };

    let now_ms = epoch_now_ms();
    let min_recent = ((now_ms - 5 * 60_000) / 60_000) * 60_000;
    let min_stale = ((now_ms - 2 * 60 * 60_000) / 60_000) * 60_000;

    let u = Ui::start_seeded(
        "per_store_agent_scope.db",
        |store, _| {
            let caller = Caller::new("test");
            ensure_model_tables(store).unwrap();
            ensure_usage_events_tables(store).unwrap();
            let models = vec![model_from_json(&json!({
                "id": "alpha-fast",
                "provider": "primary",
                "surface": "primary:east",
                "no_limit": true,
            }))
            .unwrap()];
            upsert_models_for_provider(store, &caller, "primary", &models, now_ms).unwrap();

            let recs = vec![
                // Store-native live usage for `worker1` 2h ago (shares dedup_key with transcript; LiveTurn wins).
                UsageEvent {
                    event_id: "live:w1:1".into(),
                    dedup_key: Some("dk:w1:stale".into()),
                    ts_ms: min_stale + 10_000,
                    provenance: ObservationProvenance {
                        source_kind: SourceKind::LiveTurn,
                        source_id: "impromptu".into(),
                        precedence: SourceKind::LiveTurn.default_precedence(),
                        agent_id: "worker1".into(),
                        ..Default::default()
                    },
                    target: ModelTargetRef {
                        provider: "primary".into(),
                        endpoint: "primary:east".into(),
                        model: "alpha-fast".into(),
                        ..Default::default()
                    },
                    tokens: Some(TokenUsage {
                        input_uncached: Some(80_000),
                        output_visible: Some(9_142),
                        ..Default::default()
                    }),
                    outcome: CallOutcome {
                        http_attempts: 7,
                        completed_turns: 7,
                        requests_429_tracked: 7,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                UsageEvent {
                    event_id: format!("transcript:{min_stale}:worker1:deadbeef"),
                    dedup_key: Some("dk:w1:stale".into()),
                    ts_ms: min_stale,
                    provenance: ObservationProvenance {
                        source_kind: SourceKind::HarnessTranscript,
                        source_id: "claude".into(),
                        precedence: SourceKind::HarnessTranscript.default_precedence(),
                        agent_id: "worker1".into(),
                        ..Default::default()
                    },
                    target: ModelTargetRef {
                        provider: "primary".into(),
                        endpoint: "primary:east".into(),
                        model: "alpha-fast".into(),
                        ..Default::default()
                    },
                    tokens: Some(TokenUsage {
                        input_uncached: Some(80_000),
                        output_visible: Some(9_142),
                        ..Default::default()
                    }),
                    outcome: CallOutcome {
                        http_attempts: 7,
                        completed_turns: 7,
                        requests_429_tracked: 7,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                // Recent (5m ago) store-native live usage for `worker3`.
                UsageEvent {
                    event_id: "live:w3:1".into(),
                    ts_ms: min_recent + 5_000,
                    provenance: ObservationProvenance {
                        source_kind: SourceKind::LiveTurn,
                        source_id: "impromptu".into(),
                        precedence: SourceKind::LiveTurn.default_precedence(),
                        agent_id: "worker3".into(),
                        ..Default::default()
                    },
                    target: ModelTargetRef {
                        provider: "primary".into(),
                        endpoint: "primary:east".into(),
                        model: "alpha-fast".into(),
                        ..Default::default()
                    },
                    tokens: Some(TokenUsage {
                        input_uncached: Some(3_000),
                        output_visible: Some(1_500),
                        ..Default::default()
                    }),
                    outcome: CallOutcome {
                        http_attempts: 3,
                        completed_turns: 3,
                        requests_429_tracked: 3,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                // External harness transcript ingested via `HarnessTranscript` colliding on `worker2` (never ran in this store)
                // and adding extra requests to `worker1`.
                UsageEvent {
                    event_id: format!("transcript:{min_recent}:worker2:cafebabe"),
                    ts_ms: min_recent,
                    provenance: ObservationProvenance {
                        source_kind: SourceKind::HarnessTranscript,
                        source_id: "claude".into(),
                        precedence: SourceKind::HarnessTranscript.default_precedence(),
                        agent_id: "worker2".into(),
                        ..Default::default()
                    },
                    target: ModelTargetRef {
                        provider: "primary".into(),
                        endpoint: "primary:east".into(),
                        model: "alpha-fast".into(),
                        ..Default::default()
                    },
                    tokens: Some(TokenUsage {
                        input_uncached: Some(66_000_000),
                        output_visible: Some(1_260_000),
                        ..Default::default()
                    }),
                    outcome: CallOutcome {
                        http_attempts: 179,
                        completed_turns: 179,
                        requests_429_tracked: 179,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                UsageEvent {
                    event_id: format!("transcript:{min_recent}:worker1:feedface"),
                    ts_ms: min_recent,
                    provenance: ObservationProvenance {
                        source_kind: SourceKind::HarnessTranscript,
                        source_id: "claude".into(),
                        precedence: SourceKind::HarnessTranscript.default_precedence(),
                        agent_id: "worker1".into(),
                        ..Default::default()
                    },
                    target: ModelTargetRef {
                        provider: "primary".into(),
                        endpoint: "primary:east".into(),
                        model: "alpha-fast".into(),
                        ..Default::default()
                    },
                    tokens: Some(TokenUsage {
                        input_uncached: Some(1_000_000),
                        output_visible: Some(50_000),
                        ..Default::default()
                    }),
                    outcome: CallOutcome {
                        http_attempts: 50,
                        completed_turns: 50,
                        requests_429_tracked: 50,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ];
            ingest_usage(store, &caller, &recs).unwrap();
        },
        |c| c,
    )
    .await;

    let state = u.req("GET", "/api/state", None, 200).await;
    let us = &state["usage_summary"];

    // Account-wide `per_agent` still preserves `collector_1m` Mine totals for Usage & Quota reconciliation.
    assert_eq!(us["per_agent"]["worker2"]["requests"], 179);

    // Store-scoped `per_store_agent` strictly excludes external `collector_1m` collisions (`worker2` absent,
    // `worker1` reflects only its 7 store-native requests from 2h ago with 0 recent 15m activity).
    let psa = us["per_store_agent"]
        .as_object()
        .expect("usage_summary.per_store_agent must be present");
    assert!(
        !psa.contains_key("worker2"),
        "external collector_1m worker2 must not bleed into per_store_agent: {psa:?}"
    );
    let w1 = &psa["worker1"];
    assert_eq!(w1["requests"], 7);
    assert_eq!(w1["total_tokens"], 89_142);
    assert_eq!(w1["requests_15m"], 0);
    assert_eq!(w1["tokens_15m"], 0);
    assert_eq!(w1["tokens_per_min_15m"], 0.0);
    assert_eq!(w1["requests_1h"], 0);
    assert_eq!(w1["last_ts_ms"], min_stale + 10_000);

    let w3 = &psa["worker3"];
    assert_eq!(w3["requests"], 3);
    assert_eq!(w3["requests_15m"], 3);
    assert_eq!(w3["tokens_15m"], 4_500);
    assert_eq!(w3["tokens_per_min_15m"], 300.0);
    assert_eq!(w3["requests_1h"], 3);
    assert_eq!(w3["last_ts_ms"], min_recent + 5_000);

    u.end().await;
}

#[tokio::test]
async fn switch_plan_prefers_exact_model_id_over_display_name_and_recovers_expired_429() {
    use impromptu_models::Model;
    use impromptu_store::Caller;
    use impromptu_swarm::ActorUpsertReq;

    let u = Ui::start_cfg("switch_plan_exact_id_and_expired_429.db", |c| c).await;
    ensure_model_tables(&u.store).unwrap();
    ensure_usage_events_tables(&u.store).unwrap();
    let caller = Caller::new("test");
    let now_ms = u.store.now_ms();

    put_profile(
        &u.store,
        &caller,
        TestRollingProfile {
            bucket_key: "primary:prod:flash-pool".into(),
            provider: "primary".into(),
            surface: "primary:prod".into(),
            bucket_id: "flash-pool".into(),
            display_name: "Flash Pool".into(),
            sharing_scope: SharingScope::SharedPool,
            window_ms: 72_000_000,
            unit: "req".into(),
            limit_units: Some(20_000.0),
            remaining_units: Some(10_400.0),
            remaining_fraction: Some(0.52),
            reset_at_ms: Some(now_ms + 3_600_000),
            burn_pct_per_hr: Some(1.0),
            updated_ms: now_ms,
            ..Default::default()
        },
    );

    // `canary/primary-high` sorts alphabetically BEFORE canonical `primary-high` and shares
    // `display_name = "primary-high"` with an ACTIVE 429 cooldown. Canonical `primary-high`
    // is live with 52% headroom. Exact id lookup must match `primary-high`, not `canary/primary-high`.
    // Meanwhile `canary/expired-high` has an EXPIRED 429 cooldown and must auto-recover to `live`.
    upsert_models_for_provider(
        &u.store,
        &caller,
        "primary",
        &[
            Model {
                id: "canary/primary-high".into(),
                provider: "primary".into(),
                display_name: "primary-high".into(),
                status: "429_exhausted".into(),
                available: false,
                cooldown_until: Some(now_ms + 300_000),
                last_error: Some("HTTP 429: active canary cooldown".into()),
                bucket_id: Some("primary-high".into()),
                surface: Some("primary".into()),
                meta: json!({
                    "bucket_key": "primary:primary:primary-high",
                    "aliases": ["primary:primary-high"]
                }),
                ttl_ms: Some(86_400_000),
                ..Default::default()
            },
            Model {
                id: "primary-high".into(),
                provider: "primary".into(),
                display_name: "Primary High".into(),
                status: "live".into(),
                available: true,
                quota_pct: Some(52.0),
                bucket_id: Some("flash-pool".into()),
                surface: Some("primary:prod".into()),
                meta: json!({
                    "bucket_key": "primary:prod:flash-pool",
                    "aliases": ["primary:primary-high"]
                }),
                ttl_ms: Some(86_400_000),
                ..Default::default()
            },
            Model {
                id: "canary/expired-high".into(),
                provider: "primary".into(),
                display_name: "Expired High".into(),
                status: "429_exhausted".into(),
                available: false,
                cooldown_until: Some(now_ms - 60_000),
                last_error: Some("HTTP 429: expired hours ago".into()),
                bucket_id: Some("flash-pool".into()),
                surface: Some("primary:prod".into()),
                meta: json!({"bucket_key": "primary:prod:flash-pool"}),
                ttl_ms: Some(86_400_000),
                ..Default::default()
            },
        ],
        now_ms,
    )
    .unwrap();

    for (aid, model) in [("worker1", "primary-high"), ("worker2", "canary/expired-high")] {
        impromptu_swarm::actor_upsert_host_spawn(
            &u.store,
            &Caller::new(aid),
            ActorUpsertReq {
                id: Some(aid.into()),
                handles: vec![format!("agent:{aid}"), "role:worker".into()],
                spec: Some(json!({"model": model})),
                meta: Some(json!({"model": model})),
                ..Default::default()
            },
            &["role:worker".into()],
        )
        .unwrap();
    }

    let qsum_res = u.req("GET", "/api/quota/summary", None, 200).await;
    let plan = qsum_res["switch_plan"].as_array().unwrap();
    assert!(
        plan.is_empty(),
        "canonical live primary-high and expired-429 canary/expired-high must not trigger P0 switch_plan: {plan:?}"
    );

    let models_res = u.req("GET", "/api/models/catalog?include_unavailable=1", None, 200).await;
    let models = models_res["models"].as_array().unwrap();
    let expired_row = models.iter().find(|m| m["id"] == "canary/expired-high").unwrap();
    assert_eq!(expired_row["status"], "live");
    assert_eq!(expired_row["available"], true);
    assert!(expired_row.get("cooldown_until").is_none());

    let active_row = models.iter().find(|m| m["id"] == "canary/primary-high").unwrap();
    assert_eq!(active_row["status"], "429_exhausted");
    assert_eq!(active_row["available"], false);

    u.end().await;
}

#[test]
fn readyz_and_models_swr_stay_fast_on_current_thread_runtime() {
    use impromptu_models::{upsert_models_for_provider, Model};
    use impromptu_store::Caller;
    use impromptu_telemetry::{
        ensure_usage_events_tables, ingest_usage, CallOutcome, ModelTargetRef,
        ObservationProvenance, SourceKind, TokenUsage, UsageEvent,
    };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let now_ms = epoch_now_ms();
        let u = Ui::start_seeded(
            "obs_swr_current_thread.db",
            |store, _| {
                ensure_model_tables(store).unwrap();
                ensure_usage_events_tables(store).unwrap();
                let caller = Caller::new("swr-test");
                upsert_models_for_provider(
                    store,
                    &caller,
                    "demo-provider",
                    &[Model {
                        id: "demo-model-pro".into(),
                        display_name: "Demo Pro".into(),
                        available: true,
                        status: "live".into(),
                        ..Default::default()
                    }],
                    now_ms,
                )
                .unwrap();
            },
            |cfg| cfg,
        )
        .await;

        let t_ready = std::time::Instant::now();
        let ready = u.req("GET", "/readyz", None, 200).await;
        assert_eq!(ready["ok"], true);
        assert!(t_ready.elapsed() < std::time::Duration::from_millis(1500));

        // Warm /api/usage/series populates cached JSON bytes and emits private, no-cache + weak ETag.
        let r_models = raw_http(u.addr, "GET", "/api/usage/series?window=24h", &[], None).await;
        assert_eq!(r_models.status, 200);
        let headers_low = r_models.headers.to_ascii_lowercase();
        assert!(
            headers_low.contains("cache-control: private, no-cache"),
            "missing Cache-Control: private, no-cache in headers:\n{}",
            r_models.headers
        );
        assert!(
            headers_low.contains("etag: w/\"quota:"),
            "missing canonical quota ETag in headers:\n{}",
            r_models.headers
        );
        assert!(
            headers_low.contains("content-type: application/json; charset=utf-8"),
            "missing Content-Type in headers:\n{}",
            r_models.headers
        );
        let m1: Value = serde_json::from_slice(&r_models.bytes).unwrap();
        assert!(m1["usage_summary"].is_object());
        let cat1 = u.req("GET", "/api/models/catalog", None, 200).await;
        assert_eq!(cat1["models"][0]["id"], "demo-model-pro");

        // Soft usage mutation triggers SWR background refresh without blocking GET /api/state or /api/usage/summary.
        ingest_usage(
            &u.store,
            &Caller::new("swr-test"),
            &[UsageEvent {
                event_id: format!("swr-u:{now_ms}"),
                ts_ms: now_ms,
                provenance: ObservationProvenance {
                    source_kind: SourceKind::LiveTurn,
                    source_id: "impromptu".into(),
                    precedence: SourceKind::LiveTurn.default_precedence(),
                    agent_id: "b1".into(),
                    ..Default::default()
                },
                target: ModelTargetRef {
                    provider: "demo-provider".into(),
                    endpoint: "demo-provider:prod".into(),
                    model: "demo-model-pro".into(),
                    ..Default::default()
                },
                tokens: Some(TokenUsage {
                    input_uncached: Some(500),
                    output_visible: Some(50),
                    ..Default::default()
                }),
                outcome: CallOutcome {
                    http_attempts: 5,
                    completed_turns: 5,
                    requests_429_tracked: 5,
                    ..Default::default()
                },
                ..Default::default()
            }],
        )
        .unwrap();

        let t_models = std::time::Instant::now();
        let m2 = u.req("GET", "/api/quota/summary", None, 200).await;
        assert!(m2["quota_profiles"].is_array());
        assert!(
            t_models.elapsed() < std::time::Duration::from_millis(1000),
            "warm/SWR /api/quota/summary took {:?}",
            t_models.elapsed()
        );

        u.end().await;
    });
}

#[test]
fn api_state_and_models_strip_heavy_slot_telemetry_series_while_quota_history_keeps_them() {
    use impromptu_models::{ensure_model_tables, upsert_models_for_provider, Model};
    use impromptu_store::Caller;

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let now_ms = epoch_now_ms();
        let u = Ui::start_seeded(
            "obs_slim_telemetry.db",
            |store, _| {
                ensure_model_tables(store).unwrap();
                let caller = Caller::new("telemetry-slim-check");
                let series_24h: Vec<Value> = (0..24)
                    .map(|i| {
                        json!({
                            "ts_ms": now_ms - (23 - i) * 3_600_000,
                            "pool_requests": 100 + i,
                            "endpoint_qps": 1.5,
                            "endpoint_input_tps": 100.0,
                            "endpoint_output_tps": 20.0,
                            "endpoint_uncached_input_tps": 60.0,
                        })
                    })
                    .collect();
                let series_7d: Vec<Value> = (0..168)
                    .map(|i| json!({ "ts_ms": now_ms - (167 - i) * 3_600_000, "pool_requests": 100 + i }))
                    .collect();
                let meta = json!({
                    "slot_family": "slot-1",
                    "slot_label": "Slot 1",
                    "slot_tier": "ultra",
                    "serving_path": "primary:prod",
                    "guardrail_bounds": {
                        "status": "ok",
                        "updated_ms": now_ms,
                        "series_24h": series_24h,
                    },
                    "slot_telemetry": {
                        "slot_id": "slot-1",
                        "label": "Slot 1",
                        "status": "ok",
                        "updated_ms": now_ms,
                        "series_7d": series_7d,
                    },
                });
                upsert_models_for_provider(
                    store,
                    &caller,
                    "primary",
                    &[
                        Model {
                            id: "slot-1-high".into(),
                            display_name: "Slot 1 High".into(),
                            available: true,
                            status: "ok".into(),
                            meta: meta.clone(),
                            ..Default::default()
                        },
                        Model {
                            id: "slot-1-low".into(),
                            display_name: "Slot 1 Low".into(),
                            available: true,
                            status: "ok".into(),
                            meta,
                            ..Default::default()
                        },
                    ],
                    now_ms,
                )
                .unwrap();
            },
            |cfg| cfg,
        )
        .await;

        let st = u.req("GET", "/api/state", None, 200).await;
        for (ep, payload) in [("/api/state", &st)] {
            for m in payload["models"].as_array().unwrap() {
                if let Some(gb) = m.get("guardrail_bounds").and_then(Value::as_object) {
                    assert!(
                        !gb.contains_key("series_24h"),
                        "{ep} model must strip guardrail_bounds.series_24h: {m}"
                    );
                    if gb.get("endpoint_source").and_then(Value::as_str) != Some("unavailable") {
                        assert!(
                            gb["totals_24h"]["reqs_24h"].as_i64().unwrap_or(0) > 0,
                            "{ep} model must precompute guardrail_bounds.totals_24h before stripping series_24h: {m}"
                        );
                    }
                }
                let m_obj = m.as_object().unwrap();
                for stripped in ["slot_telemetry", "source_links", "aggregate_samples", "endpoints"] {
                    assert!(
                        !m_obj.contains_key(stripped),
                        "{ep} slim_models must omit {stripped}: {m}"
                    );
                }
            }
        }
        // /api/state serves slim_slot_rollups (stripping series_24h, series_7d, and
        // guardrail.series24h while preserving precomputed totals_24h);
        // /api/quota/detail and /api/usage/series retain the full series on demand.
        for (ep, payload) in [("/api/state", &st)] {
            for sr in payload["slot_rollups"].as_array().unwrap() {
                if let Some(gb) = sr.get("guardrail_bounds").and_then(Value::as_object) {
                    assert!(
                        !gb.contains_key("series_24h"),
                        "{ep} slot_rollup must strip guardrail_bounds.series_24h: {sr}"
                    );
                    if gb.get("endpoint_source").and_then(Value::as_str) != Some("unavailable") {
                        assert!(
                            gb["totals_24h"]["reqs_24h"].as_i64().unwrap_or(0) > 0,
                            "{ep} slot_rollup must preserve guardrail_bounds.totals_24h: {sr}"
                        );
                    }
                }
                if let Some(st_obj) = sr.get("slot_telemetry").and_then(Value::as_object) {
                    assert!(
                        !st_obj.contains_key("series_7d"),
                        "{ep} slot_rollup must strip slot_telemetry.series_7d: {sr}"
                    );
                }
                if let Some(g_obj) = sr.get("guardrail").and_then(Value::as_object) {
                    assert!(
                        !g_obj.contains_key("series24h"),
                        "{ep} slot_rollup must strip guardrail.series24h: {sr}"
                    );
                }
            }
        }
        // Warm cache from /api/state must NOT strip series from /api/usage/series.
        let qh = u.req("GET", "/api/usage/series?window=24h", None, 200).await;
        let slot = qh["slot_rollups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["slot_id"] == "slot-1")
            .expect("slot-1 in /api/usage/series");
        assert_eq!(
            slot["guardrail_bounds"]["series_24h"].as_array().map(Vec::len),
            Some(24)
        );
        assert_eq!(
            slot["slot_telemetry"]["series_7d"].as_array().map(Vec::len),
            Some(168)
        );

        u.end().await;
    });
}

#[test]
fn usage_series_slots_only_returns_only_slot_history_and_skips_usage_scan() {
    use impromptu_models::Model;

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let now_ms = epoch_now_ms();
        let u = Ui::start_seeded(
            "obs_slots_only.db",
            |store, _| {
                ensure_model_tables(store).unwrap();
                let caller = Caller::new("slots-only-check");
                let series_24h: Vec<Value> = (0..12)
                    .map(|i| {
                        json!({
                            "ts_ms": now_ms - (11 - i) * 300_000,
                            "mine_qps": 0.2,
                            "endpoint_qps": 10.0,
                            "mine_input_tps": 1_000.0,
                            "endpoint_input_tps": 100_000.0,
                            "mine_uncached_input_tps": 200.0,
                            "endpoint_uncached_input_tps": 20_000.0,
                            "mine_output_tps": 50.0,
                            "endpoint_output_tps": 5_000.0,
                            "qps_share": 0.02,
                            "input_tps_share": 0.01,
                            "uncached_input_tps_share": 0.01,
                            "output_tps_share": 0.01,
                            "endpoint_overloaded": i == 1,
                            "volume_floor_met": false,
                            "would_trigger": false,
                            "overload_error_rate": null,
                        })
                    })
                    .collect();
                let series_7d: Vec<Value> = (0..24)
                    .map(|i| {
                        json!({
                            "ts_ms": now_ms - (23 - i) * 3_600_000,
                            "user_requests": 10 + i,
                            "pool_requests": 1_000 + i,
                            "user_tokens_cached": 300,
                            "user_tokens_uncached_in": if i == 1 { Value::Null } else { json!(100) },
                            "user_total_tokens": 500,
                            "pool_total_tokens": 50_000,
                            "pool_smeared_compute_units": 12.5,
                            "pool_admitted_compute_units": 10.0,
                            "pool_backend_generated_tokens": 900,
                            "pool_ttft_p50_ms": 120.0,
                            "pool_ttft_mean_ms": 150.0,
                        })
                    })
                    .collect();
                upsert_models_for_provider(
                    store,
                    &caller,
                    "primary",
                    &[Model {
                        id: "slot-1-high".into(),
                        display_name: "Slot 1 High".into(),
                        available: true,
                        status: "ok".into(),
                        meta: json!({
                            "slot_family": "slot-1",
                            "slot_label": "Slot 1",
                            "guardrail_bounds": {
                                "status": "ok",
                                "updated_ms": now_ms,
                                "series_24h": series_24h,
                            },
                            "slot_telemetry": {
                                "slot_id": "slot-1",
                                "label": "Slot 1",
                                "status": "ok",
                                "updated_ms": now_ms,
                                "series_7d": series_7d,
                            },
                        }),
                        ..Default::default()
                    }],
                    now_ms,
                )
                .unwrap();
                put_profile(
                    store,
                    &caller,
                    TestRollingProfile {
                        bucket_key: "slot:slot-1".into(),
                        provider: "primary".into(),
                        surface: "slot".into(),
                        bucket_id: "slot-1".into(),
                        display_name: "Slot 1".into(),
                        pool_kind: QuotaPoolKind::Slot,
                        sharing_scope: SharingScope::SharedPool,
                        extra_constraints: vec![QuotaConstraint::SharedPoolGuardrail {
                            id: "shared_guardrail".into(),
                            window_ms: 300_000,
                            sample_ts_ms: Some(now_ms),
                            require_overload: true,
                            endpoint_overloaded: Some(false),
                            overload_error_rate: None,
                            clamp_hours: Some(2.0),
                            upstream_lag_ms: None,
                            volume_floor_met: Some(false),
                            would_trigger: Some(false),
                            completeness: GuardrailCompleteness::Complete,
                            axes: vec![],
                        }],
                        updated_ms: now_ms,
                        meta: Some(json!({
                            "slot_id": "slot-1",
                            "series24h": [{
                                "tsMs": now_ms - 300_000,
                                "accountMineQps": 0.2,
                                "poolQps": 10.0,
                                "accountMineInTps": 1_000.0,
                                "poolInTps": 100_000.0,
                                "accountMineOutTps": 50.0,
                                "poolOutTps": 5_000.0,
                            }],
                        })),
                        ..Default::default()
                    },
                );
                put_profile(
                    store,
                    &caller,
                    TestRollingProfile {
                        bucket_key: "primary:prod:shared-model".into(),
                        provider: "primary".into(),
                        surface: "prod".into(),
                        bucket_id: "shared-model".into(),
                        display_name: "Shared Model Pool".into(),
                        pool_kind: QuotaPoolKind::Model,
                        sharing_scope: SharingScope::SharedPool,
                        updated_ms: now_ms,
                        ..Default::default()
                    },
                );
                put_profile(
                    store,
                    &caller,
                    TestRollingProfile {
                        bucket_key: "primary:prod:iso-model".into(),
                        provider: "primary".into(),
                        surface: "prod".into(),
                        bucket_id: "iso-model".into(),
                        display_name: "Isolated Model Pool".into(),
                        pool_kind: QuotaPoolKind::Model,
                        sharing_scope: SharingScope::Isolated,
                        updated_ms: now_ms,
                        ..Default::default()
                    },
                );
                put_snapshot(store, &caller, "slot:slot-1", now_ms - 600_000, Some(0.85), 0);
                put_snapshot(
                    store,
                    &caller,
                    "primary:prod:shared-model",
                    now_ms - 600_000,
                    Some(0.40),
                    0,
                );
                ingest_usage(
                    store,
                    &caller,
                    &[UsageEvent {
                        event_id: format!("slots-only-u:{now_ms}"),
                        ts_ms: now_ms - 60_000,
                        provenance: ObservationProvenance {
                            source_kind: SourceKind::LiveTurn,
                            source_id: "impromptu".into(),
                            precedence: SourceKind::LiveTurn.default_precedence(),
                            agent_id: "a1".into(),
                            ..Default::default()
                        },
                        target: ModelTargetRef {
                            provider: "primary".into(),
                            endpoint: "primary:prod".into(),
                            model: "slot-1-high".into(),
                            ..Default::default()
                        },
                        tokens: Some(TokenUsage {
                            input_uncached: Some(400),
                            output_visible: Some(40),
                            ..Default::default()
                        }),
                        outcome: CallOutcome {
                            http_attempts: 5,
                            completed_turns: 5,
                            requests_429_tracked: 5,
                            ..Default::default()
                        },
                        ..Default::default()
                    }],
                )
                .unwrap();
            },
            |cfg| cfg,
        )
        .await;

        let extract_etag = |headers: &str| -> String {
            headers
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim().eq_ignore_ascii_case("etag").then(|| v.trim().to_string())
                })
                .unwrap_or_else(|| panic!("missing ETag header in:\n{headers}"))
        };
        let raw =
            raw_http(u.addr, "GET", "/api/usage/series?window=24h&slots_only=1", &[], None).await;
        assert_eq!(raw.status, 200);
        assert!(
            raw.headers.to_ascii_lowercase().contains("cache-control: private, no-cache"),
            "expected private, no-cache, got:\n{}",
            raw.headers
        );
        let etag1 = extract_etag(&raw.headers);
        assert!(etag1.starts_with("W/\"quota:"), "unexpected ETag: {etag1}");
        let slim: Value = serde_json::from_slice(&raw.bytes).unwrap();
        assert_eq!(slim["ok"], true);
        assert_eq!(slim["slots_only"], true);
        assert!(slim.get("trace_buckets").is_none(), "slots_only must skip trace_buckets");
        assert!(slim.get("usage_summary").is_none(), "slots_only must skip usage_summary");
        assert!(slim.get("by_agent_series").is_none(), "slots_only must skip by_agent_series");
        let slim_keys: Vec<&str> = slim["quota_profiles"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["bucket_key"].as_str())
            .collect();
        assert_eq!(slim_keys, vec!["slot:slot-1"]);
        assert_eq!(
            slim["quota_profiles"][0]["meta"]["series24h"].as_array().map(Vec::len),
            Some(1)
        );
        let slim_snaps: Vec<&str> = slim["quota_snapshots"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["bucket_key"].as_str())
            .collect();
        assert_eq!(slim_snaps, vec!["slot:slot-1"]);
        let sr = slim["slot_rollups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["slot_id"] == "slot-1")
            .expect("slot-1 rollup");
        for k in sr.as_object().unwrap().keys() {
            assert!(
                matches!(k.as_str(), "slot_id" | "guardrail_bounds" | "slot_telemetry" | "source_links"),
                "unexpected redundant slots_only slot_rollup key: {k}"
            );
        }
        let s24 = sr["guardrail_bounds"]["series_24h"].as_array().unwrap();
        assert_eq!(s24.len(), 12);
        for dropped in [
            "qps_share", "input_tps_share", "uncached_input_tps_share", "output_tps_share",
            "endpoint_overloaded", "volume_floor_met", "would_trigger", "overload_error_rate",
        ] {
            assert!(s24[0].get(dropped).is_none(), "series_24h[0] must omit {dropped}");
        }
        assert_eq!(s24[0]["mine_qps"], 0.2);
        assert_eq!(s24[1]["endpoint_overloaded"], true, "true boolean flags must be preserved");
        let s7 = sr["slot_telemetry"]["series_7d"].as_array().unwrap();
        assert_eq!(s7.len(), 24);
        for dropped in [
            "user_total_tokens", "pool_total_tokens", "pool_smeared_compute_units",
            "pool_admitted_compute_units", "pool_backend_generated_tokens", "pool_ttft_mean_ms",
            "user_tokens_cached",
        ] {
            assert!(s7[0].get(dropped).is_none(), "series_7d[0] must omit {dropped}");
        }
        assert_eq!(s7[0]["user_tokens_uncached_in"], 100);
        assert_eq!(s7[0]["pool_ttft_p50_ms"], 120.0);
        assert!(s7[1].get("user_tokens_uncached_in").is_none());
        assert_eq!(s7[1]["user_tokens_cached"], 300, "keep cached tokens when uncached is absent");

        // Unchanged If-None-Match returns 304 with 0 body bytes; bucket query gets a distinct ETag.
        let t_304 = std::time::Instant::now();
        let r_304 = raw_http(
            u.addr,
            "GET",
            "/api/usage/series?window=24h&slots_only=1",
            &[("If-None-Match", &etag1)],
            None,
        )
        .await;
        let dt_304 = t_304.elapsed();
        assert_eq!(r_304.status, 304);
        assert!(r_304.bytes.is_empty(), "304 must return 0 body bytes");
        assert_eq!(extract_etag(&r_304.headers), etag1);
        let ceiling_ms = if cfg!(debug_assertions) { 50.0 } else { 5.0 };
        assert!(
            dt_304.as_secs_f64() * 1000.0 < ceiling_ms,
            "/api/usage/series 304 took {:.2}ms (ceiling {ceiling_ms}ms)",
            dt_304.as_secs_f64() * 1000.0
        );
        let r_bucket = raw_http(
            u.addr,
            "GET",
            "/api/usage/series?window=24h&slots_only=1&bucket=slot:slot-1",
            &[("If-None-Match", &etag1)],
            None,
        )
        .await;
        assert_eq!(r_bucket.status, 200);
        assert_ne!(extract_etag(&r_bucket.headers), etag1, "bucket param must scope ETag");

        // Full /api/usage/series uses a distinct SWR cache key and retains usage + all profiles.
        let full_raw = raw_http(u.addr, "GET", "/api/usage/series?window=24h", &[], None).await;
        assert_eq!(full_raw.status, 200);
        let full_etag1 = extract_etag(&full_raw.headers);
        let full: Value = serde_json::from_slice(&full_raw.bytes).unwrap();
        assert!(full.get("slots_only").is_none());
        assert_eq!(full["quota_profiles"].as_array().map(Vec::len), Some(3));
        assert_eq!(full["quota_snapshots"].as_array().map(Vec::len), Some(2));
        assert!(full["usage_summary"]["requests"].as_u64().unwrap_or(0) >= 5);
        let full_sr = full["slot_rollups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["slot_id"] == "slot-1")
            .expect("slot-1 in full /api/usage/series");
        assert!(full_sr.get("mine_24h").is_some(), "full route must keep mine_24h");
        assert!(
            full_sr.get("guardrail").and_then(|g| g.get("series24h")).is_none(),
            "full route must drop duplicate guardrail.series24h when guardrail_bounds.series_24h exists"
        );

        // Re-requesting slots_only=1 stays isolated from the warmed full entry.
        let slim2 = u.req("GET", "/api/usage/series?window=24h&slots_only=1", None, 200).await;
        assert_eq!(slim2["slots_only"], true);
        assert_eq!(slim2["quota_profiles"].as_array().map(Vec::len), Some(1));

        // New quota snapshot rotates ETag -> 200, then subsequent INM -> 304 (0 bytes).
        let caller = Caller::new("slots-only-check");
        put_snapshot(&u.store, &caller, "slot:slot-1", now_ms - 10_000, Some(0.55), 0);
        let r_after_snap = raw_http(
            u.addr,
            "GET",
            "/api/usage/series?window=24h&slots_only=1",
            &[("If-None-Match", &etag1)],
            None,
        )
        .await;
        assert_eq!(r_after_snap.status, 200, "new quota snapshot must bust /api/usage/series 304");
        let etag2 = extract_etag(&r_after_snap.headers);
        assert_ne!(etag2, etag1);
        let r_snap_304 = raw_http(
            u.addr,
            "GET",
            "/api/usage/series?window=24h&slots_only=1",
            &[("If-None-Match", &etag2)],
            None,
        )
        .await;
        assert_eq!(r_snap_304.status, 304);
        assert!(r_snap_304.bytes.is_empty());

        // New usage event/rollup rotates ETag on full /api/usage/series -> 200 with updated count.
        ingest_usage(
            &u.store,
            &caller,
            &[UsageEvent {
                event_id: format!("slots-only-u2:{now_ms}"),
                ts_ms: now_ms - 5_000,
                provenance: ObservationProvenance {
                    source_kind: SourceKind::LiveTurn,
                    source_id: "impromptu".into(),
                    precedence: SourceKind::LiveTurn.default_precedence(),
                    agent_id: "a1".into(),
                    ..Default::default()
                },
                target: ModelTargetRef {
                    provider: "primary".into(),
                    endpoint: "primary:prod".into(),
                    model: "slot-1-high".into(),
                    ..Default::default()
                },
                tokens: Some(TokenUsage {
                    input_uncached: Some(100),
                    output_visible: Some(10),
                    ..Default::default()
                }),
                outcome: CallOutcome {
                    http_attempts: 3,
                    completed_turns: 3,
                    requests_429_tracked: 3,
                    ..Default::default()
                },
                ..Default::default()
            }],
        )
        .unwrap();
        let r_after_usage = raw_http(
            u.addr,
            "GET",
            "/api/usage/series?window=24h",
            &[("If-None-Match", &full_etag1)],
            None,
        )
        .await;
        assert_eq!(r_after_usage.status, 200, "new usage rollup must bust /api/usage/series 304");
        let full_etag2 = extract_etag(&r_after_usage.headers);
        assert_ne!(full_etag2, full_etag1);
        let full2: Value = serde_json::from_slice(&r_after_usage.bytes).unwrap();
        assert!(
            full2["usage_summary"]["requests"].as_u64().unwrap_or(0) >= 8,
            "expected >= 8 requests after ingest_usage, got {:?}",
            full2["usage_summary"]
        );
        let r_after_usage_slim = raw_http(
            u.addr,
            "GET",
            "/api/usage/series?window=24h&slots_only=1",
            &[("If-None-Match", &etag2)],
            None,
        )
        .await;
        assert_eq!(r_after_usage_slim.status, 200);
        assert_ne!(extract_etag(&r_after_usage_slim.headers), etag2);

        u.end().await;
    });
}

#[tokio::test] // allow_core_test
async fn startup_readyz_and_state_payload_stay_fast_with_large_event_log_and_slot_series() {
    use impromptu_models::{ensure_model_tables, model_from_json, upsert_models_for_provider};
    use impromptu_store::{Caller, CommitOp};
    use impromptu_ui::{start_server, ServerConfig};

    let (_dir, db, store) = crate::common::open_store("startup_perf_gate.db");
    let now_ms = epoch_now_ms();
    let caller = Caller::new("perf-seed");
    ensure_model_tables(&store).unwrap();

    // Seed 5,500 unrelated events so startup / catalog snapshot must stay O(1) without scanning all events.
    let mut ops = Vec::with_capacity(5500);
    for i in 0..5500 {
        ops.push(CommitOp::EmitEvent {
            kind: "node.put".into(),
            actor: "perf-seed".into(),
            target: "agent:perf".into(),
            payload: json!({ "i": i }),
        });
    }
    store.commit(&[], &ops).unwrap();

    // Seed 16 slot-backed models each carrying heavy 288-point series_24h + 168-point series_7d.
    let series_24h: Vec<Value> = (0..288)
        .map(|i| json!({ "ts_ms": now_ms - (288 - i) * 300_000, "endpoint_qps": 1.25 }))
        .collect();
    let series_7d: Vec<Value> = (0..168)
        .map(|i| json!({ "ts_ms": now_ms - (168 - i) * 3_600_000, "req_count": 42 }))
        .collect();
    let models: Vec<_> = (0..16)
        .map(|i| {
            model_from_json(&json!({
                "id": format!("pool-slot{}-shared", i + 1),
                "display_name": format!("Slot {} Pro", i + 1),
                "provider": "cloud_b",
                "available": true,
                "status": "live",
                "slot_family": format!("slot-{}", i + 1),
                "guardrail_bounds": {
                    "slot_id": format!("slot-{}", i + 1),
                    "series_24h": series_24h
                },
                "slot_telemetry": {
                    "slot_id": format!("slot-{}", i + 1),
                    "series_7d": series_7d
                }
            }))
            .unwrap()
        })
        .collect();
    upsert_models_for_provider(&store, &caller, "cloud_b", &models, now_ms).unwrap();
    drop(store);

    let t_boot = std::time::Instant::now();
    let mut cfg = crate::common::with_tape_plugin(ServerConfig::new(db));
    cfg.port = 0;
    let srv = start_server(cfg).await.expect("start_server");
    let rz = raw_http(srv.addr(), "GET", "/readyz", &[], None).await;
    assert_eq!(rz.status, 200, "/readyz failed: {}", rz.body());
    assert!(
        t_boot.elapsed() < std::time::Duration::from_millis(2000),
        "start_server -> /readyz took {:?} (expected < 2s)",
        t_boot.elapsed()
    );

    let state_resp = raw_http(srv.addr(), "GET", "/api/state", &[], None).await;
    assert_eq!(state_resp.status, 200);
    let state_bytes = state_resp.bytes.len();
    assert!(
        state_bytes < 256 * 1024,
        "/api/state payload bloated to {state_bytes} bytes (expected < 256 KiB after stripping series_24h/series_7d)"
    );
    let state_json: Value = serde_json::from_slice(&state_resp.bytes).unwrap();
    for m in state_json["models"].as_array().unwrap() {
        if let Some(gb) = m.get("guardrail_bounds").and_then(Value::as_object) {
            assert!(!gb.contains_key("series_24h"));
        }
        if let Some(st) = m.get("slot_telemetry").and_then(Value::as_object) {
            assert!(!st.contains_key("series_7d"));
        }
    }

    srv.shutdown().await;
}

#[tokio::test]
async fn slot_bucket_agent_counts_and_slim_api_models_payload() {
    use impromptu_store::Caller;
    let now_ms = impromptu_store::epoch_now_ms();
    let u = Ui::start_seeded(
        "slot_counts_slim_models.db",
        |store, _db| {
            ensure_model_tables(store).unwrap();
            ensure_usage_events_tables(store).unwrap();
            let caller = human_caller();
            let series_24h: Vec<Value> = (0..288)
                .map(|i| {
                    json!({
                        "ts_ms": now_ms - (288 - i) * 300_000,
                        "endpoint_qps": 12.5,
                        "endpoint_input_tps": 100_000.0,
                        "endpoint_uncached_input_tps": 25_000.0,
                        "endpoint_output_tps": 5_000.0,
                        "user_qps": 0.25,
                    })
                })
                .collect();
            let series_7d: Vec<Value> = (0..168)
                .map(|i| {
                    json!({
                        "ts_ms": now_ms - (168 - i) * 3_600_000,
                        "pool_tokens_in": 1_000_000 + i,
                        "user_tokens_in": 10_000 + i,
                    })
                })
                .collect();
            let bucket_series24h: Vec<Value> = (0..288)
                .map(|i| {
                    json!({
                        "tsMs": now_ms - (288 - i) * 300_000,
                        "mineQps": 0.25,
                        "poolQps": 12.5,
                        "mineInTps": 2_000.0,
                        "poolInTps": 100_000.0,
                        "mineOutTps": 100.0,
                        "poolOutTps": 5_000.0,
                    })
                })
                .collect();
            let links = json!([
                {"label": "Dashboard A", "url": "https://telemetry.example.org/dash/a?pad=0123456789abcdef0123456789abcdef"},
                {"label": "Dashboard B", "url": "https://telemetry.example.org/dash/b?pad=0123456789abcdef0123456789abcdef"},
            ]);

            put_profile(
                store,
                &caller,
                TestRollingProfile {
                    bucket_key: "prov:prod:shared".into(),
                    provider: "prov".into(),
                    surface: "prod".into(),
                    bucket_id: "shared".into(),
                    display_name: "Shared Pool".into(),
                    unmetered: true,
                    updated_ms: now_ms,
                    ..Default::default()
                },
            );
            put_profile(
                store,
                &caller,
                TestRollingProfile {
                    bucket_key: "alt:cli:alt-cli".into(),
                    provider: "alt".into(),
                    surface: "cli".into(),
                    bucket_id: "alt-cli".into(),
                    display_name: "Alt CLI".into(),
                    unmetered: true,
                    updated_ms: now_ms,
                    ..Default::default()
                },
            );
            for sid in ["pool-a", "pool-b"] {
                let g_axes = vec![
                    GuardrailAxis::from_series(
                        GuardrailAxisKind::Qps,
                        Some("req/s".into()),
                        CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
                        CapabilityValue::reported(0.123456, now_ms),
                        CapabilityValue::reported(12.5, now_ms),
                        Some(0.05),
                        Some(0.5),
                    ),
                    GuardrailAxis::from_series(
                        GuardrailAxisKind::InputTps,
                        Some("tok/s".into()),
                        CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
                        CapabilityValue::reported(4200.0, now_ms),
                        CapabilityValue::reported(250_000.0, now_ms),
                        Some(0.05),
                        Some(10_000.0),
                    ),
                    GuardrailAxis::from_series(
                        GuardrailAxisKind::OutputTps,
                        Some("tok/s".into()),
                        CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
                        CapabilityValue::reported(310.0, now_ms),
                        CapabilityValue::reported(18_000.0, now_ms),
                        Some(0.05),
                        Some(2_000.0),
                    ),
                ];
                put_profile(
                    store,
                    &caller,
                    TestRollingProfile {
                        bucket_key: format!("slot:{sid}"),
                        provider: "prov".into(),
                        surface: "prod".into(),
                        bucket_id: sid.into(),
                        display_name: format!("Slot {sid}"),
                        pool_kind: QuotaPoolKind::Slot,
                        sharing_scope: SharingScope::SharedPool,
                        extra_constraints: vec![QuotaConstraint::SharedPoolGuardrail {
                            id: sid.into(),
                            window_ms: 300_000,
                            sample_ts_ms: Some(now_ms),
                            require_overload: true,
                            endpoint_overloaded: Some(false),
                            overload_error_rate: None,
                            clamp_hours: Some(2.0),
                            upstream_lag_ms: None,
                            volume_floor_met: Some(true),
                            would_trigger: Some(false),
                            completeness: GuardrailCompleteness::Complete,
                            axes: g_axes,
                        }],
                        updated_ms: now_ms,
                        meta: Some(json!({
                            "slotId": sid,
                            "series24h": bucket_series24h,
                            "sourceLinks": links,
                            "windows": {
                                "w1h": {"mineRequests": 42.0, "poolRequests": 1000.0, "mineTokensIn": 987654.0, "poolTokensIn": 50_000_000.0, "mineTokensOut": 12_000.0, "poolTokensOut": 600_000.0},
                                "w24h": {"mineRequests": 500.0, "poolRequests": 20000.0, "mineTokensIn": 9_000_000.0, "poolTokensIn": 500_000_000.0, "mineTokensOut": 100_000.0, "poolTokensOut": 5_000_000.0}
                            }
                        })),
                        ..Default::default()
                    },
                );
            }

            let make_prov_model = |id: &str, sid: &str, aliases: Value| {
                model_from_json(&json!({
                    "id": id,
                    "provider": "prov",
                    "bucket_id": "shared",
                    "status": "live",
                    "available": true,
                    "meta": {
                        "bucket_key": "prov:prod:shared",
                        "slot_id": sid,
                        "aliases": aliases,
                        "source_links": links,
                        "endpoints": [{"surface": "prod", "url": "https://api.example.org/v1", "transport": "http-sse"}],
                        "aggregate_samples": [{"surface": "prov:prod", "reqs_1h": 123.0, "rpm": 2.05}],
                        "guardrail_bounds": {
                            "status": "ok",
                            "slot_id": sid,
                            "window_seconds": 300,
                            "endpoint_source": "live",
                            "latest": {"user_qps": 0.123456, "endpoint_qps": 12.5},
                            "series_24h": series_24h,
                            "source_links": links,
                        },
                        "slot_telemetry": {
                            "slot_id": sid,
                            "windows": {"w1h": {"user": {"requests": 42, "tokens_in": 987654}}},
                            "series_7d": series_7d,
                        },
                    }
                }))
                .unwrap()
            };
            let prov_models = vec![
                make_prov_model("pool-a-high", "pool-a", json!(["prov:pool-a-high"])),
                make_prov_model("pool-a-low", "pool-a", json!([])),
                make_prov_model("pool-b-high", "pool-b", json!([])),
                model_from_json(&json!({
                    "id": "auto/router-b",
                    "provider": "prov",
                    "status": "live",
                    "available": true,
                    "meta": {
                        "virtual": true,
                        "resolved_model": "pool-b-high",
                    }
                }))
                .unwrap(),
            ];
            upsert_models_for_provider(store, &caller, "prov", &prov_models, now_ms).unwrap();
            let alt_models = vec![model_from_json(&json!({
                "id": "alt:pool-b-high",
                "provider": "alt",
                "bucket_id": "alt-cli",
                "status": "live",
                "available": true,
                "meta": {
                    "bucket_key": "alt:cli:alt-cli",
                    "slot_id": "pool-b",
                }
            }))
            .unwrap()];
            upsert_models_for_provider(store, &caller, "alt", &alt_models, now_ms).unwrap();

            let put_actor = |id: &str,
                             extra_tags: &[&str],
                             working_on: Option<&str>,
                             offline: bool,
                             hb_ms: i64,
                             spec: Value,
                             meta: Value| {
                let mut tags: Vec<String> = vec!["actor".into(), "agent".into()];
                for t in extra_tags {
                    if !tags.iter().any(|existing| existing == t) {
                        tags.push((*t).to_string());
                    }
                }
                if offline && !tags.iter().any(|t| t == "offline") {
                    tags.push("offline".into());
                }
                let aid = format!("agent:{id}");
                store
                    .node_put(
                        &caller,
                        impromptu_store::NodePutReq {
                            id: Some(aid.clone()),
                            tags,
                            body: serde_json::to_value(impromptu_swarm::ActorBody {
                                endpoints: vec![format!("proc://{id}")],
                                spec,
                                meta,
                                heartbeat_ms: Some(hb_ms),
                            })
                            .unwrap(),
                            expected_version: None,
                        },
                    )
                    .unwrap();
                if let Some(target) = working_on {
                    store
                        .node_put(
                            &caller,
                            impromptu_store::NodePutReq {
                                id: Some(target.to_string()),
                                tags: vec!["task".into(), "status:in_progress".into()],
                                body: json!({"title": target}),
                                expected_version: None,
                            },
                        )
                        .unwrap();
                    store
                        .edge_put_kind(
                            &Caller::new(id),
                            &aid,
                            &impromptu_store::Handle::Node(target.into()),
                            "working_on",
                        )
                        .unwrap();
                }
            };

            // pool-a:
            // 1. standing active lead (active_turn = true)
            put_actor("lead", &["role:lead"], None, false, now_ms - 1_000, json!({}), json!({"model": "pool-a-high", "active_turn": true}));
            // 2. standing idle reviewer (assigned, NOT active) via alias
            put_actor("reviewer-idle", &["role:reviewer"], None, false, now_ms - 1_000, json!({}), json!({"model": "prov:pool-a-high"}));
            // 3. standing offline planner (assigned, NOT active)
            put_actor("planner-off", &["role:planner", "offline", "model:pool-a-low"], None, true, now_ms - 3_600_000, json!({}), json!({"model": "pool-a-low"}));
            // 4. active prefix-fork inheriting parent lead's model
            put_actor("lead-f-abc123", &["role:lead", "ephemeral", "fork_of:lead"], None, false, now_ms - 1_000, json!({}), json!({"parent_agent_id": "lead", "active_turn": true}));
            // 5. active ephemeral pool reviewer via model: tag + working_on
            put_actor("reviewer-task-1", &["role:reviewer", "ephemeral", "pool:reviewer", "model:pool-a-high"], Some("task-1"), false, now_ms - 1_000, json!({}), json!({}));
            // 6. retired ephemeral reviewer (excluded from both)
            put_actor("reviewer-task-0", &["role:reviewer", "ephemeral", "pool:reviewer", "retired", "offline", "model:pool-a-high"], None, true, now_ms - 1_000, json!({}), json!({"retired": true}));

            // pool-b:
            // 1. active ephemeral worker on pool-b-high
            put_actor("worker-task-1", &["role:worker", "ephemeral", "pool:worker", "model:pool-b-high"], None, false, now_ms - 1_000, json!({"model": "pool-b-high"}), json!({"active_turn": true}));
            // 2. active ephemeral worker routed via virtual model auto/router-b -> pool-b-high
            put_actor("worker-task-2", &["role:worker", "ephemeral", "pool:worker"], None, false, now_ms - 1_000, json!({"model": "auto/router-b"}), json!({"active_turn": true}));
            // 3. active ephemeral worker on alt provider (spec.provider=alt, model=pool-b-high -> alt:pool-b-high -> slot:pool-b)
            put_actor("worker-task-3", &["role:worker", "ephemeral", "pool:worker"], None, false, now_ms - 1_000, json!({"provider": "alt", "model": "pool-b-high"}), json!({"active_turn": true}));
            // 4. idle ephemeral worker on uncatalogued effort suffix pool-b-xhigh -> slot:pool-b (assigned, NOT active)
            put_actor("worker-task-4", &["role:worker", "ephemeral", "pool:worker", "model:pool-b-xhigh"], None, false, now_ms - 1_000, json!({}), json!({"active_turn": false}));
            // 5. stale/dead ephemeral worker (excluded from both)
            put_actor("worker-task-stale", &["role:worker", "ephemeral", "pool:worker", "model:pool-b-high"], None, false, now_ms - 3_600_000, json!({}), json!({"active_turn": true}));
            // 6. exited ephemeral worker (excluded from both)
            put_actor("worker-task-exited", &["role:worker", "ephemeral", "pool:worker", "model:pool-b-high"], None, false, now_ms - 1_000, json!({}), json!({"status": "exited"}));

            // Seed per-agent usage rows to verify slim /api/models omits unbounded per_agent/per_store_agent.
            let usage_rows: Vec<UsageEvent> = (0..40)
                .map(|i| UsageEvent {
                    event_id: format!("u-{i}"),
                    ts_ms: now_ms - 60_000 - i * 1_000,
                    provenance: ObservationProvenance {
                        source_kind: SourceKind::LiveTurn,
                        source_id: "live".into(),
                        precedence: SourceKind::LiveTurn.default_precedence(),
                        agent_id: format!("hist-agent-{i}"),
                        ..Default::default()
                    },
                    target: ModelTargetRef {
                        provider: "prov".into(),
                        endpoint: "prov:prod".into(),
                        bucket_key: "prov:prod:shared".into(),
                        model: "pool-b-high".into(),
                        ..Default::default()
                    },
                    tokens: Some(TokenUsage {
                        input_uncached: Some(600),
                        cache_read: Some(400),
                        output_visible: Some(100),
                        ..Default::default()
                    }),
                    outcome: CallOutcome {
                        http_attempts: 2,
                        completed_turns: 2,
                        requests_429_tracked: 2,
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .collect();
            ingest_usage(store, &caller, &usage_rows).unwrap();
        },
        |mut c| {
            c.stale_after_secs = 120;
            c
        },
    )
    .await;

    let slim_raw = raw_http(u.addr, "GET", "/api/state", &[], None).await;
    assert_eq!(slim_raw.status, 200);
    let qsum_raw = raw_http(u.addr, "GET", "/api/quota/summary", &[], None).await;
    assert_eq!(qsum_raw.status, 200);
    let full_raw = raw_http(u.addr, "GET", "/api/usage/series?window=24h", &[], None).await;
    assert_eq!(full_raw.status, 200);
    assert!(
        qsum_raw.bytes.len() < 64 * 1024 && qsum_raw.bytes.len() * 4 < full_raw.bytes.len(),
        "expected slim /api/quota/summary ({}) << full /api/usage/series ({}) and < 64 KiB",
        qsum_raw.bytes.len(),
        full_raw.bytes.len()
    );

    // Gzip response is served with Content-Encoding: gzip and Vary: Accept-Encoding.
    let slim_gz = raw_http(u.addr, "GET", "/api/quota/summary", &[("Accept-Encoding", "gzip")], None).await;
    assert_eq!(slim_gz.status, 200);
    let gz_headers = slim_gz.headers.to_ascii_lowercase();
    assert!(
        gz_headers.contains("content-encoding: gzip"),
        "expected gzip Content-Encoding, got:\n{}",
        slim_gz.headers
    );
    assert!(
        gz_headers.contains("vary:") && gz_headers.contains("accept-encoding"),
        "expected Vary: Accept-Encoding, got:\n{}",
        slim_gz.headers
    );
    assert!(slim_gz.bytes.len() < qsum_raw.bytes.len());

    let slim: Value = serde_json::from_slice(&slim_raw.bytes).unwrap();
    let full: Value = serde_json::from_slice(&full_raw.bytes).unwrap();

    let bucket = |payload: &Value, key: &str| -> Value {
        payload["quota_profiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["bucket_key"] == key)
            .unwrap_or_else(|| panic!("missing profile {key}"))
            .clone()
    };
    let slot_a = bucket(&slim, "slot:pool-a");
    assert_eq!(slot_a["assigned_agents"], 5, "slot:pool-a: {slot_a}");
    assert_eq!(slot_a["active_agents"], 4, "slot:pool-a: {slot_a}");
    assert_eq!(slot_a["working_agents"], 3, "slot:pool-a: {slot_a}");
    // Full precision preserved on guardrail axes & windows while series24h is stripped from slim.
    assert_eq!(
        slot_a["constraints"][0]["axes"][0]["account_mine"]["value"].as_f64(),
        Some(0.123456)
    );
    assert_eq!(slot_a["meta"]["windows"]["w24h"]["mineRequests"].as_f64(), Some(500.0));
    assert!(slot_a["meta"].get("series24h").is_none());
    assert_eq!(
        bucket(&full, "slot:pool-a")["meta"]["series24h"].as_array().map(Vec::len),
        Some(288)
    );

    let slot_b = bucket(&slim, "slot:pool-b");
    assert_eq!(slot_b["assigned_agents"], 4, "slot:pool-b: {slot_b}");
    assert_eq!(slot_b["active_agents"], 4, "slot:pool-b: {slot_b}");
    assert_eq!(slot_b["working_agents"], 3, "slot:pool-b: {slot_b}");

    // Shared pool counts prov-backed agents (5 on pool-a + worker-task-1 + worker-task-2 = 7 assigned, 6 active, 5 working).
    let shared = bucket(&slim, "prov:prod:shared");
    assert_eq!(shared["assigned_agents"], 7, "shared: {shared}");
    assert_eq!(shared["active_agents"], 6, "shared: {shared}");
    assert_eq!(shared["working_agents"], 5, "shared: {shared}");
    // Alt CLI bucket counts worker-task-3 only.
    let alt = bucket(&slim, "alt:cli:alt-cli");
    assert_eq!(alt["assigned_agents"], 1, "alt: {alt}");
    assert_eq!(alt["active_agents"], 1, "alt: {alt}");
    assert_eq!(alt["working_agents"], 1, "alt: {alt}");

    // Slim /api/quota/summary omits usage_summary/per_agent entirely while /api/state preserves totals & precision.
    let qsum_val: Value = serde_json::from_slice(&qsum_raw.bytes).unwrap();
    assert!(qsum_val.get("usage_summary").is_none());
    assert!(qsum_val.get("per_agent").is_none());
    assert_eq!(slim["usage_summary"]["requests"], 80);
    assert_eq!(full["usage_summary"]["per_agent"].as_object().map(|m| m.len()), Some(40));
    for m in slim["models"].as_array().unwrap() {
        assert!(m.get("source_links").is_none());
        assert!(m.get("endpoints").is_none());
        assert!(m.get("aggregate_samples").is_none());
        assert!(m.get("slot_telemetry").is_none());
    }
    let sr_a = slim["slot_rollups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["slot_id"] == "pool-a")
        .unwrap();
    assert!(sr_a["guardrail_bounds"].get("series_24h").is_none());
    assert!(sr_a["guardrail_bounds"].get("totals_24h").is_some());
    assert_eq!(sr_a["guardrail_bounds"]["latest"]["user_qps"], 0.123456);
    assert!(sr_a["slot_telemetry"].get("series_7d").is_none());
    assert_eq!(sr_a["slot_telemetry"]["windows"]["w1h"]["user"]["tokens_in"], 987654);
    assert!(sr_a["guardrail"].get("series24h").is_none());

    // /api/usage/series still rehydrates full series_24h, series_7d, and per_agent on demand.
    let qh = u.req("GET", "/api/usage/series?window=24h", None, 200).await;
    let qh_sr_a = qh["slot_rollups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["slot_id"] == "pool-a")
        .unwrap();
    assert_eq!(qh_sr_a["guardrail_bounds"]["series_24h"].as_array().map(Vec::len), Some(288));
    assert_eq!(qh_sr_a["slot_telemetry"]["series_7d"].as_array().map(Vec::len), Some(168));
    assert_eq!(qh["usage_summary"]["per_agent"].as_object().map(|m| m.len()), Some(40));

    u.end().await;
}

#[tokio::test]
async fn quota_summary_endpoint_uniform_counts_uncached_tps_etag_and_isolation() {
    use impromptu_store::{Caller, NodePutReq};

    let now_ms = epoch_now_ms();
    let series_24h: Vec<Value> = (0..120)
        .map(|i| {
            json!({
                "tsMs": now_ms - (119 - i) * 300_000,
                "mineQps": 1.2,
                "poolQps": 10.0,
                "mineInTps": 60_000.0,
                "poolInTps": 300_000.0,
                "mineUncachedInTps": 42_000.0,
                "poolUncachedInTps": 200_000.0,
                "mineOutTps": 5_000.0,
                "poolOutTps": 50_000.0,
            })
        })
        .collect();

    let u = Ui::start_seeded(
        "quota_summary_contract.db",
        |store, _| {
            ensure_model_tables(store).unwrap();
            let caller = human_caller();

            // Model A: explicit multi-bucket `effective_bucket_keys` covering both `prov:prod:shared`
            // and `slot:pool-a`.
            let m_shared = model_from_json(&json!({
                "id": "model-shared",
                "provider": "prov",
                "tier": "flagship",
                "display_name": "Shared Model",
                "status": "ready",
                "available": true,
                "surface": "prod",
                "bucket_id": "shared",
                "meta": {
                    "bucket_key": "prov:prod:shared",
                    "effective_bucket_keys": ["prov:prod:shared", "slot:pool-a"],
                    "slot_family": "pool-a",
                }
            }))
            .unwrap();
            upsert_models_for_provider(store, &caller, "prov", &[m_shared], now_ms).unwrap();

            // Primary model profile + `slot:pool-a` profile with typed SharedPoolGuardrail axes.
            let mk_axes = |qps_mine: f64, in_mine: f64, uncached_mine: f64, out_mine: f64| {
                vec![
                    GuardrailAxis::from_series(
                        GuardrailAxisKind::Qps,
                        Some("req/s".into()),
                        CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
                        CapabilityValue::reported(qps_mine, now_ms),
                        CapabilityValue::reported(10.0, now_ms),
                        Some(0.25),
                        Some(0.5),
                    ),
                    GuardrailAxis::from_series(
                        GuardrailAxisKind::InputTps,
                        Some("tok/s".into()),
                        CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
                        CapabilityValue::reported(in_mine, now_ms),
                        CapabilityValue::reported(200_000.0, now_ms),
                        Some(0.25),
                        Some(25_000.0),
                    ),
                    GuardrailAxis::from_series(
                        GuardrailAxisKind::UncachedInputTps,
                        Some("tok/s".into()),
                        CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
                        CapabilityValue::reported(uncached_mine, now_ms),
                        CapabilityValue::reported(100_000.0, now_ms),
                        Some(0.25),
                        Some(25_000.0),
                    ),
                    GuardrailAxis::from_series(
                        GuardrailAxisKind::OutputTps,
                        Some("tok/s".into()),
                        CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
                        CapabilityValue::reported(out_mine, now_ms),
                        CapabilityValue::reported(40_000.0, now_ms),
                        Some(0.25),
                        Some(2_000.0),
                    ),
                ]
            };
            put_profile(
                store,
                &caller,
                TestRollingProfile {
                    bucket_key: "prov:prod:shared".into(),
                    provider: "prov".into(),
                    surface: "prod".into(),
                    bucket_id: "shared".into(),
                    display_name: "Shared Pool".into(),
                    sharing_scope: SharingScope::SharedPool,
                    remaining_fraction: Some(0.82),
                    extra_constraints: vec![QuotaConstraint::SharedPoolGuardrail {
                        id: "shared".into(),
                        window_ms: 300_000,
                        sample_ts_ms: Some(now_ms),
                        require_overload: true,
                        endpoint_overloaded: Some(false),
                        overload_error_rate: None,
                        clamp_hours: Some(2.0),
                        upstream_lag_ms: None,
                        volume_floor_met: Some(true),
                        would_trigger: Some(false),
                        completeness: GuardrailCompleteness::Complete,
                        axes: mk_axes(1.2, 60_000.0, 42_000.0, 5_000.0),
                    }],
                    meta: Some(json!({ "series24h": series_24h })),
                    updated_ms: now_ms,
                    ..Default::default()
                },
            );
            put_profile(
                store,
                &caller,
                TestRollingProfile {
                    bucket_key: "slot:pool-a".into(),
                    provider: "prov".into(),
                    surface: "slot".into(),
                    bucket_id: "pool-a".into(),
                    display_name: "Pool A".into(),
                    pool_kind: QuotaPoolKind::Slot,
                    sharing_scope: SharingScope::SharedPool,
                    remaining_fraction: Some(0.65),
                    extra_constraints: vec![QuotaConstraint::SharedPoolGuardrail {
                        id: "pool-a".into(),
                        window_ms: 300_000,
                        sample_ts_ms: Some(now_ms),
                        require_overload: true,
                        endpoint_overloaded: Some(false),
                        overload_error_rate: None,
                        clamp_hours: Some(2.0),
                        upstream_lag_ms: None,
                        volume_floor_met: Some(true),
                        would_trigger: Some(false),
                        completeness: GuardrailCompleteness::Complete,
                        axes: mk_axes(1.0, 40_000.0, 30_000.0, 4_000.0),
                    }],
                    meta: Some(json!({
                        "slotId": "pool-a",
                        "source_links": [{ "label": "Spec", "url": "https://docs.example.com/pool-a" }],
                        "surface_aggregate_totals": { "requests_24h": 500 },
                        "how_usage_affects_quota": "Shared slot throttle explanation.",
                        "windows": {
                            "w5m": { "mineRequests": 10 },
                            "w1h": { "mineRequests": 20 },
                            "w24h": { "mineRequests": 30 },
                            "w7d": { "mineRequests": 40 }
                        },
                        "series24h": series_24h,
                    })),
                    updated_ms: now_ms,
                    ..Default::default()
                },
            );
            put_profile(
                store,
                &caller,
                TestRollingProfile {
                    bucket_key: "other:api:idle".into(),
                    provider: "other".into(),
                    surface: "api".into(),
                    bucket_id: "idle".into(),
                    display_name: "Other Idle".into(),
                    sharing_scope: SharingScope::Isolated,
                    remaining_fraction: Some(0.95),
                    updated_ms: now_ms,
                    ..Default::default()
                },
            );

            // Agents exercising [P2-3]:
            // - w-run: online + active_turn => assigned=1, active=1, working=1
            // - w-idle: online + active_turn=false => assigned=1, active=1, working=0
            // - w-idle-bare: online + no status/active_turn/working_on => assigned=1, active=1, working=0
            // - w-off: offline + stale active_turn => assigned=1, active=0, working=0
            for (id, model, active_turn, online) in [
                ("w-run", "model-shared", Some(true), true),
                ("w-idle", "model-shared", Some(false), true),
                ("w-idle-bare", "model-shared", None, true),
                ("w-off", "model-shared", Some(true), false),
            ] {
                let mut tags: Vec<String> = vec!["actor".into(), "agent".into(), "role:worker".into()];
                if !online {
                    tags.push("offline".into());
                }
                let mut meta_obj = serde_json::Map::new();
                meta_obj.insert("model".into(), json!(model));
                if let Some(at) = active_turn {
                    meta_obj.insert("active_turn".into(), json!(at));
                }
                store
                    .node_put(
                        &caller,
                        NodePutReq {
                            id: Some(format!("agent:{id}")),
                            tags,
                            body: serde_json::to_value(impromptu_swarm::ActorBody {
                                endpoints: vec![format!("proc://{id}")],
                                spec: json!({ "role": "worker", "model": model }),
                                meta: Value::Object(meta_obj),
                                heartbeat_ms: Some(if online { now_ms - 1_000 } else { now_ms - 3_600_000 }),
                            })
                            .unwrap(),
                            expected_version: None,
                        },
                    )
                    .unwrap();
            }

            // Seed un-backfilled usage rows in telemetry.db; /api/quota/summary must not scan them.
            ensure_usage_events_tables(store).unwrap();
            ingest_usage(
                store,
                &caller,
                &[UsageEvent {
                    event_id: "u-1".into(),
                    ts_ms: now_ms,
                    provenance: ObservationProvenance {
                        source_kind: SourceKind::HarnessTranscript,
                        source_id: "impromptu".into(),
                        precedence: SourceKind::HarnessTranscript.default_precedence(),
                        agent_id: "w-run".into(),
                        ..Default::default()
                    },
                    target: ModelTargetRef {
                        provider: "prov".into(),
                        bucket_key: "prov:prod:shared".into(),
                        model: "model-shared".into(),
                        ..Default::default()
                    },
                    tokens: Some(TokenUsage {
                        input_uncached: Some(120_000),
                        output_visible: Some(3_000),
                        ..Default::default()
                    }),
                    outcome: CallOutcome {
                        http_attempts: 50,
                        completed_turns: 50,
                        ..Default::default()
                    },
                    ..Default::default()
                }],
            )
            .unwrap();
        },
        |mut c| {
            c.hot_reload = false;
            c
        },
    )
    .await;

    let extract_etag = |headers: &str| -> String {
        headers
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim().eq_ignore_ascii_case("etag").then(|| v.trim().to_string())
            })
            .expect("expected ETag header")
    };

    let r1 = raw_http(u.addr, "GET", "/api/quota/summary?window=5m", &[], None).await;
    assert_eq!(r1.status, 200);
    assert!(
        r1.bytes.len() < 50 * 1024,
        "/api/quota/summary exceeded 50 KB ceiling: {}",
        r1.bytes.len()
    );
    let h1 = r1.headers.to_ascii_lowercase();
    assert!(h1.contains("cache-control: private, no-cache"), "headers:\n{}", r1.headers);
    assert!(h1.contains("vary:") && h1.contains("accept-encoding"), "headers:\n{}", r1.headers);
    let etag1 = extract_etag(&r1.headers);

    let v1: Value = serde_json::from_slice(&r1.bytes).unwrap();
    assert_eq!(v1["ok"], true);
    assert_eq!(v1["window"], "5m");
    assert!(v1.get("now_ms").is_none(), "summary must omit wall-clock now_ms for stable ETags");
    assert!(v1.get("models").is_none(), "summary must omit catalog models");
    assert!(v1.get("usage_summary").is_none(), "summary must not scan usage");
    assert!(v1.get("series").is_none(), "summary must omit history series");
    assert!(v1["switch_plan"].is_array());

    let buckets = v1["quota_profiles"].as_array().unwrap();
    assert_eq!(buckets.len(), 3);
    let by_key = |key: &str| -> &Value {
        buckets
            .iter()
            .find(|b| b["bucket_key"] == key)
            .unwrap_or_else(|| panic!("missing {key}"))
    };
    let guardrail_axis = |b: &Value, axis: &str| -> Value {
        b["constraints"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["kind"] == "shared_pool_guardrail")
            .and_then(|c| c["axes"].as_array())
            .and_then(|axes| axes.iter().find(|a| a["axis"] == axis))
            .unwrap_or_else(|| panic!("missing guardrail axis {axis} on {b}"))
            .clone()
    };

    // Uniform [P2-3] agent counts across BOTH model bucket AND slot:* bucket via effective_bucket_keys:
    // 4 assigned (w-run + w-idle + w-idle-bare + w-off), 3 active (w-run + w-idle + w-idle-bare), 1 working (w-run).
    for key in ["prov:prod:shared", "slot:pool-a"] {
        let b = by_key(key);
        let assigned = b["assigned_agents"].as_u64().unwrap();
        let active = b["active_agents"].as_u64().unwrap();
        let working = b["working_agents"].as_u64().unwrap();
        assert_eq!((assigned, active, working), (4, 3, 1), "{key}: {b}");
        assert!(working <= active && active <= assigned);
        assert!(b.get("reset_in_ms").is_none(), "{key} must omit now_ms-relative reset_in_ms");
        assert!(b.get("metrics5m").is_none(), "{key} must not carry legacy metrics5m");
        assert!(b["meta"].get("series24h").is_none(), "slim summary strips series24h");
        assert!(b["meta"].get("source_links").is_none(), "slim summary strips source_links");
        assert!(b["meta"].get("surface_aggregate_totals").is_none(), "slim summary strips surface_aggregate_totals");
        assert!(b["meta"].get("how_usage_affects_quota").is_none(), "slim summary strips how_usage_affects_quota");
        let unc = guardrail_axis(b, "uncached_input_tps");
        assert_eq!(unc["axis"], "uncached_input_tps");
    }
    let pool_a_wins = by_key("slot:pool-a")["meta"]["windows"].as_object().unwrap();
    assert!(pool_a_wins.contains_key("w5m"));
    assert!(!pool_a_wins.contains_key("w1h") && !pool_a_wins.contains_key("w7d"), "unselected windows must be pruned: {pool_a_wins:?}");
    assert_eq!(
        guardrail_axis(by_key("prov:prod:shared"), "uncached_input_tps")["account_mine"]["value"],
        42_000.0
    );
    assert_eq!(
        guardrail_axis(by_key("slot:pool-a"), "uncached_input_tps")["account_mine"]["value"],
        30_000.0
    );
    assert_eq!(by_key("other:api:idle")["assigned_agents"], 0);
    assert_eq!(by_key("other:api:idle")["active_agents"], 0);
    assert_eq!(by_key("other:api:idle")["working_agents"], 0);

    // ETag 304 + deterministic ETag across repeated reads + gzip compression.
    let r304 = raw_http(
        u.addr,
        "GET",
        "/api/quota/summary?window=5m",
        &[("If-None-Match", &etag1)],
        None,
    )
    .await;
    assert_eq!(r304.status, 304);
    assert!(r304.bytes.is_empty());

    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    let r_fresh = raw_http(u.addr, "GET", "/api/quota/summary?window=5m", &[], None).await;
    assert_eq!(r_fresh.status, 200);
    assert_eq!(extract_etag(&r_fresh.headers), etag1, "unchanged state must yield identical ETag across ticks");

    let rgz = raw_http(
        u.addr,
        "GET",
        "/api/quota/summary?window=5m",
        &[("Accept-Encoding", "gzip")],
        None,
    )
    .await;
    assert_eq!(rgz.status, 200);
    assert!(rgz.headers.to_ascii_lowercase().contains("content-encoding: gzip"));
    assert!(rgz.bytes.len() < r1.bytes.len());

    // Query filters & validation.
    let prov_filtered = u.req("GET", "/api/quota/summary?provider=prov&surface=slot", None, 200).await;
    assert_eq!(prov_filtered["quota_profiles"].as_array().map(Vec::len), Some(1));
    assert_eq!(prov_filtered["quota_profiles"][0]["bucket_key"], "slot:pool-a");

    let bad_win = raw_http(u.addr, "GET", "/api/quota/summary?window=bad", &[], None).await;
    assert_eq!(bad_win.status, 400);

    // Silent `quota_profiles` write in telemetry.db invalidates QuotaSummarySlot + rotates ETag.
    let silent_rec = QuotaProfileRecord::from_profile(
        &TestRollingProfile {
            bucket_key: "other:api:idle".into(),
            provider: "other".into(),
            surface: "api".into(),
            bucket_id: "idle".into(),
            display_name: "Other Idle".into(),
            sharing_scope: SharingScope::Isolated,
            remaining_fraction: Some(0.41),
            updated_ms: now_ms + 1_000,
            ..Default::default()
        }
        .into_profile(),
    )
    .unwrap();
    telemetry_store(&u.store)
        .unwrap()
        .table_put(&Caller::new("silent-profile-update"), &silent_rec, None, true)
        .unwrap();
    let r2 = raw_http(
        u.addr,
        "GET",
        "/api/quota/summary?window=5m",
        &[("If-None-Match", &etag1)],
        None,
    )
    .await;
    assert_eq!(r2.status, 200);
    let etag2 = extract_etag(&r2.headers);
    assert_ne!(etag2, etag1);
    let v2: Value = serde_json::from_slice(&r2.bytes).unwrap();
    let updated_idle = v2["quota_profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["bucket_key"] == "other:api:idle")
        .unwrap();
    assert_eq!(updated_idle["constraints"][0]["remaining_fraction"], 0.41);

    // `node.put` updating w-idle active_turn=true immediately invalidates QuotaSummarySlot -> working_agents=2.
    let admin = human_caller();
    let idle_row = u.store.node_get("agent:w-idle").unwrap().unwrap();
    u.store
        .node_put(
            &admin,
            NodePutReq {
                id: Some("agent:w-idle".into()),
                tags: idle_row.tags,
                body: serde_json::to_value(impromptu_swarm::ActorBody {
                    endpoints: vec!["proc://w-idle".into()],
                    spec: json!({ "role": "worker", "model": "model-shared" }),
                    meta: json!({ "model": "model-shared", "active_turn": true }),
                    heartbeat_ms: Some(now_ms),
                })
                .unwrap(),
                expected_version: Some(idle_row.version),
            },
        )
        .unwrap();
    let r3 = raw_http(
        u.addr,
        "GET",
        "/api/quota/summary?window=5m",
        &[("If-None-Match", &etag2)],
        None,
    )
    .await;
    assert_eq!(r3.status, 200);
    let etag3 = extract_etag(&r3.headers);
    assert_ne!(etag3, etag2);
    let v3: Value = serde_json::from_slice(&r3.bytes).unwrap();
    let b3 = v3["quota_profiles"].as_array().unwrap().iter().find(|b| b["bucket_key"] == "slot:pool-a").unwrap();
    assert_eq!((b3["assigned_agents"].as_u64(), b3["active_agents"].as_u64(), b3["working_agents"].as_u64()), (Some(4), Some(3), Some(2)));

    // `node.deleted` on an actor node immediately invalidates QuotaSummarySlot -> assigned=3, active=2, working=2.
    let bare_row = u.store.node_get("agent:w-idle-bare").unwrap().unwrap();
    u.store
        .node_delete(&admin, "agent:w-idle-bare", Some(bare_row.version))
        .unwrap();
    let r4 = raw_http(
        u.addr,
        "GET",
        "/api/quota/summary?window=5m",
        &[("If-None-Match", &etag3)],
        None,
    )
    .await;
    assert_eq!(r4.status, 200);
    let v4: Value = serde_json::from_slice(&r4.bytes).unwrap();
    let b4 = v4["quota_profiles"].as_array().unwrap().iter().find(|b| b["bucket_key"] == "slot:pool-a").unwrap();
    assert_eq!((b4["assigned_agents"].as_u64(), b4["active_agents"].as_u64(), b4["working_agents"].as_u64()), (Some(3), Some(2), Some(2)));

    u.end().await;
}

#[test]
fn quota_profile_round_trips_through_store_and_telemetry_rollups() {
    use impromptu_store::{open_store_path, TableQuery};
    use impromptu_telemetry::{
        build_slot_and_endpoint_rollups_with_profiles, project_quota_profile_rollups,
        GuardrailSeriesPoint, PoolHealthSignals, QuotaProfileMeta, QuotaSourceLink, QuotaWindow,
        SlotWindowSummary, Telemetry, UnmeteredReason, COARSE_QUOTA_STALE_AFTER_MS,
        DEFAULT_QUOTA_STALE_AFTER_MS,
    };
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().unwrap();
    let store = open_store_path(tmp.path().join("store.db")).unwrap();
    let caller = store.default_caller().clone();
    ensure_usage_events_tables(&store).unwrap();
    let now_ms: i64 = 1_800_000_000_000;

    // 1. Metered rolling-budget pool with verified 0 429s (`errors_429_tracked: true`).
    let metered = QuotaProfile {
        bucket_key: "alpha:user:pro".into(),
        provider: "alpha".into(),
        surface: "alpha:prod".into(),
        bucket_id: "pro".into(),
        rollup_group: None,
        display_name: "Alpha Pro".into(),
        pool_kind: QuotaPoolKind::Model,
        sharing_scope: SharingScope::SharedUser,
        stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
        updated_ms: now_ms - 60_000,
        errors_429_tracked: true,
        circuit_open_until_ms: None,
        constraints: vec![QuotaConstraint::RollingBudget {
            id: "default".into(),
            window_ms: 72_000_000,
            unit: "units".into(),
            limit_units: Some(1_000.0),
            remaining_units: Some(620.0),
            remaining_fraction: Some(0.62),
            reset_at_ms: Some(now_ms + 3_600_000),
            burn_pct_per_hr: None,
            eta_to_exhaust_ms: None,
            scopes_sharing_cap: vec![],
        }],
        health_signals: Some(PoolHealthSignals {
            errors_429: CapabilityValue::reported(0, now_ms - 60_000),
            errors_429_tracked: true,
            user_quota_429_count_1h: Some(0),
            user_quota_429_pct_1h: Some(0.0),
            ..Default::default()
        }),
        meta: None,
    };

    // 2. Shared-slot guardrail pool (`QuotaPoolKind::Slot`, active `SharedPoolGuardrail`, `errors_429_tracked: true`).
    let mut windows = BTreeMap::new();
    windows.insert(
        QuotaWindow::W1h,
        SlotWindowSummary {
            account_mine_requests: Some(120.0),
            pool_requests: 600.0,
            account_mine_errors_429: Some(6.0),
            pool_errors_429: Some(12.0),
            account_mine_tokens_in: Some(480_000.0),
            pool_tokens_in: 2_000_000.0,
            account_mine_tokens_out: Some(48_000.0),
            pool_tokens_out: 240_000.0,
            cache_hit_pct: Some(82.5),
            ..Default::default()
        },
    );
    let slot_meta = QuotaProfileMeta {
        series_24h: vec![GuardrailSeriesPoint {
            ts_ms: now_ms - 300_000,
            account_mine_qps: Some(3.0),
            pool_qps: 10.0,
            ..Default::default()
        }],
        windows,
        source_links: vec![QuotaSourceLink {
            label: "Pool Metrics".into(),
            url: "https://metrics.example.invalid/shared-1".into(),
        }],
        ..Default::default()
    };
    let sample_ts = now_ms - 120_000;
    let slot_profile = QuotaProfile {
        bucket_key: "slot:shared-1".into(),
        provider: "alpha".into(),
        surface: "alpha:prod".into(),
        bucket_id: "shared-1".into(),
        rollup_group: None,
        display_name: "Shared Slot 1".into(),
        pool_kind: QuotaPoolKind::Slot,
        sharing_scope: SharingScope::SharedPool,
        stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
        updated_ms: sample_ts,
        errors_429_tracked: true,
        circuit_open_until_ms: None,
        constraints: vec![QuotaConstraint::SharedPoolGuardrail {
            id: "shared-1".into(),
            window_ms: 300_000,
            sample_ts_ms: Some(sample_ts),
            require_overload: true,
            endpoint_overloaded: Some(true),
            overload_error_rate: None,
            clamp_hours: Some(2.0),
            upstream_lag_ms: None,
            volume_floor_met: Some(true),
            would_trigger: Some(true),
            completeness: GuardrailCompleteness::UpstreamOnly,
            axes: vec![
                GuardrailAxis::from_series(
                    GuardrailAxisKind::Qps,
                    Some("req/s".into()),
                    CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
                    CapabilityValue::reported(3.0, sample_ts),
                    CapabilityValue::reported(10.0, sample_ts),
                    Some(0.25),
                    Some(1.0),
                ),
                GuardrailAxis::from_series(
                    GuardrailAxisKind::InputTps,
                    Some("tok/s".into()),
                    CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
                    CapabilityValue::reported(20_000.0, sample_ts),
                    CapabilityValue::reported(100_000.0, sample_ts),
                    Some(0.25),
                    Some(5_000.0),
                ),
                GuardrailAxis::from_series(
                    GuardrailAxisKind::UncachedInputTps,
                    Some("tok/s".into()),
                    CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch),
                    CapabilityValue::unavailable(UnavailableReason::ProviderDoesNotReport),
                    CapabilityValue::reported(80_000.0, sample_ts),
                    Some(0.25),
                    Some(5_000.0),
                ),
            ],
        }],
        health_signals: Some(PoolHealthSignals {
            errors_429: CapabilityValue::reported(6, sample_ts),
            latency_p50_ms: CapabilityValue::reported(410, sample_ts),
            errors_429_tracked: true,
            user_quota_429_count_1h: Some(6),
            user_quota_429_pct_1h: Some(5.0),
            capacity_429_pct_1h: Some(2.0),
            cache_hit_pct: Some(82.5),
            decode_util_pct: Some(71.0),
            ..Default::default()
        }),
        meta: Some(serde_json::to_value(slot_meta).unwrap()),
    };

    // 3. Unmetered constraint and 4. Unknown-limit profile with `errors_429_tracked: false` + 45m coarse SLA (stale).
    let unmetered = QuotaProfile {
        bucket_key: "alpha:user:free-tier".into(),
        provider: "alpha".into(),
        surface: String::new(),
        bucket_id: "free-tier".into(),
        rollup_group: None,
        display_name: "Free Tier".into(),
        pool_kind: QuotaPoolKind::Model,
        sharing_scope: SharingScope::Isolated,
        stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
        updated_ms: now_ms - 30_000,
        errors_429_tracked: true,
        circuit_open_until_ms: None,
        constraints: vec![QuotaConstraint::Unmetered {
            id: "default".into(),
            reason: UnmeteredReason::InternalUnlimited,
        }],
        health_signals: None,
        meta: None,
    };

    let unknown_untracked = QuotaProfile {
        bucket_key: "cli:opaque".into(),
        provider: "cli".into(),
        surface: String::new(),
        bucket_id: "opaque".into(),
        rollup_group: None,
        display_name: "Opaque CLI".into(),
        pool_kind: QuotaPoolKind::Model,
        sharing_scope: SharingScope::Isolated,
        stale_after_ms: COARSE_QUOTA_STALE_AFTER_MS,
        updated_ms: now_ms - (COARSE_QUOTA_STALE_AFTER_MS + 60_000),
        errors_429_tracked: false,
        circuit_open_until_ms: None,
        constraints: vec![],
        health_signals: Some(PoolHealthSignals {
            user_quota_429_count_1h: Some(0),
            user_quota_429_pct_1h: Some(0.0),
            ..Default::default()
        }),
        meta: None,
    };

    // 5. Post-reset expired `0%` budget + active circuit breaker does not report active `0.0` remaining.
    let expired = QuotaProfile {
        bucket_key: "beta:daily".into(),
        provider: "beta".into(),
        surface: String::new(),
        bucket_id: "daily".into(),
        rollup_group: None,
        display_name: "Beta Daily".into(),
        pool_kind: QuotaPoolKind::Model,
        sharing_scope: SharingScope::Isolated,
        stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
        updated_ms: now_ms - 1_200_000,
        errors_429_tracked: true,
        circuit_open_until_ms: Some(now_ms + 30_000),
        constraints: vec![QuotaConstraint::RollingBudget {
            id: "daily".into(),
            window_ms: 86_400_000,
            unit: "requests".into(),
            limit_units: None,
            remaining_units: None,
            remaining_fraction: Some(0.0),
            reset_at_ms: Some(now_ms - 5_000),
            burn_pct_per_hr: None,
            eta_to_exhaust_ms: None,
            scopes_sharing_cap: vec![],
        }],
        health_signals: None,
        meta: None,
    };

    ingest_quota(
        &store,
        &caller,
        &[metered, slot_profile, unmetered, unknown_untracked, expired],
        &[],
    )
    .unwrap();

    let stored: Vec<QuotaProfile> = telemetry_store(&store)
        .unwrap()
        .table_query::<QuotaProfileRecord>(TableQuery::new().limit(100))
        .unwrap()
        .into_iter()
        .map(|r| r.into_profile().unwrap())
        .collect();
    let store_summary = json!({ "now_ms": now_ms });
    let bundle = build_slot_and_endpoint_rollups_with_profiles(&[], &store_summary, &stored, None);
    let by_key: BTreeMap<&str, &serde_json::Value> = bundle
        .quota_profile_rollups
        .iter()
        .map(|b| (b["bucket_key"].as_str().unwrap(), b))
        .collect();

    assert_eq!(by_key["alpha:user:pro"]["constraints"][0]["kind"], "rolling_budget");
    assert_eq!(by_key["alpha:user:pro"]["pool_kind"], "model");
    assert_eq!(by_key["alpha:user:pro"]["stale_after_ms"], DEFAULT_QUOTA_STALE_AFTER_MS);
    assert_eq!(by_key["alpha:user:pro"]["is_stale"], false);
    assert_eq!(by_key["alpha:user:pro"]["effective_remaining_fraction"], 0.62);
    assert_eq!(by_key["alpha:user:pro"]["errors_429_tracked"], true);
    assert_eq!(by_key["alpha:user:pro"]["user_quota_429_count_1h"], 0);
    assert_eq!(by_key["alpha:user:pro"]["user_quota_429_pct_1h"], 0.0);

    assert_eq!(by_key["slot:shared-1"]["constraints"][0]["kind"], "shared_pool_guardrail");
    assert_eq!(by_key["slot:shared-1"]["pool_kind"], "slot");
    assert_eq!(by_key["slot:shared-1"]["constraints"][0]["would_trigger"], true);
    assert_eq!(by_key["slot:shared-1"]["constraints"][0]["axes"][0]["proximity"], 1.2);
    assert_eq!(by_key["slot:shared-1"]["user_quota_429_count_1h"], 6);
    assert_eq!(bundle.slot_rollups.len(), 1);
    assert_eq!(bundle.slot_rollups[0]["slot_id"], "shared-1");
    assert_eq!(bundle.slot_rollups[0]["poolKind"], "slot");
    assert_eq!(bundle.slot_rollups[0]["staleAfterMs"], DEFAULT_QUOTA_STALE_AFTER_MS);
    assert_eq!(bundle.slot_rollups[0]["errors429Tracked"], true);
    assert_eq!(bundle.slot_rollups[0]["source_links"].as_array().unwrap().len(), 1);

    assert_eq!(by_key["alpha:user:free-tier"]["is_unmetered"], true);
    assert_eq!(by_key["alpha:user:free-tier"]["constraints"][0]["kind"], "unmetered");
    assert!(by_key["alpha:user:free-tier"]["effective_remaining_fraction"].is_null());

    assert_eq!(by_key["cli:opaque"]["constraints"].as_array().map(Vec::len), Some(0));
    assert_eq!(by_key["cli:opaque"]["stale_after_ms"], COARSE_QUOTA_STALE_AFTER_MS);
    assert_eq!(by_key["cli:opaque"]["is_stale"], true);
    assert!(by_key["cli:opaque"]["effective_remaining_fraction"].is_null());
    assert_eq!(by_key["cli:opaque"]["errors_429_tracked"], false);
    assert!(by_key["cli:opaque"]["user_quota_429_count_1h"].is_null());
    assert!(by_key["cli:opaque"]["user_quota_429_pct_1h"].is_null());

    assert_eq!(by_key["beta:daily"]["window_expired"], true);
    assert_eq!(by_key["beta:daily"]["is_stale"], true);
    assert!(by_key["beta:daily"]["effective_remaining_fraction"].is_null());
    assert_eq!(by_key["beta:daily"]["circuit_open_until_ms"], now_ms + 30_000);

    let m5 = by_key["slot:shared-1"]["metrics_5m"].as_array().expect("metrics_5m");
    assert_eq!(m5.len(), 3);
    assert_eq!(m5[1]["id"], "input_tps");
    assert_eq!(m5[1]["accountMine"], 20_000.0);
    assert_eq!(m5[1]["level"], 25_000.0);
    assert_eq!(m5[2]["id"], "uncached_input_tps");
    assert!(m5[2]["accountMine"].is_null());
    assert!(m5[2]["localMine"].is_null());
    assert!(m5[2]["shareUsage"].is_null());
    assert_eq!(by_key["cli:opaque"]["metrics_5m"].as_array().map(Vec::len), Some(0));

    // Normalization clamps out-of-range fraction/pct values cleanly (zero null-to-0 coercion).
    let clamped = project_quota_profile_rollups(
        &[QuotaProfile {
            bucket_key: "raw:over".into(),
            provider: "raw".into(),
            surface: String::new(),
            bucket_id: "over".into(),
            rollup_group: None,
            display_name: "Raw Over".into(),
            pool_kind: QuotaPoolKind::Model,
            sharing_scope: SharingScope::Isolated,
            stale_after_ms: 0,
            updated_ms: now_ms - 100,
            errors_429_tracked: true,
            circuit_open_until_ms: None,
            constraints: vec![QuotaConstraint::RollingBudget {
                id: "default".into(),
                window_ms: 3_600_000,
                unit: "req".into(),
                limit_units: None,
                remaining_units: None,
                remaining_fraction: Some(1.35),
                reset_at_ms: None,
                burn_pct_per_hr: None,
                eta_to_exhaust_ms: None,
                scopes_sharing_cap: vec![],
            }],
            health_signals: Some(PoolHealthSignals {
                user_quota_429_count_1h: Some(2),
                user_quota_429_pct_1h: Some(145.0),
                ..Default::default()
            }),
            meta: None,
        }],
        &json!({}),
        now_ms,
    );
    assert_eq!(clamped[0]["stale_after_ms"], DEFAULT_QUOTA_STALE_AFTER_MS);
    assert_eq!(clamped[0]["effective_remaining_fraction"], 1.0);
    assert_eq!(clamped[0]["user_quota_429_pct_1h"], 100.0);

    let log_path = tmp.path().join("telemetry.jsonl");
    let mut tel = Telemetry::open(&log_path).unwrap();
    tel.record_event(
        "trace.quota_cooldown",
        1,
        &json!({
            "model": "alpha/shared-1",
            "provider": "alpha",
            "bucket_key": "slot:shared-1",
            "constraint_kind": "shared_pool_guardrail",
            "pool_kind": "slot",
            "status": 429,
            "error_kind": "shared_guardrail",
            "cooldown_ms": 30_000,
            "errors_429_tracked": true,
            "errors_429": 1,
            "slot_id": "shared-1",
            "guardrail_triggered": true,
            "pre_dispatch": true,
        }),
    );
    tel.flush();
    let logged: serde_json::Value =
        serde_json::from_str(std::fs::read_to_string(&log_path).unwrap().trim()).unwrap();
    assert_eq!(logged["kind"], "trace.quota_cooldown");
    assert_eq!(logged["bucket_key"], "slot:shared-1");
    assert_eq!(logged["constraint_kind"], "shared_pool_guardrail");
    assert_eq!(logged["pool_kind"], "slot");
    assert_eq!(logged["errors_429_tracked"], true);
    assert_eq!(logged["errors_429"], 1);
    assert_eq!(logged["guardrail_triggered"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ui_starts_and_serves_immediately_on_legacy_unrolled_telemetry_db_then_converges() {
    use impromptu_store::CommitOp;
    use impromptu_telemetry::{
        rollup_backfill_pending_frontier, telemetry_store, UsageEventRecord,
    };
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let main_db = dir.path().join("store.db");
    let main_store = impromptu_store::open_store_path(&main_db).unwrap();
    let now_ms = epoch_now_ms();
    let day_ms = 86_400_000i64;
    let hour_ms = 3_600_000i64;
    let caller = human_caller();

    // Seed 2,400 legacy pre-rollup `usage_events` directly (no `usage_rollup_{1m,1h,1d}` rows, no
    // backfill cursor) across today (within 24h) and 6 days ago (within 7d/30d).
    {
        let tdb = telemetry_store(&main_store).unwrap();
        tdb.ensure_record_table::<UsageEventRecord>().unwrap();
        let mut ops = Vec::with_capacity(250);
        for i in 0..2_400i64 {
            let ts_ms = if i < 1_200 {
                now_ms - 2 * hour_ms - (i % 120) * 60_000
            } else {
                now_ms - 6 * day_ms - (i % 180) * 60_000
            };
            let ev = UsageEvent {
                event_id: format!("legacy-boot-{i:04}"),
                ts_ms,
                provenance: ObservationProvenance {
                    source_kind: SourceKind::LiveTurn,
                    source_id: "impromptu".into(),
                    precedence: SourceKind::LiveTurn.default_precedence(),
                    agent_id: format!("worker-{}", i % 8),
                    role: Some("worker".into()),
                    host: "local".into(),
                    ..Default::default()
                },
                target: ModelTargetRef {
                    provider: "provider-a".into(),
                    endpoint: "api-v1".into(),
                    model: "alpha-pro".into(),
                    bucket_key: "primary:bucket-low".into(),
                    ..Default::default()
                },
                tokens: Some(TokenUsage {
                    input_uncached: Some(100),
                    output_visible: Some(25),
                    ..Default::default()
                }),
                outcome: CallOutcome {
                    http_attempts: 1,
                    completed_turns: 1,
                    requests_429_tracked: 1,
                    latency_ms: Some(50),
                    ..Default::default()
                },
                ..Default::default()
            };
            let rec = UsageEventRecord::from_event(&ev).unwrap();
            ops.push(CommitOp::table_put::<UsageEventRecord>(&caller.principal, &rec, true).unwrap());
            if ops.len() == 250 {
                tdb.commit_as(&caller, &[], &ops).unwrap();
                ops.clear();
            }
        }
        if !ops.is_empty() {
            tdb.commit_as(&caller, &[], &ops).unwrap();
        }
    }
    assert!(rollup_backfill_pending_frontier(&main_store).unwrap().is_some());

    let boot_t0 = Instant::now();
    let mut cfg = ServerConfig::new(&main_db);
    cfg.port = 0;
    cfg.poll_ms = 20;
    let srv = start_server(cfg).await.expect("start_server on legacy telemetry.db");
    let u = Ui::from_parts(dir, main_db.clone(), main_store.clone(), srv);

    // `/api/state` and `/api/usage/summary` respond immediately with HTTP 200 without blocking on backfill.
    let initial_state = u.req("GET", "/api/state", None, 200).await;
    assert!(
        boot_t0.elapsed() < Duration::from_secs(5),
        "startup + first GET /api/state took {:?}",
        boot_t0.elapsed()
    );
    assert!(initial_state["usage_summary"].is_object());
    let _ = u.req("GET", "/api/usage/summary?window=30d", None, 200).await;

    // Background `spawn_rollup_backfill` converges all 3 tiers and invalidates read caches so
    // `/api/usage/summary`, `/api/usage/series`, and `/api/state` serve complete exact totals.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if rollup_backfill_pending_frontier(&main_store).unwrap().is_none() {
            let q_all = u.req("GET", "/api/usage/summary?window=all", None, 200).await;
            if q_all["partial_data"] == json!(false)
                && q_all["usage_summary"]["requests"] == json!(2_400)
            {
                assert_eq!(q_all["usage_summary"]["total_tokens"], json!(2_400 * 125));
                assert!(
                    q_all["summary"]["warnings"]
                        .as_array()
                        .is_none_or(Vec::is_empty),
                    "unexpected warnings: {}",
                    q_all["summary"]["warnings"]
                );
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "background rollup backfill did not converge before timeout"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let q30 = u.req("GET", "/api/usage/summary?window=30d", None, 200).await;
    assert_eq!(q30["usage_summary"]["requests"], json!(2_400));
    assert_eq!(q30["usage_summary"]["total_tokens"], json!(2_400 * 125));
    assert!(q30["summary"]["warnings"]
        .as_array()
        .is_none_or(|ws| !ws.iter().any(|w| w.as_str().unwrap_or_default().contains("backfilling"))));

    let q24 = u.req("GET", "/api/usage/summary?window=24h", None, 200).await;
    assert_eq!(q24["partial_data"], json!(false));
    assert_eq!(q24["usage_summary"]["requests"], json!(1_200));
    assert_eq!(q24["usage_summary"]["total_tokens"], json!(1_200 * 125));

    let s7 = u.req("GET", "/api/usage/series?window=7d", None, 200).await;
    assert_eq!(s7["partial_data"], json!(false));
    assert_eq!(s7["usage_summary"]["requests"], json!(2_400));

    let st_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let st = u.req("GET", "/api/state", None, 200).await;
        if st["usage_summary"]["requests"] == json!(1_200)
            && st["usage_summary"]["total_tokens"] == json!(1_200 * 125)
        {
            assert_eq!(st["usage_summary"]["partial_data"], json!(false));
            break;
        }
        assert!(
            Instant::now() < st_deadline,
            "/api/state usage_summary remained stale after backfill completed"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn virtual_pool_agents_attributed_in_quota_summary_and_usage_series() {
    let dir = tempfile::tempdir().unwrap();
    let main_db = dir.path().join("store.db");
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[models]
default = "pool-worker"

[[models.virtual]]
id = "pool-worker"
candidates = ["pool-a-high", "pool-b-high"]
sticky = "branch_sticky"
sharded = false

[[models.virtual]]
id = "pool-with-dead"
candidates = ["pool-dead-high", "pool-b-high"]
sticky = "branch_sticky"
sharded = false
"#,
    )
    .unwrap();

    let main_store = impromptu_store::open_store_path(&main_db).unwrap();
    let caller = human_caller();
    let now_ms = epoch_now_ms();
    ensure_model_tables(&main_store).unwrap();
    ensure_usage_events_tables(&main_store).unwrap();

    for sid in ["pool-a", "pool-b", "pool-dead"] {
        put_profile(
            &main_store,
            &caller,
            TestRollingProfile {
                bucket_key: format!("slot:{sid}"),
                provider: "prov".into(),
                surface: "prod".into(),
                bucket_id: sid.into(),
                display_name: format!("Slot {sid}"),
                pool_kind: QuotaPoolKind::Slot,
                sharing_scope: SharingScope::SharedPool,
                updated_ms: now_ms,
                meta: Some(json!({ "slotId": sid })),
                ..Default::default()
            },
        );
    }
    let models = vec![
        model_from_json(&json!({
            "id": "pool-a-high", "provider": "prov", "status": "live", "available": true,
            "meta": { "slot_id": "pool-a", "effective_bucket_keys": ["slot:pool-a"] }
        }))
        .unwrap(),
        model_from_json(&json!({
            "id": "pool-b-high", "provider": "prov", "status": "live", "available": true,
            "meta": { "slot_id": "pool-b", "effective_bucket_keys": ["slot:pool-b"] }
        }))
        .unwrap(),
        model_from_json(&json!({
            "id": "pool-dead-high", "provider": "prov", "status": "unavailable", "available": false,
            "meta": { "slot_id": "pool-dead", "effective_bucket_keys": ["slot:pool-dead"] }
        }))
        .unwrap(),
    ];
    upsert_models_for_provider(&main_store, &caller, "prov", &models, now_ms).unwrap();

    let put_actor = |id: &str, extra_tags: &[&str], spec: Value, meta: Value| {
        let mut tags = vec!["actor".to_string(), "agent".to_string()];
        tags.extend(extra_tags.iter().map(|t| (*t).to_string()));
        main_store
            .node_put(
                &caller,
                impromptu_store::NodePutReq {
                    id: Some(format!("agent:{id}")),
                    tags,
                    body: serde_json::to_value(impromptu_swarm::ActorBody {
                        endpoints: vec![format!("proc://{id}")],
                        spec,
                        meta,
                        heartbeat_ms: Some(now_ms - 1_000),
                    })
                    .unwrap(),
                    expected_version: None,
                },
            )
            .unwrap();
    };
    // 1. Working pool-worker with recent same-store turn on pool-b-high -> slot:pool-b.
    put_actor(
        "pw-live-b",
        &["role:worker", "ephemeral", "pool:worker", "model:pool-worker"],
        json!({"model": "pool-worker"}),
        json!({"active_turn": true}),
    );
    // 2. Idle pool-worker before first turn (only foreign transcript on pool-b) -> falls back to
    //    ordered_candidates_for_scope first candidate (pool-a-high -> slot:pool-a).
    put_actor(
        "pw-fresh-a",
        &["role:worker", "ephemeral", "pool:worker", "model:pool-worker"],
        json!({"model": "pool-worker"}),
        json!({"active_turn": false}),
    );
    // 3. Working agent configured as `default` (-> pool-worker) before first turn -> slot:pool-a.
    put_actor(
        "pw-default-a",
        &["role:worker", "ephemeral", "pool:worker"],
        json!({"model": "default"}),
        json!({"active_turn": true}),
    );
    // 4. Idle agent on pool-with-dead skips unavailable pool-dead-high -> slot:pool-b.
    put_actor(
        "pw-skip-dead",
        &["role:worker", "ephemeral", "pool:worker"],
        json!({"model": "pool-with-dead"}),
        json!({"active_turn": false}),
    );
    // 5. Retired pool-worker -> excluded.
    put_actor(
        "pw-retired",
        &["role:worker", "ephemeral", "pool:worker", "retired", "offline", "model:pool-worker"],
        json!({"model": "pool-worker"}),
        json!({"retired": true}),
    );

    let mk_ev = |id: &str, agent: &str, model: &str, kind: SourceKind, src: &str, ts: i64| {
        UsageEvent {
            event_id: id.into(),
            ts_ms: ts,
            provenance: ObservationProvenance {
                source_kind: kind,
                source_id: src.into(),
                precedence: kind.default_precedence(),
                agent_id: agent.into(),
                ..Default::default()
            },
            target: ModelTargetRef {
                provider: "prov".into(),
                endpoint: "prov:prod".into(),
                bucket_key: format!("slot:{}", model.trim_end_matches("-high")),
                model: model.into(),
                ..Default::default()
            },
            tokens: Some(TokenUsage { input_uncached: Some(50), output_visible: Some(10), ..Default::default() }),
            outcome: CallOutcome { http_attempts: 1, completed_turns: 1, ..Default::default() },
            ..Default::default()
        }
    };
    ingest_usage(
        &main_store,
        &caller,
        &[
            mk_ev("e1", "pw-live-b", "pool-a-high", SourceKind::LiveTurn, "impromptu", now_ms - 120_000),
            mk_ev("e2", "pw-live-b", "pool-b-high", SourceKind::LiveTurn, "impromptu", now_ms - 30_000),
            mk_ev("e3", "pw-fresh-a", "pool-b-high", SourceKind::HarnessTranscript, "external_cli", now_ms - 10_000),
        ],
    )
    .unwrap();

    let mut cfg = ServerConfig::new(&main_db).with_config_path(&cfg_path);
    cfg.port = 0;
    cfg.stale_after_secs = 120;
    let srv = start_server(cfg).await.unwrap();
    let u = Ui::from_parts(dir, main_db, main_store, srv);

    let qsum = u.req("GET", "/api/quota/summary", None, 200).await;
    let series = u.req("GET", "/api/usage/series?window=24h", None, 200).await;
    let state = u.req("GET", "/api/state", None, 200).await;
    for (label, payload) in [("quota/summary", &qsum), ("usage/series", &series), ("state", &state)] {
        let find = |key: &str| {
            payload["quota_profiles"]
                .as_array()
                .unwrap_or_else(|| panic!("{label} missing quota_profiles"))
                .iter()
                .find(|p| p["bucket_key"] == key)
                .unwrap_or_else(|| panic!("{label} missing {key}"))
        };
        let a = find("slot:pool-a");
        assert_eq!((a["assigned_agents"].as_u64(), a["active_agents"].as_u64(), a["working_agents"].as_u64()), (Some(2), Some(2), Some(1)), "{label} slot:pool-a: {a}");
        let b = find("slot:pool-b");
        assert_eq!((b["assigned_agents"].as_u64(), b["active_agents"].as_u64(), b["working_agents"].as_u64()), (Some(2), Some(2), Some(1)), "{label} slot:pool-b: {b}");
        let dead = find("slot:pool-dead");
        assert_eq!((dead["assigned_agents"].as_u64(), dead["active_agents"].as_u64(), dead["working_agents"].as_u64()), (Some(0), Some(0), Some(0)), "{label} slot:pool-dead: {dead}");
    }
}

#[tokio::test]
async fn usage_summary_cursor_watermark_and_subsecond_seeded_query() {
    use impromptu_store::CommitOp;
    use impromptu_telemetry::{ensure_usage_cursor_table, UsageSourceCursor};
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let main_db = dir.path().join("store.db");
    let main_store = impromptu_store::open_store_path(&main_db).unwrap();
    let caller = human_caller();
    let now_ms = epoch_now_ms();
    ensure_usage_events_tables(&main_store).unwrap();
    ensure_usage_cursor_table(&main_store).unwrap();

    // Seed 600 cursors (> default 500-row TableQuery cap) with the newest cursor at the tail key,
    // plus an even newer internal rollup-backfill cursor that must be ignored.
    let tel = telemetry_store(&main_store).unwrap();
    let mut ops = Vec::with_capacity(601);
    for i in 0..600 {
        let cur = UsageSourceCursor {
            key: format!("cur-{i:04}"),
            source_id: "managed_session".into(),
            max_ts_ms: now_ms - 600_000 + i * 1_000,
            ..Default::default()
        };
        ops.push(CommitOp::table_put(&caller.principal, &cur, true).unwrap());
    }
    ops.push(
        CommitOp::table_put(
            &caller.principal,
            &UsageSourceCursor {
                key: "__system:usage_rollup_backfill_v1".into(),
                source_id: "__internal_rollup_backfill".into(),
                max_ts_ms: now_ms + 999_999,
                ..Default::default()
            },
            true,
        )
        .unwrap(),
    );
    tel.commit(&[], &ops).unwrap();

    let events: Vec<UsageEvent> = (0..250)
        .map(|i| UsageEvent {
            event_id: format!("ev-{i:04}"),
            ts_ms: now_ms - 60_000 - (i % 50) * 1_000,
            provenance: ObservationProvenance {
                source_kind: SourceKind::LiveTurn,
                source_id: "impromptu".into(),
                precedence: SourceKind::LiveTurn.default_precedence(),
                agent_id: format!("worker-{}", i % 10),
                ..Default::default()
            },
            target: ModelTargetRef {
                provider: "prov".into(),
                endpoint: "prov:prod".into(),
                bucket_key: "prov:prod:shared".into(),
                model: "pool-a-high".into(),
                ..Default::default()
            },
            tokens: Some(TokenUsage { input_uncached: Some(100), output_visible: Some(25), ..Default::default() }),
            outcome: CallOutcome { http_attempts: 1, completed_turns: 1, ..Default::default() },
            ..Default::default()
        })
        .collect();
    ingest_usage(&main_store, &caller, &events).unwrap();

    let mut cfg = ServerConfig::new(&main_db);
    cfg.port = 0;
    let srv = start_server(cfg).await.unwrap();
    let u = Ui::from_parts(dir, main_db, main_store, srv);

    let t0 = Instant::now();
    let res = u.req("GET", "/api/usage/summary?window=1h", None, 200).await;
    let elapsed = t0.elapsed();
    assert_eq!(res["usage_summary"]["requests"], json!(250));
    assert_eq!(res["source_cursor_watermark"], json!(now_ms - 1_000));
    assert!(elapsed < Duration::from_secs(2), "/api/usage/summary took {elapsed:?}");
}
