//! Behavioral tests for [`ModelMeta`], [`ModelProbe`], [`QuotaBucket`], and [`QuotaSample`].

use impromptu_models::{
    append_quota_sample, list_quota_buckets, migrate_legacy_quota_from_primary, model_to_ui_json,
    prune_quota_samples, query_quota_history, telemetry_store, upsert_models_for_provider,
    upsert_quota_bucket, Model, ModelEndpoint, ModelMeta, ModelProbe, QuotaBucket, QuotaSample,
    MAX_QUOTA_SAMPLES_PER_BUCKET, QUOTA_SAMPLE_RETENTION_MS,
};
use impromptu_store::Caller;
use serde_json::json;

#[test]
fn model_meta_quota_buckets_and_bounded_sample_history() {
    let store = impromptu_store::in_memory_store();
    let caller = impromptu_store::Caller::new("test");
    let now_ms = 1_796_200_000_000i64;
    let secret = ["sk", "-proj-", "QuotaSecretToken123456789"].join("");

    // 1. ModelMeta + ModelProbe round-trip, unknown-key preservation, and secret redaction.
    let meta = ModelMeta {
        bucket_key: Some("openai:shared".into()),
        surface: Some("prod".into()),
        aliases: vec!["fast-default".into()],
        rewrites: vec!["legacy-m -> m-pro".into()],
        dropped_from: vec!["old-pool".into()],
        in_config: true,
        cost_summary: Some("1x base weight".into()),
        cost_shorthand: Some("1x".into()),
        cost_weights: Some(json!({ "input": 1.0, "debug_auth": format!("Bearer {secret}") })),
        probes: vec![ModelProbe {
            target: "prod".into(),
            status: "429".into(),
            http_status: Some(429),
            latency_ms: Some(84),
            detail: Some(format!("Authorization: Bearer {secret}")),
            probed_at_ms: Some(now_ms),
        }],
        ..Default::default()
    };
    let model = Model {
        id: "openai/m-pro".into(),
        provider: "openai".into(),
        meta: json!({ "custom_note": "keep-me" }),
        ..Default::default()
    }
    .with_typed_meta(&meta);
    upsert_models_for_provider(&store, &caller, "openai", &[model], now_ms).unwrap();

    let saved = store.table_get_versioned::<Model>("openai/m-pro").unwrap().unwrap().record;
    assert_eq!(saved.meta["custom_note"], json!("keep-me"));
    let decoded = saved.typed_meta();
    assert_eq!(decoded.bucket_key.as_deref(), Some("openai:shared"));
    assert_eq!(decoded.surface.as_deref(), Some("prod"));
    assert_eq!(decoded.aliases, vec!["fast-default"]);
    assert_eq!(decoded.rewrites, vec!["legacy-m -> m-pro"]);
    assert_eq!(decoded.dropped_from, vec!["old-pool"]);
    assert!(decoded.in_config);
    assert_eq!(decoded.cost_shorthand.as_deref(), Some("1x"));
    assert_eq!(decoded.probes.len(), 1);
    assert_eq!(decoded.probes[0].http_status, Some(429));
    assert!(!format!("{:?}", decoded).contains(&secret));

    let mut updated_meta = ModelMeta { in_config: false, ..Default::default() };
    updated_meta.surface = Some("daily".into());
    let mut updated_model = saved;
    updated_model.set_typed_meta(&updated_meta);
    assert_eq!(updated_model.meta["custom_note"], json!("keep-me"));
    let redecoded = updated_model.typed_meta();
    assert!(!redecoded.in_config);
    assert!(redecoded.aliases.is_empty());
    assert_eq!(redecoded.surface.as_deref(), Some("daily"));

    // 2. QuotaBucket CRUD, normalization, clamping, sorting, and secret redaction.
    assert!(upsert_quota_bucket(&store, &caller, QuotaBucket::default()).is_err());
    assert!(upsert_quota_bucket(
        &store,
        &caller,
        QuotaBucket {
            bucket_key: "bad".into(),
            remaining_fraction: Some(f64::NAN),
            ..Default::default()
        },
    )
    .is_err());
    assert!(upsert_quota_bucket(
        &store,
        &caller,
        QuotaBucket { bucket_key: "neg-cap".into(), capacity: Some(-10.0), ..Default::default() },
    )
    .is_err());

    upsert_quota_bucket(
        &store,
        &caller,
        QuotaBucket {
            bucket_key: "openai:shared".into(),
            provider: "openai".into(),
            surface: "prod".into(),
            rollup_group: Some(" openai ".into()),
            bucket_id: "shared-pool".into(),
            display_name: "OpenAI Shared Pool".into(),
            sharing_scope: "shared".into(),
            capacity: Some(1000.0),
            capacity_unit: Some("req".into()),
            window: Some("1h".into()),
            no_limit: false,
            remaining_fraction: Some(1.4),
            remaining_units_est: None,
            reset_time_ms: Some(now_ms + 1_800_000),
            burn_pct_per_hr: Some(12.5),
            delta_pct: Some(-5.0),
            meta: json!({
                "how_usage_affects_quota": ["1x per call"],
                "auth_hint": format!("Authorization: Bearer {secret}")
            }),
            updated_ms: now_ms,
        },
    )
    .unwrap();
    upsert_quota_bucket(
        &store,
        &caller,
        QuotaBucket {
            bucket_key: "anthropic:unthrottled".into(),
            provider: "anthropic".into(),
            surface: "direct".into(),
            no_limit: true,
            updated_ms: now_ms,
            ..Default::default()
        },
    )
    .unwrap();

    let buckets = list_quota_buckets(&store).unwrap();
    assert_eq!(buckets.len(), 2);
    assert_eq!(buckets[0].record.bucket_key, "anthropic:unthrottled");
    assert_eq!(buckets[0].record.sharing_scope, "unthrottled");
    assert_eq!(buckets[1].record.bucket_key, "openai:shared");
    assert_eq!(buckets[1].record.rollup_group.as_deref(), Some("openai"));
    assert_eq!(buckets[1].record.remaining_fraction, Some(1.0));
    assert_eq!(buckets[1].record.remaining_units_est, Some(1000.0));
    assert!(!buckets[1].record.meta.to_string().contains(&secret));

    upsert_quota_bucket(
        &store,
        &caller,
        QuotaBucket {
            bucket_key: "openai:shared".into(),
            provider: "openai".into(),
            surface: "prod".into(),
            capacity: Some(1000.0),
            remaining_fraction: Some(0.42),
            updated_ms: now_ms + 60_000,
            ..Default::default()
        },
    )
    .unwrap();
    let ts = telemetry_store(&store).unwrap();
    let refreshed = ts.table_get_versioned::<QuotaBucket>("openai:shared").unwrap().unwrap();
    assert_eq!(refreshed.version, 2);
    assert_eq!(refreshed.record.remaining_units_est, Some(420.0));

    // 3. QuotaSample append, window/bucket queries, 7-day retention prune, and per-bucket cap.
    assert_eq!(QUOTA_SAMPLE_RETENTION_MS, 7 * 24 * 60 * 60 * 1000);
    assert_eq!(MAX_QUOTA_SAMPLES_PER_BUCKET, 1500);
    assert!(append_quota_sample(&store, &caller, QuotaSample::default(), now_ms).is_err());
    assert!(append_quota_sample(
        &store,
        &caller,
        QuotaSample {
            bucket_key: "openai:shared".into(),
            latency_p50_ms: Some(-1.0),
            ..Default::default()
        },
        now_ms,
    )
    .is_err());

    let expired_ts = now_ms - QUOTA_SAMPLE_RETENTION_MS - 1;
    let boundary_ts = now_ms - QUOTA_SAMPLE_RETENTION_MS;
    append_quota_sample(
        &store,
        &caller,
        QuotaSample {
            bucket_key: "openai:shared".into(),
            ts_ms: expired_ts,
            remaining_fraction: Some(0.9),
            tokens_in: -5,
            requests: 2,
            ..Default::default()
        },
        now_ms,
    )
    .unwrap();
    append_quota_sample(
        &store,
        &caller,
        QuotaSample {
            bucket_key: "openai:shared".into(),
            ts_ms: boundary_ts,
            remaining_fraction: Some(0.8),
            tokens_in: 120,
            tokens_cached: 40,
            tokens_out: 30,
            tokens_thought: 10,
            requests: 4,
            errors_429: 1,
            latency_p50_ms: Some(145.5),
            ..Default::default()
        },
        now_ms,
    )
    .unwrap();
    append_quota_sample(
        &store,
        &caller,
        QuotaSample {
            bucket_key: "anthropic:unthrottled".into(),
            ts_ms: now_ms - 60_000,
            requests: 3,
            ..Default::default()
        },
        now_ms,
    )
    .unwrap();

    let all_hist = query_quota_history(&store, None, 0, None).unwrap();
    assert_eq!(all_hist.len(), 2);
    assert_eq!(all_hist[0].id, format!("openai:shared:{boundary_ts}"));
    assert_eq!(all_hist[1].bucket_key, "anthropic:unthrottled");

    let filtered = query_quota_history(&store, Some("openai:shared"), boundary_ts, None).unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].errors_429, 1);

    // Multi-bucket retention regression test: 26 buckets x 500 samples (13,000 samples)
    // must ALL be retained without global cross-bucket truncation.
    let mut multi_ops = Vec::with_capacity(26 * 500);
    for b in 0..26usize {
        let bk = format!("cloud_a:prod:bucket-{b:02}");
        for i in 0..500i64 {
            let s = QuotaSample {
                bucket_key: bk.clone(),
                ts_ms: now_ms + i,
                remaining_fraction: Some(1.0 - (i as f64) * 0.0005),
                ..Default::default()
            }
            .normalized()
            .unwrap();
            multi_ops
                .push(impromptu_store::CommitOp::table_put(&caller.principal, &s, true).unwrap());
        }
    }
    ts.commit(&[], &multi_ops).unwrap();
    let pruned_multi = prune_quota_samples(&store, &caller, now_ms).unwrap();
    assert_eq!(pruned_multi, 0);
    let all_multi = query_quota_history(&store, None, 0, None).unwrap();
    assert_eq!(all_multi.len(), 26 * 500 + 2);
    for b in 0..26usize {
        let bk = format!("cloud_a:prod:bucket-{b:02}");
        let per_bk = query_quota_history(&store, Some(&bk), 0, None).unwrap();
        assert_eq!(per_bk.len(), 500, "bucket {bk} must retain all 500 samples");
    }

    // Per-bucket cap test: exceeding MAX_QUOTA_SAMPLES_PER_BUCKET (1,500) in one bucket
    // prunes only that bucket down to its newest 1,500 samples without touching other buckets.
    let extra_for_openai = MAX_QUOTA_SAMPLES_PER_BUCKET + 19; // +1 boundary_ts + 1 append = 1,521
    let mut ops = Vec::with_capacity(extra_for_openai);
    for i in 1..=(extra_for_openai as i64) {
        let s = QuotaSample {
            bucket_key: "openai:shared".into(),
            ts_ms: now_ms + i,
            tokens_in: i,
            ..Default::default()
        }
        .normalized()
        .unwrap();
        ops.push(impromptu_store::CommitOp::table_put(&caller.principal, &s, true).unwrap());
    }
    ts.commit(&[], &ops).unwrap();
    let final_ts = now_ms + (extra_for_openai as i64) + 1;
    let pruned = append_quota_sample(
        &store,
        &caller,
        QuotaSample {
            bucket_key: "openai:shared".into(),
            ts_ms: final_ts,
            tokens_in: 9999,
            ..Default::default()
        },
        final_ts,
    )
    .unwrap();
    assert_eq!(pruned, 21);
    let openai_hist = query_quota_history(&store, Some("openai:shared"), 0, None).unwrap();
    assert_eq!(openai_hist.len(), MAX_QUOTA_SAMPLES_PER_BUCKET);
    assert_eq!(openai_hist.first().unwrap().ts_ms, now_ms + 21);
    assert_eq!(openai_hist.last().unwrap().ts_ms, final_ts);
    // Verify other buckets remained intact.
    assert_eq!(
        query_quota_history(&store, Some("anthropic:unthrottled"), 0, None).unwrap().len(),
        1
    );
    assert_eq!(
        query_quota_history(&store, Some("cloud_a:prod:bucket-00"), 0, None).unwrap().len(),
        500
    );
}

#[test]
fn model_endpoint_provenance_redacts_and_promotes_to_ui_json() {
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("sync");
    let meta = ModelMeta {
        surface: Some("managed".into()),
        in_config: true,
        endpoints: vec![ModelEndpoint {
            surface: Some("prod".into()),
            url: Some("https://api.example.com/v1?key=AIzaSySecretToken1234567890".into()),
            transport: Some("http-sse".into()),
            project: Some("sample-project".into()),
            target_id: Some("M526".into()),
            backing_model: Some("backing-model-a".into()),
            serving_path: Some("/serving/path-a".into()),
            config_path: Some("config/models.toml".into()),
            config_line: Some(42),
            config_url: Some("https://source.example.com/config/models.toml#L42".into()),
            status: Some("resolved".into()),
            detail: Some("bearer sk-secret1234567890abcdef".into()),
        }],
        ..Default::default()
    };
    let mut row = Model {
        id: "example:model-a".into(),
        provider: "example".into(),
        display_name: "Example Model A".into(),
        status: "ready".into(),
        ..Default::default()
    };
    meta.merge_into(&mut row.meta);
    upsert_models_for_provider(&store, &caller, "example", &[row], 1_700_000_000_000).unwrap();

    let saved = store.table_query_versioned::<Model>(impromptu_store::TableQuery::new()).unwrap();
    assert_eq!(saved.len(), 1);
    let parsed_meta = ModelMeta::from_value(&saved[0].record.meta);
    assert_eq!(parsed_meta.endpoints.len(), 1);
    let ep = &parsed_meta.endpoints[0];
    assert_eq!(ep.target_id.as_deref(), Some("M526"));
    assert_eq!(ep.config_line, Some(42));
    assert!(!ep.url.as_deref().unwrap().contains("AIzaSySecretToken"));
    assert!(!ep.detail.as_deref().unwrap().contains("sk-secret"));

    let ui = model_to_ui_json(&saved[0], 1_700_000_000_000);
    assert_eq!(ui["endpoints"].as_array().map(Vec::len), Some(1));
    assert_eq!(ui["endpoints"][0]["backing_model"], "backing-model-a");
    assert_eq!(ui["endpoints"][0]["serving_path"], "/serving/path-a");
}

#[test]
fn burn_pct_per_hr_1h_handles_resets_trailing_window_and_short_spans() {
    use impromptu_models::{compute_burn_pct_per_hr_1h, BucketBurnState};

    let now_ms = 1_796_500_000_000i64;
    // 1. Mid-window quota reset inside last 1h: 0.40 -> 0.95 (reset) -> 0.75 over 30m = 40.0%/hr.
    let samples_reset = vec![
        QuotaSample {
            bucket_key: "cloud_a:prod:b1".into(),
            ts_ms: now_ms - 3_000_000,
            remaining_fraction: Some(0.40),
            ..Default::default()
        },
        QuotaSample {
            bucket_key: "cloud_a:prod:b1".into(),
            ts_ms: now_ms - 1_800_000,
            remaining_fraction: Some(0.95),
            ..Default::default()
        },
        QuotaSample {
            bucket_key: "cloud_a:prod:b1".into(),
            ts_ms: now_ms,
            remaining_fraction: Some(0.75),
            ..Default::default()
        },
    ];
    assert_eq!(compute_burn_pct_per_hr_1h(&samples_reset, now_ms), Some(40.0));

    // 2. Old 12h samples must be ignored relative to now_ms -> None.
    let samples_old = vec![
        QuotaSample {
            bucket_key: "cloud_a:prod:b1".into(),
            ts_ms: now_ms - 12 * 3_600_000,
            remaining_fraction: Some(0.90),
            ..Default::default()
        },
        QuotaSample {
            bucket_key: "cloud_a:prod:b1".into(),
            ts_ms: now_ms - 11 * 3_600_000,
            remaining_fraction: Some(0.50),
            ..Default::default()
        },
    ];
    assert_eq!(compute_burn_pct_per_hr_1h(&samples_old, now_ms), None);

    // 3. Span < 60s returns None; BucketBurnState matches compute_burn_pct_per_hr_1h.
    let samples_short = vec![
        QuotaSample {
            bucket_key: "cloud_a:prod:b1".into(),
            ts_ms: now_ms - 30_000,
            remaining_fraction: Some(0.90),
            ..Default::default()
        },
        QuotaSample {
            bucket_key: "cloud_a:prod:b1".into(),
            ts_ms: now_ms,
            remaining_fraction: Some(0.80),
            ..Default::default()
        },
    ];
    assert_eq!(compute_burn_pct_per_hr_1h(&samples_short, now_ms), None);

    let mut st = BucketBurnState::default();
    for s in &samples_reset {
        st.push_sample(s.ts_ms, s.remaining_fraction.unwrap());
    }
    assert_eq!(st.burn_pct_per_hr_at(now_ms), Some(40.0));
}

#[test]
fn upsert_models_for_provider_preserves_enrichment_meta_when_omitted() {
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("sync");
    let now_ms = 1_796_600_000_000i64;
    let enriched = Model {
        id: "slot-1-high".into(),
        provider: "example".into(),
        display_name: "Slot 1 High".into(),
        status: "live".into(),
        available: true,
        meta: json!({
            "surface": "example:prod",
            "slot_family": "slot-1",
            "slot_label": "Slot 1 · Pro",
            "slot_tier": "Pro",
            "serving_path": "/serving/slot-1",
            "guardrail_bounds": { "status": "ok", "endpoint": "/serving/slot-1" },
            "source_links": [{ "label": "Config", "kind": "config", "path": "a/b" }],
            "my_usage": { "w1h": { "requests": 42 } }
        }),
        ..Default::default()
    };
    upsert_models_for_provider(&store, &caller, "example", &[enriched], now_ms).unwrap();

    // Bare provider refresh omits enrichment keys -> must preserve them while updating status/surface.
    let bare_refresh = Model {
        id: "slot-1-high".into(),
        provider: "example".into(),
        display_name: "Slot 1 High".into(),
        status: "live".into(),
        available: true,
        quota_pct: Some(88.5),
        meta: json!({ "surface": "example:daily", "cost_shorthand": "1.0x" }),
        ..Default::default()
    };
    upsert_models_for_provider(&store, &caller, "example", &[bare_refresh], now_ms + 1_000)
        .unwrap();

    let saved = store.table_query_versioned::<Model>(impromptu_store::TableQuery::new()).unwrap();
    assert_eq!(saved.len(), 1);
    let m = &saved[0].record;
    assert_eq!(m.quota_pct, Some(88.5));
    assert_eq!(m.meta["surface"], "example:daily");
    assert_eq!(m.meta["cost_shorthand"], "1.0x");
    assert_eq!(m.meta["slot_family"], "slot-1");
    assert_eq!(m.meta["serving_path"], "/serving/slot-1");
    assert_eq!(m.meta["guardrail_bounds"]["status"], "ok");
    assert_eq!(m.meta["my_usage"]["w1h"]["requests"], 42);
    assert_eq!(m.meta["source_links"][0]["label"], "Config");
}

#[test]
fn migrate_legacy_quota_from_primary_moves_rows_preserves_newer_and_drops_empty() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let store = impromptu_store::open_store_path(&db).unwrap();
    let caller = Caller::new("migrate-test");

    // 1. No-op with zero DDL when legacy tables do not exist on primary store.db.
    assert_eq!(migrate_legacy_quota_from_primary(&store, &caller).unwrap(), (0, 0));
    assert!(!dir.path().join("telemetry.db").exists());

    // 2. Seed legacy quota_buckets + >500 tied-ts_ms quota_samples on primary store.db, plus a newer
    //    bucket already in telemetry.db that must NOT be clobbered by older primary data.
    store.ensure_record_table::<QuotaBucket>().unwrap();
    store.ensure_record_table::<QuotaSample>().unwrap();
    upsert_quota_bucket(
        &store,
        &caller,
        QuotaBucket {
            bucket_key: "gemini:keep-newer".into(),
            provider: "gemini".into(),
            remaining_fraction: Some(0.95),
            updated_ms: 2_000,
            ..Default::default()
        },
    )
    .unwrap();
    let stale_bucket = QuotaBucket {
        bucket_key: "gemini:keep-newer".into(),
        provider: "gemini".into(),
        remaining_fraction: Some(0.10),
        updated_ms: 1_000,
        ..Default::default()
    }
    .normalized()
    .unwrap();
    let fresh_bucket = QuotaBucket {
        bucket_key: "gemini:legacy-only".into(),
        provider: "gemini".into(),
        remaining_fraction: Some(0.55),
        updated_ms: 1_500,
        ..Default::default()
    }
    .normalized()
    .unwrap();
    store.table_put(&caller, &stale_bucket, None, true).unwrap();
    store.table_put(&caller, &fresh_bucket, None, true).unwrap();

    // 550 samples sharing the exact same ts_ms to exercise tie-breaking batch pagination.
    let mut legacy_ops = Vec::with_capacity(550);
    for i in 0..550usize {
        let s = QuotaSample {
            id: format!("gemini:legacy-only:5000:{i:04}"),
            bucket_key: "gemini:legacy-only".into(),
            ts_ms: 5_000,
            remaining_fraction: Some(0.55),
            ..Default::default()
        }
        .normalized()
        .unwrap();
        legacy_ops.push(impromptu_store::CommitOp::table_put(&caller.principal, &s, true).unwrap());
    }
    for chunk in legacy_ops.chunks(500) {
        store.commit_as(&caller, &[], chunk).unwrap();
    }

    let (bm, sm) = migrate_legacy_quota_from_primary(&store, &caller).unwrap();
    assert_eq!(bm, 1);
    assert_eq!(sm, 550);

    // Legacy tables dropped from primary store.db; rows live in telemetry.db.
    assert!(store
        .try_table_query::<QuotaBucket>(impromptu_store::TableQuery::new())
        .unwrap()
        .is_empty());
    assert!(store
        .try_table_query::<QuotaSample>(impromptu_store::TableQuery::new())
        .unwrap()
        .is_empty());
    let buckets = list_quota_buckets(&store).unwrap();
    assert_eq!(buckets.len(), 2);
    let kept = buckets.iter().find(|b| b.record.bucket_key == "gemini:keep-newer").unwrap();
    assert_eq!(kept.record.remaining_fraction, Some(0.95));
    assert_eq!(kept.record.updated_ms, 2_000);
    assert_eq!(
        query_quota_history(&store, Some("gemini:legacy-only"), 0, None).unwrap().len(),
        550
    );

    // Idempotent second run.
    assert_eq!(migrate_legacy_quota_from_primary(&store, &caller).unwrap(), (0, 0));
}

#[test]
fn migrate_legacy_quota_works_on_reopened_store_without_ensure_table() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let caller = Caller::new("quota-reopen-mig");
    {
        let s1 = impromptu_store::open_store_path(&db).unwrap();
        s1.ensure_record_table::<QuotaBucket>().unwrap();
        s1.ensure_record_table::<QuotaSample>().unwrap();
        s1.table_put(
            &caller,
            &QuotaBucket {
                bucket_key: "gemini:reopen".into(),
                provider: "gemini".into(),
                remaining_fraction: Some(0.8),
                updated_ms: 1_000,
                ..Default::default()
            },
            None,
            true,
        )
        .unwrap();
        s1.table_put(
            &caller,
            &QuotaSample {
                id: "gemini:reopen:1000".into(),
                bucket_key: "gemini:reopen".into(),
                ts_ms: 1_000,
                remaining_fraction: Some(0.8),
                ..Default::default()
            }
            .normalized()
            .unwrap(),
            None,
            true,
        )
        .unwrap();
    }

    let s2 = impromptu_store::open_store_path(&db).unwrap();
    assert_eq!(migrate_legacy_quota_from_primary(&s2, &caller).unwrap(), (1, 1));
    assert!(s2
        .try_table_query::<QuotaBucket>(impromptu_store::TableQuery::new())
        .unwrap()
        .is_empty());
    assert!(s2
        .try_table_query::<QuotaSample>(impromptu_store::TableQuery::new())
        .unwrap()
        .is_empty());
    assert_eq!(list_quota_buckets(&s2).unwrap().len(), 1);
    assert_eq!(query_quota_history(&s2, Some("gemini:reopen"), 0, None).unwrap().len(), 1);
    assert_eq!(migrate_legacy_quota_from_primary(&s2, &caller).unwrap(), (0, 0));
}

#[test]
fn quota_bucket_meta_round_trip_and_strict_validation() {
    use impromptu_models::{
        apply_catalog_delta, ensure_quota_tables, GuardrailDim, QuotaBucketMeta, QuotaGuardrail,
        QuotaGuardrailDims, QuotaPoolKind, QuotaRegime, QuotaSharingScope,
        COARSE_QUOTA_STALE_AFTER_MS, DEFAULT_QUOTA_STALE_AFTER_MS,
    };
    use impromptu_models::{CatalogBucketEntry, CatalogDelta, CatalogHealthEvent};

    let tmp = tempfile::tempdir().unwrap();
    let s = impromptu_store::open_store_path(tmp.path().join("store.db")).unwrap();
    let caller = s.default_caller().clone();
    ensure_quota_tables(&s).unwrap();
    let now_ms: i64 = 1_800_000_000_000;

    // 1. Metered per-user pool with `errors429Tracked: true` and verified 0 429s.
    let mut metered = QuotaBucket {
        bucket_key: "acme:pro".into(),
        provider: "acme".into(),
        surface: "api".into(),
        display_name: "Acme Pro".into(),
        sharing_scope: "isolated".into(),
        capacity: Some(1_000.0),
        capacity_unit: Some("requests".into()),
        window: Some("daily".into()),
        remaining_fraction: Some(0.42),
        remaining_units_est: Some(420.0),
        reset_time_ms: Some(now_ms + 3_600_000),
        updated_ms: now_ms,
        ..Default::default()
    };
    metered
        .set_typed_meta(&QuotaBucketMeta {
            regime: Some(QuotaRegime::WindowedPool),
            pool_kind: Some(QuotaPoolKind::Model),
            stale_after_ms: Some(DEFAULT_QUOTA_STALE_AFTER_MS),
            user_quota_429_count_1h: Some(0),
            user_quota_429_pct_1h: Some(0.0),
            errors_429_tracked: Some(true),
            ..Default::default()
        })
        .unwrap();
    upsert_quota_bucket(&s, &caller, metered.normalized().unwrap()).unwrap();

    // 2. Shared-slot pool (`poolKind: "slot"`) with active typed `QuotaGuardrail`.
    let mut slot = QuotaBucket {
        bucket_key: "slot:shared-alpha".into(),
        provider: "foundry".into(),
        surface: "shared_slot".into(),
        display_name: "Shared Alpha Slot".into(),
        sharing_scope: "shared_pool".into(),
        capacity: Some(80_000.0),
        capacity_unit: Some("tokens_per_min".into()),
        window: Some("rolling_1m".into()),
        remaining_fraction: Some(0.12),
        updated_ms: now_ms - 1_000,
        ..Default::default()
    };
    let sample_guardrail = QuotaGuardrail {
        slot_id: "shared-alpha".into(),
        updated_ms: now_ms - 1_000,
        require_overload: true,
        endpoint_overloaded: true,
        volume_floor_met: true,
        would_trigger: true,
        clamp_hours: Some(2.0),
        dims: QuotaGuardrailDims {
            qps: GuardrailDim::compute(290.0, 1_000.0, 10.0, 0.25).unwrap(),
            ..Default::default()
        },
        ..Default::default()
    };
    slot.set_typed_meta(&QuotaBucketMeta {
        regime: Some(QuotaRegime::SharedGuardrail),
        pool_kind: Some(QuotaPoolKind::Slot),
        stale_after_ms: Some(300_000),
        errors_429_tracked: Some(true),
        user_quota_429_count_1h: Some(3),
        user_quota_429_pct_1h: Some(1.5),
        capacity_429_pct_1h: Some(0.25),
        guardrail: Some(sample_guardrail),
        ..Default::default()
    })
    .unwrap();
    upsert_quota_bucket(&s, &caller, slot.normalized().unwrap()).unwrap();

    // 3. Unmetered (`no_limit: true`) & unknown-limit pools (`errors429Tracked: false`):
    //    `remaining_fraction` stays `None` (never coerced to fake `0%`) and verified 429s stay `None`.
    let mut unmetered = QuotaBucket {
        bucket_key: "acme:internal".into(),
        provider: "acme".into(),
        no_limit: true,
        remaining_fraction: None,
        updated_ms: now_ms,
        ..Default::default()
    };
    unmetered
        .set_typed_meta(&QuotaBucketMeta {
            regime: Some(QuotaRegime::Unmetered),
            pool_kind: Some(QuotaPoolKind::Model),
            stale_after_ms: Some(DEFAULT_QUOTA_STALE_AFTER_MS),
            errors_429_tracked: Some(true),
            ..Default::default()
        })
        .unwrap();
    upsert_quota_bucket(&s, &caller, unmetered.normalized().unwrap()).unwrap();

    let mut unknown = QuotaBucket {
        bucket_key: "cli:harness".into(),
        provider: "cli".into(),
        remaining_fraction: None,
        updated_ms: now_ms - (DEFAULT_QUOTA_STALE_AFTER_MS + 60_000),
        ..Default::default()
    };
    unknown
        .set_typed_meta(&QuotaBucketMeta {
            regime: Some(QuotaRegime::Unknown),
            pool_kind: Some(QuotaPoolKind::Model),
            stale_after_ms: Some(COARSE_QUOTA_STALE_AFTER_MS),
            errors_429_tracked: Some(false),
            ..Default::default()
        })
        .unwrap();
    upsert_quota_bucket(&s, &caller, unknown.normalized().unwrap()).unwrap();

    // Round-trip verification across all 4 regimes.
    let by_key: std::collections::BTreeMap<String, QuotaBucket> = list_quota_buckets(&s)
        .unwrap()
        .into_iter()
        .map(|r| (r.record.bucket_key.clone(), r.record))
        .collect();
    let m = &by_key["acme:pro"];
    let mm = m.typed_meta();
    assert_eq!(m.effective_pool_kind(), QuotaPoolKind::Model);
    assert_eq!(m.effective_sharing_scope(), QuotaSharingScope::Isolated);
    assert_eq!(mm.verified_user_quota_429_count_1h(), Some(0));
    assert_eq!(mm.verified_user_quota_429_pct_1h(), Some(0.0));
    assert!(!m.is_stale(now_ms + DEFAULT_QUOTA_STALE_AFTER_MS));
    assert!(m.is_stale(now_ms + DEFAULT_QUOTA_STALE_AFTER_MS + 1));

    let sl = &by_key["slot:shared-alpha"];
    let slm = sl.typed_meta();
    assert_eq!(sl.effective_pool_kind(), QuotaPoolKind::Slot);
    assert_eq!(sl.effective_sharing_scope(), QuotaSharingScope::SharedPool);
    assert_eq!(sl.effective_regime(), QuotaRegime::SharedGuardrail);
    assert_eq!(slm.verified_user_quota_429_count_1h(), Some(3));
    let gr = slm.guardrail.as_ref().expect("guardrail preserved");
    assert!(gr.would_trigger && gr.slot_id == "shared-alpha" && gr.dims.qps.proximity > 1.0);
    assert!(sl.is_stale(now_ms + 300_000));

    let un = &by_key["acme:internal"];
    assert!(un.no_limit && un.remaining_fraction.is_none());
    assert_eq!(un.effective_regime(), QuotaRegime::Unmetered);

    let uk = &by_key["cli:harness"];
    assert!(uk.remaining_fraction.is_none());
    assert_eq!(uk.effective_regime(), QuotaRegime::Unknown);
    assert_eq!(uk.typed_meta().errors_429_tracked, Some(false));
    assert_eq!(uk.typed_meta().verified_user_quota_429_count_1h(), None);
    assert_eq!(uk.typed_meta().verified_user_quota_429_pct_1h(), None);
    // Custom 1h `staleAfterMs` honored: 16m old is fresh, 61m old is stale.
    assert!(!uk.is_stale(now_ms));
    assert!(uk.is_stale(now_ms + COARSE_QUOTA_STALE_AFTER_MS));

    // Lightweight per-turn bucket + 429 usage delta preserves existing `QuotaBucketMeta` keys.
    apply_catalog_delta(
        &s,
        &caller,
        &CatalogDelta {
            provider: "foundry".into(),
            buckets: vec![CatalogBucketEntry {
                bucket_key: "slot:shared-alpha".into(),
                provider: "foundry".into(),
                remaining_fraction: Some(0.10),
                ..Default::default()
            }],
            health_events: vec![CatalogHealthEvent {
                provider: "foundry".into(),
                model_id: "foundry/alpha".into(),
                ts_ms: now_ms + 600,
                is_429: true,
                quota: Some(CatalogBucketEntry {
                    bucket_key: "slot:shared-alpha".into(),
                    provider: "foundry".into(),
                    remaining_fraction: Some(0.08),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            ..Default::default()
        },
    )
    .unwrap();
    let sl_after = list_quota_buckets(&s)
        .unwrap()
        .into_iter()
        .map(|r| r.record)
        .find(|b| b.bucket_key == "slot:shared-alpha")
        .unwrap();
    assert_eq!(sl_after.typed_meta().pool_kind, Some(QuotaPoolKind::Slot));
    assert_eq!(sl_after.typed_meta().stale_after_ms, Some(300_000));
    assert!(sl_after.typed_meta().guardrail.is_some());
    assert_eq!(sl_after.typed_meta().errors_429_tracked, Some(true));
    assert!(sl_after.typed_meta().circuit_open_until_ms.is_some());

    // Strict rejection of invalid/negative/NaN/out-of-range ratios and invalid meta fields.
    for bad_meta in [
        json!({"poolKind": "cluster"}),
        json!({"staleAfterMs": 0}),
        json!({"staleAfterMs": -5}),
        json!({"userQuota429Pct1h": -0.1}),
        json!({"capacity429Pct1h": -2.0}),
        json!({"errors429Tracked": "yes"}),
        json!({"guardrail": {"slotId": "", "updatedMs": 1, "requireOverload": false, "endpointOverloaded": false, "volumeFloorMet": false, "wouldTrigger": false, "dims": {"qps": {}, "inputTps": {}, "outputTps": {}}}}),
        json!({"guardrail": {"slotId": "s", "updatedMs": 1, "requireOverload": false, "endpointOverloaded": false, "volumeFloorMet": false, "wouldTrigger": false, "clampHours": -1.0, "dims": {"qps": {}, "inputTps": {}, "outputTps": {}}}}),
        json!({"guardrail": {"slotId": "s", "updatedMs": 1, "requireOverload": false, "endpointOverloaded": false, "volumeFloorMet": false, "wouldTrigger": false, "dims": {"qps": {"shareFraction": 1.5}, "inputTps": {}, "outputTps": {}}}}),
        json!({"guardrail": {"slotId": "s", "updatedMs": 1, "requireOverload": false, "endpointOverloaded": false, "volumeFloorMet": false, "wouldTrigger": false, "dims": {"qps": {"mine": -1.0}, "inputTps": {}, "outputTps": {}}}}),
    ] {
        assert!(
            QuotaBucketMeta::try_from_value(&bad_meta).is_err(),
            "expected strict rejection for {bad_meta}"
        );
    }
    // Over-100% 429/utilization percentages clamp cleanly to `100.0`; `NaN`/`Infinity` reject.
    let clamped = QuotaBucketMeta::try_from_value(&json!({
        "userQuota429Pct1h": 100.5,
        "capacity429Pct1h": 150.0,
        "utilizationPct15m": 120.0,
    }))
    .unwrap();
    assert_eq!(clamped.user_quota_429_pct_1h, Some(100.0));
    assert_eq!(clamped.capacity_429_pct_1h, Some(100.0));
    assert_eq!(clamped.utilization_pct_15m, Some(100.0));
    assert!(QuotaBucketMeta { user_quota_429_pct_1h: Some(f64::NAN), ..Default::default() }
        .normalized()
        .is_err());
    assert!(QuotaBucketMeta { capacity_429_pct_1h: Some(f64::INFINITY), ..Default::default() }
        .normalized()
        .is_err());
    // `errors429Tracked: false` scrubs any stale/spurious 429 count/rate fields rather than
    // claiming verified 429 counts.
    let scrubbed = QuotaBucketMeta::try_from_value(&json!({
        "errors429Tracked": false,
        "userQuota429Count1h": 5,
        "userQuota429Pct1h": 2.0,
    }))
    .unwrap();
    assert_eq!(scrubbed.user_quota_429_count_1h, None);
    assert_eq!(scrubbed.user_quota_429_pct_1h, None);
    assert_eq!(scrubbed.verified_user_quota_429_count_1h(), None);

    // `NaN` / `Infinity` / negative / `> 1.0` fractions strictly rejected on `QuotaGuardrail` and
    // sanitized/clamped cleanly on `QuotaBucket::normalized()` (never persisting `NaN` or `< 0`).
    assert!(QuotaGuardrail {
        slot_id: "s".into(),
        updated_ms: 1,
        clamp_hours: Some(f64::NAN),
        ..Default::default()
    }
    .normalized()
    .is_err());
    for bad_frac in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.25, 1.5] {
        let res = QuotaBucket {
            bucket_key: "bad:frac".into(),
            remaining_fraction: Some(bad_frac),
            ..Default::default()
        }
        .normalized();
        if let Ok(nb) = res {
            if let Some(rf) = nb.remaining_fraction {
                assert!(
                    rf.is_finite() && (0.0..=1.0).contains(&rf),
                    "leaked bad {bad_frac} -> {rf}"
                );
            }
        }
    }
}

#[tokio::test]
async fn decoupled_quota_guard_normalized_store_predispatch_reset_and_429_tracking() {
    use impromptu_core::{Context, Event, Input, Output};
    use impromptu_models::Model as StoreModel;
    use impromptu_models::{
        ensure_quota_tables, ModelMeta, QuotaBucketMeta, QuotaGuard, QuotaGuardrail, QuotaPoolKind,
        QuotaRegime, DEFAULT_QUOTA_STALE_AFTER_MS, EVENT_TRACE_QUOTA_COOLDOWN, QUOTA_GUARD_NAME,
    };
    use impromptu_turn::{OutputTurnExt, StepDecision};

    let tmp = tempfile::tempdir().unwrap();
    let s = impromptu_store::open_store_path(tmp.path().join("store.db")).unwrap();
    let caller = s.default_caller().clone();
    ensure_quota_tables(&s).unwrap();
    let now_ms = i64::try_from(
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis(),
    )
    .unwrap();

    let register_pair = |model: &str, provider: &str, bucket: QuotaBucket| {
        let bkey = bucket.bucket_key.clone();
        upsert_quota_bucket(&s, &caller, bucket.normalized().unwrap()).unwrap();
        let meta_val =
            serde_json::to_value(ModelMeta { bucket_key: Some(bkey), ..Default::default() })
                .unwrap();
        let sm = StoreModel {
            id: model.into(),
            provider: provider.into(),
            meta: meta_val,
            ..Default::default()
        };
        s.table_put(&caller, &sm, None, false).unwrap();
    };

    // (a) Exhausted non-Gemini bucket with future `reset_time_ms` & `errors429Tracked: true`
    //     blocks pre-dispatch and emits normalized `trace.quota_cooldown` without fake `errors_429`.
    let mut exhausted = QuotaBucket {
        bucket_key: "acme:daily".into(),
        provider: "acme".into(),
        remaining_fraction: Some(0.0),
        reset_time_ms: Some(now_ms + 45_000),
        updated_ms: now_ms,
        ..Default::default()
    };
    exhausted
        .set_typed_meta(&QuotaBucketMeta {
            regime: Some(QuotaRegime::WindowedPool),
            pool_kind: Some(QuotaPoolKind::Model),
            stale_after_ms: Some(DEFAULT_QUOTA_STALE_AFTER_MS),
            errors_429_tracked: Some(true),
            ..Default::default()
        })
        .unwrap();
    register_pair("acme/alpha", "acme", exhausted);

    // (b) Post-reset stale `0%` sample (`reset_time_ms <= now_ms`) does NOT block dispatch.
    let mut expired_zero = QuotaBucket {
        bucket_key: "acme:reset-passed".into(),
        provider: "acme".into(),
        remaining_fraction: Some(0.0),
        reset_time_ms: Some(now_ms - 1_000),
        updated_ms: now_ms - 2_000,
        ..Default::default()
    };
    expired_zero
        .set_typed_meta(&QuotaBucketMeta {
            regime: Some(QuotaRegime::WindowedPool),
            pool_kind: Some(QuotaPoolKind::Model),
            errors_429_tracked: Some(true),
            ..Default::default()
        })
        .unwrap();
    register_pair("acme/recovered", "acme", expired_zero);

    // (c) Shared-slot guardrail (`would_trigger: true`) blocks pre-dispatch even with remaining > 0.
    let mut guarded_slot = QuotaBucket {
        bucket_key: "slot:foundry-1".into(),
        provider: "foundry".into(),
        sharing_scope: "shared_pool".into(),
        remaining_fraction: Some(0.40),
        reset_time_ms: Some(now_ms + 20_000),
        updated_ms: now_ms,
        ..Default::default()
    };
    guarded_slot
        .set_typed_meta(&QuotaBucketMeta {
            regime: Some(QuotaRegime::SharedGuardrail),
            pool_kind: Some(QuotaPoolKind::Slot),
            errors_429_tracked: Some(true),
            guardrail: Some(QuotaGuardrail {
                slot_id: "foundry-1".into(),
                updated_ms: now_ms,
                require_overload: true,
                endpoint_overloaded: true,
                volume_floor_met: true,
                would_trigger: true,
                ..Default::default()
            }),
            ..Default::default()
        })
        .unwrap();
    register_pair("foundry/slot-1", "foundry", guarded_slot);

    // (d) Exhausted bucket with `errors429Tracked: false` still parks pre-dispatch but omits
    //     untracked pre-dispatch 429 telemetry events.
    let mut untracked = QuotaBucket {
        bucket_key: "cli:pool".into(),
        provider: "cli".into(),
        remaining_fraction: Some(0.0),
        reset_time_ms: Some(now_ms + 30_000),
        updated_ms: now_ms,
        ..Default::default()
    };
    untracked
        .set_typed_meta(&QuotaBucketMeta {
            regime: Some(QuotaRegime::RateCeiling),
            pool_kind: Some(QuotaPoolKind::Model),
            errors_429_tracked: Some(false),
            ..Default::default()
        })
        .unwrap();
    register_pair("cli/beta", "cli", untracked);

    let guard = QuotaGuard::default().with_store(s.clone()).with_cooldown_ms(15_000, 120_000);
    let mut ctx = Context::new();
    guard.register(&mut ctx).unwrap();
    let func = ctx
        .funcs
        .iter()
        .find(|f| f.name == "quota_guard.policy")
        .expect("quota_guard.policy")
        .clone();
    let call_guard = |ev: Event| {
        let f = func.clone();
        async move { f.invoke(Input::new(QUOTA_GUARD_NAME, ev, 1), None).await.unwrap() }
    };

    // (a) Exhausted tracked non-Gemini model -> Park + `trace.quota_cooldown` (no fake `errors_429`).
    let out_a: Output = call_guard(Event::new("model.call", json!({"model": "acme/alpha"}))).await;
    assert!(matches!(out_a.decision(), Some(StepDecision::Park(_))));
    let ev_a = out_a.emit.iter().find(|e| e.kind == EVENT_TRACE_QUOTA_COOLDOWN).expect("trace");
    assert_eq!(ev_a.payload["bucket_key"], "acme:daily");
    assert_eq!(ev_a.payload["error_kind"], "bucket_exhausted");
    assert_eq!(ev_a.payload["errors_429_tracked"], true);
    assert_eq!(ev_a.payload["pre_dispatch"], true);
    assert!(ev_a.payload.get("status").is_none());
    assert!(ev_a.payload.get("errors_429").is_none());

    // Actual HTTP 429 on `model.error` for tracked bucket emits `status: 429` + `errors_429: 1`.
    let out_429: Output =
        call_guard(Event::new("model.error", json!({"model": "acme/alpha", "status": 429}))).await;
    let ev_429 =
        out_429.emit.iter().find(|e| e.kind == EVENT_TRACE_QUOTA_COOLDOWN).expect("429 trace");
    assert_eq!(ev_429.payload["status"], 429);
    assert_eq!(ev_429.payload["errors_429_tracked"], true);
    assert_eq!(ev_429.payload["errors_429"], 1);

    // (b) Expired reset window -> NOT blocked!
    let out_b: Output =
        call_guard(Event::new("model.call", json!({"model": "acme/recovered"}))).await;
    assert!(out_b.decision().is_none(), "post-reset stale 0% sample must not block");
    assert!(out_b.emit.is_empty());

    // (c) Triggered shared-slot guardrail -> Park + `error_kind == "shared_guardrail"`.
    let out_c: Output =
        call_guard(Event::new("model.call", json!({"model": "foundry/slot-1"}))).await;
    assert!(matches!(out_c.decision(), Some(StepDecision::Park(_))));
    let ev_c = out_c.emit.iter().find(|e| e.kind == EVENT_TRACE_QUOTA_COOLDOWN).expect("trace");
    assert_eq!(ev_c.payload["error_kind"], "shared_guardrail");
    assert_eq!(ev_c.payload["pool_kind"], "slot");
    assert_eq!(ev_c.payload["slot_id"], "foundry-1");
    assert_eq!(ev_c.payload["guardrail_triggered"], true);
    assert!(ev_c.payload.get("errors_429").is_none());

    // (d) Untracked (`errors429Tracked: false`) -> Park without pre-dispatch 429 telemetry, and
    //     on `model.error` 429 carries `errors_429_tracked: false` without `errors_429`.
    let out_d: Output = call_guard(Event::new("model.call", json!({"model": "cli/beta"}))).await;
    assert!(matches!(out_d.decision(), Some(StepDecision::Park(_))));
    assert!(out_d.emit.is_empty());
    let out_d_err: Output =
        call_guard(Event::new("model.error", json!({"model": "cli/beta", "status": 429}))).await;
    let ev_d = out_d_err.emit.iter().find(|e| e.kind == EVENT_TRACE_QUOTA_COOLDOWN).unwrap();
    assert_eq!(ev_d.payload["errors_429_tracked"], false);
    assert!(ev_d.payload.get("errors_429").is_none());
}

#[tokio::test]
async fn consolidated_models_groups_independent_disable_and_strict_config() {
    use impromptu_core::plugin::{
        EventParams, GroupConfigEntry, HelloParams, HelloReply, PluginManifest,
        CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_models::gemini::GeminiRuntime;
    use impromptu_models::oop_bin::build_models_plugin;
    use impromptu_models::QuotaGuard;
    use impromptu_turn::plugin::EventHandleResult;
    use std::collections::BTreeMap;

    let manifest: PluginManifest =
        toml::from_str(include_str!("../plugin.toml")).expect("plugins/models/plugin.toml");
    let group_names: Vec<&str> = manifest.groups.iter().map(|g| g.name.as_str()).collect();
    assert_eq!(group_names, vec!["models", "gemini", "quota_guard"]);

    // Returns `(HelloReply, 429_event_result)` for a given `group_configs` toggle map.
    async fn hello_and_probe(
        group_configs: BTreeMap<String, GroupConfigEntry>,
    ) -> (HelloReply, EventHandleResult) {
        let (host_io, plugin_io) = tokio::io::duplex(64 * 1024);
        let (pr, pw) = tokio::io::split(plugin_io);
        let srv = tokio::spawn(async move {
            let _ = build_models_plugin().serve_io(pr, pw).await;
        });
        let (hr, hw) = tokio::io::split(host_io);
        let peer = RpcPeer::spawn(tokio::io::BufReader::new(hr), hw, RpcRegistry::new());
        let to = Some(std::time::Duration::from_secs(5));
        let hello: HelloReply = serde_json::from_value(
            peer.call(
                METHOD_PLUGIN_HELLO,
                serde_json::to_value(HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    granted: vec![
                        "models".into(),
                        "net.http".into(),
                        "events.blocking".into(),
                        "events.observe".into(),
                        "events.emit".into(),
                        "store".into(),
                    ],
                    group_configs,
                    ..Default::default()
                })
                .unwrap(),
                to,
                None,
            )
            .await
            .unwrap(),
        )
        .unwrap();
        let probe: EventHandleResult = serde_json::from_value(
            peer.call(
                METHOD_EVENT_HANDLE,
                serde_json::to_value(EventParams {
                    kind: "model.error".into(),
                    payload: json!({"model": "acme/m1", "status": 429, "retry_after_ms": 10_000}),
                    turn: 1,
                    state: None,
                    state_meta: None,
                })
                .unwrap(),
                to,
                None,
            )
            .await
            .unwrap(),
        )
        .unwrap();
        drop(peer);
        srv.abort();
        (hello, probe)
    }

    // 1. `[plugins.gemini] enabled = false`: disables `gemini/*` & `gemini_discover` while keeping
    //    `models` (`echo` provider) and `quota_guard` (live 429 cooldown enforcement) active.
    let (r1, p1) =
        hello_and_probe(BTreeMap::from([("gemini".into(), GroupConfigEntry::disabled())])).await;
    assert_eq!(
        r1.models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
        vec!["models"],
        "gemini model must not register when gemini disabled"
    );
    assert!(!r1.tools.iter().any(|t| t.name == "gemini_discover"));
    assert!(!p1.emit.is_empty() && !p1.state_patch.is_empty(), "quota_guard must stay active");

    // 2. `[plugins.quota_guard] enabled = false`: disables `quota_guard` interception (zero emit,
    //    zero cooldown state_patch on 429) while keeping `models` and `gemini` (including
    //    `gemini/*` + `gemini_discover`) active, and existing `[plugins.gemini]` config loads.
    let (r2, p2) = hello_and_probe(BTreeMap::from([
        ("quota_guard".into(), GroupConfigEntry::disabled()),
        (
            "gemini".into(),
            GroupConfigEntry {
                enabled: true,
                config: json!({"model": "gemini-2.5-flash", "retry": {"max_retries": 2}, "timeout_secs": 90}),
            },
        ),
    ]))
    .await;
    assert_eq!(
        r2.models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
        vec!["models", "gemini"]
    );
    assert!(r2.tools.iter().any(|t| t.name == "gemini_discover"));
    assert!(p2.emit.is_empty() && p2.state_patch.is_empty(), "quota_guard must not intercept");

    // 3. `[plugins.models] enabled = false`: disables `models` cleanly without panic or dangling
    //    `models` provider / `advisor` while `gemini` + `quota_guard` stay active.
    let (r3, p3) =
        hello_and_probe(BTreeMap::from([("models".into(), GroupConfigEntry::disabled())])).await;
    assert_eq!(r3.models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), vec!["gemini"]);
    assert!(r3.tools.iter().any(|t| t.name == "gemini_discover"));
    assert!(!r3.tools.iter().any(|t| t.name == "advisor"));
    assert!(!p3.emit.is_empty() && !p3.state_patch.is_empty(), "quota_guard must stay active");

    // 4. Backward-compatible `[plugins.gemini]` config parsing + strict rejection of malformed values
    //    (zero silent `.unwrap_or_default()` swallowing invalid types or unknown fields).
    let rt = GeminiRuntime::from_config_path(None);
    rt.apply_group_config(&json!({
        "model": "gemini-2.5-pro",
        "base_url": "https://generativelanguage.googleapis.com/v1beta",
        "retry": {"max_retries": 3},
        "timeout_secs": 90
    }))
    .expect("valid [plugins.gemini] config");
    assert!(rt.apply_group_config(&json!({"retry": {"max_retries": "three"}})).is_err());
    assert!(rt.apply_group_config(&json!({"timeout_secs": -1})).is_err());
    assert!(rt.apply_group_config(&json!({"unknown_gemini_knob": true})).is_err());
    assert!(QuotaGuard::from_config_value(&json!({"default_cooldown_ms": "fast"})).is_err());
    assert!(QuotaGuard::from_config_value(
        &json!({"default_cooldown_ms": 60_000, "max_cooldown_ms": 1_000})
    )
    .is_err());
}

#[tokio::test] // allow_core_test
async fn oop_quota_guard_cleared_watermark_unblocks_pre_clear_bucket_and_candidate() {
    use impromptu_core::plugin::{
        EventParams, GroupConfigEntry, HelloParams, HelloReply, HostContext, StateGetParams,
        StateGetResult, CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO,
        METHOD_STATE_GET,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_models::oop_bin::build_models_plugin;
    use impromptu_models::{
        upsert_models_for_provider, upsert_quota_bucket, Model, QuotaBucket, QuotaBucketMeta,
        QuotaPoolKind, QuotaRegime, DEFAULT_QUOTA_STALE_AFTER_MS,
    };
    use impromptu_store::{epoch_now_ms, open_store_path};
    use impromptu_turn::plugin::EventHandleResult;
    use impromptu_turn::StepDecision;
    use serde_json::Value;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    let tmp = tempfile::tempdir().unwrap();
    let store_path = tmp.path().join("store.db");
    let store = open_store_path(&store_path).unwrap();
    let caller = store.default_caller().clone();
    let t0 = epoch_now_ms() - 2_000;
    let t0_u64 = u64::try_from(t0).unwrap();

    // Persist two exhausted pre-clear `QuotaBucket` rows (`updated_ms = t0`, future reset).
    for key in ["acme:primary", "acme:secondary"] {
        let mut qb = QuotaBucket {
            bucket_key: key.into(),
            provider: "acme".into(),
            surface: "api".into(),
            bucket_id: key.into(),
            display_name: key.into(),
            window: Some("5h".into()),
            remaining_fraction: Some(0.0),
            reset_time_ms: Some(t0 + 300_000),
            updated_ms: t0,
            ..Default::default()
        };
        qb.set_typed_meta(&QuotaBucketMeta {
            regime: Some(QuotaRegime::WindowedPool),
            pool_kind: Some(QuotaPoolKind::Model),
            stale_after_ms: Some(DEFAULT_QUOTA_STALE_AFTER_MS),
            errors_429_tracked: Some(true),
            ..Default::default()
        })
        .unwrap();
        upsert_quota_bucket(&store, &caller, qb).unwrap();
    }
    upsert_models_for_provider(
        &store,
        &caller,
        "acme",
        &["acme:primary", "acme:secondary"]
            .into_iter()
            .map(|key| Model {
                id: key.into(),
                provider: "acme".into(),
                bucket_id: Some(key.into()),
                meta: json!({"bucket_key": key}),
                ..Default::default()
            })
            .collect::<Vec<_>>(),
        t0,
    )
    .unwrap();

    // Back host `state/get` with an in-memory map updated from every `EventHandleResult.state_patch`.
    let host_state: Arc<Mutex<BTreeMap<String, Value>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let state_for_rpc = Arc::clone(&host_state);
    let mut host_reg = RpcRegistry::new();
    host_reg
        .register_rpc(METHOD_STATE_GET, move |params: StateGetParams| {
            let val = state_for_rpc.lock().unwrap().get(&params.key).cloned();
            async move { Ok(StateGetResult { value: val }) }
        })
        .unwrap();

    let (host_io, plugin_io) = tokio::io::duplex(64 * 1024);
    let (pr, pw) = tokio::io::split(plugin_io);
    let srv = tokio::spawn(async move {
        let _ = build_models_plugin().serve_io(pr, pw).await;
    });
    let (hr, hw) = tokio::io::split(host_io);
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(hr), hw, host_reg);
    let to = Some(std::time::Duration::from_secs(5));

    let mut group_configs = BTreeMap::new();
    group_configs.insert(
        "quota_guard".into(),
        GroupConfigEntry {
            enabled: true,
            config: json!({
                "candidates": ["acme:primary", "acme:secondary"],
                "park_on_exhausted": true,
            }),
        },
    );
    group_configs.insert("gemini".into(), GroupConfigEntry { enabled: false, config: Value::Null });

    let _hello: HelloReply = serde_json::from_value(
        peer.call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                granted: vec![
                    "models".into(),
                    "events.blocking".into(),
                    "events.observe".into(),
                    "events.emit".into(),
                    "state.read".into(),
                    "state.write".into(),
                    "store".into(),
                ],
                host: HostContext {
                    store_target: Some(store_path.to_string_lossy().into_owned()),
                    ..Default::default()
                },
                group_configs,
                ..Default::default()
            })
            .unwrap(),
            to,
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();

    let send_ev = |kind: &str, payload: Value| {
        let peer = peer.clone();
        let hs = Arc::clone(&host_state);
        let kind = kind.to_string();
        async move {
            let res: EventHandleResult = serde_json::from_value(
                peer.call(
                    METHOD_EVENT_HANDLE,
                    serde_json::to_value(EventParams {
                        kind,
                        payload,
                        turn: 1,
                        state: None,
                        state_meta: None,
                    })
                    .unwrap(),
                    to,
                    None,
                )
                .await
                .unwrap(),
            )
            .unwrap();
            let mut st = hs.lock().unwrap();
            for (k, v) in &res.state_patch {
                match v {
                    Some(val) => {
                        st.insert(k.clone(), val.clone());
                    }
                    None => {
                        st.remove(k);
                    }
                }
            }
            res
        }
    };

    // Before `quota.cleared`: both candidates exhausted -> `model.call` parks.
    let pre = send_ev("model.call", json!({"model": "acme:primary"})).await;
    assert!(
        matches!(pre.decision, Some(StepDecision::Park(_))),
        "expected Park before quota.cleared, got {:?}",
        pre.decision
    );

    // Clear `acme:secondary` at `t0 + 1_000` -> `acme:primary` fails over to `acme:secondary`
    // (proving `pick_healthy_candidate` honors per-candidate cleared watermarks in OOP).
    let _ = send_ev(
        "quota.cleared",
        json!({"model": "acme:secondary", "cleared_at_ms": t0_u64 + 1_000}),
    )
    .await;
    let switched = send_ev("model.call", json!({"model": "acme:primary"})).await;
    assert!(switched.decision.is_none(), "expected failover, got {:?}", switched.decision);
    assert_eq!(
        switched
            .state_patch
            .get("model_hint")
            .and_then(|v| v.as_ref())
            .and_then(|v| v["model"].as_str()),
        Some("acme:secondary")
    );

    // Clear `acme:primary` at `t0 + 1_000` -> direct `model.call` on `acme:primary` proceeds
    // without re-parking on the pre-clear `QuotaBucket` or rewriting `model_hint`.
    let _ =
        send_ev("quota.cleared", json!({"model": "acme:primary", "cleared_at_ms": t0_u64 + 1_000}))
            .await;
    let post = send_ev("model.call", json!({"model": "acme:primary"})).await;
    assert!(post.decision.is_none(), "expected unblocked call, got {:?}", post.decision);
    assert!(
        !post.state_patch.contains_key("model_hint"),
        "acme:primary must not switch once cleared: {:?}",
        post.state_patch
    );

    drop(peer);
    srv.abort();
}

#[tokio::test] // allow_core_test
async fn oop_models_group_config_avoids_reserved_cmd_preserves_exec_and_reloads_atomically() {
    use impromptu_core::plugin::{
        ConfigReloadParams, ConfigReloadResult, GroupConfigEntry, HelloParams, HelloReply,
        HostContext, PluginManifest, CORE_PLUGIN_RPC_VERSION, METHOD_CONFIG_RELOAD,
        METHOD_PLUGIN_HELLO, PLUGIN_POLICY_KEYS,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_models::oop_bin::build_models_plugin;
    use impromptu_turn::plugin::{ModelCompleteParams, ModelCompleteResult, METHOD_MODEL_COMPLETE};
    use impromptu_turn::Message;
    use serde_json::Value;
    use std::collections::BTreeMap;

    // 1. Schema hygiene: zero host-reserved `PLUGIN_POLICY_KEYS` in any `[[groups]]` schema, and
    //    `gemini` schema bounds match `GeminiGroupConfig::validate`.
    let manifest: PluginManifest =
        toml::from_str(include_str!("../plugin.toml")).expect("plugins/models/plugin.toml");
    for grp in &manifest.groups {
        let props = grp
            .config_schema
            .as_ref()
            .and_then(|s| s.get("properties"))
            .and_then(Value::as_object)
            .unwrap();
        for reserved in PLUGIN_POLICY_KEYS {
            assert!(
                !props.contains_key(*reserved),
                "group '{}' schema collides with host-reserved key '{reserved}'",
                grp.name
            );
        }
    }
    let models_props =
        manifest.groups[0].config_schema.as_ref().unwrap()["properties"].as_object().unwrap();
    assert!(models_props.contains_key("exec_cmd"));
    let gem_props =
        manifest.groups[1].config_schema.as_ref().unwrap()["properties"].as_object().unwrap();
    assert_eq!(gem_props["timeout_secs"]["maximum"], 3600);
    assert_eq!(gem_props["temperature"]["maximum"], 2.0);
    assert_eq!(gem_props["thinking_budget"]["minimum"], -1);
    assert_eq!(gem_props["thinking_budget"]["maximum"], 1_000_000);

    // 2. `[models].cmd` `Exec` runtime MUST NOT be shadowed with `Echo` when `[plugins.models]`
    //    only configures `default`, while `exec_cmd` cleanly overrides it.
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[models]\ncmd = \"printf '{\\\"text\\\":\\\"FROM_BASE_EXEC\\\"}'\"\ntimeout_secs = 10\n",
    )
    .unwrap();

    let (host_io, plugin_io) = tokio::io::duplex(64 * 1024);
    let (pr, pw) = tokio::io::split(plugin_io);
    let srv = tokio::spawn(async move {
        let _ = build_models_plugin().serve_io(pr, pw).await;
    });
    let (hr, hw) = tokio::io::split(host_io);
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(hr), hw, RpcRegistry::new());
    let to = Some(std::time::Duration::from_secs(5));

    let mut init_groups = BTreeMap::new();
    init_groups.insert(
        "models".into(),
        GroupConfigEntry { enabled: true, config: json!({"default": "echo"}) },
    );
    let _hello: HelloReply = serde_json::from_value(
        peer.call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                granted: vec![
                    "models".into(),
                    "events.blocking".into(),
                    "events.observe".into(),
                    "events.emit".into(),
                ],
                host: HostContext { config_path: Some(cfg_path), ..Default::default() },
                group_configs: init_groups,
                ..Default::default()
            })
            .unwrap(),
            to,
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();

    let complete = |model: &str| {
        let peer = peer.clone();
        let model = model.to_string();
        async move {
            serde_json::from_value::<ModelCompleteResult>(
                peer.stream(
                    METHOD_MODEL_COMPLETE,
                    serde_json::to_value(ModelCompleteParams {
                        model,
                        messages: vec![Message::user("ping")],
                        tool_specs: vec![],
                        stream: false,
                        effort: None,
                    })
                    .unwrap(),
                    to,
                    None,
                    |_| Ok(()),
                )
                .await
                .unwrap(),
            )
            .unwrap()
        }
    };

    let base_res = complete("echo").await;
    assert_eq!(base_res.reply.text, "FROM_BASE_EXEC");

    // 3. Failed `config/reload` (`-32602` in `quota_guard`) is atomic: does NOT commit an earlier
    //    `models.exec_cmd` mutation in the same reload call.
    let mut bad_reload = BTreeMap::new();
    bad_reload.insert(
        "models".into(),
        GroupConfigEntry {
            enabled: true,
            config: json!({"exec_cmd": "printf '{\"text\":\"HALF_APPLIED\"}'"}),
        },
    );
    bad_reload.insert(
        "quota_guard".into(),
        GroupConfigEntry {
            enabled: true,
            config: json!({"default_cooldown_ms": 60_000, "max_cooldown_ms": 100}),
        },
    );
    let err = peer
        .call(
            METHOD_CONFIG_RELOAD,
            serde_json::to_value(ConfigReloadParams {
                config: Value::Null,
                group_configs: bad_reload,
            })
            .unwrap(),
            to,
            None,
        )
        .await
        .expect_err("invalid quota_guard must fail config/reload");
    assert_eq!(err.code, -32602);
    assert_eq!(
        complete("echo").await.reply.text,
        "FROM_BASE_EXEC",
        "failed config/reload must not leave models group half-applied"
    );

    // 4. Valid `exec_cmd` reload applies cleanly.
    let mut ok_reload = BTreeMap::new();
    ok_reload.insert(
        "models".into(),
        GroupConfigEntry {
            enabled: true,
            config: json!({"exec_cmd": "printf '{\"text\":\"FROM_GROUP_EXEC\"}'"}),
        },
    );
    let _: ConfigReloadResult = serde_json::from_value(
        peer.call(
            METHOD_CONFIG_RELOAD,
            serde_json::to_value(ConfigReloadParams {
                config: Value::Null,
                group_configs: ok_reload,
            })
            .unwrap(),
            to,
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(complete("echo").await.reply.text, "FROM_GROUP_EXEC");

    // 5. Gemini-only reload keeps `models.refresh` and `store.event` subscriptions matching
    //    `plugins/models/plugin.toml`.
    let mut gem_only = BTreeMap::new();
    gem_only.insert("models".into(), GroupConfigEntry { enabled: false, config: Value::Null });
    gem_only.insert("gemini".into(), GroupConfigEntry { enabled: true, config: Value::Null });
    gem_only.insert("quota_guard".into(), GroupConfigEntry { enabled: false, config: Value::Null });
    let gem_res: ConfigReloadResult = serde_json::from_value(
        peer.call(
            METHOD_CONFIG_RELOAD,
            serde_json::to_value(ConfigReloadParams {
                config: Value::Null,
                group_configs: gem_only,
            })
            .unwrap(),
            to,
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    let patterns: Vec<&str> = gem_res.events.iter().map(|e| e.pattern.as_str()).collect();
    assert_eq!(patterns, vec!["models.refresh", "store.event"]);

    drop(peer);
    srv.abort();
}

#[test]
fn bucket_meta_null_overlay_guardrail_freshness_link_scheme_and_gemini_nan_capacity() {
    use impromptu_models::gemini::plugin::{is_gemini_model_spec, usage_to_catalog_delta};
    use impromptu_models::gemini::{GeminiQuotaHint, GeminiUsage, GeminiUsageEvent};
    use impromptu_models::{
        apply_catalog_delta, list_quota_buckets, QuotaBucketMeta, QuotaGuardrail, QuotaPoolKind,
        QuotaRegime, QuotaSourceLink, DEFAULT_QUOTA_STALE_AFTER_MS,
    };
    use impromptu_models::{CatalogBucketEntry, CatalogDelta};
    use impromptu_store::open_store_path;

    // (a) `verified_user_quota_429_count_1h` never fabricates `Some(0)` when unset.
    let unset_tracked = QuotaBucketMeta { errors_429_tracked: Some(true), ..Default::default() };
    assert_eq!(unset_tracked.verified_user_quota_429_count_1h(), None);
    let zero_tracked = QuotaBucketMeta {
        errors_429_tracked: Some(true),
        user_quota_429_count_1h: Some(0),
        ..Default::default()
    };
    assert_eq!(zero_tracked.verified_user_quota_429_count_1h(), Some(0));

    // (b) `QuotaSourceLink` enforces `http://` / `https://` at Store boundary.
    assert!(QuotaSourceLink { label: "Bad".into(), url: "javascript:alert(1)".into() }
        .normalized()
        .is_err());
    assert!(QuotaSourceLink { label: "Bad".into(), url: "data:text/html,hi".into() }
        .normalized()
        .is_err());
    assert!(QuotaSourceLink { label: "Ok".into(), url: "HTTPS://example.com/dash".into() }
        .normalized()
        .is_ok());

    // (c) Guardrail freshness + clamp anchor use `g.updated_ms` (not a fresher bucket touch), and
    //     explicit JSON `null` clears `circuitOpenUntilMs` and `guardrail` while preserving omitted keys.
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store_path(tmp.path().join("store.db")).unwrap();
    let caller = store.default_caller().clone();
    let t0: i64 = 1_800_000_000_000;
    let init_meta = QuotaBucketMeta {
        regime: Some(QuotaRegime::SharedGuardrail),
        pool_kind: Some(QuotaPoolKind::Slot),
        stale_after_ms: Some(DEFAULT_QUOTA_STALE_AFTER_MS),
        circuit_open_until_ms: Some(t0 + 120_000),
        errors_429_tracked: Some(true),
        guardrail: Some(QuotaGuardrail {
            slot_id: "slot-a".into(),
            updated_ms: t0,
            would_trigger: true,
            clamp_hours: Some(1.0),
            ..Default::default()
        }),
        ..Default::default()
    };
    apply_catalog_delta(
        &store,
        &caller,
        &CatalogDelta {
            provider: "acme".into(),
            discovered_at_ms: t0,
            buckets: vec![CatalogBucketEntry {
                bucket_key: "slot:slot-a".into(),
                provider: "acme".into(),
                surface: "api".into(),
                bucket_id: "slot-a".into(),
                display_name: "Slot A".into(),
                window: "5m".into(),
                meta: init_meta.to_value().unwrap(),
                ..Default::default()
            }],
            ..Default::default()
        },
    )
    .unwrap();

    // Clear `circuitOpenUntilMs` via explicit `null` while bumping `bucket.updated_ms` by 5m:
    // `guardrail` is still fresh (5m <= 15m) and clamp anchors to `t0 + 1h` (NOT `t0 + 5m + 1h`).
    let t_touch = t0 + 300_000;
    apply_catalog_delta(
        &store,
        &caller,
        &CatalogDelta {
            provider: "acme".into(),
            discovered_at_ms: t_touch,
            buckets: vec![CatalogBucketEntry {
                bucket_key: "slot:slot-a".into(),
                provider: "acme".into(),
                surface: "api".into(),
                bucket_id: "slot-a".into(),
                display_name: "Slot A".into(),
                window: "5m".into(),
                meta: json!({"circuitOpenUntilMs": null}),
                ..Default::default()
            }],
            ..Default::default()
        },
    )
    .unwrap();
    let row = list_quota_buckets(&store).unwrap().pop().unwrap().record;
    assert_eq!(row.typed_meta().circuit_open_until_ms, None);
    assert_eq!(row.typed_meta().pool_kind, Some(QuotaPoolKind::Slot));
    assert_eq!(row.active_block_until_ms(t_touch, 60_000), Some(t0 + 3_600_000));

    // At `t0 + 20m` (> 15m `staleAfterMs`), even with a fresh bucket touch at `t0 + 19m`, the
    // stale `g.updated_ms = t0` guardrail no longer blocks.
    let mut touched_late = row.clone();
    touched_late.updated_ms = t0 + 19 * 60_000;
    assert_eq!(touched_late.active_block_until_ms(t0 + 20 * 60_000, 60_000), None);

    // Explicit `"guardrail": null` clears the guardrail completely.
    apply_catalog_delta(
        &store,
        &caller,
        &CatalogDelta {
            provider: "acme".into(),
            discovered_at_ms: t_touch + 1_000,
            buckets: vec![CatalogBucketEntry {
                bucket_key: "slot:slot-a".into(),
                provider: "acme".into(),
                surface: "api".into(),
                bucket_id: "slot-a".into(),
                display_name: "Slot A".into(),
                window: "5m".into(),
                meta: json!({"guardrail": null}),
                ..Default::default()
            }],
            ..Default::default()
        },
    )
    .unwrap();
    let cleared_row = list_quota_buckets(&store).unwrap().pop().unwrap().record;
    assert!(cleared_row.typed_meta().guardrail.is_none());
    assert_eq!(cleared_row.typed_meta().errors_429_tracked, Some(true));

    // (d) Case-insensitive `gemini:`/`gemini/` spec detection + non-finite header resilience.
    assert!(is_gemini_model_spec("GEMINI:gemini-2.5-flash"));
    assert!(is_gemini_model_spec("Gemini/gemini-2.5-flash"));
    assert!(!is_gemini_model_spec("gateway:gemini-2.5-flash"));
    let delta = usage_to_catalog_delta(&GeminiUsageEvent {
        model_id: "gemini/gemini-2.5-flash".into(),
        bare_model: "gemini-2.5-flash".into(),
        surface: "gemini_api".into(),
        tier: "standard".into(),
        ts_ms: t0,
        latency_ms: 12,
        http_status: 429,
        is_429: true,
        usage: GeminiUsage::default(),
        error: Some("429".into()),
        quota: Some(GeminiQuotaHint {
            bucket_key: "gemini:standard:gemini-2.5-flash".into(),
            bucket_id: "standard:gemini-2.5-flash".into(),
            surface: "gemini_api".into(),
            capacity: Some(f64::NAN),
            capacity_unit: Some("RPM".into()),
            remaining_fraction: None,
            remaining_units_est: None,
            reset_time_ms: None,
            reset_after_ms: None,
        }),
    });
    let gem_meta =
        QuotaBucketMeta::from_value(&delta.health_events[0].quota.as_ref().unwrap().meta);
    assert_eq!(gem_meta.pool_kind, Some(QuotaPoolKind::Model));
    assert_eq!(gem_meta.stale_after_ms, Some(DEFAULT_QUOTA_STALE_AFTER_MS));
    assert_eq!(gem_meta.errors_429_tracked, Some(true));
    assert_eq!(gem_meta.circuit_open_until_ms, Some(t0 + 60_000));
    assert_eq!(gem_meta.rpm_limit, None);
}

#[test]
fn effective_headroom_fraction_tightest_bucket_selection_and_solo_preset_quota_guard() {
    use impromptu_core::config::parse_toml_str;
    use impromptu_models::policy::{
        QuotaBudget, QuotaEvalCtx, QuotaGuard, EVENT_TRACE_QUOTA_COOLDOWN,
    };
    use impromptu_models::{
        read_normalized_store_buckets, GuardrailDim, QuotaBucketMeta, QuotaDialSignal,
        QuotaGuardrail, QuotaGuardrailDims, QuotaMetric5m, QuotaRegime,
        DEFAULT_QUOTA_STALE_AFTER_MS,
    };
    use std::collections::BTreeMap;

    let now_ms = 1_797_900_000_000i64;
    let approx = |got: Option<f64>, want: f64| {
        let v = got.unwrap_or_else(|| panic!("expected Some({want}), got None"));
        assert!((v - want).abs() < 1e-9, "expected {want}, got {v}");
    };

    // Unmetered, no_limit, empty, stale, and expired-reset buckets never fabricate 0% or 100%.
    let mut b = QuotaBucket {
        bucket_key: "prov:unmetered".into(),
        provider: "prov".into(),
        no_limit: true,
        remaining_fraction: Some(0.1),
        reset_time_ms: Some(now_ms + 60_000),
        updated_ms: now_ms,
        ..Default::default()
    };
    assert_eq!(b.effective_headroom_fraction(now_ms), None);
    b.no_limit = false;
    b.set_typed_meta(&QuotaBucketMeta {
        regime: Some(QuotaRegime::Unmetered),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(b.effective_headroom_fraction(now_ms), None);

    let expired = QuotaBucket {
        bucket_key: "prov:expired".into(),
        provider: "prov".into(),
        remaining_fraction: Some(0.0),
        reset_time_ms: Some(now_ms - 1_000),
        updated_ms: now_ms - 2_000,
        ..Default::default()
    };
    assert_eq!(expired.effective_headroom_fraction(now_ms), None);

    let stale = QuotaBucket {
        bucket_key: "prov:stale".into(),
        provider: "prov".into(),
        remaining_fraction: Some(0.05),
        updated_ms: now_ms - DEFAULT_QUOTA_STALE_AFTER_MS - 1,
        ..Default::default()
    };
    assert_eq!(stale.effective_headroom_fraction(now_ms), None);

    // Multi-signal bucket picks the tightest fresh reading across remaining_fraction, guardrail,
    // utilizationPct15m, dial, and metrics5m.
    let mut multi = QuotaBucket {
        bucket_key: "slot:shared-a".into(),
        provider: "prov".into(),
        surface: "prov:prod".into(),
        bucket_id: "shared-a".into(),
        remaining_fraction: Some(0.80),
        reset_time_ms: Some(now_ms + 300_000),
        updated_ms: now_ms,
        ..Default::default()
    };
    let mut meta = QuotaBucketMeta {
        regime: Some(QuotaRegime::SharedGuardrail),
        errors_429_tracked: Some(true),
        utilization_pct_15m: Some(40.0), // 0.60 headroom
        guardrail: Some(QuotaGuardrail {
            slot_id: "shared-a".into(),
            updated_ms: now_ms,
            dims: QuotaGuardrailDims {
                qps: GuardrailDim::compute(3.0, 16.0, 1.0, 0.25).unwrap(), // 0.75 prox -> 0.25 headroom
                input_tps: GuardrailDim::compute(10.0, 400.0, 10.0, 0.25).unwrap(),
                uncached_input_tps: Some(
                    GuardrailDim::compute(80.0, 400.0, 10.0, 0.25).unwrap(), // 0.80 prox -> 0.20 headroom
                ),
                output_tps: GuardrailDim::compute(1.0, 100.0, 10.0, 0.25).unwrap(),
            },
            ..Default::default()
        }),
        dial: Some(QuotaDialSignal {
            source: "pool".into(),
            ratio: Some(0.82), // 0.18 headroom
            ts_ms: Some(now_ms),
            ..Default::default()
        }),
        metrics_5m: vec![QuotaMetric5m {
            id: "uncached_input_tps".into(),
            usage: Some(88.0),
            level: Some(100.0), // 0.12 headroom
            ts_ms: Some(now_ms),
            ..Default::default()
        }],
        ..Default::default()
    };
    multi.set_typed_meta(&meta).unwrap();
    approx(multi.effective_headroom_fraction(now_ms), 0.12);
    assert_eq!(multi.active_block_until_ms(now_ms, 30_000), None);

    // Stale metric falls back to dial (0.18); stale dial falls back to guardrail
    // uncached_input_tps (0.20), and clearing it falls back to guardrail QPS (0.25).
    meta.metrics_5m[0].ts_ms = Some(now_ms - DEFAULT_QUOTA_STALE_AFTER_MS - 1);
    multi.set_typed_meta(&meta).unwrap();
    approx(multi.effective_headroom_fraction(now_ms), 0.18);
    meta.dial.as_mut().unwrap().ts_ms = Some(now_ms - DEFAULT_QUOTA_STALE_AFTER_MS - 1);
    multi.set_typed_meta(&meta).unwrap();
    approx(multi.effective_headroom_fraction(now_ms), 0.20);
    meta.guardrail.as_mut().unwrap().dims.uncached_input_tps = None;
    multi.set_typed_meta(&meta).unwrap();
    approx(multi.effective_headroom_fraction(now_ms), 0.25);

    // `read_normalized_store_buckets` prefers the tightest metered bucket (e.g. `slot:shared-a`)
    // over an unmetered primary bucket when neither is blocking, and prefers blocking over both.
    let store = impromptu_store::in_memory_store();
    let caller = Caller::new("test");
    let model = Model {
        id: "shared-a-high".into(),
        provider: "prov".into(),
        bucket_id: Some("internal".into()),
        ..Default::default()
    }
    .with_typed_meta(&ModelMeta {
        bucket_key: Some("prov:internal".into()),
        slot_id: Some("shared-a".into()),
        ..Default::default()
    });
    upsert_models_for_provider(&store, &caller, "prov", &[model], now_ms).unwrap();
    upsert_quota_bucket(
        &store,
        &caller,
        QuotaBucket {
            bucket_key: "prov:internal".into(),
            provider: "prov".into(),
            bucket_id: "internal".into(),
            no_limit: true,
            updated_ms: now_ms,
            ..Default::default()
        },
    )
    .unwrap();
    upsert_quota_bucket(&store, &caller, multi.clone()).unwrap();
    let resolved = read_normalized_store_buckets(
        Some(&store),
        &["shared-a-high".to_string()],
        now_ms as u64,
        30_000,
    );
    assert_eq!(resolved.get("shared-a-high").unwrap().bucket_key, "slot:shared-a");

    // Blocking bucket reports 0.0 headroom and enriches `trace.quota_cooldown` with `headroom_fraction`.
    meta.circuit_open_until_ms = Some(now_ms + 45_000);
    multi.set_typed_meta(&meta).unwrap();
    approx(multi.effective_headroom_fraction(now_ms), 0.0);
    assert_eq!(multi.active_block_until_ms(now_ms, 30_000), Some(now_ms + 45_000));
    let mut buckets = BTreeMap::new();
    buckets.insert("shared-a-high".to_string(), multi);
    let empty_marks = BTreeMap::new();
    let empty_cleared = BTreeMap::new();
    let dec = QuotaGuard::default()
        .evaluate_with_buckets(
            "model.call",
            &json!({ "model": "shared-a-high" }),
            QuotaBudget::default(),
            QuotaEvalCtx {
                marks: &empty_marks,
                buckets: &buckets,
                cleared: &empty_cleared,
                now_ms: now_ms as u64,
            },
        )
        .unwrap();
    assert!(dec.is_park());
    let trace = dec
        .emit
        .iter()
        .find(|e| e.kind == EVENT_TRACE_QUOTA_COOLDOWN)
        .expect("trace.quota_cooldown emitted");
    assert_eq!(trace.payload["headroom_fraction"], json!(0.0));

    // Checked-in `specs/user-docs.md` solo preset `[plugins.quota_guard]` parses strictly.
    let doc = include_str!("../../../specs/user-docs.md");
    let marker = "```toml\n# solo-tight-budget.toml\n";
    let start = doc.find(marker).expect("solo-tight-budget.toml block in specs/user-docs.md")
        + "```toml\n".len();
    let end = doc[start..].find("\n```").expect("closing fence") + start;
    let preset: serde_json::Value = parse_toml_str(&doc[start..end]).unwrap();
    let qg = QuotaGuard::from_config_value(&preset["plugins"]["quota_guard"]).unwrap();
    assert_eq!(qg.default_cooldown_ms, 60_000);
    assert_eq!(qg.max_cooldown_ms, 600_000);
    assert!(qg.park_on_exhausted);
    assert_eq!(qg.max_total_tokens, Some(2_000_000));
    assert!((qg.warn_at_ratio - 0.75).abs() < 1e-9);
}
