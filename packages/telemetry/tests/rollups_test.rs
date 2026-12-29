use impromptu_telemetry::rollups::{
    build_slot_and_endpoint_rollups, build_slot_and_endpoint_rollups_with_profiles,
};
use impromptu_telemetry::QuotaProfile;
use serde_json::{json, Value};

#[test]
fn deduplicates_prefixed_aliases_and_filters_endpoints() {
    let models = vec![
        json!({
            "id": "slot-a-high",
            "provider": "alpha",
            "surface": "alpha:prod",
            "slot_family": "slot-a",
            "slot_label": "Slot A",
            "slot_tier": "Primary",
            "serving_path": "/pool/a",
            "source_links": [
                { "label": "Dash", "kind": "monitoring", "url": "https://example.invalid/dash", "surface": "alpha:prod" },
                { "label": "Local", "kind": "local", "path": "~/.local/state/usage.json", "surface": "local" }
            ],
            "aliases": ["cli:slot-a-high"],
            "aggregate_samples": [
                { "surface": "alpha:canary", "reqs_1h": 40.0, "throttled_1h": 0.0, "errors_1h": 0.0 },
                { "surface": "alpha:prod", "reqs_1h": 60.0, "throttled_1h": 2.0, "errors_1h": 2.0 }
            ],
            "my_usage": {
                "w1h": { "requests": 3, "tokens_in": 300 },
                "w24h": { "requests": 9, "tokens_in": 900 },
                "wall": { "requests": 15, "tokens_in": 1500 },
                "endpoints": {
                    "alpha:canary": {
                        "w1h": { "requests": 1, "tokens_in": 100 },
                        "w24h": { "requests": 3, "tokens_in": 300 },
                        "wall": { "requests": 5, "tokens_in": 500 }
                    },
                    "alpha:prod": {
                        "w1h": { "requests": 2, "tokens_in": 200 },
                        "w24h": { "requests": 6, "tokens_in": 600 },
                        "wall": { "requests": 10, "tokens_in": 1000 }
                    }
                }
            }
        }),
        json!({
            "id": "cli:slot-a-high",
            "provider": "cli",
            "surface": "cli",
            "slot_family": "slot-a",
            "aggregate_samples": [
                { "surface": "alpha:canary", "reqs_1h": 40.0, "throttled_1h": 0.0, "errors_1h": 0.0 }
            ],
            "my_usage": {
                "w1h": { "requests": 3, "tokens_in": 300 },
                "w24h": { "requests": 9, "tokens_in": 900 },
                "wall": { "requests": 15, "tokens_in": 1500 }
            }
        }),
        json!({
            "id": "plain-model",
            "provider": "beta",
            "surface": "alpha:nightly",
            "aggregate_samples": [
                { "surface": "alpha:nightly", "reqs_1h": 25.0, "throttled_1h": 0.0, "errors_1h": 0.0 }
            ],
            "my_usage": { "w1h": { "requests": 1 }, "w24h": { "requests": 2 }, "wall": { "requests": 3 } },
            "source_links": [
                { "label": "Daily Monitor", "kind": "monitoring", "url": "https://example.invalid/m/daily", "surface": "alpha:nightly" },
                { "label": "Local Store", "kind": "local", "path": "~/.local/state/usage_store.json", "surface": "local" },
                { "label": "Unrelated Ep", "kind": "api", "url": "https://example.invalid/other", "surface": "other:ep" }
            ]
        }),
        json!({
            "id": "cli:plain-model",
            "provider": "cli",
            "surface": "cli",
            "aggregate_samples": [
                { "surface": "alpha:nightly", "reqs_1h": 25.0, "throttled_1h": 0.0, "errors_1h": 0.0 }
            ],
            "my_usage": { "w1h": { "requests": 1 }, "w24h": { "requests": 2 }, "wall": { "requests": 3 } }
        }),
    ];
    let empty_store = json!({ "per_model": {} });
    let all = build_slot_and_endpoint_rollups(&models, &empty_store, None);
    assert_eq!(all.slot_rollups.len(), 1);
    assert_eq!(all.slot_rollups[0]["mine_1h"]["requests"], 3);
    assert_eq!(all.slot_rollups[0]["mine_1h"]["rpm"], 0.05);
    assert_eq!(all.slot_rollups[0]["mine_1h"]["throttle_pct"], 0.0);
    assert_eq!(all.slot_rollups[0]["mine_24h"]["requests"], 9);
    assert_eq!(all.slot_rollups[0]["all_users_1h"]["reqs_1h"], 100.0);
    assert_eq!(all.slot_rollups[0]["source_links"].as_array().unwrap().len(), 2);
    assert_eq!(all.mine_usage_summary["source_links"].as_array().unwrap().len(), 5);

    let daily_ep = all.endpoint_rollups.iter().find(|e| e["endpoint"] == "alpha:nightly").unwrap();
    assert_eq!(daily_ep["provider"], "alpha");
    assert_eq!(daily_ep["all_users_1h"]["reqs_1h"], 25.0);
    assert_eq!(daily_ep["mine_24h"]["requests"], 2);
    let daily_links = daily_ep["source_links"].as_array().unwrap();
    assert_eq!(daily_links.len(), 2, "daily_ep links={daily_links:?}");
    assert!(daily_links.iter().any(|l| l["label"] == "Daily Monitor"));
    assert!(daily_links.iter().any(|l| l["kind"] == "local"));
    assert!(!daily_links.iter().any(|l| l["surface"] == "other:ep"));

    let prod_ep = all.endpoint_rollups.iter().find(|e| e["endpoint"] == "alpha:prod").unwrap();
    assert_eq!(prod_ep["source_links"].as_array().unwrap().len(), 2);

    let filtered = build_slot_and_endpoint_rollups(&models, &empty_store, Some("alpha:canary"));
    assert_eq!(filtered.slot_rollups[0]["all_users_1h"]["reqs_1h"], 40.0);
    assert_eq!(filtered.slot_rollups[0]["mine_1h"]["requests"], 1);
    assert_eq!(filtered.slot_rollups[0]["mine_24h"]["requests"], 3);
    assert_eq!(filtered.slot_rollups[0]["mine_all"]["requests"], 5);
    assert_eq!(filtered.slot_rollups[0]["variant_breakdown"][0]["mine_24h"]["requests"], 3);
    assert_eq!(filtered.endpoint_rollups.len(), 1);
    assert_eq!(filtered.endpoint_rollups[0]["mine_24h"]["requests"], 3);

    let filtered_none = build_slot_and_endpoint_rollups(&models, &empty_store, Some("other:ep"));
    assert_eq!(filtered_none.slot_rollups[0]["mine_24h"]["requests"], 0);
    assert!(filtered_none.slot_rollups[0]["variant_breakdown"].as_array().unwrap().is_empty());
}

#[test]
fn splits_429_5xx_tracks_429_provenance_isolates_secondary_and_drops_ghost_prod_daily() {
    let models = vec![
        json!({
            "id": "pool-slot2-shared-high",
            "provider": "provider-a",
            "surface": "provider-a:prod+nightly",
            "slot_family": "pool-slot2-shared",
            "slot_label": "Slot 2 · Backup",
            "slot_tier": "Backup",
            "serving_path": "/pool/slot-2",
            "source_links": [
                { "label": "Daily Monitor", "kind": "monitoring", "url": "https://example.invalid/m/daily", "surface": "provider-a:nightly" },
                { "label": "Other Provider", "kind": "api", "url": "https://example.invalid/other", "surface": "other:ep" }
            ],
            "aggregate_samples": [
                {
                    "surface": "provider-a:prod",
                    "reqs_1h": 100.0,
                    "throttled_1h": 10.0,
                    "capacity_429_1h": 10.0,
                    "user_quota_429_1h": 25.0,
                    "errors_1h": 65.0,
                    "errors_5xx_1h": 65.0
                },
                {
                    "surface": "provider-a:nightly",
                    "reqs_1h": 50.0,
                    "throttled_1h": 0.0,
                    "capacity_429_1h": 0.0,
                    "user_quota_429_1h": 5.0,
                    "errors_1h": 0.0,
                    "errors_5xx_1h": 0.0
                }
            ],
            "my_usage": {
                "w1h": { "requests": 4, "errors_429": 0, "errors_429_tracked": false, "tokens_in": 100, "tokens_cached": 150, "tokens_out": 20, "tokens_thought": 5 },
                "w24h": { "requests": 4, "errors_429": 0, "errors_429_tracked": false, "tokens_in": 100, "tokens_cached": 150, "tokens_out": 20, "tokens_thought": 5 },
                "wall": { "requests": 4, "errors_429": 0, "errors_429_tracked": false, "tokens_in": 100, "tokens_cached": 150, "tokens_out": 20, "tokens_thought": 5 },
                "endpoints": {
                    "provider-a:prod": {
                        "endpoint_inferred": true,
                        "endpoint_label": "provider-a:prod (from config)",
                        "w1h": { "requests": 4, "errors_429": 0, "errors_429_tracked": false, "tokens_in": 100, "tokens_cached": 150, "tokens_out": 20, "tokens_thought": 5 },
                        "w24h": { "requests": 4, "errors_429": 0, "errors_429_tracked": false, "tokens_in": 100, "tokens_cached": 150, "tokens_out": 20, "tokens_thought": 5 },
                        "wall": { "requests": 4, "errors_429": 0, "errors_429_tracked": false, "tokens_in": 100, "tokens_cached": 150, "tokens_out": 20, "tokens_thought": 5 }
                    }
                }
            }
        }),
        json!({
            "id": "provider-b:pool-slot2-shared-high",
            "provider": "provider-b",
            "surface": "provider-b",
            "slot_family": "pool-slot2-shared",
            "aggregate_samples": [
                {
                    "surface": "provider-a:preprod-daily",
                    "reqs_1h": 200.0,
                    "throttled_1h": 4.0,
                    "capacity_429_1h": 4.0,
                    "user_quota_429_1h": 0.0,
                    "errors_1h": 2.0,
                    "errors_5xx_1h": 2.0
                }
            ],
            "my_usage": {
                "w1h": { "requests": 2, "errors_429": 1, "errors_429_tracked": true, "tokens_in": 200, "tokens_cached": 50, "tokens_out": 30 },
                "w24h": { "requests": 2, "errors_429": 1, "errors_429_tracked": true, "tokens_in": 200, "tokens_cached": 50, "tokens_out": 30 },
                "wall": { "requests": 2, "errors_429": 1, "errors_429_tracked": true, "tokens_in": 200, "tokens_cached": 50, "tokens_out": 30 },
                "endpoints": {
                    "provider-b": {
                        "endpoint_inferred": false,
                        "endpoint_label": "provider-b",
                        "w1h": { "requests": 2, "errors_429": 1, "errors_429_tracked": true, "tokens_in": 200, "tokens_cached": 50, "tokens_out": 30 },
                        "w24h": { "requests": 2, "errors_429": 1, "errors_429_tracked": true, "tokens_in": 200, "tokens_cached": 50, "tokens_out": 30 },
                        "wall": { "requests": 2, "errors_429": 1, "errors_429_tracked": true, "tokens_in": 200, "tokens_cached": 50, "tokens_out": 30 }
                    }
                }
            }
        }),
        json!({
            "id": "uncalled-provider-a",
            "provider": "provider-a",
            "surface": "provider-a:prod+nightly",
            "endpoints": [{ "surface": "prod", "serving_path": "/pool/prod" }]
        }),
    ];
    let buckets: Vec<QuotaProfile> = vec![serde_json::from_value(json!({
        "bucket_key": "provider-a:prod+nightly:internal",
        "surface": "provider-a:prod+nightly",
        "rollup_group": "provider-a",
        "meta": {
            "surface_aggregate_totals": {
                "provider-a:prod": {
                    "surface": "provider-a:prod",
                    "reqs_1h": 1000.0,
                    "rpm": 16.67,
                    "capacity_429_1h": 10.0,
                    "capacity_429_pct": 1.0,
                    "user_quota_429_1h": 25.0,
                    "user_quota_429_pct": 2.5,
                    "errors_5xx_1h": 65.0,
                    "errors_5xx_pct": 6.5
                }
            }
        }
    }))
    .unwrap()];
    let empty_store = json!({ "per_model": {} });
    let out = build_slot_and_endpoint_rollups_with_profiles(&models, &empty_store, &buckets, None);

    // No ghost provider-a:prod+nightly endpoint row when provider-a:prod and provider-a:nightly cover it.
    assert!(
        out.endpoint_rollups.iter().all(|e| e["endpoint"] != "provider-a:prod+nightly"),
        "unexpected provider-a:prod+nightly ghost rollup: {:?}",
        out.endpoint_rollups
    );
    // provider-b:* row is NOT dropped by deduplication when provider == "provider-b".
    assert_eq!(out.slot_rollups[0]["mine_1h"]["requests"], 6);
    assert_eq!(out.slot_rollups[0]["all_users_1h"]["reqs_1h"], 350.0);
    assert_eq!(out.slot_rollups[0]["all_users_1h"]["capacity_429_1h"], 14.0);
    assert_eq!(out.slot_rollups[0]["all_users_1h"]["user_quota_429_1h"], 30.0);
    assert_eq!(out.slot_rollups[0]["all_users_1h"]["errors_5xx_1h"], 67.0);

    let prod_ep = out.endpoint_rollups.iter().find(|e| e["endpoint"] == "provider-a:prod").unwrap();
    assert_eq!(prod_ep["endpoint_inferred"], true);
    assert_eq!(prod_ep["endpoint_label"], "provider-a:prod (from config)");
    assert_eq!(prod_ep["mine_1h"]["errors_429_tracked"], false);
    assert_eq!(prod_ep["mine_1h"]["tokens_cached"], 100);
    assert_eq!(prod_ep["mine_1h"]["non_cached_tokens"], 25);
    assert_eq!(prod_ep["surface_totals"]["reqs_1h"], 1000.0);
    // Data-driven rollup_group shares provider-a:nightly link onto provider-a:prod without hardcoding.
    let prod_links = prod_ep["source_links"].as_array().unwrap();
    assert!(prod_links.iter().any(|l| l["label"] == "Daily Monitor"), "links={prod_links:?}");
    assert!(!prod_links.iter().any(|l| l["surface"] == "other:ep"), "links={prod_links:?}");

    let sec_ep = out.endpoint_rollups.iter().find(|e| e["endpoint"] == "provider-b").unwrap();
    assert_eq!(sec_ep["mine_1h"]["requests"], 2);
    assert_eq!(sec_ep["mine_1h"]["errors_429_tracked"], true);
    assert_eq!(sec_ep["mine_1h"]["throttle_pct"], 50.0);

    // Slot variants merge by canonical bare variant ID (no duplicate provider-b:pool-slot2-shared-high).
    let variants = out.slot_rollups[0]["variants"].as_array().unwrap();
    assert_eq!(variants, &vec![json!("pool-slot2-shared-high")]);
    let vb = out.slot_rollups[0]["variant_breakdown"].as_array().unwrap();
    assert_eq!(vb.len(), 1);
    assert_eq!(vb[0]["model"], "pool-slot2-shared-high");
    assert_eq!(vb[0]["mine_1h"]["requests"], 6);
    assert_eq!(vb[0]["all_users_1h"]["reqs_1h"], 350.0);
}

#[test]
fn rollup_group_shares_source_links_only_within_matching_group() {
    let models = vec![json!({
        "id": "m-group",
        "provider": "alpha",
        "surface": "alpha:prod+nightly",
        "slot_family": "slot-1",
        "source_links": [
            { "label": "Daily Mon", "kind": "monitoring", "url": "https://example.invalid/daily", "surface": "alpha:nightly" },
            { "label": "Group Mon", "kind": "monitoring", "url": "https://example.invalid/group", "surface": "alpha-pool" },
            { "label": "Beta Mon", "kind": "monitoring", "url": "https://example.invalid/beta", "surface": "beta:prod" }
        ],
        "aggregate_samples": [
            { "surface": "alpha:prod", "reqs_1h": 10.0 },
            { "surface": "alpha:nightly", "reqs_1h": 5.0 },
            { "surface": "beta:prod", "reqs_1h": 3.0 }
        ]
    })];
    let buckets: Vec<QuotaProfile> = vec![serde_json::from_value(json!({
        "bucket_key": "alpha:prod+nightly:shared",
        "surface": "alpha:prod+nightly",
        "rollup_group": "alpha-pool",
        "meta": {
            "surface_aggregate_totals": {
                "alpha:prod": { "surface": "alpha:prod", "reqs_1h": 10.0 },
                "alpha:nightly": { "surface": "alpha:nightly", "reqs_1h": 5.0 }
            }
        }
    }))
    .unwrap()];
    let empty_store = json!({ "per_model": {} });
    let filtered = build_slot_and_endpoint_rollups_with_profiles(
        &models,
        &empty_store,
        &buckets,
        Some("alpha:prod"),
    );
    assert_eq!(filtered.endpoint_rollups.len(), 1);
    let links = filtered.endpoint_rollups[0]["source_links"].as_array().unwrap();
    assert!(links.iter().any(|l| l["label"] == "Daily Mon"), "links={links:?}");
    assert!(links.iter().any(|l| l["label"] == "Group Mon"), "links={links:?}");
    assert!(!links.iter().any(|l| l["label"] == "Beta Mon"), "links={links:?}");
}

#[test]
fn slot_rollup_prefers_guardrail_bounds_with_series_24h() {
    let models = vec![
        json!({
            "id": "slot-1-low",
            "provider": "alpha",
            "slot_family": "slot-1",
            "meta": {
                "guardrail_bounds": {
                    "status": "partial",
                    "endpoint": "/serving/slot-1",
                    "series_24h": []
                }
            }
        }),
        json!({
            "id": "slot-1-high",
            "provider": "alpha",
            "slot_family": "slot-1",
            "meta": {
                "guardrail_bounds": {
                    "status": "partial",
                    "endpoint": "/serving/slot-1",
                    "series_24h": [{ "ts_ms": 1_796_000_000_000i64, "mine_qps": 0.5 }]
                }
            }
        }),
    ];
    let out = build_slot_and_endpoint_rollups(&models, &json!({ "per_model": {} }), None);
    assert_eq!(out.slot_rollups.len(), 1);
    let gb = &out.slot_rollups[0]["guardrail_bounds"];
    assert_eq!(gb["endpoint"], "/serving/slot-1");
    assert_eq!(gb["series_24h"].as_array().map(Vec::len), Some(1));
}

#[test]
fn slot_rollup_guardrail_bounds_prefers_newest_updated_ms_on_tie() {
    let older = json!({
        "id": "slot-3-low",
        "provider": "alpha",
        "slot_family": "slot-3",
        "meta": {
            "guardrail_bounds": {
                "status": "partial",
                "endpoint": "/serving/slot-3",
                "updated_ms": 1_796_000_000_000i64,
                "series_24h": [{ "ts_ms": 1_796_000_000_000i64, "endpoint_qps": 12.0 }]
            }
        }
    });
    let newer = json!({
        "id": "slot-3-high",
        "provider": "alpha",
        "slot_family": "slot-3",
        "meta": {
            "guardrail_bounds": {
                "status": "partial",
                "endpoint": "/serving/slot-3",
                "updated_ms": 1_796_043_200_000i64,
                "series_24h": [{ "ts_ms": 1_796_043_200_000i64, "endpoint_qps": 18.5 }]
            }
        }
    });
    for pair in [vec![older.clone(), newer.clone()], vec![newer, older]] {
        let out = build_slot_and_endpoint_rollups(&pair, &json!({ "per_model": {} }), None);
        assert_eq!(out.slot_rollups.len(), 1);
        let gb = &out.slot_rollups[0]["guardrail_bounds"];
        assert_eq!(gb["updated_ms"], 1_796_043_200_000i64);
        assert_eq!(gb["series_24h"][0]["endpoint_qps"], 18.5);
    }
}

#[test]
fn slot_rollup_prefers_slot_telemetry_with_series_7d_across_all_4_slots() {
    let mut models = Vec::new();
    for (idx, sid) in
        ["pool-slot1-runner", "pool-slot2-runner", "pool-slot3-runner", "pool-slot4-runner"]
            .iter()
            .enumerate()
    {
        models.push(json!({
            "id": format!("{sid}-low"),
            "provider": "alpha",
            "meta": {
                "slot_family": sid,
                "slot_telemetry": {
                    "slot_id": sid,
                    "status": "ok",
                    "updated_ms": 1_796_000_000_000i64,
                    "series_7d": []
                }
            }
        }));
        models.push(json!({
            "id": format!("{sid}-high"),
            "provider": "alpha",
            "meta": {
                "slot_family": sid,
                "slot_telemetry": {
                    "slot_id": sid,
                    "status": "ok",
                    "updated_ms": 1_796_043_200_000i64 + (idx as i64) * 1000,
                    "series_7d": [{ "ts_ms": 1_796_043_200_000i64, "pool_requests": 100.0 + (idx as f64) }]
                }
            }
        }));
    }
    let out = build_slot_and_endpoint_rollups(&models, &json!({ "per_model": {} }), None);
    assert_eq!(out.slot_rollups.len(), 4);
    for (idx, sr) in out.slot_rollups.iter().enumerate() {
        let st = &sr["slot_telemetry"];
        assert_eq!(st["series_7d"].as_array().map(Vec::len), Some(1));
        assert_eq!(st["series_7d"][0]["pool_requests"], 100.0 + (idx as f64));
    }
}

#[test]
fn rollups_join_env_prefixed_models_via_per_bucket_without_double_counting() {
    let models = vec![
        json!({
            "id": "prod/alpha-high",
            "provider": "cloud_a",
            "aliases": ["cloud_a:alpha-high"]
        }),
        json!({
            "id": "canary/alpha-high",
            "provider": "cloud_a",
            "aliases": ["cloud_a:alpha-high"]
        }),
    ];
    let store_usage = json!({
        "per_model": {
            "alpha-high": { "requests": 10506, "tokens_in": 2090000000u64, "tokens_out": 5300000u64 }
        },
        "per_bucket": {
            "cloud_a:prod+nightly:team-pool-a": {
                "requests": 5399, "tokens_in": 1102000000u64, "tokens_out": 2626000u64,
                "last_model": "alpha-high"
            },
            "cloud_a:canary:team-pool-a": {
                "requests": 5107, "tokens_in": 987000000u64, "tokens_out": 2673000u64,
                "errors_429": 13, "last_model": "alpha-high"
            }
        }
    });
    let bundle = build_slot_and_endpoint_rollups(&models, &store_usage, None);
    assert_eq!(
        bundle.mine_usage_summary["w24h"]["requests"].as_u64(),
        Some(10506),
        "prod (5399) + canary (5107) must sum to 10506 without zeroing or double counting"
    );
    let prod_ep = bundle
        .endpoint_rollups
        .iter()
        .find(|e| e["endpoint"] == "cloud_a:prod+nightly")
        .expect("prod+nightly endpoint rollup");
    assert_eq!(prod_ep["mine_24h"]["requests"].as_u64(), Some(5399));
    let canary_ep = bundle
        .endpoint_rollups
        .iter()
        .find(|e| e["endpoint"] == "cloud_a:canary")
        .expect("canary endpoint rollup");
    assert_eq!(canary_ep["mine_24h"]["requests"].as_u64(), Some(5107));
}

#[test]
fn rollups_bare_id_fallback_claims_each_store_model_once() {
    let models = vec![
        json!({ "id": "prod/alpha-model", "provider": "cloud_a" }),
        json!({ "id": "daily/alpha-model", "provider": "cloud_a" }),
    ];
    let store_usage = json!({
        "per_model": { "alpha-model": { "requests": 42, "tokens_in": 1000, "tokens_out": 200 } }
    });
    let bundle = build_slot_and_endpoint_rollups(&models, &store_usage, None);
    assert_eq!(
        bundle.mine_usage_summary["w24h"]["requests"].as_u64(),
        Some(42),
        "bare fallback must not double-count shared bare key"
    );
}

#[test]
fn rollups_collector_attributed_model_preclaims_bare_id_from_alias_without_my_usage() {
    let models = vec![
        json!({
            "id": "cli_runner:slot1-high",
            "provider": "cli_runner",
            "surface": "cli_runner",
            "slot_family": "slot1",
            "aggregate_samples": [{"surface": "cloud_a:preprod", "reqs_1h": 100.0}]
        }),
        json!({
            "id": "slot1-high",
            "provider": "cloud_a",
            "surface": "cloud_a:prod",
            "slot_family": "slot1",
            "bucket_key": "cloud_a:prod+nightly:slot1-high",
            "aggregate_samples": [{"surface": "cloud_a:prod", "reqs_1h": 200.0}],
            "my_usage": {
                "w1h": {"requests": 5, "tokens_in": 500, "tokens_out": 100},
                "w24h": {"requests": 10, "tokens_in": 1000, "tokens_out": 200},
                "wall": {"requests": 10, "tokens_in": 1000, "tokens_out": 200},
                "endpoints": {
                    "cloud_a:prod": {
                        "w1h": {"requests": 5, "tokens_in": 500, "tokens_out": 100},
                        "w24h": {"requests": 10, "tokens_in": 1000, "tokens_out": 200},
                        "wall": {"requests": 10, "tokens_in": 1000, "tokens_out": 200}
                    }
                }
            }
        }),
    ];
    let store_usage = json!({
        "per_model": {
            "slot1-high": {"requests": 10, "tokens_in": 1000, "tokens_out": 200}
        },
        "per_bucket": {
            "cloud_a:prod+nightly:slot1-high": {
                "requests": 10, "tokens_in": 1000, "tokens_out": 200, "last_model": "slot1-high"
            }
        }
    });
    let bundle = build_slot_and_endpoint_rollups(&models, &store_usage, None);
    assert_eq!(bundle.mine_usage_summary["w1h"]["requests"].as_u64(), Some(5));
    assert_eq!(bundle.mine_usage_summary["w24h"]["requests"].as_u64(), Some(10));
    assert_eq!(bundle.mine_usage_summary["wall"]["requests"].as_u64(), Some(10));
}

#[test]
fn rollups_discovers_slot_from_slot_id_or_guardrail_bounds_when_slot_family_absent() {
    let models = vec![
        json!({
            "id": "slot-explicit",
            "provider": "alpha",
            "surface": "alpha:prod",
            "meta": {
                "slot_id": "slot-family-explicit",
                "slot_label": "Slot Explicit",
                "slot_tier": "Pro"
            }
        }),
        json!({
            "id": "slot-guardrail-only",
            "provider": "alpha",
            "surface": "alpha:prod",
            "guardrail_bounds": { "max_qps": 1.0 }
        }),
        json!({
            "id": "non-slot-null-guardrail",
            "provider": "alpha",
            "surface": "alpha:prod",
            "guardrail_bounds": null
        }),
        json!({
            "id": "slot-null-top-valid-meta",
            "provider": "alpha",
            "surface": "alpha:prod",
            "guardrail_bounds": null,
            "meta": { "guardrail_bounds": { "max_qps": 2.0 } }
        }),
    ];
    let bundle = build_slot_and_endpoint_rollups(&models, &json!({}), None);
    let ids: Vec<&str> = bundle
        .slot_rollups
        .iter()
        .filter_map(|s| s.get("slot_id").and_then(Value::as_str))
        .collect();
    assert!(ids.contains(&"slot-family-explicit"), "{ids:?}");
    assert!(ids.contains(&"slot-guardrail-only"), "{ids:?}");
    assert!(!ids.contains(&"non-slot-null-guardrail"), "{ids:?}");
    assert!(ids.contains(&"slot-null-top-valid-meta"), "{ids:?}");
}

#[test]
fn rollups_collector_claimed_alias_skips_store_per_bucket_double_count() {
    let models = vec![
        json!({
            "id": "slot3-high",
            "provider": "cloud_a",
            "surface": "cloud_a:prod+nightly",
            "slot_family": "slot3",
            "bucket_key": "cloud_a:prod+nightly:internal",
            "my_usage": {
                "w1h": { "requests": 900, "tokens_in": 300_000_000u64, "tokens_out": 1_000_000u64 },
                "w24h": { "requests": 18_110, "tokens_in": 6_700_000_000u64, "tokens_out": 20_000_000u64 },
                "wall": { "requests": 18_110, "tokens_in": 6_700_000_000u64, "tokens_out": 20_000_000u64 },
                "endpoints": {
                    "cloud_a:prod+nightly": {
                        "w1h": { "requests": 900, "tokens_in": 300_000_000u64, "tokens_out": 1_000_000u64 },
                        "w24h": { "requests": 18_110, "tokens_in": 6_700_000_000u64, "tokens_out": 20_000_000u64 },
                        "wall": { "requests": 18_110, "tokens_in": 6_700_000_000u64, "tokens_out": 20_000_000u64 }
                    }
                }
            }
        }),
        // Cross-surface alias lacking `my_usage` (inferred surface match against `runner:cli:cli`).
        json!({
            "id": "runner:slot3-high",
            "provider": "runner",
            "surface": "runner:cli",
            "slot_family": "slot3",
            "aggregate_samples": [{ "surface": "cloud_a:preprod-daily", "reqs_1h": 120.0 }]
        }),
        // Cross-surface alias with explicit `bucket_key` lacking `my_usage`.
        json!({
            "id": "alt_runner:slot3-high",
            "provider": "alt_runner",
            "surface": "alt_runner:cli",
            "slot_family": "slot3",
            "bucket_key": "alt_runner:cli:direct",
            "aggregate_samples": [{ "surface": "cloud_a:preprod", "reqs_1h": 80.0 }]
        }),
    ];
    let store_usage = json!({
        "per_model": {
            "slot3-high": { "requests": 18_110, "tokens_in": 6_700_000_000u64, "tokens_out": 20_000_000u64 }
        },
        "per_bucket": {
            "cloud_a:prod+nightly:internal": {
                "requests": 16_591,
                "tokens_in": 6_135_530_000u64,
                "tokens_out": 18_000_000u64,
                "last_model": "slot3-high"
            },
            "runner:cli:cli": {
                "requests": 1_519,
                "tokens_in": 564_470_000u64,
                "tokens_out": 2_000_000u64,
                "last_model": "slot3-high"
            },
            "alt_runner:cli:direct": {
                "requests": 400,
                "tokens_in": 50_000_000u64,
                "tokens_out": 500_000u64,
                "last_model": "slot3-high"
            }
        }
    });
    let bundle = build_slot_and_endpoint_rollups(&models, &store_usage, None);
    assert_eq!(bundle.slot_rollups.len(), 1);
    assert_eq!(bundle.slot_rollups[0]["mine_24h"]["requests"].as_u64(), Some(18_110));
    assert_eq!(bundle.mine_usage_summary["w24h"]["requests"].as_u64(), Some(18_110));
}

#[test]
fn rollups_multi_env_lacking_my_usage_still_match_disjoint_buckets_after_step3_claim() {
    let models = vec![
        // Model 1 lacks both `my_usage` and a matching `per_bucket` entry, so it claims `beta-high`
        // via step-3 `claimed_models`.
        json!({
            "id": "prod/beta-high",
            "provider": "cloud_a"
        }),
        // Model 2 also lacks `my_usage` and must still attribute its disjoint `canary` bucket in step 2.
        json!({
            "id": "canary/beta-high",
            "provider": "cloud_a"
        }),
    ];
    let store_usage = json!({
        "per_model": {
            "beta-high": { "requests": 100, "tokens_in": 1_000, "tokens_out": 200 }
        },
        "per_bucket": {
            "cloud_a:canary:team-pool": {
                "requests": 250,
                "tokens_in": 2_500,
                "tokens_out": 500,
                "last_model": "beta-high"
            }
        }
    });
    let bundle = build_slot_and_endpoint_rollups(&models, &store_usage, None);
    assert_eq!(
        bundle.mine_usage_summary["w24h"]["requests"].as_u64(),
        Some(350),
        "step-3 claim by prod/beta-high must not block step-2 bucket attribution for canary/beta-high"
    );
    let canary_ep = bundle
        .endpoint_rollups
        .iter()
        .find(|e| e["endpoint"] == "cloud_a:canary")
        .expect("canary endpoint rollup");
    assert_eq!(canary_ep["mine_24h"]["requests"].as_u64(), Some(250));
}

#[test]
fn rollups_propagate_live_active_agents_now_recent_24h_and_by_source_from_store_summary() {
    let models = vec![
        json!({
            "id": "slot-1",
            "provider": "provider_a",
            "surface": "provider_a:staging",
            "slot_family": "slot-1",
            "my_usage": {
                "w1h": { "requests": 10, "tokens_in": 1000, "tokens_out": 200 },
                "w24h": { "requests": 40, "tokens_in": 4000, "tokens_out": 800 },
                "wall": { "requests": 40, "tokens_in": 4000, "tokens_out": 800 },
                "active_agents": ["stale-24h-worker"]
            }
        }),
        json!({
            "id": "slot-2",
            "provider": "provider_a",
            "surface": "provider_a:staging",
            "slot_family": "slot-2",
            "my_usage": {
                "w1h": { "requests": 0, "tokens_in": 0, "tokens_out": 0 },
                "w24h": { "requests": 5, "tokens_in": 500, "tokens_out": 100 },
                "wall": { "requests": 5, "tokens_in": 500, "tokens_out": 100 },
                "active_agents": ["idle-24h-worker"]
            }
        }),
    ];
    let store_usage = json!({
        "active_window_covered": true,
        "covers_24h": true,
        "active_agents_now": ["live-worker"],
        "recent_agents_24h": ["live-worker", "stale-24h-worker", "idle-24h-worker", "ide-main"],
        "per_source": {
            "impromptu": { "requests": 30, "total_tokens": 3600 },
            "client_ide": { "requests": 15, "total_tokens": 1800 }
        },
        "per_slot": {
            "slot-1": {
                "active_agents_now": ["live-worker"],
                "recent_agents_24h": ["live-worker", "ide-main"],
                "by_source": {
                    "impromptu": { "requests": 25, "uncached_input_tokens": 1200, "total_tokens": 3000 },
                    "client_ide": { "requests": 15, "uncached_input_tokens": 600, "total_tokens": 1800 }
                }
            }
        }
    });
    let bundle = build_slot_and_endpoint_rollups(&models, &store_usage, None);
    let slot1 = bundle.slot_rollups.iter().find(|s| s["slot_id"] == "slot-1").unwrap();
    let slot2 = bundle.slot_rollups.iter().find(|s| s["slot_id"] == "slot-2").unwrap();
    assert_eq!(slot1["active_agents"], json!(["live-worker"]));
    assert_eq!(slot1["active_agents_now"], json!(["live-worker"]));
    assert_eq!(slot1["recent_agents_24h"], json!(["ide-main", "live-worker", "stale-24h-worker"]));
    assert_eq!(slot1["by_source"]["client_ide"]["requests"], json!(15));

    // Slot 2 had no live active agents in Store -> active_agents is empty while recent_agents_24h keeps 24h history.
    assert_eq!(slot2["active_agents"], json!([]));
    assert_eq!(slot2["recent_agents_24h"], json!(["idle-24h-worker"]));
    assert_eq!(bundle.mine_usage_summary["active_agents"], json!(["live-worker"]));
    assert_eq!(bundle.mine_usage_summary["by_source"]["client_ide"]["requests"], json!(15));
}

#[test]
fn slot_rollup_promotes_primary_guardrail_links_ahead_of_secondary_and_keeps_serving_path_display()
{
    let models = vec![json!({
        "id": "slot-3-high",
        "provider": "alpha",
        "surface": "alpha:prod",
        "meta": {
            "slot_family": "slot-3",
            "serving_path": "/serving/pool-3",
            "serving_path_display": "pool-3",
            "source_links": [
                {
                    "kind": "monitoring",
                    "label": "Secondary Endpoint (1h)",
                    "url": "https://monitoring.example.test/secondary"
                },
                {
                    "kind": "monitoring",
                    "label": "Primary Health (pool-3)",
                    "url": "https://monitoring.example.test/primary-health",
                    "primary": true
                }
            ],
            "guardrail_bounds": {
                "status": "ok",
                "endpoint": "/serving/pool-3",
                "updated_ms": 1_796_043_200_000i64,
                "series_24h": [{ "ts_ms": 1_796_043_200_000i64, "endpoint_qps": 18.5 }],
                "source_links": [
                    {
                        "kind": "config",
                        "label": "Detector Config",
                        "url": "https://code.example.test/detector"
                    },
                    {
                        "kind": "monitoring",
                        "label": "Primary Requests & Overload (24h)",
                        "url": "https://monitoring.example.test/primary-req",
                        "primary": true
                    }
                ]
            }
        }
    })];
    let out = build_slot_and_endpoint_rollups(&models, &json!({ "per_model": {} }), None);
    assert_eq!(out.slot_rollups.len(), 1);
    let slot = &out.slot_rollups[0];
    assert_eq!(slot["serving_path_display"], "pool-3");
    let link_labels: Vec<&str> = slot["source_links"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["label"].as_str())
        .collect();
    assert_eq!(
        link_labels,
        vec![
            "Primary Health (pool-3)",
            "Primary Requests & Overload (24h)",
            "Secondary Endpoint (1h)"
        ]
    );
}

#[test]
fn rollups_respect_endpoint_filter_for_active_agents_recent_24h_and_by_source() {
    let models = vec![json!({
        "id": "provider_a:slot-1",
        "provider": "provider_a",
        "surface": "ep-a",
        "slot_family": "slot-1",
        "my_usage": {
            "w1h": { "requests": 20, "tokens_in": 2000, "tokens_out": 200 },
            "w24h": { "requests": 20, "tokens_in": 2000, "tokens_out": 200 },
            "wall": { "requests": 20, "tokens_in": 2000, "tokens_out": 200 },
            "active_agents": ["agent-b"],
            "active_agents_now": ["agent-b"],
            "recent_agents_24h": ["agent-b", "old-b"],
            "by_source": { "client_b": { "requests": 20, "tokens_in": 2000, "tokens_out": 200 } },
            "endpoints": {
                "ep-b": {
                    "w1h": { "requests": 20, "tokens_in": 2000, "tokens_out": 200 },
                    "w24h": { "requests": 20, "tokens_in": 2000, "tokens_out": 200 },
                    "wall": { "requests": 20, "tokens_in": 2000, "tokens_out": 200 },
                    "active_agents": ["agent-b"],
                    "active_agents_now": ["agent-b"],
                    "recent_agents_24h": ["agent-b", "old-b"],
                    "by_source": { "client_b": { "requests": 20, "tokens_in": 2000, "tokens_out": 200 } }
                }
            }
        }
    })];

    let empty_store =
        json!({ "active_window_covered": true, "covers_24h": true, "has_records": false });
    let filtered_a =
        build_slot_and_endpoint_rollups_with_profiles(&models, &empty_store, &[], Some("ep-a"));
    let slot_a = &filtered_a.slot_rollups[0];
    assert_eq!(slot_a["mine_24h"]["requests"], json!(0));
    assert_eq!(slot_a["active_agents_now"], json!([]));
    assert_eq!(slot_a["recent_agents_24h"], json!([]));
    assert_eq!(slot_a["by_source"], json!({}));
    assert_eq!(filtered_a.mine_usage_summary["w24h"]["requests"], json!(0));
    assert_eq!(filtered_a.mine_usage_summary["active_agents_now"], json!([]));
    assert_eq!(filtered_a.mine_usage_summary["recent_agents_24h"], json!([]));
    assert_eq!(filtered_a.mine_usage_summary["by_source"], json!({}));

    let filtered_b =
        build_slot_and_endpoint_rollups_with_profiles(&models, &empty_store, &[], Some("ep-b"));
    let slot_b = &filtered_b.slot_rollups[0];
    assert_eq!(slot_b["mine_24h"]["requests"], json!(20));
    assert_eq!(slot_b["active_agents_now"], json!(["agent-b"]));
    assert_eq!(slot_b["recent_agents_24h"], json!(["agent-b", "old-b"]));
    assert_eq!(slot_b["by_source"]["client_b"]["requests"], json!(20));
    assert_eq!(filtered_b.mine_usage_summary["active_agents_now"], json!(["agent-b"]));
    assert_eq!(filtered_b.mine_usage_summary["recent_agents_24h"], json!(["agent-b", "old-b"]));
    assert_eq!(filtered_b.mine_usage_summary["by_source"]["client_b"]["requests"], json!(20));
}

#[test]
fn bucket_rollups_consume_real_query_usage_summary_1h_slice_without_fake_zeros() {
    use impromptu_store::open_store_path;
    use impromptu_telemetry::views::{
        query_usage_summary, UsageQuery, DEFAULT_USAGE_WINDOW_MS,
    };
    use impromptu_telemetry::{
        ensure_usage_events_tables, ingest_usage, project_quota_profile_rollups, CallOutcome,
        ContextTier, ModelTargetRef, ObservationProvenance, SourceKind, TokenUsage, UsageEvent,
    };
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().unwrap();
    let store = open_store_path(tmp.path().join("store.db")).unwrap();
    let caller = store.default_caller().clone();
    ensure_usage_events_tables(&store).unwrap();
    let now_ms: i64 = 1_800_000_000_000;

    let mk_ev =
        |id: &str, ts_ms: i64, bucket_key: &str, model: &str, reqs: u64, e429: u64| UsageEvent {
            event_id: id.into(),
            dedup_key: None,
            ts_ms,
            provenance: ObservationProvenance {
                source_kind: SourceKind::LiveTurn,
                source_id: "impromptu".into(),
                precedence: SourceKind::LiveTurn.default_precedence(),
                host: "local".into(),
                agent_id: "worker1".into(),
                ..Default::default()
            },
            target: ModelTargetRef {
                provider: "alpha".into(),
                endpoint: "alpha".into(),
                bucket_key: bucket_key.into(),
                model: model.into(),
                context_tier: ContextTier::Unknown,
                ..Default::default()
            },
            tokens: Some(TokenUsage {
                input_uncached: Some(100),
                output_visible: Some(20),
                ..Default::default()
            }),
            cost: None,
            outcome: CallOutcome {
                http_attempts: reqs,
                completed_turns: reqs.saturating_sub(e429),
                errors_429: e429,
                requests_429_tracked: 1,
                ..Default::default()
            },
        };

    let mut rows = Vec::new();
    // `alpha:hit`: 4 requests in last 1h (1 of them HTTP 429 -> 25.0%) + 3 older 429s 3h ago
    // (must NOT leak from the 24h `per_bucket` into `userQuota429{Count,Pct}1h`).
    for (idx, (age_ms, e429)) in [
        (5 * 60_000, 1u64),
        (10 * 60_000, 0),
        (20 * 60_000, 0),
        (30 * 60_000, 0),
        (3 * 3_600_000, 1),
        (3 * 3_600_000 + 1_000, 1),
        (3 * 3_600_000 + 2_000, 1),
    ]
    .into_iter()
    .enumerate()
    {
        rows.push(mk_ev(&format!("hit-{idx}"), now_ms - age_ms, "alpha:hit", "alpha/pro", 1, e429));
    }
    // `alpha:quiet_1h`: had a 429 4h ago, 0 requests/429s in last 1h -> verified `0` / `0.0%`.
    rows.push(mk_ev("quiet-0", now_ms - 4 * 3_600_000, "alpha:quiet_1h", "alpha/flash", 1, 1));
    // `alpha:unflagged`: `errors429Tracked` omitted (`None`) with spurious meta count + 1h 429 ->
    // stays `(null, null)` (only `errors429Tracked == true` surfaces verified 429 metrics).
    rows.push(mk_ev("unflagged-0", now_ms - 60_000, "alpha:unflagged", "alpha/raw", 1, 1));
    rows.push(mk_ev(
        "hit-explicit-0",
        now_ms - 60_000,
        "alpha:hit_explicit_cnt",
        "alpha/pro",
        10,
        1,
    ));
    ingest_usage(&store, &caller, &rows).unwrap();

    let mk_profile = |v: Value| -> QuotaProfile { serde_json::from_value(v).unwrap() };
    let buckets = vec![
        mk_profile(json!({
            "bucket_key": "alpha:hit",
            "provider": "alpha",
            "constraints": [{
                "kind": "rolling_budget",
                "id": "pool",
                "window_ms": 18_000_000,
                "unit": "percent",
                "remaining_fraction": 0.6,
                "source": "response_headers",
            }],
            "errors_429_tracked": true,
            "updated_ms": now_ms,
        })),
        mk_profile(json!({
            "bucket_key": "alpha:quiet_1h",
            "provider": "alpha",
            "constraints": [{
                "kind": "rolling_budget",
                "id": "pool",
                "window_ms": 18_000_000,
                "unit": "percent",
                "remaining_fraction": 0.9,
                "source": "response_headers",
            }],
            "errors_429_tracked": true,
            "updated_ms": now_ms,
        })),
        mk_profile(json!({
            "bucket_key": "alpha:no_usage",
            "provider": "alpha",
            "constraints": [{
                "kind": "rolling_budget",
                "id": "pool",
                "window_ms": 18_000_000,
                "unit": "percent",
                "remaining_fraction": 0.8,
                "source": "response_headers",
            }],
            "errors_429_tracked": true,
            "updated_ms": now_ms,
        })),
        mk_profile(json!({
            "bucket_key": "alpha:explicit_cnt_only",
            "provider": "alpha",
            "constraints": [{
                "kind": "rolling_budget",
                "id": "pool",
                "window_ms": 18_000_000,
                "unit": "percent",
                "remaining_fraction": 0.5,
                "source": "response_headers",
            }],
            "errors_429_tracked": true,
            "health_signals": { "user_quota_429_count_1h": 5 },
            "updated_ms": now_ms,
        })),
        mk_profile(json!({
            "bucket_key": "alpha:unflagged",
            "provider": "alpha",
            "constraints": [{
                "kind": "rolling_budget",
                "id": "pool",
                "window_ms": 18_000_000,
                "unit": "percent",
                "remaining_fraction": 0.7,
                "source": "response_headers",
            }],
            "errors_429_tracked": false,
            "health_signals": { "user_quota_429_count_1h": 2, "user_quota_429_pct_1h": 10.0 },
            "updated_ms": now_ms,
        })),
        // Post-reset sample (`updated_ms > reset_at_ms`) is NOT marked `window_expired`, and
        // short-window `rate_limit` constraints stay typed without collapsing to a single regime.
        mk_profile(json!({
            "bucket_key": "alpha:rpm",
            "provider": "alpha",
            "constraints": [{
                "kind": "rate_limit",
                "id": "rpm",
                "axis": "rpm",
                "window_ms": 60_000,
                "limit": { "state": "reported", "value": 120.0 },
                "remaining": { "state": "reported", "value": 60.0 },
                "reset_at_ms": now_ms - 5_000,
                "source": "response_headers",
            }],
            "errors_429_tracked": true,
            "health_signals": { "user_quota_429_count_1h": 0 },
            "updated_ms": now_ms - 1_000,
        })),
        mk_profile(json!({
            "bucket_key": "alpha:post_reset_pool",
            "provider": "alpha",
            "constraints": [{
                "kind": "rolling_budget",
                "id": "pool",
                "window_ms": 18_000_000,
                "unit": "percent",
                "remaining_fraction": 0.95,
                "reset_at_ms": now_ms - 5_000,
                "source": "response_headers",
            }],
            "errors_429_tracked": true,
            "updated_ms": now_ms - 1_000,
        })),
        mk_profile(json!({
            "bucket_key": "alpha:hit_explicit_cnt",
            "provider": "alpha",
            "surface": "api",
            "constraints": [{
                "kind": "rolling_budget",
                "id": "5h",
                "window_ms": 18_000_000,
                "unit": "percent",
                "remaining_fraction": 0.5,
                "source": "response_headers",
            }],
            "errors_429_tracked": true,
            "health_signals": { "user_quota_429_count_1h": 5 },
            "updated_ms": now_ms - 5_000,
        })),
    ];

    let agent_models = std::collections::HashMap::new();
    let model_lookup = impromptu_telemetry::query::ModelMetaLookup::default();
    let make_q = |since_ms: i64| UsageQuery {
        store: &store,
        since_ms,
        until_ms: None,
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
        agent_models: &agent_models,
        model_lookup: &model_lookup,
    };
    let report_24h = query_usage_summary(make_q(now_ms - DEFAULT_USAGE_WINDOW_MS)).unwrap();
    assert_eq!(report_24h.summary["covers_1h"], true);

    let projected = project_quota_profile_rollups(&buckets, &report_24h.summary, now_ms);
    let by_key: BTreeMap<String, Value> =
        projected.into_iter().map(|v| (v["bucket_key"].as_str().unwrap().to_string(), v)).collect();

    assert_eq!(by_key["alpha:hit"]["user_quota_429_count_1h"], 1);
    assert_eq!(by_key["alpha:hit"]["user_quota_429_pct_1h"], 25.0);
    assert_eq!(by_key["alpha:quiet_1h"]["user_quota_429_count_1h"], 0);
    assert_eq!(by_key["alpha:quiet_1h"]["user_quota_429_pct_1h"], 0.0);
    assert!(by_key["alpha:no_usage"]["user_quota_429_count_1h"].is_null());
    assert!(by_key["alpha:no_usage"]["user_quota_429_pct_1h"].is_null());
    assert_eq!(by_key["alpha:explicit_cnt_only"]["user_quota_429_count_1h"], 5);
    assert!(
        by_key["alpha:explicit_cnt_only"]["user_quota_429_pct_1h"].is_null(),
        "explicit_cnt > 0 without pct must not fabricate 0.0%"
    );
    assert!(by_key["alpha:unflagged"]["user_quota_429_count_1h"].is_null());
    assert!(by_key["alpha:unflagged"]["user_quota_429_pct_1h"].is_null());
    assert_eq!(by_key["alpha:rpm"]["constraints"][0]["kind"], "rate_limit");
    assert_eq!(by_key["alpha:rpm"]["window_expired"], false);
    assert_eq!(by_key["alpha:rpm"]["user_quota_429_count_1h"], 0);
    assert_eq!(by_key["alpha:rpm"]["user_quota_429_pct_1h"], 0.0);
    assert_eq!(by_key["alpha:post_reset_pool"]["window_expired"], false);
    assert_eq!(by_key["alpha:hit_explicit_cnt"]["user_quota_429_count_1h"], 5);
    assert!(
        by_key["alpha:hit_explicit_cnt"]["user_quota_429_pct_1h"].is_null(),
        "explicit_cnt must not mix with store_w1h denominator to derive pct"
    );

    // Sub-1h query window (`15m`, `covers_1h == false`) must NOT claim a full 1h 429 count.
    let report_15m = query_usage_summary(make_q(now_ms - 15 * 60_000)).unwrap();
    assert_eq!(report_15m.summary["covers_1h"], false);
    let proj_15m = project_quota_profile_rollups(&buckets[..1], &report_15m.summary, now_ms);
    assert!(proj_15m[0]["user_quota_429_count_1h"].is_null());
    assert!(proj_15m[0]["user_quota_429_pct_1h"].is_null());
}

#[test]
fn usage_events_token_job_ingest_and_group_by_query() {
    use impromptu_store::open_store_path;
    use impromptu_telemetry::query::UsageGroupBy;
    use impromptu_telemetry::views::{
        query_usage_series, query_usage_summary, UsageQuery, DEFAULT_USAGE_WINDOW_MS,
    };
    use impromptu_telemetry::{
        ensure_usage_events_tables, ingest_usage, CallOutcome, ModelTargetRef,
        ObservationProvenance, SourceKind, TokenJob, TokenUsage, UsageEvent,
    };
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().unwrap();
    let store = open_store_path(tmp.path().join("telemetry_token_job.db")).unwrap();
    let caller = store.default_caller().clone();
    ensure_usage_events_tables(&store).unwrap();

    let now_ms = 1_800_000_000_000i64;
    let mk_ev = |id: &str, agent_id: &str, token_job: Option<TokenJob>, reqs: u64, tok_in: u64| {
        UsageEvent {
            event_id: id.into(),
            dedup_key: Some(format!("dedup-{id}")),
            ts_ms: now_ms - 60_000,
            provenance: ObservationProvenance {
                source_kind: SourceKind::LiveTurn,
                source_id: "impromptu".into(),
                precedence: SourceKind::LiveTurn.default_precedence(),
                host: "local".into(),
                agent_id: agent_id.into(),
                token_job,
                ..Default::default()
            },
            target: ModelTargetRef {
                provider: "alpha".into(),
                endpoint: "alpha".into(),
                bucket_key: "alpha:std".into(),
                model: "alpha/pro".into(),
                ..Default::default()
            },
            tokens: Some(TokenUsage {
                input_uncached: Some(tok_in),
                output_visible: Some(50),
                ..Default::default()
            }),
            cost: None,
            outcome: CallOutcome {
                http_attempts: reqs,
                completed_turns: reqs,
                ..Default::default()
            },
        }
    };

    ingest_usage(
        &store,
        &caller,
        &[
            mk_ev("tj-a1", "worker1", Some(TokenJob::Scouting), 2, 1000),
            mk_ev("tj-a2", "worker1", Some(TokenJob::Scouting), 1, 500),
            mk_ev("tj-b1", "worker1", Some(TokenJob::Coding), 4, 2000),
            // Missing `token_job` on `worker1` infers `coding` via `record_token_job`;
            // missing `token_job` on `misc-runner` falls back to `other`.
            mk_ev("tj-inferred-coding", "worker1", None, 1, 100),
            mk_ev("tj-none", "misc-runner", None, 1, 250),
        ],
    )
    .unwrap();

    let agent_models = std::collections::HashMap::new();
    let model_lookup = impromptu_telemetry::query::ModelMetaLookup::default();
    let report = query_usage_series(UsageQuery {
        store: &store,
        since_ms: now_ms - DEFAULT_USAGE_WINDOW_MS,
        until_ms: None,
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
        group_by: Some(UsageGroupBy::TokenJob),
        group_focus: None,
        rank_by: None,
        fallback_earliest_ms: None,
        agent_models: &agent_models,
        model_lookup: &model_lookup,
    })
    .unwrap();

    let per_job = report.summary["per_token_job"].as_object().expect("per_token_job map");
    assert_eq!(per_job["scouting"]["requests"], 3);
    assert_eq!(per_job["scouting"]["tokens_in"], 1500);
    assert_eq!(per_job["coding"]["requests"], 5);
    assert_eq!(per_job["coding"]["tokens_in"], 2100);
    assert_eq!(per_job["other"]["requests"], 1);
    assert_eq!(per_job["other"]["tokens_in"], 250);

    let series = report.grouped_series.expect("grouped_series for TokenJob");
    let series_by_key: BTreeMap<&str, &Value> = series
        .iter()
        .filter_map(|row| row.get("key").and_then(Value::as_str).map(|k| (k, row)))
        .collect();
    assert_eq!(series_by_key["scouting"]["requests"], 3);
    assert_eq!(series_by_key["coding"]["requests"], 5);
    assert_eq!(series_by_key["other"]["requests"], 1);

    // Filter by `query_filter` (`token_job:scouting`) isolates `scouting` rows.
    let focused = query_usage_summary(UsageQuery {
        store: &store,
        since_ms: now_ms - DEFAULT_USAGE_WINDOW_MS,
        until_ms: None,
        now_ms,
        is_all: false,
        is_peak_hour: false,
        fixed_step_ms: None,
        endpoint_filter: None,
        bucket_filter: None,
        agent_filter: None,
        model_filter: None,
        slot_filter: None,
        query_filter: Some("token_job:scouting"),
        group_by: Some(UsageGroupBy::TokenJob),
        group_focus: None,
        rank_by: None,
        fallback_earliest_ms: None,
        agent_models: &agent_models,
        model_lookup: &model_lookup,
    })
    .unwrap();
    assert_eq!(focused.summary["requests"], 3);
    assert_eq!(focused.summary["tokens_in"], 1500);

    // P2-1: Live `step.done` payload with `token_job = "scouting"` flowing through
    // `build_live_usage_event` + cross-source `dedup_key` collision with `HarnessTranscript`
    // avoids double-counting and preserves `scouting`.
    let live_payload = json!({
        "model": "alpha/pro",
        "token_job": "scouting",
        "turn_seq": 7,
        "step_seq": 1,
        "tokens_in": 300,
        "tokens_out": 40
    });
    let live_ev = impromptu_telemetry::usage_events_store::build_live_usage_event(
        &impromptu_telemetry::usage_events_store::LiveEventContext {
            host: "local",
            agent_id: "worker1",
            role: Some("worker"),
            session_id: Some("sess-dedup"),
            task_id: Some("task-6515"),
            ts_ms: now_ms - 30_000,
            turn_seq: Some(7),
            model_hint: Some("alpha/pro"),
            model_row: None,
            agent_row: None,
            is_error_event: false,
        },
        &live_payload,
    );
    assert_eq!(live_ev.provenance.token_job, Some(TokenJob::Scouting));
    let shared_dk = live_ev.dedup_key.clone().expect("live dedup_key");

    let transcript_dup = UsageEvent {
        event_id: "tx-dup".into(),
        dedup_key: Some(shared_dk),
        ts_ms: now_ms - 29_000,
        provenance: ObservationProvenance {
            source_kind: SourceKind::HarnessTranscript,
            source_id: "harness".into(),
            precedence: SourceKind::HarnessTranscript.default_precedence(),
            host: "local".into(),
            agent_id: "worker1".into(),
            token_job: None,
            ..Default::default()
        },
        target: ModelTargetRef {
            provider: "alpha".into(),
            endpoint: "alpha".into(),
            bucket_key: "alpha:std".into(),
            model: "alpha/pro".into(),
            ..Default::default()
        },
        tokens: Some(TokenUsage {
            input_uncached: Some(300),
            output_visible: Some(40),
            ..Default::default()
        }),
        cost: None,
        outcome: CallOutcome { http_attempts: 1, completed_turns: 1, ..Default::default() },
    };
    ingest_usage(&store, &caller, &[live_ev, transcript_dup]).unwrap();

    let after_dedup = query_usage_summary(UsageQuery {
        store: &store,
        since_ms: now_ms - DEFAULT_USAGE_WINDOW_MS,
        until_ms: None,
        now_ms,
        is_all: false,
        is_peak_hour: false,
        fixed_step_ms: None,
        endpoint_filter: None,
        bucket_filter: None,
        agent_filter: None,
        model_filter: None,
        slot_filter: None,
        query_filter: Some("token_job:scouting"),
        group_by: Some(UsageGroupBy::TokenJob),
        group_focus: None,
        rank_by: None,
        fallback_earliest_ms: None,
        agent_models: &agent_models,
        model_lookup: &model_lookup,
    })
    .unwrap();
    // 3 existing scouting reqs + 1 deduplicated live step.done req = 4 (not 5).
    assert_eq!(after_dedup.summary["requests"], 4);
    assert_eq!(after_dedup.summary["tokens_in"], 1800);
}
