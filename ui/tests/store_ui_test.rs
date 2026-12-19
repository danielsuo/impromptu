//! Non-browser HTTP, SSE, Store, CLI, and security boundary tests for `impromptu_ui` (`ui:ui_test`).

use impromptu_host::ContextTurnExt;
#[path = "store_common.rs"]
mod store_common;
pub(crate) use store_common::common;

use impromptu_ui::{ServerConfig, UiModelCatalog};
mod conversation_test;
mod observatory_api_test;
mod tags_test;
mod trace_delta_test;
mod windows_multistore_test;

use common::*;
use impromptu_store::Handle;
use impromptu_tape::{traces_db_path_for_store, TraceDb};

#[tokio::test]
async fn store_nodes_events_liveness_and_workers() {
    let u = Ui::start_cfg("store_all.db", |mut c| {
        c.stale_after_secs = 1;
        c.poll_ms = 15;
        c
    })
    .await;
    upsert_agent(&u.store, "worker1", "worker", None, None, None);
    upsert_agent(&u.store, "lead", "lead", Some("node-1"), Some(json!({"model": "model-pro-4"})), None);
    let mut sse = SseConn::ready(u.addr).await.unwrap();

    mj(
        &u.req("GET", "/api/state", None, 200).await,
        r#"{"swarm_online":true,"live_agents":2,"stale_after_secs":1,"agents":[{"online":true,"stale":false}]}"#,
    );
    u.pm(
        "/api/node",
        r#"{"id":"task-1","kind":"task","body":{"title":"Build UI","detail":"secret-body-text"},"edges":["agent:worker1"]}"#,
        201,
        r#"{"ok":true,"node":{"id":"task-1","body":{"title":"Build UI"}}}"#,
    )
    .await;
    sse.until(
        2,
        |b| b.contains("event: store_event") && b.contains("node.put") && b.contains("Build UI"),
        "node.put sse",
    )
    .await;
    assert!(!u
        .store
        .events_since(0, None)
        .unwrap()
        .iter()
        .any(|e| e.kind == "node.put" && e.payload.get("body").is_some()));
    u.pm(
        "/api/nodes/task-1/reply",
        r#"{"message":"Follow-up","target":"role:chat"}"#,
        201,
        r#"{"event":{"kind":"steer","target":"chat"}}"#,
    )
    .await;
    u.req("POST", "/api/nodes/task-1/reply", Some(r#"{"message":"Done","resolve":true}"#), 201)
        .await;
    let st_v = u.req("GET", "/api/state", None, 200).await;
    assert!(!st_v["edges"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["src"] == "task-1" && e["dst"] == "role:chat"));

    let mut cur = st_v["nodes"].as_array().unwrap().iter().find(|n| n["id"] == "task-1").unwrap()
        ["version"]
        .as_u64()
        .unwrap();
    u.req(
        "POST",
        "/api/node",
        Some(&format!(
            r#"{{"id":"task-1","kind":"task","body":{{"title":"X"}},"expected_version":{}}}"#,
            cur + 9
        )),
        409,
    )
    .await;
    cur = u.req("POST", "/api/node", Some(&format!(r#"{{"id":"task-1","kind":"task","body":{{"title":"Updated"}},"expected_version":{cur}}}"#)), 200).await["node"]["version"].as_u64().unwrap();
    u.req("DELETE", &format!("/api/nodes/task-1?expected_version={}", cur + 9), None, 409).await;
    u.req("DELETE", &format!("/api/nodes/task-1?expected_version={cur}"), None, 200).await;

    u.pm("/api/edge", r#"{"src":"node:a","dst":"agent:worker1"}"#, 201, r#"{"ok":true}"#).await;
    u.req("DELETE", "/api/edge", Some(r#"{"src":"node:a","dst":"agent:worker1"}"#), 200).await;
    u.pm(
        "/api/steer",
        r#"{"target":"lead","message":"Ping"}"#,
        200,
        r#"{"ok":true,"event":{"kind":"steer","target":"lead"}}"#,
    )
    .await;
    u.req(
        "POST",
        "/api/event",
        Some(r#"{"kind":"custom.ping","target":"*","payload":{"msg":"hi"}}"#),
        202,
    )
    .await;
    sse.until(2, |b| b.contains("event: store_event") && b.contains("custom.ping"), "store_event")
        .await;

    u.chk(r#"GET /api/workers -> 405 ;; POST /api/workers {"principal":"../bad"} -> 400 ;; POST /api/workers {"role":"bad role"} -> 400"#).await;
    let r_ev = u.http("POST", "/api/workers", &[("Origin", "https://evil.example")], Some("{}"));
    assert_eq!(r_ev.await.status, 403);
    u.pm("/api/workers", "{}", 202, r#"{"ok":true,"principal":"worker2","role":"worker","event":{"kind":"agent.spawn","target":"supervisor:lead","payload":{"keep_alive":true,"tags":["user_created","standing"]}}}"#).await;
    let wf = r#"{"principal":"worker_fast","role":"worker","model":"fast/m"}"#;
    u.pm(
        "/api/workers",
        wf,
        202,
        r#"{"principal":"worker_fast","event":{"payload":{"model":"fast/m","keep_alive":true}}}"#,
    )
    .await;
    u.pm(
        "/api/workers",
        r#"{"principal":"rev_user","role":"reviewer"}"#,
        202,
        r#"{"principal":"rev_user","role":"reviewer","event":{"payload":{"keep_alive":true,"tags":["user_created","standing"]}}}"#,
    )
    .await;
    u.pm(
        "/api/workers",
        r#"{"principal":"sup_managed","role":"worker","keep_alive":false}"#,
        202,
        r#"{"principal":"sup_managed","event":{"payload":{"keep_alive":false}}}"#,
    )
    .await;

    let huge = format!(r#"{{"kind":"note","body":{{"text":"{}"}}}}"#, "a".repeat(1_100_000));
    let orig = format!("http://127.0.0.1:{}", u.addr.port());
    assert_eq!(u.http("POST", "/api/node", &[("Origin", &orig)], Some(&huge)).await.status, 413);
    u.chk(
        "GET /api/node -> 405 ;; DELETE /api/nodes/missing -> 404 ;; DELETE /api/edge?src=x -> 400",
    )
    .await;

    tokio::time::sleep(Duration::from_millis(2100)).await;
    let st_off = u.req("GET", "/api/state", None, 200).await;
    mj(
        &st_off,
        r#"{"swarm_online":false,"live_agents":0,"agents":[{"online":false,"stale":true}]}"#,
    );
    u.end().await;
}

#[tokio::test]
async fn models_agent_controls_trajectory_and_store_switch() {
    let u_empty = Ui::start_cfg("empty_models.db", |mut c| {
        c.poll_ms = 15;
        c
    })
    .await;
    upsert_agent(&u_empty.store, "w0", "worker", None, None, None);
    let gm0 = u_empty.req("GET", "/api/models", None, 200).await;
    mj(&gm0, r#"{"models": [], "default_model": null}"#);
    assert!(gm0["quota_buckets"].is_array());
    u_empty.chk(r#"POST /api/agents/w0/model {"model":"default"} -> 400"#).await;
    u_empty
        .pm(
            "/api/agents/w0/model",
            r#"{"model":"custom-oss-m"}"#,
            200,
            r#"{"ok":true,"model":"custom-oss-m"}"#,
        )
        .await;
    u_empty.end().await;

    let now = epoch_ms();
    let u = Ui::start_cfg("ctrl.db", move |mut c| {
        c.poll_ms = 15;
        with_tape_plugin(c.with_model_catalog(move |_, _| {
            Ok(UiModelCatalog {
                models: vec![
                    json!({"id":"model:test-pro","slug":"test-pro","backend":"openrouter","display_name":"test-pro","quota_pct":75.0,"status":"live","updated_at":now,"no_limit":false,"capacity":1000,"remaining_units_est":750,"cost_weights":{"uncached_in":1.0,"cache_write":1.25,"cache_read":0.1,"output_thinking":4.0}}),
                    json!({"id":"model:test-free","slug":"test-free","backend":"local","display_name":"test-free","status":"live","updated_at":now,"no_limit":true}),
                ],
                default_model: Some("test-free".into()),
            })
        }))
    })
    .await;
    upsert_agent(&u.store, "worker1", "worker", Some("t1"), Some(json!({"model": "m0"})), None);
    put_node(&u.store, "lead", "t1", json!({"title": "Work", "status": "in_progress"}));
    let st = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(st["models"].as_array().unwrap().len(), 2);
    assert_eq!(st["default_model"], "test-free");
    let gm = u.req("GET", "/api/models", None, 200).await;
    assert_eq!(gm["models"].as_array().unwrap().len(), 2);
    assert_eq!(gm["default_model"], "test-free");
    let f4 = st["models"].as_array().unwrap().iter().find(|m| m["slug"] == "test-pro").unwrap();
    mj(f4, r#"{"remaining_units_est":750,"cost_weights":{"uncached_in":1.0}}"#);

    let rf = r#"{"ok":true,"event":{"kind":"models.refresh","target":"*"}}"#;
    u.pm("/api/models/refresh", "{}", 202, rf).await;
    let seq_before_model = u.store.head_seq().unwrap();
    let mr = u.pm("/api/agents/worker1/model", r#"{"model":"test-pro"}"#, 200, r#"{"ok":true,"principal":"worker1","action":"model","model":"test-pro","agent":{"spec":{"model":"test-pro"}}}"#).await;
    assert!(mr.get("event").is_none());
    assert_eq!(u.store.head_seq().unwrap(), seq_before_model + 1);
    assert!(u.store.events_since(0, None).unwrap().iter().all(|e| e.kind != "model.set"));
    u.pm(
        "/api/agents/worker1/model",
        r#"{"model":"default"}"#,
        200,
        r#"{"ok":true,"model":"test-free"}"#,
    )
    .await;
    u.chk(r#"POST /api/agents/worker1/model {"model":"unknown-m"} -> 400"#).await;
    u.pm(
        "/api/agents/worker1/stop",
        "{}",
        202,
        r#"{"event":{"kind":"agent.stop","target":"supervisor:role:lead"}}"#,
    )
    .await;
    u.pm(
        "/api/agents/worker1/start",
        "{}",
        202,
        r#"{"event":{"kind":"agent.start","target":"supervisor:role:lead"}}"#,
    )
    .await;
    u.chk(r#"POST /api/agents/worker1/model {"model":""} -> 400 ;; POST /api/agents/bad:id/stop {} -> 400 ;; POST /api/agents/missing/stop {} -> 404"#).await;
    u.pm(
        "/api/agents/worker1/delete",
        "{}",
        200,
        r#"{"event":{"kind":"agent.delete","target":"supervisor:role:lead"}}"#,
    )
    .await;

    let tdb = TraceDb::open(traces_db_path_for_store(&u.db)).unwrap();
    tdb.append("worker1", 1, 0, "turn.start", json!({"prompt": "hi"})).unwrap();
    let mut traj = SseConn::connect(u.addr, "/api/agents/worker1/trajectory").await.unwrap();
    traj.until(2, |b| b.contains("event: trace") && b.contains("turn.start"), "init").await;
    tdb.append("worker1", 2, 0, "turn.end", json!({"ok": true})).unwrap();
    traj.until(2, |b| b.contains("turn.end"), "live").await;
    drop(traj);
    drop(tdb);
    assert_eq!(
        u.http("GET", "/api/agents/worker1/trajectory?since=bad", &[], None).await.status,
        400
    );
    u.end().await;

    let u2 = Ui::start_cfg("sw1.db", |mut c| {
        c.poll_ms = 15;
        c
    })
    .await;
    upsert_agent(&u2.store, "orig-worker", "worker", None, None, None);
    let (_d2, db2, s2) = open_store("other.db");
    upsert_agent(&s2, "alt-worker", "worker", None, None, None);
    let mut sse = SseConn::ready(u2.addr).await.unwrap();
    let sw_b = json!({"path": db2.display().to_string()}).to_string();
    u2.pm("/api/store", &sw_b, 200, r#"{"ok":true}"#).await;
    sse.until(2, |b| b.contains("event: store_changed"), "store_changed").await;
    drop(sse);
    assert_eq!(u2.req("GET", "/api/state", None, 200).await["agents"][0]["id"], "alt-worker");
    u2.req("POST", "/api/store", Some(r#"{"path":"/nonexistent/nope.db"}"#), 404).await;
    let _ = Handle::Agent("x".into());
    u2.end().await;
}

#[tokio::test]
async fn builtin_tape_plugin_serves_chat_trajectory_and_live_updates() {
    let u = Ui::start_cfg("builtin_tape.db", |mut c| {
        c.poll_ms = 20;
        common::with_builtin_tape_plugin(c)
    })
    .await;

    let tdb = TraceDb::open(traces_db_path_for_store(&u.db)).unwrap();
    tdb.append("chat", 1, 0, "turn.start", json!({"prompt": "hello chat"})).unwrap();

    let mut traj = SseConn::connect(u.addr, "/api/agents/chat/trajectory").await.unwrap();
    traj.until(3, |b| b.contains("event: trace") && b.contains("hello chat"), "builtin-init")
        .await;

    tdb.append("chat", 1, 1, "turn.done", json!({"ok": true})).unwrap();
    traj.until(3, |b| b.contains("turn.done"), "builtin-live").await;
    drop(traj);
    drop(tdb);

    let plugins = u.req("GET", "/api/plugins", None, 200).await;
    let tape = plugins["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "tape")
        .expect("tape plugin row present");
    assert_eq!(tape["source"], "builtin");
    assert_eq!(tape["runtime"]["state"], "running");

    u.end().await;
}

#[tokio::test]
async fn ui_plugin_registers_source_populates_addr_and_shuts_down_on_cancel() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("plugin_ui.db");
    let _ = impromptu_store::open_store_path(&db).unwrap();
    assert_eq!(impromptu_ui::Ui::with_store(&db).config.store_path, db);

    let mut ucfg = ServerConfig::new(&db);
    ucfg.port = 0;
    let ui = impromptu_ui::Ui::new(ucfg);
    assert!(ui.addr().is_none() && ui.url().is_none());

    let mut ctx = impromptu_core::Context::default();
    let (bg, srv) =
        impromptu_ui::Ui::wire(Some(ui.clone()), true, None, None, Some(&db), true, &mut ctx)
            .await
            .unwrap();
    assert!(bg && srv.is_none());
    assert!(ctx.plugin_state_get("skills.bundled").is_some());
    let cancel = ctx.cancel.clone();
    let handle = tokio::spawn(async move { ctx.run().await.map(|_| ()) });

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    let addr = loop {
        if let Some(addr) = ui.addr() {
            break addr;
        }
        assert!(tokio::time::Instant::now() < deadline, "Ui plugin did not bind in time");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    assert_eq!(ui.url().as_deref(), Some(format!("http://{addr}").as_str()));

    let index = raw_http(addr, "GET", "/", &[], None).await;
    assert_eq!(index.status, 200);
    assert!(index.body().to_ascii_lowercase().contains("<!doctype html>"));

    let state = raw_http(addr, "GET", "/api/state", &[], None).await;
    assert_eq!(state.status, 200);
    let body: Value = serde_json::from_str(state.body()).unwrap();
    assert!(body["agents"].is_array());

    cancel.cancel();
    let res = tokio::time::timeout(std::time::Duration::from_secs(3), handle)
        .await
        .expect("Ui plugin did not exit cleanly after cancel")
        .unwrap();
    assert_eq!(res, Err("cancelled".into()));
}

#[tokio::test]
async fn new_prompt_node_without_edges_routes_open_and_wakes_agent() {
    use impromptu_store::{Caller, StoreWatchFilter, StoreWatcher, StoreWatcherConfig};
    let u = Ui::start_cfg("new_node_route.db", |mut c| {
        c.poll_ms = 15;
        c
    })
    .await;
    upsert_agent(&u.store, "lead", "lead", None, None, None);
    upsert_agent(&u.store, "worker1", "worker", None, None, None);

    // Wire a real StoreWatcher for `lead` (default role:lead watcher) to prove wakeup.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let mut ctx = impromptu_core::Context::default();
    ctx.on("capture", ["store.event"], move |inp, _| {
        let tx = tx.clone();
        async move {
            let _ = tx.send(inp.event.payload["text"].as_str().unwrap_or("").to_string());
            Ok(impromptu_core::Output::default())
        }
    });
    let lead_w = StoreWatcher::new(
        u.store.clone(),
        StoreWatcherConfig {
            caller: Caller::new("lead"),
            filter: StoreWatchFilter {
                targets: vec!["lead".into(), "role:lead".into()],
                ..Default::default()
            },
            since_seq: Some(u.store.head_seq().unwrap()),
            ..Default::default()
        },
    );
    lead_w.register_source(&mut ctx);
    let cancel = ctx.cancel.clone();
    let _task = tokio::spawn(async move { ctx.run().await });

    // Create a brand-new prompt node with `edges: []` (exact payload sent by unrouted UI composer).
    let created = u
        .req("POST", "/api/node", Some(r#"{"body":{"prompt":"Is this working"},"edges":[]}"#), 201)
        .await;
    let nid = created["node"]["id"].as_str().unwrap().to_string();
    let edges = created["edges"].as_array().unwrap();
    assert!(
        edges.iter().any(|e| e["src"] == nid && e["dst"] == "role:lead"),
        "expected default actor edge role:lead on new UI node, got edges={edges:?}"
    );
    let woke = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .expect("lead StoreWatcher did not wake up for new UI node")
        .unwrap();
    assert!(woke.contains(&nid) && woke.contains("role:lead"), "unexpected wake text: {woke}");

    // Explicitly resolved nodes stay edge-free.
    let done = u
        .req(
            "POST",
            "/api/node",
            Some(r#"{"body":{"title":"Done note","status":"resolved"},"edges":[]}"#),
            201,
        )
        .await;
    assert!(done["edges"].as_array().unwrap().is_empty());

    cancel.cancel();
    u.end().await;
}

#[tokio::test]
async fn models_orm_serves_state_cooldown_and_legacy_json_migration() {
    use impromptu_models::{
        ensure_model_tables, model_from_json, record_model_status, upsert_models_for_provider,
        Model,
    };
    use impromptu_store::Caller;

    let now = epoch_ms();
    let u = Ui::start_seeded(
        "models_orm.db",
        |s, db| {
            upsert_agent(s, "w1", "worker", None, None, None);
            put_node(s, "lead", "model:legacy", json!({"slug": "legacy"}));
            // Legacy `models.json` next to `store.db` is imported once when `models` table is empty.
            let legacy_json = db.parent().unwrap().join("models.json");
            std::fs::write(
                &legacy_json,
                serde_json::to_vec(&json!({
                    "models": [
                        {"id": "model:legacy-free", "slug": "legacy-free", "backend": "local", "status": "live", "no_limit": true, "bucket_id": "internal", "metering": "NO_LIMIT", "updated_at": now}
                    ]
                }))
                .unwrap(),
            )
            .unwrap();
        },
        |mut c| {
            c.poll_ms = 15;
            c
        },
    )
    .await;
    // Startup migration cleans up legacy `model:*` nodes immediately on server open.
    assert!(u.store.node_get("model:legacy").unwrap().is_none());
    let legacy_json = u.db.parent().unwrap().join("models.json");

    let st0 = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(st0["default_model"], "legacy-free");
    assert_eq!(st0["models"][0]["id"], "legacy-free");
    assert!(!legacy_json.exists() && u.db.parent().unwrap().join("models.json.migrated").is_file());
    assert!(u.store.table_get::<Model>("legacy-free").unwrap().is_some());

    // `GET /api/state` must remain read-only (not run legacy node deletes on poll).
    put_node(&u.store, "lead", "model:after-start", json!({"slug": "after"}));
    let _ = u.req("GET", "/api/state", None, 200).await;
    assert!(u.store.node_get("model:after-start").unwrap().is_some());

    // Direct Store ORM upsert + cooldown + last_error surfaces cleanly on `/api/models`.
    ensure_model_tables(&u.store).unwrap();
    let paid = model_from_json(&json!({
        "id": "paid-1",
        "backend": "openrouter",
        "display_name": "Paid 1",
        "status": "live",
        "quota_pct": 80.0,
        "capacity": 1000,
        "cost_weights": {"uncached_in": 1.0}
    }))
    .unwrap();
    let actor = Caller::new("models");
    upsert_models_for_provider(&u.store, &actor, "openrouter", &[paid], now).unwrap();
    record_model_status(
        &u.store,
        &actor,
        "paid-1",
        false,
        Some(now + 120_000),
        Some("429 rate limited"),
    )
    .unwrap();

    let gm = u.req("GET", "/api/models", None, 200).await;
    let p_row = gm["models"].as_array().unwrap().iter().find(|m| m["id"] == "paid-1").unwrap();
    assert_eq!(p_row["available"], false);
    assert_eq!(p_row["status"], "429_exhausted");
    assert_eq!(p_row["last_error"], "429 rate limited");
    assert!(p_row["cooldown_until"].as_i64().unwrap() > now);
    u.end().await;
}

#[tokio::test]
async fn single_agent_state_and_legacy_agent_node_cleanup() {
    let u = Ui::start_seeded(
        "agents_n1.db",
        |s, _| {
            upsert_agent(s, "solo", "lead", Some("task-1"), Some(json!({"model": "fast/m"})), None);
        },
        |mut c| {
            c.poll_ms = 15;
            c
        },
    )
    .await;
    let solo_node = u.store.node_get("agent:solo").unwrap().expect("actor node");
    assert!(solo_node.has_tag("actor") && solo_node.has_tag("agent"));
    let st = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(st["live_agents"], 1);
    assert_eq!(st["agents"].as_array().unwrap().len(), 1);
    assert_eq!(st["agents"][0]["id"], "solo");
    u.end().await;
}

#[tokio::test]
async fn create_worker_offline_returns_503_and_online_forwards_store_id() {
    // 1. Offline store (0/0 live, and also with only an offline agent): returns 503 and emits zero
    //    phantom events.
    let (_tmp_b, db_b, store_b) = open_store("online_b.db");
    let u = Ui::start_cfg("offline_default.db", |mut c| {
        c.poll_ms = 15;
        c.with_store("store_b", &db_b)
    })
    .await;
    let orig = format!("http://127.0.0.1:{}", u.addr.port());
    let resp = u.http("POST", "/api/workers", &[("Origin", &orig)], Some("{}")).await;
    let body: Value = serde_json::from_slice(&resp.bytes).unwrap();
    assert_eq!(resp.status, 503, "expected 503 when root imp offline: {body}");
    assert_eq!(body["ok"], false);
    assert!(body["error"].as_str().unwrap().contains("imp --ui spawn --keep-alive"));
    let st_off = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(st_off["swarm_online"], false);
    assert_eq!(st_off["events"].as_array().unwrap().len(), 0);

    // Offline agent row (offline=true) still counts as 0 live -> 503.
    upsert_agent(&u.store, "dead_w", "worker", None, None, None);
    impromptu_swarm::mark_actor_offline(&u.store, "dead_w");
    let resp_stale = u.http("POST", "/api/workers", &[("Origin", &orig)], Some("{}")).await;
    assert_eq!(resp_stale.status, 503);
    // Offline agent action falls back to `supervisor:role:lead` when no live lead/root exists.
    u.pm(
        "/api/agents/dead_w/start",
        "{}",
        202,
        r#"{"event":{"kind":"agent.start","target":"supervisor:role:lead"}}"#,
    )
    .await;

    // 2. Online store_b (with live b_lead): store_id forwarding emits agent.spawn in store_b
    //    ONLY.
    upsert_agent(&store_b, "b_lead", "lead", None, None, None);
    u.pm(
        "/api/workers",
        r#"{"role":"reviewer","model":"fast/m","store_id":"store_b"}"#,
        202,
        r#"{"ok":true,"store_id":"store_b","principal":"worker1","role":"reviewer","event":{"kind":"agent.spawn","target":"supervisor:b_lead","payload":{"principal":"worker1","role":"reviewer","model":"fast/m"}}}"#,
    )
    .await;
    u.pm(
        "/api/workers",
        r#"{"store_id":"store_b"}"#,
        202,
        r#"{"ok":true,"store_id":"store_b","principal":"worker2","role":"worker"}"#,
    )
    .await;
    let st_def_after = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(
        st_def_after["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "agent.spawn")
            .count(),
        0
    );
    let st_b = u.req("GET", "/api/state?stores=store_b", None, 200).await;
    assert_eq!(st_b["swarm_online"], true);
    assert_eq!(
        st_b["events"].as_array().unwrap().iter().filter(|e| e["kind"] == "agent.spawn").count(),
        2
    );
    u.end().await;
}

#[tokio::test]
async fn agent_parent_routing_and_lineage_json() {
    let u = Ui::start_cfg("lineage_routing.db", |mut c| {
        c.poll_ms = 15;
        c
    })
    .await;
    upsert_agent(&u.store, "lead", "lead", None, None, Some(json!({"depth": 0})));
    upsert_agent(
        &u.store,
        "sub_lead",
        "lead",
        None,
        None,
        Some(json!({"parent_agent_id": "lead", "depth": 1})),
    );
    upsert_agent(
        &u.store,
        "child_w",
        "worker",
        None,
        None,
        Some(json!({"parent_agent_id": "sub_lead", "depth": 2})),
    );

    let st = u.req("GET", "/api/state", None, 200).await;
    let cw = st["agents"].as_array().unwrap().iter().find(|a| a["id"] == "child_w").unwrap();
    assert_eq!(cw["parent_agent_id"], "sub_lead");
    assert_eq!(cw["depth"], 2);
    assert_eq!(cw["meta"]["parent_agent_id"], "sub_lead");

    u.pm(
        "/api/workers",
        "{}",
        202,
        r#"{"ok":true,"event":{"kind":"agent.spawn","target":"supervisor:lead"}}"#,
    )
    .await;
    u.pm(
        "/api/agents/child_w/stop",
        "{}",
        202,
        r#"{"event":{"kind":"agent.stop","target":"supervisor:sub_lead"}}"#,
    )
    .await;
    u.pm(
        "/api/agents/child_w/start",
        "{}",
        202,
        r#"{"event":{"kind":"agent.start","target":"supervisor:sub_lead"}}"#,
    )
    .await;
    // When parent sub_lead goes offline, actions on child_w fall back to live lead.
    impromptu_swarm::mark_actor_offline(&u.store, "sub_lead");
    u.pm(
        "/api/agents/child_w/stop",
        "{}",
        202,
        r#"{"event":{"kind":"agent.stop","target":"supervisor:lead"}}"#,
    )
    .await;
    u.pm(
        "/api/agents/child_w/delete",
        "{}",
        200,
        r#"{"deleted":true,"event":{"kind":"agent.delete","target":"supervisor:lead"}}"#,
    )
    .await;
    u.end().await;
}

#[tokio::test]
async fn ui_construct_routes_uri_and_memory_store_targets_without_sqlite_fallback() {
    use impromptu_core::{Context, Input};
    use impromptu_store::{RpcStoreOpener, StoreOpener as _, StoreTarget};
    use impromptu_ui::{ServerConfig, Ui, UI_CONSTRUCT_TOOL_NAME};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use tempfile::tempdir;

    let mk_ctx = || Context::with_model(Arc::new(agent_test_common::MockModel::scripted(Vec::new())));

    // 1. Preopened store mounted under a custom `<scheme>://...` URI is reused by `ui_construct`
    //    (attached_store path) without touching local SQLite and without consuming `preopened`
    //    from `start_server`.
    let tmp = tempdir().unwrap();
    let backing_db = tmp.path().join("backing.db");
    let opener = Arc::new(RpcStoreOpener::default());
    let backing_store = opener.open(&StoreTarget::Sqlite(backing_db)).unwrap();
    let uri_path = PathBuf::from("customdb:///projects/p/instances/i/databases/d");
    let mut cfg = ServerConfig::new(uri_path.clone()).with_preopened_store(
        backing_store.clone(),
        uri_path.clone(),
        Arc::clone(&opener),
    );
    cfg.port = 0;

    let mut ctx = mk_ctx();
    let (source_registered, handle) = Ui::wire(
        Some(Ui::new(cfg).with_auto_start(true)),
        true,
        None,
        Some(uri_path.as_path()),
        Some(uri_path.as_path()),
        false,
        &mut ctx,
    )
    .await
    .expect("Ui::wire with preopened URI store succeeds");
    assert!(!source_registered);
    let handle = handle.expect("ServerHandle returned");

    assert!(
        ctx.turn_state().tool_specs.iter().any(|t| t["name"] == UI_CONSTRUCT_TOOL_NAME),
        "ui_construct tool must register against preopened <scheme>://... store"
    );
    let tool = ctx
        .funcs
        .iter()
        .find(|f| f.name == UI_CONSTRUCT_TOOL_NAME)
        .expect("ui_construct func registered");
    let out = tool
        .invoke(
            Input::new(UI_CONSTRUCT_TOOL_NAME, impromptu_core::Event::new("tool", json!({
                    "stage": "shell",
                    "title": "URI Construction Test",
                    "status_text": "Constructing shell",
                })), 0),
            ctx.state_fn(),
        )
        .await
        .expect("ui_construct call against preopened URI store");
    let call_res: Value = serde_json::from_str(out.as_text().unwrap_or(""))
        .expect("ui_construct output text is valid JSON");
    assert_eq!(call_res["ok"], json!(true), "unexpected ui_construct reply: {call_res}");
    let node_id = call_res["session_id"].as_str().expect("session_id in ui_construct reply");
    let stored = backing_store
        .node_get(node_id)
        .expect("node_get")
        .expect("ui_construction node persisted directly into preopened store");
    assert!(stored.has_tag("ui_construction"));
    assert_eq!(stored.body["title"], json!("URI Construction Test"));
    // Verify `start_server` also booted cleanly using the same preopened store (not consumed by peek).
    let health = raw_http(handle.addr(), "GET", "/healthz", &[], None).await;
    assert_eq!(
        health.status,
        200,
        "UI server started with preopened URI store: {:?}",
        health.body()
    );
    handle.shutdown().await;

    // 1b. Preset-only (`attached_store.is_none()`) branch also reuses preopened URI store without SQLite fallback.
    let mut cfg_preset = ServerConfig::new(uri_path.clone()).with_preopened_store(
        backing_store.clone(),
        uri_path.clone(),
        Arc::clone(&opener),
    );
    cfg_preset.port = 0;
    let mut ctx_preset = mk_ctx();
    let (preset_source, preset_handle) = Ui::wire(
        Some(Ui::new(cfg_preset).with_auto_start(true)),
        true,
        None,
        None,
        None,
        false,
        &mut ctx_preset,
    )
    .await
    .expect("Ui::wire preset-only with preopened URI store succeeds");
    assert!(!preset_source);
    let preset_handle = preset_handle.expect("ServerHandle returned for preset-only URI store");
    assert!(
        ctx_preset.turn_state().tool_specs.iter().any(|t| t["name"] == UI_CONSTRUCT_TOOL_NAME),
        "preset-only branch must register ui_construct via preopened URI store"
    );
    preset_handle.shutdown().await;

    // 2. `memory` store target (with no preopened store) routes via `StoreTarget::Memory`,
    //    registering `ui_construct` without creating a literal `./memory` SQLite file on disk.
    let mut ctx_mem = mk_ctx();
    let (mem_enabled, mem_handle) = Ui::wire(
        None,
        false,
        None,
        Some(Path::new("memory")),
        Some(Path::new("memory")),
        false,
        &mut ctx_mem,
    )
    .await
    .expect("Ui::wire with memory store succeeds");
    assert!(!mem_enabled);
    assert!(mem_handle.is_none());
    assert!(
        ctx_mem.turn_state().tool_specs.iter().any(|t| t["name"] == UI_CONSTRUCT_TOOL_NAME),
        "ui_construct must register for `memory` StoreTarget"
    );
    assert!(
        !Path::new("memory").exists(),
        "routing `memory` through StoreTarget must never create a local ./memory SQLite file"
    );

    // 3. Unregistered `<scheme>://...` URI (no preopened store, no plugin configured)
    //    fails cleanly without creating any stray SQLite file on disk.
    let stray_dir = tempdir().unwrap();
    let bogus_uri_str = "bogusdb:///projects/p/instances/i/databases/d";
    let bogus_uri = PathBuf::from(bogus_uri_str);
    let mut ctx_bogus = mk_ctx();
    let empty_cfg = stray_dir.path().join("empty.toml");
    std::fs::write(&empty_cfg, "").unwrap();
    ctx_bogus.set_trusted("config_path", json!(empty_cfg.to_string_lossy()));
    let (bogus_enabled, bogus_handle) = Ui::wire(
        None,
        false,
        None,
        Some(bogus_uri.as_path()),
        Some(bogus_uri.as_path()),
        false,
        &mut ctx_bogus,
    )
    .await
    .expect("Ui::wire fails softly when unregistered URI has no plugin");
    assert!(!bogus_enabled);
    assert!(bogus_handle.is_none());
    assert!(
        !ctx_bogus.turn_state().tool_specs.iter().any(|t| t["name"] == UI_CONSTRUCT_TOOL_NAME),
        "unregistered URI scheme must not silently fall back to SQLite"
    );
    assert!(
        !Path::new("bogusdb:").exists() && !bogus_uri.exists(),
        "unregistered URI must never create a stray SQLite file on disk"
    );
}

#[tokio::test]
async fn ui_roster_hides_retired_ephemeral_workers_and_preserves_standing_paged_out_and_history() {
    use impromptu_store::Caller;
    use impromptu_swarm::{actor_upsert_host_spawn, ActorUpsertReq};

    let u = Ui::start_cfg("roster_ephemeral.db", |mut c| {
        c.stale_after_secs = 120;
        c.poll_ms = 20;
        c
    })
    .await;

    // 1. Standing agents WITHOUT explicit `standing` tag (matching live :7700 rows: `@chat` and
    //    `@reviewer` with `keep_alive: false`, `@lead` omitting `keep_alive`, plus untagged
    //    standing worker names `worker`, `worker1`, `worker1000`, `writer`, `watchdog`).
    upsert_agent(&u.store, "lead", "lead", None, Some(json!({"model": "m-pro"})), None);
    for (sid, srole) in [
        ("chat", "chat"),
        ("reviewer", "reviewer"),
        ("worker", "worker"),
        ("worker1", "worker"),
        ("worker1000", "worker"),
        ("writer", "worker"),
        ("watchdog", "worker"),
    ] {
        actor_upsert_host_spawn(
            &u.store,
            &Caller::new(sid),
            ActorUpsertReq {
                id: Some(sid.into()),
                spec: Some(json!({"keep_alive": false, "role": srole})),
                meta: Some(json!({"model": "m-pro"})),
                ..Default::default()
            },
            &[format!("role:{srole}")],
        )
        .unwrap();
        assert!(!impromptu_swarm::mark_actor_retired_as(&u.store, None, sid, Some("nope")).unwrap());
        impromptu_swarm::mark_actor_offline(&u.store, sid);
    }

    // 2. Live ephemeral `w-node-live-a1` + paged-out ephemeral `w-paged` + retired ephemeral `w-node-ret-a1`
    //    (which also owns historical task + post nodes that MUST remain intact)
    //    + all 5 :7700 legacy offline `@w-node-17974*-a*` ghosts (both tagged and untagged).
    actor_upsert_host_spawn(
        &u.store,
        &Caller::new("w-node-live-a1"),
        ActorUpsertReq {
            id: Some("w-node-live-a1".into()),
            tags: vec!["ephemeral".into()],
            working_on: Some("task-live".into()),
            meta: Some(json!({"ephemeral": true, "active_turn": true, "model": "m-pro"})),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
    actor_upsert_host_spawn(
        &u.store,
        &Caller::new("w-paged"),
        ActorUpsertReq {
            id: Some("w-paged".into()),
            tags: vec!["ephemeral".into(), "paged_out".into()],
            meta: Some(json!({"ephemeral": true, "paged_out": true, "model": "m-pro"})),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
    impromptu_swarm::mark_actor_offline(&u.store, "w-paged");

    actor_upsert_host_spawn(
        &u.store,
        &Caller::new("w-node-ret-a1"),
        ActorUpsertReq {
            id: Some("w-node-ret-a1".into()),
            tags: vec!["ephemeral".into()],
            meta: Some(json!({"ephemeral": true, "model": "m-pro"})),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
    for (ghost_id, with_tags) in [
        ("w-node-1797443188468-10-a4", true),
        ("w-node-1797447565616-21-a3", true),
        ("w-node-1797447565678-23-a3", true),
        ("w-node-1797454664504-6-a1", true),
        ("w-node-1797462665130-2-a1", false),
    ] {
        actor_upsert_host_spawn(
            &u.store,
            &Caller::new(ghost_id),
            ActorUpsertReq {
                id: Some(ghost_id.into()),
                tags: if with_tags {
                    vec!["ephemeral".into(), format!("ephemeral_for:{ghost_id}")]
                } else {
                    vec![]
                },
                spec: Some(json!({"keep_alive": false})),
                meta: Some(json!({"model": "m-pro"})),
                ..Default::default()
            },
            &["role:worker".into()],
        )
        .unwrap();
        impromptu_swarm::mark_actor_offline(&u.store, ghost_id);
    }
    put_node(
        &u.store,
        "w-node-ret-a1",
        "task-6240",
        json!({"title": "Completed historical task", "status": "done", "dispatched_worker": "w-node-ret-a1"}),
    );
    u.store
        .node_put(
            &Caller::new("w-node-ret-a1"),
            impromptu_store::NodePutReq {
                id: Some("post-6240".into()),
                tags: vec!["post".into()],
                body: json!({"channel": "general", "author": "w-node-ret-a1", "text": "Finished task-6240"}),
                expected_version: None,
            },
        )
        .unwrap();
    impromptu_swarm::mark_actor_retired_as(&u.store, None, "w-node-ret-a1", Some("turn_finished"))
        .unwrap();

    let state = u.req("GET", "/api/state", None, 200).await;
    let mut ids: Vec<String> = state["agents"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["id"].as_str().map(str::to_string))
        .collect();
    ids.sort();
    assert_eq!(
        ids,
        vec![
            "chat",
            "lead",
            "reviewer",
            "w-node-live-a1",
            "w-paged",
            "watchdog",
            "worker",
            "worker1",
            "worker1000",
            "writer"
        ],
        "retired/offline ephemeral workers must be excluded from /api/state agents: {ids:?}"
    );
    assert_eq!(
        state["live_agents"].as_u64(),
        Some(2),
        "only live lead + live ephemeral w-node-live-a1 should count in live_agents: {state:?}"
    );
    assert!(
        state["nodes"].as_array().unwrap().iter().any(|n| n["id"] == "task-6240"),
        "historical task attribution must stay intact"
    );
    assert!(
        state["nodes"].as_array().unwrap().iter().any(|n| n["id"] == "post-6240"),
        "historical post attribution must stay intact"
    );
    // Observatory snapshot path (`/api/models`) stays healthy with filtered roster.
    let models = u.req("GET", "/api/models", None, 200).await;
    assert!(models["models"].is_array());

    u.end().await;
}
