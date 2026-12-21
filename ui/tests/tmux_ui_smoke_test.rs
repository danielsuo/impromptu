//! HTTP, widget bundle, overlay command, PWA, bind/auth, and live-status tests for `impromptu_ui`.

use impromptu_turn::ContextTurnExt;
use crate::impromptu_ui_common::http_send;
use impromptu_store::{Caller, Handle, NodePutReq};
use impromptu_swarm::{ActorBody};
use impromptu_ui::{start_server, ServerConfig};
use serde_json::json;
use tempfile::tempdir;

#[tokio::test]
async fn start_impromptu_ui_rejects_non_loopback_bind_without_allow_remote() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = ServerConfig::new(dir.path().join("store.db"));
    cfg.bind = "0.0.0.0".into();
    cfg.port = 0;
    cfg.allow_remote = false;
    let err = match start_server(cfg).await {
        Ok(_) => panic!("expected non-loopback bind without allow_remote to fail"),
        Err(e) => e,
    };
    assert!(err.contains("allow-remote"), "unexpected error: {err}");
}

#[tokio::test]
async fn start_impromptu_ui_rejects_remote_without_auth_token() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = ServerConfig::new(dir.path().join("store.db"));
    cfg.bind = "0.0.0.0".into();
    cfg.port = 0;
    cfg.allow_remote = true;
    let err = match start_server(cfg).await {
        Ok(_) => panic!("expected allow_remote without auth_token to fail"),
        Err(e) => e,
    };
    assert!(err.contains("auth token"), "unexpected error: {err}");
}

#[tokio::test]
async fn active_turn_agent_reports_working_live_status_and_respects_offline_stale() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("live_status.db");
    let store = impromptu_store::open_store_path(&db).unwrap();
    let now = store.now_ms();
    let put = |id: &str, wo: Option<&str>, active: bool, offline: bool, hb: i64| {
        let mut meta = json!({"model": "fast/m"});
        if active {
            meta["active_turn"] = json!(true);
        }
        let mut tags = vec!["actor".into(), "agent".into(), "role:worker".into()];
        if offline {
            tags.push("offline".into());
        }
        let aid = format!("agent:{id}");
        store
            .node_put(
                &impromptu_store::human_caller(),
                NodePutReq {
                    id: Some(aid.clone()),
                    tags,
                    body: serde_json::to_value(ActorBody {
                        endpoints: Vec::new(),
                        spec: json!({}),
                        meta,
                        heartbeat_ms: Some(hb),
                    })
                    .unwrap(),
                    expected_version: None,
                },
            )
            .unwrap();
        if let Some(target) = wo {
            store
                .edge_put_kind(&Caller::new(id), &aid, &Handle::Node(target.into()), "working_on")
                .unwrap();
        }
    };
    put("lead-busy", None, true, false, now);
    put("chat-idle", None, false, false, now);
    put("w-task", Some("task-1"), false, false, now);
    put("w-off", None, true, true, now);
    put("w-stale", None, true, false, 1);

    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    cfg.stale_after_secs = 60;
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    let (st, _, state) = http_send(addr, "GET", "/api/state", None).await;
    assert_eq!(st, 200);
    let state = state.unwrap();
    let by_id = |id: &str| {
        state["agents"].as_array().unwrap().iter().find(|a| a["id"] == id).unwrap().clone()
    };
    assert_eq!(by_id("lead-busy")["live_status"], "working");
    assert_eq!(by_id("chat-idle")["live_status"], "idle");
    assert_eq!(by_id("w-task")["live_status"], "working");
    assert_eq!(by_id("w-off")["live_status"], "offline");
    assert_eq!(by_id("w-stale")["live_status"], "stale");

    srv.shutdown().await;
}

#[tokio::test]
async fn ui_wire_respects_toml_enabled_and_allow_unauthenticated() {
    use impromptu_core::config::TRUSTED_CONFIG_PATH;
    use impromptu_core::Context;
    use impromptu_ui::Ui;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    let dir = tempdir().unwrap();
    let db = dir.path().join("cfg_wire.db");
    let _ = impromptu_store::open_store_path(&db).unwrap();

    // Default / enabled=false keeps embedded UI off when --ui and --ui-port are omitted.
    let cfg_off = dir.path().join("off.toml");
    std::fs::write(&cfg_off, "[ui]\nenabled = false\n").unwrap();
    let mut ctx_off = Context::default();
    ctx_off.set_trusted(TRUSTED_CONFIG_PATH, cfg_off.to_string_lossy().as_ref());
    let (bg_off, srv_off) =
        Ui::wire(Some(Ui::auto_disabled()), false, None, Some(&db), Some(&db), false, &mut ctx_off)
            .await
            .unwrap();
    assert!(!bg_off && srv_off.is_none());

    // [ui].enabled = true starts embedded UI using [ui] bind/allow_remote/allow_unauthenticated.
    let cfg_on = dir.path().join("on.toml");
    std::fs::write(
        &cfg_on,
        "[ui]\nenabled = true\nbind = \"0.0.0.0\"\nport = 0\nallow_remote = true\nallow_unauthenticated = true\n",
    )
    .unwrap();
    let mut ctx_on = Context::default();
    ctx_on.set_trusted(TRUSTED_CONFIG_PATH, cfg_on.to_string_lossy().as_ref());
    let (bg_on, srv_on) =
        Ui::wire(Some(Ui::auto_disabled()), false, None, Some(&db), Some(&db), false, &mut ctx_on)
            .await
            .unwrap();
    assert!(!bg_on);
    let srv_on = srv_on.expect("[ui].enabled = true should start embedded UI");
    let local_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), srv_on.addr().port());
    let (st, _, _) = http_send(local_addr, "GET", "/api/state", None).await;
    assert_eq!(st, 200);
    srv_on.shutdown().await;
}
