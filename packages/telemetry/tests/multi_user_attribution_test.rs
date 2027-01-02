use impromptu_store::{in_memory_store, open_store_path, Caller, StoreBackendExt};
use impromptu_telemetry::views::{
    query_usage_events_by_filter, query_usage_series, query_usage_summary, UsageEventsFilter,
    UsageQuery,
};
use impromptu_telemetry::{
    build_live_usage_event_attributed, ensure_usage_events_tables, extract_attribution_from_json,
    ingest_quota, ingest_usage, ingest_usage_attributed, project_quota_profile_rollups,
    query_quota_profiles_with_burn, query_rollup_tier_rows, query_usage_events_filtered,
    query_usage_events_filtered_attributed, rebuild_usage_rollups_from_events,
    scan_usage_events_filtered, telemetry_store, AttributedUsageEvent, BillingScope, CallOutcome,
    CapabilityValue, ContextTier, GuardrailAxis, GuardrailAxisKind, GuardrailCompleteness,
    LiveEventContext, ModelTargetRef, ObservationProvenance, QuotaConstraint, QuotaPoolKind,
    QuotaProfile, QuotaScope, RollupTier, SharingScope, SourceKind, TokenUsage, UnavailableReason,
    UsageAttribution, UsageEvent, UsageEventQuery, UsageEventRecord, DEFAULT_USAGE_WINDOW_MS,
};
use serde_json::json;
use std::collections::HashMap;
use tempfile::TempDir;

fn mk_event(
    event_id: &str,
    dedup_key: Option<&str>,
    ts_ms: i64,
    agent_id: &str,
    source_kind: SourceKind,
    tokens: (u64, u64),
    requests: u64,
) -> UsageEvent {
    let (tokens_in, tokens_out) = tokens;
    UsageEvent {
        event_id: event_id.into(),
        dedup_key: dedup_key.map(str::to_string),
        ts_ms,
        provenance: ObservationProvenance {
            source_kind,
            source_id: if source_kind == SourceKind::LiveTurn {
                "live".into()
            } else {
                "backfill_trace".into()
            },
            precedence: source_kind.default_precedence(),
            host: "local".into(),
            agent_id: agent_id.into(),
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: "cloud_a".into(),
            endpoint: "api".into(),
            bucket_key: "cloud_a:api:default".into(),
            model: "cloud_a:model-1".into(),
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
            http_attempts: requests,
            completed_turns: requests,
            ..Default::default()
        },
    }
}

#[test]
fn usage_event_record_and_rollups_persist_attribution_with_serde_backcompat() {
    let dir = TempDir::new().unwrap();
    let store = open_store_path(dir.path().join("personal.db")).unwrap();
    let caller = Caller::new("agent:alice--lead");
    ensure_usage_events_tables(&store).unwrap();

    // Legacy JSON without attribution fields deserializes cleanly via #[serde(default)].
    let raw_legacy = json!({
        "event_id": "legacy-1",
        "ts_ms": 1_700_000_000_000i64,
        "provenance": { "source_kind": "live_turn", "source_id": "live", "precedence": 3, "host": "h1", "agent_id": "alice" },
        "target": { "provider": "cloud_a", "endpoint": "api", "bucket_key": "cloud_a:api:default", "model": "m1" },
        "tokens": { "input_uncached": 100, "output_visible": 50 },
        "outcome": { "http_attempts": 1, "completed_turns": 1 }
    });
    let decoded: AttributedUsageEvent = serde_json::from_value(raw_legacy).unwrap();
    assert!(decoded.attribution.is_empty());

    let ts = 1_700_000_120_000i64;
    let base_ev = mk_event(
        "ev-transcript-1",
        Some("turn-dedup-1"),
        ts,
        "alice--lead",
        SourceKind::HarnessTranscript,
        (200, 50),
        1,
    );
    let attr_personal = UsageAttribution {
        store_uid: Some("store-shared-1".into()),
        initiating_principal: Some("human:alice".into()),
        controller_principal: Some("human:alice".into()),
        billing_scope: Some(BillingScope::Personal),
    };
    ingest_usage_attributed(
        &store,
        &caller,
        &[AttributedUsageEvent::with_attribution(base_ev, attr_personal)],
    )
    .unwrap();

    // Upgrade via LiveTurn on the same dedup_key with team billing_scope; rollup must replace cleanly.
    let live_ev = mk_event(
        "ev-live-1",
        Some("turn-dedup-1"),
        ts,
        "alice--lead",
        SourceKind::LiveTurn,
        (400, 100),
        1,
    );
    let attr_team = UsageAttribution {
        store_uid: Some("store-shared-1".into()),
        initiating_principal: Some("human:bob".into()),
        controller_principal: Some("human:alice".into()),
        billing_scope: Some(BillingScope::Team),
    };
    let stats = ingest_usage_attributed(
        &store,
        &caller,
        &[AttributedUsageEvent::with_attribution(live_ev, attr_team.clone())],
    )
    .unwrap();
    assert_eq!(stats.upgraded, 1);

    let tstore = telemetry_store(&store).unwrap();
    let rec = tstore.try_table_get::<UsageEventRecord>("ev-live-1").unwrap().unwrap();
    assert_eq!(rec.store_uid.as_deref(), Some("store-shared-1"));
    assert_eq!(rec.initiating_principal.as_deref(), Some("human:bob"));
    assert_eq!(rec.controller_principal.as_deref(), Some("human:alice"));
    assert_eq!(rec.billing_scope.as_deref(), Some("team"));

    for tier in [RollupTier::M1, RollupTier::H1, RollupTier::D1] {
        let rows = query_rollup_tier_rows(&*tstore, tier, 0, None).unwrap();
        assert_eq!(rows.len(), 1, "expected 1 rollup row for {tier:?}");
        assert_eq!(rows[0].store_uid.as_deref(), Some("store-shared-1"));
        assert_eq!(rows[0].initiating_principal.as_deref(), Some("human:bob"));
        assert_eq!(rows[0].controller_principal.as_deref(), Some("human:alice"));
        assert_eq!(rows[0].billing_scope.as_deref(), Some("team"));
        assert_eq!(rows[0].input_uncached, 400);
        assert_eq!(rows[0].output_visible, 100);
    }

    // Rebuild rollups from raw usage_events must preserve attribution columns.
    rebuild_usage_rollups_from_events(&store, &caller, 0).unwrap();
    let rebuilt_d1 = query_rollup_tier_rows(&*tstore, RollupTier::D1, 0, None).unwrap();
    assert_eq!(rebuilt_d1.len(), 1);
    assert_eq!(rebuilt_d1[0].billing_scope.as_deref(), Some("team"));
    assert_eq!(rebuilt_d1[0].initiating_principal.as_deref(), Some("human:bob"));

    // Personal store still returns personal + team events via query_usage_events_filtered_attributed.
    let rows = query_usage_events_filtered_attributed(&store, &UsageEventQuery::default()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].attribution, attr_team);
}

#[test]
fn shared_store_observatory_hides_personal_legacy_and_foreign_store_rows() {
    let store = in_memory_store();
    store.seed_owner("human:alice").unwrap();
    store.seed_owner("human:bob").unwrap();
    let store_uid = store.sync_meta().unwrap().store_uid;
    assert!(!store_uid.is_empty());

    let caller = Caller::new("agent:alice--lead");
    ensure_usage_events_tables(&store).unwrap();

    let now_ms = 1_700_000_600_000i64;
    let ev_ts = now_ms - 60_000;

    // 1. Authorized team usage for THIS Shared Store -> MUST BE VISIBLE (1_200 tokens, 2 reqs).
    let team_ev = mk_event(
        "team-own",
        Some("dk-team-own"),
        ev_ts,
        "alice--lead",
        SourceKind::LiveTurn,
        (900, 300),
        2,
    );
    let team_attr = UsageAttribution {
        store_uid: Some(store_uid.clone()),
        initiating_principal: Some("human:bob".into()),
        controller_principal: Some("human:alice".into()),
        billing_scope: Some(BillingScope::Team),
    };

    // 2. Personal usage -> MUST BE INVISIBLE on Shared Store Observatory.
    let personal_ev = mk_event(
        "personal-leak",
        Some("dk-personal"),
        ev_ts,
        "alice--lead",
        SourceKind::LiveTurn,
        (4_000, 1_000),
        5,
    );
    let personal_attr = UsageAttribution {
        store_uid: Some(store_uid.clone()),
        initiating_principal: Some("human:alice".into()),
        controller_principal: Some("human:alice".into()),
        billing_scope: Some(BillingScope::Personal),
    };

    // 3. Unattributed legacy usage (billing_scope = None) -> MUST BE INVISIBLE fail-closed.
    let legacy_ev = mk_event(
        "legacy-unattributed",
        Some("dk-legacy"),
        ev_ts,
        "alice--lead",
        SourceKind::LiveTurn,
        (6_000, 1_000),
        7,
    );

    // 4. Team usage from a DIFFERENT store_uid -> MUST BE INVISIBLE.
    let foreign_ev = mk_event(
        "foreign-team",
        Some("dk-foreign"),
        ev_ts,
        "alice--lead",
        SourceKind::LiveTurn,
        (8_000, 1_000),
        9,
    );
    let foreign_attr = UsageAttribution {
        store_uid: Some("other-store-uid-999".into()),
        initiating_principal: Some("human:carol".into()),
        controller_principal: Some("human:carol".into()),
        billing_scope: Some(BillingScope::Team),
    };

    // 5. Team-billed row missing `store_uid` (`store_uid: None`) -> MUST BE INVISIBLE on Shared Store with known `store_uid`.
    let missing_uid_team_ev = mk_event(
        "team-missing-uid",
        Some("dk-team-missing-uid"),
        ev_ts,
        "alice--lead",
        SourceKind::LiveTurn,
        (5_000, 500),
        4,
    );
    let missing_uid_team_attr = UsageAttribution {
        store_uid: None,
        initiating_principal: Some("human:bob".into()),
        controller_principal: Some("human:alice".into()),
        billing_scope: Some(BillingScope::Team),
    };

    ingest_usage_attributed(
        &store,
        &caller,
        &[
            AttributedUsageEvent::with_attribution(team_ev, team_attr),
            AttributedUsageEvent::with_attribution(personal_ev, personal_attr),
            AttributedUsageEvent::from_event(legacy_ev.clone()),
            AttributedUsageEvent::with_attribution(foreign_ev, foreign_attr),
            AttributedUsageEvent::with_attribution(missing_uid_team_ev, missing_uid_team_attr),
        ],
    )
    .unwrap();
    // Also exercise plain `ingest_usage` (unattributed) so no leak via legacy ingest path.
    let legacy_ev2 = mk_event(
        "legacy-unattributed-2",
        Some("dk-legacy-2"),
        ev_ts,
        "alice--lead",
        SourceKind::LiveTurn,
        (1_000, 500),
        3,
    );
    ingest_usage(&store, &caller, &[legacy_ev2]).unwrap();

    // Raw event queries on Shared Store only see `team-own`.
    let filtered = query_usage_events_filtered(&store, &UsageEventQuery::default()).unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].event_id, "team-own");

    let by_filter = query_usage_events_by_filter(
        &store,
        &UsageEventsFilter { since_ms: 0, ..Default::default() },
    )
    .unwrap();
    assert_eq!(by_filter.len(), 1);
    assert_eq!(by_filter[0].event_id, "team-own");

    let mut scanned = Vec::new();
    scan_usage_events_filtered(&store, &UsageEventQuery::default(), |ev| {
        scanned.push(ev.event_id);
        Ok(())
    })
    .unwrap();
    assert_eq!(scanned, vec!["team-own".to_string()]);

    // Observatory rollup queries (`1h` / `1m` / `all` / series) ONLY reflect `team-own`!
    let empty_agents = HashMap::new();
    let empty_lookup = Default::default();
    let mk_q = |since_ms: i64, is_all: bool| UsageQuery {
        store: &store,
        now_ms,
        since_ms,
        until_ms: None,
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
        agent_models: &empty_agents,
        model_lookup: &empty_lookup,
        fallback_earliest_ms: None,
    };

    let summary_24h = query_usage_summary(mk_q(now_ms - DEFAULT_USAGE_WINDOW_MS, false)).unwrap();
    assert_eq!(summary_24h.summary_report.requests.http_attempts, 2);
    assert_eq!(summary_24h.summary_report.tokens.total, 1_200);

    let series_24h = query_usage_series(mk_q(now_ms - DEFAULT_USAGE_WINDOW_MS, false)).unwrap();
    assert_eq!(series_24h.summary_report.requests.http_attempts, 2);
    assert_eq!(series_24h.summary_report.tokens.total, 1_200);

    let summary_all = query_usage_summary(mk_q(0, true)).unwrap();
    assert_eq!(summary_all.summary_report.requests.http_attempts, 2);
    assert_eq!(summary_all.summary_report.tokens.total, 1_200);

    // `query_quota_profiles_with_burn` must aggregate ONLY `team-own` (2 reqs / 60s = 0.0333 QPS),
    // never personal / unattributed / foreign / missing-store_uid rows!
    let profile = QuotaProfile {
        bucket_key: "cloud_a:api:default".into(),
        provider: "cloud_a".into(),
        surface: "api".into(),
        bucket_id: "default".into(),
        rollup_group: None,
        display_name: "Default".into(),
        pool_kind: QuotaPoolKind::Slot,
        sharing_scope: SharingScope::SharedPool,
        stale_after_ms: 300_000,
        updated_ms: now_ms,
        errors_429_tracked: true,
        circuit_open_until_ms: None,
        constraints: vec![QuotaConstraint::SharedPoolGuardrail {
            id: "g".into(),
            window_ms: 60_000,
            require_overload: false,
            endpoint_overloaded: None,
            overload_error_rate: None,
            volume_floor_met: None,
            would_trigger: Some(false),
            clamp_hours: None,
            completeness: GuardrailCompleteness::LocalOnly,
            upstream_lag_ms: None,
            sample_ts_ms: Some(now_ms),
            axes: vec![GuardrailAxis {
                axis: GuardrailAxisKind::Qps,
                unit: Some("qps".into()),
                local_mine: CapabilityValue::unavailable(UnavailableReason::ProviderDoesNotReport),
                account_mine: CapabilityValue::unavailable(UnavailableReason::CollectorOnly),
                pool_total: CapabilityValue::reported(10.0, now_ms),
                share: CapabilityValue::unavailable(UnavailableReason::CollectorOnly),
                limit_share: Some(0.5),
                min_floor: None,
            }],
        }],
        health_signals: None,
        meta: None,
    };
    ingest_quota(&store, &caller, &[profile], &[]).unwrap();
    let hydrated = query_quota_profiles_with_burn(&store, now_ms).unwrap();
    let qps = match &hydrated[0].constraints[0] {
        QuotaConstraint::SharedPoolGuardrail { axes, .. } => axes[0].local_mine.value().copied(),
        _ => None,
    };
    let expected_qps = ((2.0_f64 / 60.0_f64) * 10_000.0_f64).round() / 10_000.0_f64;
    assert_eq!(qps, Some(expected_qps), "burn leaked non-team rows");

    // When `trusted` is present without `billing_scope`, untrusted top-level `billing_scope = "team"`
    // cannot promote a turn into Shared Store Observatory.
    let trusted_no_billing = json!({ "turn_store": { "origin_uid": "shared-uid", "initiating_principal": "human:bob" } });
    let spoofed_billing_payload = json!({ "billing_scope": "team", "store_uid": "other-uid" });
    let safe_attr = extract_attribution_from_json(Some(&trusted_no_billing));
    assert_eq!(safe_attr.billing_scope, None);
    assert_eq!(safe_attr.store_uid.as_deref(), Some("shared-uid"));
    let safe_ev =
        build_live_usage_event_attributed(&sample_live_ctx(), &safe_attr, &spoofed_billing_payload);
    assert_eq!(safe_ev.attribution, safe_attr);
}

#[test]
fn extract_attribution_prefers_trusted_turn_store_and_quota_profile_projects_scope() {
    let trusted = json!({
        "turn_store": {
            "origin_uid": "trusted-store-uid",
            "initiating_principal": "human:bob"
        },
        "controller_principal": "human:alice",
        "billing_scope": "team"
    });
    let spoofed_payload = json!({
        "store_uid": "spoofed-uid",
        "initiating_principal": "human:alice",
        "controller_principal": "human:mallory",
        "billing_scope": "personal",
        "model": "cloud_a:model-1",
        "tokens_in": 100,
        "tokens_out": 20
    });
    let attr = extract_attribution_from_json(Some(&trusted));
    assert_eq!(attr.store_uid.as_deref(), Some("trusted-store-uid"));
    assert_eq!(attr.initiating_principal.as_deref(), Some("human:bob"));
    assert_eq!(attr.controller_principal.as_deref(), Some("human:alice"));
    assert_eq!(attr.billing_scope, Some(BillingScope::Team));

    let ctx = LiveEventContext {
        ts_ms: 1_700_000_000_000,
        host: "host-a",
        agent_id: "alice--lead",
        role: Some("lead"),
        session_id: Some("sess-1"),
        task_id: None,
        turn_seq: Some(1),
        model_hint: Some("cloud_a:model-1"),
        model_row: None,
        agent_row: None,
        is_error_event: false,
    };
    let ev = build_live_usage_event_attributed(&ctx, &attr, &spoofed_payload);
    assert_eq!(ev.attribution, attr);

    let prof = QuotaProfile {
        bucket_key: "cloud_a:api:team".into(),
        provider: "cloud_a".into(),
        surface: "api".into(),
        bucket_id: "team".into(),
        rollup_group: None,
        display_name: "Team Pool".into(),
        pool_kind: QuotaPoolKind::Account,
        sharing_scope: SharingScope::SharedPool,
        stale_after_ms: 300_000,
        updated_ms: 1_700_000_000_000,
        errors_429_tracked: true,
        circuit_open_until_ms: None,
        constraints: vec![],
        health_signals: None,
        meta: None,
    }
    .with_quota_scope(QuotaScope::PersonalCapped);
    assert_eq!(prof.quota_scope(), QuotaScope::PersonalCapped);
    let projected = project_quota_profile_rollups(&[prof], &json!({}), 1_700_000_000_000);
    assert_eq!(projected[0]["quota_scope"], "personal_capped");
}

fn sample_live_ctx() -> LiveEventContext<'static> {
    LiveEventContext {
        ts_ms: 1_700_000_000_000,
        host: "host-a",
        agent_id: "alice--lead",
        role: Some("lead"),
        session_id: Some("sess-1"),
        task_id: None,
        turn_seq: Some(1),
        model_hint: Some("cloud_a:model-1"),
        model_row: None,
        agent_row: None,
        is_error_event: false,
    }
}

#[test]
fn extract_attribution_rejects_absent_or_malformed_trusted_and_preserves_precedence() {
    assert_eq!(extract_attribution_from_json(None), UsageAttribution::default());
    for bad in [
        json!(null),
        json!("x"),
        json!([]),
        json!(123),
        json!(true),
        json!({}),
        json!({"turn_store": "bad", "billing_scope": "team", "store_uid": "u"}),
        json!({"turn_store": [], "billing_scope": "team", "store_uid": "u"}),
        json!({"turn_store": 42, "billing_scope": "team", "store_uid": "u"}),
        json!({"turn_store": false, "billing_scope": "team", "store_uid": "u"}),
    ] {
        assert_eq!(
            extract_attribution_from_json(Some(&bad)),
            UsageAttribution::default(),
            "expected default attribution for {bad}"
        );
    }

    // Explicit null `turn_store` is treated as absent rather than malformed.
    let null_ts = json!({
        "turn_store": null,
        "store_uid": "  t-uid  ",
        "initiating_principal": " human:bob ",
        "controller_principal": " human:alice ",
        "billing_scope": " team "
    });
    assert_eq!(
        extract_attribution_from_json(Some(&null_ts)),
        UsageAttribution {
            store_uid: Some("t-uid".into()),
            initiating_principal: Some("human:bob".into()),
            controller_principal: Some("human:alice".into()),
            billing_scope: Some(BillingScope::Team),
        }
    );

    // `store_uid`: turn_store.origin_uid -> turn_store.store_uid -> trusted.store_uid -> trusted.origin_uid.
    for (input, expected) in [
        (
            json!({
                "turn_store": {"origin_uid": "ts-o", "store_uid": "ts-s"},
                "store_uid": "t-s",
                "origin_uid": "t-o"
            }),
            Some("ts-o"),
        ),
        (
            json!({
                "turn_store": {"origin_uid": null, "store_uid": "ts-s"},
                "store_uid": "t-s",
                "origin_uid": "t-o"
            }),
            Some("ts-s"),
        ),
        (
            json!({
                "turn_store": {"origin_uid": null, "store_uid": null},
                "store_uid": "t-s",
                "origin_uid": "t-o"
            }),
            Some("t-s"),
        ),
        (
            json!({
                "turn_store": {"origin_uid": null, "store_uid": null},
                "store_uid": null,
                "origin_uid": "t-o"
            }),
            Some("t-o"),
        ),
        (json!({"turn_store": {"origin_uid": 123}, "store_uid": "t-s"}), None),
    ] {
        assert_eq!(
            extract_attribution_from_json(Some(&input)).store_uid.as_deref(),
            expected,
            "store_uid precedence for {input}"
        );
    }

    // `initiating_principal`: turn_store -> trusted (ignoring explicit null).
    assert_eq!(
        extract_attribution_from_json(Some(&json!({
            "turn_store": {"initiating_principal": "human:ts"},
            "initiating_principal": "human:top"
        })))
        .initiating_principal
        .as_deref(),
        Some("human:ts")
    );
    assert_eq!(
        extract_attribution_from_json(Some(&json!({
            "turn_store": {"initiating_principal": null},
            "initiating_principal": "human:top"
        })))
        .initiating_principal
        .as_deref(),
        Some("human:top")
    );

    // `controller_principal`: trusted -> turn_store (ignoring explicit null).
    assert_eq!(
        extract_attribution_from_json(Some(&json!({
            "controller_principal": "human:top",
            "turn_store": {"controller_principal": "human:ts"}
        })))
        .controller_principal
        .as_deref(),
        Some("human:top")
    );
    assert_eq!(
        extract_attribution_from_json(Some(&json!({
            "controller_principal": null,
            "turn_store": {"controller_principal": "human:ts"}
        })))
        .controller_principal
        .as_deref(),
        Some("human:ts")
    );

    // `billing_scope`: trusted -> turn_store (ignoring explicit null and invalid strings).
    for (input, expected) in [
        (
            json!({"billing_scope": "personal", "turn_store": {"billing_scope": "team"}}),
            Some(BillingScope::Personal),
        ),
        (
            json!({"billing_scope": "team", "turn_store": {"billing_scope": "personal"}}),
            Some(BillingScope::Team),
        ),
        (
            json!({"billing_scope": null, "turn_store": {"billing_scope": "team"}}),
            Some(BillingScope::Team),
        ),
        (json!({"billing_scope": "enterprise"}), None),
        (json!({"turn_store": {"billing_scope": "enterprise"}}), None),
        (
            json!({"billing_scope": "enterprise", "turn_store": {"billing_scope": "team"}}),
            None,
        ),
    ] {
        assert_eq!(
            extract_attribution_from_json(Some(&input)).billing_scope,
            expected,
            "billing_scope precedence for {input}"
        );
    }
}

#[test]
fn build_live_usage_event_attributed_normalizes_without_payload_backfill() {
    let ctx = sample_live_ctx();
    let spoofed = json!({
        "store_uid": "spoof-uid",
        "origin_uid": "spoof-origin",
        "initiating_principal": "human:eve",
        "controller_principal": "human:mallory",
        "billing_scope": "team",
        "model": "cloud_a:model-1",
        "tokens_in": 10,
        "tokens_out": 5
    });

    let safe_attr = UsageAttribution {
        store_uid: Some("shared-uid".into()),
        initiating_principal: Some("human:bob".into()),
        controller_principal: None,
        billing_scope: None,
    };
    let ev = build_live_usage_event_attributed(&ctx, &safe_attr, &spoofed);
    assert_eq!(ev.attribution, safe_attr);

    let empty_ev = build_live_usage_event_attributed(&ctx, &UsageAttribution::default(), &spoofed);
    assert_eq!(empty_ev.attribution, UsageAttribution::default());

    let origin_only_payload = json!({"origin_uid": "spoof-origin", "billing_scope": "team"});
    let origin_ev =
        build_live_usage_event_attributed(&ctx, &UsageAttribution::default(), &origin_only_payload);
    assert_eq!(origin_ev.attribution, UsageAttribution::default());

    let padded = UsageAttribution {
        store_uid: Some("  uid-1  ".into()),
        initiating_principal: Some("   ".into()),
        controller_principal: Some("  human:alice ".into()),
        billing_scope: None,
    };
    let padded_ev = build_live_usage_event_attributed(&ctx, &padded, &spoofed);
    assert_eq!(
        padded_ev.attribution,
        UsageAttribution {
            store_uid: Some("uid-1".into()),
            initiating_principal: None,
            controller_principal: Some("human:alice".into()),
            billing_scope: None,
        }
    );
}

#[derive(Clone)]
enum SyncMetaMode {
    Error(String),
    OverrideUid(String),
}

struct SyncMetaSpyBackend {
    inner: std::sync::Arc<dyn impromptu_store::StoreBackend>,
    calls: std::sync::atomic::AtomicUsize,
    mode: std::sync::Mutex<SyncMetaMode>,
}

impl SyncMetaSpyBackend {
    fn wrap(
        base: &impromptu_store::Store,
        mode: SyncMetaMode,
    ) -> (std::sync::Arc<Self>, impromptu_store::Store) {
        let spy = std::sync::Arc::new(Self {
            inner: std::sync::Arc::clone(base.backend()),
            calls: std::sync::atomic::AtomicUsize::new(0),
            mode: std::sync::Mutex::new(mode),
        });
        let store = impromptu_store::Store::from_backend(spy.clone());
        spy.calls.store(0, std::sync::atomic::Ordering::SeqCst);
        (spy, store)
    }

    fn set_mode(&self, mode: SyncMetaMode) {
        *self.mode.lock().unwrap() = mode;
        self.calls.store(0, std::sync::atomic::Ordering::SeqCst);
    }

    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl impromptu_store::StoreBackend for SyncMetaSpyBackend {
    fn ensure_table(&self, s: &impromptu_store::TableSchema) -> Result<(), String> {
        self.inner.ensure_table(s)
    }
    fn ensure_table_spec(&self, s: &impromptu_store::TableSpec) -> Result<(), String> {
        self.inner.ensure_table_spec(s)
    }
    fn commit(
        &self,
        p: &[impromptu_store::Precondition],
        o: &[impromptu_store::CommitOp],
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        self.inner.commit(p, o)
    }
    fn commit_with_meta(
        &self,
        c: &str,
        p: &[impromptu_store::Precondition],
        o: &[impromptu_store::CommitOp],
        m: &impromptu_store::CommitMeta,
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        self.inner.commit_with_meta(c, p, o, m)
    }
    fn read(
        &self,
        req: impromptu_store::StoreRead,
    ) -> Result<impromptu_store::StoreReadResult, String> {
        if matches!(req, impromptu_store::StoreRead::SyncMeta) {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mode = self.mode.lock().unwrap().clone();
            return match mode {
                SyncMetaMode::Error(msg) => Err(msg),
                SyncMetaMode::OverrideUid(store_uid) => Ok(
                    impromptu_store::StoreReadResult::SyncMeta(impromptu_store::StoreSyncMeta {
                        store_uid,
                        schema_version: 1,
                        head_seq: 0,
                        events_floor_seq: 0,
                    }),
                ),
            };
        }
        self.inner.read(req)
    }
    fn try_read_table_spec(
        &self,
        spec: &impromptu_store::TableSpec,
        req: impromptu_store::StoreRead,
    ) -> Result<Option<impromptu_store::StoreReadResult>, String> {
        self.inner.try_read_table_spec(spec, req)
    }
    fn open_sibling(
        &self,
        filename: &str,
    ) -> Result<Option<std::sync::Arc<dyn impromptu_store::StoreBackend>>, String> {
        self.inner.open_sibling(filename)
    }
    fn subscribe(&self, h: &[impromptu_store::Handle]) -> impromptu_store::StoreSubscription {
        self.inner.subscribe(h)
    }
    fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
        self.inner.subscribe_all()
    }
    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }
}

#[test]
fn observatory_visibility_fails_closed_on_missing_or_error_store_uid() {
    use impromptu_telemetry::ObservatoryVisibility;

    for cur_uid in [None, Some(String::new()), Some("   ".into())] {
        let vis = ObservatoryVisibility { is_shared: true, store_uid: cur_uid.clone() };
        for row_uid in [None, Some(""), Some("   "), Some("u1")] {
            assert!(
                !vis.allows_fields(row_uid, Some("team")),
                "shared vis {cur_uid:?} must reject row_uid {row_uid:?}"
            );
        }
        assert!(!vis.allows_fields(None, None));
        assert!(!vis.allows_fields(Some("u1"), Some("personal")));
    }

    let vis_u1 = ObservatoryVisibility { is_shared: true, store_uid: Some("  u1  ".into()) };
    assert!(vis_u1.allows_fields(Some("u1"), Some("team")));
    assert!(vis_u1.allows_fields(Some(" u1 "), Some("team")));
    assert!(vis_u1.allows_fields(Some("u1"), Some(" TEAM ")));
    assert!(!vis_u1.allows_fields(Some("u2"), Some("team")));
    assert!(!vis_u1.allows_fields(None, Some("team")));
    assert!(!vis_u1.allows_fields(Some("   "), Some("team")));
    assert!(!vis_u1.allows_fields(Some("u1"), Some("personal")));
    assert!(!vis_u1.allows_fields(Some("u1"), None));
    assert!(!vis_u1.allows_fields(Some("u1"), Some("enterprise")));

    let base = in_memory_store();
    base.seed_owner("human:alice").unwrap();
    base.seed_owner("human:bob").unwrap();
    let caller = Caller::new("agent:alice--lead");
    ensure_usage_events_tables(&base).unwrap();
    let missing_uid_ev = mk_event(
        "team-no-uid",
        Some("dk-team-no-uid"),
        1_700_000_500_000,
        "alice--lead",
        SourceKind::LiveTurn,
        (100, 20),
        1,
    );
    let own_ev = mk_event(
        "team-u1",
        Some("dk-team-u1"),
        1_700_000_500_001,
        "alice--lead",
        SourceKind::LiveTurn,
        (200, 30),
        1,
    );
    ingest_usage_attributed(
        &base,
        &caller,
        &[
            AttributedUsageEvent::with_attribution(
                missing_uid_ev,
                UsageAttribution { billing_scope: Some(BillingScope::Team), ..Default::default() },
            ),
            AttributedUsageEvent::with_attribution(
                own_ev,
                UsageAttribution {
                    store_uid: Some("u1".into()),
                    billing_scope: Some(BillingScope::Team),
                    ..Default::default()
                },
            ),
        ],
    )
    .unwrap();

    let (spy, store) =
        SyncMetaSpyBackend::wrap(&base, SyncMetaMode::Error("sync_meta unavailable".into()));
    for mode in [
        SyncMetaMode::Error("sync_meta unavailable".into()),
        SyncMetaMode::OverrideUid(String::new()),
        SyncMetaMode::OverrideUid("   ".into()),
    ] {
        spy.set_mode(mode);
        let vis = ObservatoryVisibility::from_store(&store);
        assert!(vis.is_shared);
        assert_eq!(vis.store_uid, None);
        assert_eq!(spy.calls(), 1);
        assert!(!vis.allows_fields(None, Some("team")));
        assert!(!vis.allows_fields(Some("   "), Some("team")));
        assert!(!vis.allows_fields(Some("u1"), Some("team")));
        let rows = query_usage_events_filtered(&store, &UsageEventQuery::default()).unwrap();
        assert!(rows.is_empty(), "expected 0 visible rows when store_uid unavailable: {rows:?}");
    }

    spy.set_mode(SyncMetaMode::OverrideUid("  u1  ".into()));
    let vis = ObservatoryVisibility::from_store(&store);
    assert!(vis.is_shared);
    assert_eq!(vis.store_uid.as_deref(), Some("u1"));
    assert_eq!(spy.calls(), 1);
    assert!(vis.allows_fields(Some("u1"), Some("team")));
    assert!(!vis.allows_fields(None, Some("team")));
    let rows = query_usage_events_filtered(&store, &UsageEventQuery::default()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].event_id, "team-u1");
}

#[test]
fn observatory_visibility_single_user_skips_sync_meta_and_allows_all() {
    use impromptu_telemetry::ObservatoryVisibility;

    let base = in_memory_store();
    let (spy, store) =
        SyncMetaSpyBackend::wrap(&base, SyncMetaMode::OverrideUid("personal-uid".into()));
    let vis = ObservatoryVisibility::from_store(&store);
    assert!(!vis.is_shared);
    assert_eq!(spy.calls(), 0, "SingleUser from_store must skip sync_meta()");
    assert_eq!(vis.store_uid, None);
    for (uid, scope) in [
        (None, None),
        (None, Some("team")),
        (None, Some("personal")),
        (Some("   "), Some("team")),
        (Some("u1"), Some("personal")),
        (Some("u2"), Some("team")),
        (Some("u1"), Some("enterprise")),
    ] {
        assert!(vis.allows_fields(uid, scope), "SingleUser must allow ({uid:?}, {scope:?})");
    }
}
