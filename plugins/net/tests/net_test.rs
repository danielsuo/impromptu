//! Behavioral tests for `core::emit` `Func`-backed `http`/`https`/`unix` handlers,
//! `impromptu-net` NDJSON/ExecPlugins ingress, multi-host placement routing, and HTTP limits.

use impromptu_turn::{ContextTurnExt, FuncToolExt, InputTurnExt};
mod placement_test;
mod watchdog_test;

use agent_test_common::{reply_calls as step, reply_text, tc, MockModel};
use impromptu_core::emit::{EmitRouter, EmitStatus};
use impromptu_core::plugin::{
    CmdField,
    EmitMsg,
    HelloParams,
    HelloReply,
    PluginManifest,
    ShutdownParams,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_EVENT_EMIT,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::{Context, Event, Output};
use impromptu_turn::ModelReply;
use impromptu_net::{
    self as net, spawn_source_watchdog_loop, BoundedFallbackCache, CachePushOutcome, CachedEvent,
    EmitMsgSink, NetEventsConfig, ServerState, SourceWatchdog, SourceWatchdogConfig,
    WatchdogSnapshot, WatchdogTransition,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio_util::sync::CancellationToken;

fn sctx(steps: Vec<Result<ModelReply, String>>) -> (Context, Arc<MockModel>) {
    let b = Arc::new(MockModel::scripted(steps));
    let mut ctx = Context::with_model(b.clone());
    impromptu_turn::Turn::default().register(&mut ctx);
    (ctx, b)
}

pub(crate) async fn http_status(a: SocketAddr, p: &str, tok: Option<&str>, b: &[u8]) -> u16 {
    let mut req = reqwest::Client::new()
        .post(format!("http://{a}{p}"))
        .timeout(Duration::from_secs(5))
        .header("Content-Type", "application/json")
        .body(b.to_vec());
    if let Some(t) = tok {
        req = req.header("Authorization", t);
    }
    req.send().await.unwrap().status().as_u16()
}

fn absolutize(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().unwrap().join(p)
    }
}

fn find_net_bin() -> PathBuf {
    if let Some(p) = option_env!("CARGO_BIN_EXE_impromptu-net") {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return absolutize(pb);
        }
    }
    let exe = std::env::current_exe().ok();
    for dir in [
        exe.as_deref().and_then(Path::parent),
        exe.as_deref().and_then(Path::parent).and_then(Path::parent),
    ]
    .into_iter()
    .flatten()
    {
        let cand = dir.join("impromptu-net");
        if cand.exists() {
            return absolutize(cand);
        }
    }
    if let Ok(td) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![PathBuf::from(td)];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.file_name().and_then(|s| s.to_str()) == Some("impromptu-net") {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate impromptu-net binary");
}

fn find_net_plugin_toml() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin.toml");
    if manifest_dir.exists() {
        return absolutize(manifest_dir);
    }
    if let Ok(td) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![PathBuf::from(td)];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.file_name().and_then(|s| s.to_str()) == Some("plugin.toml")
                        && p.parent().and_then(|d| d.file_name()).and_then(|s| s.to_str())
                            == Some("net")
                    {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate plugins/net/plugin.toml");
}

#[tokio::test] // allow_core_test
async fn net_events_routing_emit_and_http_limits() {
    let (mut ctx, b) = sctx(vec![reply_text("t1"), reply_text("t2"), reply_text("t3")]);
    net::register_emit_handlers(&mut ctx, &NetEventsConfig::default());
    let done = Arc::new(tokio::sync::Notify::new());
    let (d_src, d_cb) = (done.clone(), done.clone());
    ctx.source(move |s, stop| {
        let d_src = d_src.clone();
        async move {
            s.push(Event::new("external", json!({"source": "cli", "text": "start"})));
            tokio::select! { _ = stop.cancelled() => {} _ = d_src.notified() => {} }
        }
    });
    ctx.on("sched", ["turn.done"], move |i, _| {
        let d_cb = d_cb.clone();
        async move {
            if i.turn() == 3 {
                d_cb.notify_one();
                return Ok(Output::default());
            }
            if i.turn() != 1 {
                return Ok(Output::default());
            }
            let c = i.ctx().unwrap();
            c.emit_delayed(
                Event::new("f.d", json!({"turn": true, "text": "delayed"})),
                None,
                Duration::from_millis(40),
            )
            .await?;
            c.emit(Event::new("f.n", json!({"turn": true, "text": "immediate"})), None)
                .await?;
            Ok(Output::default())
        }
    });
    ctx.run().await.unwrap();
    {
        fn strip_now(s: &str) -> &str {
            s.rsplit_once('\n')
                .filter(|(_, tail)| tail.starts_with("now: ") && tail.ends_with(')'))
                .map_or(s, |(head, _)| head)
        }
        let reqs = b.requests.lock().unwrap();
        assert_eq!(
            (
                ctx.turn_state().turns,
                strip_now(&reqs[1].last().unwrap().content),
                strip_now(&reqs[2].last().unwrap().content),
            ),
            (3, "immediate", "delayed")
        );
    }

    // Verify EmitRouter max_event_depth bounds self-emit chains.
    let (mut lctx, _) = sctx(vec![reply_text("d0"), reply_text("d1"), reply_text("d2")]);
    lctx.emit_router().set_max_depth(2);
    net::register_emit_handlers(&mut lctx, &NetEventsConfig::default());
    let guard_errs = Arc::new(Mutex::new(Vec::new()));
    let ge = guard_errs.clone();
    lctx.on("looper", ["turn.done"], move |i, _| {
        let ge = ge.clone();
        async move {
            let c = i.ctx().unwrap();
            for _ in 0..3 {
                if let Err(e) = c
                    .emit(
                        Event::new("external", json!({"source": "s", "text": "loop"})),
                        None,
                    )
                    .await
                {
                    ge.lock().unwrap().push(e);
                }
            }
            Ok(Output::default())
        }
    });
    lctx.source(|s, _| async move {
        s.push(Event::new("external", json!({"source": "s", "text": "start"})));
        tokio::time::sleep(Duration::from_millis(50)).await;
        s.push(Event::new("shutdown", Value::Null));
    });
    lctx.run().await.unwrap();
    assert!(guard_errs.lock().unwrap().iter().any(|e| e.contains("max_event_depth (2)")));

    let tmp = tempfile::tempdir().unwrap();
    let csock = tmp.path().join("call.sock");
    let stdio_responder = tmp.path().join("stdio_echo.sh");
    std::fs::write(
        &stdio_responder,
        "#!/bin/sh\nIFS= read -r line\nid=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\ninp=$(printf '%s' \"$line\" | sed -n 's/.*\"input\":\"\\([^\"]*\\)\".*/\\1/p')\nprintf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"ok\":true,\"output\":\"%s\"}}\\n' \"${id:-1}\" \"${inp:-}\"\n",
    )
    .unwrap();
    let mut perms = std::fs::metadata(&stdio_responder).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&stdio_responder, perms).unwrap();

    let stop = CancellationToken::new();
    assert!(net::start_listeners(
        &NetEventsConfig { http_listen: Some("0.0.0.0:0".into()), ..Default::default() },
        ServerState::default(),
        stop.clone(),
    )
    .await
    .err()
    .unwrap()
    .contains("non-loopback"));

    let received_msgs = Arc::new(Mutex::new(Vec::<EmitMsg>::new()));
    let rm = received_msgs.clone();
    let msg_sink: EmitMsgSink = Arc::new(move |msg| {
        rm.lock().unwrap().push(msg);
    });
    let scfg = NetEventsConfig {
        http_listen: Some("127.0.0.1:0".into()),
        unix_listen: Some(csock.display().to_string()),
        bearer_token: Some("tok-call".into()),
        ..Default::default()
    };
    let handle = net::start_listeners(
        &scfg,
        ServerState { msg_sink: Some(msg_sink), ..Default::default() },
        stop,
    )
    .await
    .unwrap();
    for _ in 0..50 {
        if csock.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (h_u, u_u, s_u) = (
        format!("http://{}/events", handle.http_addr().unwrap()),
        format!("unix://{}", csock.display()),
        format!("stdio://{}", stdio_responder.display()),
    );

    // Wrong bearer token fails closed on HTTP & Unix.
    let mut bad_ctx = Context::default();
    net::register_emit_handlers(
        &mut bad_ctx,
        &NetEventsConfig {
            outbound_bearer_token: Some("wrong".into()),
            ..Default::default()
        },
    );
    assert!(bad_ctx
        .emit(Event::new("external", json!({"from": "bad"})), Some(&[h_u.as_str()]))
        .await
        .unwrap_err()
        .contains("401"));
    assert!(bad_ctx
        .emit(Event::new("external", json!({"from": "bad"})), Some(&[u_u.as_str()]))
        .await
        .unwrap_err()
        .contains("unauthorized"));

    // Authorized Context with `http`/`https`/`unix` + hermetic `stdio` emit handler.
    let stdio_seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let ss = stdio_seen.clone();
    let mut nc = Context::default();
    net::register_emit_handlers(
        &mut nc,
        &NetEventsConfig {
            outbound_bearer_token: Some("tok-call".into()),
            ..Default::default()
        },
    );
    nc.on_emit("stdio", move |inp, _| {
        let ss = ss.clone();
        async move {
            let script = inp.name.strip_prefix("stdio://").ok_or("missing stdio://")?;
            let mut child = tokio::process::Command::new(script)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .map_err(|e| e.to_string())?;
            let line = format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":1,\"input\":{}}}\n",
                serde_json::to_string(&inp.event.kind).unwrap()
            );
            child
                .stdin
                .take()
                .unwrap()
                .write_all(line.as_bytes())
                .await
                .map_err(|e| e.to_string())?;
            let out = child.wait_with_output().await.map_err(|e| e.to_string())?;
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            ss.lock().unwrap().push(text);
            Ok(Output::default())
        }
    });
    let receipts = nc
        .emit(
            Event::new("external", json!({"from": "fanout"})).with_priority(3),
            Some(&[h_u.as_str(), u_u.as_str(), s_u.as_str()]),
        )
        .await
        .unwrap();
    assert_eq!(receipts.len(), 3);
    assert!(receipts.iter().all(|r| r.status == EmitStatus::Sent));

    // Forked Context inherits `http`/`unix`/`stdio` emit routes while remaining detached.
    let forked = nc.fork();
    assert!(!forked.emit_router().has_live());
    forked
        .emit(Event::new("external", json!({"from": "fork"})), Some(&[h_u.as_str()]))
        .await
        .unwrap();
    assert_eq!(received_msgs.lock().unwrap().len(), 3);
    assert!(stdio_seen.lock().unwrap()[0].contains("\"output\":\"external\""));

    let addr = handle.http_addr().unwrap();
    for (p, b, w) in [
        ("/events", b"{bad".as_slice(), 400u16),
        ("/nope", b"{}", 404),
        ("/spawn", b"{}", 404),
        ("/events", &vec![b'a'; 1024 * 1024 + 64], 413),
    ] {
        assert_eq!(http_status(addr, p, Some("Bearer tok-call"), b).await, w);
    }
    let mut ts = TcpStream::connect(addr).await.unwrap();
    ts.write_all(b"GET /events HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut rs = String::new();
    std::io::Read::read_to_string(
        &mut std::io::Cursor::new({
            let mut buf = Vec::new();
            tokio::io::AsyncReadExt::read_to_end(&mut ts, &mut buf).await.unwrap();
            buf
        }),
        &mut rs,
    )
    .unwrap();
    assert!(rs.starts_with("HTTP/1.1 405 "));
    handle.shutdown().await;

    let em = net::emit_event_tool(&Arc::new(EmitRouter::default()));
    assert_eq!(&em.tool_schema().unwrap()["parameters"]["required"], &json!(["kind"]));
    let r = em
        .invoke(
            impromptu_core::Input::new("", impromptu_core::Event::new("tool", json!({"kind": "tick", "unknown": 1})), 0),
            None,
        )
        .await;
    assert!(r.unwrap_err().contains("unknown field"));

    // Calling emit_event with `targets` only (omitting `target`) must NOT inject "self".
    let tool_router = Arc::new(EmitRouter::default());
    let http_hits = Arc::new(Mutex::new(Vec::<String>::new()));
    let hh = http_hits.clone();
    tool_router.register(
        "http",
        impromptu_core::Func::on("emit.http", std::iter::empty::<&str>(), move |inp, _| {
            let hh = hh.clone();
            async move {
                hh.lock().unwrap().push(inp.name);
                Ok(Output::default())
            }
        }),
    );
    let em_targets = net::emit_event_tool(&tool_router);
    let out = em_targets
        .invoke(
            impromptu_core::Input::new("", impromptu_core::Event::new("tool", json!({"kind": "work", "targets": ["http://peer:9000/events"]})), 0),
            None,
        )
        .await
        .unwrap();
    let parsed: Value = serde_json::from_str(out.as_text().unwrap()).unwrap();
    assert_eq!(parsed["status"], "sent");
    assert_eq!(parsed["target"], "http://peer:9000/events");
    assert!(parsed.get("receipts").is_none(), "spurious extra receipt in {parsed}");
    assert_eq!(*http_hits.lock().unwrap(), vec!["http://peer:9000/events".to_string()]);
}

#[tokio::test] // allow_core_test
async fn net_ndjson_handshake_and_http_unix_emit() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("ndjson.sock");
    let cfg = NetEventsConfig {
        http_listen: Some("127.0.0.1:0".into()),
        unix_listen: Some(sock.display().to_string()),
        bearer_token: Some("tok".into()),
        ..Default::default()
    };

    let (agent_write, plugin_read) = tokio::io::duplex(8192);
    let (plugin_write, agent_read) = tokio::io::duplex(8192);
    let (bound_tx, bound_rx) = tokio::sync::oneshot::channel();
    let srv = tokio::spawn(async move {
        net::run_plugin_io_with_bound(plugin_read, plugin_write, cfg, Some(bound_tx)).await
    });

    let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel::<EmitMsg>();
    let mut host_reg = RpcRegistry::new();
    host_reg
        .register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
            let ev_tx = ev_tx.clone();
            async move {
                let _ = ev_tx.send(msg);
                Ok(())
            }
        })
        .unwrap();
    let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, host_reg);
    let reply: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test-agent".into(),
                runtime_id: 1,
                granted: vec!["events.emit".into()],
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(reply.name.as_deref(), Some("net"));
    assert_eq!(reply.rpc_version, CORE_PLUGIN_RPC_VERSION);

    let addr = bound_rx.await.unwrap().expect("expected bound http addr");
    assert_eq!(http_status(addr, "/events", None, br#"{"kind":"ping","payload":{}}"#).await, 401);
    assert_eq!(
        http_status(addr, "/events", Some("Bearer wrong"), br#"{"kind":"external"}"#).await,
        401
    );
    assert_eq!(
        http_status(
            addr,
            "/events",
            Some("Bearer tok"),
            br#"{"kind":"external","payload":{"source":"http","text":"hi"},"priority":2,"targets":["self"]}"#,
        )
        .await,
        200
    );
    let ev1 = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev1.kind, "external");
    assert_eq!(ev1.priority, 2);
    assert_eq!(ev1.targets, vec!["self"]);

    // Verify targeted `/events` message still updates SourceWatchdog heartbeat tracking.
    let wd_snap: WatchdogSnapshot =
        peer.call_typed("net/watchdog", &json!({}), None, None).await.unwrap();
    assert!(
        wd_snap
            .sources
            .iter()
            .any(|s| s.source_id == "http" && s.last_event_ms.is_some() && s.last_heartbeat_ms > 0),
        "expected SourceWatchdog to track targeted /events source 'http': {wd_snap:?}"
    );

    // Verify flat JSON `/events` body removes `parts`/`targets` keys instead of leaving `null`.
    assert_eq!(
        http_status(
            addr,
            "/events",
            Some("Bearer tok"),
            br#"{"kind":"external","source":"flat","targets":["self"],"parts":[]}"#,
        )
        .await,
        200
    );
    let ev_flat = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev_flat.targets, vec!["self"]);
    assert!(ev_flat.payload.get("parts").is_none(), "stale null parts in {}", ev_flat.payload);
    assert!(ev_flat.payload.get("targets").is_none(), "stale null targets in {}", ev_flat.payload);

    let mut us = UnixStream::connect(&sock).await.unwrap();
    us.write_all(b"{\"kind\":\"external\",\"payload\":{\"text\":\"bad\"},\"token\":\"wrong\"}\n")
        .await
        .unwrap();
    let mut r_bad = String::new();
    BufReader::new(&mut us).read_line(&mut r_bad).await.unwrap();
    assert!(r_bad.contains("\"ok\":false"));

    us.write_all(
        b"{\"kind\":\"external\",\"payload\":{\"source\":\"unix\",\"text\":\"u\"},\"token\":\"tok\",\"priority\":1}\n",
    )
    .await
    .unwrap();
    let mut r_ok = String::new();
    BufReader::new(&mut us).read_line(&mut r_ok).await.unwrap();
    assert!(r_ok.contains("\"ok\":true"));

    let ev2 = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev2.kind, "external");
    assert_eq!(ev2.priority, 1);

    peer.notify(METHOD_PLUGIN_SHUTDOWN, serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap())
        .await
        .unwrap();
    drop(peer);
    srv.await.unwrap().unwrap();
}

#[tokio::test] // allow_core_test
async fn net_plugin_toml_e2e_exec_plugins_ingress() {
    let tmp = tempfile::tempdir().unwrap();
    let net_bin = find_net_bin();
    let manifest_raw = std::fs::read_to_string(find_net_plugin_toml()).unwrap();
    let parsed_manifest: PluginManifest = toml::from_str(&manifest_raw).unwrap();
    assert_eq!(parsed_manifest.name.as_deref(), Some("net"));
    assert!(
        matches!(parsed_manifest.cmd, Some(CmdField::Args(ref v)) if v == &["impromptu-net"])
    );
    assert_eq!(parsed_manifest.handshake, Some(true));
    assert_eq!(parsed_manifest.emits, vec!["external", "net.request.before"]);
    assert_eq!(
        parsed_manifest.groups.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(),
        vec!["net", "safe_net"]
    );
    let raw_toml: toml::Value = toml::from_str(&manifest_raw).unwrap();
    let sources = raw_toml["sources"].as_array().expect("[[sources]] in plugin.toml");
    assert_eq!(sources[0]["name"].as_str(), Some("listener"));

    let pdir = tmp.path().join("net-plugin");
    std::fs::create_dir_all(&pdir).unwrap();
    let patched_manifest = manifest_raw.replace(
        "cmd = [\"impromptu-net\"]",
        &format!("cmd = [{}]", serde_json::to_string(&net_bin.to_string_lossy()).unwrap()),
    );
    std::fs::write(pdir.join("plugin.toml"), patched_manifest).unwrap();

    // Reserve an ephemeral port for the child HTTP /events listener (retry if claimed by parallel test).
    let sock = tmp.path().join("agent.sock");
    let cfg_p = tmp.path().join("config.toml");
    let state_dir = tmp.path().join("state");
    let cfg_dir = tmp.path().join("cfg");
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let mut http_addr = None;
    let mut oop = None;
    let mut last_err = String::new();
    for _ in 0..3 {
        let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cand_addr = probe.local_addr().unwrap();
        drop(probe);
        let _ = std::fs::remove_file(&sock);

        std::fs::write(
            &cfg_p,
            format!(
                "[plugins]\npaths = [{}]\n\n[plugins.net]\nallow = [\"events.emit\"]\n\n[net-events]\nunix_listen = \"{}\"\nhttp_listen = \"{}\"\nbearer_token = \"tok\"\noutbound_bearer_token = \"tok\"\nemit_tool = true\n",
                serde_json::to_string(&pdir.to_string_lossy()).unwrap(),
                sock.display(),
                cand_addr,
            ),
        )
        .unwrap();

        let mut extra_env = BTreeMap::new();
        extra_env.insert("IMP_CONFIG_PATH".into(), cfg_p.to_string_lossy().into_owned());
        extra_env.insert("IMP_STATE_DIR".into(), state_dir.to_string_lossy().into_owned());
        extra_env.insert("XDG_STATE_HOME".into(), state_dir.to_string_lossy().into_owned());
        extra_env.insert("XDG_CONFIG_HOME".into(), cfg_dir.to_string_lossy().into_owned());
        let mut candidate =
            ExecPlugins::load_from_config(Some(&cfg_p)).unwrap().with_extra_env(extra_env);
        match candidate.prepare().await {
            Ok(()) => {
                http_addr = Some(cand_addr);
                oop = Some(candidate);
                break;
            }
            Err(e) => last_err = e,
        }
    }
    let http_addr = http_addr.unwrap_or_else(|| panic!("ExecPlugins::prepare failed: {last_err}"));
    let oop = oop.unwrap();
    assert!(oop.has_persistent_children());

    let ev = |id, t: &str, s, p: Value| {
        tc(
            id,
            "emit_event",
            json!({"target": t, "kind": "external", "payload": {"source": "p", "text": s}, "priority": p}),
        )
    };
    let (mut ectx, _) = sctx(vec![
        step(vec![
            ev("bad1", "bogus://x", "x", json!(0)),
            ev("u1", &format!("unix://{}", sock.display()), "u", json!(true)),
        ]),
        reply_text("u ok"),
        step(vec![ev("h1", &format!("http://{http_addr}/events"), "h", json!(2))]),
        reply_text("h ok"),
        reply_text("done"),
    ]);
    ectx.set_trusted("config_path", cfg_p.to_string_lossy().into_owned());
    let net_cfg = net::load_net_config(&ectx);
    net::wire_client(&mut ectx, &net_cfg, false);
    ectx = ectx.with(|c| oop.register(c));
    ectx.on("closer", ["turn.done"], |i, _| async move {
        Ok(Output {
            emit: (i.turn() == 3)
                .then(|| Event::new("shutdown", Value::Null))
                .into_iter()
                .collect(),
            ..Default::default()
        })
    });

    let (tx, rx) = tokio::sync::oneshot::channel();
    let tx = Arc::new(Mutex::new(Some(tx)));
    let sock_s = sock.clone();
    ectx.source(move |sink, _| {
        let (sock_s, tx) = (sock_s.clone(), tx.clone());
        async move {
            for _ in 0..100 {
                if sock_s.exists() && TcpStream::connect(http_addr).await.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let mut us = UnixStream::connect(&sock_s).await.unwrap();
            us.write_all(
                b"{\"kind\":\"external\",\"payload\":{\"text\":\"bad\"},\"token\":\"wrong\"}\n",
            )
            .await
            .unwrap();
            let mut r = String::new();
            BufReader::new(&mut us).read_line(&mut r).await.unwrap();
            let taken = tx.lock().unwrap().take();
            if let Some(tx) = taken {
                let _ = tx.send((
                    r.contains("\"ok\":true"),
                    http_status(http_addr, "/events", None, br#"{"kind":"ping","payload":{}}"#)
                        .await,
                    http_status(
                        http_addr,
                        "/events",
                        Some("Bearer wrong"),
                        br#"{"kind":"external","payload":{"text":"bad"}}"#,
                    )
                    .await,
                    http_status(
                        http_addr,
                        "/events",
                        Some("Bearer tok"),
                        br#"{"kind":"ping","payload":{}}"#,
                    )
                    .await,
                ));
            }
            sink.push(Event::new("external", json!({"source": "driver", "text": "begin"})));
        }
    });
    ectx.run().await.unwrap();
    assert_eq!((rx.await.unwrap(), ectx.turn_state().turns), ((false, 401, 401, 200), 3));
    let res = ectx.turn_state().messages.iter().find(|m| !m.results.is_empty()).unwrap().results.clone();
    assert!(
        res[0]
            .output
            .as_ref()
            .unwrap_err()
            .contains("no emit handler registered for target 'bogus://x'")
            && res[1].output.is_ok()
    );
}

