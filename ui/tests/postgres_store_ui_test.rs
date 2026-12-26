//! End-to-end UI HTTP + SSE + discovery + URI-password redaction parity tests running
//! directly on a mirrored `PostgresBackend` (hermetic `FakePgDriver`, zero network).

#[path = "../../plugins/postgres_store/tests/support/mod.rs"]
mod pg_support;

use agent_test_common::http::raw_http;
use flate2::read::GzDecoder;
use impromptu_postgres_store::{mirror_store_backend_to_postgres, MirrorOptions};
use impromptu_services::{AgentServices, DiagnosticSeverity, StartupDiagnostic};
use impromptu_store::{
    Caller, CommitOp, IncomingTreeQuery, MemoryBackend, RpcStoreOpener, Store, TaggedPageQuery,
};
use impromptu_swarm::{read_marker_row_pk, TABLE_UI_READ_MARKERS};
use impromptu_ui::{
    resolve_ui_discovery_path, serve_with_hot_reload, ServerConfig, UiPeerDescriptor,
};
use pg_support::{open_fake_store, FakePgDriver};
use reqwest::Client;
use serde_json::{json, Value};
use std::io::Read;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

async fn json_req(
    addr: SocketAddr,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: Option<&Value>,
) -> (u16, String, Value) {
    let origin = format!("http://127.0.0.1:{}", addr.port());
    let mut headers = Vec::with_capacity(extra_headers.len() + 2);
    if !matches!(method, "GET" | "HEAD") {
        headers.push(("Origin", origin.as_str()));
    }
    if body.is_some() {
        headers.push(("Content-Type", "application/json"));
    }
    headers.extend_from_slice(extra_headers);
    let raw = body.map(Value::to_string);
    let resp = raw_http(addr, method, path, &headers, raw.as_deref()).await;
    let text = resp.body().to_string();
    let parsed: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("{method} {path} ({}) non-JSON: {e}: {text}", resp.status));
    (resp.status, text, parsed)
}

fn assert_no_secrets(label: &str, text: &str, secrets: &[&str]) {
    for s in secrets {
        assert!(!text.contains(s), "{label} leaked secret '{s}': {text}");
    }
}

async fn read_sse_until(
    resp: &mut reqwest::Response,
    buf: &mut String,
    timeout: Duration,
    pred: impl Fn(&str) -> bool,
    desc: &str,
) {
    let deadline = Instant::now() + timeout;
    while !pred(buf) {
        let rem = deadline.saturating_duration_since(Instant::now());
        assert!(!rem.is_zero(), "timed out waiting for SSE ({desc}); got:\n{buf}");
        let chunk = tokio::time::timeout(rem, resp.chunk())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for SSE ({desc}); got:\n{buf}"))
            .expect("sse chunk read")
            .unwrap_or_else(|| panic!("SSE closed early waiting for ({desc}); got:\n{buf}"));
        buf.push_str(&String::from_utf8_lossy(&chunk));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_backend_ui_http_sse_parity_and_uri_password_redaction() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);

    let pg_pw = "pg_live_pw_918273";
    let cfg_pw = "pg_cfg_pw_654321";
    let direct_pw = "pg_dir_pw_778899";
    let diag_pw = "pg_diag_pw_334455";
    let secrets = [pg_pw, cfg_pw, direct_pw, diag_pw];

    let scope = format!("ui_pg_{}", std::process::id());
    let dsn = format!(
        "postgres://alice:{pg_pw}@db.example.com:5432/app?sslmode=require&schema=imp_ui&scope={scope}"
    );
    let store_path = PathBuf::from(&dsn);

    // 1. Seed a compacted source store and mirror it into PostgresBackend.
    let mem = Arc::new(MemoryBackend::new());
    let src = Store::from_backend(mem.clone());
    let mut seed_ops = Vec::new();
    for i in 0..6 {
        seed_ops.push(CommitOp::EmitEvent {
            kind: "seed.tick".into(),
            actor: "human:owner".into(),
            target: format!("node:seed_{i}"),
            payload: json!({"i": i}),
        });
    }
    seed_ops.push(CommitOp::PutNode {
        id: Some("msg-mirrored-1".into()),
        tags: vec!["message".into(), "channel:main".into()],
        owner: "human:owner".into(),
        body: json!({"body": "hello from mirrored store", "author": "human:owner"}),
    });
    src.commit(&[], &seed_ops).unwrap();
    let floor = 4u64;
    src.prune_events_through(floor).unwrap();
    let src_head = src.head_seq().unwrap();

    let driver = Arc::new(FakePgDriver::new());
    let (pg_store, pg_be) = open_fake_store(driver, &dsn);
    let report = mirror_store_backend_to_postgres(
        mem.as_ref(),
        &pg_be,
        &MirrorOptions { batch_size: 3, ..Default::default() },
    )
    .unwrap();
    assert!(report.parity_ok, "{report:#?}");
    assert_eq!(pg_store.sync_meta().unwrap().events_floor_seq, floor);
    assert_eq!(pg_store.head_seq().unwrap(), src_head);

    // Initialize UI/plugin ORM tables (including `tool_grants` with logical `scope` column)
    // and verify `open_sibling` returns `Ok(None)` cleanly on remote PostgresBackend.
    assert!(pg_store.open_sibling("telemetry.db").unwrap().is_none());
    AgentServices::ensure_store_tables(&pg_store).unwrap();
    impromptu_skills::ensure_skill_tables(&pg_store).unwrap();
    impromptu_models::ensure_model_tables(&pg_store).unwrap();
    impromptu_telemetry::ensure_usage_events_tables(&pg_store).unwrap();
    impromptu_swarm::ensure_read_marker_table(&pg_store).unwrap();
    impromptu_services::tool_access::ensure_tool_grant_table(&pg_store).unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[store]\nbackend = \"postgres\"\n\n\
             [store.postgres]\n\
             target = \"postgres://alice:{cfg_pw}@db.example.com:5432/app?sslmode=require\"\n\
             direct_url = \"postgres://alice:{direct_pw}@direct.example.com:5432/app\"\n\
             schema = \"imp_ui\"\n\
             scope = \"{scope}\"\n\n\
             [ui]\nstale_after_secs = 120\n"
        ),
    )
    .unwrap();

    let mut cfg = ServerConfig::new(&store_path)
        .with_config_path(&cfg_path)
        .with_user_config_path(&cfg_path)
        .with_env_override("store.path", json!(&dsn), "IMP_POSTGRES_URL")
        .with_preopened_store(
            pg_store.clone(),
            store_path.clone(),
            Arc::new(RpcStoreOpener::default()),
        );
    cfg.port = 0;
    cfg.auth_dir = Some(tmp.path().join("auth"));
    cfg.diagnostics.push(StartupDiagnostic {
        code: "store.test".into(),
        source: format!("postgres://alice:{diag_pw}@db.example.com:5432/app"),
        severity: DiagnosticSeverity::Warning,
        message: format!("connected via postgres://alice:{diag_pw}@db.example.com:5432/app"),
        detail: Some(format!("direct=postgres://alice:{direct_pw}@direct.example.com/app")),
    });

    // Launch via `serve_with_hot_reload` so the real `.ui.json` discovery file is written.
    let disc_path = resolve_ui_discovery_path(&store_path);
    let _ = std::fs::remove_file(&disc_path);
    assert_no_secrets("discovery path", &disc_path.to_string_lossy(), &secrets);
    let srv_task = tokio::spawn(async move { serve_with_hot_reload(cfg, None).await });

    let deadline = Instant::now() + Duration::from_secs(10);
    while !disc_path.is_file() {
        if srv_task.is_finished() {
            panic!("serve_with_hot_reload exited early: {:?}", srv_task.await);
        }
        assert!(Instant::now() < deadline, "timed out waiting for discovery file");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let disc_raw = std::fs::read_to_string(&disc_path).unwrap();
    assert_no_secrets("discovery json", &disc_raw, &secrets);
    let desc: UiPeerDescriptor = serde_json::from_str(&disc_raw).unwrap();
    assert!(desc.store_path.contains("alice:<redacted>@"), "{}", desc.store_path);
    let addr: SocketAddr = format!("127.0.0.1:{}", desc.port).parse().unwrap();

    // Register an agent whose spec.args carries `--store <dsn>` (matching live
    // `imp --ui run --keep-alive` self-registration) plus a legacy actor node
    // written directly with an unredacted URI password to prove both write-time
    // and UI read-time (state, agents, SSE) redaction.
    impromptu_swarm::register_agent_spec(
        &pg_store,
        "lead",
        Some("lead"),
        &impromptu_swarm::StoreAgentSpec {
            command: Some("imp".into()),
            args: vec!["--principal".into(), "lead".into(), "--store".into(), dsn.clone()],
            cwd: None,
            model: None,
        },
        None,
    )
    .unwrap();
    let stored_lead = pg_store.node_get("agent:lead").unwrap().expect("agent:lead persisted");
    assert_no_secrets("persisted agent:lead node", &stored_lead.body.to_string(), &secrets);
    assert!(
        stored_lead.body.to_string().contains("alice:<redacted>@"),
        "expected redacted spec.args in agent:lead: {}",
        stored_lead.body
    );
    impromptu_swarm::actor_upsert(
        &pg_store,
        &Caller::new("legacy-bot"),
        impromptu_swarm::ActorUpsertReq {
            id: Some("legacy-bot".into()),
            spec: Some(json!({"args": ["--principal", "legacy-bot", "--store", &dsn]})),
            ..Default::default()
        },
    )
    .unwrap();

    // 2. Verify URI password redaction across every UI route (including gzipped /api/settings).
    for route in [
        "/api/config",
        "/api/settings",
        "/api/settings?view=values",
        "/api/settings/raw",
        "/api/state",
        "/api/state?stores=all",
        "/api/agents",
        "/api/agents/lead",
        "/api/agents/legacy-bot",
        "/api/stores",
        "/api/inspect",
        "/.well-known/impromptu",
        "/api/plugins",
        "/api/models/catalog",
    ] {
        let (st, raw, val) = json_req(addr, "GET", route, &[], None).await;
        assert_eq!(st, 200, "GET {route}: {raw}");
        assert_no_secrets(route, &raw, &secrets);
        if matches!(route, "/api/state" | "/api/state?stores=all") {
            assert!(
                val["store_path"].as_str().unwrap().contains("alice:<redacted>@"),
                "{route}: {}",
                val["store_path"]
            );
        }
        if route == "/api/inspect" {
            assert_eq!(val["store"]["exists"], json!(true));
        }
    }
    let gz_resp =
        raw_http(addr, "GET", "/api/settings", &[("Accept-Encoding", "gzip")], None).await;
    assert_eq!(gz_resp.status, 200);
    let is_gz = gz_resp.headers.to_ascii_lowercase().contains("content-encoding: gzip");
    let gz_text = if is_gz {
        let mut s = String::new();
        GzDecoder::new(gz_resp.bytes.as_slice()).read_to_string(&mut s).unwrap();
        s
    } else {
        gz_resp.body().to_string()
    };
    assert_no_secrets("GET /api/settings (gzip)", &gz_text, &secrets);

    // 3. POST /api/config round-trip preserves on-disk URI passwords, drops unchanged
    //    env-sourced runtime `store.path`, and rejects unresolved `<redacted>` placeholders.
    let (st, _, cfg_json) = json_req(addr, "GET", "/api/config", &[], None).await;
    assert_eq!(st, 200);
    assert!(
        cfg_json["config"]["store"]["postgres"]["target"]
            .as_str()
            .unwrap()
            .contains("alice:<redacted>@"),
        "{}",
        cfg_json["config"]["store"]
    );
    let mut edited = cfg_json["config"].clone();
    edited["ui"]["stale_after_secs"] = json!(180);
    let (st, save_raw, _) =
        json_req(addr, "POST", "/api/config", &[], Some(&json!({"config": edited}))).await;
    assert_eq!(st, 200, "POST /api/config: {save_raw}");
    assert_no_secrets("POST /api/config", &save_raw, &secrets);
    let disk_after = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(disk_after.contains(cfg_pw), "clobbered target pw: {disk_after}");
    assert!(disk_after.contains(direct_pw), "clobbered direct_url pw: {disk_after}");
    assert!(!disk_after.contains("<redacted>"), "wrote placeholder to disk: {disk_after}");
    assert!(!disk_after.contains(pg_pw), "wrote runtime env pw to disk: {disk_after}");

    let mut bad_cfg = edited.clone();
    bad_cfg["store"]["postgres"]["target"] =
        json!("postgres://alice:<redacted>@other.example.com:5432/app");
    let (st, bad_raw, _) =
        json_req(addr, "POST", "/api/config", &[], Some(&json!({"config": bad_cfg}))).await;
    assert_eq!(st, 400, "expected 400 for unresolved <redacted>: {bad_raw}");

    // Error responses redact URI passwords.
    let (st, err_raw, _) = json_req(
        addr,
        "POST",
        "/api/store",
        &[],
        Some(&json!({"path": "nosuch://u:err_leak_pw@host.example/db"})),
    )
    .await;
    assert!(st >= 400, "expected error status, got {st}: {err_raw}");
    assert!(!err_raw.contains("err_leak_pw"), "error leaked pw: {err_raw}");

    // 4. SSE: compacted floor emits `resync`; live stream receives new commits.
    let client = Client::new();
    let base = format!("http://{addr}");
    let mut sse_old = client
        .get(format!("{base}/api/events?since=1"))
        .send()
        .await
        .expect("connect sse old");
    assert_eq!(sse_old.status(), 200);
    let mut old_buf = String::new();
    read_sse_until(
        &mut sse_old,
        &mut old_buf,
        Duration::from_secs(5),
        |b| b.contains("event: resync"),
        "resync below events_floor_seq",
    )
    .await;
    assert_no_secrets("SSE resync", &old_buf, &secrets);
    drop(sse_old);

    let head_before = pg_store.head_seq().unwrap();
    let mut sse_live = client
        .get(format!("{base}/api/events?since={head_before}"))
        .send()
        .await
        .expect("connect sse live");
    assert_eq!(sse_live.status(), 200);
    let mut live_buf = String::new();
    read_sse_until(
        &mut sse_live,
        &mut live_buf,
        Duration::from_secs(5),
        |b| b.contains("event: ready") || b.contains("event: hello") || b.contains("data:"),
        "initial SSE frame",
    )
    .await;

    // 5. POST /api/reply with OpDedupe (201 -> 200 deduped -> 409 mismatch) + /api/ops.
    let rep_req = json!({
        "body": "live postgres root",
        "channel": "main",
        "client_op_id": "op-pg-reply-1"
    });
    let (st, raw, r1) = json_req(
        addr,
        "POST",
        "/api/reply",
        &[("idempotency-key", "op-pg-reply-1")],
        Some(&rep_req),
    )
    .await;
    assert_eq!(st, 201, "{raw}");
    assert_eq!(r1["deduped"], json!(false));
    let root_id = r1["message"]["id"].as_str().unwrap().to_string();
    let root_seq = r1["event"]["seq"].as_u64().unwrap();
    assert!(root_seq > head_before && root_seq > src_head);

    let (st, raw, r2) = json_req(addr, "POST", "/api/reply", &[], Some(&rep_req)).await;
    assert_eq!(st, 200, "{raw}");
    assert_eq!(r2["deduped"], json!(true));
    assert_eq!(r2["message"]["id"], json!(root_id));

    let (st, raw, _) = json_req(
        addr,
        "POST",
        "/api/reply",
        &[],
        Some(&json!({
            "body": "different body",
            "channel": "main",
            "client_op_id": "op-pg-reply-1"
        })),
    )
    .await;
    assert_eq!(st, 409, "{raw}");

    let (st, raw, op_st) = json_req(addr, "GET", "/api/ops/op-pg-reply-1", &[], None).await;
    assert_eq!(st, 200, "{raw}");
    assert_eq!(op_st["status"], json!("committed"));

    // Confirm live SSE delivered the new reply event and redacts URI passwords
    // in live `node.put` events (e.g. a legacy actor carrying `--store <dsn>`).
    read_sse_until(
        &mut sse_live,
        &mut live_buf,
        Duration::from_secs(5),
        |b| b.contains(&root_id),
        "live reply event over SSE",
    )
    .await;
    impromptu_swarm::actor_upsert(
        &pg_store,
        &Caller::new("legacy-sse"),
        impromptu_swarm::ActorUpsertReq {
            id: Some("legacy-sse".into()),
            spec: Some(json!({"args": ["--store", &dsn]})),
            ..Default::default()
        },
    )
    .unwrap();
    read_sse_until(
        &mut sse_live,
        &mut live_buf,
        Duration::from_secs(5),
        |b| b.contains("legacy-sse"),
        "live legacy-sse actor event over SSE",
    )
    .await;
    assert_no_secrets("SSE live", &live_buf, &secrets);
    drop(sse_live);

    // 6. Threaded reply, reactions, read markers, feed (tagged_page + incoming_tree).
    let (st, raw, child) = json_req(
        addr,
        "POST",
        "/api/reply",
        &[],
        Some(&json!({
            "body": "live postgres child",
            "channel": "main",
            "thread_id": root_id
        })),
    )
    .await;
    assert_eq!(st, 201, "{raw}");
    let child_id = child["message"]["id"].as_str().unwrap().to_string();

    let (st, raw, _) = json_req(
        addr,
        "POST",
        &format!("/api/nodes/{root_id}/reactions"),
        &[],
        Some(&json!({"reaction": "👍"})),
    )
    .await;
    assert!(matches!(st, 200 | 201), "{st}: {raw}");
    let (st, raw, _) =
        json_req(addr, "GET", &format!("/api/nodes/{root_id}/reactions"), &[], None).await;
    assert_eq!(st, 200, "{raw}");
    assert!(raw.contains("👍"), "{raw}");

    let rm_pk = read_marker_row_pk("human:owner", "channel:main");
    let (st, raw, _) = json_req(
        addr,
        "POST",
        "/api/commit",
        &[],
        Some(&json!({
            "ops": [{
                "TablePut": {
                    "table": TABLE_UI_READ_MARKERS,
                    "pk": { "Text": rm_pk },
                    "values": {
                        "principal": { "Text": "human:owner" },
                        "scope_key": { "Text": "channel:main" },
                        "last_read_seq": { "Int": root_seq as i64 }
                    },
                    "silent": true
                }
            }]
        })),
    )
    .await;
    assert!(matches!(st, 200 | 201), "{st}: {raw}");

    let (st, feed_raw, _) = json_req(addr, "GET", "/api/feed?channel=main", &[], None).await;
    assert_eq!(st, 200, "{feed_raw}");
    assert!(feed_raw.contains("msg-mirrored-1") && feed_raw.contains(&root_id), "{feed_raw}");
    let (st, tfeed_raw, _) =
        json_req(addr, "GET", &format!("/api/feed?thread_root_id={root_id}"), &[], None).await;
    assert_eq!(st, 200, "{tfeed_raw}");
    assert!(tfeed_raw.contains(&child_id), "{tfeed_raw}");

    // Direct StoreBackend active_nodes_page / query_tagged_page / query_incoming_tree checks.
    let page = pg_store.active_nodes_page(None, 2).unwrap();
    assert_eq!(page.len(), 2);
    let page2 = pg_store.active_nodes_page(Some(&page[1].id), 100).unwrap();
    assert!(page2.iter().all(|n| n.id > page[1].id));
    let tp = pg_store
        .query_tagged_page(&TaggedPageQuery {
            tag: "channel:main".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(tp.items.iter().any(|it| it.node.id == root_id));
    let tree = pg_store
        .query_incoming_tree(&IncomingTreeQuery {
            root_id: root_id.clone(),
            edge_kinds: vec![impromptu_swarm::EDGE_KIND_REPLIES_TO.to_string()],
            ..Default::default()
        })
        .unwrap();
    assert!(tree.items.iter().any(|it| it.node.id == child_id));

    // 7. Task CRUD + blob upload/read/head round-trip.
    let (st, raw, _) = json_req(
        addr,
        "POST",
        "/api/tasks",
        &[("idempotency-key", "op-pg-task-1")],
        Some(&json!({"id": "task-pg-1", "title": "Postgres UI task"})),
    )
    .await;
    assert_eq!(st, 201, "{raw}");
    let (st, raw, _) = json_req(addr, "GET", "/api/tasks", &[], None).await;
    assert_eq!(st, 200, "{raw}");
    assert!(raw.contains("task-pg-1"), "{raw}");
    let (st, raw, _) = json_req(
        addr,
        "PATCH",
        "/api/tasks/task-pg-1",
        &[],
        Some(&json!({"title": "Postgres UI task updated"})),
    )
    .await;
    assert_eq!(st, 200, "{raw}");

    let pdf = b"%PDF-1.4\n%postgres-blob\n";
    let up = client
        .post(format!("{base}/api/blobs?filename=note.pdf"))
        .header("Origin", &base)
        .header("Content-Type", "application/pdf")
        .body(pdf.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(up.status(), 201);
    let up_json: Value = up.json().await.unwrap();
    let blob_id = up_json["id"].as_str().unwrap();
    let head_r = client.head(format!("{base}/api/blobs/{blob_id}")).send().await.unwrap();
    assert_eq!(head_r.status(), 200);
    let get_r = client.get(format!("{base}/api/blobs/{blob_id}")).send().await.unwrap();
    assert_eq!(get_r.status(), 200);
    assert_eq!(get_r.bytes().await.unwrap().as_ref(), pdf);

    srv_task.abort();
    let _ = srv_task.await;
    assert!(!disc_path.exists(), "discovery file should be removed on drop");
}
