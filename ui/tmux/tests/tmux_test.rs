use impromptu_tmux::queue::{event_matches, EventQueue};
use impromptu_tmux::web::{serve_tmux, WebConfig};
use impromptu_tmux::{
    Event, HookOutcome, LayoutKind, Popup, SplitDir, SplitNode, TmuxCmd, TmuxEngine,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

#[test]
fn queue_orders_by_priority_then_fifo_and_glob_matches() {
    let mut q = EventQueue::default();
    assert!(q.is_empty());
    q.push(Event::new("pane.low", json!(1)).with_priority(1));
    q.push(Event::new("pane.high_a", json!(2)).with_priority(10));
    q.push(Event::new("pane.high_b", json!(3)).with_priority(10));
    assert_eq!(q.len(), 3);
    assert_eq!(q.try_pop().unwrap().kind, "pane.high_a");
    assert_eq!(q.try_pop().unwrap().kind, "pane.high_b");
    assert_eq!(q.try_pop().unwrap().kind, "pane.low");
    assert!(q.is_empty());
    assert!(event_matches("*", "anything"));
    assert!(event_matches("pane.*", "pane.split"));
    assert!(!event_matches("pane.*", "window.created"));
}

#[test]
fn verbs_mutate_session_window_split_tree_and_layouts() {
    let mut eng = TmuxEngine::new();
    assert_eq!(eng.state().sessions.len(), 1);
    assert_eq!(eng.state().active_session.as_deref(), Some("s1"));
    assert_eq!(eng.state().sessions[0].windows[0].active_pane, "p1");

    // Split horizontal then vertical, verify tree + active pane.
    eng.run(TmuxCmd::parse("split-window -h -T right -k panel").unwrap()).unwrap();
    eng.run(TmuxCmd::parse("split-window -v -r 0.3 -T bottom").unwrap()).unwrap();
    let w = &eng.state().sessions[0].windows[0];
    assert_eq!(w.root.panes().len(), 3);
    assert_eq!(w.active_pane, "p3");

    // Resize, zoom toggle, swap, select-layout, clone-window, kill-pane.
    eng.run(TmuxCmd::parse("resize-pane -t p2 -r 0.7").unwrap()).unwrap();
    eng.run(TmuxCmd::parse("resize-pane -Z -t p2").unwrap()).unwrap();
    assert_eq!(eng.state().sessions[0].windows[0].zoomed_pane.as_deref(), Some("p2"));
    eng.run(TmuxCmd::parse("resize-pane -Z -t p2").unwrap()).unwrap();
    assert_eq!(eng.state().sessions[0].windows[0].zoomed_pane, None);

    eng.run(TmuxCmd::parse("swap-pane -s p1 -t p2").unwrap()).unwrap();
    assert_eq!(eng.state().sessions[0].windows[0].root.panes()[0].title, "right");

    eng.run(TmuxCmd::parse("select-layout main-vertical").unwrap()).unwrap();
    let w = &eng.state().sessions[0].windows[0];
    assert_eq!(w.layout, LayoutKind::MainVertical);
    assert!(matches!(w.root, SplitNode::Split { dir: SplitDir::Horizontal, .. }));

    let mut params = BTreeMap::new();
    params.insert("scope".into(), json!("ops"));
    eng.run(TmuxCmd::CloneWindow { source: "w1".into(), name: Some("ops".into()), params })
        .unwrap();
    assert_eq!(eng.state().sessions[0].windows.len(), 2);
    let cloned = &eng.state().sessions[0].windows[1];
    assert_eq!(cloned.name, "ops");
    assert_eq!(cloned.params["scope"], json!("ops"));
    assert_eq!(cloned.root.panes().len(), 3);
    assert_ne!(cloned.root.panes()[0].id, "p1");

    // Kill pane until window closes cleanly, plus session create/rename/switch/kill.
    eng.run(TmuxCmd::parse("new-session -s second").unwrap()).unwrap();
    eng.run(TmuxCmd::parse("rename-session -t s2 renamed").unwrap()).unwrap();
    eng.run(TmuxCmd::parse("switch-client -t s1").unwrap()).unwrap();
    assert_eq!(eng.state().active_session.as_deref(), Some("s1"));
    eng.run(TmuxCmd::parse("kill-session -t renamed").unwrap()).unwrap();
    assert_eq!(eng.state().sessions.len(), 1);
}

#[test]
fn script_parser_supports_quotes_spec_set_pane_and_floating_overlays() {
    let script = r#"
        # Declarative workspace layout
        new-session -n work
        set-pane -t p1 -k list -T "Main List" --spec '{"filter":"active"}'
        split-window -t p1 -h -r 0.35 -k detail -T "Item Detail" --spec '{"id":"x1"}'
        display-popup -T "Create Item" -k editor -w 480px -h 320px --spec '{"mode":"new"}'
        display-message -d 1500 -l ok "Saved layout"
    "#;
    let mut eng = TmuxEngine::from_script(script).unwrap();
    let panes = eng.state().sessions[0].windows[0].root.panes();
    assert_eq!(panes.len(), 2);
    assert_eq!(panes[0].kind, "list");
    assert_eq!(panes[0].title, "Main List");
    assert_eq!(panes[0].spec, json!({"filter": "active"}));
    assert_eq!(panes[1].title, "Item Detail");
    assert_eq!(panes[1].spec, json!({"id": "x1"}));

    let popup: &Popup = eng.state().popup.as_ref().expect("popup should be open");
    assert_eq!(popup.title, "Create Item");
    assert_eq!(popup.kind, "editor");
    assert_eq!(popup.spec, json!({"mode": "new"}));
    assert_eq!(popup.width.as_deref(), Some("480px"));
    assert_eq!(popup.height.as_deref(), Some("320px"));

    let msg_ev = eng
        .history()
        .iter()
        .rfind(|e| e.kind == "message.displayed")
        .expect("message.displayed event");
    assert_eq!(msg_ev.payload["text"], "Saved layout");
    assert_eq!(msg_ev.payload["level"], "ok");
    assert_eq!(msg_ev.payload["duration_ms"], 1500);

    let closed = eng.run(TmuxCmd::parse("close-popup").unwrap()).unwrap();
    assert!(eng.state().popup.is_none());
    assert!(closed.iter().any(|e| e.kind == "popup.closed"));
    // Closing an already closed popup is a no-op.
    assert!(eng.run(TmuxCmd::ClosePopup).unwrap().is_empty());
    // Unclosed quotes fail cleanly at parse time.
    assert!(TmuxCmd::parse("new-window -T \"unclosed").is_err());
}

#[test]
fn bind_and_unbind_key_manage_opaque_bindings_and_events() {
    let script = r#"
new-session -n main
bind-key -T "Split Right" "Mod+\\" split-window -h -r 0.4
bind -n Mod+k "select-pane -t p1"
bind-key -n "Mod+Shift+9" split-window -h -k metrics -T "Custom Metrics"
bind-key -n "Mod+8" display-popup -k metrics --spec '{"label":"CPU Load"}'
unbind-key Mod+missing
unbind Mod+k
"#;
    let mut eng = TmuxEngine::from_script(script).unwrap();
    let st = eng.state();
    assert_eq!(st.bindings.len(), 3);
    let b = st.bindings.get("Mod+\\").expect("Mod+\\ bound");
    assert_eq!(b.command, "split-window -h -r 0.4");
    assert_eq!(b.title.as_deref(), Some("Split Right"));

    // Multi-token commands with spaced -T titles and JSON --spec round-trip losslessly via TmuxCmd::parse.
    let split_cmd = &st.bindings["Mod+Shift+9"].command;
    assert_eq!(
        TmuxCmd::parse(split_cmd).unwrap(),
        TmuxCmd::SplitWindow {
            target: None,
            dir: SplitDir::Horizontal,
            ratio: None,
            pane_kind: Some("metrics".into()),
            pane_title: Some("Custom Metrics".into()),
            pane_spec: None,
        }
    );
    let popup_cmd = &st.bindings["Mod+8"].command;
    assert_eq!(
        TmuxCmd::parse(popup_cmd).unwrap(),
        TmuxCmd::DisplayPopup {
            title: None,
            kind: "metrics".into(),
            spec: Some(json!({"label": "CPU Load"})),
            width: None,
            height: None,
        }
    );

    eng.run(TmuxCmd::parse("unbind-key \"Mod+Shift+9\"").unwrap()).unwrap();
    eng.run(TmuxCmd::parse("unbind-key Mod+8").unwrap()).unwrap();
    let evs = eng.run(TmuxCmd::parse("unbind-key \"Mod+\\\\\"").unwrap()).unwrap();
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].kind, "binding.removed");
    assert!(eng.state().bindings.is_empty());

    // Idempotent unbind emits no event; missing chord/command fail cleanly.
    assert!(eng.run(TmuxCmd::parse("unbind-key \"Mod+\\\\\"").unwrap()).unwrap().is_empty());
    assert!(TmuxCmd::parse("bind-key Mod+k").is_err());
    assert!(TmuxCmd::parse("unbind-key").is_err());
}

#[test]
fn priority_event_queue_and_multi_handler_hooks_execute_in_order() {
    let mut eng = TmuxEngine::new();
    let trace = Arc::new(Mutex::new(Vec::<String>::new()));

    let t1 = Arc::clone(&trace);
    eng.on("pane.*", 10, move |_, ev| {
        t1.lock().unwrap().push(format!("h_low:{}", ev.kind));
        Ok(HookOutcome::default())
    });

    let t2 = Arc::clone(&trace);
    eng.on("pane.*", 50, move |_, ev| {
        t2.lock().unwrap().push(format!("h_high:{}", ev.kind));
        if ev.kind == "pane.select" {
            return Ok(HookOutcome {
                cmds: Vec::new(),
                events: vec![
                    Event::new("follow.low", json!({})).with_priority(1),
                    Event::new("follow.urgent", json!({})).with_priority(100),
                ],
            });
        }
        Ok(HookOutcome::default())
    });

    let t3 = Arc::clone(&trace);
    eng.on("follow.*", 0, move |_, ev| {
        t3.lock().unwrap().push(format!("follow:{}", ev.kind));
        Ok(HookOutcome::default())
    });

    // Declarative set-hook splits p1 when a "window.created" event fires.
    eng.set_hook("window.created", 5, "split-window -h -T auto").unwrap();

    let dispatched = eng.emit(Event::new("pane.select", json!({"pane": "p1"}))).unwrap();
    let kinds: Vec<&str> = dispatched.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds, ["pane.select", "follow.urgent", "follow.low"]);
    assert_eq!(
        *trace.lock().unwrap(),
        vec![
            "h_high:pane.select",
            "h_low:pane.select",
            "follow:follow.urgent",
            "follow:follow.low"
        ]
    );

    eng.run(TmuxCmd::parse("new-window -n hooked").unwrap()).unwrap();
    let hooked_win = eng.state().sessions[0].windows.last().unwrap();
    assert_eq!(hooked_win.name, "hooked");
    assert_eq!(hooked_win.root.panes().len(), 2);
    assert_eq!(hooked_win.root.panes()[1].title, "auto");
}

#[test]
fn infinite_hook_loop_hits_dispatch_depth_guard() {
    let mut eng = TmuxEngine::new();
    eng.on("loop.*", 0, |_, _| {
        Ok(HookOutcome { cmds: Vec::new(), events: vec![Event::new("loop.tick", json!({}))] })
    });
    let err = eng.emit(Event::new("loop.start", json!({}))).unwrap_err();
    assert!(err.contains("max depth"));
}

#[tokio::test]
async fn http_api_and_sse_stream_reflect_commands_and_events() {
    let eng = Arc::new(Mutex::new(TmuxEngine::new()));
    let srv = serve_tmux(Arc::clone(&eng), WebConfig { bind: "127.0.0.1".into(), port: 0 })
        .await
        .unwrap();
    let addr = srv.addr();

    let (st, state) = http_json(addr, "GET", "/api/state", None).await;
    assert_eq!(st, 200);
    assert_eq!(state["state"]["active_session"], "s1");

    let (st, split) =
        http_json(addr, "POST", "/api/cmd", Some(json!({"cmd": "split-window -h"}))).await;
    assert_eq!(st, 200);
    assert_eq!(split["state"]["sessions"][0]["windows"][0]["active_pane"], "p2");

    let (st, _) = http_json(addr, "POST", "/api/cmd", Some(json!({"cmd": "bogus-verb"}))).await;
    assert_eq!(st, 400);

    // Structured JSON commands with a `cmd` tag + fields must not lose fields to Text variant.
    let (st, nw) =
        http_json(addr, "POST", "/api/cmd", Some(json!({"cmd": "new-window", "name": "two"})))
            .await;
    assert_eq!(st, 200);
    let w2 = nw["state"]["sessions"][0]["windows"][1]["id"].as_str().unwrap().to_string();
    let (st, sw) =
        http_json(addr, "POST", "/api/cmd", Some(json!({"cmd": "select-window", "target": w2})))
            .await;
    assert_eq!(st, 200);
    assert_eq!(sw["state"]["sessions"][0]["active_window"], w2);

    let (st, ev_resp) = http_json(
        addr,
        "POST",
        "/api/event",
        Some(json!({"kind": "pane.submit", "priority": 20, "payload": {"pane": "p2"}})),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(ev_resp["emitted"][0]["kind"], "pane.submit");

    // Verify GET / serves HTML flex-tree shell with floating overlay layers and top-right hard
    // refresh button.
    let (st, html) = http_raw(addr, "GET", "/", None).await;
    assert_eq!(st, 200);
    assert!(
        html.contains("id=\"stage\"")
            && html.contains("id=\"popupLayer\"")
            && html.contains("id=\"toastLayer\"")
            && html.contains("id=\"floatingLayer\"")
            && html.contains("id=\"hardRefreshBtn\"")
            && html.contains("/api/cmd")
    );
    let hdr_start = html.find("<header>").unwrap();
    let hdr_end = html.find("</header>").unwrap();
    let cmd_pos = html.find("id=\"cmdForm\"").unwrap();
    let btn_pos = html.find("id=\"hardRefreshBtn\"").unwrap();
    assert!(hdr_start < cmd_pos && cmd_pos < btn_pos && btn_pos < hdr_end);

    let (st, pop) = http_json(
        addr,
        "POST",
        "/api/cmd",
        Some(json!({"cmd": "display-popup -T \"Quick Note\" -k note"})),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(pop["state"]["popup"]["kind"], "note");
    assert_eq!(pop["state"]["popup"]["title"], "Quick Note");

    let (st, msg) = http_json(
        addr,
        "POST",
        "/api/cmd",
        Some(json!({"cmd": "display-message -d 1200 \"Toast test\""})),
    )
    .await;
    assert_eq!(st, 200);
    assert!(msg["emitted"].as_array().unwrap().iter().any(|e| e["kind"] == "message.displayed"));

    let (st, clp) = http_json(addr, "POST", "/api/cmd", Some(json!({"cmd": "close-popup"}))).await;
    assert_eq!(st, 200);
    assert!(clp["state"]["popup"].is_null());

    let (st, flt) = http_json(
        addr,
        "POST",
        "/api/cmd",
        Some(json!({"cmd": "display-floating -t omni -k omni -T \"Omni\" -S '{\"width\":\"560px\"}'"})),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(flt["state"]["floating"][0]["id"], "omni");
    assert_eq!(flt["state"]["floating"][0]["kind"], "omni");
    assert_eq!(flt["state"]["floating"][0]["spec"]["width"], "560px");

    let (st, clf) =
        http_json(addr, "POST", "/api/cmd", Some(json!({"cmd": "close-floating -t omni"}))).await;
    assert_eq!(st, 200);
    assert!(clf["state"]["floating"].as_array().map(|a| a.is_empty()).unwrap_or(true));

    let (st, bk) = http_json(
        addr,
        "POST",
        "/api/cmd",
        Some(json!({"cmd": "bind-key -T \"Split Right\" Mod+\\\\ split-window -h -r 0.4"})),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(bk["state"]["bindings"]["Mod+\\"]["command"], "split-window -h -r 0.4");
    assert_eq!(bk["state"]["bindings"]["Mod+\\"]["title"], "Split Right");
    assert!(bk["emitted"].as_array().unwrap().iter().any(|e| e["kind"] == "binding.added"));

    let (st, snap) = http_json(addr, "GET", "/api/state", None).await;
    assert_eq!(st, 200);
    assert_eq!(snap["state"]["bindings"]["Mod+\\"]["command"], "split-window -h -r 0.4");

    let (st, ub) = http_json(addr, "POST", "/api/cmd", Some(json!({"cmd": "unbind-key Mod+\\\\"}))).await;
    assert_eq!(st, 200);
    assert!(ub["state"]["bindings"].is_null() || ub["state"]["bindings"].as_object().is_some_and(|m| m.is_empty()));
    assert!(ub["emitted"].as_array().unwrap().iter().any(|e| e["kind"] == "binding.removed"));

    // Live SSE check.
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            b"GET /api/events HTTP/1.1\r\nHost: localhost\r\nAccept: text/event-stream\r\n\r\n",
        )
        .await
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut header = String::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
        header.push_str(&line);
    }
    assert!(header.starts_with("HTTP/1.1 200 OK"));
    let mut chunk = vec![0u8; 512];
    let n = reader.read(&mut chunk).await.unwrap();
    let sse_text = String::from_utf8_lossy(&chunk[..n]);
    assert!(sse_text.contains("event: ready"));
    drop(reader);

    srv.shutdown().await;
}

async fn http_raw(addr: SocketAddr, method: &str, path: &str, body: Option<&str>) -> (u16, String) {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let payload = body.unwrap_or("");
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).await.unwrap();
    let raw = String::from_utf8(buf).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let code = head.lines().next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
    (code, body.to_string())
}

async fn http_json(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let b = body.map(|v| v.to_string());
    let (code, txt) = http_raw(addr, method, path, b.as_deref()).await;
    (code, serde_json::from_str(&txt).unwrap())
}

#[test]
fn floating_widgets_mount_upsert_and_close_via_script() {
    let mut eng = TmuxEngine::from_script(
        r#"
        new-session -n main
        display-floating -t omni -k omni -T "Omni" -S '{"width":"560px"}'
        display-floating -k status -T "Status"
    "#,
    )
    .unwrap();
    assert_eq!(eng.state().floating.len(), 2);
    assert_eq!(eng.state().floating[0].id, "omni");
    assert_eq!(eng.state().floating[1].id, "f1");
    assert_eq!(eng.state().floating[1].kind, "status");

    // Upsert existing floating widget by id.
    eng.run(TmuxCmd::parse("display-floating -t omni -k omni -T \"Quick Omni\"").unwrap()).unwrap();
    assert_eq!(eng.state().floating.len(), 2);
    assert_eq!(eng.state().floating[0].title, "Quick Omni");

    // Close by target id, then close all.
    eng.run(TmuxCmd::parse("close-floating -t omni").unwrap()).unwrap();
    assert_eq!(eng.state().floating.len(), 1);
    assert_eq!(eng.state().floating[0].kind, "status");

    eng.run(TmuxCmd::parse("close-floating").unwrap()).unwrap();
    assert!(eng.state().floating.is_empty());
}

#[test]
fn kill_pane_and_kill_window_restore_return_to_window() {
    let mut eng = TmuxEngine::from_script(
        r#"
        new-session -n main
        new-window -n second
        new-window -n Settings -k settings -T Settings
    "#,
    )
    .unwrap();
    let w2 = eng.state().sessions[0].windows[1].id.clone();
    let w_settings = eng.state().sessions[0].windows[2].id.clone();
    let settings_pane = eng.state().sessions[0].windows[2].root.panes()[0].id.clone();
    eng.set_window_param(&w_settings, "return_to", &w2);

    eng.run(TmuxCmd::KillPane {
        target: settings_pane,
    })
    .unwrap();
    assert_eq!(eng.state().sessions[0].windows.len(), 2);
    assert_eq!(eng.state().sessions[0].active_window.as_deref(), Some(w2.as_str()));
}

#[test]
fn from_state_roundtrip_preserves_full_tree_and_prevents_id_collisions() {
    use impromptu_tmux::TmuxState;

    let mut eng = TmuxEngine::from_script(
        r#"
        new-session -n work
        set-pane -k agents -T Agents
        split-window -h -r 0.35 -k conversation -T Chat
        new-window -n Logs -k feed -T Feed
        split-window -v -r 0.6 -k models -T Models
        resize-pane -Z
        bind-key -T "Split Right" Mod+\\ split-window -h -r 0.4
        display-floating -t scratch -k notes -T Scratch
    "#,
    )
    .unwrap();
    let w1 = eng.state().sessions[0].windows[0].id.clone();
    eng.set_window_param(&w1, "custom_tag", "pinned");

    // Strip internal counters via JSON round-trip (as if an older snapshot omitted `next_*`)
    // and confirm `TmuxEngine::from_state` restores everything and avoids ID collisions!
    let mut val = serde_json::to_value(eng.state()).unwrap();
    for k in ["next_session", "next_window", "next_pane", "next_floating"] {
        val.as_object_mut().unwrap().remove(k);
    }
    let decoded: TmuxState = serde_json::from_value(val).unwrap();
    let mut restored = TmuxEngine::from_state(decoded).expect("from_state succeeds");

    assert_eq!(restored.state().sessions.len(), 1);
    assert_eq!(restored.state().sessions[0].windows.len(), 2);
    assert_eq!(restored.state().sessions[0].windows[0].params.get("custom_tag"), Some(&json!("pinned")));
    assert!(restored.state().sessions[0].windows[1].zoomed_pane.is_some());
    assert_eq!(restored.state().floating.len(), 1);
    assert_eq!(restored.state().floating[0].id, "scratch");
    assert_eq!(restored.state().bindings["Mod+\\"].command, "split-window -h -r 0.4");

    // Subsequent splits & windows must allocate strictly fresh IDs without colliding!
    let existing_panes: std::collections::HashSet<String> = restored
        .state()
        .sessions[0]
        .windows
        .iter()
        .flat_map(|w| w.root.panes().into_iter().map(|p| p.id.clone()))
        .collect();
    let evs = restored
        .run(TmuxCmd::SplitWindow {
            target: None,
            dir: impromptu_tmux::state::SplitDir::Horizontal,
            ratio: Some(0.5),
            pane_kind: Some("tasks".into()),
            pane_title: Some("Tasks".into()),
            pane_spec: None,
        })
        .unwrap();
    let new_pane = evs
        .iter()
        .find(|e| e.kind == "pane.split")
        .and_then(|e| e.payload["pane"].as_str())
        .expect("new pane id");
    assert!(
        !existing_panes.contains(new_pane),
        "post-restore split collided with existing pane id '{new_pane}'"
    );

    // Reject empty/corrupt state cleanly.
    assert!(TmuxEngine::from_state(TmuxState::default()).is_err());
}

#[test]
fn resize_pane_with_peer_targets_exact_lca_split_in_nested_trees() {
    let mut eng = TmuxEngine::from_script(
        r#"
        new-session -n work
        set-pane -t p1 -k channels -T Channels
        split-window -t p1 -h -r 0.20 -k thread -T Thread
        split-window -t p1 -h -r 0.60 -k channel-feed -T Channel
        "#,
    )
    .unwrap();
    // Tree is Split(0.20, a: Split(0.60, p1, p3), b: p2).
    // Resizing with -t p1 -s p2 must target the outer split, NOT the inner p1|p3 split.
    eng.run(TmuxCmd::parse("resize-pane -t p1 -s p2 -r 0.65").unwrap()).unwrap();
    let w = &eng.state().sessions[0].windows[0];
    match &w.root {
        SplitNode::Split { ratio, a, .. } => {
            assert!((*ratio - 0.65).abs() < 1e-4, "outer ratio={ratio}");
            match a.as_ref() {
                SplitNode::Split { ratio: inner, .. } => {
                    assert!((*inner - 0.60).abs() < 1e-4, "inner ratio={inner}");
                }
                other => panic!("expected inner split, got {other:?}"),
            }
        }
        other => panic!("expected outer split, got {other:?}"),
    }

    // Also works for 2x2 trees where both children are splits, and JSON payload with `peer`.
    eng.run(TmuxCmd::parse("split-window -t p2 -v -r 0.30 -k notes -T Notes").unwrap()).unwrap();
    let json_cmd: TmuxCmd = serde_json::from_value(json!({
        "cmd": "resize-pane", "target": "p1", "peer": "p2", "ratio": 0.72
    }))
    .unwrap();
    eng.run(json_cmd).unwrap();
    let w = &eng.state().sessions[0].windows[0];
    match &w.root {
        SplitNode::Split { ratio, a, b, .. } => {
            assert!((*ratio - 0.72).abs() < 1e-4, "2x2 outer ratio={ratio}");
            match (a.as_ref(), b.as_ref()) {
                (SplitNode::Split { ratio: ra, .. }, SplitNode::Split { ratio: rb, .. }) => {
                    assert!((*ra - 0.60).abs() < 1e-4 && (*rb - 0.30).abs() < 1e-4);
                }
                other => panic!("expected 2x2 splits, got {other:?}"),
            }
        }
        other => panic!("expected outer split, got {other:?}"),
    }

    // Targeting p1 + p3 resizes only the inner split.
    eng.run(TmuxCmd::parse("resize-pane -t p1 -s p3 -r 0.25").unwrap()).unwrap();
    match &eng.state().sessions[0].windows[0].root {
        SplitNode::Split { ratio, a, .. } => {
            assert!((*ratio - 0.72).abs() < 1e-4);
            match a.as_ref() {
                SplitNode::Split { ratio: ra, .. } => assert!((*ra - 0.25).abs() < 1e-4),
                _ => panic!("expected inner split"),
            }
        }
        _ => panic!("expected outer split"),
    }

    // Invalid peer or same-pane peer fails cleanly.
    assert!(eng.run(TmuxCmd::parse("resize-pane -t p1 -s p1 -r 0.5").unwrap()).is_err());
    assert!(eng.run(TmuxCmd::parse("resize-pane -t p1 -s p999 -r 0.5").unwrap()).is_err());
}
