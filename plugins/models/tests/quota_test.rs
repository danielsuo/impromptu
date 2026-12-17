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
            multi_ops.push(impromptu_store::CommitOp::table_put(&caller.principal, &s, true).unwrap());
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
    assert_eq!(query_quota_history(&store, Some("anthropic:unthrottled"), 0, None).unwrap().len(), 1);
    assert_eq!(query_quota_history(&store, Some("cloud_a:prod:bucket-00"), 0, None).unwrap().len(), 500);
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
    upsert_models_for_provider(&store, &caller, "example", &[bare_refresh], now_ms + 1_000).unwrap();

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
    assert_eq!(query_quota_history(&store, Some("gemini:legacy-only"), 0, None).unwrap().len(), 550);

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
