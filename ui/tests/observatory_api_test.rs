use crate::common::*;
use impromptu_models::{
    append_quota_sample, ensure_model_tables, model_from_json, upsert_models_for_provider,
    upsert_quota_bucket, ModelMeta, QuotaBucket, QuotaSample,
};
use impromptu_telemetry::{
    append_usage_batch, ensure_usage_tables, query_usage_window, UsageQuery, UsageRecord,
};
use impromptu_store::{epoch_now_ms, human_caller, Store};
use impromptu_tape::{traces_db_path_for_store, TraceDb};
use impromptu_ui::usage_backfill::backfill_usage_to_store;
use impromptu_ui::{start_server, ServerConfig};
use serde_json::json;

fn seed_model_and_bucket(store: &Store, now_ms: i64) {
    ensure_model_tables(store).unwrap();
    let caller = human_caller();
    upsert_quota_bucket(
        store,
        &caller,
        QuotaBucket {
            bucket_key: "primary:bucket-low".into(),
            provider: "provider-a".into(),
            surface: "api-v1".into(),
            rollup_group: None,
            bucket_id: "bucket-low".into(),
            display_name: "Low Bucket".into(),
            sharing_scope: "shared".into(),
            capacity: Some(1_000_000.0),
            capacity_unit: Some("units".into()),
            window: Some("20h".into()),
            no_limit: false,
            remaining_fraction: Some(0.04),
            remaining_units_est: Some(40_000.0),
            reset_time_ms: Some(now_ms + 3_600_000),
            burn_pct_per_hr: Some(18.5),
            delta_pct: Some(-4.2),
            meta: json!({
                "tier": "pro",
                "source_links": [
                    { "label": "Bucket Monitor", "kind": "monitoring", "url": "https://example.invalid/mon/bucket", "surface": "api-v1" }
                ]
            }),
            updated_ms: now_ms,
        },
    )
    .unwrap();

    upsert_quota_bucket(
        store,
        &caller,
        QuotaBucket {
            bucket_key: "primary:bucket-healthy".into(),
            provider: "provider-a".into(),
            surface: "api-v1".into(),
            rollup_group: None,
            bucket_id: "bucket-healthy".into(),
            display_name: "Healthy Bucket".into(),
            sharing_scope: "isolated".into(),
            capacity: Some(5_000.0),
            capacity_unit: Some("requests".into()),
            window: Some("20h".into()),
            no_limit: false,
            remaining_fraction: Some(0.92),
            remaining_units_est: Some(4_600.0),
            reset_time_ms: Some(now_ms + 7_200_000),
            burn_pct_per_hr: Some(1.2),
            delta_pct: Some(-0.5),
            meta: json!({"tier": "flash"}),
            updated_ms: now_ms,
        },
    )
    .unwrap();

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

    append_quota_sample(
        store,
        &caller,
        QuotaSample {
            id: format!("primary:bucket-low:{}", now_ms - 600_000),
            bucket_key: "primary:bucket-low".into(),
            ts_ms: now_ms - 600_000,
            remaining_fraction: Some(0.10),
            tokens_in: 1200,
            tokens_cached: 800,
            tokens_out: 300,
            tokens_thought: 150,
            requests: 1,
            errors_429: 0,
            latency_p50_ms: Some(420.0),
        },
        now_ms,
    )
    .unwrap();
    append_quota_sample(
        store,
        &caller,
        QuotaSample {
            id: format!("primary:bucket-low:{now_ms}"),
            bucket_key: "primary:bucket-low".into(),
            ts_ms: now_ms,
            remaining_fraction: Some(0.04),
            tokens_in: 1700,
            tokens_cached: 900,
            tokens_out: 500,
            tokens_thought: 200,
            requests: 2,
            errors_429: 1,
            latency_p50_ms: Some(650.0),
        },
        now_ms,
    )
    .unwrap();
}

fn seed_usage(store: &Store, now_ms: i64) {
    ensure_usage_tables(store).unwrap();
    append_usage_batch(
        store,
        &human_caller(),
        &[
            UsageRecord {
                id: "obs-u1".into(),
                ts_ms: now_ms - 120_000,
                agent_id: "worker1".into(),
                provider: "provider-a".into(),
                endpoint: "api-v1".into(),
                bucket_key: "primary:bucket-low".into(),
                model: "alpha-pro".into(),
                requests: 1,
                tokens_in: 1200,
                tokens_cached: 800,
                tokens_out: 300,
                tokens_thought: 150,
                latency_ms: Some(420),
                source: "live".into(),
                ..Default::default()
            },
            UsageRecord {
                id: "obs-u2".into(),
                ts_ms: now_ms - 90_000,
                agent_id: "worker1".into(),
                provider: "provider-a".into(),
                endpoint: "api-v1".into(),
                bucket_key: "primary:bucket-low".into(),
                model: "alpha-pro".into(),
                requests: 1,
                latency_ms: Some(950),
                http_status: Some(429),
                errors_429: 1,
                source: "live".into(),
                ..Default::default()
            },
            UsageRecord {
                id: "obs-u3".into(),
                ts_ms: now_ms - 60_000,
                agent_id: "worker2".into(),
                provider: "provider-b".into(),
                endpoint: "api-v2".into(),
                bucket_key: "primary:bucket-healthy".into(),
                model: "alpha-flash".into(),
                requests: 1,
                tokens_in: 500,
                tokens_cached: 100,
                tokens_out: 200,
                tokens_thought: 50,
                latency_ms: Some(180),
                source: "live".into(),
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
    assert!(empty_state["quota_buckets"].is_array());
    assert!(empty_state["switch_plan"].is_array());
    assert_eq!(empty_state["usage_summary"]["requests"], 0);

    let now_ms = epoch_now_ms();
    seed_model_and_bucket(&u.store, now_ms);
    seed_model_and_bucket(&extra_store, now_ms);
    seed_usage(&u.store, now_ms);
    // Write an un-backfilled TraceDb entry and prove /api/state, /api/models, /api/quota/history do NOT scan traces.db.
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

    // 1. /api/state and /api/models include quota_buckets, switch_plan, usage_summary.
    let state = u.req("GET", "/api/state", None, 200).await;
    let buckets = state["quota_buckets"].as_array().unwrap();
    assert_eq!(buckets.len(), 2);
    let low_b = buckets.iter().find(|b| b["bucket_key"] == "primary:bucket-low").unwrap();
    assert_eq!(low_b["active_agents_count"], 1);
    assert_eq!(low_b["remaining_pct"], 4.0);
    assert_eq!(low_b["used_pct"], 96.0);
    assert_eq!(low_b["used_units_est"], 960_000.0);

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
    assert!(low_b["eta_exhaust_ms"].as_i64().is_some_and(|v| v > 700_000 && v < 850_000));

    let models_res = u.req("GET", "/api/models", None, 200).await;
    assert_eq!(models_res["quota_buckets"].as_array().unwrap().len(), 2);
    assert_eq!(models_res["switch_plan"].as_array().unwrap().len(), 1);
    assert_eq!(models_res["usage_summary"]["requests"], 3);
    assert!(
        models_res["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == "alpha-pro" && m["source_links"].as_array().is_some_and(|a| a.len() == 2)),
        "expected source_links on alpha-pro model: {}",
        models_res["models"]
    );
    assert!(
        models_res["mine_usage_summary"]["source_links"]
            .as_array()
            .is_some_and(|a| a.len() >= 2),
        "expected source_links on mine_usage_summary: {}",
        models_res["mine_usage_summary"]
    );

    // Federated state also includes observatory fields.
    let fed = u.req("GET", "/api/state?stores=all", None, 200).await;
    assert_eq!(fed["quota_buckets"].as_array().unwrap().len(), 2);
    assert!(fed["usage_summary"]["requests"].as_u64().unwrap() >= 3);

    // 2. POST /api/models/probe is removed (404); /api/models/refresh emits models.refresh.
    u.req("POST", "/api/models/probe", None, 404).await;
    let ref_res = u.req("POST", "/api/models/refresh", None, 202).await;
    assert_eq!(ref_res["ok"], true);
    assert_eq!(ref_res["event"]["kind"], "models.refresh");

    // 3. GET /api/quota/history validates windows (incl. window=all, 20h, bucket/endpoint), agent filter, and by_agent_series.
    u.req("GET", "/api/quota/history?window=2h", None, 400).await;
    let hist_bucket =
        u.req("GET", "/api/quota/history?window=1h&bucket=primary:bucket-low", None, 200).await;
    assert_eq!(hist_bucket["ok"], true);
    assert_eq!(hist_bucket["window"], "1h");
    assert_eq!(hist_bucket["quota_buckets"].as_array().unwrap().len(), 1);
    assert!(
        hist_bucket["quota_buckets"][0]["meta"]["source_links"]
            .as_array()
            .is_some_and(|a| a.len() == 1),
        "expected bucket meta.source_links in /api/quota/history: {}",
        hist_bucket["quota_buckets"][0]
    );
    assert_eq!(hist_bucket["samples"].as_array().unwrap().len(), 2);
    assert_eq!(hist_bucket["usage_summary"]["requests"], 2);
    assert_eq!(hist_bucket["usage_summary"]["errors_429"], 1);

    let hist = u.req("GET", "/api/quota/history?window=1h", None, 200).await;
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

    // Fallback burn_pct_per_hr + eta_exhaust_ms computed from quota_samples when omitted on QuotaBucket.
    upsert_quota_bucket(
        &u.store,
        &human_caller(),
        QuotaBucket {
            bucket_key: "primary:bucket-derived".into(),
            provider: "provider-a".into(),
            surface: "api-v1".into(),
            rollup_group: None,
            bucket_id: "bucket-derived".into(),
            display_name: "Derived Burn Bucket".into(),
            sharing_scope: "shared".into(),
            capacity: Some(10_000.0),
            capacity_unit: Some("requests".into()),
            window: Some("20h".into()),
            no_limit: false,
            remaining_fraction: Some(0.60),
            remaining_units_est: Some(6_000.0),
            reset_time_ms: Some(now_ms + 7_200_000),
            burn_pct_per_hr: None,
            delta_pct: None,
            meta: json!({}),
            updated_ms: now_ms,
        },
    )
    .unwrap();
    append_quota_sample(
        &u.store,
        &human_caller(),
        QuotaSample {
            id: format!("primary:bucket-derived:{}", now_ms - 1_800_000),
            bucket_key: "primary:bucket-derived".into(),
            ts_ms: now_ms - 1_800_000,
            remaining_fraction: Some(0.80),
            ..Default::default()
        },
        now_ms,
    )
    .unwrap();
    append_quota_sample(
        &u.store,
        &human_caller(),
        QuotaSample {
            id: format!("primary:bucket-derived:{now_ms}"),
            bucket_key: "primary:bucket-derived".into(),
            ts_ms: now_ms,
            remaining_fraction: Some(0.60),
            ..Default::default()
        },
        now_ms,
    )
    .unwrap();
    let derived_state = u.req("GET", "/api/state", None, 200).await;
    let derived_b = derived_state["quota_buckets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["bucket_key"] == "primary:bucket-derived")
        .unwrap();
    assert_eq!(derived_b["burn_pct_per_hr"], 40.0);
    assert_eq!(derived_b["eta_exhaust_ms"], 5_400_000);

    // Negative stored burn_pct_per_hr normalizes to positive consumption + populates eta_exhaust_ms.
    upsert_quota_bucket(
        &u.store,
        &human_caller(),
        QuotaBucket {
            bucket_key: "primary:bucket-neg".into(),
            provider: "provider-a".into(),
            surface: "api-v1".into(),
            rollup_group: None,
            bucket_id: "bucket-neg".into(),
            display_name: "Neg Burn Bucket".into(),
            sharing_scope: "shared".into(),
            capacity: Some(10_000.0),
            capacity_unit: Some("requests".into()),
            window: Some("20h".into()),
            no_limit: false,
            remaining_fraction: Some(0.50),
            remaining_units_est: Some(5_000.0),
            reset_time_ms: Some(now_ms + 36_000_000),
            burn_pct_per_hr: Some(-10.0),
            delta_pct: None,
            meta: json!({}),
            updated_ms: now_ms,
        },
    )
    .unwrap();
    let neg_state = u.req("GET", "/api/state", None, 200).await;
    let neg_b = neg_state["quota_buckets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["bucket_key"] == "primary:bucket-neg")
        .unwrap();
    assert_eq!(neg_b["burn_pct_per_hr"], 10.0);
    assert_eq!(neg_b["eta_exhaust_ms"], 18_000_000);

    // Seed 10 more agents (>10 total) to test by_agent_series Top-10 + "Others", window=all, 20h, endpoint, and agent filter.
    {
        let fleet: Vec<UsageRecord> = (1..=10)
            .map(|i| UsageRecord {
                id: format!("fleet-{i:02}"),
                ts_ms: now_ms - 30_000,
                agent_id: format!("fleet-{i:02}"),
                provider: "provider-b".into(),
                endpoint: "api-v2".into(),
                bucket_key: "primary:bucket-healthy".into(),
                model: "alpha-flash".into(),
                requests: 1,
                tokens_in: (15 - i) * 100,
                tokens_cached: 100,
                tokens_out: 50,
                tokens_thought: 10,
                latency_ms: Some(120),
                source: "live".into(),
                ..Default::default()
            })
            .collect();
        append_usage_batch(&u.store, &human_caller(), &fleet).unwrap();
    }
    let hist_20h_ep = u
        .req("GET", "/api/quota/history?window=20h&endpoint=api-v1", None, 200)
        .await;
    assert_eq!(hist_20h_ep["window"], "20h");
    assert_eq!(hist_20h_ep["endpoint"], "api-v1");
    assert_eq!(hist_20h_ep["usage_summary"]["requests"], 2);
    assert_eq!(hist_20h_ep["usage_summary"]["errors_429"], 1);
    let hist_all = u.req("GET", "/api/quota/history?window=all", None, 200).await;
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

    let hist_agent = u.req("GET", "/api/quota/history?window=all&agent=worker1", None, 200).await;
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

    // 5. Separated presets and layouts (agents.tmux, models.tmux, usage.tmux, default.tmux 7 windows).
    let wins_list = u.req("GET", "/api/windows?include_presets=true", None, 200).await;
    let pw = wins_list["windows"].as_array().unwrap();
    assert!(pw.iter().any(|w| w["id"] == "preset:agents"));
    assert!(pw.iter().any(|w| w["id"] == "preset:models"));
    assert!(pw.iter().any(|w| w["id"] == "preset:usage"));

    let act_agents =
        u.req("POST", "/api/windows/activate", Some(r#"{"id":"preset:agents"}"#), 200).await;
    let a_panes = serde_json::to_string(&act_agents["state"]["sessions"][0]["windows"][0]).unwrap();
    assert!(
        a_panes.contains("agent-manager")
            && a_panes.contains("agent-detail")
            && !a_panes.contains("trajectory")
            && !a_panes.contains("quota-summary")
            && !a_panes.contains("\"models\"")
    );

    let act_models = u.req("POST", "/api/tmux/layout", Some(r#"{"id":"models"}"#), 200).await;
    let m_wins = act_models["state"]["sessions"][0]["windows"].as_array().unwrap();
    assert_eq!(m_wins.len(), 1);
    assert_eq!(m_wins[0]["name"], "Models");
    let m0 = serde_json::to_string(&m_wins[0]).unwrap();
    assert!(
        m0.contains("\"models\"")
            && !m0.contains("\"model-detail\"")
            && !m0.contains("\"model-usage\"")
            && !m0.contains("quota-plots")
            && !m0.contains("quota-summary")
    );

    // Split Usage & Quota Explorer preset (preset:usage).
    let act_usage_lay = u.req("POST", "/api/tmux/layout", Some(r#"{"id":"usage"}"#), 200).await;
    let u_wins = act_usage_lay["state"]["sessions"][0]["windows"].as_array().unwrap();
    assert_eq!(u_wins.len(), 1);
    assert!(serde_json::to_string(&u_wins[0]).unwrap().contains("\"usage-quota\""));
    let _act_usage_win = u.req("POST", "/api/windows/activate", Some(r#"{"id":"preset:usage"}"#), 200).await;

    let act_def = u.req("POST", "/api/tmux/layout", Some(r#"{"id":"default"}"#), 200).await;
    let d_wins = act_def["state"]["sessions"][0]["windows"].as_array().unwrap();
    assert_eq!(d_wins.len(), 7);
    assert_eq!(d_wins[3]["name"], "Agents");
    assert_eq!(d_wins[4]["name"], "Models");
    assert_eq!(d_wins[5]["name"], "Channels");
    assert_eq!(d_wins[6]["name"], "Usage");
    let d_agents = serde_json::to_string(&d_wins[3]).unwrap();
    assert!(d_agents.contains("agent-manager") && !d_agents.contains("\"models\""));
    let d_models = serde_json::to_string(&d_wins[4]).unwrap();
    assert!(
        d_models.contains("\"models\"")
            && !d_models.contains("\"model-detail\"")
            && !d_models.contains("\"model-usage\"")
    );

    // 6. Strict store scoping + watermarked backfill: external usage_store.json, non-store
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
            let tdb_rows = TraceDb::open(traces_db_path_for_store(db_path))
                .unwrap()
                .since_seq(0, None, 100)
                .unwrap()
                .into_iter()
                .map(|r| {
                    (
                        r.seq as u64,
                        impromptu_ui::trace_rpc::TraceEntry {
                            seq: r.seq,
                            agent_id: r.agent_id,
                            turn: r.turn,
                            step: r.step,
                            kind: r.kind,
                            payload: r.payload,
                            created_at: r.created_at,
                        },
                    )
                })
                .collect::<Vec<_>>();
            let written = backfill_usage_to_store(store, db_path, &tdb_rows).unwrap();
            assert_eq!(written, 4);
            // Re-running watermarked backfill with same inputs is a no-op (zero duplicates).
            let second = backfill_usage_to_store(store, db_path, &tdb_rows).unwrap();
            assert_eq!(second, 0);
            assert_eq!(query_usage_window(store, &UsageQuery::default()).unwrap().len(), 4);
        },
        with_tape_plugin,
    )
    .await;
    let hist_scoped = u_scoped.req("GET", "/api/quota/history?window=1h", None, 200).await;
    let per_agent = hist_scoped["usage_summary"]["per_agent"].as_object().unwrap();
    assert_eq!(per_agent["worker1"]["requests"], 2);
    assert_eq!(per_agent["worker2"]["requests"], 1);
    assert_eq!(per_agent["worker-traj"]["requests"], 1);
    assert_eq!(per_agent["worker-traj"]["tokens_in"], 400);
    assert!(!per_agent.contains_key("ext"));
    assert!(!per_agent.contains_key("ext13"));
    assert!(!per_agent.contains_key("unregistered-worker"));
    u_scoped.end().await;

    // 7. Live step.done row + matching TraceDb/telemetry/trajectory entry must NOT double-count,
    //    and corrupt cursor JSON falls back gracefully while still deduplicating against Store.
    let dir7 = tempfile::tempdir().unwrap();
    let db7 = dir7.path().join("dedup_live.db");
    let st7 = impromptu_store::open_store_path(&db7).unwrap();
    ensure_usage_tables(&st7).unwrap();
    upsert_agent(&st7, "w-live", "worker", None, Some(json!({"model": "alpha-pro"})), None);
    let live_ts = epoch_now_ms();
    impromptu_telemetry::append_usage_record(
        &st7,
        &human_caller(),
        UsageRecord {
            ts_ms: live_ts,
            agent_id: "w-live".into(),
            provider: "provider-a".into(),
            endpoint: "api-v1".into(),
            bucket_key: "primary:bucket-low".into(),
            model: "alpha-pro".into(),
            requests: 1,
            tokens_in: 1200,
            tokens_cached: 800,
            tokens_out: 300,
            source: "live".into(),
            ..Default::default()
        },
    )
    .unwrap();
    std::fs::write(
        dir7.path().join("telemetry.jsonl"),
        format!(
            "{}\n",
            json!({"kind": "step.done", "agent": "w-live", "model": "alpha-pro", "ts_ms": live_ts, "tokens_in": 1200, "tokens_out": 300})
        ),
    )
    .unwrap();
    let tdb7 = TraceDb::open(traces_db_path_for_store(&db7)).unwrap();
    tdb7.append(
        "w-live",
        1,
        1,
        "step.done",
        json!({"model": "alpha-pro", "tokens_in": 1200, "tokens_out": 300}),
    )
    .unwrap();
    let rows7 = tdb7
        .since_seq(0, None, 10)
        .unwrap()
        .into_iter()
        .map(|r| {
            (
                r.seq as u64,
                impromptu_ui::trace_rpc::TraceEntry {
                    seq: r.seq,
                    agent_id: r.agent_id,
                    turn: r.turn,
                    step: r.step,
                    kind: r.kind,
                    payload: r.payload,
                    created_at: live_ts,
                },
            )
        })
        .collect::<Vec<_>>();
    // Corrupt cursor file should recover without crashing and still dedup against live row.
    std::fs::write(dir7.path().join(".dedup_live.usage_backfill_cursor.json"), b"{corrupt").unwrap();
    let added7 = backfill_usage_to_store(&st7, &db7, &rows7).unwrap();
    assert_eq!(added7, 0);
    assert_eq!(query_usage_window(&st7, &UsageQuery::default()).unwrap().len(), 1);
}

#[tokio::test]
async fn quota_history_all_downsamples_and_bounds_payload() {
    fn seed_dense_history(store: &Store, now_ms: i64) {
        let caller = human_caller();
        impromptu_models::ensure_quota_tables(store).unwrap();
        ensure_usage_tables(store).unwrap();
        for b in 0..15 {
            let bkey = format!("cloud_a:prod:pool-{b:02}");
            upsert_quota_bucket(
                store,
                &caller,
                QuotaBucket {
                    bucket_key: bkey.clone(),
                    provider: "cloud_a".into(),
                    surface: "cloud_a:prod".into(),
                    rollup_group: None,
                    bucket_id: format!("pool-{b:02}"),
                    display_name: format!("Pool {b:02}"),
                    sharing_scope: "shared".into(),
                    capacity: Some(100_000.0),
                    capacity_unit: Some("reqs".into()),
                    window: Some("20h".into()),
                    no_limit: false,
                    remaining_fraction: Some(0.62),
                    remaining_units_est: Some(62_000.0),
                    reset_time_ms: Some(now_ms + 3_600_000),
                    burn_pct_per_hr: Some(2.5),
                    delta_pct: Some(-1.0),
                    meta: json!({}),
                    updated_ms: now_ms,
                },
            )
            .unwrap();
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
                let s = QuotaSample {
                    id: format!("{bkey}:{ts}"),
                    bucket_key: bkey.clone(),
                    ts_ms: ts,
                    remaining_fraction: Some(frac),
                    tokens_in: 0,
                    tokens_cached: 0,
                    tokens_out: 0,
                    tokens_thought: 0,
                    requests: 0,
                    errors_429: 0,
                    latency_p50_ms: None,
                }
                .normalized()
                .unwrap();
                impromptu_models::telemetry_store(store)
                    .unwrap()
                    .table_put(&caller, &s, None, true)
                    .unwrap();
            }
        }
        // Seed 12 agents across 6 days so trace_buckets + by_agent_series span full window=all.
        let mut usage = Vec::new();
        for a in 0..12 {
            let ag = format!("agent-{a:02}");
            for step in 0..50_i64 {
                usage.push(UsageRecord {
                    id: format!("u-{a}-{step}"),
                    ts_ms: now_ms - (50 - step) * 8_640_000,
                    agent_id: ag.clone(),
                    provider: "cloud_a".into(),
                    endpoint: "cloud_a:prod".into(),
                    bucket_key: format!("cloud_a:prod:pool-{:02}", a % 15),
                    model: "model-alpha-pro".into(),
                    requests: 2,
                    tokens_in: 1_000,
                    tokens_cached: 400,
                    tokens_out: 150,
                    tokens_thought: 50,
                    latency_ms: Some(120),
                    source: "live".into(),
                    ..Default::default()
                });
            }
        }
        append_usage_batch(store, &caller, &usage).unwrap();
    }

    let now_ms = epoch_now_ms();
    let u = Ui::start_seeded("quota_downsample.db", |s, _| seed_dense_history(s, now_ms), with_tape_plugin).await;

    let raw_all = agent_test_common::http::raw_http(
        u.addr,
        "GET",
        "/api/quota/history?window=all",
        &[],
        None,
    )
    .await;
    assert_eq!(raw_all.status, 200);
    let body_bytes = raw_all.body().len();
    assert!(
        body_bytes < 300 * 1024,
        "expected /api/quota/history?window=all payload < 300 KB, got {body_bytes} bytes"
    );

    let parsed: serde_json::Value = serde_json::from_str(raw_all.body()).unwrap();
    // Window totals must remain 100% exact despite series downsampling (12 agents * 50 * 2 = 1200 reqs).
    assert_eq!(parsed["usage_summary"]["requests"], 1200);
    assert_eq!(parsed["usage_summary"]["tokens_in"], 600_000);
    assert_eq!(parsed["usage_summary"]["non_cached_tokens"], 480_000);

    let tb_len = parsed["trace_buckets"].as_array().unwrap().len();
    assert!((100..=140).contains(&tb_len), "expected ~121 trace buckets for window=all, got {tb_len}");

    let samples = parsed["samples"].as_array().unwrap();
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
        .req("GET", "/api/quota/history?window=all&bucket=cloud_a:prod:pool-00", None, 200)
        .await;
    let single_len = single["samples"].as_array().unwrap().len();
    assert!((120..=180).contains(&single_len), "expected 120..=180 pts for single bucket, got {single_len}");

    // 24h & 6h payloads also stay well under 300 KB.
    for win in ["24h", "6h"] {
        let r = agent_test_common::http::raw_http(u.addr, "GET", &format!("/api/quota/history?window={win}"), &[], None).await;
        assert_eq!(r.status, 200);
        assert!(r.body().len() < 300 * 1024, "window={win} payload too large: {} bytes", r.body().len());
    }

    u.end().await;
}

#[tokio::test] // allow_core_test
async fn wave0a_ram_cache_eliminates_24h_scan_and_invalidates_cleanly() {
    use impromptu_models::{
        append_quota_sample, record_model_status, upsert_models_for_provider, upsert_quota_bucket,
        Model, QuotaBucket, QuotaSample,
    };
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
            // 27 buckets with 24h-old samples only (>1h ago) and null burn_pct_per_hr.
            let mut sample_ops = Vec::new();
            for i in 0..27usize {
                let bkey = format!("primary:old-{i:02}");
                sample_ops.push(
                    impromptu_store::CommitOp::table_put(
                        &caller.principal,
                        &QuotaBucket {
                            bucket_key: bkey.clone(),
                            provider: "primary".into(),
                            surface: "prod".into(),
                            bucket_id: format!("old-{i:02}"),
                            remaining_fraction: Some(0.90),
                            no_limit: false,
                            updated_ms: now_ms,
                            ..Default::default()
                        },
                        false,
                    )
                    .unwrap(),
                );
                for step in 0..40i64 {
                    let ts_ms = now_ms - (12 * 3_600_000) + step * 60_000;
                    sample_ops.push(
                        impromptu_store::CommitOp::table_put(
                            &caller.principal,
                            &QuotaSample {
                                id: format!("{bkey}:{ts_ms}:{step}"),
                                bucket_key: bkey.clone(),
                                ts_ms,
                                remaining_fraction: Some(1.0 - (step as f64) * 0.002),
                                ..Default::default()
                            },
                            true,
                        )
                        .unwrap(),
                    );
                }
            }
            impromptu_models::ensure_quota_tables(store).unwrap();
            impromptu_models::telemetry_store(store)
                .unwrap()
                .commit(&[], &sample_ops)
                .unwrap();
            // 1 bucket with recent 30m samples inside the bounded 1h burn window.
            upsert_quota_bucket(
                store,
                &caller,
                QuotaBucket {
                    bucket_key: "primary:recent-burn".into(),
                    provider: "primary".into(),
                    surface: "prod".into(),
                    bucket_id: "recent-burn".into(),
                    remaining_fraction: Some(0.60),
                    no_limit: false,
                    updated_ms: now_ms,
                    ..Default::default()
                },
            )
            .unwrap();
            append_quota_sample(
                store,
                &caller,
                QuotaSample {
                    bucket_key: "primary:recent-burn".into(),
                    ts_ms: now_ms - 1_800_000,
                    remaining_fraction: Some(0.80),
                    ..Default::default()
                },
                now_ms,
            )
            .unwrap();
            append_quota_sample(
                store,
                &caller,
                QuotaSample {
                    bucket_key: "primary:recent-burn".into(),
                    ts_ms: now_ms,
                    remaining_fraction: Some(0.60),
                    ..Default::default()
                },
                now_ms,
            )
            .unwrap();
        },
        with_tape_plugin,
    )
    .await;

    // 1. Cold/first read computes bounded 1h burn (40.0) without scanning >1h history.
    let st1 = u.req("GET", "/api/state", None, 200).await;
    let buckets = st1["quota_buckets"].as_array().unwrap();
    let recent = buckets.iter().find(|b| b["bucket_key"] == "primary:recent-burn").unwrap();
    assert!((recent["burn_pct_per_hr"].as_f64().unwrap() - 40.0).abs() < 0.1);
    let old0 = buckets.iter().find(|b| b["bucket_key"] == "primary:old-00").unwrap();
    assert!(old0["burn_pct_per_hr"].is_null(), "expected bounded 1h lookback to skip 12h-old samples: {old0}");

    // 2. Warm RAM cache serves /api/state and /api/models rapidly (< 40ms median even in debug builds).
    let mut state_times = Vec::new();
    let mut model_times = Vec::new();
    for _ in 0..5 {
        let t0 = std::time::Instant::now();
        let st_warm = u.req("GET", "/api/state", None, 200).await;
        state_times.push(t0.elapsed().as_millis());
        assert_eq!(st_warm["models"].as_array().unwrap().len(), 1);

        let t1 = std::time::Instant::now();
        let m_warm = u.req("GET", "/api/models", None, 200).await;
        model_times.push(t1.elapsed().as_millis());
        assert_eq!(m_warm["quota_buckets"].as_array().unwrap().len(), 28);
    }
    state_times.sort();
    model_times.sort();
    let state_budget_ms = if cfg!(debug_assertions) { 100 } else { 40 };
    let models_budget_ms = if cfg!(debug_assertions) { 40 } else { 15 };
    eprintln!("[wave0a] warm /api/state ms={state_times:?} /api/models ms={model_times:?}");
    assert!(
        state_times[2] < state_budget_ms,
        "warm /api/state median {}ms (expected <{state_budget_ms}ms)",
        state_times[2]
    );
    assert!(
        model_times[2] < models_budget_ms,
        "warm /api/models median {}ms (expected <{models_budget_ms}ms)",
        model_times[2]
    );

    // 3. /api/state strips heavy guardrail_bounds.series_24h chart payloads while /api/quota/history keeps them,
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
        .req("GET", "/api/quota/history?window=24h&bucket=primary:old-00", None, 200)
        .await;
    assert_eq!(qh["quota_buckets"].as_array().unwrap().len(), 1);
    assert_eq!(qh["quota_buckets"][0]["bucket_key"], "primary:old-00");
    assert_eq!(qh["samples"].as_array().unwrap().len(), 40);
    assert!(
        qh["quota_buckets"][0]["burn_pct_per_hr"].is_null(),
        "expected /api/quota/history?window=24h to match 1h burn helper and return null for 12h-old samples: {}",
        qh["quota_buckets"][0]
    );

    let qh_recent = u
        .req("GET", "/api/quota/history?window=24h&bucket=primary:recent-burn", None, 200)
        .await;
    let qh_recent_burn = qh_recent["quota_buckets"][0]["burn_pct_per_hr"].as_f64().unwrap();
    assert!((qh_recent_burn - 40.0).abs() < 0.01, "expected 40.0, got {qh_recent_burn}");

    // Stale persisted burn_pct_per_hr (>1h old updated_ms with no recent 1h samples) decays to null
    // identically on /api/models and /api/quota/history?window=24h.
    upsert_quota_bucket(
        &u.store,
        &human_caller(),
        QuotaBucket {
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
    )
    .unwrap();
    let _ = u.req("POST", "/api/models/refresh", Some("{}"), 202).await;
    let m_stale = u.req("GET", "/api/models", None, 200).await;
    let stale_in_models = m_stale["quota_buckets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["bucket_key"] == "primary:stale-burn")
        .unwrap();
    assert!(
        stale_in_models["burn_pct_per_hr"].is_null(),
        "expected stale burn_pct_per_hr to decay on /api/models: {stale_in_models}"
    );
    let qh_stale = u
        .req("GET", "/api/quota/history?window=24h&bucket=primary:stale-burn", None, 200)
        .await;
    assert!(
        qh_stale["quota_buckets"][0]["burn_pct_per_hr"].is_null(),
        "expected stale burn_pct_per_hr to decay on /api/quota/history: {}",
        qh_stale["quota_buckets"][0]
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
    let m_after = u.req("GET", "/api/models", None, 200).await;
    assert_eq!(m_after["models"][0]["available"], false);
    assert_eq!(m_after["models"][0]["status"], "429_exhausted");

    // 5. Explicit POST /api/models/refresh invalidates cleanly.
    let _ = u.req("POST", "/api/models/refresh", Some("{}"), 202).await;
    let m_rollups = u.req("GET", "/api/models", None, 200).await;
    assert!(m_rollups["slot_rollups"].is_array());
    assert!(m_rollups["endpoint_rollups"].is_array());
    assert!(m_rollups["mine_usage_summary"].is_object());
    let qh_ep = u
        .req("GET", "/api/quota/history?window=24h&endpoint=primary", None, 200)
        .await;
    assert_eq!(qh_ep["endpoint"], "primary");
    assert!(qh_ep["endpoint_rollups"].is_array());

    // 6. Incremental local usage sync (`silent = true` in-place upsert on an existing minute
    //    bucket + `usage.synced` event, or piggybacked on an unrelated event) invalidates both
    //    `/api/quota/history` and `/api/models` immediately.
    impromptu_telemetry::ensure_usage_tables(&u.store).unwrap();
    let min_ms = ((now_ms - 60_000) / 60_000) * 60_000;
    let mut rec = UsageRecord {
        id: format!("col1m:{min_ms}:collector:worker1:primary/fast-1:primary"),
        ts_ms: min_ms,
        agent_id: "worker1".into(),
        model: "primary/fast-1".into(),
        provider: "primary".into(),
        endpoint: "primary".into(),
        source: "collector".into(),
        requests: 3,
        tokens_in: 1_000,
        tokens_out: 200,
        ..Default::default()
    };
    let sync_caller = Caller::new("usage-collector");
    ensure_usage_tables(&u.store).unwrap();
    let tel_store = impromptu_telemetry::telemetry_store(&u.store).unwrap();
    tel_store
        .commit(
            &[],
            &[impromptu_store::CommitOp::table_put::<UsageRecord>(
                &sync_caller.principal,
                &rec,
                true,
            )
            .unwrap()],
        )
        .unwrap();
    u.store
        .emit_event(&sync_caller, "usage.synced", "usage", Some(json!({ "ts_ms": now_ms })))
        .unwrap();
    let qh_v1 = u.req("GET", "/api/quota/history?window=1h", None, 200).await;
    let m_v1 = u.req("GET", "/api/models", None, 200).await;
    let base_qh_reqs = qh_v1["usage_summary"]["requests"].as_u64().unwrap_or(0);
    let base_m_reqs = m_v1["usage_summary"]["requests"].as_u64().unwrap_or(0);

    rec.requests = 11;
    rec.tokens_in = 5_000;
    tel_store
        .commit(
            &[],
            &[impromptu_store::CommitOp::table_put::<UsageRecord>(
                &sync_caller.principal,
                &rec,
                true,
            )
            .unwrap()],
        )
        .unwrap();
    u.store
        .emit_event(
            &sync_caller,
            "usage.synced",
            "usage",
            Some(json!({ "ts_ms": now_ms + 1_000 })),
        )
        .unwrap();
    let qh_v2 = u.req("GET", "/api/quota/history?window=1h", None, 200).await;
    let m_v2 = u.req("GET", "/api/models", None, 200).await;
    assert_eq!(qh_v2["usage_summary"]["requests"].as_u64(), Some(base_qh_reqs + 8));
    assert_eq!(m_v2["usage_summary"]["requests"].as_u64(), Some(base_m_reqs + 8));

    // Same `(ts_ms, id)` in-place silent update followed only by an unrelated event (verifies
    // counter-fingerprinted `query_silent_usage_marker` on unversioned `usage` rows).
    rec.requests = 16;
    tel_store
        .commit(
            &[],
            &[impromptu_store::CommitOp::table_put::<UsageRecord>(
                &sync_caller.principal,
                &rec,
                true,
            )
            .unwrap()],
        )
        .unwrap();
    u.store
        .emit_event(&sync_caller, "unrelated.ping", "*", None)
        .unwrap();
    let qh_v3 = u.req("GET", "/api/quota/history?window=1h", None, 200).await;
    assert_eq!(qh_v3["usage_summary"]["requests"].as_u64(), Some(base_qh_reqs + 13));

    // Non-silent `table.put` on the canonical `usage` table in sibling `telemetry.db` also invalidates immediately.
    rec.requests = 20;
    tel_store
        .table_put(&sync_caller, &rec, None, false)
        .unwrap();
    let qh_v4 = u.req("GET", "/api/quota/history?window=1h", None, 200).await;
    assert_eq!(qh_v4["usage_summary"]["requests"].as_u64(), Some(base_qh_reqs + 17));

    u.end().await;
}

#[tokio::test] // allow_core_test
async fn quota_history_real_windows_and_rpm_no_w1h_fabrication() {
    use impromptu_models::{upsert_models_for_provider, Model};
    use impromptu_store::Caller;
    use impromptu_telemetry::{append_usage_batch, ensure_usage_tables, UsageRecord};

    let now_ms = epoch_now_ms();
    let u = Ui::start_seeded(
        "obs_real_windows_rpm.db",
        |store, _| {
            ensure_model_tables(store).unwrap();
            ensure_usage_tables(store).unwrap();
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
                (5 * 60_000i64, 3usize, 1i64),
                (30 * 60_000, 12, 0),
                (3 * 3_600_000, 60, 0),
                (12 * 3_600_000, 120, 0),
                (48 * 3_600_000, 240, 0),
            ] {
                for i in 0..count {
                    records.push(UsageRecord {
                        ts_ms: now_ms - dt_ms + (i as i64 * 10),
                        agent_id: "worker-win".into(),
                        provider: "primary".into(),
                        endpoint: "primary:edge".into(),
                        bucket_key: "primary:edge:pool".into(),
                        model: "primary/window-check".into(),
                        requests: 1,
                        errors_429: if i == 0 { errs_429 } else { 0 },
                        tokens_in: 1_000,
                        tokens_cached: 400,
                        tokens_out: 100,
                        source: "live".into(),
                        ..Default::default()
                    });
                }
            }
            append_usage_batch(store, &caller, &records).unwrap();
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
                &format!("/api/quota/history?window={win}&model=primary/window-check"),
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
        .req("GET", "/api/quota/history?window=all&model=primary/window-check", None, 200)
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
    use impromptu_telemetry::{append_usage_batch, UsageRecord};

    let now_ms = epoch_now_ms();
    let u = Ui::start_seeded(
        "quota_collector_dedup.db",
        |store, _| {
            let caller = Caller::new("test");
            ensure_model_tables(store).unwrap();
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

            append_usage_batch(
                store,
                &caller,
                &[
                    // Collector 1m unified buckets (c_min for agent-1/alpha, c_max for agent-2/beta): 10 + 20 = 30 reqs.
                    UsageRecord {
                        id: format!("collector_1m:{c_min}:ag1:alpha"),
                        ts_ms: c_min,
                        agent_id: "agent-1".into(),
                        provider: "primary".into(),
                        endpoint: "primary:east".into(),
                        bucket_key: "primary:east:pool-a".into(),
                        model: "primary/alpha-fast".into(),
                        requests: 10,
                        tokens_in: 1_000,
                        tokens_cached: 400,
                        tokens_out: 200,
                        tokens_thought: 50,
                        errors_429: 1,
                        source: "collector_1m".into(),
                        ..Default::default()
                    },
                    UsageRecord {
                        id: format!("collector_1m:{c_max}:ag2:beta"),
                        ts_ms: c_max,
                        agent_id: "agent-2".into(),
                        provider: "primary".into(),
                        endpoint: "primary:west".into(),
                        bucket_key: "primary:west:pool-b".into(),
                        model: "primary/beta-deep".into(),
                        requests: 20,
                        tokens_in: 2_000,
                        tokens_cached: 500,
                        tokens_out: 400,
                        tokens_thought: 100,
                        errors_429: 0,
                        source: "collector_1m".into(),
                        ..Default::default()
                    },
                    // Covered `live` row matching (c_min, agent-1, alpha-fast): MUST NOT double-count,
                    // MUST still contribute latency_ms!
                    UsageRecord {
                        id: "live:overlap:ag1".into(),
                        ts_ms: c_min + 15_000,
                        agent_id: "agent-1".into(),
                        provider: "primary".into(),
                        endpoint: "primary:east".into(),
                        bucket_key: "primary:east:pool-a".into(),
                        model: "primary/alpha-fast".into(),
                        requests: 10,
                        tokens_in: 1_000,
                        tokens_cached: 400,
                        tokens_out: 200,
                        tokens_thought: 50,
                        latency_ms: Some(250),
                        errors_429: 1,
                        source: "live".into(),
                        ..Default::default()
                    },
                    // Uncovered `live` row inside [c_min, c_max] for a different minute/agent,
                    // with empty bucket_key resolved via ModelMetaLookup::bucket_for: MUST be retained (+3 reqs)!
                    UsageRecord {
                        id: "live:uncovered_mid:ag4".into(),
                        ts_ms: c_mid,
                        agent_id: "agent-4".into(),
                        provider: "primary".into(),
                        endpoint: "primary:east".into(),
                        bucket_key: String::new(),
                        model: "primary/alpha-fast".into(),
                        requests: 3,
                        tokens_in: 300,
                        tokens_cached: 0,
                        tokens_out: 30,
                        tokens_thought: 0,
                        latency_ms: Some(180),
                        source: "live".into(),
                        ..Default::default()
                    },
                    // Newer `live` tail strictly after collector window: MUST be counted (+5 reqs).
                    UsageRecord {
                        id: "live:tail:ag1".into(),
                        ts_ms: live_tail_ts,
                        agent_id: "agent-1".into(),
                        provider: "primary".into(),
                        endpoint: "primary:east".into(),
                        bucket_key: "primary:east:pool-a".into(),
                        model: "primary/alpha-fast".into(),
                        requests: 5,
                        tokens_in: 500,
                        tokens_cached: 100,
                        tokens_out: 80,
                        tokens_thought: 20,
                        latency_ms: Some(150),
                        source: "live".into(),
                        ..Default::default()
                    },
                    // Older backfill outside collector window: MUST be counted (+7 reqs in 24h).
                    UsageRecord {
                        id: "backfill:old:ag3".into(),
                        ts_ms: old_backfill_ts,
                        agent_id: "agent-3".into(),
                        provider: "primary".into(),
                        endpoint: "primary:east".into(),
                        bucket_key: "primary:east:pool-a".into(),
                        model: "primary/alpha-fast".into(),
                        requests: 7,
                        tokens_in: 700,
                        tokens_cached: 0,
                        tokens_out: 70,
                        tokens_thought: 0,
                        source: "backfill".into(),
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
    let r24 = u.req("GET", "/api/quota/history?window=24h", None, 200).await;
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

    // 2. `/api/usage/history` alias + all 6 `group_by` dimensions.
    for (gb, expected_keys) in [
        ("model", vec!["primary/beta-deep", "primary/alpha-fast"]),
        ("agent", vec!["agent-2", "agent-1", "agent-3", "agent-4"]),
        ("bucket", vec!["primary:west:pool-b", "primary:east:pool-a"]),
        ("slot", vec!["slot-deep", "slot-fast"]),
        ("endpoint", vec!["primary:west", "primary:east"]),
        ("token_type", vec!["uncached_input", "cached_input", "output", "thought"]),
    ] {
        let path = format!("/api/usage/history?window=24h&group_by={gb}");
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
        .req("GET", "/api/quota/history?window=24h&bucket=pool-a", None, 200)
        .await;
    assert_eq!(r_bare_bucket["usage_summary"]["requests"], 25);

    // Case-insensitive single `?agent=AGENT-1` and `?endpoint=PRIMARY:EAST`.
    let r_ci_agent = u
        .req("GET", "/api/quota/history?window=24h&agent=AGENT-1", None, 200)
        .await;
    assert_eq!(r_ci_agent["usage_summary"]["requests"], 15);
    let r_ci_ep = u
        .req("GET", "/api/quota/history?window=24h&endpoint=PRIMARY:EAST", None, 200)
        .await;
    assert_eq!(r_ci_ep["usage_summary"]["requests"], 25);

    // 4. Multi-entity `q` filter, boolean AST (`OR`, `NOT`, `-term`), `!=`, `=~`, `!~`, and `*` wildcards.
    let rq = u
        .req("GET", "/api/quota/history?window=24h&q=agent:agent-1,agent-3+slot:slot-fast", None, 200)
        .await;
    assert_eq!(rq["usage_summary"]["requests"], 22);

    let r_ast = u
        .req(
            "GET",
            "/api/usage/history?window=24h&q=(agent:agent-1+OR+model:*beta*)+AND+-slot:nonexistent+AND+agent!=agent-3+AND+model=~alpha",
            None,
            200,
        )
        .await;
    assert_eq!(r_ast["usage_summary"]["requests"], 15);

    let r_not_rx = u
        .req(
            "GET",
            "/api/usage/history?window=24h&q=agent:agent-*+AND+agent!~-3+AND+agent!~-4",
            None,
            200,
        )
        .await;
    assert_eq!(r_not_rx["usage_summary"]["requests"], 35);

    let r_csv = u
        .req("GET", "/api/quota/history?window=24h&agent=agent-1,agent-2&group_by=slot", None, 200)
        .await;
    assert_eq!(r_csv["usage_summary"]["requests"], 35);

    // 5. Deeply nested parens in `?q=` fail safely without stack overflow.
    let deep_q = format!("{}agent:agent-1{}", "(".repeat(64), ")".repeat(64));
    let r_deep = u
        .req("GET", &format!("/api/usage/history?window=24h&q={deep_q}"), None, 200)
        .await;
    assert_eq!(r_deep["usage_summary"]["requests"], 45);

    // 5b. `q=regime:...` filters using ModelMetaLookup regime classification (all seeded models here are unmetered).
    let r_reg_inc = u
        .req("GET", "/api/usage/history?window=24h&q=regime:unmetered", None, 200)
        .await;
    assert_eq!(r_reg_inc["usage_summary"]["requests"], 45);
    let r_reg_exc = u
        .req("GET", "/api/usage/history?window=24h&q=-regime:unmetered", None, 200)
        .await;
    assert_eq!(r_reg_exc["usage_summary"]["requests"], 0);

    // 6. Invalid group_by -> 400.
    u.req("GET", "/api/usage/history?window=24h&group_by=invalid_dim", None, 400).await;

    u.end().await;
}

#[tokio::test]
async fn grouped_series_rank_by_focus_and_slot_regime_parity() {
    use impromptu_models::{ensure_model_tables, model_from_json, upsert_models_for_provider};
    use impromptu_store::Caller;
    use impromptu_telemetry::{append_usage_batch, UsageRecord};

    let now_ms = epoch_now_ms();
    let u = Ui::start_seeded(
        "grouped_rank_focus.db",
        |store, _| {
            let caller = Caller::new("test");
            ensure_model_tables(store).unwrap();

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
                recs.push(UsageRecord {
                    id: format!("r:ag:{i}"),
                    ts_ms: t0,
                    agent_id: format!("ag-{i:02}"),
                    provider: "primary".into(),
                    endpoint: "primary:east".into(),
                    model: "shared-b".into(),
                    requests: 2,
                    tokens_in: (40 - i) * 1000,
                    tokens_out: 100,
                    latency_ms: Some(50),
                    source: "live".into(),
                    ..Default::default()
                });
            }
            recs.push(UsageRecord {
                id: "r:ag:req-king".into(),
                ts_ms: t0,
                agent_id: "ag-req-king".into(),
                provider: "primary".into(),
                endpoint: "primary:east".into(),
                model: "shared-b".into(),
                requests: 500,
                tokens_in: 500,
                tokens_out: 50,
                latency_ms: Some(15),
                source: "live".into(),
                ..Default::default()
            });
            recs.push(UsageRecord {
                id: "r:ag:36".into(),
                ts_ms: t0,
                agent_id: "ag-36".into(),
                provider: "primary".into(),
                endpoint: "primary:east".into(),
                model: "shared-a".into(),
                requests: 1,
                tokens_in: 100,
                tokens_out: 10,
                latency_ms: Some(90),
                source: "live".into(),
                ..Default::default()
            });
            append_usage_batch(store, &caller, &recs).unwrap();
        },
        |c| c,
    )
    .await;

    // 1. Slot-level regime propagation: `shared-b` inherits `shared_guardrail` from `slot-shared`.
    let r_sg = u
        .req("GET", "/api/usage/history?window=24h&q=regime:shared_guardrail", None, 200)
        .await;
    assert_eq!(r_sg["usage_summary"]["requests"], 34 * 2 + 500 + 1);

    // 2. `rank_by=requests` puts `ag-req-king` at rank #0 even though its total_tokens=550 < ag-01..ag-34.
    let r_rank = u
        .req("GET", "/api/usage/history?window=24h&group_by=agent&rank_by=requests&focus=ag-36", None, 200)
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
    use impromptu_telemetry::{append_usage_batch, UsageRecord};

    let now_ms = epoch_now_ms();
    let min_recent = ((now_ms - 5 * 60_000) / 60_000) * 60_000;
    let min_stale = ((now_ms - 2 * 60 * 60_000) / 60_000) * 60_000;

    let u = Ui::start_seeded(
        "per_store_agent_scope.db",
        |store, _| {
            let caller = Caller::new("test");
            ensure_model_tables(store).unwrap();
            let models = vec![model_from_json(&json!({
                "id": "alpha-fast",
                "provider": "primary",
                "surface": "primary:east",
                "no_limit": true,
            }))
            .unwrap()];
            upsert_models_for_provider(store, &caller, "primary", &models, now_ms).unwrap();

            let recs = vec![
                // Store-native live usage for `worker1` 2h ago (covered/superseded in aggregate by collector_1m).
                UsageRecord {
                    id: "live:w1:1".into(),
                    ts_ms: min_stale + 10_000,
                    agent_id: "worker1".into(),
                    provider: "primary".into(),
                    endpoint: "primary:east".into(),
                    model: "alpha-fast".into(),
                    requests: 7,
                    tokens_in: 80_000,
                    tokens_out: 9_142,
                    source: "live".into(),
                    ..Default::default()
                },
                UsageRecord {
                    id: format!("collector_1m:{min_stale}:worker1:deadbeef"),
                    ts_ms: min_stale,
                    agent_id: "worker1".into(),
                    provider: "primary".into(),
                    endpoint: "primary:east".into(),
                    model: "alpha-fast".into(),
                    requests: 7,
                    tokens_in: 80_000,
                    tokens_out: 9_142,
                    source: "collector_1m".into(),
                    ..Default::default()
                },
                // Recent (5m ago) store-native live usage for `worker3`.
                UsageRecord {
                    id: "live:w3:1".into(),
                    ts_ms: min_recent + 5_000,
                    agent_id: "worker3".into(),
                    provider: "primary".into(),
                    endpoint: "primary:east".into(),
                    model: "alpha-fast".into(),
                    requests: 3,
                    tokens_in: 3_000,
                    tokens_out: 1_500,
                    source: "live".into(),
                    ..Default::default()
                },
                // External swarm logs ingested via `collector_1m` colliding on `worker2` (never ran in this store)
                // and adding extra requests to `worker1`.
                UsageRecord {
                    id: format!("collector_1m:{min_recent}:worker2:cafebabe"),
                    ts_ms: min_recent,
                    agent_id: "worker2".into(),
                    provider: "primary".into(),
                    endpoint: "primary:east".into(),
                    model: "alpha-fast".into(),
                    requests: 179,
                    tokens_in: 66_000_000,
                    tokens_out: 1_260_000,
                    source: "collector_1m".into(),
                    ..Default::default()
                },
                UsageRecord {
                    id: format!("collector_1m:{min_recent}:worker1:feedface"),
                    ts_ms: min_recent,
                    agent_id: "worker1".into(),
                    provider: "primary".into(),
                    endpoint: "primary:east".into(),
                    model: "alpha-fast".into(),
                    requests: 50,
                    tokens_in: 1_000_000,
                    tokens_out: 50_000,
                    source: "collector_1m".into(),
                    ..Default::default()
                },
            ];
            append_usage_batch(store, &caller, &recs).unwrap();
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
    use impromptu_models::{ensure_quota_tables, Model};
    use impromptu_store::{Caller};
    use impromptu_swarm::{ActorUpsertReq};

    let u = Ui::start_cfg("switch_plan_exact_id_and_expired_429.db", |c| c).await;
    ensure_model_tables(&u.store).unwrap();
    ensure_quota_tables(&u.store).unwrap();
    let caller = Caller::new("test");
    let now_ms = u.store.now_ms();

    upsert_quota_bucket(
        &u.store,
        &caller,
        QuotaBucket {
            bucket_key: "primary:prod:flash-pool".into(),
            provider: "primary".into(),
            surface: "primary:prod".into(),
            bucket_id: "flash-pool".into(),
            display_name: "Flash Pool".into(),
            sharing_scope: "shared".into(),
            capacity: Some(20_000.0),
            capacity_unit: Some("req".into()),
            window: Some("20h".into()),
            no_limit: false,
            remaining_fraction: Some(0.52),
            remaining_units_est: Some(10_400.0),
            reset_time_ms: Some(now_ms + 3_600_000),
            burn_pct_per_hr: Some(1.0),
            delta_pct: Some(0.0),
            updated_ms: now_ms,
            ..Default::default()
        },
    )
    .unwrap();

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

    let models_res = u.req("GET", "/api/models", None, 200).await;
    let plan = models_res["switch_plan"].as_array().unwrap();
    assert!(
        plan.is_empty(),
        "canonical live primary-high and expired-429 canary/expired-high must not trigger P0 switch_plan: {plan:?}"
    );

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
    use impromptu_telemetry::{append_usage_batch, ensure_usage_tables, UsageRecord};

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
                ensure_usage_tables(store).unwrap();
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

        // Warm /api/models populates cached JSON bytes and preserves Cache-Control: no-store.
        let r_models = raw_http(u.addr, "GET", "/api/models", &[], None).await;
        assert_eq!(r_models.status, 200);
        let headers_low = r_models.headers.to_ascii_lowercase();
        assert!(
            headers_low.contains("cache-control: no-store"),
            "missing Cache-Control: no-store in headers:\n{}",
            r_models.headers
        );
        assert!(
            headers_low.contains("content-type: application/json; charset=utf-8"),
            "missing Content-Type in headers:\n{}",
            r_models.headers
        );
        let m1: Value = serde_json::from_slice(&r_models.bytes).unwrap();
        assert_eq!(m1["models"][0]["id"], "demo-model-pro");

        // Soft usage mutation triggers SWR background refresh without blocking GET /api/models.
        append_usage_batch(
            &u.store,
            &Caller::new("swr-test"),
            &[UsageRecord {
                id: format!("swr-u:{now_ms}"),
                ts_ms: now_ms,
                agent_id: "b1".into(),
                provider: "demo-provider".into(),
                endpoint: "demo-provider:prod".into(),
                model: "demo-model-pro".into(),
                requests: 5,
                tokens_in: 500,
                tokens_out: 50,
                source: "impromptu".into(),
                ..Default::default()
            }],
        )
        .unwrap();

        let t_models = std::time::Instant::now();
        let m2 = u.req("GET", "/api/models", None, 200).await;
        assert_eq!(m2["models"][0]["id"], "demo-model-pro");
        assert!(
            t_models.elapsed() < std::time::Duration::from_millis(1000),
            "warm/SWR /api/models took {:?}",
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
        let models_resp = u.req("GET", "/api/models", None, 200).await;
        for (ep, payload) in [("/api/state", &st), ("/api/models", &models_resp)] {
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
                if ep == "/api/state" {
                    assert!(
                        !m.as_object().unwrap().contains_key("slot_telemetry"),
                        "/api/state slim_models must omit slot_telemetry: {m}"
                    );
                    assert!(
                        !m.as_object().unwrap().contains_key("source_links"),
                        "/api/state slim_models must omit source_links: {m}"
                    );
                    assert!(
                        !m.as_object().unwrap().contains_key("aggregate_samples"),
                        "/api/state slim_models must omit aggregate_samples: {m}"
                    );
                } else if let Some(st_obj) = m.get("slot_telemetry").and_then(Value::as_object) {
                    assert!(
                        !st_obj.contains_key("series_7d"),
                        "{ep} model must strip slot_telemetry.series_7d: {m}"
                    );
                }
            }
        }
        // /api/state slim_slot_rollups strips both series_24h and series_7d, whereas /api/models
        // retains guardrail_bounds.series_24h for Models widget 24h ceiling/total derivations.
        for sr in st["slot_rollups"].as_array().unwrap() {
            if let Some(gb) = sr.get("guardrail_bounds").and_then(Value::as_object) {
                assert!(
                    !gb.contains_key("series_24h"),
                    "/api/state slot_rollup must strip guardrail_bounds.series_24h: {sr}"
                );
                if gb.get("endpoint_source").and_then(Value::as_str) != Some("unavailable") {
                    assert!(
                        gb["totals_24h"]["reqs_24h"].as_i64().unwrap_or(0) > 0,
                        "/api/state slot_rollup must preserve guardrail_bounds.totals_24h: {sr}"
                    );
                }
            }
            if let Some(st_obj) = sr.get("slot_telemetry").and_then(Value::as_object) {
                assert!(
                    !st_obj.contains_key("series_7d"),
                    "/api/state slot_rollup must strip slot_telemetry.series_7d: {sr}"
                );
            }
        }
        let m_slot = models_resp["slot_rollups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["slot_id"] == "slot-1")
            .expect("slot-1 in /api/models");
        assert_eq!(
            m_slot["guardrail_bounds"]["series_24h"].as_array().map(Vec::len),
            Some(24)
        );

        // Warm cache from /api/state + /api/models must NOT strip series from /api/quota/history.
        let qh = u.req("GET", "/api/quota/history?window=24h", None, 200).await;
        let slot = qh["slot_rollups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["slot_id"] == "slot-1")
            .expect("slot-1 in /api/quota/history");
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
