//! Tests for quota pool rollups, `POST /api/models/refresh`, and observatory cache bypass.

#[allow(dead_code)]
mod common;

use common::{upsert_agent, Ui};
use impromptu_models::{ensure_model_tables, model_from_json, upsert_models_for_provider};
use impromptu_store::{Caller, Store};
use impromptu_telemetry::{
    ensure_usage_events_tables, ingest_usage, CallOutcome, ModelTargetRef, ObservationProvenance,
    SourceKind, TokenUsage, UsageEvent,
};
use impromptu_ui::ServerConfig;
use serde_json::json;

fn seed_slot_pool_detail_store(store: &Store, now_ms: i64) {
    ensure_model_tables(store).unwrap();
    ensure_usage_events_tables(store).unwrap();
    let caller = Caller::new("slot-pool-cdp-seed");

    let slot_specs = [
        (
            "pool-slot1-shared",
            "Slot 1 · Pro",
            "/api/endpoint-1",
            "pool-slot1-shared-high",
            12.5_f64,
            0.18_f64,
            0.004_f64,
            false,
            false,
            false,
            0usize,
            320_i64,
        ),
        (
            "pool-slot2-shared",
            "Slot 2 · Backup",
            "/api/endpoint-2",
            "pool-slot2-shared-high",
            4.2_f64,
            1.45_f64,
            0.012_f64,
            false,
            true,
            false,
            0usize,
            540_i64,
        ),
        (
            "pool-slot3-shared",
            "Slot 3 · Ultra",
            "/api/endpoint-3",
            "pool-slot3-shared-high",
            8.0_f64,
            2.60_f64,
            0.072_f64,
            true,
            true,
            true,
            2usize,
            890_i64,
        ),
        (
            "pool-slot4-shared",
            "Slot 4 · Flash",
            "/api/endpoint-4",
            "pool-slot4-shared-high",
            22.0_f64,
            0.40_f64,
            0.058_f64,
            true,
            false,
            false,
            0usize,
            190_i64,
        ),
    ];

    let mut usage_recs = Vec::new();
    let mut primary_models = Vec::new();
    for (
        idx,
        (
            slot_id,
            slot_label,
            endpoint,
            model_id,
            ep_qps,
            mine_qps,
            ovl_err,
            overloaded,
            floor_met,
            tripped,
            errs429,
            base_lat,
        ),
    ) in slot_specs.iter().enumerate()
    {
        let agent_id = format!("agent_slot_{}", idx + 1);
        upsert_agent(
            store,
            &agent_id,
            "worker",
            Some(&format!("task-slot-pool-{}", idx + 1)),
            Some(json!({"model": model_id})),
            Some(json!({"runtime_model": model_id})),
        );

        let mut series_24h = Vec::new();
        for step in (0..24).rev() {
            let ts_ms = now_ms - (step as i64) * 3_600_000;
            let wave = 0.78 + 0.08 * ((step % 5) as f64);
            let cur_ep_qps = ep_qps * wave;
            let cur_mine_qps = mine_qps * (0.72 + 0.09 * ((step % 4) as f64));
            let cur_overloaded = *overloaded && step <= 3;
            let cur_tripped = *tripped && step <= 1;
            let cur_err = if cur_overloaded { *ovl_err } else { (*ovl_err * 0.25).min(0.018) };
            series_24h.push(json!({
                "ts_ms": ts_ms,
                "endpoint_qps": cur_ep_qps,
                "overload_error_rate": cur_err,
                "endpoint_overloaded": cur_overloaded,
                "endpoint_input_tps": cur_ep_qps * 12_000.0,
                "endpoint_output_tps": cur_ep_qps * 420.0,
                "mine_requests": (cur_mine_qps * 300.0).round() as u64,
                "mine_qps": cur_mine_qps,
                "mine_input_tps": cur_mine_qps * 10_000.0,
                "mine_output_tps": cur_mine_qps * 360.0,
                "qps_share": (cur_mine_qps / cur_ep_qps.max(0.01)),
                "input_tps_share": (cur_mine_qps * 10_000.0) / (cur_ep_qps * 12_000.0).max(1.0),
                "output_tps_share": (cur_mine_qps * 360.0) / (cur_ep_qps * 420.0).max(1.0),
                "volume_floor_met": *floor_met,
                "would_trigger": cur_tripped,
            }));
        }

        let gb = json!({
            "status": "ok",
            "status_detail": "Guardrail synced",
            "user_source": "local_collector",
            "user_source_label": "Collector",
            "endpoint_source": "endpoint_probe",
            "endpoint_source_label": "Remote Endpoint",
            "endpoint": endpoint,
            "slot_id": slot_id,
            "window_seconds": 300,
            "updated_ms": now_ms - 30_000,
            "bounds": {
                "window_seconds": 300,
                "min_user_requests_in_window": 20,
                "max_qps": 0.50,
                "max_qps_share": 0.25,
                "max_input_tps": 15000.0,
                "max_input_tps_share": 0.25,
                "max_output_tps": 500.0,
                "max_output_tps_share": 0.25,
                "clamp_hours": 2.0,
                "overload_error_rate_threshold": 0.05
            },
            "series_24h": series_24h,
            "source_links": []
        });

        let mut series_7d = Vec::new();
        for h_idx in 0..24i64 {
            let ts_ms = now_ms - (23 - h_idx) * 3_600_000;
            let is_gap = h_idx == 2;
            let req_p = (ep_qps * 3600.0)
                * (if h_idx == 10 { 2.2 } else { 0.8 + 0.05 * ((h_idx % 5) as f64) });
            let req_u = (mine_qps * 3600.0).round() as u64 + if h_idx == 10 { 50 } else { 0 };
            series_7d.push(json!({
                "ts_ms": ts_ms,
                "user_requests": if is_gap { json!(null) } else { json!(req_u) },
                "user_errors_429": if is_gap { json!(null) } else { json!(if h_idx == 10 { *errs429 } else { 0 }) },
                "user_tokens_in": if is_gap { json!(null) } else { json!(req_u * 8000) },
                "user_tokens_cached": if is_gap { json!(null) } else { json!(req_u * 6400) },
                "user_tokens_out": if is_gap { json!(null) } else { json!(req_u * 300) },
                "user_tokens_thought": if is_gap { json!(null) } else { json!(req_u * 120) },
                "user_total_tokens": if is_gap { json!(null) } else { json!(req_u * 8420) },
                "user_cache_hit_pct": if is_gap { json!(null) } else { json!(80.0) },
                "pool_requests": req_p.round(),
                "pool_denied_429": if h_idx == 10 { 4.0 } else { 0.0 },
                "pool_tokens_in": (req_p * 10_000.0).round(),
                "pool_tokens_out": (req_p * 320.0).round(),
                "pool_tokens_thought": (req_p * 180.0).round(),
                "pool_total_tokens": (req_p * 10_500.0).round(),
                "pool_orig_prefill_tokens": (req_p * 10_000.0).round(),
                "pool_cache_hit_tokens": (req_p * 9_100.0).round(),
                "pool_cache_hit_pct": 91.0,
                "pool_smeared_compute_units": (req_p * 0.25).round(),
                "pool_admitted_compute_units": (req_p * 0.22).round(),
                "pool_backend_generated_tokens": (req_p * 520.0).round(),
                "pool_ttft_p50_ms": (*base_lat as f64) * 0.65,
                "pool_ttft_mean_ms": *base_lat as f64,
                "pool_decode_slot_util_pct": 14.5 + (h_idx % 4) as f64,
            }));
        }
        let mk_win = |mult: f64, ts_opt: Option<i64>, obs_hrs: usize, pool_obs_hrs: usize, tot_hrs: usize| {
            let pr = if pool_obs_hrs == 0 {
                0.0
            } else {
                (ep_qps * 3600.0 * mult).round()
            };
            let ur = if obs_hrs == 0 {
                0
            } else {
                ((mine_qps * 3600.0 * mult).round() as u64).max(1)
            };
            json!({
                "ts_ms": ts_opt,
                "user_observed_hours": obs_hrs,
                "pool_observed_hours": pool_obs_hrs,
                "pool_in_observed_hours": pool_obs_hrs,
                "pool_out_observed_hours": pool_obs_hrs,
                "pool_think_observed_hours": pool_obs_hrs,
                "pool_denied_observed_hours": pool_obs_hrs,
                "pool_smeared_observed_hours": pool_obs_hrs,
                "pool_admitted_observed_hours": pool_obs_hrs,
                "pool_backend_gen_observed_hours": pool_obs_hrs,
                "pool_gateway_gen_observed_hours": pool_obs_hrs,
                "total_hours": tot_hrs,
                "user": {
                    "requests": ur,
                    "errors_429": if obs_hrs == 0 { 0 } else { *errs429 },
                    "tokens_in": ur * 8000,
                    "tokens_cached": ur * 6400,
                    "tokens_out": ur * 300,
                    "tokens_thought": ur * 120,
                    "total_tokens": ur * 8420,
                    "cache_hit_pct": if obs_hrs == 0 { serde_json::Value::Null } else { json!(80.0) },
                    "denied_pct": if obs_hrs == 0 { serde_json::Value::Null } else { json!(0.5) },
                },
                "fair_share": {
                    "requests": (pr * 0.25).round(),
                    "denied_429": if pool_obs_hrs == 0 { 0.0 } else { 1.0 },
                    "tokens_in": (pr * 2500.0).round(),
                    "tokens_out": (pr * 80.0).round(),
                    "tokens_thought": (pr * 45.0).round(),
                    "total_tokens": (pr * 2625.0).round(),
                },
                "pool": {
                    "requests": pr,
                    "denied_429": if pool_obs_hrs == 0 { 0.0 } else { 4.0 },
                    "tokens_in": (pr * 10_000.0).round(),
                    "tokens_out": (pr * 320.0).round(),
                    "tokens_thought": (pr * 180.0).round(),
                    "total_tokens": (pr * 10_500.0).round(),
                    "cache_hit_pct": if pool_obs_hrs == 0 { serde_json::Value::Null } else { json!(91.0) },
                    "denied_pct": if pool_obs_hrs == 0 { serde_json::Value::Null } else { json!(0.2) },
                    "smeared_compute_units": (pr * 0.25).round(),
                    "admitted_compute_units": (pr * 0.22).round(),
                    "backend_generated_tokens": (pr * 520.0).round(),
                    "gateway_generated_tokens": (pr * 500.0).round(),
                    "ttft_p50_ms": if pool_obs_hrs == 0 { serde_json::Value::Null } else { json!((*base_lat as f64) * 0.65) },
                    "ttft_mean_ms": if pool_obs_hrs == 0 { serde_json::Value::Null } else { json!(*base_lat as f64) },
                    "decode_slot_util_pct": if pool_obs_hrs == 0 { serde_json::Value::Null } else { json!(16.0) },
                }
            })
        };
        let is_slot4 = *slot_id == "pool-slot4-shared";
        let peak_ts_ms = if *slot_id == "pool-slot2-shared" {
            now_ms - 11 * 3_600_000
        } else {
            now_ms - 13 * 3_600_000
        };
        let st = json!({
            "slot_id": slot_id,
            "label": slot_label,
            "serving_path": endpoint,
            "backing_recipe": format!("models/{slot_id}-raw-thoughts"),
            "quota_policy": "internal (NO_LIMIT) · pool-api",
            "fair_share_fraction": 0.25,
            "status": "ok",
            "deny_reasons": if *errs429 > 0 { vec!["RATE_LIMITED"] } else { vec![] },
            "labels": {
                "compute_title": "Pool Compute Units (CU/h)",
                "compute_kpi_title": "Pool CU (Avg / Adm)",
                "compute_sub": "Pool CUs",
                "gen_parity_title": "Backend Gen vs Gateway Out+Think (tok/h)",
                "gen_parity_kpi_title": "Backend vs Gateway",
                "gen_parity_primary": "Backend Gen",
                "gen_parity_secondary": "Gateway Out+Think"
            },
            "updated_ms": now_ms - 30_000,
            "windows": {
                "w1h": if is_slot4 { mk_win(1.0, None, 0, 0, 1) } else { mk_win(1.0, None, 1, 1, 1) },
                "w6h": mk_win(5.5, None, 6, 6, 6),
                "w24h": mk_win(20.0, None, 23, 24, 24),
                "w7d": mk_win(120.0, None, 100, 168, 168),
                "peak_hour": mk_win(2.2, Some(peak_ts_ms), 1, 1, 1),
            },
            "series_7d": series_7d,
        });

        let m = model_from_json(&json!({
            "id": model_id,
            "display_name": slot_label,
            "provider": "primary",
            "surface": endpoint,
            "bucket_id": slot_id,
            "status": "live",
            "available": true,
            "no_limit": true,
            "meta": {
                "surface": endpoint,
                "bucket_key": format!("primary:{endpoint}:{slot_id}"),
                "slot_family": slot_id,
                "slot_label": slot_label,
                "guardrail_bounds": gb,
                "slot_telemetry": st,
                "source_links": [
                    {
                        "kind": "monitoring",
                        "label": format!("Slot Monitor ({slot_id})"),
                        "url": format!("https://monitoring.example.test/slots/{slot_id}")
                    },
                    {
                        "kind": "monitoring",
                        "label": "Pool Throughput Dashboard",
                        "url": format!("https://monitoring.example.test/pool/{slot_id}")
                    }
                ],
            }
        }))
        .unwrap();
        primary_models.push(m);

        impromptu_telemetry::ingest_quota(
            store,
            &caller,
            &[impromptu_telemetry::QuotaProfile {
                bucket_key: format!("primary:{endpoint}:{slot_id}"),
                provider: "primary".into(),
                surface: (*endpoint).into(),
                bucket_id: (*slot_id).into(),
                display_name: (*slot_label).into(),
                constraints: vec![impromptu_telemetry::QuotaConstraint::Unmetered {
                    id: "unmetered".into(),
                    reason: impromptu_telemetry::UnmeteredReason::default(),
                }],
                updated_ms: now_ms,
                ..Default::default()
            }],
            &[],
        )
        .unwrap();

        for b_idx in 0..8i64 {
            let e429 = if b_idx <= 1 { *errs429 } else { 0 };
            usage_recs.push(UsageEvent {
                event_id: format!("slot-seed-{slot_id}-{b_idx}"),
                dedup_key: None,
                ts_ms: now_ms - (b_idx + 1) * 3_600_000 + 60_000,
                provenance: ObservationProvenance {
                    source_kind: SourceKind::LiveTurn,
                    source_id: "live".into(),
                    precedence: SourceKind::LiveTurn.default_precedence(),
                    host: "local".into(),
                    agent_id: agent_id.clone(),
                    ..Default::default()
                },
                target: ModelTargetRef {
                    provider: "primary".into(),
                    endpoint: (*endpoint).into(),
                    bucket_key: format!("primary:{endpoint}:{slot_id}"),
                    model: (*model_id).into(),
                    ..Default::default()
                },
                tokens: Some(TokenUsage {
                    input_uncached: Some(35_000),
                    cache_read: Some(50_000),
                    output_visible: Some(3_400),
                    output_thought: Some(1_200),
                    ..Default::default()
                }),
                cost: None,
                outcome: CallOutcome {
                    http_attempts: 12,
                    completed_turns: 12u64.saturating_sub(e429 as u64),
                    errors_429: e429 as u64,
                    requests_429_tracked: 1,
                    latency_ms: Some((base_lat + ((b_idx % 4) * 45)) as u64),
                    ..Default::default()
                },
            });
        }
    }

    // Also include a non-slot-pool model to prove Slot Pools view excludes non-slot-pool models
    let m_non_slot = model_from_json(&json!({
        "id": "windowed-pro",
        "display_name": "Windowed Pro",
        "provider": "beta",
        "surface": "beta:prod",
        "bucket_id": "pool-20h",
        "status": "live",
        "available": true,
        "no_limit": false,
        "meta": {
            "surface": "beta:prod",
            "bucket_key": "beta:prod:pool-20h",
            "slot_family": "windowed-slot",
        }
    }))
    .unwrap();
    upsert_models_for_provider(store, &caller, "primary", &primary_models, now_ms).unwrap();
    upsert_models_for_provider(store, &caller, "beta", &[m_non_slot], now_ms).unwrap();
    ingest_usage(store, &caller, &usage_recs).unwrap();
}

#[tokio::test]
async fn quota_history_and_models_force_refresh_bypasses_cache_test() {
    let (u, _db, store) = Ui::start_seeded(
        "force_refresh_cache_bypass.db",
        |store, _db| {
            let now_ms = store.now_ms();
            seed_slot_pool_detail_store(store, now_ms);
        },
        |cfg: ServerConfig| cfg,
    )
    .await;

    // Warm /api/quota/summary and /api/usage/series caches
    let qs1 = u.req("GET", "/api/quota/summary?window=24h", None, 200).await;
    assert!(qs1["quota_profiles"].is_array());
    let m1 = u.req("GET", "/api/usage/series?window=24h", None, 200).await;
    let m1_slots: Vec<&serde_json::Value> = m1["slot_rollups"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| {
            r["slot_id"]
                .as_str()
                .map(|s| s.starts_with("pool-slot"))
                .unwrap_or(false)
        })
        .collect();
    assert_eq!(m1_slots.len(), 4);
    assert!(
        !m1_slots[0]["source_links"]
            .as_array()
            .unwrap()
            .is_empty(),
        "slot_rollups must include monitoring source_links"
    );

    let h1 = u.req("GET", "/api/usage/series?window=24h", None, 200).await;
    let h1_slots: Vec<&serde_json::Value> = h1["slot_rollups"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| {
            r["slot_id"]
                .as_str()
                .map(|s| s.starts_with("pool-slot"))
                .unwrap_or(false)
        })
        .collect();
    assert_eq!(h1_slots.len(), 4);
    assert!(
        !h1_slots[0]["source_links"]
            .as_array()
            .unwrap()
            .is_empty(),
        "usage/series slot_rollups must retain source_links even when observatory cache is warm"
    );

    // POST /api/models/refresh must emit `models.refresh` event with `force: true`
    let prev_seq = store.head_seq().unwrap_or(0);
    let r_json = u
        .req("POST", "/api/models/refresh", Some(r#"{"force":true}"#), 202)
        .await;
    assert_eq!(r_json["ok"], true);
    assert_eq!(r_json["force"], true);
    let evs = store.events_since(prev_seq, Some(20)).unwrap();
    assert!(
        evs.iter().any(|e| {
            e.kind == "models.refresh"
                && e.payload.get("force").and_then(serde_json::Value::as_bool) == Some(true)
        }),
        "expected models.refresh event with force=true, got {evs:?}"
    );

    // GET /api/usage/series?force=true and /api/quota/summary?force=true succeed cleanly
    let h2 = u
        .req("GET", "/api/usage/series?window=24h&force=true", None, 200)
        .await;
    assert_eq!(h2["ok"], true);
    assert_eq!(
        h2["slot_rollups"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["slot_id"].as_str().map(|s| s.starts_with("pool-slot")).unwrap_or(false))
            .count(),
        4
    );

    let qs2 = u.req("GET", "/api/quota/summary?window=24h&force=true", None, 200).await;
    assert_eq!(qs2["ok"], true);
    assert!(qs2["quota_profiles"].is_array());
}

