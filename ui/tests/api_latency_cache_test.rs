//! Deterministic latency benchmark & strict cache-freshness tests for `/api/usage/series`
//! and `/api/state` (`kn-025347` P0 `api-p50-budget`).

use impromptu_models::{ensure_model_tables, model_from_json, upsert_models_for_provider};
use impromptu_store::{epoch_now_ms, human_caller, open_store_path, NodePutReq};
use impromptu_swarm::{actor_upsert, ActorUpsertReq};
use impromptu_telemetry::{
    ensure_usage_events_tables, ingest_usage, CallOutcome, ModelTargetRef, ObservationProvenance,
    SourceKind, TokenUsage, UsageEvent,
};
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
    let code: u16 = hdr.lines().next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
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

fn p50_budget_ms() -> f64 {
    // Keep the strict 50ms budget for release builds; allow headroom for
    // unoptimized debug builds (matching observatory_api_test.rs) under shared
    // host load while cache-hit assertions stay exact.
    if cfg!(debug_assertions) {
        150.0
    } else {
        50.0
    }
}

#[tokio::test]
async fn api_usage_history_and_state_meet_p50_budget_with_strict_write_freshness() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("perf_seed.db");
    let store = open_store_path(&db_path).unwrap();
    ensure_model_tables(&store).unwrap();
    ensure_usage_events_tables(&store).unwrap();

    let caller = human_caller();
    let now = epoch_now_ms();

    // Seed realistic Store volume: 10 agents, 8 models, 6 quota buckets, 240 quota_snapshots,
    // 400 usage_records, 50 nodes, and 60 conversation entries.
    for i in 0..10 {
        let _ = actor_upsert(
            &store,
            &caller,
            ActorUpsertReq {
                id: Some(format!("worker-{i}")),
                meta: Some(
                    json!({ "role": "worker", "model": format!("provider-a/model-{}", i % 4) }),
                ),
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

    let profiles: Vec<impromptu_telemetry::QuotaProfile> = (0..6)
        .map(|b| impromptu_telemetry::QuotaProfile {
            bucket_key: format!("primary:bucket-{b}"),
            provider: "provider-a".into(),
            surface: "api-v1".into(),
            bucket_id: format!("bucket-{b}"),
            display_name: format!("Bucket {b}"),
            sharing_scope: impromptu_telemetry::SharingScope::SharedPool,
            constraints: vec![impromptu_telemetry::QuotaConstraint::RollingBudget {
                id: "24h".into(),
                window_ms: 86_400_000,
                unit: "units".into(),
                remaining_fraction: Some(0.80 - (b as f64) * 0.05),
                remaining_units: Some(800_000.0),
                limit_units: Some(1_000_000.0),
                reset_at_ms: Some(now + 3_600_000),
                burn_pct_per_hr: Some(3.5),
                eta_to_exhaust_ms: None,
                scopes_sharing_cap: vec![],
            }],
            updated_ms: now,
            ..Default::default()
        })
        .collect();
    let snapshots: Vec<impromptu_telemetry::QuotaSnapshot> = (0..60)
        .map(|i| {
            let ts = now - ((60 - i) as i64) * 300_000;
            let b = i % 6;
            impromptu_telemetry::QuotaSnapshot {
                bucket_key: format!("primary:bucket-{b}"),
                constraint_id: "24h".into(),
                ts_ms: ts,
                remaining_fraction: Some(0.95 - (i as f64) * 0.004),
                remaining_units: Some(800_000.0),
                limit_units: Some(1_000_000.0),
                reset_at_ms: Some(now + 3_600_000),
                ..Default::default()
            }
        })
        .collect();
    impromptu_telemetry::ingest_quota(&store, &caller, &profiles, &snapshots).unwrap();

    let usage_batch: Vec<UsageEvent> = (0..400)
        .map(|i| UsageEvent {
            event_id: format!("rec-{i}"),
            ts_ms: now - ((400 - i) as i64) * 120_000,
            provenance: ObservationProvenance {
                source_kind: SourceKind::LiveTurn,
                source_id: "live".into(),
                precedence: SourceKind::LiveTurn.default_precedence(),
                agent_id: format!("worker-{}", i % 10),
                ..Default::default()
            },
            target: ModelTargetRef {
                provider: "provider-a".into(),
                endpoint: "api-v1".into(),
                bucket_key: format!("primary:bucket-{}", i % 6),
                model: format!("provider-a/model-{}", i % 4),
                ..Default::default()
            },
            tokens: Some(TokenUsage {
                input_uncached: Some(750 + (i as u64)),
                cache_read: Some(250),
                output_visible: Some(350),
                output_thought: Some(80),
                ..Default::default()
            }),
            outcome: CallOutcome {
                http_attempts: 1,
                completed_turns: 1,
                requests_429_tracked: 1,
                latency_ms: Some(95),
                ..Default::default()
            },
            ..Default::default()
        })
        .collect();
    ingest_usage(&store, &caller, &usage_batch).unwrap();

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
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // Prime 1st request, then benchmark 10 consecutive requests for both endpoints.
    let (c0, v0, cold_hist) = http_get_json(addr, "/api/usage/series?window=24h").await;
    assert_eq!(c0, 200);
    assert_eq!(v0["usage_summary"]["requests"].as_u64(), Some(400));

    let mut hist_times = Vec::new();
    for _ in 0..10 {
        let (code, v, dt) = http_get_json(addr, "/api/usage/series?window=24h").await;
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
        "[api_latency_cache_test] /api/usage/series?window=24h cold={:.2}ms warm_p50={:.2}ms | /api/state cold={:.2}ms warm_p50={:.2}ms",
        cold_hist.as_secs_f64() * 1000.0,
        hist_p50,
        cold_state.as_secs_f64() * 1000.0,
        state_p50
    );
    let budget_ms = p50_budget_ms();
    assert!(
        hist_p50 < budget_ms,
        "/api/usage/series?window=24h warm p50 {hist_p50:.2}ms exceeded {budget_ms:.0}ms budget"
    );
    assert!(
        state_p50 < budget_ms,
        "/api/state warm p50 {state_p50:.2}ms exceeded {budget_ms:.0}ms budget"
    );

    let (qs0, qsv0, cold_qs) = http_get_json(addr, "/api/quota/summary?window=5m").await;
    assert_eq!(qs0, 200);
    assert!(qsv0["quota_profiles"].as_array().is_some_and(|a| !a.is_empty()));
    let mut qs_times = Vec::new();
    for _ in 0..10 {
        let (code, _, dt) = http_get_json(addr, "/api/quota/summary?window=5m").await;
        assert_eq!(code, 200);
        qs_times.push(dt);
    }
    let qs_p50 = p50_ms(&qs_times);
    eprintln!(
        "[api_latency_cache_test] /api/quota/summary?window=5m cold={:.2}ms warm_p50={:.2}ms",
        cold_qs.as_secs_f64() * 1000.0,
        qs_p50
    );
    assert!(
        qs_p50 < 15.0,
        "/api/quota/summary?window=5m warm p50 {qs_p50:.2}ms exceeded 15ms budget"
    );

    // Query parameter isolation: 1h window & bucket filter must not collide with cached 24h entry.
    let (c1h, v1h, _) = http_get_json(addr, "/api/usage/series?window=1h").await;
    assert_eq!(c1h, 200);
    assert_eq!(v1h["window"].as_str(), Some("1h"));
    assert!(
        v1h["usage_summary"]["requests"].as_u64().unwrap_or(0) < 400,
        "1h window must not collide with 24h cached entry"
    );

    let (cb, vb, _) =
        http_get_json(addr, "/api/usage/series?window=24h&bucket=primary:bucket-0").await;
    assert_eq!(cb, 200);
    assert_eq!(vb["quota_profiles"].as_array().map(Vec::len), Some(1));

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

    // Strict write freshness #2: appending a new usage_record immediately updates /api/usage/series!
    ingest_usage(
        &store,
        &caller,
        &[UsageEvent {
            event_id: "rec-fresh-401".into(),
            ts_ms: now,
            provenance: ObservationProvenance {
                source_kind: SourceKind::LiveTurn,
                source_id: "live".into(),
                precedence: SourceKind::LiveTurn.default_precedence(),
                agent_id: "worker-0".into(),
                ..Default::default()
            },
            target: ModelTargetRef {
                provider: "provider-a".into(),
                endpoint: "api-v1".into(),
                bucket_key: "primary:bucket-0".into(),
                model: "provider-a/model-0".into(),
                ..Default::default()
            },
            tokens: Some(TokenUsage {
                input_uncached: Some(500),
                output_visible: Some(200),
                ..Default::default()
            }),
            outcome: CallOutcome {
                http_attempts: 1,
                completed_turns: 1,
                requests_429_tracked: 1,
                ..Default::default()
            },
            ..Default::default()
        }],
    )
    .unwrap();
    let (hf_code, hf_val, _) = http_get_json(addr, "/api/usage/series?window=24h").await;
    assert_eq!(hf_code, 200);
    assert_eq!(
        hf_val["usage_summary"]["requests"].as_u64(),
        Some(401),
        "/api/usage/series returned stale cached snapshot after usage_record append!"
    );

    // Strict write freshness #3: appending another silent usage_record WITHOUT any Store event
    // (cur_seq == head_seq) still immediately invalidates /api/usage/series!
    ingest_usage(
        &store,
        &caller,
        &[UsageEvent {
            event_id: "rec-fresh-402".into(),
            ts_ms: now + 1,
            provenance: ObservationProvenance {
                source_kind: SourceKind::LiveTurn,
                source_id: "live".into(),
                precedence: SourceKind::LiveTurn.default_precedence(),
                agent_id: "worker-1".into(),
                ..Default::default()
            },
            target: ModelTargetRef {
                provider: "provider-a".into(),
                endpoint: "api-v1".into(),
                bucket_key: "primary:bucket-1".into(),
                model: "provider-a/model-1".into(),
                ..Default::default()
            },
            tokens: Some(TokenUsage {
                input_uncached: Some(600),
                output_visible: Some(250),
                ..Default::default()
            }),
            outcome: CallOutcome {
                http_attempts: 1,
                completed_turns: 1,
                requests_429_tracked: 1,
                ..Default::default()
            },
            ..Default::default()
        }],
    )
    .unwrap();
    let (hf2_code, hf2_val, _) = http_get_json(addr, "/api/usage/series?window=24h").await;
    assert_eq!(hf2_code, 200);
    assert_eq!(
        hf2_val["usage_summary"]["requests"].as_u64(),
        Some(402),
        "/api/usage/series returned stale cache after silent-only usage_record append!"
    );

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
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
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

    // Strict write freshness #1: POST /api/feedback immediately persists status=open
    // and updates counts & items (>500 nodes!).
    let (pc, pv, _) = http_req_json(
        addr,
        "POST",
        "/api/feedback",
        Some(&json!({ "title": "Post-500 fresh item", "body": "Fresh body" }).to_string()),
    )
    .await;
    assert_eq!(pc, 200);
    let new_id = pv["id"].as_str().unwrap().to_string();

    let (fc1, fv1, post_write_dt) = http_get_json(addr, "/api/feedback").await;
    assert_eq!(fc1, 200);
    assert_eq!(fv1["counts"]["open"], json!(303));
    assert_eq!(fv1["counts"]["triaged"], json!(0));
    assert_eq!(fv1["counts"]["total"], json!(501));
    assert_eq!(fv1["items"][0]["id"], json!(new_id));
    assert_eq!(fv1["items"][0]["status"], json!("open"));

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
    let budget_ms = p50_budget_ms();
    assert!(
        warm_p50 < budget_ms,
        "/api/feedback warm p50={warm_p50:.2}ms exceeded {budget_ms:.0}ms budget"
    );
    assert!(
        open_p50 < budget_ms,
        "/api/feedback?status=open p50={open_p50:.2}ms exceeded {budget_ms:.0}ms budget"
    );
    assert!(
        post_write_dt.as_secs_f64() * 1000.0 < budget_ms,
        "/api/feedback post-write latency={:.2}ms exceeded {budget_ms:.0}ms budget",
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
    ensure_usage_events_tables(&store).unwrap();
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
    ingest_usage(
        &store,
        &caller,
        &[UsageEvent {
            event_id: "u-seed-1".into(),
            ts_ms: now - 1_000,
            provenance: ObservationProvenance {
                source_kind: SourceKind::LiveTurn,
                source_id: "live".into(),
                precedence: SourceKind::LiveTurn.default_precedence(),
                agent_id: "worker-0".into(),
                ..Default::default()
            },
            target: ModelTargetRef {
                provider: "provider-a".into(),
                endpoint: "api-v1".into(),
                bucket_key: "primary:b0".into(),
                model: "provider-a/m0".into(),
                ..Default::default()
            },
            tokens: Some(TokenUsage {
                input_uncached: Some(200),
                output_visible: Some(50),
                ..Default::default()
            }),
            outcome: CallOutcome {
                http_attempts: 1,
                completed_turns: 1,
                requests_429_tracked: 1,
                ..Default::default()
            },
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
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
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
        v0["tags"].as_array().unwrap().iter().all(|t| t["name"].as_str() != Some("ui_tmux_state")),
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
    let budget_ms = p50_budget_ms();
    assert!(warm_p50 < budget_ms, "warm p50 {warm_p50:.2}ms exceeded {budget_ms:.0}ms budget");
    assert!(
        burst_p50 < budget_ms,
        "concurrent burst p50 {burst_p50:.2}ms exceeded {budget_ms:.0}ms budget"
    );
    assert!(
        fed_p50 < budget_ms,
        "?stores=all warm p50 {fed_p50:.2}ms exceeded {budget_ms:.0}ms budget"
    );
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

    // An observatory-relevant write (`quota_profiles` upsert) still invalidates immediately.
    impromptu_telemetry::ingest_quota(
        &store,
        &caller,
        &[impromptu_telemetry::QuotaProfile {
            bucket_key: "primary:b-fresh".into(),
            provider: "provider-a".into(),
            surface: "api-v1".into(),
            bucket_id: "b-fresh".into(),
            display_name: "Fresh Bucket".into(),
            sharing_scope: impromptu_telemetry::SharingScope::SharedPool,
            constraints: vec![impromptu_telemetry::QuotaConstraint::RollingBudget {
                id: "pool".into(),
                window_ms: 18_000_000,
                unit: "percent".into(),
                remaining_fraction: Some(0.9),
                remaining_units: None,
                limit_units: None,
                reset_at_ms: None,
                burn_pct_per_hr: None,
                eta_to_exhaust_ms: None,
                scopes_sharing_cap: vec![],
            }],
            updated_ms: now,
            ..Default::default()
        }],
        &[],
    )
    .unwrap();
    let (sc3, sv3, _) = http_get_json(addr, "/api/state").await;
    assert_eq!(sc3, 200);
    assert!(sv3["quota_profiles"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b["bucket_key"] == "primary:b-fresh"));
    assert!(obs_builds.load(Ordering::SeqCst) > builds_after_prime);

    drop(sse);
    srv.shutdown().await;
}

#[tokio::test]
async fn quota_summary_cold_post_invalidation_stays_under_15ms_with_heavy_models_meta() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("qs_cold_perf.db");
    let store = open_store_path(&db_path).unwrap();
    ensure_model_tables(&store).unwrap();
    ensure_usage_events_tables(&store).unwrap();

    let caller = human_caller();
    let now = epoch_now_ms();

    // Seed 50 models each carrying ~50 KB of `slot_telemetry` + `guardrail_bounds` (~2.5 MB total)
    // matching the :7700 `models.meta` profile.
    let heavy_series: Vec<Value> = (0..120)
        .map(|i| json!({ "ts_ms": now - (i as i64) * 60_000, "mine": 100.0 + i as f64, "pool": 500.0 }))
        .collect();
    let models: Vec<_> = (0..50)
        .map(|i| {
            model_from_json(&json!({
                "id": format!("provider-a/heavy-{i:02}"),
                "provider": "provider-a",
                "tier": "flagship",
                "display_name": format!("Heavy Model {i}"),
                "status": "live",
                "available": true,
                "bucket_id": format!("bucket-{}", i % 8),
                "surface": "api-v1",
                "meta": {
                    "bucket_key": format!("primary:bucket-{}", i % 8),
                    "slot_telemetry": { "series_7d": heavy_series, "pad": "x".repeat(32 * 1024) },
                    "guardrail_bounds": { "series_24h": heavy_series, "pad": "y".repeat(16 * 1024) },
                }
            }))
            .unwrap()
        })
        .collect();
    upsert_models_for_provider(&store, &caller, "provider-a", &models, now).unwrap();

    let slot_profiles: Vec<impromptu_telemetry::QuotaProfile> = (0..8)
        .map(|i| impromptu_telemetry::QuotaProfile {
            bucket_key: format!("primary:bucket-{i}"),
            provider: "provider-a".into(),
            surface: "api-v1".into(),
            bucket_id: format!("bucket-{i}"),
            display_name: format!("Bucket {i}"),
            pool_kind: impromptu_telemetry::QuotaPoolKind::Slot,
            sharing_scope: impromptu_telemetry::SharingScope::SharedPool,
            constraints: vec![impromptu_telemetry::QuotaConstraint::RollingBudget {
                id: "pool".into(),
                window_ms: 18_000_000,
                unit: "percent".into(),
                remaining_fraction: Some(0.85),
                remaining_units: None,
                limit_units: None,
                reset_at_ms: None,
                burn_pct_per_hr: None,
                eta_to_exhaust_ms: None,
                scopes_sharing_cap: vec![],
            }],
            updated_ms: now,
            ..Default::default()
        })
        .collect();
    impromptu_telemetry::ingest_quota(&store, &caller, &slot_profiles, &[]).unwrap();

    for i in 0..8 {
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(format!("agent:worker-{i}")),
                    tags: vec!["actor".into(), "agent".into(), "role:worker".into()],
                    body: serde_json::to_value(impromptu_swarm::ActorBody {
                        endpoints: vec![format!("proc://w{i}")],
                        spec: json!({ "role": "worker", "model": "provider-a/heavy-00" }),
                        meta: json!({ "model": "provider-a/heavy-00", "active_turn": i % 2 == 0 }),
                        heartbeat_ms: Some(now),
                    })
                    .unwrap(),
                    expected_version: None,
                },
            )
            .unwrap();
    }

    let mut cfg = ServerConfig::new(&db_path);
    cfg.bind = "127.0.0.1:0".into();
    cfg.hot_reload = false;
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // First cold call builds `models_projection` without hitting `/api/state` (so `cached_obs` is None).
    let (c0, v0, dt0) = http_get_json(addr, "/api/quota/summary?window=5m").await;
    assert_eq!(c0, 200);
    assert_eq!(v0["quota_profiles"].as_array().map(Vec::len), Some(8));

    // Invalidate ONLY `quota_profiles` (keeping `ObservatorySlot` cold / uncached) and measure cold
    // post-invalidation rebuild across 5 cycles — `models_projection` avoids re-parsing 2.5 MB.
    let mut cold_post_inval = Vec::with_capacity(5);
    for step in 0..5 {
        impromptu_telemetry::ingest_quota(
            &store,
            &caller,
            &[impromptu_telemetry::QuotaProfile {
                bucket_key: "primary:bucket-0".into(),
                provider: "provider-a".into(),
                surface: "api-v1".into(),
                bucket_id: "bucket-0".into(),
                display_name: "Bucket 0".into(),
                pool_kind: impromptu_telemetry::QuotaPoolKind::Slot,
                sharing_scope: impromptu_telemetry::SharingScope::SharedPool,
                constraints: vec![impromptu_telemetry::QuotaConstraint::RollingBudget {
                    id: "pool".into(),
                    window_ms: 18_000_000,
                    unit: "percent".into(),
                    remaining_fraction: Some(0.80 - (step as f64) * 0.05),
                    remaining_units: None,
                    limit_units: None,
                    reset_at_ms: None,
                    burn_pct_per_hr: None,
                    eta_to_exhaust_ms: None,
                    scopes_sharing_cap: vec![],
                }],
                updated_ms: now + (step as i64 + 1) * 1_000,
                ..Default::default()
            }],
            &[],
        )
        .unwrap();
        let (code, val, dt) = http_get_json(addr, "/api/quota/summary?window=5m").await;
        assert_eq!(code, 200);
        let b0 = val["quota_profiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["bucket_key"] == "primary:bucket-0")
            .unwrap();
        assert!(
            (b0["constraints"][0]["remaining_fraction"].as_f64().unwrap()
                - (0.80 - (step as f64) * 0.05))
            .abs()
                < 1e-6
        );
        cold_post_inval.push(dt);
    }
    let cold_p50 = p50_ms(&cold_post_inval);
    let cold_budget = if cfg!(debug_assertions) { 35.0 } else { 15.0 };
    eprintln!(
        "[api_latency_cache_test] /api/quota/summary cold_initial={:.2}ms cold_post_invalidation_p50={:.2}ms",
        dt0.as_secs_f64() * 1000.0,
        cold_p50
    );
    assert!(
        cold_p50 < cold_budget,
        "/api/quota/summary cold post-invalidation p50 {cold_p50:.2}ms exceeded {cold_budget:.0}ms budget"
    );

    srv.shutdown().await;
}

#[tokio::test]
async fn usage_summary_rollup_latency_task_events_and_retired_routes() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("usage_m3_perf.db");
    let store = open_store_path(&db_path).unwrap();
    ensure_usage_events_tables(&store).unwrap();

    let caller = human_caller();
    let now = epoch_now_ms();
    // Seed 1,000 events spread over 24h across two tasks & two models (rollup rows ~ 48).
    let mut batch = Vec::with_capacity(1000);
    for i in 0..1000 {
        let task = if i % 5 == 0 { Some("task-6490".to_string()) } else { Some("task-other".to_string()) };
        let model = if i % 2 == 0 { "provider-a:pro" } else { "provider-a:flash" };
        batch.push(UsageEvent {
            event_id: format!("perf-{i:04}"),
            ts_ms: now - ((i % 24) as i64) * 3_600_000,
            provenance: ObservationProvenance {
                source_kind: SourceKind::LiveTurn,
                source_id: "impromptu".into(),
                precedence: SourceKind::LiveTurn.default_precedence(),
                host: "local".into(),
                agent_id: format!("worker-{}", i % 4),
                task_id: task,
                ..Default::default()
            },
            target: ModelTargetRef {
                provider: "provider-a".into(),
                endpoint: "api-v1".into(),
                bucket_key: "primary:bucket-0".into(),
                model: model.into(),
                ..Default::default()
            },
            tokens: Some(TokenUsage {
                input_uncached: Some(1_000),
                cache_read: Some(500),
                output_visible: Some(200),
                ..Default::default()
            }),
            outcome: CallOutcome {
                http_attempts: 1,
                completed_turns: 1,
                requests_429_tracked: 1,
                latency_ms: Some(120 + (i % 50) as u64),
                ttft_ms: Some(45),
                ..Default::default()
            },
            ..Default::default()
        });
    }
    ingest_usage(&store, &caller, &batch).unwrap();

    let mut cfg = ServerConfig::new(&db_path);
    cfg.bind = "127.0.0.1:0".into();
    cfg.hot_reload = false;
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // 1. Cold & warm `/api/usage/summary?window=24h&group_by=model` (1m tier) & `window=7d` (1h tier)
    let (c_cold, v_cold, dt_cold) =
        http_get_json(addr, "/api/usage/summary?window=24h&group_by=model").await;
    assert_eq!(c_cold, 200);
    assert_eq!(v_cold["rollup_tier"], "1m");
    assert_eq!(v_cold["rows"].as_array().map(Vec::len), Some(2));
    let (c_7d, v_7d, _) =
        http_get_json(addr, "/api/usage/summary?window=7d&group_by=model").await;
    assert_eq!(c_7d, 200);
    assert_eq!(v_7d["rollup_tier"], "1h");
    let mut warm = Vec::with_capacity(5);
    for _ in 0..5 {
        let (c, _, dt) = http_get_json(addr, "/api/usage/summary?window=24h&group_by=model").await;
        assert_eq!(c, 200);
        warm.push(dt);
    }
    let warm_p50 = p50_ms(&warm);
    let warm_budget = if cfg!(debug_assertions) { 15.0 } else { 5.0 };
    assert!(warm_p50 < warm_budget, "/api/usage/summary warm p50 {warm_p50:.2}ms exceeded {warm_budget:.0}ms");
    let cold_budget = if cfg!(debug_assertions) { 500.0 } else { 50.0 };
    assert!(
        dt_cold.as_secs_f64() * 1000.0 < cold_budget,
        "/api/usage/summary cold {:.2}ms exceeded {cold_budget:.0}ms",
        dt_cold.as_secs_f64() * 1000.0
    );

    // 2. `/api/usage/events?task_id=task-6490` uses indexed (task_id, ts_ms) lookup.
    let (c_ev, v_ev, _) = http_get_json(addr, "/api/usage/events?task_id=task-6490&limit=500").await;
    assert_eq!(c_ev, 200);
    assert_eq!(v_ev["count"], 200);
    assert!(v_ev["events"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["provenance"]["task_id"] == "task-6490"));

    // 3. Retired M3 routes return 404; canonical `/api/models/catalog` returns 200.
    for retired in ["/api/models", "/api/quota/history", "/api/usage/history"] {
        let (code, _, _) = http_get_json(addr, retired).await;
        assert_eq!(code, 404, "retired route {retired} must return 404");
    }
    let (c_cat, v_cat, _) = http_get_json(addr, "/api/models/catalog").await;
    assert_eq!(c_cat, 200, "GET /api/models/catalog must return 200");
    assert!(v_cat["models"].is_array(), "catalog missing models array: {v_cat}");
    assert_ne!(v_cat.get("warming").and_then(Value::as_bool), Some(true));

    srv.shutdown().await;
}
