use impromptu_store::{open_store_path, Caller};
use impromptu_telemetry::query::{eval_q_ast, parse_q_ast, ModelMetaLookup, UsageGroupBy};
use impromptu_telemetry::views::{
    agent_model_map, summarize_store_usage, QuotaWindow, StoreUsageQuery,
};
use impromptu_telemetry::{append_usage_batch, ensure_usage_tables, UsageRecord};
use serde_json::json;
use tempfile::TempDir;

struct SampleSpec<'a> {
    id: &'a str,
    ts_ms: i64,
    agent_id: &'a str,
    model: &'a str,
    endpoint: &'a str,
    tokens_in: i64,
    tokens_out: i64,
    latency_ms: Option<i64>,
    source: &'a str,
}

fn sample_rec(s: SampleSpec<'_>) -> UsageRecord {
    UsageRecord {
        id: s.id.into(),
        ts_ms: s.ts_ms,
        agent_id: s.agent_id.into(),
        provider: "cloud_a".into(),
        endpoint: s.endpoint.into(),
        bucket_key: "".into(),
        model: s.model.into(),
        requests: 1,
        tokens_in: s.tokens_in,
        tokens_cached: 0,
        tokens_cache_write: 0,
        tokens_out: s.tokens_out,
        tokens_thought: 0,
        weighted_units: None,
        billed_usd: None,
        shadow_usd: None,
        latency_ms: s.latency_ms,
        http_status: None,
        errors_429: 0,
        source: s.source.into(),
    }
}

#[test]
fn quota_window_and_group_by_parse() {
    assert_eq!(QuotaWindow::parse(None).unwrap(), QuotaWindow::W1h);
    let w5 = QuotaWindow::parse(Some("5m")).unwrap();
    assert_eq!(w5, QuotaWindow::W5m);
    assert_eq!(w5.as_str(), "5m");
    assert_eq!(w5.duration_ms(), Some(300_000));
    assert_eq!(w5.fixed_step_ms(), Some(60_000));
    assert_eq!(QuotaWindow::parse(Some("15m")).unwrap(), QuotaWindow::W15m);
    assert_eq!(QuotaWindow::parse(Some("all")).unwrap(), QuotaWindow::WAll);
    assert!(QuotaWindow::parse(Some("99y")).is_err());

    assert_eq!(UsageGroupBy::parse(Some("pool")).unwrap(), UsageGroupBy::Bucket);
    assert_eq!(UsageGroupBy::parse(Some("surface")).unwrap(), UsageGroupBy::Endpoint);
    assert_eq!(UsageGroupBy::parse(Some("tokens")).unwrap(), UsageGroupBy::TokenType);
    assert!(UsageGroupBy::parse(Some("invalid")).is_err());
}

#[test]
fn query_ast_filters_and_summarize_per_store_agent() {
    let dir = TempDir::new().unwrap();
    let store = open_store_path(dir.path().join("store.db")).unwrap();
    ensure_usage_tables(&store).unwrap();
    let caller = Caller::new("human:owner");
    let now_ms = 1_700_000_000_000i64;
    let since_ms = now_ms - 3_600_000;

    append_usage_batch(
        &store,
        &caller,
        &[
            sample_rec(SampleSpec {
                id: "r1", ts_ms: now_ms - 60_000, agent_id: "alpha", model: "cloud_a:gemini-2.5-pro",
                endpoint: "canary", tokens_in: 100, tokens_out: 50, latency_ms: Some(120), source: "trace",
            }),
            sample_rec(SampleSpec {
                id: "collector_1m:r1", ts_ms: now_ms - 60_000, agent_id: "alpha", model: "cloud_a:gemini-2.5-pro",
                endpoint: "canary", tokens_in: 100, tokens_out: 50, latency_ms: None, source: "collector_1m",
            }),
            sample_rec(SampleSpec {
                id: "r2", ts_ms: now_ms - 1_200_000, agent_id: "beta", model: "cloud_a:gemini-2.5-flash",
                endpoint: "prod", tokens_in: 40, tokens_out: 10, latency_ms: Some(60), source: "trace",
            }),
        ],
    )
    .unwrap();

    let models = vec![
        json!({ "id": "cloud_a:gemini-2.5-pro", "slot_family": "pro-thinking", "bucket_key": "canary:pro" }),
        json!({ "id": "cloud_a:gemini-2.5-flash", "slot_family": "flash" }),
    ];
    let buckets = vec![json!({ "bucket_key": "canary:pro", "window": "20h" })];
    let lookup = ModelMetaLookup::from_models_and_buckets(&models, &buckets);

    let ast = parse_q_ast("slot:pro-thinking AND -agent:beta").unwrap();
    let r1 = sample_rec(SampleSpec {
        id: "r1", ts_ms: now_ms, agent_id: "alpha", model: "cloud_a:gemini-2.5-pro",
        endpoint: "canary", tokens_in: 10, tokens_out: 5, latency_ms: None, source: "trace",
    });
    let r2 = sample_rec(SampleSpec {
        id: "r2", ts_ms: now_ms, agent_id: "beta", model: "cloud_a:gemini-2.5-flash",
        endpoint: "prod", tokens_in: 10, tokens_out: 5, latency_ms: None, source: "trace",
    });
    assert!(eval_q_ast(&ast, &r1, "cloud_a:gemini-2.5-pro", &lookup));
    assert!(!eval_q_ast(&ast, &r2, "cloud_a:gemini-2.5-flash", &lookup));

    let agents = vec![json!({ "id": "alpha", "meta": { "runtime_model": "cloud_a:gemini-2.5-pro" } })];
    let amap = agent_model_map(&agents);
    let report = summarize_store_usage(StoreUsageQuery {
        store: &store,
        since_ms,
        until_ms: Some(now_ms),
        now_ms,
        is_all: false,
        fixed_step_ms: Some(60_000),
        endpoint_filter: None,
        bucket_filter: None,
        agent_filter: None,
        model_filter: None,
        slot_filter: None,
        query_filter: None,
        group_by: Some(UsageGroupBy::Slot),
        group_focus: None,
        rank_by: None,
        fallback_earliest_ms: None,
        agent_models: &amap,
        model_lookup: &lookup,
        include_series: true,
    })
    .unwrap();

    // collector_1m supersedes r1 for totals while preserving r1 latency, and per_store_agent ignores collector_1m.
    assert_eq!(report.summary["total_tokens"], json!(200));
    assert_eq!(report.summary["latency_p50_ms"], json!(60));
    assert_eq!(report.summary["latency_p95_ms"], json!(120));
    assert_eq!(report.summary["per_store_agent"]["alpha"]["requests_15m"], json!(1));
    assert_eq!(report.summary["per_store_agent"]["alpha"]["tokens_15m"], json!(150));
    assert_eq!(report.summary["per_store_agent"]["beta"]["requests_15m"], json!(0));
    assert_eq!(report.summary["per_store_agent"]["beta"]["requests_1h"], json!(1));
    assert!(report.grouped_series.as_ref().unwrap().iter().any(|g| g["key"] == "pro-thinking"));
}

#[test] // allow_core_test
fn summarize_store_usage_groups_and_filters_by_source() {
    use impromptu_telemetry::query::canonical_usage_source;
    let dir = tempfile::tempdir().unwrap();
    let store = open_store_path(dir.path().join("store.db")).unwrap();
    ensure_usage_tables(&store).unwrap();
    let caller = impromptu_store::human_caller();
    let now_ms = store.now_ms();
    let since_ms = now_ms - 3_600_000;

    let recs = vec![
        sample_rec(SampleSpec {
            id: "s-live",
            ts_ms: now_ms - 120_000,
            agent_id: "impromptu-main",
            model: "cloud_a:gemini-2.5-pro",
            endpoint: "prod",
            tokens_in: 120,
            tokens_out: 30,
            latency_ms: Some(40),
            source: "live",
        }),
        sample_rec(SampleSpec {
            id: "collector_1m:1:claude:1",
            ts_ms: now_ms - 60_000,
            agent_id: "claude-code",
            model: "cloud_a:gemini-2.5-pro",
            endpoint: "prod",
            tokens_in: 400,
            tokens_out: 100,
            latency_ms: None,
            source: "claude_code",
        }),
        sample_rec(SampleSpec {
            id: "collector_1m:2:claude-legacy:1",
            ts_ms: now_ms - 30_000,
            agent_id: "claude-code",
            model: "cloud_a:gemini-2.5-flash",
            endpoint: "prod",
            tokens_in: 80,
            tokens_out: 20,
            latency_ms: None,
            source: "collector_1m",
        }),
        sample_rec(SampleSpec {
            id: "collector_1m:3:swarm:1",
            ts_ms: now_ms - 20_000,
            agent_id: "worker-1",
            model: "cloud_a:gemini-2.5-pro",
            endpoint: "prod",
            tokens_in: 200,
            tokens_out: 50,
            latency_ms: None,
            source: "swarm",
        }),
        sample_rec(SampleSpec {
            id: "collector_1m:4:gemini_cli:1",
            ts_ms: now_ms - 10_000,
            agent_id: "gemini-cli",
            model: "cloud_a:gemini-2.5-flash",
            endpoint: "prod",
            tokens_in: 50,
            tokens_out: 10,
            latency_ms: None,
            source: "gemini_cli",
        }),
    ];
    assert_eq!(canonical_usage_source(&recs[0]), "impromptu");
    assert_eq!(canonical_usage_source(&recs[1]), "claude_code");
    assert_eq!(canonical_usage_source(&recs[2]), "claude_code");
    assert_eq!(canonical_usage_source(&recs[3]), "swarm");
    assert_eq!(canonical_usage_source(&recs[4]), "gemini_cli");
    append_usage_batch(&store, &caller, &recs).unwrap();

    let lookup = ModelMetaLookup::from_models_and_buckets(&[], &[]);
    let amap = agent_model_map(&[]);
    assert_eq!(UsageGroupBy::parse(Some("source")).unwrap(), UsageGroupBy::Source);

    let report = summarize_store_usage(StoreUsageQuery {
        store: &store,
        since_ms,
        until_ms: Some(now_ms),
        now_ms,
        is_all: false,
        fixed_step_ms: Some(60_000),
        endpoint_filter: None,
        bucket_filter: None,
        agent_filter: None,
        model_filter: None,
        slot_filter: None,
        query_filter: None,
        group_by: Some(UsageGroupBy::Source),
        group_focus: None,
        rank_by: None,
        fallback_earliest_ms: None,
        agent_models: &amap,
        model_lookup: &lookup,
        include_series: true,
    })
    .unwrap();

    assert_eq!(report.summary["per_source"]["impromptu"]["total_tokens"], json!(150));
    assert_eq!(report.summary["per_source"]["claude_code"]["total_tokens"], json!(600));
    assert_eq!(report.summary["per_source"]["swarm"]["total_tokens"], json!(250));
    assert_eq!(report.summary["per_source"]["gemini_cli"]["total_tokens"], json!(60));
    let series = report.grouped_series.as_ref().unwrap();
    for key in ["claude_code", "swarm", "impromptu", "gemini_cli"] {
        assert!(series.iter().any(|s| s["key"] == key), "missing series for {key}: {series:?}");
    }

    let filtered = summarize_store_usage(StoreUsageQuery {
        store: &store,
        since_ms,
        until_ms: Some(now_ms),
        now_ms,
        is_all: false,
        fixed_step_ms: Some(60_000),
        endpoint_filter: None,
        bucket_filter: None,
        agent_filter: None,
        model_filter: None,
        slot_filter: None,
        query_filter: Some("source:swarm"),
        group_by: Some(UsageGroupBy::Source),
        group_focus: None,
        rank_by: None,
        fallback_earliest_ms: None,
        agent_models: &amap,
        model_lookup: &lookup,
        include_series: true,
    })
    .unwrap();
    assert_eq!(filtered.summary["total_tokens"], json!(250));
    assert_eq!(filtered.summary["per_source"]["swarm"]["requests"], json!(1));
    assert!(filtered.summary["per_source"].get("claude_code").is_none());
}

#[test]
fn active_agents_now_and_per_slot_by_source_respect_live_status_and_5m_window() {
    use impromptu_store::NodePutReq;
    let dir = TempDir::new().unwrap();
    let store = open_store_path(dir.path().join("store.db")).unwrap();
    ensure_usage_tables(&store).unwrap();
    let caller = Caller::new("human:owner");
    let now_ms = store.now_ms();
    let since_ms = now_ms - 86_400_000;

    // Register two same-store impromptu agents: one actively working, one idle/stopped.
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("agent:working-worker".into()),
                tags: vec!["actor".into(), "agent".into()],
                body: json!({
                    "heartbeat_ms": now_ms - 5_000,
                    "meta": { "active_turn": true }
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("agent:idle-worker".into()),
                tags: vec!["actor".into(), "agent".into()],
                body: json!({
                    "heartbeat_ms": now_ms - 5_000,
                    "meta": { "active_turn": false }
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("agent:stale-worker".into()),
                tags: vec!["actor".into(), "agent".into()],
                body: json!({
                    "heartbeat_ms": now_ms - 5_000,
                    "meta": { "active_turn": true }
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let mut recs = vec![
        sample_rec(SampleSpec {
            id: "live-working",
            ts_ms: now_ms - 120_000,
            agent_id: "working-worker",
            model: "provider_a:slot-1",
            endpoint: "provider_a:staging",
            tokens_in: 1_000,
            tokens_out: 100,
            latency_ms: Some(50),
            source: "live",
        }),
        sample_rec(SampleSpec {
            id: "live-idle",
            ts_ms: now_ms - 60_000,
            agent_id: "idle-worker",
            model: "provider_a:slot-1",
            endpoint: "provider_a:staging",
            tokens_in: 500,
            tokens_out: 50,
            latency_ms: Some(30),
            source: "live",
        }),
        sample_rec(SampleSpec {
            id: "live-stale",
            ts_ms: now_ms - 600_000, // 10m ago (> 5m window)
            agent_id: "stale-worker",
            model: "provider_a:slot-1",
            endpoint: "provider_a:staging",
            tokens_in: 300,
            tokens_out: 30,
            latency_ms: Some(25),
            source: "live",
        }),
        sample_rec(SampleSpec {
            id: "collector_1m:client_ide:1",
            ts_ms: now_ms - 180_000, // 3m ago -> active in 5m
            agent_id: "ide-main",
            model: "provider_a:slot-1",
            endpoint: "provider_a:staging",
            tokens_in: 2_000,
            tokens_out: 200,
            latency_ms: None,
            source: "client-ide",
        }),
        sample_rec(SampleSpec {
            id: "collector_1m:codex:1",
            ts_ms: now_ms - 1_800_000, // 30m ago -> recent 24h only
            agent_id: "codex-cli",
            model: "provider_a:slot-2",
            endpoint: "provider_a:staging",
            tokens_in: 800,
            tokens_out: 80,
            latency_ms: None,
            source: "codex",
        }),
    ];
    recs[0].tokens_cached = 400;
    recs[3].tokens_cached = 1_200;
    append_usage_batch(&store, &caller, &recs).unwrap();

    let models = vec![
        json!({ "id": "provider_a:slot-1", "slot_family": "slot-1" }),
        json!({ "id": "provider_a:slot-2", "slot_family": "slot-2" }),
    ];
    let lookup = ModelMetaLookup::from_models_and_buckets(&models, &[]);
    let amap = agent_model_map(&[]);
    let report = summarize_store_usage(StoreUsageQuery {
        store: &store,
        since_ms,
        until_ms: None,
        now_ms,
        is_all: false,
        fixed_step_ms: Some(60_000),
        endpoint_filter: None,
        bucket_filter: None,
        agent_filter: None,
        model_filter: None,
        slot_filter: None,
        query_filter: None,
        group_by: None,
        group_focus: None,
        rank_by: None,
        fallback_earliest_ms: None,
        agent_models: &amap,
        model_lookup: &lookup,
        include_series: false,
    })
    .unwrap();

    assert_eq!(report.summary["active_window_covered"], json!(true));
    assert_eq!(report.summary["covers_24h"], json!(true));
    assert_eq!(report.summary["active_agents_now"], json!(["ide-main", "working-worker"]));
    assert_eq!(
        report.summary["recent_agents_24h"],
        json!(["codex-cli", "ide-main", "idle-worker", "stale-worker", "working-worker"])
    );
    assert_eq!(report.summary["uncached_input_tokens"], json!(600 + 500 + 300 + 800 + 800));

    let s1 = &report.summary["per_slot"]["slot-1"];
    assert_eq!(s1["active_agents_now"], json!(["ide-main", "working-worker"]));
    assert_eq!(
        s1["recent_agents_24h"],
        json!(["ide-main", "idle-worker", "stale-worker", "working-worker"])
    );
    assert_eq!(s1["by_source"]["impromptu"]["uncached_input_tokens"], json!(1_400));
    assert_eq!(s1["by_source"]["client_ide"]["uncached_input_tokens"], json!(800));

    let s2 = &report.summary["per_slot"]["slot-2"];
    assert_eq!(s2["active_agents_now"], json!([]));
    assert_eq!(s2["recent_agents_24h"], json!(["codex-cli"]));
    assert_eq!(s2["by_source"]["codex"]["requests"], json!(1));

    // Historical slice (until_ms.is_some()) must not intersect live store_working, so idle-worker is active at that past moment.
    let hist_report = summarize_store_usage(StoreUsageQuery {
        store: &store,
        since_ms,
        until_ms: Some(now_ms - 30_000),
        now_ms,
        is_all: false,
        fixed_step_ms: Some(60_000),
        endpoint_filter: None,
        bucket_filter: None,
        agent_filter: None,
        model_filter: None,
        slot_filter: None,
        query_filter: None,
        group_by: None,
        group_focus: None,
        rank_by: None,
        fallback_earliest_ms: None,
        agent_models: &amap,
        model_lookup: &lookup,
        include_series: false,
    })
    .unwrap();
    assert_eq!(
        hist_report.summary["active_agents_now"],
        json!(["ide-main", "idle-worker", "working-worker"])
    );
}

#[test]
fn slot_and_summary_by_source_clamp_to_24h_on_7d_and_preserve_collector_24h_on_15m() {
    use impromptu_telemetry::rollups::build_slot_and_endpoint_rollups;

    let tmp = TempDir::new().unwrap();
    let store = open_store_path(tmp.path().join("store.db")).unwrap();
    let caller = Caller::new("human:owner");
    ensure_usage_tables(&store).unwrap();
    let now_ms = 1_797_000_000_000_i64;
    let recs = vec![
        sample_rec(SampleSpec {
            id: "r-5m",
            ts_ms: now_ms - 60_000,
            agent_id: "cli-a",
            model: "provider_a:slot-1",
            endpoint: "provider_a:staging",
            tokens_in: 100,
            tokens_out: 20,
            latency_ms: None,
            source: "client_a",
        }),
        UsageRecord {
            requests: 5,
            ..sample_rec(SampleSpec {
                id: "r-2h",
                ts_ms: now_ms - 2 * 3_600_000,
                agent_id: "cli-b",
                model: "provider_a:slot-1",
                endpoint: "provider_a:staging",
                tokens_in: 500,
                tokens_out: 100,
                latency_ms: None,
                source: "client_a",
            })
        },
        UsageRecord {
            requests: 50,
            ..sample_rec(SampleSpec {
                id: "r-3d",
                ts_ms: now_ms - 3 * 86_400_000,
                agent_id: "cli-old",
                model: "provider_a:slot-1",
                endpoint: "provider_a:staging",
                tokens_in: 5_000,
                tokens_out: 1_000,
                latency_ms: None,
                source: "client_a",
            })
        },
    ];
    append_usage_batch(&store, &caller, &recs).unwrap();

    let models = vec![json!({
        "id": "provider_a:slot-1",
        "provider": "provider_a",
        "surface": "provider_a:staging",
        "slot_family": "slot-1",
        "my_usage": {
            "w1h": { "requests": 1, "tokens_in": 100, "tokens_out": 20 },
            "w24h": { "requests": 6, "tokens_in": 600, "tokens_out": 120 },
            "wall": { "requests": 56, "tokens_in": 5600, "tokens_out": 1120 },
            "last_used_ms": now_ms - 60_000,
            "active_agents": ["cli-a"],
            "active_agents_now": ["cli-a"],
            "recent_agents_24h": ["cli-a", "cli-b"],
            "by_source": {
                "client_a": { "requests": 6, "tokens_in": 600, "tokens_out": 120, "total_tokens": 720 }
            }
        }
    })];
    let lookup = ModelMetaLookup::from_models_and_buckets(&models, &[]);
    let amap = agent_model_map(&[]);

    let rep_7d = summarize_store_usage(StoreUsageQuery {
        store: &store,
        since_ms: now_ms - 7 * 86_400_000,
        until_ms: None,
        now_ms,
        is_all: false,
        fixed_step_ms: Some(3_600_000),
        endpoint_filter: None,
        bucket_filter: None,
        agent_filter: None,
        model_filter: None,
        slot_filter: None,
        query_filter: None,
        group_by: None,
        group_focus: None,
        rank_by: None,
        fallback_earliest_ms: None,
        agent_models: &amap,
        model_lookup: &lookup,
        include_series: false,
    })
    .unwrap();
    assert_eq!(rep_7d.summary["per_source"]["client_a"]["requests"], json!(56));
    assert_eq!(rep_7d.summary["per_source_24h"]["client_a"]["requests"], json!(6));
    let bundle_7d = build_slot_and_endpoint_rollups(&models, &rep_7d.summary, None);
    let slot_7d = &bundle_7d.slot_rollups[0];
    assert_eq!(slot_7d["by_source"]["client_a"]["requests"], json!(6));
    assert_eq!(slot_7d["by_source"]["client_a"]["total_tokens"], json!(720));
    assert_eq!(bundle_7d.mine_usage_summary["by_source"]["client_a"]["requests"], json!(6));

    let rep_15m = summarize_store_usage(StoreUsageQuery {
        store: &store,
        since_ms: now_ms - 15 * 60_000,
        until_ms: None,
        now_ms,
        is_all: false,
        fixed_step_ms: Some(60_000),
        endpoint_filter: None,
        bucket_filter: None,
        agent_filter: None,
        model_filter: None,
        slot_filter: None,
        query_filter: None,
        group_by: None,
        group_focus: None,
        rank_by: None,
        fallback_earliest_ms: None,
        agent_models: &amap,
        model_lookup: &lookup,
        include_series: false,
    })
    .unwrap();
    assert_eq!(rep_15m.summary["covers_24h"], json!(false));
    let bundle_15m = build_slot_and_endpoint_rollups(&models, &rep_15m.summary, None);
    assert_eq!(bundle_15m.slot_rollups[0]["by_source"]["client_a"]["requests"], json!(6));
    assert_eq!(bundle_15m.mine_usage_summary["by_source"]["client_a"]["requests"], json!(6));
}

#[test]
fn empty_store_collector_only_my_usage_preserves_fresh_active_now_and_expires_stale() {
    use impromptu_telemetry::rollups::build_slot_and_endpoint_rollups;
    use std::collections::HashMap;

    let tmp = TempDir::new().unwrap();
    let store = open_store_path(tmp.path().join("store.db")).unwrap();
    ensure_usage_tables(&store).unwrap();
    let now_ms = 1_797_000_000_000_i64;

    let mk_models = |last_used_ms: i64| {
        vec![json!({
            "id": "provider_a:slot-1",
            "provider": "provider_a",
            "surface": "provider_a:staging",
            "slot_family": "slot-1",
            "my_usage": {
                "w1h": { "requests": 12, "tokens_in": 1200, "tokens_out": 240 },
                "w24h": { "requests": 12, "tokens_in": 1200, "tokens_out": 240 },
                "wall": { "requests": 12, "tokens_in": 1200, "tokens_out": 240 },
                "last_used_ms": last_used_ms,
                "active_agents": ["fresh-cli"],
                "active_agents_now": ["fresh-cli"],
                "recent_agents_24h": ["fresh-cli", "old-cli"],
                "by_source": {
                    "client_cli": { "requests": 12, "tokens_in": 1200, "tokens_out": 240, "total_tokens": 1440 }
                }
            }
        })]
    };

    let fresh_models = mk_models(now_ms - 60_000);
    let lookup = ModelMetaLookup::from_models_and_buckets(&fresh_models, &[]);
    let empty_summary = summarize_store_usage(StoreUsageQuery {
        store: &store,
        since_ms: now_ms - 86_400_000,
        until_ms: None,
        now_ms,
        is_all: false,
        fixed_step_ms: Some(3_600_000),
        endpoint_filter: None,
        bucket_filter: None,
        agent_filter: None,
        model_filter: None,
        slot_filter: None,
        query_filter: None,
        group_by: None,
        group_focus: None,
        rank_by: None,
        fallback_earliest_ms: None,
        agent_models: &HashMap::new(),
        model_lookup: &lookup,
        include_series: false,
    })
    .unwrap();
    assert_eq!(empty_summary.summary["active_window_covered"], json!(true));
    assert_eq!(empty_summary.summary["has_records"], json!(false));

    let fresh_bundle = build_slot_and_endpoint_rollups(&fresh_models, &empty_summary.summary, None);
    let fresh_slot = &fresh_bundle.slot_rollups[0];
    assert_eq!(fresh_slot["active_agents_now"], json!(["fresh-cli"]));
    assert!(fresh_slot.get("mine_5m").is_none(), "empty store must not fabricate mine_5m");
    assert_eq!(fresh_slot["recent_agents_24h"], json!(["fresh-cli", "old-cli"]));
    assert_eq!(fresh_slot["by_source"]["client_cli"]["requests"], json!(12));
    assert_eq!(fresh_bundle.mine_usage_summary["active_agents_now"], json!(["fresh-cli"]));
    assert_eq!(fresh_bundle.mine_usage_summary["recent_agents_24h"], json!(["fresh-cli", "old-cli"]));
    assert_eq!(fresh_bundle.mine_usage_summary["by_source"]["client_cli"]["requests"], json!(12));

    let stale_models = mk_models(now_ms - 600_000);
    let stale_bundle = build_slot_and_endpoint_rollups(&stale_models, &empty_summary.summary, None);
    let stale_slot = &stale_bundle.slot_rollups[0];
    assert_eq!(stale_slot["active_agents_now"], json!([]));
    assert_eq!(stale_slot["recent_agents_24h"], json!(["fresh-cli", "old-cli"]));
    assert_eq!(stale_slot["by_source"]["client_cli"]["requests"], json!(12));
    assert_eq!(stale_bundle.mine_usage_summary["active_agents_now"], json!([]));
    assert_eq!(stale_bundle.mine_usage_summary["recent_agents_24h"], json!(["fresh-cli", "old-cli"]));
    assert_eq!(stale_bundle.mine_usage_summary["by_source"]["client_cli"]["requests"], json!(12));
}

#[test]
fn quota_window_5m_vs_1h_vs_24h_and_slot_mine_5m_strict_filtering() {
    use impromptu_telemetry::rollups::build_slot_and_endpoint_rollups;
    use std::collections::HashMap;

    let tmp = TempDir::new().unwrap();
    let store = open_store_path(tmp.path().join("store.db")).unwrap();
    ensure_usage_tables(&store).unwrap();
    let caller = Caller::new("human:owner");
    let now_ms = 1_797_000_000_000_i64;

    let mut rec_30m_a = sample_rec(SampleSpec {
        id: "a-30m",
        ts_ms: now_ms - 30 * 60_000,
        agent_id: "alpha",
        model: "provider_a:slot-a",
        endpoint: "ep-a",
        tokens_in: 1_000,
        tokens_out: 200,
        latency_ms: Some(100),
        source: "impromptu",
    });
    rec_30m_a.errors_429 = 3;
    let mut rec_3h_a = sample_rec(SampleSpec {
        id: "a-3h",
        ts_ms: now_ms - 3 * 3_600_000,
        agent_id: "alpha",
        model: "provider_a:slot-a",
        endpoint: "ep-a",
        tokens_in: 5_000,
        tokens_out: 500,
        latency_ms: Some(100),
        source: "impromptu",
    });
    rec_3h_a.errors_429 = 7;
    let mut rec_30m_b = sample_rec(SampleSpec {
        id: "b-30m",
        ts_ms: now_ms - 30 * 60_000,
        agent_id: "beta",
        model: "provider_a:slot-b",
        endpoint: "ep-b",
        tokens_in: 400,
        tokens_out: 100,
        latency_ms: Some(80),
        source: "impromptu",
    });
    rec_30m_b.errors_429 = 2;
    let rec_2m_a = sample_rec(SampleSpec {
        id: "a-2m",
        ts_ms: now_ms - 2 * 60_000,
        agent_id: "alpha",
        model: "provider_a:slot-a",
        endpoint: "ep-a",
        tokens_in: 100,
        tokens_out: 50,
        latency_ms: Some(90),
        source: "impromptu",
    });
    append_usage_batch(&store, &caller, &[rec_2m_a, rec_30m_a, rec_3h_a, rec_30m_b]).unwrap();

    let models = vec![
        json!({
            "id": "provider_a:slot-a",
            "provider": "provider_a",
            "surface": "ep-a",
            "slot_family": "slot-a",
            "my_usage": {
                "w1h": { "requests": 2, "tokens_in": 1100, "tokens_out": 250, "errors_429": 3 },
                "w24h": { "requests": 3, "tokens_in": 6100, "tokens_out": 750, "errors_429": 10 },
            }
        }),
        json!({
            "id": "provider_a:slot-b",
            "provider": "provider_a",
            "surface": "ep-b",
            "slot_family": "slot-b",
            "my_usage": {
                "w1h": { "requests": 1, "tokens_in": 400, "tokens_out": 100, "errors_429": 2 },
                "w24h": { "requests": 1, "tokens_in": 400, "tokens_out": 100, "errors_429": 2 },
            }
        }),
    ];
    let lookup = ModelMetaLookup::from_models_and_buckets(&models, &[]);
    let run_win = |w: QuotaWindow| {
        summarize_store_usage(StoreUsageQuery {
            store: &store,
            since_ms: now_ms - w.duration_ms().unwrap(),
            until_ms: None,
            now_ms,
            is_all: false,
            fixed_step_ms: w.fixed_step_ms(),
            endpoint_filter: None,
            bucket_filter: None,
            agent_filter: None,
            model_filter: None,
            slot_filter: None,
            query_filter: None,
            group_by: None,
            group_focus: None,
            rank_by: None,
            fallback_earliest_ms: None,
            agent_models: &HashMap::new(),
            model_lookup: &lookup,
            include_series: true,
        })
        .unwrap()
    };

    let r5m = run_win(QuotaWindow::W5m);
    assert_eq!(r5m.summary["requests"], json!(1));
    assert_eq!(r5m.summary["total_tokens"], json!(150));
    assert_eq!(r5m.summary["errors_429"], json!(0));
    assert_eq!(r5m.step_ms, 60_000);
    assert!(r5m.trace_buckets.len() <= 6, "5m window should have <=6 1m buckets, got {}", r5m.trace_buckets.len());

    let r1h = run_win(QuotaWindow::W1h);
    assert_eq!(r1h.summary["requests"], json!(3));
    assert_eq!(r1h.summary["total_tokens"], json!(1_850));
    assert_eq!(r1h.summary["errors_429"], json!(5));
    assert_eq!(r1h.step_ms, 60_000);
    assert!(r1h.trace_buckets.len() >= 60);

    let r24h = run_win(QuotaWindow::W24h);
    assert_eq!(r24h.summary["requests"], json!(4));
    assert_eq!(r24h.summary["total_tokens"], json!(7_350));
    assert_eq!(r24h.summary["errors_429"], json!(12));

    let bundle = build_slot_and_endpoint_rollups(&models, &r24h.summary, None);
    let slot_a = bundle.slot_rollups.iter().find(|s| s["slot_id"] == "slot-a").unwrap();
    let slot_b = bundle.slot_rollups.iter().find(|s| s["slot_id"] == "slot-b").unwrap();
    assert_eq!(slot_a["mine_5m"]["requests"], json!(1));
    assert_eq!(slot_a["mine_5m"]["total_tokens"], json!(150));
    assert_eq!(slot_a["mine_5m"]["errors_429"], json!(0));
    assert_eq!(slot_a["mine_1h"]["total_tokens"], json!(1_350));
    assert_eq!(slot_b["mine_5m"]["requests"], json!(0));
    assert_eq!(slot_b["mine_5m"]["total_tokens"], json!(0));
    assert_eq!(slot_b["mine_5m"]["errors_429"], json!(0));
    assert_eq!(slot_b["mine_1h"]["total_tokens"], json!(500));
}

#[test]
fn window_5m_active_agents_now_includes_overlapping_collector_1m_bucket() {
    use impromptu_store::NodePutReq;
    use impromptu_telemetry::rollups::build_slot_and_endpoint_rollups;
    use std::collections::HashMap;

    let tmp = TempDir::new().unwrap();
    let store = open_store_path(tmp.path().join("store.db")).unwrap();
    ensure_usage_tables(&store).unwrap();
    let caller = Caller::new("human:owner");
    let now_ms = store.now_ms();
    let active_since_ms = now_ms - 5 * 60_000;

    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("agent:idle-worker".into()),
                tags: vec!["actor".into(), "agent".into()],
                body: json!({
                    "heartbeat_ms": now_ms - 5_000,
                    "meta": { "active_turn": false }
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let recs = vec![
        // Exact 59_999ms overlap boundary -> active in 5m/1h/24h, excluded from 5m totals.
        sample_rec(SampleSpec {
            id: "collector_1m:edge-exact",
            ts_ms: active_since_ms - 59_999,
            agent_id: "worker-exact",
            model: "provider_a:slot-a",
            endpoint: "ep-a",
            tokens_in: 900,
            tokens_out: 100,
            latency_ms: None,
            source: "client-a",
        }),
        // Mid-bucket overlap (30s before 5m boundary) -> active, excluded from 5m totals.
        sample_rec(SampleSpec {
            id: "collector_1m:edge-mid",
            ts_ms: active_since_ms - 30_000,
            agent_id: "worker-mid",
            model: "provider_a:slot-a",
            endpoint: "ep-a",
            tokens_in: 400,
            tokens_out: 100,
            latency_ms: None,
            source: "client-a",
        }),
        // 1ms past overlap -> inactive everywhere.
        sample_rec(SampleSpec {
            id: "collector_1m:edge-stale",
            ts_ms: active_since_ms - 60_000,
            agent_id: "worker-stale",
            model: "provider_a:slot-a",
            endpoint: "ep-a",
            tokens_in: 200,
            tokens_out: 50,
            latency_ms: None,
            source: "client-a",
        }),
        // Non-collector row 1ms before 5m boundary -> inactive and excluded from 5m totals.
        sample_rec(SampleSpec {
            id: "live-just-before",
            ts_ms: active_since_ms - 1,
            agent_id: "live-stale",
            model: "provider_a:slot-a",
            endpoint: "ep-a",
            tokens_in: 300,
            tokens_out: 50,
            latency_ms: Some(40),
            source: "live",
        }),
        // Overlapping collector row for an idle same-store impromptu agent -> inactive.
        sample_rec(SampleSpec {
            id: "collector_1m:idle-imp",
            ts_ms: active_since_ms - 20_000,
            agent_id: "idle-worker",
            model: "provider_a:slot-a",
            endpoint: "ep-a",
            tokens_in: 100,
            tokens_out: 20,
            latency_ms: None,
            source: "impromptu",
        }),
        // Overlapping collector row with unknown agent on slot-b -> ignored.
        sample_rec(SampleSpec {
            id: "collector_1m:unknown-ag",
            ts_ms: active_since_ms - 15_000,
            agent_id: "unknown",
            model: "provider_a:slot-b",
            endpoint: "ep-b",
            tokens_in: 100,
            tokens_out: 10,
            latency_ms: None,
            source: "client-a",
        }),
    ];
    append_usage_batch(&store, &caller, &recs).unwrap();

    let models = vec![
        json!({
            "id": "provider_a:slot-a",
            "provider": "provider_a",
            "surface": "ep-a",
            "slot_family": "slot-a",
            "my_usage": {
                "last_used_ms": active_since_ms - 30_000,
                "w1h": { "requests": 5, "tokens_in": 1900, "tokens_out": 320 },
            }
        }),
        json!({
            "id": "provider_a:slot-b",
            "provider": "provider_a",
            "surface": "ep-b",
            "slot_family": "slot-b",
        }),
    ];
    let lookup = ModelMetaLookup::from_models_and_buckets(&models, &[]);
    let run_win = |w: QuotaWindow, slot_filter: Option<&str>| {
        summarize_store_usage(StoreUsageQuery {
            store: &store,
            since_ms: now_ms - w.duration_ms().unwrap(),
            until_ms: None,
            now_ms,
            is_all: false,
            fixed_step_ms: w.fixed_step_ms(),
            endpoint_filter: None,
            bucket_filter: None,
            agent_filter: None,
            model_filter: None,
            slot_filter,
            query_filter: None,
            group_by: None,
            group_focus: None,
            rank_by: None,
            fallback_earliest_ms: None,
            agent_models: &HashMap::new(),
            model_lookup: &lookup,
            include_series: true,
        })
        .unwrap()
    };

    let r5m = run_win(QuotaWindow::W5m, None);
    let r1h = run_win(QuotaWindow::W1h, None);
    let r24h = run_win(QuotaWindow::W24h, None);
    let expected = json!(["worker-exact", "worker-mid"]);
    assert_eq!(r5m.summary["active_agents_now"], expected);
    assert_eq!(r1h.summary["active_agents_now"], expected);
    assert_eq!(r24h.summary["active_agents_now"], expected);
    assert_eq!(r5m.summary["has_records"], json!(true));
    assert_eq!(r5m.summary["requests"], json!(0));
    assert_eq!(r5m.summary["total_tokens"], json!(0));
    assert!(r5m.trace_buckets.len() <= 6, "got {} buckets", r5m.trace_buckets.len());

    let b5m = build_slot_and_endpoint_rollups(&models, &r5m.summary, None);
    let b1h = build_slot_and_endpoint_rollups(&models, &r1h.summary, None);
    let s_a_5m = b5m.slot_rollups.iter().find(|s| s["slot_id"] == "slot-a").unwrap();
    let s_a_1h = b1h.slot_rollups.iter().find(|s| s["slot_id"] == "slot-a").unwrap();
    let s_b_5m = b5m.slot_rollups.iter().find(|s| s["slot_id"] == "slot-b").unwrap();
    assert_eq!(s_a_5m["active_agents_now"], expected);
    assert_eq!(s_a_5m["active_agents_now"], s_a_1h["active_agents_now"]);
    assert_eq!(s_a_5m["mine_5m"]["requests"], json!(0));
    assert_eq!(s_a_5m["mine_5m"]["total_tokens"], json!(0));
    assert_eq!(s_b_5m["active_agents_now"], json!([]));

    // Slot filter still applies to overlapping collector rows, and unknown-only overlap stays empty.
    let r5m_b = run_win(QuotaWindow::W5m, Some("slot-b"));
    assert_eq!(r5m_b.summary["active_agents_now"], json!([]));
    assert_eq!(r5m_b.summary["has_records"], json!(false));

    // Adding an in-window row on slot-b preserves slot-a's overlapping active agents
    // while keeping 5m totals strictly equal to the in-window row.
    append_usage_batch(
        &store,
        &caller,
        &[sample_rec(SampleSpec {
            id: "live-in-5m-b",
            ts_ms: now_ms - 60_000,
            agent_id: "worker-live",
            model: "provider_a:slot-b",
            endpoint: "ep-b",
            tokens_in: 50,
            tokens_out: 25,
            latency_ms: Some(15),
            source: "live",
        })],
    )
    .unwrap();
    let r5m_mix = run_win(QuotaWindow::W5m, None);
    let r1h_mix = run_win(QuotaWindow::W1h, None);
    assert_eq!(r5m_mix.summary["requests"], json!(1));
    assert_eq!(r5m_mix.summary["total_tokens"], json!(75));
    assert_eq!(r5m_mix.summary["active_agents_now"], r1h_mix.summary["active_agents_now"]);
    let b5m_mix = build_slot_and_endpoint_rollups(&models, &r5m_mix.summary, None);
    let s_a_mix = b5m_mix.slot_rollups.iter().find(|s| s["slot_id"] == "slot-a").unwrap();
    let s_b_mix = b5m_mix.slot_rollups.iter().find(|s| s["slot_id"] == "slot-b").unwrap();
    assert_eq!(s_a_mix["active_agents_now"], expected);
    assert_eq!(s_b_mix["active_agents_now"], json!(["worker-live"]));
}
