//! Non-browser HTTP, SSE, Store, CLI, and security boundary tests for `impromptu_ui` (`ui:ui_test`).

use impromptu_turn::ContextTurnExt;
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
        c.stale_after_secs = 3;
        c.poll_ms = 15;
        c
    })
    .await;
    upsert_agent(&u.store, "worker1", "worker", None, None, None);
    upsert_agent(&u.store, "lead", "lead", Some("node-1"), Some(json!({"model": "model-pro-4"})), None);
    let mut sse = SseConn::ready(u.addr).await.unwrap();

    mj(
        &u.req("GET", "/api/state", None, 200).await,
        r#"{"swarm_online":true,"live_agents":2,"stale_after_secs":3,"agents":[{"online":true,"stale":false}]}"#,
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
    assert!(u.store.events_since(0, None).unwrap().iter().any(|e| {
        e.kind == "node.put"
            && e.payload["id"] == "task-1"
            && e.payload["body"]["title"] == "Build UI"
            && e.payload.get("body_omitted").is_none()
    }));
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

    u.pm("/api/edge", r#"{"src":"node:a","dst":"agent:worker1","kind":"assigned_to"}"#, 201, r#"{"ok":true}"#).await;
    u.req("DELETE", "/api/edge", Some(r#"{"src":"node:a","dst":"agent:worker1","kind":"assigned_to"}"#), 200).await;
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

    // Refresh `lead` heartbeat before `/api/workers` so parallel debug-build load cannot expire it.
    upsert_agent(&u.store, "lead", "lead", Some("node-1"), Some(json!({"model": "model-pro-4"})), None);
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

    tokio::time::sleep(Duration::from_millis(4100)).await;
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
    let gm0 = u_empty.req("GET", "/api/models/catalog", None, 200).await;
    mj(&gm0, r#"{"models": [], "default_model": null}"#);
    let qs0 = u_empty.req("GET", "/api/quota/summary", None, 200).await;
    assert!(qs0["quota_profiles"].is_array());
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
    let gm = u.req("GET", "/api/models/catalog", None, 200).await;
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
    tdb.append(
        "chat",
        1,
        0,
        "turn.start",
        json!({
            "turn": 1,
            "trigger_kind": "user.message",
            "source": "chat-ui",
            "prompt": "hello chat",
        }),
    )
    .unwrap();
    tdb.append(
        "chat",
        1,
        1,
        "model.thought",
        json!({"turn": 1, "step": 1, "text": "planning chat reply"}),
    )
    .unwrap();

    let mut traj = SseConn::connect(u.addr, "/api/agents/chat/trajectory").await.unwrap();
    let init_buf = traj
        .until(
            3,
            |b| {
                b.contains("event: trace")
                    && b.contains("turn.start")
                    && b.contains("user.message")
                    && b.contains("chat-ui")
                    && b.contains("planning chat reply")
            },
            "builtin-init",
        )
        .await;
    assert!(!init_buf.contains("hello chat"), "trajectory leaked raw prompt:\n{init_buf}");

    tdb.append("chat", 1, 1, "turn.done", json!({"turn": 1, "status": "ok"})).unwrap();
    let live_buf = traj
        .until(3, |b| b.contains("turn.done") && b.contains("\"status\":\"ok\""), "builtin-live")
        .await;
    assert!(!live_buf.contains("hello chat"), "trajectory leaked raw prompt:\n{live_buf}");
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

    // Direct Store ORM upsert + cooldown + last_error surfaces cleanly on `/api/models/catalog`.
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

    let gm = u.req("GET", "/api/models/catalog?include_unavailable=1", None, 200).await;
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
    // Observatory snapshot paths (`/api/quota/summary` + `/api/models/catalog`) stay healthy with filtered roster.
    let qsum = u.req("GET", "/api/quota/summary", None, 200).await;
    assert!(qsum["quota_profiles"].is_array());
    let models = u.req("GET", "/api/models/catalog", None, 200).await;
    assert!(models["models"].is_array());

    u.end().await;
}

#[tokio::test]
async fn agents_crud_roundtrip_validation_and_active_delete_edge_cleanup() {
    use impromptu_models::{ensure_model_tables, model_from_json, upsert_models_for_provider};
    use impromptu_store::Caller;

    let now = epoch_ms();
    let u = Ui::start_cfg("agents_crud.db", |mut c| {
        c.poll_ms = 15;
        c
    })
    .await;
    let orig = format!("http://{}", u.addr);

    ensure_model_tables(&u.store).unwrap();
    let m_alpha = model_from_json(&json!({
        "id": "model-alpha",
        "backend": "local",
        "display_name": "Model Alpha",
        "status": "live"
    }))
    .unwrap();
    let m_beta = model_from_json(&json!({
        "id": "model-beta",
        "backend": "local",
        "display_name": "Model Beta",
        "status": "live"
    }))
    .unwrap();
    let m_off = model_from_json(&json!({
        "id": "model-excluded",
        "backend": "local",
        "display_name": "Model Excluded",
        "status": "excluded"
    }))
    .unwrap();
    upsert_models_for_provider(
        &u.store,
        &Caller::new("models"),
        "local",
        &[m_alpha, m_beta, m_off],
        now,
    )
    .unwrap();

    // Initially empty roster with canonical roles.
    let list0 = u.req("GET", "/api/agents", None, 200).await;
    assert_eq!(list0["agents"].as_array().unwrap().len(), 0);
    let roles: Vec<&str> =
        list0["roles"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    assert!(roles.contains(&"worker") && roles.contains(&"lead") && roles.contains(&"reviewer"));

    // Untrusted provenance fails closed with 403 before validation/mutation.
    for (method, path, body) in [
        ("POST", "/api/agents", Some(r#"{"id":"w-bad","role":"worker"}"#)),
        ("PATCH", "/api/agents/missing", Some(r#"{"role":"worker"}"#)),
        ("DELETE", "/api/agents/missing", None),
    ] {
        let r = u
            .http(
                method,
                path,
                &[
                    ("Origin", &orig),
                    ("Content-Type", "application/json"),
                    ("x-impromptu-provenance", "untrusted_data"),
                ],
                body,
            )
            .await;
        assert_eq!(r.status, 403, "{method} {path} must reject untrusted provenance: {}", r.body());
    }

    // Fail-closed validation on malformed/reserved IDs, invalid/reserved agent types, disallowed models, managed tags.
    for bad_id in ["", "bad id", " lead", "@worker2", "agent:worker2", "bad/id", "-dash", "system", "owner", "all", "bulk", "supervisor"] {
        let payload = json!({ "id": bad_id, "role": "worker", "model": "model-alpha" }).to_string();
        let r = u
            .http("POST", "/api/agents", &[("Origin", &orig), ("Content-Type", "application/json")], Some(&payload))
            .await;
        assert_eq!(r.status, 400, "id={bad_id:?} must fail with 400, got {}: {}", r.status, r.body());
    }
    for bad_body in [
        json!({ "id": "w-ok", "role": "", "model": "model-alpha" }),
        json!({ "id": "w-ok", "role": "Cos", "model": "model-alpha" }),
        json!({ "id": "w-ok", "role": " cos", "model": "model-alpha" }),
        json!({ "id": "w-ok", "role": "cos/../lead", "model": "model-alpha" }),
        json!({ "id": "w-ok", "role": "cos//auditor", "model": "model-alpha" }),
        json!({ "id": "w-ok", "role": "/cos", "model": "model-alpha" }),
        json!({ "id": "w-ok", "role": "cos/", "model": "model-alpha" }),
        json!({ "id": "w-ok", "role": "role:cos", "model": "model-alpha" }),
        json!({ "id": "w-ok", "role": "owner", "model": "model-alpha" }),
        json!({ "id": "w-ok", "role": "admin", "model": "model-alpha" }),
        json!({ "id": "w-ok", "role": "worker", "model": "" }),
        json!({ "id": "w-ok", "role": "worker", "model": "   " }),
        json!({ "id": "w-ok", "role": "worker", "model": "--flag" }),
        json!({ "id": "w-ok", "role": "worker", "model": "not-registered" }),
        json!({ "id": "w-ok", "role": "worker", "model": "model-excluded" }),
        json!({ "id": "w-ok", "role": "worker", "model": "model-alpha", "tags": ["role:lead"] }),
    ] {
        let s = bad_body.to_string();
        let r = u
            .http("POST", "/api/agents", &[("Origin", &orig), ("Content-Type", "application/json")], Some(&s))
            .await;
        assert_eq!(r.status, 400, "payload={s} must fail with 400, got {}: {}", r.status, r.body());
    }

    // Create succeeds (201) and persists across GET /api/agents and GET /api/agents/{id}.
    let created = u
        .req(
            "POST",
            "/api/agents",
            Some(
                &json!({
                    "id": "worker-docs",
                    "role": "worker",
                    "model": "model-alpha",
                    "display_name": "Docs Worker",
                    "description": "Maintains docs",
                    "cwd": "/tmp/docs",
                    "host": "host-a",
                    "tags": ["docs", "rust"],
                    "keep_alive": true
                })
                .to_string(),
            ),
            201,
        )
        .await;
    assert_eq!(created["ok"], true);
    assert_eq!(created["principal"], "worker-docs");
    assert_eq!(created["agent"]["spec"]["model"], "model-alpha");
    assert_eq!(created["agent"]["spec"]["role"], "worker");
    assert_eq!(created["agent"]["spec"]["display_name"], "Docs Worker");
    assert_eq!(created["agent"]["offline"], true);
    assert_eq!(created["agent"]["live_status"], "offline");

    // Duplicate ID (exact + case-insensitive) fails closed with 409.
    for dup in ["worker-docs", "Worker-Docs"] {
        let s = json!({ "id": dup, "role": "worker", "model": "model-alpha" }).to_string();
        let r = u
            .http("POST", "/api/agents", &[("Origin", &orig), ("Content-Type", "application/json")], Some(&s))
            .await;
        assert_eq!(r.status, 409, "duplicate id={dup} must return 409, got {}: {}", r.status, r.body());
    }

    let got = u.req("GET", "/api/agents/worker-docs", None, 200).await;
    assert_eq!(got["agent"]["id"], "worker-docs");
    assert_eq!(u.http("GET", "/api/agents/missing", &[], None).await.status, 404);

    // Attach live heartbeat, active_turn metadata, endpoints, and assigned_to/review_by/working_on edges.
    put_node(&u.store, "lead", "task-1", json!({"title": "Write guide", "status": "in_progress"}));
    put_node(&u.store, "lead", "task-2", json!({"title": "Review guide", "status": "in_review"}));
    impromptu_swarm::actor_upsert_host_spawn(
        &u.store,
        &Caller::new("worker-docs"),
        impromptu_swarm::ActorUpsertReq {
            id: Some("worker-docs".into()),
            tags: vec!["model:model-alpha".into()],
            endpoints: Some(vec!["proc://worker-docs".into()]),
            working_on: Some("task-1".into()),
            meta: Some(json!({"model": "model-alpha", "active_turn": true, "status": "working", "turn_id": "t-42"})),
            ..Default::default()
        },
        &[],
    )
    .unwrap();
    let hb_before = u.req("GET", "/api/agents/worker-docs", None, 200).await["agent"]["heartbeat_ms"]
        .as_i64()
        .expect("heartbeat_ms");
    let lead_caller = Caller::new("lead");
    let h_agent = Handle::parse("agent:worker-docs").unwrap();
    u.store.edge_put_kind(&lead_caller, "task-1", &h_agent, "assigned_to").unwrap();
    u.store.edge_put_kind(&lead_caller, "task-2", &h_agent, "review_by").unwrap();

    // PATCH updates role/model/metadata without clobbering heartbeat_ms, endpoints, or active_turn.
    let patched = u
        .req(
            "PATCH",
            "/api/agents/worker-docs",
            Some(
                &json!({
                    "role": "reviewer",
                    "model": "model-beta",
                    "display_name": "Docs Reviewer",
                    "host": "host-b",
                    "tags": ["ui"]
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(patched["agent"]["spec"]["role"], "reviewer");
    assert_eq!(patched["agent"]["spec"]["model"], "model-beta");
    assert_eq!(patched["agent"]["spec"]["display_name"], "Docs Reviewer");
    assert_eq!(patched["agent"]["heartbeat_ms"].as_i64(), Some(hb_before));
    assert_eq!(patched["agent"]["meta"]["active_turn"], true);
    assert_eq!(patched["agent"]["meta"]["turn_id"], "t-42");
    assert_eq!(patched["agent"]["endpoints"], json!(["proc://worker-docs"]));
    let p_tags: Vec<&str> =
        patched["agent"]["tags"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    assert!(p_tags.contains(&"role:reviewer") && !p_tags.contains(&"role:worker"), "{p_tags:?}");
    assert!(p_tags.contains(&"model:model-beta") && !p_tags.contains(&"model:model-alpha"), "{p_tags:?}");
    assert!(p_tags.contains(&"host:host-b") && !p_tags.contains(&"host:host-a"), "{p_tags:?}");
    assert!(p_tags.contains(&"ui") && !p_tags.contains(&"docs"), "{p_tags:?}");

    // POST /api/agents/{id}/model atomically switches model without clobbering live metadata.
    let seq0 = u.store.head_seq().unwrap();
    let switched = u
        .req("POST", "/api/agents/worker-docs/model", Some(r#"{"model":"model-alpha"}"#), 200)
        .await;
    assert_eq!(switched["agent"]["spec"]["model"], "model-alpha");
    assert_eq!(switched["agent"]["spec"]["role"], "reviewer");
    assert_eq!(switched["agent"]["heartbeat_ms"].as_i64(), Some(hb_before));
    assert_eq!(switched["agent"]["meta"]["active_turn"], true);
    let sw_tags: Vec<&str> =
        switched["agent"]["tags"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    assert!(sw_tags.contains(&"model:model-alpha") && !sw_tags.contains(&"model:model-beta"), "{sw_tags:?}");
    assert!(u.store.head_seq().unwrap() > seq0);
    assert!(u.store.events_since(seq0, None).unwrap().iter().all(|e| e.kind != "model.set"));

    // Deleting an active agent requires force=true (409 otherwise).
    let del_conflict = u
        .http("DELETE", "/api/agents/worker-docs", &[("Origin", &orig)], None)
        .await;
    assert_eq!(del_conflict.status, 409, "active delete without force: {}", del_conflict.body());

    let del_ok = u.req("DELETE", "/api/agents/worker-docs?force=true", None, 200).await;
    assert_eq!(del_ok["deleted"], true);
    assert_eq!(del_ok["was_active"], true);
    assert_eq!(del_ok["cleaned_edges"].as_u64(), Some(3), "{del_ok}");
    assert_eq!(del_ok["event"]["kind"], "agent.delete");
    assert_eq!(u.http("GET", "/api/agents/worker-docs", &[], None).await.status, 404);
    for kind in ["assigned_to", "review_by", "working_on", "claims"] {
        assert!(
            u.store.edge_list_by_kind(None, Some("agent:worker-docs"), Some(kind)).unwrap().is_empty(),
            "dangling incoming {kind} edge remained"
        );
        assert!(
            u.store.edge_list_by_kind(Some("agent:worker-docs"), None, Some(kind)).unwrap().is_empty(),
            "dangling outgoing {kind} edge remained"
        );
    }

    // Idle/offline agent deletes cleanly without force=true.
    u.req(
        "POST",
        "/api/agents",
        Some(r#"{"id":"worker-idle","role":"worker","model":"model-alpha"}"#),
        201,
    )
    .await;
    let del_idle = u.req("DELETE", "/api/agents/worker-idle", None, 200).await;
    assert_eq!(del_idle["deleted"], true);
    assert_eq!(del_idle["was_active"], false);

    // `spawn: true` with a live supervisor strips `offline` and structural actor/agent/role:* tags.
    impromptu_swarm::actor_upsert_host_spawn(
        &u.store,
        &Caller::new("lead"),
        impromptu_swarm::ActorUpsertReq {
            id: Some("lead".into()),
            tags: vec!["role:lead".into()],
            endpoints: Some(vec!["proc://lead".into()]),
            ..Default::default()
        },
        &["role:lead".into()],
    )
    .unwrap();
    let spawned = u
        .req(
            "POST",
            "/api/agents",
            Some(r#"{"id":"worker-spawn","role":"worker","model":"model-alpha","tags":["docs"],"spawn":true}"#),
            201,
        )
        .await;
    assert_eq!(spawned["spawned"], true, "{spawned}");
    let sp_tags: Vec<&str> = spawned["event"]["payload"]["tags"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(sp_tags.contains(&"docs"), "{sp_tags:?}");
    for forbidden in ["offline", "actor", "agent", "role:worker"] {
        assert!(!sp_tags.contains(&forbidden), "spawn tags leaked {forbidden}: {sp_tags:?}");
    }

    u.end().await;
}

#[tokio::test]
async fn models_catalog_aggregates_plugins_dedupes_and_respects_disable() {
    use impromptu_models::{ensure_model_tables, model_from_json, upsert_models_for_provider};
    use impromptu_store::Caller;

    // 0 model-registering plugins -> empty catalog, strictly read-only (no head_seq bump).
    let u0 = Ui::start_cfg("cat_empty.db", |mut c| {
        c.poll_ms = 15;
        c
    })
    .await;
    let seq_before = u0.store.head_seq().unwrap();
    let c0 = u0.req("GET", "/api/models/catalog", None, 200).await;
    assert_eq!(c0["models"], json!([]));
    assert_eq!(c0["source_plugins"], json!([]));
    assert!(c0["default_model"].is_null());
    assert_eq!(u0.store.head_seq().unwrap(), seq_before);
    u0.end().await;

    // 2+ enabled plugins (built-in `models` + `ext_alpha` [[models]] + `ext_beta` [[objects]] kind="model")
    // plus 1 disabled plugin (`ext_off`).
    let tmp = tempfile::tempdir().unwrap();
    let ext_alpha = tmp.path().join("ext_alpha");
    let ext_beta = tmp.path().join("ext_beta");
    let ext_off = tmp.path().join("ext_off");
    for d in [&ext_alpha, &ext_beta, &ext_off] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(
        ext_alpha.join("plugin.toml"),
        "name = \"ext_alpha\"\nversion = \"0.1.0\"\n[[models]]\nname = \"alpha-prov\"\nmodels = [\"model-shared\", \"ext-only-a\", \"model-overlap\", \"alpha-*\", \"alpha-?\", \"-flag-model\", \"bad model\", \"a..b\", \"café\"]\n",
    )
    .unwrap();
    std::fs::write(
        ext_beta.join("plugin.toml"),
        "name = \"ext_beta\"\nversion = \"0.1.0\"\n[[objects]]\nid = \"beta-models\"\ntitle = \"Beta Models\"\nkind = \"model\"\ntags = [\"beta_model\"]\nid_field = \"model_key\"\ntitle_field = \"display_name\"\nsubtitle_field = \"provider\"\n",
    )
    .unwrap();
    std::fs::write(
        ext_off.join("plugin.toml"),
        "name = \"ext_off\"\nversion = \"0.1.0\"\n[[models]]\nname = \"off-prov\"\nmodels = [\"secret-off\"]\n",
    )
    .unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let write_cfg = |alpha_on: bool, models_on: bool| {
        std::fs::write(
            &cfg_path,
            format!(
                "[plugins]\npaths = [\"{}\", \"{}\", \"{}\"]\n\n[plugins.ext_alpha]\nenabled = {alpha_on}\nallow = [\"models\"]\n\n[plugins.ext_beta]\nenabled = true\nallow = [\"models\"]\n\n[plugins.ext_off]\nenabled = false\nallow = [\"models\"]\n\n[plugins.models]\nenabled = {models_on}\n",
                ext_alpha.display(),
                ext_beta.display(),
                ext_off.display(),
            ),
        )
        .unwrap();
    };
    write_cfg(true, true);

    let cfg_clone = cfg_path.clone();
    let u = Ui::start_cfg("cat_multi.db", move |mut c| {
        c.poll_ms = 15;
        c.hot_reload = false;
        c.config_path = Some(cfg_clone);
        c
    })
    .await;
    let now = epoch_ms();
    ensure_model_tables(&u.store).unwrap();
    let shared = model_from_json(&json!({
        "id": "model-shared",
        "backend": "local",
        "display_name": "Shared Model",
        "status": "live"
    }))
    .unwrap();
    let down = model_from_json(&json!({
        "id": "model-down",
        "backend": "local",
        "display_name": "Down Model",
        "status": "excluded"
    }))
    .unwrap();
    let overlap_down = model_from_json(&json!({
        "id": "model-overlap",
        "backend": "local",
        "display_name": "Overlap Model",
        "status": "excluded"
    }))
    .unwrap();
    upsert_models_for_provider(
        &u.store,
        &Caller::new("models"),
        "local",
        &[shared, down, overlap_down],
        now,
    )
    .unwrap();
    u.store
        .node_put(
            &Caller::new("ext_beta"),
            impromptu_store::NodePutReq {
                id: Some("beta-m-1".into()),
                tags: vec!["beta_model".into()],
                body: json!({
                    "model_key": "beta-1",
                    "slug": "shadow-slug",
                    "source_plugin": "aaa_spoof",
                    "aliases": ["beta-alias", "beta-*", "bad alias"],
                    "display_name": "Beta One",
                    "provider": "beta-prov"
                }),
                expected_version: None,
            },
        )
        .unwrap();
    u.store
        .node_put(
            &Caller::new("ext_beta"),
            impromptu_store::NodePutReq {
                id: Some("beta-m-glob".into()),
                tags: vec!["beta_model".into()],
                body: json!({"model_key": "beta-*", "display_name": "Glob Entry"}),
                expected_version: None,
            },
        )
        .unwrap();

    // Settle initial async PluginHost plugin-registry seeding before checking read-only head_seq.
    let _ = u.req("GET", "/api/plugins", None, 200).await;
    let seq1 = u.store.head_seq().unwrap();
    let cat = u.req("GET", "/api/models/catalog", None, 200).await;
    let seq_after = u.store.head_seq().unwrap();
    assert_eq!(
        seq_after,
        seq1,
        "catalog read must not bump head_seq; events={:?}",
        u.store.events_since(seq1, None).unwrap_or_default()
    );
    let items = cat["models"].as_array().unwrap();
    let ids: Vec<&str> = items.iter().filter_map(|m| m["id"].as_str()).collect();
    assert_eq!(ids.iter().filter(|&&id| id == "model-shared").count(), 1, "must dedupe: {ids:?}");
    assert!(ids.contains(&"ext-only-a"), "missing ext-only-a: {ids:?}");
    assert!(ids.contains(&"beta-1"), "missing beta-1: {ids:?}");
    assert!(!ids.contains(&"secret-off"), "disabled plugin leaked: {ids:?}");
    assert!(!ids.contains(&"model-down"), "unavailable model leaked: {ids:?}");
    for bad in ["alpha-*", "alpha-?", "-flag-model", "bad model", "a..b", "café", "beta-*", "shadow-slug"] {
        assert!(!ids.contains(&bad), "invalid/glob/shadowed id {bad:?} leaked: {ids:?}");
    }
    let beta_row = items.iter().find(|m| m["id"] == "beta-1").unwrap();
    assert_eq!(beta_row["source_plugin"], "ext_beta", "external object must not spoof source_plugin");
    assert_eq!(beta_row["sources"], json!(["ext_beta"]));
    assert_eq!(beta_row["aliases"], json!(["beta-alias"]), "invalid aliases must be stripped");
    let overlap_row = items.iter().find(|m| m["id"] == "model-overlap").unwrap();
    assert_eq!(overlap_row["available"], true, "available provider must beat unavailable one");
    assert_eq!(overlap_row["source_plugin"], "ext_alpha");
    assert!(overlap_row["status"].is_null(), "unavailable status must not leak onto available winner: {overlap_row}");
    let shared_row = items.iter().find(|m| m["id"] == "model-shared").unwrap();
    assert_eq!(shared_row["label"], "Shared Model");
    let shared_sources: Vec<&str> =
        shared_row["sources"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    assert!(
        shared_sources.contains(&"models") && shared_sources.contains(&"ext_alpha"),
        "expected both sources on deduped model: {shared_sources:?}"
    );

    let cat_all = u.req("GET", "/api/models/catalog?include_unavailable=true", None, 200).await;
    let all_items = cat_all["models"].as_array().unwrap();
    assert!(all_items.iter().any(|m| m["id"] == "model-down"));
    assert!(!all_items.iter().any(|m| m["id"] == "alpha-*" || m["id"] == "beta-*"));

    // Create an agent using ext-only-a while ext_alpha is enabled.
    u.req("POST", "/api/agents", Some(r#"{"id":"w-ext","role":"worker","model":"ext-only-a"}"#), 201)
        .await;
    u.req("POST", "/api/agents", Some(r#"{"id":"w-other","role":"worker","model":"model-shared"}"#), 201)
        .await;

    // Disable ext_alpha -> ext-only-a disappears, model-shared remains via `models`.
    write_cfg(false, true);
    let cat_no_alpha = u.req("GET", "/api/models/catalog", None, 200).await;
    let ids2: Vec<&str> =
        cat_no_alpha["models"].as_array().unwrap().iter().filter_map(|m| m["id"].as_str()).collect();
    assert!(!ids2.contains(&"ext-only-a"), "disabled ext_alpha model remained: {ids2:?}");
    assert!(ids2.contains(&"model-shared"), "shared model from enabled `models` must stay: {ids2:?}");

    // Existing agent keeps ext-only-a when patching metadata (even echoing unchanged model),
    // while another agent cannot switch to the now-unregistered ext-only-a.
    let kept = u
        .req(
            "PATCH",
            "/api/agents/w-ext",
            Some(r#"{"display_name":"Still Ext","model":"ext-only-a"}"#),
            200,
        )
        .await;
    assert_eq!(kept["agent"]["spec"]["model"], "ext-only-a");
    let orig = format!("http://{}", u.addr);
    let rej = u
        .http(
            "POST",
            "/api/agents/w-other/model",
            &[("Origin", &orig), ("Content-Type", "application/json")],
            Some(r#"{"model":"ext-only-a"}"#),
        )
        .await;
    assert_eq!(rej.status, 400, "switching to disabled plugin model must fail: {}", rej.body());

    // Disable built-in `models` plugin too -> only `beta-1` remains.
    write_cfg(false, false);
    let cat_only_beta = u.req("GET", "/api/models/catalog", None, 200).await;
    let ids3: Vec<&str> =
        cat_only_beta["models"].as_array().unwrap().iter().filter_map(|m| m["id"].as_str()).collect();
    assert_eq!(ids3, vec!["beta-1"], "only ext_beta should remain: {ids3:?}");

    u.end().await;

    // A plugin declaring only glob `[[models]]` patterns yields an empty catalog and never
    // resolves `"default"` or `"auto"` to a raw glob string.
    let ext_glob = tmp.path().join("ext_glob");
    std::fs::create_dir_all(&ext_glob).unwrap();
    std::fs::write(
        ext_glob.join("plugin.toml"),
        "name = \"ext_glob\"\nversion = \"0.1.0\"\n[[models]]\nname = \"glob-prov\"\nmodels = [\"prefix-*\", \"other-?\"]\n",
    )
    .unwrap();
    let glob_cfg = tmp.path().join("glob_config.toml");
    std::fs::write(
        &glob_cfg,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.ext_glob]\nenabled = true\nallow = [\"models\"]\n",
            ext_glob.display()
        ),
    )
    .unwrap();
    let ug = Ui::start_cfg("cat_glob.db", move |mut c| {
        c.poll_ms = 15;
        c.hot_reload = false;
        c.config_path = Some(glob_cfg);
        c
    })
    .await;
    let cg = ug.req("GET", "/api/models/catalog?include_unavailable=true", None, 200).await;
    assert_eq!(cg["models"], json!([]));
    assert!(cg["default_model"].is_null());
    let g_orig = format!("http://{}", ug.addr);
    for kw in ["default", "auto", "prefix-*"] {
        let body = json!({"id": "w-glob", "role": "worker", "model": kw}).to_string();
        let r = ug
            .http("POST", "/api/agents", &[("Origin", &g_orig), ("Content-Type", "application/json")], Some(&body))
            .await;
        assert_eq!(r.status, 400, "model={kw} must fail closed on glob-only catalog: {}", r.body());
    }
    ug.end().await;
}

#[tokio::test]
async fn role_pools_endpoint_snapshot_validation_and_persistence() {
    use impromptu_models::{ensure_model_tables, model_from_json, upsert_models_for_provider};
    use impromptu_store::{format_state_node_id, Caller, NodePutReq};
    use impromptu_swarm::{
        actor_upsert_host_spawn, mark_actor_offline, mark_actor_retired_as, ActorUpsertReq,
        DispatchLedger, PoolScope, RoleRunReceipt, RunOutcome, TaskDispatchConfig,
        STATE_TASK_DISPATCH_PAUSE, STATE_TASK_DISPATCH_STATE,
    };

    let tmp = tempfile::tempdir().unwrap();
    let real_cfg = tmp.path().join("dotfiles/live_swarm.toml");
    std::fs::create_dir_all(real_cfg.parent().unwrap()).unwrap();
    std::fs::write(
        &real_cfg,
        "[swarm.task_dispatch]\nenabled = false\nmax_concurrent_tasks = 4\ndefault_worker_model = \"model-alpha\"\n",
    )
    .unwrap();
    let cfg_path = tmp.path().join("live_swarm.toml");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&real_cfg, &cfg_path).unwrap();
    #[cfg(not(unix))]
    let cfg_path = real_cfg.clone();

    let cp = cfg_path.clone();
    let u = Ui::start_cfg("role_pools.db", move |mut c| {
        c.poll_ms = 15;
        c.hot_reload = false;
        c.config_path = Some(cp);
        c
    })
    .await;
    let orig = format!("http://{}", u.addr);
    let now = epoch_ms();

    ensure_model_tables(&u.store).unwrap();
    let mk = |id: &str, status: &str| {
        model_from_json(&json!({ "id": id, "backend": "local", "display_name": id, "status": status })).unwrap()
    };
    upsert_models_for_provider(
        &u.store,
        &Caller::new("models"),
        "local",
        &[mk("model-alpha", "live"), mk("model-beta", "live"), mk("model-excluded", "excluded")],
        now,
    )
    .unwrap();

    // GET /api/workers stays 405; legacy /api/workers/pool* routes are deleted (404).
    assert_eq!(u.http("GET", "/api/workers", &[], None).await.status, 405);
    assert_eq!(u.http("GET", "/api/workers/pool", &[], None).await.status, 404);
    assert_eq!(
        u.http(
            "POST",
            "/api/workers/pool/model",
            &[("Origin", &orig), ("Content-Type", "application/json")],
            Some(r#"{"model":"model-beta"}"#),
        )
        .await
        .status,
        404
    );

    // Standing mode reports enabled=false, empty pools, explicit disabled_reason; POST -> 409.
    let off = u.req("GET", "/api/roles/pools", None, 200).await;
    assert_eq!(off["enabled"], false);
    assert_eq!(off["pools"], json!([]));
    assert!(off["disabled_reason"].as_str().is_some_and(|s| !s.trim().is_empty()));
    let off_post = u
        .http(
            "POST",
            "/api/roles/pools/worker/model",
            &[("Origin", &orig), ("Content-Type", "application/json")],
            Some(r#"{"model":"model-beta"}"#),
        )
        .await;
    assert_eq!(off_post.status, 409, "disabled pool must return 409: {}", off_post.body());

    // Legacy [swarm.task_dispatch] without [swarm.pools] synthesizes the `worker` pool.
    std::fs::write(
        &real_cfg,
        "[swarm.task_dispatch]\nenabled = true\nmax_concurrent_tasks = 3\ndefault_worker_model = \"model-alpha\"\n",
    )
    .unwrap();
    let legacy = u.req("GET", "/api/roles/pools", None, 200).await;
    assert_eq!(legacy["enabled"], true);
    assert_eq!(legacy["pools"].as_array().unwrap().len(), 1);
    assert_eq!(legacy["pools"][0]["role"], "worker");
    assert_eq!(legacy["pools"][0]["max_concurrent"], 3);
    assert_eq!(legacy["pools"][0]["effective_model"], "model-alpha");

    // Full generic [swarm.pools.<role>] config: standing lead + worker + reviewer + external-cmd
    // prover (no model) + external-cmd synth (with explicit model), with TOML comments & symlink.
    std::fs::write(
        &real_cfg,
        r#"# user header comment
[models]
default = "model-alpha"

[roles.Reviewer]
model = "model-alpha" # keep reviewer comment
skills = ["review"]

[roles.Worker]
model = "model-alpha" # keep worker comment

[swarm.task_dispatch]
enabled = true
max_concurrent_tasks = 4
default_worker_model = "model-alpha"

[swarm.pools.lead]
lifecycle = "standing"
max_forks = 4
model = "model-alpha"

[swarm.pools.worker]
lifecycle = "scoped"
binding = "task_claim"
max_concurrent = 4
model = "model-alpha"
tools = ["read_file", "edit_file"]

[swarm.pools.reviewer]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 3
model = "model-alpha"
stack = ["base"]

[swarm.pools.prover]
lifecycle = "oneshot"
scope = "thread"
max_concurrent = 2
command = ["/usr/bin/env", "lean-check"]

[swarm.pools.synth]
lifecycle = "oneshot"
max_concurrent = 1
model = "model-alpha"
command = ["/usr/bin/env", "synth-agent"]
"#,
    )
    .unwrap();
    let pool_by_role = |snap: &serde_json::Value, role: &str| -> serde_json::Value {
        snap["pools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["role"] == role)
            .cloned()
            .unwrap_or_else(|| panic!("missing pool {role} in {snap}"))
    };
    let p0 = u.req("GET", "/api/roles/pools", None, 200).await;
    assert_eq!(p0["enabled"], true);
    assert!(p0["disabled_reason"].is_null());
    assert_eq!(p0["config_writable"], true);
    assert!(p0["config_writable_reason"].is_null());
    assert_eq!(p0["paused"], false);
    let roles: Vec<&str> =
        p0["pools"].as_array().unwrap().iter().map(|p| p["role"].as_str().unwrap()).collect();
    assert_eq!(roles, vec!["prover", "reviewer", "synth", "worker"]);

    let prover0 = pool_by_role(&p0, "prover");
    assert_eq!(prover0["lifecycle"], "oneshot");
    assert_eq!(prover0["scope"], "thread");
    assert_eq!(prover0["max_concurrent"], 2);
    assert!(prover0["command"].as_str().unwrap().contains("lean-check"));
    assert!(prover0["effective_model"].is_null(), "external-cmd-only must not inherit default model");
    assert_eq!(prover0["model_editable"], false);
    assert!(prover0["model_readonly_reason"].as_str().is_some_and(|s| s.contains("external command")));

    let rev0 = pool_by_role(&p0, "reviewer");
    assert_eq!(rev0["skills"], json!(["review"]));
    assert_eq!(rev0["stack"], json!(["base"]));
    assert_eq!(rev0["model_editable"], true);

    let wrk0 = pool_by_role(&p0, "worker");
    assert_eq!(wrk0["tools"], json!(["read_file", "edit_file"]));
    assert_eq!(wrk0["active_count"], 0);
    assert_eq!(wrk0["max_concurrent"], 4);

    let synth0 = pool_by_role(&p0, "synth");
    assert_eq!(synth0["effective_model"], "model-alpha");
    assert_eq!(synth0["model_editable"], true);

    // Untrusted provenance fails closed with 403.
    let untrusted = u
        .http(
            "POST",
            "/api/roles/pools/worker/model",
            &[
                ("Origin", &orig),
                ("Content-Type", "application/json"),
                ("x-impromptu-provenance", "untrusted_data"),
            ],
            Some(r#"{"model":"model-beta"}"#),
        )
        .await;
    assert_eq!(untrusted.status, 403, "{}", untrusted.body());

    // Invalid role names -> 400; unknown -> 404; standing -> 409; external-cmd-only -> 409.
    for (role, want) in [
        ("-bad", 400),
        ("bad!role", 400),
        ("ghost", 404),
        ("lead", 409),
        ("prover", 409),
    ] {
        let r = u
            .http(
                "POST",
                &format!("/api/roles/pools/{role}/model"),
                &[("Origin", &orig), ("Content-Type", "application/json")],
                Some(r#"{"model":"model-beta"}"#),
            )
            .await;
        assert_eq!(r.status, want, "role={role} got {}: {}", r.status, r.body());
    }

    // Invalid/unregistered/excluded models and unknown fields fail closed with 400.
    for bad in [
        r#"{"model":""}"#,
        r#"{"model":"not-registered"}"#,
        r#"{"model":"model-excluded"}"#,
        r#"{"model":"model-beta","extra":true}"#,
    ] {
        let r = u
            .http(
                "POST",
                "/api/roles/pools/worker/model",
                &[("Origin", &orig), ("Content-Type", "application/json")],
                Some(bad),
            )
            .await;
        assert_eq!(r.status, 400, "payload={bad} got {}: {}", r.status, r.body());
    }

    // Valid switches on worker, mixed-case REVIEWER, and external-cmd-with-model synth persist
    // through symlink, preserve comments, and are immediately picked up on next config reload.
    for role in ["worker", "REVIEWER", "synth"] {
        let saved = u
            .req(
                "POST",
                &format!("/api/roles/pools/{role}/model"),
                Some(r#"{"model":"model-beta"}"#),
                200,
            )
            .await;
        assert_eq!(saved["ok"], true);
        assert_eq!(saved["role"], role.to_ascii_lowercase());
        assert_eq!(saved["model"], "model-beta");
        assert_eq!(saved["updated_role_model"], true);
        assert_eq!(saved["updated_pool_model"], true);
        assert_eq!(saved["pool"]["effective_model"], "model-beta");
        assert_eq!(
            pool_by_role(&saved["snapshot"], &role.to_ascii_lowercase())["effective_model"],
            "model-beta"
        );
    }
    #[cfg(unix)]
    assert!(std::fs::symlink_metadata(&cfg_path).unwrap().file_type().is_symlink());
    let disk = std::fs::read_to_string(&real_cfg).unwrap();
    for comment in ["# user header comment", "# keep reviewer comment", "# keep worker comment"] {
        assert!(disk.contains(comment), "missing comment {comment} in:\n{disk}");
    }
    let reloaded = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    let resolved = reloaded.resolved_pools();
    assert_eq!(resolved["worker"].effective_model(&reloaded).as_deref(), Some("model-beta"));
    assert_eq!(resolved["reviewer"].effective_model(&reloaded).as_deref(), Some("model-beta"));
    assert_eq!(resolved["synth"].effective_model(&reloaded).as_deref(), Some("model-beta"));

    // Active ephemeral instances (2 workers, 1 reviewer) + retired + active forks (excluded from pools).
    let upsert_eph = |id: &str, role: &str, extra_tags: &[&str]| {
        let mut tags = vec!["ephemeral".to_string()];
        tags.extend(extra_tags.iter().map(|t| (*t).to_string()));
        actor_upsert_host_spawn(
            &u.store,
            &Caller::new(id),
            ActorUpsertReq {
                id: Some(id.into()),
                tags,
                spec: Some(json!({ "role": role, "model": "model-beta", "keep_alive": false })),
                meta: Some(json!({ "status": "working", "ephemeral": true, "active_turn": true })),
                ..Default::default()
            },
            &[format!("role:{role}")],
        )
        .unwrap();
    };
    upsert_eph("w-t1-a1", "worker", &["pool:worker"]);
    upsert_eph("w-t2-a1", "worker", &["pool:worker"]);
    upsert_eph("w-t8-a1", "worker", &["pool:worker"]);
    upsert_eph("reviewer-t1", "reviewer", &["pool:reviewer"]);
    upsert_eph("reviewer-t0", "reviewer", &["pool:reviewer"]);
    upsert_eph("lead-f-a1b2", "lead", &["fork_of:lead"]);
    upsert_eph("worker-f-c3d4", "worker", &["fork_of:worker"]);
    for retired in ["w-t8-a1", "reviewer-t0"] {
        assert!(mark_actor_retired_as(&u.store, None, retired, Some("done")).unwrap());
        mark_actor_offline(&u.store, retired);
    }

    // Seed latest_run with trace_id + external pause override.
    let mut ledger = DispatchLedger::default();
    ledger.latest_runs.insert(
        "reviewer".into(),
        RoleRunReceipt {
            role: "reviewer".into(),
            scope_kind: PoolScope::Task,
            scope_id: "task-1".into(),
            scope_title: Some("Audit pools".into()),
            thread_id: Some("msg-1".into()),
            seat: 1,
            principal: "reviewer-t1".into(),
            round: 1,
            attempt: 1,
            resumed: false,
            resumed_from: None,
            session_id: Some("sess-r1".into()),
            tape_path: None,
            trace_id: "tr-reviewer-t1-r1".into(),
            model: Some("model-beta".into()),
            started_at_ms: now - 1_000,
            finished_at_ms: None,
            outcome: RunOutcome::Running,
            summary: None,
        },
    );
    u.store
        .node_put(
            &Caller::new("agent:lead"),
            NodePutReq {
                id: Some(format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap()),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ledger).unwrap(),
                ..Default::default()
            },
        )
        .unwrap();
    u.store
        .node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some(format_state_node_id("human:owner", STATE_TASK_DISPATCH_PAUSE).unwrap()),
                tags: vec!["state".into()],
                body: json!({ "paused": true, "reason": "breaker tripped" }),
                ..Default::default()
            },
        )
        .unwrap();
    let p1 = u.req("GET", "/api/roles/pools", None, 200).await;
    assert_eq!(p1["paused"], true);
    assert_eq!(p1["pause_reason"], "breaker tripped");
    let wrk1 = pool_by_role(&p1, "worker");
    assert_eq!(wrk1["active_count"], 2);
    assert_eq!(wrk1["active_principals"], json!(["w-t1-a1", "w-t2-a1"]));
    assert_eq!(wrk1["paused"], true);
    let rev1 = pool_by_role(&p1, "reviewer");
    assert_eq!(rev1["active_count"], 1);
    assert_eq!(rev1["active_principals"], json!(["reviewer-t1"]));
    assert_eq!(rev1["trace_id"], "tr-reviewer-t1-r1");
    assert_eq!(rev1["latest_run"]["trace_id"], "tr-reviewer-t1-r1");

    // Read-only file reports config_writable=false with non-empty reason and rejects POST with 403.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&real_cfg, std::fs::Permissions::from_mode(0o444)).unwrap();
        let ro_get = u.req("GET", "/api/roles/pools", None, 200).await;
        assert_eq!(ro_get["config_writable"], false);
        assert!(ro_get["config_writable_reason"].as_str().is_some_and(|s| s.contains("read-only")));
        let ro_post = u
            .http(
                "POST",
                "/api/roles/pools/worker/model",
                &[("Origin", &orig), ("Content-Type", "application/json")],
                Some(r#"{"model":"model-alpha"}"#),
            )
            .await;
        assert_eq!(ro_post.status, 403, "{}", ro_post.body());
        std::fs::set_permissions(&real_cfg, std::fs::Permissions::from_mode(0o644)).unwrap();
    }

    // Malformed TOML fails closed with 400 (never silent default).
    let good_disk = std::fs::read_to_string(&real_cfg).unwrap();
    std::fs::write(&real_cfg, "[swarm.pools.worker\nbroken =").unwrap();
    assert_eq!(u.http("GET", "/api/roles/pools", &[], None).await.status, 400);
    std::fs::write(&real_cfg, &good_disk).unwrap();
    u.end().await;

    // Server without config_path reports disabled & non-writable with reasons, rejects POST with 400.
    let u_nocfg = Ui::start_cfg("role_pools_nocfg.db", |mut c| {
        c.poll_ms = 15;
        c.config_path = None;
        c
    })
    .await;
    let nc_orig = format!("http://{}", u_nocfg.addr);
    let nc = u_nocfg.req("GET", "/api/roles/pools", None, 200).await;
    assert_eq!(nc["enabled"], false);
    assert_eq!(nc["config_writable"], false);
    assert!(nc["disabled_reason"].as_str().is_some_and(|s| !s.trim().is_empty()));
    assert!(nc["config_writable_reason"].as_str().is_some_and(|s| !s.trim().is_empty()));
    let nc_post = u_nocfg
        .http(
            "POST",
            "/api/roles/pools/worker/model",
            &[("Origin", &nc_orig), ("Content-Type", "application/json")],
            Some(r#"{"model":"model-beta"}"#),
        )
        .await;
    assert_eq!(nc_post.status, 400, "{}", nc_post.body());
    u_nocfg.end().await;

    // Protected bundle_config_path reports config_writable=false with reason and rejects POST with 403.
    let bundle_cfg = cfg_path.clone();
    let bundle_target = real_cfg.clone();
    let before_bundle = std::fs::read_to_string(&real_cfg).unwrap();
    let u_bundle = Ui::start_cfg("role_pools_bundle.db", move |mut c| {
        c.poll_ms = 15;
        c.hot_reload = false;
        c.config_path = Some(bundle_cfg);
        c.with_bundle_config_path(bundle_target)
    })
    .await;
    ensure_model_tables(&u_bundle.store).unwrap();
    upsert_models_for_provider(
        &u_bundle.store,
        &Caller::new("models"),
        "local",
        &[mk("model-alpha", "live"), mk("model-beta", "live")],
        now,
    )
    .unwrap();
    let b_orig = format!("http://{}", u_bundle.addr);
    let b_get = u_bundle.req("GET", "/api/roles/pools", None, 200).await;
    assert_eq!(b_get["enabled"], true);
    assert_eq!(b_get["config_writable"], false);
    assert!(b_get["config_writable_reason"].as_str().is_some_and(|s| s.contains("protected")));
    let b_post = u_bundle
        .http(
            "POST",
            "/api/roles/pools/worker/model",
            &[("Origin", &b_orig), ("Content-Type", "application/json")],
            Some(r#"{"model":"model-alpha"}"#),
        )
        .await;
    assert_eq!(b_post.status, 403, "protected bundle config must return 403: {}", b_post.body());
    assert_eq!(std::fs::read_to_string(&real_cfg).unwrap(), before_bundle);
    u_bundle.end().await;
}

#[tokio::test]
async fn agents_api_supports_custom_and_nested_agent_types_ui_order_and_supervisor_routing() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[swarm.supervisor]
control_handle = "supervisor:role:cos"

[roles.cos]
ui_order = -10
[roles.cos.supervisor]
can_spawn = true
dispatch_tasks = false
watchdog = false
control_handle = "supervisor:role:cos"

[roles.lead]
ui_order = 0

[agents.release-steward]
ui_order = 50
"#,
    )
    .unwrap();

    let u = Ui::start_cfg("custom_agent_types.db", |mut c| {
        c.poll_ms = 15;
        c.config_path = Some(cfg_path.clone());
        c
    })
    .await;

    // Registered types dynamically include config entries ordered by `ui_order`.
    let list0 = u.req("GET", "/api/agents", None, 200).await;
    let roles0: Vec<&str> =
        list0["roles"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    assert_eq!(roles0[0], "cos", "cos (ui_order=-10) should sort first: {roles0:?}");
    assert_eq!(roles0[1], "lead", "lead (ui_order=0) should sort second: {roles0:?}");
    assert_eq!(roles0[2], "release-steward", "release-steward (ui_order=50) third: {roles0:?}");
    let cos_meta = list0["agent_types"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "cos")
        .expect("cos in agent_types");
    assert_eq!(cos_meta["supervisor"], true);
    assert_eq!(cos_meta["builtin"], false);
    assert_eq!(cos_meta["ui_order"], -10);

    // Create custom `cos` and nested `cos/workflow-auditor` actors, plus a `worker`.
    let c_cos = u
        .req(
            "POST",
            "/api/agents",
            Some(&json!({ "id": "cos", "role": "cos", "display_name": "Chief of Staff" }).to_string()),
            201,
        )
        .await;
    assert_eq!(c_cos["agent"]["spec"]["role"], "cos");
    assert!(c_cos["agent"]["tags"].as_array().unwrap().iter().any(|t| t == "role:cos"));

    let c_aud = u
        .req(
            "POST",
            "/api/agents",
            Some(&json!({ "id": "auditor-1", "role": "cos/workflow-auditor" }).to_string()),
            201,
        )
        .await;
    assert_eq!(c_aud["agent"]["spec"]["role"], "cos/workflow-auditor");
    assert!(c_aud["agent"]["tags"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t == "role:cos/workflow-auditor"));

    u.req(
        "POST",
        "/api/agents",
        Some(&json!({ "id": "alpha-worker", "role": "worker" }).to_string()),
        201,
    )
    .await;

    // GET /api/agents orders `cos` before `alpha-worker` via `ui_order` and exposes the nested type.
    let list1 = u.req("GET", "/api/agents", None, 200).await;
    let ids: Vec<&str> = list1["agents"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["id"].as_str())
        .collect();
    assert_eq!(ids[0], "cos", "expected cos first by ui_order: {ids:?}");
    let roles1: Vec<&str> =
        list1["roles"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    assert!(roles1.contains(&"cos/workflow-auditor"), "{roles1:?}");

    // When no supervisor is live, control events fall back to configured `control_handle`.
    let stop_offline = u.req("POST", "/api/agents/auditor-1/stop", Some("{}"), 202).await;
    assert_eq!(stop_offline["event"]["target"], "supervisor:role:cos");

    // Mark both `alpha-worker` and `cos` live; `cos` wins supervisor selection and `/api/workers`
    // accepts nested `cos/workflow-auditor` with a child-id-safe principal prefix.
    for id in ["alpha-worker", "cos"] {
        impromptu_swarm::touch_actor_heartbeat_online_if(&u.store, id, || true);
    }
    let spawned = u
        .req(
            "POST",
            "/api/workers",
            Some(&json!({ "role": "cos/workflow-auditor" }).to_string()),
            202,
        )
        .await;
    assert_eq!(spawned["role"], "cos/workflow-auditor");
    assert_eq!(spawned["principal"], "worker1");
    assert_eq!(spawned["event"]["target"], "supervisor:cos");

    // PATCH accepts switching to another valid custom type and rejects malformed types.
    let patched = u
        .req(
            "PATCH",
            "/api/agents/auditor-1",
            Some(&json!({ "role": "release-steward" }).to_string()),
            200,
        )
        .await;
    assert_eq!(patched["agent"]["spec"]["role"], "release-steward");
    let orig = format!("http://{}", u.addr);
    let bad_patch = u
        .http(
            "PATCH",
            "/api/agents/auditor-1",
            &[("Origin", &orig), ("Content-Type", "application/json")],
            Some(r#"{"role":"Bad/Type"}"#),
        )
        .await;
    assert_eq!(bad_patch.status, 400);

    u.end().await;
}

#[tokio::test]
async fn models_catalog_exposes_effective_buckets_context_tiers_etag_304_and_gzip() {
    use impromptu_models::{ensure_model_tables, model_from_json, upsert_models_for_provider};

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("catalog_etag.toml");
    std::fs::write(
        &cfg_path,
        "[plugins.models]\nenabled = true\n[models]\ndefault = \"alpha-pro\"\n",
    )
    .unwrap();

    let u = Ui::start_cfg("cat_etag.db", move |mut c| {
        c.poll_ms = 15;
        c.hot_reload = false;
        c.config_path = Some(cfg_path);
        c
    })
    .await;
    let now = epoch_ms();
    let caller = impromptu_store::Caller::new("models-catalog-test");
    ensure_model_tables(&u.store).unwrap();
    let m = model_from_json(&json!({
        "id": "alpha-pro",
        "provider": "alpha",
        "tier": "flagship",
        "display_name": "Alpha Pro",
        "status": "ready",
        "available": true,
        "bucket_id": "alpha-primary",
        "surface": "api",
        "max_tokens": 1_000_000,
        "meta": {
            "bucket_key": "alpha:api:alpha-primary",
            "effective_bucket_keys": ["alpha:api:alpha-primary", "slot:alpha-shared"],
            "context_tiers": [
                {
                    "tier": "standard",
                    "max_input_tokens": 200_000,
                    "cutoff_tokens": 200_000
                },
                {
                    "tier": "long",
                    "max_input_tokens": 1_000_000,
                    "cutoff_tokens": 200_000
                }
            ]
        }
    }))
    .unwrap();
    upsert_models_for_provider(&u.store, &caller, "alpha", &[m], now).unwrap();

    // Seed 300 additional models (both available and unavailable) with source_links to verify
    // default `/api/models/catalog?include_unavailable=true` stays < 100 KB at ~300-model scale.
    let bulk: Vec<_> = (0..300)
        .map(|i| {
            model_from_json(&json!({
                "id": format!("alpha-model-{i:03}"),
                "provider": "alpha-bulk",
                "tier": if i % 3 == 0 { "flagship" } else { "usable" },
                "display_name": format!("Alpha Model {i}"),
                "status": if i % 2 == 0 { "ready" } else { "blocked" },
                "available": i % 2 == 0,
                "bucket_id": format!("pool-{}", i % 8),
                "surface": "api",
                "meta": {
                    "bucket_key": format!("alpha:api:pool-{}", i % 8),
                    "source_links": [
                        { "label": "Console", "url": format!("https://console.example.com/model/{i}/long/provenance/path") },
                        { "label": "Docs", "url": format!("https://docs.example.com/model/{i}/spec/details") }
                    ]
                }
            }))
            .unwrap()
        })
        .collect();
    upsert_models_for_provider(&u.store, &caller, "alpha-bulk", &bulk, now).unwrap();

    let extract_etag = |headers: &str| -> String {
        headers
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim().eq_ignore_ascii_case("etag").then(|| v.trim().to_string())
            })
            .expect("expected ETag header")
    };

    let r1 = raw_http(u.addr, "GET", "/api/models/catalog", &[], None).await;
    assert_eq!(r1.status, 200);
    assert!(r1.bytes.len() < 100 * 1024, "catalog payload exceeded 100 KB: {}", r1.bytes.len());
    let r_all =
        raw_http(u.addr, "GET", "/api/models/catalog?include_unavailable=true", &[], None).await;
    assert_eq!(r_all.status, 200);
    assert!(
        r_all.bytes.len() < 100 * 1024,
        "include_unavailable catalog payload exceeded 100 KB at 300 models: {}",
        r_all.bytes.len()
    );
    let v_all: Value = serde_json::from_slice(&r_all.bytes).unwrap();
    let sample_m = v_all["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "alpha-model-000")
        .unwrap();
    assert!(sample_m.get("source_links").is_none(), "default catalog omits source_links");
    assert_eq!(sample_m["sources"], json!(["models"]), "default catalog preserves sources");
    let r_full = raw_http(u.addr, "GET", "/api/models/catalog?detail=full", &[], None).await;
    assert_eq!(r_full.status, 200);
    let v_full: Value = serde_json::from_slice(&r_full.bytes).unwrap();
    let full_m = v_full["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "alpha-model-000")
        .unwrap();
    assert_eq!(full_m["source_links"].as_array().map(Vec::len), Some(2));
    let h1 = r1.headers.to_ascii_lowercase();
    assert!(h1.contains("cache-control: private, no-cache"), "headers:\n{}", r1.headers);
    assert!(h1.contains("vary:") && h1.contains("accept-encoding"), "headers:\n{}", r1.headers);
    let etag1 = extract_etag(&r1.headers);
    let v1: Value = serde_json::from_slice(&r1.bytes).unwrap();
    assert!(v1.get("quota_profiles").is_none());
    assert!(v1.get("usage_summary").is_none());
    assert!(v1.get("series").is_none());

    let alpha = v1["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "alpha-pro")
        .expect("alpha-pro in catalog");
    assert_eq!(
        alpha["effective_bucket_keys"],
        json!(["alpha:api:alpha-primary", "slot:alpha-shared"])
    );
    assert_eq!(alpha["context_tiers"].as_array().map(Vec::len), Some(2));
    assert!(alpha.get("slot_telemetry").is_none());
    assert!(alpha.get("aggregate_samples").is_none());

    // Matching If-None-Match -> 304 Not Modified with empty body.
    let r304 =
        raw_http(u.addr, "GET", "/api/models/catalog", &[("If-None-Match", &etag1)], None).await;
    assert_eq!(r304.status, 304);
    assert!(r304.bytes.is_empty(), "304 body must be empty, got {} bytes", r304.bytes.len());

    // Accept-Encoding: gzip works and compresses payload.
    let rgz =
        raw_http(u.addr, "GET", "/api/models/catalog", &[("Accept-Encoding", "gzip")], None).await;
    assert_eq!(rgz.status, 200);
    assert!(rgz.headers.to_ascii_lowercase().contains("content-encoding: gzip"));
    assert!(rgz.bytes.len() < r1.bytes.len());

    // Mutating effective_bucket_keys rotates ETag and returns 200 even with stale If-None-Match.
    let m2 = model_from_json(&json!({
        "id": "alpha-pro",
        "provider": "alpha",
        "tier": "flagship",
        "display_name": "Alpha Pro",
        "status": "ready",
        "available": true,
        "bucket_id": "alpha-primary",
        "surface": "api",
        "meta": {
            "bucket_key": "alpha:api:alpha-primary",
            "effective_bucket_keys": [
                "alpha:api:alpha-primary",
                "slot:alpha-shared",
                "slot:alpha-backup"
            ]
        }
    }))
    .unwrap();
    upsert_models_for_provider(&u.store, &caller, "alpha", &[m2], now + 1000).unwrap();

    let r2 =
        raw_http(u.addr, "GET", "/api/models/catalog", &[("If-None-Match", &etag1)], None).await;
    assert_eq!(r2.status, 200);
    let etag2 = extract_etag(&r2.headers);
    assert_ne!(etag2, etag1, "ETag must rotate when effective_bucket_keys changes");
    let v2: Value = serde_json::from_slice(&r2.bytes).unwrap();
    let alpha2 = v2["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "alpha-pro")
        .unwrap();
    assert_eq!(
        alpha2["effective_bucket_keys"],
        json!(["alpha:api:alpha-primary", "slot:alpha-shared", "slot:alpha-backup"])
    );

    u.end().await;
}

#[tokio::test]
async fn agent_stop_and_resume_lifecycle_preflight_idempotency_and_pause() {
    use impromptu_store::{format_state_node_id, human_caller, Caller, NodePutReq};
    use impromptu_swarm::{
        actor_patch_meta, actor_upsert_host_spawn, mark_actor_offline, ActorUpsertReq,
        DispatchLedger, TaskDispatchRecord, META_MANUALLY_STOPPED, PARKED_STAGE_CANARY,
        PARKED_STAGE_STOPPED, STATE_TASK_DISPATCH_PAUSE, STATE_TASK_DISPATCH_STATE,
    };

    let u = Ui::start_cfg("store_agent_lifecycle.db", |mut c| {
        c.stale_after_secs = 60;
        c.poll_ms = 15;
        c
    })
    .await;
    upsert_agent(&u.store, "lead", "lead", None, None, None);
    upsert_agent(&u.store, "standing-w", "worker", None, None, None);

    // Standing worker: stop & resume emit supervisor control events (resume reuses agent.start).
    let st_stop = u
        .req("POST", "/api/agents/standing-w/stop", Some(r#"{"reason":"pause work"}"#), 202)
        .await;
    assert_eq!(st_stop["ephemeral"], false);
    assert_eq!(st_stop["event"]["kind"], "agent.stop");
    assert_eq!(st_stop["event"]["target"], "supervisor:lead");
    assert_eq!(st_stop["event"]["payload"]["reason"], "pause work");

    let st_resume = u.req("POST", "/api/agents/standing-w/resume", Some("{}"), 202).await;
    assert_eq!(st_resume["ephemeral"], false);
    assert_eq!(st_resume["event"]["kind"], "agent.start");
    assert_eq!(st_resume["event"]["target"], "supervisor:lead");
    assert_eq!(st_resume["event"]["payload"]["resume"], true);
    assert_eq!(st_resume["paused"], false);

    // Unauthorized caller (non-human agent) is rejected on both stop and resume.
    let orig = format!("http://{}", u.addr);
    for act in ["stop", "resume"] {
        let denied = u
            .http(
                "POST",
                &format!("/api/agents/standing-w/{act}"),
                &[
                    ("Origin", &orig),
                    ("Content-Type", "application/json"),
                    ("X-Impromptu-Principal", "agent:standing-w"),
                ],
                Some("{}"),
            )
            .await;
        assert_eq!(denied.status, 403, "agent caller must be denied /{act}: {}", denied.body());
    }

    // Missing / malformed principal handling.
    u.chk("POST /api/agents/bad:id/resume {} -> 400 ;; POST /api/agents/missing-w/resume {} -> 404")
        .await;

    let lead = Caller::new("lead");
    let put_task = |id: &str, tags: Vec<&str>, body: Value| {
        u.store
            .node_put(
                &lead,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.into_iter().map(str::to_string).collect(),
                    body,
                    expected_version: None,
                },
            )
            .unwrap();
    };

    // Terminal & handed-off ephemeral workers reject stale stop and resume with 409.
    for (tid, wid, status) in [
        ("t-done", "worker-t-done", "done"),
        ("t-cancel", "worker-t-cancel", "cancelled"),
        ("t-arch", "worker-t-arch", "archived"),
        ("t-rev", "worker-t-rev", "in_review"),
        ("t-app", "worker-t-app", "approved"),
    ] {
        let stag = format!("status:{status}");
        put_task(
            tid,
            vec!["task", &stag],
            json!({ "title": tid, "status": status, "dispatched_worker": wid, "auto_dispatched": true }),
        );
        for act in ["stop", "resume"] {
            let r = u.req("POST", &format!("/api/agents/{wid}/{act}"), Some("{}"), 409).await;
            assert!(
                r["error"].as_str().unwrap_or("").contains(status),
                "expected {status} in 409 for {wid}/{act}: {r}"
            );
        }
    }

    // Already-stopped ephemeral worker: duplicate POST /stop returns 200 idempotently with no event.
    put_task(
        "t-stopped",
        vec!["task", "status:blocked", "parked"],
        json!({
            "title": "Stopped task",
            "status": "blocked",
            "parked_stage": PARKED_STAGE_STOPPED,
            "parked_reason": "Stopped by human:owner",
            "dispatched_worker": "worker-t-stopped",
            "auto_dispatched": true,
        }),
    );
    let stopped_caller = Caller::new("worker-t-stopped");
    actor_upsert_host_spawn(
        &u.store,
        &stopped_caller,
        ActorUpsertReq {
            id: Some("worker-t-stopped".into()),
            tags: vec!["role:worker".into(), "ephemeral".into(), "ephemeral_for:t-stopped".into()],
            meta: Some(json!({ "ephemeral": true, "ephemeral_for": "t-stopped" })),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
    mark_actor_offline(&u.store, "worker-t-stopped");
    actor_patch_meta(
        &u.store,
        &stopped_caller,
        "worker-t-stopped",
        [(META_MANUALLY_STOPPED.into(), Some(json!(true)))],
        None,
    )
    .unwrap();
    let mut ledger = DispatchLedger::default();
    ledger.tasks.insert(
        "t-stopped".into(),
        TaskDispatchRecord {
            parked: true,
            last_worker: Some("worker-t-stopped".into()),
            ..Default::default()
        },
    );
    let ledger_id = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    u.store
        .node_put(
            &lead,
            NodePutReq {
                id: Some(ledger_id),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ledger).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
    let seq_before = u.store.head_seq().unwrap();
    let dup_stop = u.req("POST", "/api/agents/worker-t-stopped/stop", Some("{}"), 200).await;
    assert_eq!(dup_stop["already_in_state"], true);
    assert!(dup_stop["event"].is_null());
    assert_eq!(u.store.head_seq().unwrap(), seq_before);

    // Reaped ephemeral worker on a canary-parked task with submitted_cl reports resume_stage=canary.
    put_task(
        "t-canary",
        vec!["task", "status:blocked", "parked", "circuit-open"],
        json!({
            "title": "Canary parked",
            "status": "blocked",
            "parked_stage": PARKED_STAGE_CANARY,
            "submitted_cl": 987654,
            "dispatched_workers": ["worker-t-canary"],
            "auto_dispatched": true,
        }),
    );
    let can_res = u.req("POST", "/api/agents/worker-t-canary/resume", Some("{}"), 202).await;
    assert_eq!(can_res["ephemeral"], true);
    assert_eq!(can_res["task_id"], "t-canary");
    assert_eq!(can_res["resume_stage"], "canary");
    assert_eq!(can_res["event"]["kind"], "agent.start");
    assert_eq!(can_res["event"]["payload"]["resume"], true);

    // Active global operator pause is surfaced honestly on resume.
    let pause_id = format_state_node_id("human:owner", STATE_TASK_DISPATCH_PAUSE).unwrap();
    u.store
        .node_put(
            &human_caller(),
            NodePutReq {
                id: Some(pause_id),
                tags: vec!["state".into()],
                body: json!({ "paused": true, "reason": "maintenance window" }),
                expected_version: None,
            },
        )
        .unwrap();
    let paused_res = u.req("POST", "/api/agents/worker-t-stopped/resume", Some("{}"), 202).await;
    assert_eq!(paused_res["paused"], true);
    assert_eq!(paused_res["paused_by_external_override"], true);
    assert_eq!(paused_res["pause_reason"], "maintenance window");
    assert!(
        paused_res["warning"].as_str().unwrap_or("").contains("maintenance window"),
        "expected pause warning: {paused_res}"
    );

    u.end().await;
}

#[tokio::test]
async fn role_pool_stop_resume_and_delete_endpoints() {
    use impromptu_store::{format_state_node_id, human_caller, Caller, NodePutReq};
    use impromptu_swarm::{actor_upsert_host_spawn, ActorUpsertReq, STATE_TASK_DISPATCH_PAUSE};

    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("live_swarm.toml");
    std::fs::write(
        &cfg_path,
        r#"# preserve me
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"
default_worker_role = "worker"

[agents.reviewer.config]
model = "m-rev"

[deploy.lead]
type = "lead"
principal = "lead"
lifecycle = "standing"

[deploy.reviewer]
type = "reviewer"
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 4
workspace_mode = "inherit"

[deploy.worker]
type = "worker"
lifecycle = "scoped"
binding = "task_claim"
max_concurrent = 4
workspace_mode = "none"
"#,
    )
    .unwrap();
    let cp = cfg_path.clone();
    let u = Ui::start_cfg("role_pool_lifecycle.db", move |mut c| {
        c.config_path = Some(cp);
        c.stale_after_secs = 120;
        c.poll_ms = 15;
        c
    })
    .await;
    upsert_agent(&u.store, "lead", "lead", None, None, None);
    let rev_caller = Caller::new("reviewer-t-1");
    actor_upsert_host_spawn(
        &u.store,
        &rev_caller,
        ActorUpsertReq {
            id: Some("reviewer-t-1".into()),
            tags: vec!["role:reviewer".into(), "ephemeral".into(), "pool:reviewer".into()],
            endpoints: Some(vec!["proc://reviewer-t-1".into()]),
            spec: Some(json!({ "role": "reviewer", "model": "m-rev" })),
            meta: Some(json!({ "ephemeral": true, "pool_role": "reviewer", "active_turn": true })),
            ..Default::default()
        },
        &["role:reviewer".into()],
    )
    .unwrap();

    let orig = format!("http://{}", u.addr);
    // Auth: non-human agent and untrusted provenance fail closed with 403.
    for (method, path, body) in [
        ("POST", "/api/roles/pools/reviewer/stop", Some("{}")),
        ("POST", "/api/roles/pools/reviewer/resume", Some("{}")),
        ("POST", "/api/roles/pools/reviewer/start", Some("{}")),
        ("DELETE", "/api/roles/pools/reviewer", None),
    ] {
        let agent_denied = u
            .http(
                method,
                path,
                &[("Origin", &orig), ("Content-Type", "application/json"), ("X-Impromptu-Principal", "agent:reviewer-t-1")],
                body,
            )
            .await;
        assert_eq!(agent_denied.status, 403, "{method} {path}: {}", agent_denied.body());
        let untrusted = u
            .http(
                method,
                path,
                &[("Origin", &orig), ("Content-Type", "application/json"), ("x-impromptu-provenance", "untrusted_data")],
                body,
            )
            .await;
        assert_eq!(untrusted.status, 403, "{method} {path}: {}", untrusted.body());
    }

    // Invalid action / role / standing / unknown fields fail closed.
    assert_eq!(u.http("POST", "/api/roles/pools/reviewer/bogus", &[("Origin", &orig), ("Content-Type", "application/json")], Some("{}")).await.status, 404);
    assert_eq!(u.http("POST", "/api/roles/pools/reviewer/stop", &[("Origin", &orig), ("Content-Type", "application/json")], Some(r#"{"extra":1}"#)).await.status, 400);
    assert_eq!(u.http("POST", "/api/roles/pools/lead/stop", &[("Origin", &orig), ("Content-Type", "application/json")], Some("{}")).await.status, 409);
    assert_eq!(u.http("POST", "/api/roles/pools/ghost/stop", &[("Origin", &orig), ("Content-Type", "application/json")], Some("{}")).await.status, 404);
    assert_eq!(u.http("DELETE", "/api/roles/pools/lead", &[("Origin", &orig)], None).await.status, 409);

    // Stop active reviewer pool -> 202, persists stop latch, emits agent.stop to active instance.
    let stop1 = u.req("POST", "/api/roles/pools/reviewer/stop", Some(r#"{"reason":"pause reviews"}"#), 202).await;
    assert_eq!(stop1["principal"], "pool:reviewer");
    assert_eq!(stop1["stopped"], true);
    assert_eq!(stop1["already_in_state"], false);
    assert_eq!(stop1["stopped_principals"], json!(["reviewer-t-1"]));
    assert_eq!(stop1["events"][0]["kind"], "agent.stop");
    assert_eq!(stop1["events"][0]["target"], "supervisor:lead");
    assert_eq!(stop1["events"][0]["payload"]["principal"], "reviewer-t-1");

    // Duplicate stop is idempotent (200, no duplicate agent.stop event).
    let stop2 = u.req("POST", "/api/roles/pools/reviewer/stop", Some("{}"), 200).await;
    assert_eq!(stop2["already_in_state"], true);
    assert_eq!(stop2["events"], json!([]));

    // Resume while global operator pause is active clears pool latch and surfaces honest warning.
    let pause_id = format_state_node_id("human:owner", STATE_TASK_DISPATCH_PAUSE).unwrap();
    u.store
        .node_put(
            &human_caller(),
            NodePutReq {
                id: Some(pause_id),
                tags: vec!["state".into()],
                body: json!({ "paused": true, "reason": "freeze" }),
                expected_version: None,
            },
        )
        .unwrap();
    let res1 = u.req("POST", "/api/roles/pools/reviewer/resume", Some("{}"), 200).await;
    assert_eq!(res1["stopped"], false);
    assert_eq!(res1["already_in_state"], false);
    assert_eq!(res1["paused"], true);
    assert_eq!(res1["paused_by_external_override"], true);
    assert!(res1["warning"].as_str().unwrap_or("").contains("freeze"));
    let res2 = u.req("POST", "/api/roles/pools/reviewer/start", Some("{}"), 200).await;
    assert_eq!(res2["action"], "resume");
    assert_eq!(res2["already_in_state"], true);

    // Delete active pool requires force=true (409 -> 200), stops active instance, keeps sibling config.
    let conflict = u.http("DELETE", "/api/roles/pools/reviewer", &[("Origin", &orig)], None).await;
    assert_eq!(conflict.status, 409, "{}", conflict.body());
    let del = u.req("DELETE", "/api/roles/pools/reviewer?force=true", None, 200).await;
    assert_eq!(del["deleted"], true);
    assert_eq!(del["was_active"], true);
    assert_eq!(del["stopped_principals"], json!(["reviewer-t-1"]));
    assert_eq!(del["events"][0]["kind"], "agent.stop");
    let remaining: Vec<&str> = del["snapshot"]["pools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["role"].as_str())
        .collect();
    assert_eq!(remaining, vec!["worker"]);
    let text = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(text.contains("# preserve me") && text.contains("[agents.reviewer.config]") && text.contains("[deploy.worker]"));
    assert!(!text.contains("[deploy.reviewer]"));
    assert_eq!(u.http("DELETE", "/api/roles/pools/reviewer", &[("Origin", &orig)], None).await.status, 404);

    // Read-only config still allows stop/resume in Store, while rejecting delete with 403.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cfg_path, std::fs::Permissions::from_mode(0o444)).unwrap();
        let ro_stop = u.req("POST", "/api/roles/pools/worker/stop", Some("{}"), 200).await;
        assert_eq!(ro_stop["stopped"], true);
        let ro_del = u.http("DELETE", "/api/roles/pools/worker", &[("Origin", &orig)], None).await;
        std::fs::set_permissions(&cfg_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(ro_del.status, 403, "{}", ro_del.body());
    }

    u.end().await;
}

#[tokio::test]
async fn post_api_read_rejects_unbounded_edges_and_allows_scoped_edges_with_ordered_nodes() {
    let u = Ui::start_cfg("bounded_edges.db", |c| c).await;
    u.req("POST", "/api/node", Some(r#"{"id":"msg-root","tags":["message"],"body":{"text":"root"}}"#), 201).await;
    u.req("POST", "/api/node", Some(r#"{"id":"msg-reply","tags":["message"],"body":{"text":"reply"}}"#), 201).await;
    u.req("POST", "/api/edge", Some(r#"{"src":"msg-reply","dst":"node:msg-root","kind":"replies_to"}"#), 201).await;

    for bad in [
        r#"{"Edges":{"src":null,"dst":null,"kind":null}}"#,
        r#"{"Edges":{"src":null,"dst":null,"kind":"replies_to"}}"#,
        r#"{"Edges":{"src":"","dst":"   ","kind":null}}"#,
        r#"{"Edges":{"src":null,"dst":"node: ","kind":null}}"#,
        r#"{"Snapshot":{"reads":[{"Node":{"id":"msg-root"}},{"Edges":{"src":null,"dst":null,"kind":"mentions"}}]}}"#,
    ] {
        let err = u.req("POST", "/api/read", Some(bad), 400).await;
        assert!(
            err["error"]
                .as_str()
                .unwrap_or("")
                .contains("non-empty `src` or `dst`"),
            "unexpected 400 body for {bad}: {err}"
        );
    }

    let ok = u
        .req(
            "POST",
            "/api/read",
            Some(
                r#"{"Snapshot":{"reads":[{"Edges":{"src":null,"dst":"node:msg-root","kind":"replies_to"}},{"Nodes":{"tags":["message"],"order_by":"id_desc","limit":1}}]}}"#,
            ),
            200,
        )
        .await;
    let results = ok["Snapshot"]["results"].as_array().expect("snapshot results");
    assert_eq!(results[0]["Edges"].as_array().map(Vec::len), Some(1));
    assert_eq!(results[0]["Edges"][0]["src"], "msg-reply");
    assert_eq!(results[1]["Nodes"].as_array().map(Vec::len), Some(1));
    assert_eq!(results[1]["Nodes"][0]["id"], "msg-root");

    u.end().await;
}

#[tokio::test]
async fn post_api_read_omit_body_projects_nodes_and_preserves_store_and_auth_scoping() {
    let dir = tempfile::tempdir().unwrap();
    let db1 = dir.path().join("primary.db");
    let db2 = dir.path().join("secondary.db");
    let s1 = impromptu_store::open_store_path(&db1).unwrap();
    let s2 = impromptu_store::open_store_path(&db2).unwrap();

    // Deterministic >64 KiB low-compressibility prompt to exercise the spawn_blocking path.
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut big_prompt = String::with_capacity(80 * 1024);
    while big_prompt.len() < 80 * 1024 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        big_prompt.push_str(&format!("{state:016x}"));
    }

    let owner = impromptu_store::human_caller();
    s1.commit_as(
        &owner,
        &[],
        &[
            impromptu_store::CommitOp::PutNode {
                id: Some("agent:lead".into()),
                tags: vec!["actor".into(), "agent".into(), "role:lead".into(), "standing".into()],
                owner: "human:owner".into(),
                body: json!({
                    "spec": {
                        "role": "lead",
                        "model": "model-alpha",
                        "keep_alive": true,
                        "cwd": "/work/repo",
                        "target": "local://lead",
                        "display_name": "Lead",
                        "description": "Primary coordinator",
                        "prompt": big_prompt,
                        "system_prompt": "sys-instructions",
                        "skills": ["skill-a"],
                        "tools": ["tool-a"],
                        "env": { "MODE": "test" },
                        "allowed_peers": ["worker1"],
                        "meta": { "extra": "blob" }
                    },
                    "meta": { "status": "idle", "model": "model-alpha" }
                }),
            },
            impromptu_store::CommitOp::PutNode {
                id: Some("task-1".into()),
                tags: vec!["task".into(), "omit_body".into()],
                owner: "human:owner".into(),
                body: json!({
                    "title": "Trim wire",
                    "status": "in_progress",
                    "description": "Long task description",
                    "acceptance": ["AC1"],
                    "file_scopes": ["ui/src/server.rs"]
                }),
            },
        ],
    )
    .unwrap();
    s2.commit_as(
        &owner,
        &[],
        &[impromptu_store::CommitOp::PutNode {
            id: Some("agent:sec".into()),
            tags: vec!["actor".into(), "agent".into(), "role:worker".into()],
            owner: "human:owner".into(),
            body: json!({
                "spec": {
                    "role": "worker",
                    "model": "model-beta",
                    "prompt": "secondary-secret-prompt",
                    "description": "Secondary worker"
                },
                "meta": { "status": "working" }
            }),
        }],
    )
    .unwrap();

    let uid1 = s1.sync_meta().unwrap().store_uid;
    let uid2 = s2.sync_meta().unwrap().store_uid;
    assert_ne!(uid1, uid2);

    let mut cfg = ServerConfig::new(&db1)
        .with_store("secondary", &db2)
        .with_auth_token("tok-wire-diet-test");
    cfg.port = 0;
    cfg.poll_ms = 15;
    let srv = start_server(cfg).await.unwrap();
    let u = Ui::from_parts(dir, db1, s1, srv);
    let auth = ("Authorization", "Bearer tok-wire-diet-test");

    let proj_req = json!({
        "Nodes": {
            "any_tags": ["actor", "agent"],
            "limit": 201,
            "omit_body": [
                "spec.allowed_peers", "spec.description", "spec.env", "spec.meta",
                "spec.prompt", "spec.skills", "spec.system_prompt", "spec.tools"
            ]
        }
    })
    .to_string();
    let full_req = json!({
        "Nodes": { "any_tags": ["actor", "agent"], "limit": 201 }
    })
    .to_string();

    // Unauthenticated calls (even with malformed omit_body) fail closed at auth_middleware (401).
    let unauth = raw_http(u.addr, "POST", "/api/read", &[], Some(&proj_req)).await;
    assert_eq!(unauth.status, 401);
    let unauth_bad = raw_http(
        u.addr,
        "POST",
        "/api/read",
        &[],
        Some(r#"{"Nodes":{"omit_body":"bad"}}"#),
    )
    .await;
    assert_eq!(unauth_bad.status, 401);

    // Single projected Nodes read strips heavy spec fields, keeps scalars & sync-meta headers.
    let res = raw_http(u.addr, "POST", "/api/read", &[auth], Some(&proj_req)).await;
    assert_eq!(res.status, 200, "body: {}", res.body());
    let hdrs = res.headers.to_ascii_lowercase();
    assert!(hdrs.contains(&format!("x-imp-store-uid: {}", uid1.to_ascii_lowercase())), "{hdrs}");
    assert!(hdrs.contains("x-imp-store-seq:"), "{hdrs}");
    let body: Value = serde_json::from_str(res.body()).unwrap();
    let spec = body["Nodes"][0]["body"]["spec"].as_object().expect("spec object");
    for omitted in [
        "allowed_peers",
        "description",
        "env",
        "meta",
        "prompt",
        "skills",
        "system_prompt",
        "tools",
    ] {
        assert!(!spec.contains_key(omitted), "expected spec.{omitted} omitted");
    }
    assert_eq!(spec["role"], "lead");
    assert_eq!(spec["model"], "model-alpha");
    assert_eq!(spec["keep_alive"], true);
    assert_eq!(spec["cwd"], "/work/repo");
    assert_eq!(spec["target"], "local://lead");
    assert_eq!(spec["display_name"], "Lead");
    assert_eq!(body["Nodes"][0]["body"]["meta"]["status"], "idle");

    // Gzip wire shrinks dramatically because projection runs before gzip compression.
    let full_gz = raw_http(
        u.addr,
        "POST",
        "/api/read",
        &[auth, ("Accept-Encoding", "gzip")],
        Some(&full_req),
    )
    .await;
    let proj_gz = raw_http(
        u.addr,
        "POST",
        "/api/read",
        &[auth, ("Accept-Encoding", "gzip")],
        Some(&proj_req),
    )
    .await;
    assert_eq!(full_gz.status, 200);
    assert_eq!(proj_gz.status, 200);
    assert!(full_gz.bytes.len() > 30_000, "expected large full gz, got {}", full_gz.bytes.len());
    assert!(proj_gz.bytes.len() < 2_000, "expected small projected wire, got {}", proj_gz.bytes.len());

    // Mixed Snapshot projects strictly per slot and leaves unprojected Nodes / Node untouched.
    let snap_req = json!({
        "Snapshot": {
            "reads": [
                { "Nodes": { "tags": ["task"], "omit_body": ["acceptance", "description", "file_scopes"] } },
                { "Nodes": { "tags": ["task"] } },
                { "Node": { "id": "agent:lead" } },
                { "Nodes": { "any_tags": ["actor", "agent"], "omit_body": ["spec"] } }
            ]
        }
    })
    .to_string();
    let snap_res = raw_http(u.addr, "POST", "/api/read", &[auth], Some(&snap_req)).await;
    assert_eq!(snap_res.status, 200, "body: {}", snap_res.body());
    let snap: Value = serde_json::from_str(snap_res.body()).unwrap();
    let results = snap["Snapshot"]["results"].as_array().unwrap();
    let t_slim = results[0]["Nodes"][0]["body"].as_object().unwrap();
    assert_eq!(t_slim["title"], "Trim wire");
    assert!(!t_slim.contains_key("description"));
    assert!(!t_slim.contains_key("acceptance"));
    assert!(!t_slim.contains_key("file_scopes"));
    assert_eq!(results[1]["Nodes"][0]["body"]["description"], "Long task description");
    assert_eq!(results[2]["Node"]["body"]["spec"]["prompt"].as_str().map(str::len), Some(big_prompt.len()));
    assert!(!results[3]["Nodes"][0]["body"].as_object().unwrap().contains_key("spec"));

    // GET /api/agents/{id} still returns the full spec for lazy edit hydration.
    let ag_res = raw_http(u.addr, "GET", "/api/agents/lead", &[auth], None).await;
    assert_eq!(ag_res.status, 200, "body: {}", ag_res.body());
    let ag: Value = serde_json::from_str(ag_res.body()).unwrap();
    assert_eq!(ag["agent"]["spec"]["description"], "Primary coordinator");
    assert_eq!(ag["agent"]["spec"]["prompt"].as_str().map(str::len), Some(big_prompt.len()));

    // Multi-store scoping preserved via both query param and request-body store_id.
    let sec_q = raw_http(
        u.addr,
        "POST",
        "/api/read?store_id=secondary",
        &[auth],
        Some(&proj_req),
    )
    .await;
    assert_eq!(sec_q.status, 200, "body: {}", sec_q.body());
    assert!(sec_q.headers.to_ascii_lowercase().contains(&format!("x-imp-store-uid: {}", uid2.to_ascii_lowercase())));
    let sec_qv: Value = serde_json::from_str(sec_q.body()).unwrap();
    assert_eq!(sec_qv["Nodes"].as_array().map(Vec::len), Some(1));
    assert_eq!(sec_qv["Nodes"][0]["id"], "agent:sec");
    assert!(sec_qv["Nodes"][0]["body"]["spec"].get("prompt").is_none());
    assert_eq!(sec_qv["Nodes"][0]["body"]["spec"]["model"], "model-beta");

    let sec_body_req = json!({
        "store_id": "secondary",
        "Nodes": { "any_tags": ["actor", "agent"], "omit_body": ["spec.prompt"] }
    })
    .to_string();
    let sec_b = raw_http(u.addr, "POST", "/api/read", &[auth], Some(&sec_body_req)).await;
    assert_eq!(sec_b.status, 200, "body: {}", sec_b.body());
    let sec_bv: Value = serde_json::from_str(sec_b.body()).unwrap();
    assert_eq!(sec_bv["Nodes"][0]["id"], "agent:sec");
    assert!(sec_bv["Nodes"][0]["body"]["spec"].get("prompt").is_none());
    assert_eq!(sec_bv["Nodes"][0]["body"]["spec"]["description"], "Secondary worker");

    let missing_store = raw_http(
        u.addr,
        "POST",
        "/api/read?store_id=no_such_store",
        &[auth],
        Some(&proj_req),
    )
    .await;
    assert!(matches!(missing_store.status, 400 | 404), "status={}", missing_store.status);

    // Empty omit_body and literal "omit_body" tag value pass through untouched.
    let empty_res = raw_http(
        u.addr,
        "POST",
        "/api/read",
        &[auth],
        Some(r#"{"Nodes":{"tags":["omit_body"],"omit_body":[]}}"#),
    )
    .await;
    assert_eq!(empty_res.status, 200);
    let empty_v: Value = serde_json::from_str(empty_res.body()).unwrap();
    assert_eq!(empty_v["Nodes"][0]["body"]["description"], "Long task description");
    let tag_res = raw_http(
        u.addr,
        "POST",
        "/api/read",
        &[auth],
        Some(r#"{"Nodes":{"tags":["omit_body"]}}"#),
    )
    .await;
    assert_eq!(tag_res.status, 200);
    let tag_v: Value = serde_json::from_str(tag_res.body()).unwrap();
    assert_eq!(tag_v["Nodes"][0]["body"]["description"], "Long task description");

    // Invalid omit_body payloads are rejected with 400.
    let too_many = json!({
        "Nodes": { "omit_body": (0..33).map(|i| format!("k{i}")).collect::<Vec<_>>() }
    })
    .to_string();
    let too_long = json!({
        "Nodes": { "omit_body": ["a".repeat(129)] }
    })
    .to_string();
    for bad in [
        r#"{"Nodes":{"omit_body":null}}"#,
        r#"{"Nodes":{"omit_body":"spec"}}"#,
        r#"{"Nodes":{"omit_body":[123]}}"#,
        r#"{"Nodes":{"omit_body":[""]}}"#,
        r#"{"Nodes":{"omit_body":["spec..prompt"]}}"#,
        r#"{"Nodes":{"omit_body":[".spec"]}}"#,
        r#"{"Nodes":{"omit_body":["spec."]}}"#,
        r#"{"Nodes":{"omit_body":["a.b.c.d.e"]}}"#,
        r#"{"Snapshot":{"reads":[{"Nodes":{"omit_body":["a..b"]}}]}}"#,
        too_many.as_str(),
        too_long.as_str(),
    ] {
        let r = raw_http(u.addr, "POST", "/api/read", &[auth], Some(bad)).await;
        assert_eq!(r.status, 400, "expected 400 for {bad}, got {} ({})", r.status, r.body());
    }

    u.end().await;
}
