//! Deterministic latency benchmark & strict cache-freshness tests for `/api/usage/history`
//! and `/api/state` (`kn-025347` P0 `api-p50-budget`).

use impromptu_models::{
    append_quota_sample, ensure_model_tables, model_from_json, upsert_models_for_provider,
    upsert_quota_bucket, QuotaBucket, QuotaSample,
};
use impromptu_store::{epoch_now_ms, human_caller, open_store_path, NodePutReq};
use impromptu_swarm::{actor_upsert, ActorUpsertReq};
use impromptu_telemetry::{append_usage_batch, ensure_usage_tables, UsageRecord};
use impromptu_ui::{start_server, ServerConfig};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn http_req_json(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    body_json: Option<&str>,
) -> (u16, Value, Duration) {
    let t0 = Instant::now();
    let mut s = TcpStream::connect(addr).await.expect("connect ui");
    let body = body_json.unwrap_or("");
    let req = if body_json.is_some() {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    } else {
        format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")
    };
    s.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).await.unwrap();
    let elapsed = t0.elapsed();
    let text = String::from_utf8(buf).unwrap();
    let (hdr, resp_body) = text.split_once("\r\n\r\n").expect("http framing");
    let code: u16 = hdr
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let val: Value = serde_json::from_str(resp_body).expect("json body");
    (code, val, elapsed)
}

async fn http_get_json(addr: std::net::SocketAddr, path: &str) -> (u16, Value, Duration) {
    http_req_json(addr, "GET", path, None).await
}

fn p50_ms(samples: &[Duration]) -> f64 {
    let mut sorted: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
    sorted.sort_by(|a, b| a.total_cmp(b));
    sorted[sorted.len() / 2]
}

#[tokio::test]
async fn api_usage_history_and_state_meet_p50_budget_with_strict_write_freshness() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("perf_seed.db");
    let store = open_store_path(&db_path).unwrap();
    ensure_model_tables(&store).unwrap();
    ensure_usage_tables(&store).unwrap();

    let caller = human_caller();
    let now = epoch_now_ms();

    // Seed realistic Store volume: 10 agents, 8 models, 6 quota buckets, 240 quota_samples,
    // 400 usage_records, 50 nodes, and 60 conversation entries.
    for i in 0..10 {
        let _ = actor_upsert(
            &store,
            &caller,
            ActorUpsertReq {
                id: Some(format!("worker-{i}")),
                meta: Some(json!({ "role": "worker", "model": format!("provider-a/model-{}", i % 4) })),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let models: Vec<_> = (0..8)
        .map(|i| {
            model_from_json(&json!({
                "id": format!("provider-a/model-{i}"),
                "provider": "provider-a",
                "display_name": format!("Model {i}"),
                "quota_bucket": format!("primary:bucket-{}", i % 6),
                "enabled": true,
            }))
            .unwrap()
        })
        .collect();
    upsert_models_for_provider(&store, &caller, "provider-a", &models, now).unwrap();

    for b in 0..6 {
        upsert_quota_bucket(
            &store,
            &caller,
            QuotaBucket {
                bucket_key: format!("primary:bucket-{b}"),
                provider: "provider-a".into(),
                surface: "api-v1".into(),
                rollup_group: None,
                bucket_id: format!("bucket-{b}"),
                display_name: format!("Bucket {b}"),
                sharing_scope: "shared".into(),
                capacity: Some(1_000_000.0),
                capacity_unit: Some("units".into()),
                window: Some("24h".into()),
                no_limit: false,
                remaining_fraction: Some(0.80 - (b as f64) * 0.05),
                remaining_units_est: Some(800_000.0),
                reset_time_ms: Some(now + 3_600_000),
                burn_pct_per_hr: Some(3.5),
                delta_pct: Some(-1.0),
                meta: json!({}),
                updated_ms: now,
            },
        )
        .unwrap();
    }

    // Keep quota_samples seed at 60 rows so unoptimized debug `cargo test` finishes in ~5s
    // (each `append_quota_sample` prunes), while seeding 400 batched `usage_records`.
    for i in 0..60 {
        let ts = now - ((60 - i) as i64) * 300_000;
        let b = i % 6;
        append_quota_sample(
            &store,
            &caller,
            QuotaSample {
                id: format!("primary:bucket-{b}:{ts}:{i}"),
                bucket_key: format!("primary:bucket-{b}"),
                ts_ms: ts,
                remaining_fraction: Some(0.95 - (i as f64) * 0.004),
                tokens_in: 1200,
                tokens_cached: 400,
                tokens_out: 300,
                tokens_thought: 100,
                requests: 1,
                errors_429: 0,
                latency_p50_ms: Some(120.0),
            },
            now,
        )
        .unwrap();
    }

    let usage_batch: Vec<UsageRecord> = (0..400)
        .map(|i| UsageRecord {
            id: format!("rec-{i}"),
            ts_ms: now - ((400 - i) as i64) * 120_000,
            agent_id: format!("worker-{}", i % 10),
            model: format!("provider-a/model-{}", i % 4),
            provider: "provider-a".into(),
            endpoint: "api-v1".into(),
            bucket_key: format!("primary:bucket-{}", i % 6),
            tokens_in: 1_000 + (i as i64),
            tokens_cached: 250,
            tokens_out: 350,
            tokens_thought: 80,
            requests: 1,
            errors_429: 0,
            latency_ms: Some(95),
            ..Default::default()
        })
        .collect();
    append_usage_batch(&store, &caller, &usage_batch).unwrap();

    for i in 0..50 {
        let _ = store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(format!("task-seed-{i}")),
                    tags: vec!["task".into()],
                    body: json!({ "title": format!("Seed task {i}"), "status": "todo" }),
                    expected_version: None,
                },
            )
            .unwrap();
    }
    for i in 0..60 {
        let _ = store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(format!("msg-seed-{i}")),
                    tags: vec!["message".into()],
                    body: json!({ "channel": "general", "author": "alice", "text": format!("message {i}") }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    let mut cfg = ServerConfig::new(&db_path);
    cfg.bind = "127.0.0.1:0".into();
    cfg.hot_reload = false;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // Prime 1st request, then benchmark 10 consecutive requests for both endpoints.
    let (c0, v0, cold_hist) = http_get_json(addr, "/api/usage/history?window=24h").await;
    assert_eq!(c0, 200);
    assert_eq!(v0["usage_summary"]["requests"].as_u64(), Some(400));

    let mut hist_times = Vec::new();
    for _ in 0..10 {
        let (code, v, dt) = http_get_json(addr, "/api/usage/history?window=24h").await;
        assert_eq!(code, 200);
        assert_eq!(v["usage_summary"]["requests"].as_u64(), Some(400));
        hist_times.push(dt);
    }
    let hist_p50 = p50_ms(&hist_times);

    let (sc0, sv0, cold_state) = http_get_json(addr, "/api/state").await;
    assert_eq!(sc0, 200);
    assert!(sv0["nodes"].as_array().is_some_and(|a| a.len() >= 50));

    let mut state_times = Vec::new();
    for _ in 0..10 {
        let (code, _, dt) = http_get_json(addr, "/api/state").await;
        assert_eq!(code, 200);
        state_times.push(dt);
    }
    let state_p50 = p50_ms(&state_times);

    eprintln!(
        "[api_latency_cache_test] /api/usage/history?window=24h cold={:.2}ms warm_p50={:.2}ms | /api/state cold={:.2}ms warm_p50={:.2}ms",
        cold_hist.as_secs_f64() * 1000.0,
        hist_p50,
        cold_state.as_secs_f64() * 1000.0,
        state_p50
    );
    assert!(
        hist_p50 < 50.0,
        "/api/usage/history?window=24h warm p50 {hist_p50:.2}ms exceeded 50ms budget"
    );
    assert!(
        state_p50 < 50.0,
        "/api/state warm p50 {state_p50:.2}ms exceeded 50ms budget"
    );

    // Query parameter isolation: 1h window & bucket filter must not collide with cached 24h entry.
    let (c1h, v1h, _) = http_get_json(addr, "/api/usage/history?window=1h").await;
    assert_eq!(c1h, 200);
    assert_eq!(v1h["window"].as_str(), Some("1h"));
    assert!(
        v1h["usage_summary"]["requests"].as_u64().unwrap_or(0) < 400,
        "1h window must not collide with 24h cached entry"
    );

    let (cb, vb, _) =
        http_get_json(addr, "/api/usage/history?window=24h&bucket=primary:bucket-0").await;
    assert_eq!(cb, 200);
    assert_eq!(vb["quota_buckets"].as_array().map(Vec::len), Some(1));

    // Strict write freshness #1: inserting a new Store node immediately shows up on /api/state!
    let _ = store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-fresh-check".into()),
                tags: vec!["task".into()],
                body: json!({ "title": "Freshness sentinel" }),
                expected_version: None,
            },
        )
        .unwrap();
    let (sf_code, sf_val, _) = http_get_json(addr, "/api/state").await;
    assert_eq!(sf_code, 200);
    assert!(
        sf_val["nodes"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|n| n["id"].as_str() == Some("task-fresh-check"))),
        "/api/state returned stale cached snapshot after Store node_put!"
    );

    // Strict write freshness #2: appending a new usage_record immediately updates /api/usage/history!
    append_usage_batch(
        &store,
        &caller,
        &[UsageRecord {
            id: "rec-fresh-401".into(),
            ts_ms: now,
            agent_id: "worker-0".into(),
            model: "provider-a/model-0".into(),
            provider: "provider-a".into(),
            endpoint: "api-v1".into(),
            bucket_key: "primary:bucket-0".into(),
            tokens_in: 500,
            tokens_out: 200,
            requests: 1,
            ..Default::default()
        }],
    )
    .unwrap();
    let (hf_code, hf_val, _) = http_get_json(addr, "/api/usage/history?window=24h").await;
    assert_eq!(hf_code, 200);
    assert_eq!(
        hf_val["usage_summary"]["requests"].as_u64(),
        Some(401),
        "/api/usage/history returned stale cached snapshot after usage_record append!"
    );

    // Strict write freshness #3: appending another silent usage_record WITHOUT any Store event
    // (cur_seq == head_seq) still immediately invalidates /api/usage/history!
    append_usage_batch(
        &store,
        &caller,
        &[UsageRecord {
            id: "rec-fresh-402".into(),
            ts_ms: now + 1,
            agent_id: "worker-1".into(),
            model: "provider-a/model-1".into(),
            provider: "provider-a".into(),
            endpoint: "api-v1".into(),
            bucket_key: "primary:bucket-1".into(),
            tokens_in: 600,
            tokens_out: 250,
            requests: 1,
            ..Default::default()
        }],
    )
    .unwrap();
    let (hf2_code, hf2_val, _) = http_get_json(addr, "/api/usage/history?window=24h").await;
    assert_eq!(hf2_code, 200);
    assert_eq!(
        hf2_val["usage_summary"]["requests"].as_u64(),
        Some(402),
        "/api/usage/history returned stale cache after silent-only usage_record append!"
    );

    srv.shutdown().await;
}

#[tokio::test]
async fn api_windows_meets_p50_budget_and_strict_crud_freshness() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("windows_perf_seed.db");
    let store = open_store_path(&db_path).unwrap();
    let caller = human_caller();

    for i in 0..8 {
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(format!("win-seed-{i}")),
                    tags: vec!["window".into()],
                    body: json!({
                        "title": format!("Seed Window {i}"),
                        "panes": [{ "kind": "tasks", "title": "Tasks" }],
                    }),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    let mut cfg = ServerConfig::new(&db_path);
    cfg.port = 0;
    cfg.poll_ms = 250;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // Warm up OnceLock + UiReadCache windows_snapshot.
    let (code, cold_val, _) = http_get_json(addr, "/api/windows").await;
    assert_eq!(code, 200);
    assert!(
        cold_val["windows"]
            .as_array()
            .is_some_and(|w| w.iter().any(|x| x["id"] == "preset:default")
                && w.iter().any(|x| x["id"] == "win-seed-0")),
        "missing expected preset/store windows: {cold_val}"
    );

    // Measure 20 warm GET /api/windows requests -> p50 must be strictly < 50ms.
    let mut win_times = Vec::with_capacity(20);
    for _ in 0..20 {
        let (c, v, dt) = http_get_json(addr, "/api/windows").await;
        assert_eq!(c, 200);
        assert_eq!(v["ok"], true);
        win_times.push(dt);
    }
    let win_p50 = p50_ms(&win_times);
    assert!(win_p50 < 50.0, "/api/windows warm p50={win_p50:.2}ms exceeded 50ms budget");

    // Cache key isolation: include_presets=false must not serve cached include_presets=true payload.
    let (np_code, np_val, _) = http_get_json(addr, "/api/windows?include_presets=false").await;
    assert_eq!(np_code, 200);
    assert!(
        !np_val["windows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["source"] == "preset"),
        "include_presets=false returned preset windows: {np_val}"
    );

    // Strict CRUD freshness #1: POST /api/windows (create) invalidates immediately.
    let (cr_code, _, _) = http_req_json(
        addr,
        "POST",
        "/api/windows",
        Some(r#"{"id":"win-crud-1","title":"Fresh Created","panes":[{"kind":"agents"}]}"#),
    )
    .await;
    assert_eq!(cr_code, 201);
    let (_, after_create, _) = http_get_json(addr, "/api/windows").await;
    assert!(
        after_create["windows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["id"] == "win-crud-1" && w["title"] == "Fresh Created"),
        "POST /api/windows create did not invalidate /api/windows cache"
    );

    // Strict CRUD freshness #2: POST /api/windows (update) invalidates immediately.
    let (up_code, _, _) = http_req_json(
        addr,
        "POST",
        "/api/windows",
        Some(r#"{"id":"win-crud-1","title":"Fresh Updated","panes":[{"kind":"tasks"}]}"#),
    )
    .await;
    assert_eq!(up_code, 200);
    let (_, after_update, _) = http_get_json(addr, "/api/windows").await;
    assert!(
        after_update["windows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["id"] == "win-crud-1" && w["title"] == "Fresh Updated"),
        "POST /api/windows update did not invalidate /api/windows cache"
    );

    // Strict CRUD freshness #3: POST /api/windows/activate updates active_tmux_window immediately.
    assert_eq!(cold_val["active_tmux_window"].as_str(), Some("w7"));
    let (act_code, _, _) = http_req_json(
        addr,
        "POST",
        "/api/windows/activate",
        Some(r#"{"id":"preset:channels"}"#),
    )
    .await;
    assert_eq!(act_code, 200);
    let (_, after_act, _) = http_get_json(addr, "/api/windows").await;
    assert_eq!(
        after_act["active_tmux_window"].as_str(),
        Some("w1"),
        "POST /api/windows/activate did not update active_tmux_window: {after_act}"
    );

    // Strict CRUD freshness #4: DELETE /api/windows/{id} invalidates immediately.
    let (del_code, _, _) = http_req_json(addr, "DELETE", "/api/windows/win-crud-1", None).await;
    assert_eq!(del_code, 200);
    let (_, after_del, _) = http_get_json(addr, "/api/windows").await;
    assert!(
        !after_del["windows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["id"] == "win-crud-1"),
        "DELETE /api/windows/win-crud-1 did not invalidate /api/windows cache"
    );

    // Strict direct-Store freshness #5: Store node_put outside HTTP invalidates immediately.
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("win-direct-store".into()),
                tags: vec!["window".into()],
                body: json!({ "title": "Direct Commit", "panes": [{ "kind": "events" }] }),
                expected_version: None,
            },
        )
        .unwrap();
    let (_, after_direct, _) = http_get_json(addr, "/api/windows").await;
    assert!(
        after_direct["windows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["id"] == "win-direct-store" && w["title"] == "Direct Commit"),
        "Direct Store node_put did not invalidate /api/windows cache"
    );

    srv.shutdown().await;
}

#[tokio::test]
async fn api_state_and_windows_stay_fast_across_tmux_state_churn_and_coalesce_misses() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("store.db");
    let store = open_store_path(&db).unwrap();
    let caller = human_caller();
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-baseline".into()),
                tags: vec!["task".into()],
                body: json!({ "title": "Baseline" }),
                expected_version: None,
            },
        )
        .unwrap();

    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // Warm /api/state and /api/windows.
    let (s_code, s_warm, _) = http_get_json(addr, "/api/state").await;
    assert_eq!(s_code, 200);
    assert!(s_warm["nodes"].as_array().unwrap().iter().any(|n| n["id"] == "task-baseline"));
    let (w_code, _, _) = http_get_json(addr, "/api/windows").await;
    assert_eq!(w_code, 200);

    // Churn ui_tmux_state_default + plugin.status directly in Store without mutating visible data.
    for i in 0..5 {
        store
            .commit(
                &[],
                &[
                    impromptu_store::CommitOp::EmitEvent {
                        kind: "plugin.status".into(),
                        actor: "human:owner".into(),
                        target: "*".into(),
                        payload: json!({ "plugin": "fs", "tick": i }),
                    },
                    impromptu_store::CommitOp::PutNode {
                        id: Some("ui_tmux_state_default".into()),
                        tags: vec!["ui_tmux_state".into()],
                        owner: "human:owner".into(),
                        body: json!({ "schema_version": 1, "state": { "sessions": [], "tick": i } }),
                    },
                ],
            )
            .unwrap();
    }

    let mut state_hits = Vec::new();
    for _ in 0..5 {
        let (code, body, dur) = http_get_json(addr, "/api/state").await;
        assert_eq!(code, 200);
        assert!(
            body["events"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| e["target"].as_str() != Some("ui_tmux_state_default")),
            "ui_tmux_state_default leaked into /api/state events"
        );
        state_hits.push(dur);
    }
    let (_, _, win_hit_dur) = http_get_json(addr, "/api/windows").await;
    let state_p50 = p50_ms(&state_hits);
    let win_hit_ms = win_hit_dur.as_secs_f64() * 1000.0;
    assert!(
        state_p50 < 25.0,
        "expected /api/state p50 < 25ms across tmux_state churn, got {state_p50:.2}ms ({state_hits:?})"
    );
    assert!(
        win_hit_ms < 25.0,
        "expected /api/windows < 25ms across tmux_state churn, got {win_hit_ms:.2}ms"
    );

    // Mutate a real task node, then fire concurrent /api/state requests (single-flight coalescing),
    // including aborting a leader future mid-flight to verify waiters do not receive 500.
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("task-coalesce".into()),
                tags: vec!["task".into()],
                body: json!({ "title": "Coalesced" }),
                expected_version: None,
            },
        )
        .unwrap();
    let leader_abort = tokio::spawn(async move {
        let _ = http_get_json(addr, "/api/state").await;
    });
    tokio::task::yield_now().await;
    leader_abort.abort();
    let results = tokio::join!(
        http_get_json(addr, "/api/state"),
        http_get_json(addr, "/api/state"),
        http_get_json(addr, "/api/state"),
        http_get_json(addr, "/api/state"),
    );
    for (code, body, _) in [results.0, results.1, results.2, results.3] {
        assert_eq!(code, 200);
        assert!(
            body["nodes"].as_array().unwrap().iter().any(|n| n["id"] == "task-coalesce"),
            "concurrent /api/state missed fresh task-coalesce"
        );
    }

    srv.shutdown().await;
}

#[tokio::test]
async fn api_feedback_meets_p50_budget_with_500_plus_nodes_and_strict_freshness() {
    use impromptu_store::CommitOp;

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("feedback_perf_seed.db");
    let store = open_store_path(&db_path).unwrap();
    let caller = human_caller();
    let now = epoch_now_ms();

    // Seed 500 feedback nodes (302 open + 198 resolved) + 500 unrelated task/message nodes
    // matching the :7701 store.db cardinality regression profile.
    let mut ops = Vec::with_capacity(1000);
    for i in 0..500usize {
        let status = if i < 302 { "open" } else { "resolved" };
        ops.push(CommitOp::PutNode {
            id: Some(format!("fb-seed-{i:04}")),
            tags: vec!["feedback".into()],
            owner: caller.principal.clone(),
            body: json!({
                "title": format!("Feedback item {i}"),
                "body": format!("Detailed feedback payload for item {i}"),
                "text": format!("**Feedback: Feedback item {i}**\n\nDetailed feedback payload for item {i}"),
                "status": status,
                "context": {
                    "scope": "pane",
                    "url": "http://127.0.0.1:7701/?store=default",
                    "viewport": "1440x900",
                    "pane": {
                        "pane_id": format!("p{}", i % 6),
                        "widget": "telemetry",
                        "title": "Observatory",
                    },
                    "errors": [],
                },
                "attachments": [],
                "hook": { "configured": false, "executed": false, "status": "disabled", "output": null },
                "created_ms": now - ((500 - i) as i64) * 1_000,
            }),
        });
    }
    for i in 0..500usize {
        ops.push(CommitOp::PutNode {
            id: Some(format!("task-noise-{i:04}")),
            tags: vec!["task".into()],
            owner: caller.principal.clone(),
            body: json!({ "title": format!("Noise task {i}"), "status": "todo" }),
        });
    }
    store.commit_as(&caller, &[], &ops).unwrap();

    let mut cfg = ServerConfig::new(&db_path);
    cfg.bind = "127.0.0.1:0".into();
    cfg.hot_reload = false;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // Prime cold request, then benchmark 10 consecutive warm requests -> p50 must be < 50ms.
    let (c0, v0, cold_dt) = http_get_json(addr, "/api/feedback").await;
    assert_eq!(c0, 200);
    assert_eq!(v0["ok"], json!(true));
    assert_eq!(v0["counts"]["open"], json!(302));
    assert_eq!(v0["counts"]["resolved"], json!(198));
    assert_eq!(v0["counts"]["total"], json!(500));
    assert_eq!(v0["items"].as_array().unwrap().len(), 200);

    let mut warm_times = Vec::with_capacity(10);
    for _ in 0..10 {
        let (code, val, dt) = http_get_json(addr, "/api/feedback").await;
        assert_eq!(code, 200);
        assert_eq!(val["counts"]["total"], json!(500));
        warm_times.push(dt);
    }
    let warm_p50 = p50_ms(&warm_times);

    // Filtered queries (?status=resolved, ?status=open&limit=50, ?q=...) remain accurate & isolated.
    let mut open_times = Vec::with_capacity(10);
    for _ in 0..10 {
        let (code, val, dt) = http_get_json(addr, "/api/feedback?status=open&limit=50").await;
        assert_eq!(code, 200);
        assert_eq!(val["counts"]["open"], json!(302));
        assert_eq!(val["items"].as_array().unwrap().len(), 50);
        assert!(val["items"].as_array().unwrap().iter().all(|it| it["status"] == "open"));
        open_times.push(dt);
    }
    let open_p50 = p50_ms(&open_times);

    let (rc, rv, _) = http_get_json(addr, "/api/feedback?status=resolved&limit=500").await;
    assert_eq!(rc, 200);
    assert_eq!(rv["items"].as_array().unwrap().len(), 198);

    // Strict write freshness #1: POST /api/feedback immediately promotes to P0 flywheel task
    // (status=triaged) and updates counts & items (>500 nodes!).
    let (pc, pv, _) = http_req_json(
        addr,
        "POST",
        "/api/feedback",
        Some(&json!({ "title": "Post-500 fresh item", "body": "Fresh body" }).to_string()),
    )
    .await;
    assert_eq!(pc, 200);
    assert_eq!(pv["task_created"], json!(true));
    assert!(pv["promoted_task_id"].as_str().is_some_and(|s| s.starts_with("task-fb-")));
    let new_id = pv["id"].as_str().unwrap().to_string();

    let (fc1, fv1, post_write_dt) = http_get_json(addr, "/api/feedback").await;
    assert_eq!(fc1, 200);
    assert_eq!(fv1["counts"]["open"], json!(302));
    assert_eq!(fv1["counts"]["triaged"], json!(1));
    assert_eq!(fv1["counts"]["total"], json!(501));
    assert_eq!(fv1["items"][0]["id"], json!(new_id));
    assert_eq!(fv1["items"][0]["status"], json!("triaged"));

    // Strict write freshness #2: POST /api/feedback/{id}/status immediately updates status & counts.
    let (sc, _, _) = http_req_json(
        addr,
        "POST",
        &format!("/api/feedback/{new_id}/status"),
        Some(&json!({ "status": "resolved", "triage_note": "Fixed fast" }).to_string()),
    )
    .await;
    assert_eq!(sc, 200);
    let (fc2, fv2, _) = http_get_json(addr, "/api/feedback?q=Fixed%20fast").await;
    assert_eq!(fc2, 200);
    assert_eq!(fv2["counts"]["open"], json!(302));
    assert_eq!(fv2["counts"]["triaged"], json!(0));
    assert_eq!(fv2["counts"]["resolved"], json!(199));
    assert_eq!(fv2["counts"]["total"], json!(501));
    assert_eq!(fv2["items"].as_array().unwrap().len(), 1);
    assert_eq!(fv2["items"][0]["id"], json!(new_id));

    // Strict write freshness #3: direct Store::commit DeleteNode immediately updates counts.
    store
        .commit_as(
            &caller,
            &[],
            &[CommitOp::DeleteNode { id: new_id.clone(), actor: caller.principal.clone() }],
        )
        .unwrap();
    let (fc3, fv3, _) = http_get_json(addr, "/api/feedback").await;
    assert_eq!(fc3, 200);
    assert_eq!(fv3["counts"]["total"], json!(500));
    assert!(fv3["items"].as_array().unwrap().iter().all(|it| it["id"] != json!(new_id)));

    eprintln!(
        "[api_latency_cache_test] /api/feedback (500 nodes) cold={:.2}ms warm_p50={:.2}ms open_p50={:.2}ms post_write={:.2}ms",
        cold_dt.as_secs_f64() * 1000.0,
        warm_p50,
        open_p50,
        post_write_dt.as_secs_f64() * 1000.0
    );
    assert!(warm_p50 < 50.0, "/api/feedback warm p50={warm_p50:.2}ms exceeded 50ms budget");
    assert!(open_p50 < 50.0, "/api/feedback?status=open p50={open_p50:.2}ms exceeded 50ms budget");
    assert!(
        post_write_dt.as_secs_f64() * 1000.0 < 50.0,
        "/api/feedback post-write latency={:.2}ms exceeded 50ms budget",
        post_write_dt.as_secs_f64() * 1000.0
    );

    srv.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn api_state_large_store_excludes_internal_state_nodes_and_preserves_observatory_on_writes() {
    use impromptu_skills::store::{ensure_skill_tables, Skill};
    use impromptu_store::CommitOp;
    use impromptu_ui::UiModelCatalog;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("large_state.db");
    let store = open_store_path(&db).unwrap();
    ensure_model_tables(&store).unwrap();
    ensure_usage_tables(&store).unwrap();
    ensure_skill_tables(&store).unwrap();
    let caller = human_caller();
    let now = epoch_now_ms();

    // Seed >1,000 nodes (1,050 tasks + 20 large internal `state` nodes + 50 `blob_ref` nodes)
    // and large `skills.content` rows to mirror a populated live store.
    for chunk in 0..11 {
        let mut ops = Vec::with_capacity(100);
        for j in 0..100 {
            let idx = chunk * 100 + j;
            if idx >= 1_050 {
                break;
            }
            ops.push(CommitOp::PutNode {
                id: Some(format!("task-{idx:04}")),
                tags: vec!["task".into()],
                owner: caller.principal.clone(),
                body: json!({ "title": format!("Task {idx}"), "status": "open" }),
            });
        }
        store.commit_as(&caller, &[], &ops).unwrap();
    }
    let big_blob = "s".repeat(32 * 1024);
    let plugin_caller = impromptu_store::Caller::new("plugin");
    let state_ops: Vec<CommitOp> = (0..20)
        .map(|i| CommitOp::PutNode {
            id: Some(format!("state:{}:k{i}", plugin_caller.principal)),
            tags: vec!["state".into()],
            owner: plugin_caller.principal.clone(),
            body: json!({ "payload": big_blob }),
        })
        .collect();
    store.commit_as(&plugin_caller, &[], &state_ops).unwrap();
    let blob_ops: Vec<CommitOp> = (0..50)
        .map(|i| CommitOp::PutNode {
            id: Some(format!("blob-{i:03}")),
            tags: vec!["blob_ref".into()],
            owner: caller.principal.clone(),
            body: json!({ "sha": format!("{i:064x}") }),
        })
        .collect();
    store.commit_as(&caller, &[], &blob_ops).unwrap();
    let skill_ops: Vec<CommitOp> = (0..10)
        .map(|i| {
            CommitOp::table_put(
                "ui",
                &Skill {
                    name: format!("skill-large-{i}"),
                    description: format!("Skill {i}"),
                    source: "test".into(),
                    path: format!("/tmp/skill-{i}/SKILL.md"),
                    content: Some("k".repeat(64 * 1024)),
                    model_invocable: true,
                    user_invocable: true,
                },
                true,
            )
            .unwrap()
        })
        .collect();
    store.commit(&[], &skill_ops).unwrap();
    append_usage_batch(
        &store,
        &caller,
        &[UsageRecord {
            id: "u-seed-1".into(),
            ts_ms: now - 1_000,
            agent_id: "worker-0".into(),
            model: "provider-a/m0".into(),
            provider: "provider-a".into(),
            endpoint: "api-v1".into(),
            bucket_key: "primary:b0".into(),
            tokens_in: 200,
            tokens_out: 50,
            requests: 1,
            ..Default::default()
        }],
    )
    .unwrap();

    // Empty `models` table routes every observatory rebuild through `with_model_catalog`,
    // giving an exact deterministic counter of observatory rebuilds.
    let obs_builds = Arc::new(AtomicUsize::new(0));
    let obs_builds_hook = Arc::clone(&obs_builds);
    let mut cfg = ServerConfig::new(&db).with_model_catalog(move |_, _| {
        obs_builds_hook.fetch_add(1, Ordering::SeqCst);
        Ok(UiModelCatalog {
            models: vec![json!({ "id": "provider-a/m0", "provider": "provider-a" })],
            default_model: Some("provider-a/m0".into()),
        })
    });
    cfg.port = 0;
    cfg.hot_reload = false;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // Open a concurrent SSE client so `/api/state` runs alongside an active subscriber.
    let mut sse = TcpStream::connect(addr).await.unwrap();
    sse.write_all(
        format!("GET /api/events HTTP/1.1\r\nHost: {addr}\r\nAccept: text/event-stream\r\n\r\n")
            .as_bytes(),
    )
    .await
    .unwrap();

    let (c0, v0, _) = http_get_json(addr, "/api/state").await;
    assert_eq!(c0, 200);
    let nodes0 = v0["nodes"].as_array().unwrap();
    assert_eq!(nodes0.len(), 500, "exclude_tags must filter before LIMIT 500");
    assert!(
        nodes0.iter().all(|n| {
            !n["tags"].as_array().is_some_and(|ts| {
                ts.iter()
                    .any(|t| matches!(t.as_str(), Some("state" | "blob_ref" | "ui_tmux_state")))
            })
        }),
        "/api/state must exclude internal state, blob_ref, and ui_tmux_state nodes"
    );
    assert!(
        v0["tags"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["name"].as_str() != Some("ui_tmux_state")),
        "/api/state tags catalog must exclude internal ui_tmux_state tag"
    );
    assert!(
        v0["node_tags"]
            .as_array()
            .unwrap()
            .iter()
            .all(|nt| nt["tag"].as_str() != Some("ui_tmux_state")),
        "/api/state node_tags must exclude internal ui_tmux_state tag"
    );
    let builds_after_prime = obs_builds.load(Ordering::SeqCst);
    assert!(builds_after_prime >= 1);

    // Concurrent + sequential warm `/api/state` and `?stores=all` stay well under 50ms p50.
    let mut warm_times = Vec::new();
    for _ in 0..10 {
        let (code, _, dt) = http_get_json(addr, "/api/state").await;
        assert_eq!(code, 200);
        warm_times.push(dt);
    }
    let mut burst = Vec::new();
    for _ in 0..8 {
        burst.push(tokio::spawn(async move { http_get_json(addr, "/api/state").await }));
    }
    let mut burst_times = Vec::new();
    for h in burst {
        let (code, _, dt) = h.await.unwrap();
        assert_eq!(code, 200);
        burst_times.push(dt);
    }
    let (fc0, fv0, _) = http_get_json(addr, "/api/state?stores=all").await;
    assert_eq!(fc0, 200);
    assert_eq!(fv0["nodes"].as_array().unwrap().len(), 500);
    let mut fed_times = Vec::new();
    for _ in 0..5 {
        let (code, _, dt) = http_get_json(addr, "/api/state?stores=all").await;
        assert_eq!(code, 200);
        fed_times.push(dt);
    }
    let warm_p50 = p50_ms(&warm_times);
    let burst_p50 = p50_ms(&burst_times);
    let fed_p50 = p50_ms(&fed_times);
    eprintln!(
        "[api_latency_cache_test] >1k-node /api/state warm_p50={warm_p50:.2}ms burst_p50={burst_p50:.2}ms stores_all_p50={fed_p50:.2}ms"
    );
    assert!(warm_p50 < 50.0, "warm p50 {warm_p50:.2}ms exceeded 50ms budget");
    assert!(burst_p50 < 50.0, "concurrent burst p50 {burst_p50:.2}ms exceeded 50ms budget");
    assert!(fed_p50 < 50.0, "?stores=all warm p50 {fed_p50:.2}ms exceeded 50ms budget");
    assert_eq!(
        obs_builds.load(Ordering::SeqCst),
        builds_after_prime,
        "warm /api/state and ?stores=all must not rebuild observatory"
    );

    // Ordinary `POST /api/node` and non-observatory `POST /api/commit` are immediately visible
    // on both `/api/state` and `?stores=all` WITHOUT wiping the observatory cache.
    let (pc, _, _) = http_req_json(
        addr,
        "POST",
        "/api/node",
        Some(
            &json!({ "id": "note-fresh-1", "tags": ["note"], "body": { "title": "hi" } })
                .to_string(),
        ),
    )
    .await;
    assert_eq!(pc, 201);
    let (sc1, sv1, _) = http_get_json(addr, "/api/state").await;
    assert_eq!(sc1, 200);
    assert!(sv1["nodes"].as_array().unwrap().iter().any(|n| n["id"] == "note-fresh-1"));
    let (fc1, fv1, _) = http_get_json(addr, "/api/state?stores=all").await;
    assert_eq!(fc1, 200);
    assert!(fv1["nodes"].as_array().unwrap().iter().any(|n| n["id"] == "note-fresh-1"));

    let (cc, _, _) = http_req_json(
        addr,
        "POST",
        "/api/commit",
        Some(
            &json!({
                "ops": [{
                    "PutNode": {
                        "id": "note-fresh-2",
                        "tags": ["note"],
                        "body": { "title": "via commit" }
                    }
                }]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(cc, 200);
    let (sc2, sv2, _) = http_get_json(addr, "/api/state").await;
    assert_eq!(sc2, 200);
    assert!(sv2["nodes"].as_array().unwrap().iter().any(|n| n["id"] == "note-fresh-2"));
    assert_eq!(
        obs_builds.load(Ordering::SeqCst),
        builds_after_prime,
        "ordinary POST /api/node and POST /api/commit must not invalidate observatory cache"
    );

    // An observatory-relevant write (`quota_buckets` upsert) still invalidates immediately.
    upsert_quota_bucket(
        &store,
        &caller,
        QuotaBucket {
            bucket_key: "primary:b-fresh".into(),
            provider: "provider-a".into(),
            surface: "api-v1".into(),
            bucket_id: "b-fresh".into(),
            display_name: "Fresh Bucket".into(),
            sharing_scope: "shared".into(),
            remaining_fraction: Some(0.9),
            meta: json!({}),
            updated_ms: now,
            ..Default::default()
        },
    )
    .unwrap();
    let (sc3, sv3, _) = http_get_json(addr, "/api/state").await;
    assert_eq!(sc3, 200);
    assert!(sv3["quota_buckets"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b["bucket_key"] == "primary:b-fresh"));
    assert!(obs_builds.load(Ordering::SeqCst) > builds_after_prime);

    drop(sse);
    srv.shutdown().await;
}
