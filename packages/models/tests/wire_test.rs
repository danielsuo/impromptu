//! Behavioral round-trip, `JsonSchema`, partition, secret-redaction, and quota-derivation tests
//! for `impromptu_models::wire`.

use impromptu_models::wire::{
    canonical_quota_bucket_key, snapshots_from_profile, split_quota_bucket_key,
    status_means_unavailable, usage_from_map, usage_from_value, write_usage_meta, CallOutcome,
    CapabilityValue, CatalogDelta, CatalogHealthEvent, CatalogModelEntry, ContextTier,
    CostAccounting, CostSource, DerivationKind, ModelContextTier, ModelTargetRef,
    ObservationProvenance, QuotaConstraint, QuotaPoolKind, QuotaProfile, QuotaSnapshot,
    QuotaWindow, QuotaTabMeta, RegisteredModelOption, SharingScope, SourceKind, TokenJob, TokenUsage,
    UnavailableReason, Usage, UsageEvent, UsageSourceCursor, WeightedUnits, CATALOG_DELTA_EVENT,
    DEFAULT_QUOTA_STALE_AFTER_MS, METHOD_TELEMETRY_INGEST_QUOTA, METHOD_TELEMETRY_INGEST_USAGE,
    METHOD_TELEMETRY_QUOTA_PROFILES, METHOD_TELEMETRY_QUOTA_SNAPSHOTS, MODELS_REFRESH_EVENT,
    MODEL_OBJECT_KIND, QUOTA_TAB_META_KEY, QUOTA_TAB_WIDGET_SLOT_PREFIX, QUOTA_UPDATED_EVENT,
};
use schemars::schema_for;
use serde_json::{json, Map, Value};

#[test]
fn canonical_wire_constants_and_json_schemas_are_stable() {
    assert_eq!(CATALOG_DELTA_EVENT, "catalog.delta");
    assert_eq!(MODELS_REFRESH_EVENT, "models.refresh");
    assert_eq!(QUOTA_UPDATED_EVENT, "quota.updated");
    assert_eq!(MODEL_OBJECT_KIND, "model");
    assert_eq!(METHOD_TELEMETRY_INGEST_USAGE, "telemetry.ingest_usage");
    assert_eq!(METHOD_TELEMETRY_INGEST_QUOTA, "telemetry.ingest_quota");
    assert_eq!(METHOD_TELEMETRY_QUOTA_PROFILES, "telemetry.quota_profiles");
    assert_eq!(METHOD_TELEMETRY_QUOTA_SNAPSHOTS, "telemetry.quota_snapshots");

    for schema in [
        serde_json::to_value(schema_for!(CatalogDelta)).unwrap(),
        serde_json::to_value(schema_for!(UsageEvent)).unwrap(),
        serde_json::to_value(schema_for!(Usage)).unwrap(),
        serde_json::to_value(schema_for!(UsageSourceCursor)).unwrap(),
        serde_json::to_value(schema_for!(QuotaProfile)).unwrap(),
        serde_json::to_value(schema_for!(QuotaSnapshot)).unwrap(),
        serde_json::to_value(schema_for!(QuotaWindow)).unwrap(),
        serde_json::to_value(schema_for!(RegisteredModelOption)).unwrap(),
    ] {
        assert!(schema.is_object(), "expected JSON Schema object: {schema}");
    }
}

#[test]
fn catalog_delta_and_registered_option_roundtrip_and_availability_helpers() {
    let profile = QuotaProfile {
        bucket_key: canonical_quota_bucket_key("acme", "api", "pro-daily"),
        provider: "acme".into(),
        surface: "api".into(),
        bucket_id: "pro-daily".into(),
        display_name: "Acme Pro Daily".into(),
        sharing_scope: SharingScope::SharedUser,
        constraints: vec![QuotaConstraint::RollingBudget {
            id: "daily".into(),
            window_ms: 86_400_000,
            unit: "tokens".into(),
            remaining_fraction: Some(0.65),
            remaining_units: Some(650.0),
            limit_units: Some(1_000.0),
            reset_at_ms: Some(1_800_086_400_000),
            burn_pct_per_hr: Some(1.25),
            eta_to_exhaust_ms: Some(36_000_000),
            scopes_sharing_cap: vec!["chat".into()],
        }],
        stale_after_ms: DEFAULT_QUOTA_STALE_AFTER_MS,
        updated_ms: 1_800_000_000_000,
        pool_kind: QuotaPoolKind::Model,
        errors_429_tracked: true,
        meta: Some(json!({"api_key": "sk-live-secret-token-123456789"})),
        rollup_group: None,
        circuit_open_until_ms: None,
        health_signals: None,
    }
    .normalized()
    .unwrap();
    assert_eq!(profile.meta, Some(json!({"api_key": "[REDACTED]"})));
    assert_eq!(split_quota_bucket_key(&profile.bucket_key), Some(("acme", "api", "pro-daily")));
    let snaps = snapshots_from_profile(&profile);
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].remaining_fraction, Some(0.65));
    let cap_d =
        CapabilityValue::derived(1.25_f64, DerivationKind::QuotaSlopeWithinResetEpoch, 1_800_000_000_000);
    let cap_u: CapabilityValue<f64> =
        CapabilityValue::unavailable(UnavailableReason::NoSamplesInEpoch);
    assert_eq!(
        serde_json::from_value::<CapabilityValue<f64>>(serde_json::to_value(&cap_d).unwrap()).unwrap(),
        cap_d
    );
    assert_eq!(
        serde_json::from_value::<CapabilityValue<f64>>(serde_json::to_value(&cap_u).unwrap()).unwrap(),
        cap_u
    );

    let entry = CatalogModelEntry {
        id: "acme:model-1".into(),
        bare_id: "model-1".into(),
        display_name: "Model 1".into(),
        provider: "acme".into(),
        tier: "standard".into(),
        surface: "api".into(),
        bucket_id: "pro-daily".into(),
        bucket_key: profile.bucket_key.clone(),
        available: true,
        status: "live".into(),
        no_limit: false,
        ..Default::default()
    };
    assert!(!entry.is_unthrottled());
    let unlim = CatalogModelEntry {
        no_limit: true,
        ..entry.clone()
    };
    assert!(unlim.is_unthrottled());

    let delta = CatalogDelta {
        provider: "acme".into(),
        discovered_at_ms: 1_800_000_000_000,
        replace_provider_models: true,
        models: vec![entry],
        quota_profiles: vec![profile],
        quota_snapshots: snaps,
        health_events: vec![CatalogHealthEvent {
            model_id: "acme:model-1".into(),
            bare_model: "model-1".into(),
            provider: "acme".into(),
            ts_ms: 1_800_000_000_000,
            http_status: 429,
            is_429: true,
            status: Some("429_exhausted".into()),
            ..Default::default()
        }],
    };
    let wire = serde_json::to_string(&delta).unwrap();
    let decoded: CatalogDelta = serde_json::from_str(&wire).unwrap();
    assert_eq!(decoded, delta);

    assert!(status_means_unavailable("429_exhausted"));
    assert!(status_means_unavailable("DEPRECATED"));
    assert!(!status_means_unavailable("live"));

    let opt: RegisteredModelOption = serde_json::from_value(json!({
        "id": "acme:model-1",
        "label": "Model 1",
        "source_plugin": "acme",
        "context_tiers": [{"tier": "standard", "max_input_tokens": 200_000}]
    }))
    .unwrap();
    assert!(opt.available);
    assert_eq!(
        opt.context_tiers,
        vec![ModelContextTier {
            tier: "standard".into(),
            max_input_tokens: Some(200_000),
            cutoff_tokens: None,
        }]
    );
}

#[test]
fn token_usage_usage_meta_event_and_cursor_preserve_disjoint_invariants() {
    assert_eq!(TokenUsage::default().total_tokens(), None);
    let oai = TokenUsage::from_openai(Some(100), Some(40), Some(30), Some(10));
    assert_eq!(oai.input_uncached, Some(60));
    assert_eq!(oai.output_visible, Some(20));
    assert_eq!(oai.total_tokens(), Some(130));

    let ant = TokenUsage::from_anthropic(Some(50), Some(20), Some(10), Some(5), Some(18), Some(25));
    assert_eq!(ant.cache_write_other, Some(3));
    assert_eq!(ant.cache_write_total(), Some(18));
    assert_eq!(ant.uncached_input(), Some(68));
    assert_eq!(ant.total_input(), Some(88));

    let gem = TokenUsage::from_gemini(Some(80), Some(30), Some(5), Some(12), Some(8));
    assert_eq!(gem.input_uncached, Some(50));
    assert_eq!(gem.total_output(), Some(20));

    let mut meta = Map::new();
    let u = Usage {
        tokens_in: 50,
        tokens_out: 12,
        tokens_thought: 8,
        tokens_cached: 30,
        tokens_cache_write_5m: 10,
        cost_usd: Some(0.025),
        cost_source: Some(CostSource::ProviderReported),
        model: Some("acme:model-1".into()),
        provider: Some("acme".into()),
        endpoint: Some("https://api.example/v1".into()),
        ..Default::default()
    };
    write_usage_meta(&mut meta, &u);
    assert_eq!(usage_from_map(&meta), u);
    assert_eq!(usage_from_value(&Value::Object(meta)), u);

    let ev = UsageEvent {
        event_id: "ev-1".into(),
        dedup_key: Some("turn-1".into()),
        ts_ms: 1_800_000_000_000,
        provenance: ObservationProvenance {
            source_kind: SourceKind::HarnessTranscript,
            source_id: "codex".into(),
            precedence: SourceKind::HarnessTranscript.default_precedence(),
            host: "devbox".into(),
            agent_id: "reviewer-1".into(),
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: "openai".into(),
            model: "gpt-5".into(),
            context_tier: ContextTier::Standard,
            ..Default::default()
        },
        tokens: Some(oai),
        cost: Some(CostAccounting {
            billed_usd: Some(0.05),
            weighted_units: Some(WeightedUnits { unit: "credits".into(), value: 1.5 }),
            cost_source: Some(CostSource::Estimated),
            ..Default::default()
        }),
        outcome: CallOutcome { http_attempts: 1, completed_turns: 1, ..Default::default() },
    };
    assert!(ev.dedup_eligible());
    assert_eq!(ev.effective_token_job(), TokenJob::Review);
    assert_eq!(serde_json::from_value::<UsageEvent>(serde_json::to_value(&ev).unwrap()).unwrap(), ev);

    let throttled = UsageEvent {
        outcome: CallOutcome { http_attempts: 1, errors_429: 1, ..Default::default() },
        ..ev
    };
    assert!(!throttled.dedup_eligible());

    let cursor = UsageSourceCursor {
        key: "codex:/tmp/s.jsonl".into(),
        source_id: "codex".into(),
        path: "/tmp/s.jsonl".into(),
        mtime_ms: 100,
        size_bytes: 2048,
        byte_offset: 2048,
        processed_count: 4,
        min_ts_ms: 60_000,
        max_ts_ms: 120_000,
        updated_at_ms: 121_000,
        inode: 42,
    };
    assert_eq!(
        serde_json::from_str::<UsageSourceCursor>(&serde_json::to_string(&cursor).unwrap()).unwrap(),
        cursor
    );

    assert_eq!(QuotaWindow::parse(Some("24h")).unwrap(), QuotaWindow::W24h);
    assert_eq!(serde_json::to_value(QuotaWindow::W24h).unwrap(), json!("w24h"));
}

#[test]
fn quota_tab_meta_validates_sanitizes_and_roundtrips_on_profile() {
    assert_eq!(QUOTA_TAB_META_KEY, "quota_tab");
    assert_eq!(QUOTA_TAB_WIDGET_SLOT_PREFIX, "models.quota.tab");
    let schema = serde_json::to_value(schema_for!(QuotaTabMeta)).unwrap();
    assert!(schema.is_object(), "expected JSON Schema object: {schema}");

    let mut profile = QuotaProfile {
        bucket_key: "slot:acme-1".into(),
        provider: "acme".into(),
        surface: "shared".into(),
        bucket_id: "acme-1".into(),
        display_name: "Acme Slot 1".into(),
        pool_kind: QuotaPoolKind::Slot,
        updated_ms: 1_800_000_000_000,
        ..Default::default()
    };
    let tab = QuotaTabMeta {
        id: " Acme-Pool ".into(),
        label: "Acme\x00 Pool".into(),
        sort_order: Some(25),
        widget: Some("acme.quota_tab".into()),
    };
    tab.attach_to_profile(&mut profile).unwrap();
    let decoded = QuotaTabMeta::from_profile(&profile).unwrap().expect("quota_tab");
    assert_eq!(decoded.id, "acme-pool");
    assert_eq!(decoded.label, "Acme  Pool");
    assert_eq!(decoded.sort_order, Some(25));
    assert_eq!(decoded.widget.as_deref(), Some("acme.quota_tab"));

    // Rejects prototype keys, invalid tab IDs, malformed widget kinds, and self-recursive widgets.
    for bad_id in ["", "__proto__", "constructor", "prototype", "-bad", "bad/id", "has space"] {
        assert!(
            QuotaTabMeta { id: bad_id.into(), label: "Bad".into(), ..Default::default() }
                .normalized()
                .is_err(),
            "expected invalid tab id `{bad_id}` to fail"
        );
    }
    for bad_widget in [
        "models.quota",
        "models.quota_pill",
        "models.quota_detail",
        "no_dot",
        "a.b.c",
        "__proto__.x",
        "acme.constructor",
        "Acme.tab",
        "https://evil.example/x.js",
    ] {
        assert!(
            QuotaTabMeta {
                id: "acme".into(),
                label: "Acme".into(),
                sort_order: None,
                widget: Some(bad_widget.into()),
            }
            .normalized()
            .is_err(),
            "expected invalid widget `{bad_widget}` to fail"
        );
    }
}
