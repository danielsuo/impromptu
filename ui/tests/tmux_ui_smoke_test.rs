//! HTTP, widget bundle, overlay command, PWA, bind/auth, and live-status tests for `impromptu_ui`.

use impromptu_host::ContextTurnExt;
use crate::impromptu_ui_common::{
    http_send, http_send_with_origin, seed_tmux_ui_fixture, tmux_cmd,
};
use agent_test_common::http::raw_http;
use impromptu_store::{Caller, Handle, NodePutReq};
use impromptu_swarm::{ActorBody};
use impromptu_ui::{start_server, ServerConfig};
use serde_json::json;
use tempfile::tempdir;

#[tokio::test]
async fn impromptu_tmux_ui_renders_plugin_widgets_and_http_surfaces() {
    let fx = seed_tmux_ui_fixture().await;
    let addr = fx.addr;
    assert_eq!(fx.srv.engine().lock().unwrap().state().sessions.len(), 1);

    let (st, html, _) = http_send(addr, "GET", "/", None).await;
    assert_eq!(st, 200);
    assert!(html.contains("/widgets.js") && html.contains("TMUX_WIDGETS"));

    let (st, wjs, _) = http_send(addr, "GET", "/widgets.js", None).await;
    assert_eq!(st, 200);
    let (st, bar_floating, _) = http_send(addr, "GET", "/widgets/bar/floating.js", None).await;
    assert_eq!(st, 200);
    for w in [
        "agents",
        "agent-manager",
        "agent-detail",
        "health",
        "roadmap",
        "nodes",
        "node-detail",
        "conversation",
        "edges",
        "events",
        "models",
        "skills",
        "tags",
        "trajectory",
    ] {
        let needle_w = format!("W['{w}']");
        let needle_v = format!("registerViewWidget('{w}'");
        let needle_a = format!("registerAmWidget('{w}'");
        let needle_k = format!("kind: '{w}'");
        assert!(
            wjs.contains(&needle_w)
                || wjs.contains(&needle_v)
                || wjs.contains(&needle_a)
                || wjs.contains(&needle_k)
                || bar_floating.contains(&needle_k),
            "missing widget {w}"
        );
    }
    let (st, ag_groups, _) = http_send(addr, "GET", "/widgets/agents/groups.js", None).await;
    assert_eq!(st, 200);
    assert!(ag_groups.contains("a.offline") && ag_groups.contains("a.heartbeat_ms"));
    let (st, ag_idx, _) = http_send(addr, "GET", "/widgets/agents/index.js", None).await;
    assert_eq!(st, 200);
    let (st, st_js, _) = http_send(addr, "GET", "/widgets/store/store_widgets.js", None).await;
    assert_eq!(st, 200);
    assert!(ag_idx.contains("resolveWorkingNode") && st_js.contains("resolveNodeAgents"));
    assert!(st_js.contains("/api/reply"));

    let (st, _, store_state) = http_send(addr, "GET", "/api/state", None).await;
    let store_state = store_state.unwrap();
    assert_eq!(st, 200);
    assert_eq!(store_state["agents"].as_array().unwrap().len(), 2);
    assert!(store_state["skills"].as_array().unwrap().iter().any(|s| s["name"] == "demo-skill"));
    assert_eq!(store_state["models"].as_array().unwrap().len(), 2);
    assert_eq!(store_state["default_model"], "fast/m1");
    assert!(store_state["tags"].as_array().unwrap().iter().any(|t| t["name"] == "ui"));
    assert!(store_state["node_tags"]
        .as_array()
        .unwrap()
        .iter()
        .any(|nt| nt["node_id"] == "task-1" && nt["tag"] == "auth"));
    assert!(store_state["edges"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["src"] == "task-2" && e["dst"] == "agent:worker-b" && e["kind"] == "assigned"));

    let (st, _, tmux_state) = http_send(addr, "GET", "/tmux/api/state", None).await;
    assert_eq!(st, 200);
    let tmux_val = tmux_state.unwrap();
    let wins = tmux_val["state"]["sessions"][0]["windows"].as_array().unwrap();
    assert_eq!(wins.len(), 7);
    assert_eq!(wins[0]["name"], "Projects");
    assert_eq!(wins[1]["name"], "Impromptu");
    assert_eq!(wins[2]["name"], "Project Work");
    assert_eq!(wins[3]["name"], "Agents");
    assert_eq!(wins[4]["name"], "Models");
    assert_eq!(wins[5]["name"], "Channels");
    assert_eq!(wins[6]["name"], "Usage");
    assert_eq!(tmux_val["state"]["sessions"][0]["active_window"], "w7");
    assert_eq!(wins[5]["active_pane"], "p16");

    // Cross-origin POST /tmux/api/cmd and /tmux/api/event must be blocked (403) by CSRF middleware.
    let (st_csrf_cmd, _, _, _) = http_send_with_origin(
        addr,
        "POST",
        "/tmux/api/cmd",
        Some("https://evil.example"),
        Some(json!({"cmd": "select-pane -t p2"})),
    )
    .await;
    assert_eq!(st_csrf_cmd, 403);
    let (st_csrf_ev, _, _, _) = http_send_with_origin(
        addr,
        "POST",
        "/tmux/api/event",
        Some("https://evil.example"),
        Some(json!({"kind": "pane.select", "payload": {"pane": "p2", "agent_id": "worker-a"}})),
    )
    .await;
    assert_eq!(st_csrf_ev, 403);
    let (st_loopback, _, _, _) = http_send_with_origin(
        addr,
        "POST",
        "/tmux/api/cmd",
        Some("http://127.0.0.1"),
        Some(json!({"cmd": "select-pane -t p2"})),
    )
    .await;
    assert_eq!(st_loopback, 200);

    // Pane UX tap-and-drag guards: touch-action: none and cursor: grab scoped strictly to
    // .pane-grip (NOT whole .pane-hdr), served via pure ES2022 `/core/workspace/*`.
    let (st_ws_styles, ws_styles, _) =
        http_send(addr, "GET", "/core/workspace/styles.js", None).await;
    assert_eq!(st_ws_styles, 200);
    let (st_ws_drag, ws_drag, _) =
        http_send(addr, "GET", "/core/workspace/drag.js", None).await;
    assert_eq!(st_ws_drag, 200);
    assert!(
        ws_styles.contains("touch-action: pan-y;")
            && ws_styles.contains(".pane-grip {")
            && ws_styles.contains("cursor: grab; touch-action: none;")
            && !ws_styles
                .contains("body.has-multi-pane .pane-hdr { cursor: grab; touch-action: none; }")
            && ws_drag.contains("target.closest('.pane-grip')")
            && ws_drag.contains("'touchstart'")
            && ws_drag.contains("'selectstart'")
            && ws_drag.contains("'dragstart'")
            && ws_drag.contains("'contextmenu'")
    );

    // Trajectory widget supports skills.usage chips and per-agent streams map.
    assert!(wjs.contains("'skills.usage'") && wjs.contains("const streams = new Map()"));
    // Floating W['omni'], W['toast'], W['popup'], W['window-bar'] + IMP_NAV replace old bespoke
    // chrome.
    let (st, palette_js, _) = http_send(addr, "GET", "/widgets/palette/palette.js", None).await;
    assert_eq!(st, 200);
    let has_widget = |name: &str| {
        let nw = format!("W['{name}']");
        let nf = format!("registerFloatingWidget('{name}'");
        let nb = format!("registerBarWidget('{name}'");
        wjs.contains(&nw)
            || wjs.contains(&nf)
            || wjs.contains(&nb)
            || bar_floating.contains(&nb)
            || palette_js.contains(&format!("kind: '{name}'"))
    };
    assert!(
        has_widget("omni")
            && (wjs.contains("createComposer") || palette_js.contains("createComposer"))
    );
    assert!(
        has_widget("toast")
            && has_widget("popup")
            && has_widget("window-bar")
            && wjs.contains("IMP_NAV")
    );
    assert!(!wjs.contains("W['new-node']") && !wjs.contains("createFab"));

    // Verify /components.js & /components/<module>.js serve zero-dep Web Components.
    let (st_cjs, cjs, _) = http_send(addr, "GET", "/components.js", None).await;
    assert_eq!(st_cjs, 200);
    for tag in [
        "imp-composer",
        "imp-row",
        "imp-badge",
        "imp-dot",
        "imp-toolbar",
        "imp-stream",
        "imp-kv",
        "imp-popup",
        "imp-toast",
        "imp-fab",
    ] {
        assert!(cjs.contains(tag), "/components.js missing {tag}");
    }
    let (st_mod, mod_js, _) = http_send(addr, "GET", "/components/composer.js", None).await;
    assert_eq!(st_mod, 200);
    assert!(mod_js.contains("export class ImpComposer"));
    let (st_missing, _, _) = http_send(addr, "GET", "/components/nope.js", None).await;
    assert_eq!(st_missing, 404);

    // Floating overlay tmux verbs work over /tmux/api/cmd.
    let pop_body = tmux_cmd(addr, "display-popup -k node-detail -T \"Node Detail\"").await;
    assert_eq!(pop_body["state"]["popup"]["kind"], "node-detail");
    let flt_body = tmux_cmd(addr, "display-floating -t extra -k events -T \"Events\"").await;
    assert!(flt_body["state"]["floating"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["id"] == "extra" && f["kind"] == "events"));
    let clf_body = tmux_cmd(addr, "close-floating -t extra").await;
    assert!(!clf_body["state"]["floating"].as_array().unwrap().iter().any(|f| f["id"] == "extra"));
    let msg_body = tmux_cmd(addr, "display-message -l ok \"Created node\"").await;
    assert!(msg_body["emitted"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "message.displayed"));
    let cls_body = tmux_cmd(addr, "close-popup").await;
    assert!(cls_body["state"]["popup"].is_null());

    // Verify mobile PWA tags, responsive CSS, and static PWA endpoints.
    let (st_root, root_html, _) = http_send(addr, "GET", "/", None).await;
    assert_eq!(st_root, 200);
    assert!(root_html.contains(r#"<script type="module" src="/components.js"></script>"#));
    assert!(root_html.contains("toastHydrated"));
    assert!(root_html.contains("viewport-fit=cover"));
    assert!(root_html.contains("@media (max-width: 768px)"));
    assert!(root_html.contains(r#"rel="manifest" href="/manifest.webmanifest""#));
    assert!(root_html.contains(r#"navigator.serviceWorker.register("/sw.js""#));
    let (st_idx, idx_html, _) = http_send(addr, "GET", "/index.html", None).await;
    assert_eq!(st_idx, 200);
    assert!(idx_html.contains(r#"<title>Impromptu</title>"#));

    let (st_mf, _, mf_json) = http_send(addr, "GET", "/manifest.webmanifest", None).await;
    assert_eq!(st_mf, 200);
    assert_eq!(mf_json.unwrap()["display"], "standalone");

    let (st_sw, sw_body, _) = http_send(addr, "GET", "/sw.js", None).await;
    assert_eq!(st_sw, 200);
    assert!(sw_body.contains("url.pathname.startsWith('/tmux/')"));

    for icon in ["/icon.svg", "/icon-192.png", "/icon-512.png", "/apple-touch-icon.png"] {
        let reply = raw_http(addr, "GET", icon, &[], None).await;
        assert_eq!(reply.status, 200, "expected 200 for {icon}");
    }

    fx.srv.shutdown().await;
}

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

    let (st, agjs, _) = http_send(addr, "GET", "/widgets/agents/groups.js", None).await;
    assert_eq!(st, 200);
    let pos_off = agjs.find("if (a.offline)").expect("offline check");
    let pos_stale = agjs.find("if (a.stale)").expect("stale check");
    let pos_live = agjs.find("if (a.live_status)").expect("live_status check");
    assert!(pos_off < pos_live && pos_stale < pos_live, "offline/stale must precede live_status");
    assert!(agjs.contains("active_turn"));

    srv.shutdown().await;
}

#[tokio::test]
async fn ui_wire_respects_toml_enabled_and_allow_unauthenticated() {
    use impromptu_host::config::TRUSTED_CONFIG_PATH;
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
