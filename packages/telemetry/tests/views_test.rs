use impromptu_store::{open_store_path, Caller, NodePutReq, Store, StoreBackendExt};
use impromptu_telemetry::query::{canonical_usage_source, eval_q_ast, parse_q_ast, ModelMetaLookup, UsageGroupBy};
use impromptu_telemetry::rollups::build_slot_and_endpoint_rollups;
use impromptu_telemetry::views::{
    agent_model_map, query_usage_series, query_usage_summary, QuotaWindow, UsageQuery,
};
use impromptu_telemetry::{
    ensure_usage_events_tables, hist_bin_index, ingest_usage, prune_usage_rollups,
    query_rollup_tier_rows, rebuild_usage_rollups_from_events, telemetry_store, CallOutcome,
    CapabilityValue, ContextTier, CostAccounting, LatencyStats, ModelTargetRef,
    ObservationProvenance, RollupTier, SourceKind, TokenUsage, UnavailableReason, UsageEvent,
    CONTEXT_IN_HIST_EDGES, LATENCY_HIST_EDGES,
};
use serde_json::json;
use std::collections::HashMap;
use tempfile::TempDir;

struct SampleSpec<'a> {
    id: &'a str,
    ts_ms: i64,
    agent_id: &'a str,
    model: &'a str,
    endpoint: &'a str,
    tokens_in: u64,
    tokens_cached: u64,
    tokens_out: u64,
    latency_ms: Option<u64>,
    source_kind: SourceKind,
    source_id: &'a str,
    dedup_key: Option<&'a str>,
    requests: u64,
    errors_429: u64,
}

fn sample_ev(s: SampleSpec<'_>) -> UsageEvent {
    let uncached = s.tokens_in.saturating_sub(s.tokens_cached);
    let has_tokens = uncached > 0 || s.tokens_cached > 0 || s.tokens_out > 0;
    UsageEvent {
        event_id: s.id.into(),
        dedup_key: s.dedup_key.map(str::to_string),
        ts_ms: s.ts_ms,
        provenance: ObservationProvenance {
            source_kind: s.source_kind,
            source_id: s.source_id.into(),
            precedence: s.source_kind.default_precedence(),
            host: "local".into(),
            agent_id: s.agent_id.into(),
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: "cloud_a".into(),
            endpoint: s.endpoint.into(),
            bucket_key: String::new(),
            model: s.model.into(),
            context_tier: ContextTier::Unknown,
            ..Default::default()
        },
        tokens: has_tokens.then_some(TokenUsage {
            input_uncached: Some(uncached),
            cache_read: (s.tokens_cached > 0).then_some(s.tokens_cached),
            output_visible: (s.tokens_out > 0).then_some(s.tokens_out),
            ..Default::default()
        }),
        cost: None,
        outcome: CallOutcome {
            http_attempts: s.requests,
            completed_turns: if s.errors_429 == 0 { s.requests } else { 0 },
            errors_429: s.errors_429,
            requests_429_tracked: if matches!(s.source_kind, SourceKind::LiveTurn) { 1 } else { 0 },
            latency_ms: s.latency_ms,
            http_status: (s.errors_429 > 0).then_some(429),
            ..Default::default()
        },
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
    ensure_usage_events_tables(&store).unwrap();
    let caller = Caller::new("human:owner");
    let now_ms = 1_700_000_000_000i64;
    let since_ms = now_ms - 3_600_000;

    // LiveTurn (precedence 3) and HarnessTranscript (precedence 2) sharing dedup_key="dk-r1"
    // deduplicate at ingest so LiveTurn wins once (preserving latency_ms=120).
    // Plus an external claude_code row for `ext-cc` which must be excluded from `per_store_agent`.
    ingest_usage(
        &store,
        &caller,
        &[
            sample_ev(SampleSpec {
                id: "r1-live", ts_ms: now_ms - 60_000, agent_id: "alpha", model: "cloud_a:gemini-2.5-pro",
                endpoint: "canary", tokens_in: 100, tokens_cached: 0, tokens_out: 50, latency_ms: Some(120),
                source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: Some("dk-r1"),
                requests: 1, errors_429: 0,
            }),
            sample_ev(SampleSpec {
                id: "r1-transcript-dup", ts_ms: now_ms - 60_000, agent_id: "alpha", model: "cloud_a:gemini-2.5-pro",
                endpoint: "canary", tokens_in: 100, tokens_cached: 0, tokens_out: 50, latency_ms: None,
                source_kind: SourceKind::HarnessTranscript, source_id: "impromptu", dedup_key: Some("dk-r1"),
                requests: 1, errors_429: 0,
            }),
            sample_ev(SampleSpec {
                id: "r2", ts_ms: now_ms - 1_200_000, agent_id: "beta", model: "cloud_a:gemini-2.5-flash",
                endpoint: "prod", tokens_in: 40, tokens_cached: 0, tokens_out: 10, latency_ms: Some(60),
                source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None,
                requests: 1, errors_429: 0,
            }),
            sample_ev(SampleSpec {
                id: "r3-ext", ts_ms: now_ms - 30_000, agent_id: "ext-cc", model: "cloud_a:gemini-2.5-pro",
                endpoint: "canary", tokens_in: 80, tokens_cached: 0, tokens_out: 20, latency_ms: None,
                source_kind: SourceKind::HarnessTranscript, source_id: "claude_code", dedup_key: None,
                requests: 1, errors_429: 0,
            }),
        ],
    )
    .unwrap();

    let models = vec![
        json!({ "id": "cloud_a:gemini-2.5-pro", "slot_family": "pro-thinking", "bucket_key": "canary:pro" }),
        json!({ "id": "cloud_a:gemini-2.5-flash", "slot_family": "flash" }),
    ];
    let buckets = vec![json!({
        "bucket_key": "canary:pro",
        "constraints": [{ "kind": "rolling_budget", "id": "20h", "window_ms": 72_000_000 }]
    })];
    let lookup = ModelMetaLookup::from_models_and_profiles(&models, &buckets);

    let ast = parse_q_ast("slot:pro-thinking AND -agent:beta").unwrap();
    let r1 = sample_ev(SampleSpec {
        id: "r1", ts_ms: now_ms, agent_id: "alpha", model: "cloud_a:gemini-2.5-pro",
        endpoint: "canary", tokens_in: 10, tokens_cached: 0, tokens_out: 5, latency_ms: None,
        source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None,
        requests: 1, errors_429: 0,
    });
    let r2 = sample_ev(SampleSpec {
        id: "r2", ts_ms: now_ms, agent_id: "beta", model: "cloud_a:gemini-2.5-flash",
        endpoint: "prod", tokens_in: 10, tokens_cached: 0, tokens_out: 5, latency_ms: None,
        source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None,
        requests: 1, errors_429: 0,
    });
    assert!(eval_q_ast(&ast, &r1, "cloud_a:gemini-2.5-pro", &lookup));
    assert!(!eval_q_ast(&ast, &r2, "cloud_a:gemini-2.5-flash", &lookup));

    let agents = vec![json!({ "id": "alpha", "meta": { "runtime_model": "cloud_a:gemini-2.5-pro" } })];
    let amap = agent_model_map(&agents);
    let report = query_usage_series(UsageQuery {
        store: &store,
        since_ms,
        until_ms: Some(now_ms),
        now_ms,
        is_all: false,
        is_peak_hour: false,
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
    })
    .unwrap();

    assert_eq!(report.summary["total_tokens"], json!(300));
    assert_eq!(report.summary["latency_p50_ms"], json!(60));
    assert_eq!(report.summary["latency_p95_ms"], json!(120));
    assert_eq!(report.summary["per_store_agent"]["alpha"]["requests_15m"], json!(1));
    assert_eq!(report.summary["per_store_agent"]["alpha"]["tokens_15m"], json!(150));
    assert_eq!(report.summary["per_store_agent"]["beta"]["requests_15m"], json!(0));
    assert_eq!(report.summary["per_store_agent"]["beta"]["requests_1h"], json!(1));
    assert!(report.summary["per_store_agent"].get("ext-cc").is_none());
    assert!(report.grouped_series.as_ref().unwrap().iter().any(|g| g["key"] == "pro-thinking"));
}

#[test] // allow_core_test
fn summarize_store_usage_groups_and_filters_by_source() {
    let dir = TempDir::new().unwrap();
    let store = open_store_path(dir.path().join("store.db")).unwrap();
    ensure_usage_events_tables(&store).unwrap();
    let caller = impromptu_store::human_caller();
    let now_ms = store.now_ms();
    let since_ms = now_ms - 3_600_000;

    let recs = vec![
        sample_ev(SampleSpec {
            id: "s-live", ts_ms: now_ms - 120_000, agent_id: "impromptu-main",
            model: "cloud_a:gemini-2.5-pro", endpoint: "prod", tokens_in: 120, tokens_cached: 0,
            tokens_out: 30, latency_ms: Some(40), source_kind: SourceKind::LiveTurn,
            source_id: "impromptu", dedup_key: None, requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "cc-1", ts_ms: now_ms - 60_000, agent_id: "claude-code",
            model: "cloud_a:gemini-2.5-pro", endpoint: "prod", tokens_in: 400, tokens_cached: 0,
            tokens_out: 100, latency_ms: None, source_kind: SourceKind::HarnessTranscript,
            source_id: "claude_code", dedup_key: None, requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "cc-2", ts_ms: now_ms - 30_000, agent_id: "claude-code",
            model: "cloud_a:gemini-2.5-flash", endpoint: "prod", tokens_in: 80, tokens_cached: 0,
            tokens_out: 20, latency_ms: None, source_kind: SourceKind::HarnessTranscript,
            source_id: "claude_code", dedup_key: None, requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "swarm-1", ts_ms: now_ms - 20_000, agent_id: "worker-1",
            model: "cloud_a:gemini-2.5-pro", endpoint: "prod", tokens_in: 200, tokens_cached: 0,
            tokens_out: 50, latency_ms: None, source_kind: SourceKind::HarnessTranscript,
            source_id: "swarm", dedup_key: None, requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "gemini-cli-1", ts_ms: now_ms - 10_000, agent_id: "gemini-cli",
            model: "cloud_a:gemini-2.5-flash", endpoint: "prod", tokens_in: 50, tokens_cached: 0,
            tokens_out: 10, latency_ms: None, source_kind: SourceKind::HarnessTranscript,
            source_id: "gemini_cli", dedup_key: None, requests: 1, errors_429: 0,
        }),
    ];
    assert_eq!(canonical_usage_source(&recs[0]), "impromptu");
    assert_eq!(canonical_usage_source(&recs[1]), "claude_code");
    assert_eq!(canonical_usage_source(&recs[2]), "claude_code");
    assert_eq!(canonical_usage_source(&recs[3]), "swarm");
    assert_eq!(canonical_usage_source(&recs[4]), "gemini_cli");
    ingest_usage(&store, &caller, &recs).unwrap();

    let lookup = ModelMetaLookup::from_models_and_profiles(&[], &[]);
    let amap = agent_model_map(&[]);
    assert_eq!(UsageGroupBy::parse(Some("source")).unwrap(), UsageGroupBy::Source);

    let report = query_usage_series(UsageQuery {
        store: &store,
        since_ms,
        until_ms: Some(now_ms),
        now_ms,
        is_all: false,
        is_peak_hour: false,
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

    let filtered = query_usage_series(UsageQuery {
        store: &store,
        since_ms,
        until_ms: Some(now_ms),
        now_ms,
        is_all: false,
        is_peak_hour: false,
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
    })
    .unwrap();
    assert_eq!(filtered.summary["total_tokens"], json!(250));
    assert_eq!(filtered.summary["per_source"]["swarm"]["requests"], json!(1));
    assert!(filtered.summary["per_source"].get("claude_code").is_none());
}

#[test]
fn active_agents_now_and_per_slot_by_source_respect_live_status_and_5m_window() {
    let dir = TempDir::new().unwrap();
    impromptu_store::seed_store_owner_path(dir.path().join("store.db"), "human:owner").unwrap();
    let store = open_store_path(dir.path().join("store.db")).unwrap();
    ensure_usage_events_tables(&store).unwrap();
    let caller = Caller::new("human:owner");
    let now_ms = store.now_ms();
    let since_ms = now_ms - 86_400_000;

    for (id, active_turn) in [
        ("agent:working-worker", true),
        ("agent:idle-worker", false),
        ("agent:stale-worker", true),
    ] {
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["actor".into(), "agent".into()],
                    body: json!({
                        "heartbeat_ms": now_ms - 5_000,
                        "meta": { "active_turn": active_turn }
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    let recs = vec![
        sample_ev(SampleSpec {
            id: "live-working", ts_ms: now_ms - 120_000, agent_id: "working-worker",
            model: "provider_a:slot-1", endpoint: "provider_a:staging",
            tokens_in: 1_000, tokens_cached: 400, tokens_out: 100, latency_ms: Some(50),
            source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None,
            requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "live-idle", ts_ms: now_ms - 60_000, agent_id: "idle-worker",
            model: "provider_a:slot-1", endpoint: "provider_a:staging",
            tokens_in: 500, tokens_cached: 0, tokens_out: 50, latency_ms: Some(30),
            source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None,
            requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "live-stale", ts_ms: now_ms - 600_000, agent_id: "stale-worker",
            model: "provider_a:slot-1", endpoint: "provider_a:staging",
            tokens_in: 300, tokens_cached: 0, tokens_out: 30, latency_ms: Some(25),
            source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None,
            requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "ide-1", ts_ms: now_ms - 180_000, agent_id: "ide-main",
            model: "provider_a:slot-1", endpoint: "provider_a:staging",
            tokens_in: 2_000, tokens_cached: 1_200, tokens_out: 200, latency_ms: None,
            source_kind: SourceKind::HarnessTranscript, source_id: "client-ide", dedup_key: None,
            requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "codex-1", ts_ms: now_ms - 1_800_000, agent_id: "codex-cli",
            model: "provider_a:slot-2", endpoint: "provider_a:staging",
            tokens_in: 800, tokens_cached: 0, tokens_out: 80, latency_ms: None,
            source_kind: SourceKind::HarnessTranscript, source_id: "codex", dedup_key: None,
            requests: 1, errors_429: 0,
        }),
    ];
    ingest_usage(&store, &caller, &recs).unwrap();

    let models = vec![
        json!({ "id": "provider_a:slot-1", "slot_family": "slot-1" }),
        json!({ "id": "provider_a:slot-2", "slot_family": "slot-2" }),
    ];
    let lookup = ModelMetaLookup::from_models_and_profiles(&models, &[]);
    let amap = agent_model_map(&[]);
    let report = query_usage_summary(UsageQuery {
        store: &store,
        since_ms,
        until_ms: None,
        now_ms,
        is_all: false,
        is_peak_hour: false,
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

    let hist_report = query_usage_summary(UsageQuery {
        store: &store,
        since_ms,
        until_ms: Some(now_ms - 30_000),
        now_ms,
        is_all: false,
        is_peak_hour: false,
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
    })
    .unwrap();
    assert_eq!(
        hist_report.summary["active_agents_now"],
        json!(["ide-main", "idle-worker", "working-worker"])
    );
}

#[test]
fn slot_and_summary_by_source_clamp_to_24h_on_7d_and_preserve_collector_24h_on_15m() {
    let tmp = TempDir::new().unwrap();
    let store = open_store_path(tmp.path().join("store.db")).unwrap();
    let caller = Caller::new("human:owner");
    ensure_usage_events_tables(&store).unwrap();
    let now_ms = 1_797_000_000_000_i64;
    let recs = vec![
        sample_ev(SampleSpec {
            id: "r-5m", ts_ms: now_ms - 60_000, agent_id: "cli-a",
            model: "provider_a:slot-1", endpoint: "provider_a:staging",
            tokens_in: 100, tokens_cached: 0, tokens_out: 20, latency_ms: None,
            source_kind: SourceKind::HarnessTranscript, source_id: "client_a", dedup_key: None,
            requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "r-2h", ts_ms: now_ms - 2 * 3_600_000, agent_id: "cli-b",
            model: "provider_a:slot-1", endpoint: "provider_a:staging",
            tokens_in: 500, tokens_cached: 0, tokens_out: 100, latency_ms: None,
            source_kind: SourceKind::HarnessTranscript, source_id: "client_a", dedup_key: None,
            requests: 5, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "r-3d", ts_ms: now_ms - 3 * 86_400_000, agent_id: "cli-old",
            model: "provider_a:slot-1", endpoint: "provider_a:staging",
            tokens_in: 5_000, tokens_cached: 0, tokens_out: 1_000, latency_ms: None,
            source_kind: SourceKind::HarnessTranscript, source_id: "client_a", dedup_key: None,
            requests: 50, errors_429: 0,
        }),
    ];
    ingest_usage(&store, &caller, &recs).unwrap();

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
    let lookup = ModelMetaLookup::from_models_and_profiles(&models, &[]);
    let amap = agent_model_map(&[]);

    let rep_7d = query_usage_summary(UsageQuery {
        store: &store,
        since_ms: now_ms - 7 * 86_400_000,
        until_ms: None,
        now_ms,
        is_all: false,
        is_peak_hour: false,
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
    })
    .unwrap();
    assert_eq!(rep_7d.summary["per_source"]["client_a"]["requests"], json!(56));
    assert_eq!(rep_7d.summary["per_source_24h"]["client_a"]["requests"], json!(6));
    let bundle_7d = build_slot_and_endpoint_rollups(&models, &rep_7d.summary, None);
    let slot_7d = &bundle_7d.slot_rollups[0];
    assert_eq!(slot_7d["by_source"]["client_a"]["requests"], json!(6));
    assert_eq!(slot_7d["by_source"]["client_a"]["total_tokens"], json!(720));
    assert_eq!(bundle_7d.mine_usage_summary["by_source"]["client_a"]["requests"], json!(6));

    let rep_15m = query_usage_summary(UsageQuery {
        store: &store,
        since_ms: now_ms - 15 * 60_000,
        until_ms: None,
        now_ms,
        is_all: false,
        is_peak_hour: false,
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
    })
    .unwrap();
    assert_eq!(rep_15m.summary["covers_24h"], json!(false));
    let bundle_15m = build_slot_and_endpoint_rollups(&models, &rep_15m.summary, None);
    assert_eq!(bundle_15m.slot_rollups[0]["by_source"]["client_a"]["requests"], json!(6));
    assert_eq!(bundle_15m.mine_usage_summary["by_source"]["client_a"]["requests"], json!(6));
}

#[test]
fn empty_store_collector_only_my_usage_preserves_fresh_active_now_and_expires_stale() {
    let tmp = TempDir::new().unwrap();
    let store = open_store_path(tmp.path().join("store.db")).unwrap();
    ensure_usage_events_tables(&store).unwrap();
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
    let lookup = ModelMetaLookup::from_models_and_profiles(&fresh_models, &[]);
    let empty_summary = query_usage_summary(UsageQuery {
        store: &store,
        since_ms: now_ms - 86_400_000,
        until_ms: None,
        now_ms,
        is_all: false,
        is_peak_hour: false,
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

    let stale_models = mk_models(now_ms - 600_000);
    let stale_bundle = build_slot_and_endpoint_rollups(&stale_models, &empty_summary.summary, None);
    let stale_slot = &stale_bundle.slot_rollups[0];
    assert_eq!(stale_slot["active_agents_now"], json!([]));
    assert_eq!(stale_bundle.mine_usage_summary["active_agents_now"], json!([]));
}

#[test]
fn quota_window_5m_vs_1h_vs_24h_and_slot_mine_5m_strict_filtering() {
    let tmp = TempDir::new().unwrap();
    let store = open_store_path(tmp.path().join("store.db")).unwrap();
    ensure_usage_events_tables(&store).unwrap();
    let caller = Caller::new("human:owner");
    let now_ms = 1_797_000_000_000_i64;

    let recs = vec![
        sample_ev(SampleSpec {
            id: "a-2m", ts_ms: now_ms - 2 * 60_000, agent_id: "alpha",
            model: "provider_a:slot-a", endpoint: "ep-a", tokens_in: 100, tokens_cached: 0,
            tokens_out: 50, latency_ms: Some(90), source_kind: SourceKind::LiveTurn,
            source_id: "impromptu", dedup_key: None, requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "a-30m", ts_ms: now_ms - 30 * 60_000, agent_id: "alpha",
            model: "provider_a:slot-a", endpoint: "ep-a", tokens_in: 1_000, tokens_cached: 0,
            tokens_out: 200, latency_ms: Some(100), source_kind: SourceKind::LiveTurn,
            source_id: "impromptu", dedup_key: None, requests: 1, errors_429: 3,
        }),
        sample_ev(SampleSpec {
            id: "a-3h", ts_ms: now_ms - 3 * 3_600_000, agent_id: "alpha",
            model: "provider_a:slot-a", endpoint: "ep-a", tokens_in: 5_000, tokens_cached: 0,
            tokens_out: 500, latency_ms: Some(100), source_kind: SourceKind::LiveTurn,
            source_id: "impromptu", dedup_key: None, requests: 1, errors_429: 7,
        }),
        sample_ev(SampleSpec {
            id: "b-30m", ts_ms: now_ms - 30 * 60_000, agent_id: "beta",
            model: "provider_a:slot-b", endpoint: "ep-b", tokens_in: 400, tokens_cached: 0,
            tokens_out: 100, latency_ms: Some(80), source_kind: SourceKind::LiveTurn,
            source_id: "impromptu", dedup_key: None, requests: 1, errors_429: 2,
        }),
    ];
    ingest_usage(&store, &caller, &recs).unwrap();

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
    let lookup = ModelMetaLookup::from_models_and_profiles(&models, &[]);
    let run_win = |w: QuotaWindow| {
        query_usage_series(UsageQuery {
            store: &store,
            since_ms: now_ms - w.duration_ms().unwrap(),
            until_ms: None,
            now_ms,
            is_all: false,
        is_peak_hour: false,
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
        })
        .unwrap()
    };

    let r5m = run_win(QuotaWindow::W5m);
    assert_eq!(r5m.summary["requests"], json!(1));
    assert_eq!(r5m.summary["total_tokens"], json!(150));
    assert_eq!(r5m.summary["errors_429"], json!(0));
    assert_eq!(r5m.step_ms, 60_000);
    assert!(r5m.trace_buckets.len() <= 6);

    let r1h = run_win(QuotaWindow::W1h);
    assert_eq!(r1h.summary["requests"], json!(6));
    assert_eq!(r1h.summary["total_tokens"], json!(1_850));
    assert_eq!(r1h.summary["errors_429"], json!(5));
    assert_eq!(r1h.step_ms, 60_000);
    assert!(r1h.trace_buckets.len() >= 60);

    let r24h = run_win(QuotaWindow::W24h);
    assert_eq!(r24h.summary["requests"], json!(13));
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
    assert_eq!(slot_b["mine_1h"]["total_tokens"], json!(500));
}

#[test]
fn summarize_store_usage_single_counts_live_orchestrator_transcript_and_429_bursts() {
    let dir = TempDir::new().unwrap();
    let store = open_store_path(dir.path().join("store.db")).unwrap();
    ensure_usage_events_tables(&store).unwrap();
    let caller = Caller::new("human:owner");
    let now_ms = 1_800_000_000_000i64;
    let min_2m = now_ms - 2 * 60_000;
    let min_30m = now_ms - 30 * 60_000;
    let min_3h = now_ms - 3 * 3_600_000;
    let min_12h = now_ms - 12 * 3_600_000;
    let min_3d = now_ms - 3 * 86_400_000;

    let recs = vec![
        // 1. min_2m (5m): LiveTurn (precedence 3) + HarnessTranscript (precedence 2) sharing dedup_key="dk-a",
        //    plus a second LiveTurn call (clamped cached tokens), two identical-ms 429 burst events
        //    (dedup_key: None -> BOTH preserved!), and an external runner transcript (kept).
        sample_ev(SampleSpec {
            id: "live:a", ts_ms: min_2m + 5_000, agent_id: "lead", model: "cloud_a:model-x",
            endpoint: "ep-a", tokens_in: 1_000, tokens_cached: 600, tokens_out: 100, latency_ms: Some(200),
            source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: Some("dk-a"),
            requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "tx:a:dup", ts_ms: min_2m + 6_200, agent_id: "lead", model: "cloud_a:model-x",
            endpoint: "ep-a", tokens_in: 1_000, tokens_cached: 600, tokens_out: 100, latency_ms: None,
            source_kind: SourceKind::HarnessTranscript, source_id: "impromptu", dedup_key: Some("dk-a"),
            requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "live:b", ts_ms: min_2m + 20_000, agent_id: "lead", model: "cloud_a:model-x",
            endpoint: "ep-a", tokens_in: 500, tokens_cached: 900, tokens_out: 50, latency_ms: Some(150),
            source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None,
            requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "live:429:1", ts_ms: min_2m + 25_000, agent_id: "lead", model: "model-x",
            endpoint: "ep-a", tokens_in: 0, tokens_cached: 0, tokens_out: 0, latency_ms: None,
            source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None,
            requests: 0, errors_429: 1,
        }),
        sample_ev(SampleSpec {
            id: "live:429:2", ts_ms: min_2m + 25_000, agent_id: "lead", model: "model-x",
            endpoint: "ep-a", tokens_in: 0, tokens_cached: 0, tokens_out: 0, latency_ms: None,
            source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None,
            requests: 0, errors_429: 1,
        }),
        sample_ev(SampleSpec {
            id: "ext:lead", ts_ms: min_2m, agent_id: "lead", model: "model-x",
            endpoint: "ep-a", tokens_in: 2_000, tokens_cached: 1_500, tokens_out: 200, latency_ms: None,
            source_kind: SourceKind::HarnessTranscript, source_id: "external_runner", dedup_key: None,
            requests: 1, errors_429: 0,
        }),
        // 2. min_30m (1h): LiveTurn + HarnessOrchestrator sharing dedup_key="dk-30m" -> LiveTurn wins (1 call, not 2)
        //    plus a second separate orchestrator call with distinct dedup_key.
        sample_ev(SampleSpec {
            id: "live:30m", ts_ms: min_30m + 10_000, agent_id: "worker-1", model: "model-x",
            endpoint: "ep-a", tokens_in: 800, tokens_cached: 200, tokens_out: 80, latency_ms: Some(300),
            source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: Some("dk-30m"),
            requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "orch:30m:dup", ts_ms: min_30m + 10_500, agent_id: "worker-1", model: "model-x",
            endpoint: "ep-a", tokens_in: 800, tokens_cached: 200, tokens_out: 80, latency_ms: None,
            source_kind: SourceKind::HarnessTranscript, source_id: "impromptu", dedup_key: Some("dk-30m"),
            requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "orch:30m:2", ts_ms: min_30m + 15_000, agent_id: "worker-1", model: "model-x",
            endpoint: "ep-a", tokens_in: 1_000, tokens_cached: 300, tokens_out: 100, latency_ms: None,
            source_kind: SourceKind::HarnessTranscript, source_id: "impromptu", dedup_key: Some("dk-30m-2"),
            requests: 1, errors_429: 0,
        }),
        // 3. min_3h (6h): unmanaged historical backfill row.
        sample_ev(SampleSpec {
            id: "bf:3h:traj", ts_ms: min_3h + 1_000, agent_id: "worker-2", model: "model-x",
            endpoint: "ep-a", tokens_in: 400, tokens_cached: 100, tokens_out: 40, latency_ms: None,
            source_kind: SourceKind::HarnessTranscript, source_id: "backfill_traj", dedup_key: None,
            requests: 1, errors_429: 0,
        }),
        // 4. min_12h (24h): external 429 burst (requests=0, errors_429=3) + 1 claude_code row.
        sample_ev(SampleSpec {
            id: "ext:12h:429", ts_ms: min_12h, agent_id: "w-ext", model: "model-x",
            endpoint: "ep-a", tokens_in: 0, tokens_cached: 0, tokens_out: 0, latency_ms: None,
            source_kind: SourceKind::HarnessTranscript, source_id: "external_runner", dedup_key: None,
            requests: 0, errors_429: 3,
        }),
        sample_ev(SampleSpec {
            id: "cc:12h", ts_ms: min_12h, agent_id: "claude-code", model: "claude:sonnet",
            endpoint: "claude", tokens_in: 3_000, tokens_cached: 2_000, tokens_out: 300, latency_ms: None,
            source_kind: SourceKind::HarnessTranscript, source_id: "claude_code", dedup_key: None,
            requests: 1, errors_429: 0,
        }),
        // 5. min_3d (7d): 1 codex row.
        sample_ev(SampleSpec {
            id: "cx:3d", ts_ms: min_3d, agent_id: "codex-cli", model: "codex:gpt",
            endpoint: "codex", tokens_in: 5_000, tokens_cached: 4_000, tokens_out: 500, latency_ms: None,
            source_kind: SourceKind::HarnessTranscript, source_id: "codex", dedup_key: None,
            requests: 1, errors_429: 0,
        }),
    ];
    let stats = ingest_usage(&store, &caller, &recs).unwrap();
    assert_eq!(stats.inserted, 11);
    assert_eq!(stats.deduped, 2);

    let run = |dur_ms: i64| {
        query_usage_summary(UsageQuery {
            store: &store,
            since_ms: now_ms - dur_ms,
            until_ms: Some(now_ms),
            now_ms,
            is_all: false,
        is_peak_hour: false,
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
            agent_models: &HashMap::new(),
            model_lookup: &ModelMetaLookup::default(),
        })
        .unwrap()
        .summary
    };

    // (label, dur_ms, reqs [http_attempts including 429s], e429, tok_in, tok_cached, uncached_in, tok_out)
    let cases = [
        ("5m", 5 * 60_000, 5u64, 2u64, 3_900u64, 3_000u64, 900u64, 350u64),
        ("1h", 3_600_000, 7, 2, 5_700, 3_500, 2_200, 530),
        ("6h", 6 * 3_600_000, 8, 2, 6_100, 3_600, 2_500, 570),
        ("24h", 86_400_000, 12, 5, 9_100, 5_600, 3_500, 870),
        ("7d", 7 * 86_400_000, 13, 5, 14_100, 9_600, 4_500, 1_370),
    ];
    for (lbl, dur, reqs, e429, tin, tc, unc, tout) in cases {
        let s = run(dur);
        assert_eq!(s["requests"], json!(reqs), "{lbl} requests: {s}");
        assert_eq!(s["errors_429"], json!(e429), "{lbl} errors_429: {s}");
        assert_eq!(s["tokens_in"], json!(tin), "{lbl} tokens_in");
        assert_eq!(s["tokens_cached"], json!(tc), "{lbl} tokens_cached");
        assert_eq!(s["uncached_input_tokens"], json!(unc), "{lbl} uncached_input_tokens");
        assert_eq!(s["by_token_type"]["uncached_input"], json!(unc), "{lbl} by_token_type");
        assert_eq!(s["tokens_out"], json!(tout), "{lbl} tokens_out");
    }

    let s24 = run(86_400_000);
    assert_eq!(s24["per_source"]["impromptu"]["requests"], json!(7));
    assert_eq!(s24["per_source"]["external_runner"]["requests"], json!(4));
    assert_eq!(s24["per_source"]["claude_code"]["requests"], json!(1));
    assert!(s24["per_source"].get("backfill_traj").is_none());
    assert!(s24["per_source"].get("backfill_trace").is_none());
}

#[test]
fn rollup_conservation_precedence_replace_bin_decrement_and_200k_edge() {
    let dir = TempDir::new().unwrap();
    let store = open_store_path(dir.path().join("store.db")).unwrap();
    ensure_usage_events_tables(&store).unwrap();
    let caller = Caller::new("human:owner");
    let now_ms = 1_800_000_000_000i64;
    let bucket_ts = (now_ms / 60_000) * 60_000;

    // 1. Ingest two events in the same minute:
    //    - `tx:1` (HarnessTranscript, latency=80ms, ttft=40ms, context=199_999 < 200_000 cutoff)
    //    - `live:2` (LiveTurn, latency=120ms, ttft=60ms, context=10_000)
    let ev_tx = UsageEvent {
        event_id: "tx:1".into(),
        dedup_key: Some("dk-prec-1".into()),
        ts_ms: bucket_ts + 5_000,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu".into(),
            precedence: SourceKind::HarnessTranscript.default_precedence(),
            host: "local".into(),
            agent_id: "w1".into(),
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: "cloud_a".into(),
            endpoint: "ep-a".into(),
            bucket_key: "ep-a:pool".into(),
            model: "cloud_a:pro".into(),
            context_tier: ContextTier::Standard,
            ..Default::default()
        },
        tokens: Some(TokenUsage {
            input_uncached: Some(199_999),
            output_visible: Some(50),
            ..Default::default()
        }),
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            latency_ms: Some(80),
            ttft_ms: Some(40),
            ..Default::default()
        },
        ..Default::default()
    };
    let ev_2 = UsageEvent {
        event_id: "live:2".into(),
        dedup_key: Some("dk-prec-2".into()),
        ts_ms: bucket_ts + 10_000,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu".into(),
            precedence: SourceKind::LiveTurn.default_precedence(),
            host: "local".into(),
            agent_id: "w1".into(),
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: "cloud_a".into(),
            endpoint: "ep-a".into(),
            bucket_key: "ep-a:pool".into(),
            model: "cloud_a:pro".into(),
            context_tier: ContextTier::Standard,
            ..Default::default()
        },
        tokens: Some(TokenUsage {
            input_uncached: Some(10_000),
            output_visible: Some(25),
            ..Default::default()
        }),
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            requests_429_tracked: 1,
            latency_ms: Some(150),
            ttft_ms: Some(60),
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(ingest_usage(&store, &caller, &[ev_tx, ev_2]).unwrap().inserted, 2);

    let tdb = telemetry_store(&store).unwrap();
    let m1_before = query_rollup_tier_rows(&*tdb, RollupTier::M1, 0, None).unwrap();
    assert_eq!(m1_before.len(), 1);
    let r_b = &m1_before[0];
    let bin_80 = hist_bin_index(&LATENCY_HIST_EDGES, 80);
    let bin_150 = hist_bin_index(&LATENCY_HIST_EDGES, 150);
    let bin_500 = hist_bin_index(&LATENCY_HIST_EDGES, 500);
    let ctx_199k = hist_bin_index(&CONTEXT_IN_HIST_EDGES, 199_999);
    let ctx_200k = hist_bin_index(&CONTEXT_IN_HIST_EDGES, 200_000);
    assert_ne!(ctx_199k, ctx_200k, "200_000 must be an exact bin edge");
    assert_eq!(r_b.latency_hist[bin_80], 1);
    assert_eq!(r_b.latency_hist[bin_150], 1);
    assert_eq!(r_b.latency_min_ms, Some(80));
    assert_eq!(r_b.latency_max_ms, Some(150));
    assert_eq!(r_b.calls_in_long_tier, 0, "199_999 is below >200_000 long tier");
    assert_eq!(r_b.context_in_hist[ctx_199k], 1);

    // 2. Replace `tx:1` via higher-precedence LiveTurn with latency=500ms, ttft=250ms,
    //    context=200_000 (exact 200k bin edge) & billed_usd=0.42 (plus a separate 429 event).
    let ev_live_upgrade = UsageEvent {
        event_id: "live:1".into(),
        dedup_key: Some("dk-prec-1".into()),
        ts_ms: bucket_ts + 5_000,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu".into(),
            precedence: SourceKind::LiveTurn.default_precedence(),
            host: "local".into(),
            agent_id: "w1".into(),
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: "cloud_a".into(),
            endpoint: "ep-a".into(),
            bucket_key: "ep-a:pool".into(),
            model: "cloud_a:pro".into(),
            context_tier: ContextTier::Standard,
            ..Default::default()
        },
        tokens: Some(TokenUsage {
            input_uncached: Some(200_000),
            output_visible: Some(75),
            ..Default::default()
        }),
        cost: Some(CostAccounting { billed_usd: Some(0.42), ..Default::default() }),
        outcome: CallOutcome {
            http_attempts: 3,
            completed_turns: 1,
            requests_429_tracked: 1,
            latency_ms: Some(500),
            ttft_ms: Some(250),
            ..Default::default()
        },
    };
    let up = ingest_usage(&store, &caller, &[ev_live_upgrade]).unwrap();
    assert_eq!(up.upgraded, 1);

    let m1_after = query_rollup_tier_rows(&*tdb, RollupTier::M1, 0, None).unwrap();
    let h1_after = query_rollup_tier_rows(&*tdb, RollupTier::H1, 0, None).unwrap();
    let d1_after = query_rollup_tier_rows(&*tdb, RollupTier::D1, 0, None).unwrap();
    assert_eq!(m1_after.len(), 1);
    assert_eq!(h1_after.len(), 1);
    assert_eq!(d1_after.len(), 1);

    // Conservation across 1m == 1h == 1d and exact bin-decrement + min/max recompute:
    for row in [&m1_after[0], &h1_after[0], &d1_after[0]] {
        assert_eq!(row.provider, "cloud_a");
        assert_eq!(row.http_attempts, 4);
        assert_eq!(row.completed_turns, 2);
        assert_eq!(row.errors_429, 0);
        assert_eq!(row.errors_other, 0);
        assert_eq!(row.requests_429_tracked, 2);
        assert_eq!(row.input_uncached, 210_000);
        assert_eq!(row.output_visible, 100);
        assert_eq!(row.latency_count, 2);
        assert_eq!(row.latency_sum_ms, 650);
        assert_eq!(row.latency_min_ms, Some(128), "replaced min 80ms -> lower edge of remaining bin [128, 256)");
        assert_eq!(row.latency_max_ms, Some(500));
        assert_eq!(row.ttft_count, 2);
        assert_eq!(row.ttft_sum_ms, 310);
        assert_eq!(row.ttft_min_ms, Some(32), "replaced ttft min 40ms -> lower edge of remaining bin [32, 64)");
        assert_eq!(row.ttft_max_ms, Some(250));
        assert_eq!(row.latency_hist[bin_80], 0, "80ms bin must decrement to 0");
        assert_eq!(row.latency_hist[bin_150], 1);
        assert_eq!(row.latency_hist[bin_500], 1);
        assert_eq!(row.context_in_hist[ctx_199k], 0, "199_999 bin must decrement to 0");
        assert_eq!(row.context_in_hist[ctx_200k], 1);
    }

    // Deterministic rebuild from raw `usage_events` matches live incremental histograms byte-for-byte
    // and recovers exact unrounded remaining-sample min (150ms).
    rebuild_usage_rollups_from_events(&store, &caller, 0).unwrap();
    let m1_rebuilt = query_rollup_tier_rows(&*tdb, RollupTier::M1, 0, None).unwrap();
    assert_eq!(m1_rebuilt[0].latency_hist, m1_after[0].latency_hist);
    assert_eq!(m1_rebuilt[0].ttft_hist, m1_after[0].ttft_hist);
    assert_eq!(m1_rebuilt[0].context_in_hist, m1_after[0].context_in_hist);
    assert_eq!(m1_rebuilt[0].latency_min_ms, Some(150));
    assert_eq!(m1_rebuilt[0].latency_max_ms, Some(500));
}

#[test]
fn transcript_unavailable_reasons_peak_hour_and_rollup_retention() {
    let dir = TempDir::new().unwrap();
    let store = open_store_path(dir.path().join("store.db")).unwrap();
    ensure_usage_events_tables(&store).unwrap();
    let caller = Caller::new("human:owner");
    let now_ms = 1_800_000_000_000i64;
    let hour_ago = now_ms - 3_600_000;
    let day_8 = now_ms - 8 * 86_400_000;
    let day_20 = now_ms - 20 * 86_400_000;
    let day_100 = now_ms - 100 * 86_400_000;

    // Seed transcript-only event in current hour (requests_429_tracked=0, no latency/ttft)
    // plus older events across 8d / 20d / 100d retention boundaries.
    let evs = vec![
        sample_ev(SampleSpec {
            id: "tx-cur", ts_ms: now_ms - 120_000, agent_id: "a1", model: "m1", endpoint: "ep",
            tokens_in: 1_000, tokens_cached: 0, tokens_out: 100, latency_ms: None,
            source_kind: SourceKind::HarnessTranscript, source_id: "claude_code",
            dedup_key: Some("dk-cur"), requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "tx-peak", ts_ms: hour_ago - 300_000, agent_id: "a1", model: "m1", endpoint: "ep",
            tokens_in: 9_000, tokens_cached: 0, tokens_out: 900, latency_ms: None,
            source_kind: SourceKind::HarnessTranscript, source_id: "claude_code",
            dedup_key: Some("dk-peak"), requests: 2, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "old-8d", ts_ms: day_8, agent_id: "a1", model: "m1", endpoint: "ep",
            tokens_in: 500, tokens_cached: 0, tokens_out: 50, latency_ms: None,
            source_kind: SourceKind::HarnessTranscript, source_id: "claude_code",
            dedup_key: None, requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "old-20d", ts_ms: day_20, agent_id: "a1", model: "m1", endpoint: "ep",
            tokens_in: 700, tokens_cached: 0, tokens_out: 70, latency_ms: None,
            source_kind: SourceKind::HarnessTranscript, source_id: "claude_code",
            dedup_key: None, requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "old-100d", ts_ms: day_100, agent_id: "a1", model: "m1", endpoint: "ep",
            tokens_in: 900, tokens_cached: 0, tokens_out: 90, latency_ms: None,
            source_kind: SourceKind::HarnessTranscript, source_id: "claude_code",
            dedup_key: None, requests: 1, errors_429: 0,
        }),
    ];
    ingest_usage(&store, &caller, &evs).unwrap();

    // Transcript-only 15m summary reports Typed Unavailable reasons for untracked 429s & timing.
    let rep_15m = query_usage_summary(UsageQuery {
        store: &store,
        since_ms: now_ms - 15 * 60_000,
        until_ms: Some(now_ms),
        now_ms,
        is_all: false,
        is_peak_hour: false,
        fixed_step_ms: QuotaWindow::W15m.fixed_step_ms(),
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
        model_lookup: &ModelMetaLookup::default(),
    })
    .unwrap();
    assert_eq!(
        rep_15m.summary_report.requests.errors_429_cap,
        CapabilityValue::Unavailable { reason: UnavailableReason::TranscriptOmits429Retries }
    );
    assert_eq!(
        rep_15m.summary_report.latency_ms,
        LatencyStats::Unavailable {
            reason: UnavailableReason::TimingNotRecorded,
            avg_ms: None,
        }
    );
    assert_eq!(
        rep_15m.summary_report.ttft_ms,
        LatencyStats::Unavailable {
            reason: UnavailableReason::TimingNotRecorded,
            avg_ms: None,
        }
    );

    // PeakHour picks the highest 60m slice (the `tx-peak` slice with 9,900 tokens / 2 reqs).
    let rep_peak = query_usage_summary(UsageQuery {
        store: &store,
        since_ms: now_ms - 86_400_000,
        until_ms: Some(now_ms),
        now_ms,
        is_all: false,
        is_peak_hour: true,
        fixed_step_ms: QuotaWindow::PeakHour.fixed_step_ms(),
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
        model_lookup: &ModelMetaLookup::default(),
    })
    .unwrap();
    assert_eq!(rep_peak.summary["tokens_in"], json!(9_000));
    assert_eq!(rep_peak.summary["requests"], json!(2));

    // Prune enforces 14d raw events, 14d 1m, 90d 1h, indefinite 1d retention.
    let (raw_del, m1_del, h1_del) = prune_usage_rollups(&store, &caller, now_ms).unwrap();
    assert_eq!(raw_del, 2, "20d + 100d raw events deleted");
    assert_eq!(m1_del, 2, "20d + 100d 1m rollups deleted (8d kept under 14d 1m retention)");
    assert_eq!(h1_del, 1, "100d 1h rollup deleted");
    let tdb = telemetry_store(&store).unwrap();
    let d1_rows = query_rollup_tier_rows(&*tdb, RollupTier::D1, 0, None).unwrap();
    assert_eq!(d1_rows.len(), 4, "1d rollups are retained indefinitely (all 4 distinct UTC days kept)");
}

#[test]
fn concurrent_rollup_writes_and_dedup_upgrades_preserve_exact_conservation() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("store.db");
    let s_init = open_store_path(&db_path).unwrap();
    ensure_usage_events_tables(&s_init).unwrap();
    drop(s_init);

    let t0 = 1_800_000_000_000i64;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));

    let p1 = db_path.clone();
    let b1 = barrier.clone();
    let h1 = std::thread::spawn(move || {
        let store = open_store_path(&p1).unwrap();
        let caller = Caller::new("worker-a");
        b1.wait();
        for i in 0..20u64 {
            let dk = format!("dk-shared-{i}");
            let ev_shared = sample_ev(SampleSpec {
                id: &format!("tx-{i}"),
                ts_ms: t0,
                agent_id: "worker1",
                model: "m1",
                endpoint: "ep",
                tokens_in: 100,
                tokens_cached: 10,
                tokens_out: 20,
                latency_ms: Some(150),
                source_kind: SourceKind::HarnessTranscript,
                source_id: "claude_code",
                dedup_key: Some(&dk),
                requests: 1,
                errors_429: 0,
            });
            let ev_priv = sample_ev(SampleSpec {
                id: &format!("priv-a-{i}"),
                ts_ms: t0,
                agent_id: "worker1",
                model: "m1",
                endpoint: "ep",
                tokens_in: 50,
                tokens_cached: 0,
                tokens_out: 5,
                latency_ms: Some(90),
                source_kind: SourceKind::HarnessTranscript,
                source_id: "claude_code",
                dedup_key: None,
                requests: 1,
                errors_429: 0,
            });
            ingest_usage(&store, &caller, &[ev_shared, ev_priv]).unwrap();
        }
    });

    let p2 = db_path.clone();
    let b2 = barrier.clone();
    let h2 = std::thread::spawn(move || {
        let store = open_store_path(&p2).unwrap();
        let caller = Caller::new("worker-b");
        b2.wait();
        for i in 0..20u64 {
            let dk = format!("dk-shared-{i}");
            let ev_shared = sample_ev(SampleSpec {
                id: &format!("live-{i}"),
                ts_ms: t0,
                agent_id: "worker1",
                model: "m1",
                endpoint: "ep",
                tokens_in: 300,
                tokens_cached: 30,
                tokens_out: 60,
                latency_ms: Some(400),
                source_kind: SourceKind::LiveTurn,
                source_id: "impromptu",
                dedup_key: Some(&dk),
                requests: 1,
                errors_429: 0,
            });
            let ev_priv = sample_ev(SampleSpec {
                id: &format!("priv-b-{i}"),
                ts_ms: t0,
                agent_id: "worker1",
                model: "m1",
                endpoint: "ep",
                tokens_in: 75,
                tokens_cached: 0,
                tokens_out: 10,
                latency_ms: Some(120),
                source_kind: SourceKind::LiveTurn,
                source_id: "impromptu",
                dedup_key: None,
                requests: 1,
                errors_429: 0,
            });
            ingest_usage(&store, &caller, &[ev_shared, ev_priv]).unwrap();
        }
    });

    h1.join().unwrap();
    h2.join().unwrap();

    // Expected final ground truth:
    // 20 shared (upgraded to live: 300+60=360 tok each -> 7200)
    // + 20 priv-a (50+5=55 tok each -> 1100)
    // + 20 priv-b (75+10=85 tok each -> 1700)
    // Total = 60 requests, 10,000 total tokens.
    let store = open_store_path(&db_path).unwrap();
    let tdb = telemetry_store(&store).unwrap();
    for tier in [RollupTier::M1, RollupTier::H1, RollupTier::D1] {
        let rows = query_rollup_tier_rows(&*tdb, tier, 0, None).unwrap();
        let sum_req: i64 = rows.iter().map(|r| r.http_attempts).sum();
        let sum_tok: i64 = rows.iter().map(|r| r.input_uncached + r.cache_read + r.output_visible).sum();
        assert_eq!(sum_req, 60, "tier {:?} request conservation", tier);
        assert_eq!(sum_tok, 10_000, "tier {:?} token conservation", tier);
    }
}

#[test]
fn coarse_tier_boundary_stitching_matches_minute_ground_truth_on_mid_hour_and_mid_day_windows() {
    let dir = TempDir::new().unwrap();
    let store = open_store_path(dir.path().join("store.db")).unwrap();
    let caller = Caller::new("stitch-test");
    // Exact UTC day boundary: 2027-01-15T00:00:00Z
    let base_day = 1_800_000_000_000i64.div_euclid(86_400_000) * 86_400_000;
    let now_ms = base_day + 50 * 86_400_000;

    // 1) H1-tier window [now - 7d + 15m, now - 1d - 20m] (entirely inside 14d M1 retention).
    let h1_since = now_ms - 7 * 86_400_000 + 15 * 60_000;
    let h1_until = now_ms - 86_400_000 - 20 * 60_000;
    let h1_pre_same_hour = now_ms - 7 * 86_400_000 + 5 * 60_000;
    let h1_in_leading = now_ms - 7 * 86_400_000 + 25 * 60_000;
    let h1_interior = now_ms - 4 * 86_400_000 + 10 * 60_000;
    let h1_in_trailing = now_ms - 86_400_000 - 30 * 60_000;
    let h1_post_same_hour = now_ms - 86_400_000 - 5 * 60_000;

    // 2) D1-tier window [base_day + 3h, now - 10d - 2h - 10m] (leading edge in 90d H1 retention,
    //    trailing sub-hour edge in 14d M1 retention -> exact with partial_data=false).
    let d1_since = base_day + 3 * 3_600_000;
    let d1_until = now_ms - 10 * 86_400_000 - 2 * 3_600_000 - 10 * 60_000;
    let d1_pre_same_day = base_day + 3_600_000;
    let d1_in_leading_day = base_day + 5 * 3_600_000;
    let d1_interior_day = base_day + 20 * 86_400_000;
    let d1_in_trailing_day = now_ms - 10 * 86_400_000 - 2 * 3_600_000 - 20 * 60_000;
    let d1_post_same_hour = now_ms - 10 * 86_400_000 - 2 * 3_600_000 - 5 * 60_000;

    let evs = vec![
        sample_ev(SampleSpec {
            id: "h1-pre", ts_ms: h1_pre_same_hour, agent_id: "a1", model: "m1", endpoint: "ep",
            tokens_in: 1_000, tokens_cached: 0, tokens_out: 0, latency_ms: Some(10),
            source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None, requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "h1-in-lead", ts_ms: h1_in_leading, agent_id: "a1", model: "m1", endpoint: "ep",
            tokens_in: 200, tokens_cached: 0, tokens_out: 0, latency_ms: Some(10),
            source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None, requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "h1-mid", ts_ms: h1_interior, agent_id: "a1", model: "m1", endpoint: "ep",
            tokens_in: 300, tokens_cached: 0, tokens_out: 0, latency_ms: Some(10),
            source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None, requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "h1-in-trail", ts_ms: h1_in_trailing, agent_id: "a1", model: "m1", endpoint: "ep",
            tokens_in: 400, tokens_cached: 0, tokens_out: 0, latency_ms: Some(10),
            source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None, requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "h1-post", ts_ms: h1_post_same_hour, agent_id: "a1", model: "m1", endpoint: "ep",
            tokens_in: 2_000, tokens_cached: 0, tokens_out: 0, latency_ms: Some(10),
            source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None, requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "d1-pre", ts_ms: d1_pre_same_day, agent_id: "a1", model: "m1", endpoint: "ep",
            tokens_in: 5_000, tokens_cached: 0, tokens_out: 0, latency_ms: Some(10),
            source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None, requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "d1-in-lead", ts_ms: d1_in_leading_day, agent_id: "a1", model: "m1", endpoint: "ep",
            tokens_in: 100, tokens_cached: 0, tokens_out: 0, latency_ms: Some(10),
            source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None, requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "d1-mid", ts_ms: d1_interior_day, agent_id: "a1", model: "m1", endpoint: "ep",
            tokens_in: 50, tokens_cached: 0, tokens_out: 0, latency_ms: Some(10),
            source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None, requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "d1-in-trail", ts_ms: d1_in_trailing_day, agent_id: "a1", model: "m1", endpoint: "ep",
            tokens_in: 25, tokens_cached: 0, tokens_out: 0, latency_ms: Some(10),
            source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None, requests: 1, errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "d1-post", ts_ms: d1_post_same_hour, agent_id: "a1", model: "m1", endpoint: "ep",
            tokens_in: 7_000, tokens_cached: 0, tokens_out: 0, latency_ms: Some(10),
            source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None, requests: 1, errors_429: 0,
        }),
    ];
    ingest_usage(&store, &caller, &evs).unwrap();

    // H1 window excludes h1-pre (1000) & h1-post (2000), keeping 200+300+400 = 900.
    let rep_h1 = query_usage_summary(UsageQuery {
        store: &store,
        since_ms: h1_since,
        until_ms: Some(h1_until),
        now_ms,
        is_all: false,
        is_peak_hour: false,
        fixed_step_ms: QuotaWindow::W7d.fixed_step_ms(),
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
        model_lookup: &ModelMetaLookup::default(),
    })
    .unwrap();
    assert_eq!(rep_h1.rollup_tier, "1h");
    assert!(!rep_h1.partial_data);
    assert_eq!(rep_h1.summary["tokens_in"], json!(900));
    assert_eq!(rep_h1.summary["requests"], json!(3));

    // D1 window excludes d1-pre (5000) & d1-post (7000), keeping 100+50+25 = 175.
    let rep_d1 = query_usage_summary(UsageQuery {
        store: &store,
        since_ms: d1_since,
        until_ms: Some(d1_until),
        now_ms,
        is_all: false,
        is_peak_hour: false,
        fixed_step_ms: None,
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
        model_lookup: &ModelMetaLookup::default(),
    })
    .unwrap();
    assert_eq!(rep_d1.rollup_tier, "1d");
    assert!(!rep_d1.partial_data);
    assert_eq!(rep_d1.summary["tokens_in"], json!(175));
    assert_eq!(rep_d1.summary["requests"], json!(3));

    // Unaligned H1 boundary outside 14d M1 retention sets `partial_data = true`.
    let rep_old_unaligned = query_usage_summary(UsageQuery {
        store: &store,
        since_ms: now_ms - 30 * 86_400_000 + 15 * 60_000,
        until_ms: Some(now_ms - 10 * 86_400_000),
        now_ms,
        is_all: false,
        is_peak_hour: false,
        fixed_step_ms: QuotaWindow::W30d.fixed_step_ms(),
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
        model_lookup: &ModelMetaLookup::default(),
    })
    .unwrap();
    assert!(rep_old_unaligned.partial_data);
}

#[test]
fn uncapped_rebuild_streams_past_5k_and_preserves_pruned_historical_rollups() {
    let dir = TempDir::new().unwrap();
    let store = open_store_path(dir.path().join("store.db")).unwrap();
    let caller = Caller::new("rebuild-test");
    let now_ms = 1_800_000_000_000i64.div_euclid(86_400_000) * 86_400_000 + 12 * 3_600_000;
    let day_20 = now_ms - 20 * 86_400_000;

    let mut evs = Vec::with_capacity(5_051);
    evs.push(sample_ev(SampleSpec {
        id: "hist-20d", ts_ms: day_20, agent_id: "a1", model: "m1", endpoint: "ep",
        tokens_in: 777, tokens_cached: 0, tokens_out: 0, latency_ms: Some(25),
        source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None, requests: 1, errors_429: 0,
    }));
    for i in 0..5_050i64 {
        evs.push(sample_ev(SampleSpec {
            id: &format!("recent-{i}"),
            ts_ms: now_ms - (i % 1_000) * 1_000,
            agent_id: "a1",
            model: "m1",
            endpoint: "ep",
            tokens_in: 10,
            tokens_cached: 0,
            tokens_out: 0,
            latency_ms: Some(15),
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu",
            dedup_key: None,
            requests: 1,
            errors_429: 0,
        }));
    }
    ingest_usage(&store, &caller, &evs).unwrap();
    let (raw_del, m1_del, _) = prune_usage_rollups(&store, &caller, now_ms).unwrap();
    assert_eq!(raw_del, 1);
    assert_eq!(m1_del, 1);

    // Rebuild with `since_ms = 0` must stream past 5,000 rows and keep `day_20` in 1h/1d rollups.
    rebuild_usage_rollups_from_events(&store, &caller, 0).unwrap();
    let tdb = telemetry_store(&store).unwrap();
    let d1 = query_rollup_tier_rows(&*tdb, RollupTier::D1, 0, None).unwrap();
    let sum_req: i64 = d1.iter().map(|r| r.http_attempts).sum();
    let sum_tok: i64 = d1.iter().map(|r| r.input_uncached).sum();
    assert_eq!(sum_req, 5_051, "all 5050 recent + 1 pruned historical request preserved");
    assert_eq!(sum_tok, 50_500 + 777);

    // Even after all raw events age past 14d retention, rebuild preserves existing historical D1/H1.
    prune_usage_rollups(&store, &caller, now_ms + 15 * 86_400_000).unwrap();
    rebuild_usage_rollups_from_events(&store, &caller, 0).unwrap();
    let d1_after = query_rollup_tier_rows(&*tdb, RollupTier::D1, 0, None).unwrap();
    let sum_after: i64 = d1_after.iter().map(|r| r.http_attempts).sum();
    assert_eq!(sum_after, 5_051, "historical D1 rollups must survive empty-raw rebuild");
}

#[test]
fn rollup_dim_separates_store_local_from_external_impromptu_source() {
    let dir = TempDir::new().unwrap();
    let store = open_store_path(dir.path().join("store.db")).unwrap();
    let caller = Caller::new("store-local-dim");
    let now_ms = 1_800_000_000_000i64;
    let live = sample_ev(SampleSpec {
        id: "live-1", ts_ms: now_ms, agent_id: "worker1", model: "m1", endpoint: "ep",
        tokens_in: 100, tokens_cached: 0, tokens_out: 0, latency_ms: Some(10),
        source_kind: SourceKind::LiveTurn, source_id: "impromptu", dedup_key: None, requests: 1, errors_429: 0,
    });
    let external_collector = sample_ev(SampleSpec {
        id: "ext-1", ts_ms: now_ms, agent_id: "worker1", model: "m1", endpoint: "ep",
        tokens_in: 900, tokens_cached: 0, tokens_out: 0, latency_ms: Some(10),
        source_kind: SourceKind::ProviderSyncApi, source_id: "impromptu_telemetry", dedup_key: None, requests: 1, errors_429: 0,
    });
    ingest_usage(&store, &caller, &[live, external_collector]).unwrap();
    let rep = query_usage_summary(UsageQuery {
        store: &store,
        since_ms: now_ms - 60_000,
        until_ms: Some(now_ms),
        now_ms,
        is_all: false,
        is_peak_hour: false,
        fixed_step_ms: None,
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
        model_lookup: &ModelMetaLookup::default(),
    })
    .unwrap();
    assert_eq!(rep.summary["per_source"]["impromptu"]["total_tokens"], json!(1_000));
    assert_eq!(rep.summary["per_store_agent"]["worker1"]["total_tokens"], json!(100));
}

fn put_legacy_raw_events(store: &Store, caller: &Caller, events: &[UsageEvent]) {
    use impromptu_store::CommitOp;
    use impromptu_telemetry::UsageEventRecord;
    let tdb = telemetry_store(store).unwrap();
    tdb.ensure_record_table::<UsageEventRecord>().unwrap();
    for chunk in events.chunks(250) {
        let ops: Vec<CommitOp> = chunk
            .iter()
            .map(|ev| {
                let rec = UsageEventRecord::from_event(ev).unwrap();
                CommitOp::table_put::<UsageEventRecord>(&caller.principal, &rec, true).unwrap()
            })
            .collect();
        tdb.commit_as(caller, &[], &ops).unwrap();
    }
}

fn basic_report(
    store: &Store,
    since_ms: i64,
    now_ms: i64,
    is_all: bool,
) -> impromptu_telemetry::views::UsageReport {
    query_usage_summary(UsageQuery {
        store,
        since_ms,
        until_ms: None,
        now_ms,
        is_all,
        is_peak_hour: false,
        fixed_step_ms: None,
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
        model_lookup: &ModelMetaLookup::default(),
    })
    .unwrap()
}

fn basic_summary(store: &Store, since_ms: i64, now_ms: i64, is_all: bool) -> serde_json::Value {
    basic_report(store, since_ms, now_ms, is_all).summary
}

#[test]
fn legacy_store_reads_stay_read_only_and_backfill_resumes_newest_first() {
    use impromptu_telemetry::usage_cursors::load_usage_cursors;
    use impromptu_telemetry::{
        rollup_backfill_pending_frontier, rollup_backfill_step, RollupBackfillStep,
    };

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("store.db");
    let store = open_store_path(&db_path).unwrap();
    let caller = Caller::new("human:owner");
    let day_ms = 86_400_000i64;
    let hour_ms = 3_600_000i64;
    let today = 20_800 * day_ms;
    let now_ms = today + 21 * hour_ms + 45 * 60_000;

    let legacy = vec![
        sample_ev(SampleSpec {
            id: "leg-d20",
            ts_ms: today - 20 * day_ms + 6 * hour_ms + 120_000,
            agent_id: "w-old",
            model: "m1",
            endpoint: "ep1",
            tokens_in: 20_000,
            tokens_cached: 0,
            tokens_out: 2_000,
            latency_ms: Some(120),
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu",
            dedup_key: None,
            requests: 1,
            errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "leg-d3-am",
            ts_ms: today - 3 * day_ms + 10 * hour_ms + 60_000,
            agent_id: "w1",
            model: "m1",
            endpoint: "ep1",
            tokens_in: 3_000,
            tokens_cached: 500,
            tokens_out: 300,
            latency_ms: Some(80),
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu",
            dedup_key: None,
            requests: 1,
            errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "leg-d3-pm",
            ts_ms: today - 3 * day_ms + 22 * hour_ms + 180_000,
            agent_id: "w1",
            model: "m2",
            endpoint: "ep1",
            tokens_in: 4_000,
            tokens_cached: 0,
            tokens_out: 400,
            latency_ms: Some(90),
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu",
            dedup_key: None,
            requests: 1,
            errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "leg-d0-am",
            ts_ms: today + 8 * hour_ms + 30_000,
            agent_id: "w2",
            model: "m1",
            endpoint: "ep1",
            tokens_in: 1_000,
            tokens_cached: 0,
            tokens_out: 100,
            latency_ms: Some(40),
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu",
            dedup_key: None,
            requests: 1,
            errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "leg-d0-pm",
            ts_ms: today + 21 * hour_ms + 15 * 60_000,
            agent_id: "w2",
            model: "m1",
            endpoint: "ep1",
            tokens_in: 500,
            tokens_cached: 0,
            tokens_out: 50,
            latency_ms: Some(25),
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu",
            dedup_key: None,
            requests: 1,
            errors_429: 1,
        }),
    ];
    put_legacy_raw_events(&store, &caller, &legacy);

    // Reference store populated purely through incremental `ingest_usage`.
    let ref_dir = TempDir::new().unwrap();
    let ref_store = open_store_path(ref_dir.path().join("store.db")).unwrap();
    ingest_usage(&ref_store, &caller, &legacy).unwrap();
    assert_eq!(rollup_backfill_pending_frontier(&ref_store).unwrap(), None);

    // 1. Read path never performs blocking synchronous backfill or writes rollup/cursor rows, and
    //    truthfully marks un-backfilled rollup windows as `partial_data = true`.
    assert_eq!(
        rollup_backfill_pending_frontier(&store).unwrap(),
        Some(today + 22 * hour_ms)
    );
    let pre_rep = basic_report(&store, now_ms - day_ms, now_ms, false);
    assert!(pre_rep.partial_data);
    assert_eq!(pre_rep.summary["partial_data"], json!(true));
    assert!(pre_rep
        .summary_report
        .warnings
        .iter()
        .any(|w| w.contains("backfilling")));
    let tdb = telemetry_store(&store).unwrap();
    assert!(query_rollup_tier_rows(&*tdb, RollupTier::M1, 0, None).unwrap().is_empty());
    assert!(query_rollup_tier_rows(&*tdb, RollupTier::H1, 0, None).unwrap().is_empty());
    assert!(query_rollup_tier_rows(&*tdb, RollupTier::D1, 0, None).unwrap().is_empty());

    // Retention pruning defers until backfill completes so `leg-d20` (>14d) is never dropped early.
    assert_eq!(prune_usage_rollups(&store, &caller, now_ms).unwrap(), (0, 0, 0));

    // 2. Step 1 materializes `[today + 21h, today + 22h)` first so recent 1h queries are already
    //    complete (`partial_data = false`) while older 24h/30d windows remain flagged partial.
    let s1 = rollup_backfill_step(&store, &caller).unwrap();
    assert!(matches!(
        s1,
        RollupBackfillStep::Advanced { frontier_ts_ms, rows_written }
            if frontier_ts_ms == today + 21 * hour_ms && rows_written > 0
    ));
    let recent_1h = basic_summary(&store, today + 21 * hour_ms, now_ms, false);
    assert_eq!(recent_1h["partial_data"], json!(false));
    assert_eq!(recent_1h["total_tokens"], json!(550));
    let still_partial_24h = basic_summary(&store, now_ms - day_ms, now_ms, false);
    assert_eq!(still_partial_24h["partial_data"], json!(true));
    assert_eq!(still_partial_24h["total_tokens"], json!(550));

    // 3. Step 2 finishes `today` (folds `D1[today]`), advancing frontier to `today`.
    let s2 = rollup_backfill_step(&store, &caller).unwrap();
    assert!(matches!(
        s2,
        RollupBackfillStep::Advanced { frontier_ts_ms, .. } if frontier_ts_ms == today
    ));
    let full_24h = basic_summary(&store, today, now_ms, false);
    assert_eq!(full_24h["partial_data"], json!(false));
    assert_eq!(full_24h["total_tokens"], json!(1_650));

    // 4. Simulate server restart mid-backfill and confirm resume from exact persisted frontier,
    //    skipping empty days/hours in O(1) (3 remaining steps for d3-pm, d3-am, and d20).
    drop(tdb);
    drop(store);
    let reopened = open_store_path(&db_path).unwrap();
    assert_eq!(rollup_backfill_pending_frontier(&reopened).unwrap(), Some(today));
    assert!(
        load_usage_cursors(&reopened).unwrap().is_empty(),
        "internal backfill cursor must never leak into collector file cursors"
    );

    let s3 = rollup_backfill_step(&reopened, &caller).unwrap();
    assert!(matches!(
        s3,
        RollupBackfillStep::Advanced { frontier_ts_ms, .. }
            if frontier_ts_ms == today - 3 * day_ms + 22 * hour_ms
    ));
    let s4 = rollup_backfill_step(&reopened, &caller).unwrap();
    assert!(matches!(
        s4,
        RollupBackfillStep::Advanced { frontier_ts_ms, .. }
            if frontier_ts_ms == today - 3 * day_ms
    ));
    let s5 = rollup_backfill_step(&reopened, &caller).unwrap();
    assert_eq!(s5, RollupBackfillStep::Complete);
    assert_eq!(rollup_backfill_pending_frontier(&reopened).unwrap(), None);
    // Subsequent step is an immediate idempotent `Complete` no-op.
    assert_eq!(
        rollup_backfill_step(&reopened, &caller).unwrap(),
        RollupBackfillStep::Complete
    );
    assert!(load_usage_cursors(&reopened).unwrap().is_empty());

    // 5. All windows (1h, 24h, 7d, 30d, all) match fresh incremental ingestion identically.
    for (since, is_all) in [
        (now_ms - hour_ms, false),
        (now_ms - day_ms, false),
        (now_ms - 7 * day_ms, false),
        (now_ms - 30 * day_ms, false),
        (0, true),
    ] {
        let got_rep = basic_report(&reopened, since, now_ms, is_all);
        let want_rep = basic_report(&ref_store, since, now_ms, is_all);
        assert_eq!(
            got_rep.summary_report.warnings, want_rep.summary_report.warnings,
            "since={since} is_all={is_all}"
        );
        assert_eq!(got_rep.partial_data, want_rep.partial_data, "since={since} is_all={is_all}");
        let (got, want) = (&got_rep.summary, &want_rep.summary);
        assert_eq!(got["partial_data"], want["partial_data"], "since={since} is_all={is_all}");
        assert_eq!(got["total_tokens"], want["total_tokens"], "since={since} is_all={is_all}");
        assert_eq!(got["requests"], want["requests"], "since={since} is_all={is_all}");
        assert_eq!(got["errors_429"], want["errors_429"], "since={since} is_all={is_all}");
        assert!(
            got["source_cursor_watermark_ms"].is_null(),
            "internal backfill cursor must not pollute source_cursor_watermark_ms"
        );
    }

    // 6. Now that backfill is complete, `prune_usage_rollups` drops >14d raw + 1m rows while
    //    preserving `leg-d20` in 1h/1d rollups.
    let (raw_del, m1_del, h1_del) = prune_usage_rollups(&reopened, &caller, now_ms).unwrap();
    assert_eq!((raw_del, m1_del, h1_del), (1, 1, 0));
    let post_prune_all = basic_summary(&reopened, 0, now_ms, true);
    assert_eq!(post_prune_all["total_tokens"], json!(31_350));
    assert_eq!(post_prune_all["requests"], json!(5));
}

#[test]
fn backfill_interleaved_with_live_ingest_and_dedup_upgrade_converges_without_double_count() {
    use impromptu_telemetry::{
        rollup_backfill_pending_frontier, rollup_backfill_step, RollupBackfillStep,
    };

    let dir = TempDir::new().unwrap();
    let store = open_store_path(dir.path().join("store.db")).unwrap();
    let caller = Caller::new("human:owner");
    let day_ms = 86_400_000i64;
    let hour_ms = 3_600_000i64;
    let d0 = 20_810 * day_ms;
    let now_ms = d0 + 18 * hour_ms + 30 * 60_000;

    let legacy = vec![
        sample_ev(SampleSpec {
            id: "leg-d2-h9",
            ts_ms: d0 - 2 * day_ms + 9 * hour_ms + 60_000,
            agent_id: "w1",
            model: "m1",
            endpoint: "ep",
            tokens_in: 1_000,
            tokens_cached: 0,
            tokens_out: 100,
            latency_ms: Some(50),
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu",
            dedup_key: Some("dk-upgrade-d2"),
            requests: 1,
            errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "leg-d1-h10",
            ts_ms: d0 - day_ms + 10 * hour_ms + 60_000,
            agent_id: "w1",
            model: "m1",
            endpoint: "ep",
            tokens_in: 2_000,
            tokens_cached: 0,
            tokens_out: 200,
            latency_ms: Some(60),
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu",
            dedup_key: None,
            requests: 1,
            errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "leg-d1-h16",
            ts_ms: d0 - day_ms + 16 * hour_ms + 60_000,
            agent_id: "w1",
            model: "m1",
            endpoint: "ep",
            tokens_in: 3_000,
            tokens_cached: 0,
            tokens_out: 300,
            latency_ms: Some(70),
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu",
            dedup_key: None,
            requests: 1,
            errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "leg-d0-h12",
            ts_ms: d0 + 12 * hour_ms + 60_000,
            agent_id: "w1",
            model: "m1",
            endpoint: "ep",
            tokens_in: 4_000,
            tokens_cached: 0,
            tokens_out: 400,
            latency_ms: Some(80),
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu",
            dedup_key: None,
            requests: 1,
            errors_429: 0,
        }),
    ];
    put_legacy_raw_events(&store, &caller, &legacy);

    // Live ingest BEFORE backfill starts: (a) new event above frontier, (b) new event in `d1-h16`
    // alongside un-backfilled `leg-d1-h16`, and (c) higher-token replacement of `dk-upgrade-d2`.
    let live_wave_1 = vec![
        sample_ev(SampleSpec {
            id: "live-d0-h18",
            ts_ms: d0 + 18 * hour_ms + 60_000,
            agent_id: "w1",
            model: "m1",
            endpoint: "ep",
            tokens_in: 500,
            tokens_cached: 0,
            tokens_out: 50,
            latency_ms: Some(30),
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu",
            dedup_key: None,
            requests: 1,
            errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "live-d1-h16",
            ts_ms: d0 - day_ms + 16 * hour_ms + 120_000,
            agent_id: "w1",
            model: "m1",
            endpoint: "ep",
            tokens_in: 700,
            tokens_cached: 0,
            tokens_out: 70,
            latency_ms: Some(35),
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu",
            dedup_key: None,
            requests: 1,
            errors_429: 0,
        }),
        sample_ev(SampleSpec {
            id: "live-d2-upgrade",
            ts_ms: d0 - 2 * day_ms + 9 * hour_ms + 60_000,
            agent_id: "w1",
            model: "m1",
            endpoint: "ep",
            tokens_in: 1_500,
            tokens_cached: 0,
            tokens_out: 150,
            latency_ms: Some(45),
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu",
            dedup_key: Some("dk-upgrade-d2"),
            requests: 1,
            errors_429: 0,
        }),
    ];
    let stats_w1 = ingest_usage(&store, &caller, &live_wave_1).unwrap();
    assert_eq!(stats_w1.upgraded, 1, "dk-upgrade-d2 must upgrade legacy row in place");
    // Newly written incremental D1 rows must NOT mask pending legacy backfill.
    assert_eq!(
        rollup_backfill_pending_frontier(&store).unwrap(),
        Some(d0 + 13 * hour_ms)
    );
    assert_eq!(
        basic_summary(&store, 0, now_ms, true)["partial_data"],
        json!(true)
    );

    // Run 2 steps (finishes `d0` and `d1-h16`), then interleave a second live ingest touching
    // BOTH already-backfilled `d0-h12` AND not-yet-backfilled `d1-h10`.
    assert!(matches!(
        rollup_backfill_step(&store, &caller).unwrap(),
        RollupBackfillStep::Advanced { .. }
    ));
    assert!(matches!(
        rollup_backfill_step(&store, &caller).unwrap(),
        RollupBackfillStep::Advanced { .. }
    ));
    ingest_usage(
        &store,
        &caller,
        &[
            sample_ev(SampleSpec {
                id: "live-d0-h12-late",
                ts_ms: d0 + 12 * hour_ms + 180_000,
                agent_id: "w1",
                model: "m1",
                endpoint: "ep",
                tokens_in: 250,
                tokens_cached: 0,
                tokens_out: 25,
                latency_ms: Some(20),
                source_kind: SourceKind::LiveTurn,
                source_id: "impromptu",
                dedup_key: None,
                requests: 1,
                errors_429: 0,
            }),
            sample_ev(SampleSpec {
                id: "live-d1-h10-late",
                ts_ms: d0 - day_ms + 10 * hour_ms + 180_000,
                agent_id: "w1",
                model: "m1",
                endpoint: "ep",
                tokens_in: 350,
                tokens_cached: 0,
                tokens_out: 35,
                latency_ms: Some(22),
                source_kind: SourceKind::LiveTurn,
                source_id: "impromptu",
                dedup_key: None,
                requests: 1,
                errors_429: 0,
            }),
        ],
    )
    .unwrap();

    // Drain remaining backfill steps.
    for _ in 0..8 {
        if rollup_backfill_step(&store, &caller).unwrap() == RollupBackfillStep::Complete {
            break;
        }
    }
    assert_eq!(rollup_backfill_pending_frontier(&store).unwrap(), None);

    // Snapshot all 3 tiers and prove zero diff against a clean full `rebuild_usage_rollups_from_events`.
    let tdb = telemetry_store(&store).unwrap();
    let snap = |tier: RollupTier| query_rollup_tier_rows(&*tdb, tier, 0, None).unwrap();
    let (m1_before, h1_before, d1_before) =
        (snap(RollupTier::M1), snap(RollupTier::H1), snap(RollupTier::D1));
    let rewritten = rebuild_usage_rollups_from_events(&store, &caller, 0).unwrap();
    assert_eq!(rewritten, 0, "incremental backfill + live ingest must equal clean rebuild exactly");
    assert_eq!(m1_before, snap(RollupTier::M1));
    assert_eq!(h1_before, snap(RollupTier::H1));
    assert_eq!(d1_before, snap(RollupTier::D1));

    // Expected total tokens: 1650 (upgraded d2) + 2200 + 385 + 3300 + 770 + 4400 + 275 + 550 = 13_530 across 8 requests.
    let all = basic_summary(&store, 0, now_ms, true);
    assert_eq!(all["partial_data"], json!(false));
    assert_eq!(all["requests"], json!(8));
    assert_eq!(all["total_tokens"], json!(13_530));
}

#[test]
fn scoped_rpc_worker_principal_ingests_and_queries_legacy_store_without_caller_spoof() {
    use impromptu_store::{
        connect_in_process_authenticated_for_test, mint_store_auth_token, MemoryStoreServerOpener,
        SharedStoreOpener, StoreOpenParams, StoreServerAuth,
    };
    use impromptu_telemetry::{
        rollup_backfill_pending_frontier, rollup_backfill_step, RollupBackfillStep,
    };
    use std::sync::Arc;

    let now_ms = 20_820 * 86_400_000i64 + 12 * 3_600_000;
    let secret = [0x42u8; 32];
    let scope = "telemetry-rpc-test";
    let opener = Arc::new(SharedStoreOpener::new(MemoryStoreServerOpener));
    let srv_auth = || {
        StoreServerAuth::with_secret(secret, Some(scope.into())).with_primary_target(":memory:")
    };
    let open_params = || StoreOpenParams {
        target: ":memory:".into(),
        ..Default::default()
    };
    let _keep_seeded = {
        use impromptu_store::StoreServerOpener;
        let opened = opener.open(&open_params()).unwrap();
        impromptu_store::seed_store_owner(opened.backend.as_ref(), "human:owner").unwrap();
        opened
    };
    let owner_tok = mint_store_auth_token(&secret, Some(scope), "human:owner").unwrap();
    let owner_store = Store::from_backend(Arc::new(
        connect_in_process_authenticated_for_test(
            opener.clone(),
            srv_auth(),
            Some(owner_tok),
            open_params(),
        )
        .unwrap(),
    ));
    put_legacy_raw_events(
        &owner_store,
        &Caller::new("human:owner"),
        &[sample_ev(SampleSpec {
            id: "legacy-pre-rpc",
            ts_ms: now_ms - 7_200_000,
            agent_id: "worker-old",
            model: "m1",
            endpoint: "ep",
            tokens_in: 1_200,
            tokens_cached: 0,
            tokens_out: 120,
            latency_ms: Some(40),
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu",
            dedup_key: None,
            requests: 1,
            errors_429: 0,
        })],
    );

    let worker_principal = "agent:worker-task-238";
    let worker_tok = mint_store_auth_token(&secret, Some(scope), worker_principal).unwrap();
    let rpc_store = Store::from_backend(Arc::new(
        connect_in_process_authenticated_for_test(
            opener,
            srv_auth(),
            Some(worker_tok),
            open_params(),
        )
        .unwrap(),
    ));
    let worker_caller = Caller::new(worker_principal);

    // Read path executes zero writes and never impersonates a synthetic caller.
    let s0 = basic_summary(&rpc_store, 0, now_ms, true);
    assert_eq!(s0["partial_data"], json!(true));

    // Scoped worker live `ingest_usage` succeeds under its own principal (no `telemetry-rollup-sync` spoof).
    let stats = ingest_usage(
        &rpc_store,
        &worker_caller,
        &[sample_ev(SampleSpec {
            id: "live-worker-ev",
            ts_ms: now_ms - 60_000,
            agent_id: worker_principal,
            model: "m1",
            endpoint: "ep",
            tokens_in: 300,
            tokens_cached: 0,
            tokens_out: 30,
            latency_ms: Some(15),
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu",
            dedup_key: None,
            requests: 1,
            errors_429: 0,
        })],
    )
    .expect("scoped worker ingest_usage must never spoof synthetic principal");
    assert_eq!(stats.inserted, 1);
    assert!(rollup_backfill_pending_frontier(&rpc_store).unwrap().is_some());

    // Background backfill step likewise attributes every commit strictly to the passed `Caller`.
    assert_eq!(
        rollup_backfill_step(&rpc_store, &worker_caller).unwrap(),
        RollupBackfillStep::Complete
    );
    let s1 = basic_summary(&rpc_store, 0, now_ms, true);
    assert_eq!(s1["partial_data"], json!(false));
    assert_eq!(s1["requests"], json!(2));
    assert_eq!(s1["total_tokens"], json!(1_650));
}

#[test]
fn backfill_heals_partial_pre_cursor_store_and_handles_equal_ts_page_boundary_and_cancel() {
    use impromptu_telemetry::{
        rollup_backfill_pending_frontier, rollup_backfill_step, rollup_backfill_step_paced,
        RollupBackfillStep,
    };
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    let dir = TempDir::new().unwrap();
    let store = open_store_path(dir.path().join("store.db")).unwrap();
    let caller = Caller::new("human:owner");
    let day_ms = 86_400_000i64;
    let hour_ms = 3_600_000i64;
    let d0 = 20_830 * day_ms;
    let shared_ts = d0 - 5 * day_ms + 14 * hour_ms + 12_345;
    let now_ms = d0 + 6 * hour_ms;

    // 5,100 legacy events sharing the EXACT SAME `ts_ms` (exceeding `STORE_QUERY_PAGE_LIMIT = 5,000`)
    // plus one newer event ingested via `ingest_usage` BEFORE the cursor existed (simulated by
    // deleting the cursor row) so `usage_rollup_1d` is non-empty on `d0` while `d0 - 5d` is missing.
    let mut bulk = Vec::with_capacity(5_100);
    for i in 0..5_100 {
        bulk.push(sample_ev(SampleSpec {
            id: &format!("eq-ts-{i:05}"),
            ts_ms: shared_ts,
            agent_id: "w-bulk",
            model: "m1",
            endpoint: "ep",
            tokens_in: 10,
            tokens_cached: 0,
            tokens_out: 0,
            latency_ms: None,
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu",
            dedup_key: None,
            requests: 1,
            errors_429: 0,
        }));
    }
    put_legacy_raw_events(&store, &caller, &bulk);
    ingest_usage(
        &store,
        &caller,
        &[sample_ev(SampleSpec {
            id: "partial-d0",
            ts_ms: d0 + 2 * hour_ms,
            agent_id: "w-new",
            model: "m1",
            endpoint: "ep",
            tokens_in: 99,
            tokens_cached: 0,
            tokens_out: 0,
            latency_ms: None,
            source_kind: SourceKind::LiveTurn,
            source_id: "impromptu",
            dedup_key: None,
            requests: 1,
            errors_429: 0,
        })],
    )
    .unwrap();
    // Delete the cursor row to simulate a pre-cursor store with partial recent `1d` rows only.
    {
        use impromptu_store::CommitOp;
        use impromptu_telemetry::usage_cursors::UsageSourceCursor;
        let tdb = telemetry_store(&store).unwrap();
        tdb.commit_as(
            &caller,
            &[],
            &[CommitOp::table_delete::<UsageSourceCursor>(
                &caller.principal,
                "__system:usage_rollup_backfill_v1",
                true,
            )],
        )
        .unwrap();
    }

    assert_eq!(
        rollup_backfill_pending_frontier(&store).unwrap(),
        Some(d0 + 3 * hour_ms),
        "partial recent D1 rows must not mask older un-backfilled raw usage_events"
    );

    // Pre-cancelled step exits immediately without advancing or corrupting state.
    let cancelled = AtomicBool::new(true);
    assert_eq!(
        rollup_backfill_step_paced(&store, &caller, Duration::ZERO, &cancelled).unwrap(),
        RollupBackfillStep::Cancelled
    );
    assert_eq!(
        rollup_backfill_pending_frontier(&store).unwrap(),
        Some(d0 + 3 * hour_ms)
    );

    // Two uncancelled steps drain `d0` and `d0 - 5d` (all 5,100 identical-`ts_ms` rows preserved).
    assert!(matches!(
        rollup_backfill_step(&store, &caller).unwrap(),
        RollupBackfillStep::Advanced { frontier_ts_ms, .. } if frontier_ts_ms == d0
    ));
    assert_eq!(
        rollup_backfill_step(&store, &caller).unwrap(),
        RollupBackfillStep::Complete
    );
    assert_eq!(rollup_backfill_pending_frontier(&store).unwrap(), None);

    let all = basic_summary(&store, 0, now_ms, true);
    assert_eq!(all["partial_data"], json!(false));
    assert_eq!(all["requests"], json!(5_101));
    assert_eq!(all["total_tokens"], json!(51_099));

    // Even if the cursor is removed after full coverage, the pre-cursor horizon check returns `None` in O(1).
    {
        use impromptu_store::CommitOp;
        use impromptu_telemetry::usage_cursors::UsageSourceCursor;
        let tdb = telemetry_store(&store).unwrap();
        tdb.commit_as(
            &caller,
            &[],
            &[CommitOp::table_delete::<UsageSourceCursor>(
                &caller.principal,
                "__system:usage_rollup_backfill_v1",
                true,
            )],
        )
        .unwrap();
    }
    assert_eq!(rollup_backfill_pending_frontier(&store).unwrap(), None);
}

#[test]
fn coalesced_24h_and_36h_m1_summary_matches_uncoalesced_series_subwindows() {
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("human:owner");
    // Unaligned timestamp (`14:23:30`) exercising left edge, interior hours, 24h boundary split,
    // 1h boundary, and 5m active window simultaneously.
    let now_ms = 20_820 * 86_400_000i64 + 14 * 3_600_000 + 23 * 60_000 + 30_000;
    let specs: &[(&str, i64, &str, &str, u64)] = &[
        ("e-35h", now_ms - 35 * 3_600_000, "w-old", "src-old", 1_000),
        // Inside the `now - 24h` hour (`14:00..15:00` yesterday), one just outside 24h, one just inside.
        ("e-24h-out", now_ms - 86_400_000 - 120_000, "w-24-out", "src-pre24", 2_000),
        ("e-24h-in", now_ms - 86_400_000 + 120_000, "w-24-in", "src-in24", 3_000),
        ("e-12h", now_ms - 12 * 3_600_000, "w-mid", "src-mid", 4_000),
        // Inside the `now - 1h` hour (`13:00..14:00` today), one just outside 1h, one just inside.
        ("e-1h-out", now_ms - 3_600_000 - 120_000, "w-1h-out", "src-in24", 5_000),
        ("e-1h-in", now_ms - 3_600_000 + 120_000, "w-1h-in", "src-in24", 6_000),
        ("e-2m", now_ms - 120_000, "w-5m", "src-live", 7_000),
    ];
    let events: Vec<UsageEvent> = specs
        .iter()
        .map(|(id, ts, ag, src, tok)| {
            sample_ev(SampleSpec {
                id,
                ts_ms: *ts,
                agent_id: ag,
                model: "m1",
                endpoint: "ep",
                tokens_in: *tok,
                tokens_cached: 0,
                tokens_out: 0,
                latency_ms: Some(120),
                source_kind: SourceKind::LiveTurn,
                source_id: src,
                dedup_key: None,
                requests: 1,
                errors_429: 0,
            })
        })
        .collect();
    ingest_usage(&store, &caller, &events).unwrap();

    let empty_models = HashMap::new();
    let empty_lookup = ModelMetaLookup::default();
    for (label, since_ms, expected_total, expected_24h, expected_1h) in [
        ("24h", now_ms - 86_400_000, 25_000u64, 25_000u64, 13_000u64),
        ("36h", now_ms - 36 * 3_600_000, 28_000u64, 25_000u64, 13_000u64),
    ] {
        let make_q = |step: Option<i64>| UsageQuery {
            store: &store,
            since_ms,
            until_ms: None,
            now_ms,
            is_all: false,
            is_peak_hour: false,
            fixed_step_ms: step,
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
            agent_models: &empty_models,
            model_lookup: &empty_lookup,
        };
        let coalesced = query_usage_summary(make_q(None)).unwrap();
        // 15m fixed_step series fetches pure `1m` rows without hour coalescing — exact oracle.
        let pure_m1 = query_usage_series(make_q(Some(900_000))).unwrap();
        assert_eq!(coalesced.rollup_tier, "1m", "{label}");
        assert_eq!(coalesced.summary_report.tokens.total, expected_total, "{label}");
        let sum_map = |key: &str| -> u64 {
            coalesced.summary[key]
                .as_object()
                .unwrap()
                .values()
                .filter_map(|v| v["total_tokens"].as_u64())
                .sum()
        };
        assert_eq!(sum_map("per_bucket_1h"), expected_1h, "{label} 1h");
        assert_eq!(sum_map("per_source_24h"), expected_24h, "{label} 24h");
        assert_eq!(coalesced.summary["active_agents_now"], json!(["w-5m"]), "{label} 5m");
        assert_eq!(
            coalesced.summary["recent_agents_24h"],
            json!(["w-1h-in", "w-1h-out", "w-24-in", "w-5m", "w-mid"]),
            "{label} 24h agents"
        );
        assert_eq!(coalesced.summary, pure_m1.summary, "{label} summary parity");
        assert_eq!(coalesced.rows.len(), pure_m1.rows.len(), "{label} rows parity");
        for (a, b) in coalesced.rows.iter().zip(pure_m1.rows.iter()) {
            assert_eq!((&a.key, a.tokens.total, a.requests.http_attempts, a.last_ts_ms),
                       (&b.key, b.tokens.total, b.requests.http_attempts, b.last_ts_ms),
                       "{label} row {}", a.key);
        }
        // Hour-step series also coalesces and matches exact hour totals.
        let h1_series = query_usage_series(make_q(Some(3_600_000))).unwrap();
        let series_tok: u64 = h1_series
            .trace_buckets
            .iter()
            .filter_map(|b| b["total_tokens"].as_u64())
            .sum();
        assert_eq!(series_tok, expected_total, "{label} 1h-step series conservation");
    }
}
