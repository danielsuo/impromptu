//! Behavioral tests for `core::emit` `Func`-backed `http`/`https`/`unix` handlers,
//! `impromptu-net` NDJSON/OOP subprocess ingress, and HTTP limits.

mod tailscale_whois_test;
mod watchdog_test;

use impromptu_core::emit::{EmitRouter, EmitStatus};
use impromptu_core::plugin::{
    parse_plugin_manifest_str,
    CmdField,
    EmitMsg,
    HelloParams,
    HelloReply,
    PluginManifest,
    PluginPolicyConfig,
    ShutdownParams,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_EVENT_EMIT,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::tool::{ContextToolExt, FuncToolExt, ToolInvocation, ToolOutcome};
use impromptu_core::{Context, Event, EventQueue, Output};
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
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio_util::sync::CancellationToken;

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
    panic!("could not locate packages/net/plugin.toml");
}

#[tokio::test] // allow_core_test
async fn net_events_routing_emit_and_http_limits() {
    let mut ctx = Context::new();
    net::register_emit_handlers(&mut ctx, &NetEventsConfig::default());
    let done = Arc::new(tokio::sync::Notify::new());
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let (d_src, d_cb, seen_cb) = (done.clone(), done.clone(), seen.clone());
    ctx.source(move |s, stop| {
        let d_src = d_src.clone();
        async move {
            s.push(Event::new("external", json!({"source": "cli", "text": "start"})));
            tokio::select! { _ = stop.cancelled() => {} _ = d_src.notified() => {} }
        }
    });
    ctx.on("sched", ["external", "f.n", "f.d"], move |i, _| {
        let d_cb = d_cb.clone();
        let seen_cb = seen_cb.clone();
        async move {
            let text = i.event.payload["text"].as_str().unwrap_or("").to_string();
            let step_idx = {
                let mut g = seen_cb.lock().unwrap();
                g.push(text);
                g.len()
            };
            if step_idx == 3 {
                d_cb.notify_one();
                return Ok(Output::default());
            }
            if step_idx != 1 {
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
    assert_eq!(
        *seen.lock().unwrap(),
        vec!["start".to_string(), "immediate".to_string(), "delayed".to_string()]
    );

    // Verify EmitRouter max_event_depth bounds self-emit chains.
    let mut lctx = Context::new();
    lctx.emit_router().set_max_depth(2);
    net::register_emit_handlers(&mut lctx, &NetEventsConfig::default());
    let guard_errs = Arc::new(Mutex::new(Vec::new()));
    let ge = guard_errs.clone();
    lctx.on("looper", ["external"], move |i, _| {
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
    std::fs::write(pdir.join("plugin.toml"), &patched_manifest).unwrap();
    let policy = PluginPolicyConfig {
        allow: Some(vec!["events.emit".into()]),
        ..Default::default()
    };
    let (spec, enabled) =
        parse_plugin_manifest_str("net", &pdir, &patched_manifest, Some(&policy)).unwrap();
    assert!(enabled && !spec.cmd.is_empty());
    let allowed_emits = parsed_manifest.emits.clone();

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

        let mut extra_env: BTreeMap<String, String> = BTreeMap::new();
        extra_env.insert("IMP_CONFIG_PATH".into(), cfg_p.to_string_lossy().into_owned());
        extra_env.insert("IMP_STATE_DIR".into(), state_dir.to_string_lossy().into_owned());
        extra_env.insert("XDG_STATE_HOME".into(), state_dir.to_string_lossy().into_owned());
        extra_env.insert("XDG_CONFIG_HOME".into(), cfg_dir.to_string_lossy().into_owned());
        let mut child = match tokio::process::Command::new(&spec.cmd[0])
            .args(&spec.cmd[1..])
            .envs(&extra_env)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        let child_stdin = child.stdin.take().expect("child stdin");
        let child_stdout = child.stdout.take().expect("child stdout");
        let (ev_tx, ev_rx) = tokio::sync::mpsc::unbounded_channel::<EmitMsg>();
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
        let peer = RpcPeer::spawn(BufReader::new(child_stdout), child_stdin, host_reg);
        let hello = peer
            .call_typed::<HelloParams, HelloReply>(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: CORE_PLUGIN_RPC_VERSION,
                    agent_id: "test-agent".into(),
                    runtime_id: 1,
                    granted: vec!["events.emit".into()],
                    ..Default::default()
                },
                Some(Duration::from_secs(5)),
                None,
            )
            .await;
        match hello {
            Ok(reply) => {
                assert_eq!(reply.rpc_version, CORE_PLUGIN_RPC_VERSION);
                assert_eq!(reply.name.as_deref(), Some("net"));
                http_addr = Some(cand_addr);
                oop = Some((child, peer, ev_rx));
                break;
            }
            Err(e) => {
                last_err = e.to_string();
                drop(peer);
                let _ = child.kill().await;
            }
        }
    }
    let http_addr =
        http_addr.unwrap_or_else(|| panic!("impromptu-net OOP handshake failed: {last_err}"));
    let (mut oop_child, oop_peer, oop_ev_rx) = oop.unwrap();
    assert!(oop_child.try_wait().unwrap().is_none());

    let ev = |id: &str, t: &str, s: &str, p: Value| ToolInvocation {
        id: id.into(),
        name: "emit_event".into(),
        args: json!({"target": t, "kind": "external", "payload": {"source": "p", "text": s}, "priority": p}),
    };
    let mut ectx = Context::new();
    ectx.set_trusted("config_path", cfg_p.to_string_lossy().into_owned());
    let net_cfg = net::load_net_config(&ectx);
    net::wire_client(&mut ectx, &net_cfg, false);
    let oop_ev_rx = Arc::new(Mutex::new(Some(oop_ev_rx)));
    ectx.source(move |sink, stop| {
        let oop_ev_rx = oop_ev_rx.clone();
        let allowed_emits = allowed_emits.clone();
        async move {
            let Some(mut rx) = oop_ev_rx.lock().unwrap().take() else {
                return;
            };
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    msg = rx.recv() => match msg {
                        Some(m) => {
                            if allowed_emits.contains(&m.kind) {
                                if let Ok(ev) = m.into_event() {
                                    sink.push(ev);
                                }
                            }
                        }
                        None => break,
                    },
                }
            }
        }
    });

    let turns = Arc::new(AtomicUsize::new(0));
    let tool_outcomes = Arc::new(Mutex::new(Vec::<ToolOutcome>::new()));
    let (turns_cb, outcomes_cb) = (turns.clone(), tool_outcomes.clone());
    let sock_cb = sock.clone();
    ectx.on("driver", ["external"], move |i, _| {
        let turns_cb = turns_cb.clone();
        let outcomes_cb = outcomes_cb.clone();
        let sock_cb = sock_cb.clone();
        async move {
            let step_idx = turns_cb.fetch_add(1, Ordering::AcqRel);
            let Some(parent) = i.ctx() else {
                return Ok(Output::default());
            };
            let mut c = (*parent).clone();
            let q = EventQueue::default();
            let stop = CancellationToken::new();
            match step_idx {
                0 => {
                    let res = c
                        .invoke_tools_checked(
                            vec![
                                ev("bad1", "bogus://x", "x", json!(0)),
                                ev("u1", &format!("unix://{}", sock_cb.display()), "u", json!(true)),
                            ],
                            1,
                            &q,
                            &stop,
                        )
                        .await
                        .unwrap();
                    outcomes_cb.lock().unwrap().extend(res);
                    Ok(Output::default())
                }
                1 => {
                    let res = c
                        .invoke_tools_checked(
                            vec![ev("h1", &format!("http://{http_addr}/events"), "h", json!(2))],
                            2,
                            &q,
                            &stop,
                        )
                        .await
                        .unwrap();
                    outcomes_cb.lock().unwrap().extend(res);
                    Ok(Output::default())
                }
                _ => Ok(Output {
                    emit: vec![Event::new("shutdown", Value::Null)],
                    ..Default::default()
                }),
            }
        }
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
    let _ = oop_peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
        )
        .await;
    drop(oop_peer);
    if tokio::time::timeout(Duration::from_secs(2), oop_child.wait()).await.is_err() {
        let _ = oop_child.kill().await;
    }
    assert_eq!((rx.await.unwrap(), turns.load(Ordering::Acquire)), ((false, 401, 401, 200), 3));
    let res = tool_outcomes.lock().unwrap().clone();
    assert!(
        res[0]
            .output
            .as_ref()
            .unwrap_err()
            .contains("no emit handler registered for target 'bogus://x'")
            && res[1].output.is_ok()
            && res[2].output.is_ok()
    );
}

#[tokio::test]
async fn emit_event_clamps_shared_and_malformed_turns_and_preserves_personal_primary() {
    use impromptu_core::Input;

    let make_ctx = || {
        let mut ctx = Context::new();
        let q = EventQueue::default();
        ctx.emit_router().attach(q.clone(), CancellationToken::new());
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        for scheme in ["agent", "store", "unix", "http", "https", "peer"] {
            let s = Arc::clone(&seen);
            ctx.on_emit(scheme, move |inp, _| {
                let s = Arc::clone(&s);
                async move {
                    s.lock().unwrap().push(inp.name);
                    Ok(Output::default())
                }
            });
        }
        let tool = net::emit_event_tool(ctx.emit_router());
        ctx.tool(tool.clone());
        (ctx, tool, q, seen)
    };

    let (base, tool, q, seen) = make_ctx();
    let invoke_direct = |ctx: &Context, args: Value| {
        let tool = tool.clone();
        let mut snap = ctx.clone();
        snap.cancel = CancellationToken::new();
        let snap = Arc::new(snap);
        async move {
            tool.invoke(Input::new("emit_event", Event::new("tool.invoke", args), 1).with_ctx(snap), None)
                .await
        }
    };

    let stores = json!({
        "personal": { "primary": true, "mode": "rw", "profile": "personal", "remote": true },
        "team-a": { "primary": false, "mode": "rw", "profile": "shared", "remote": true, "store_uid": "22222222222222222222222222222222" },
    });
    let shared_cases: Vec<(&str, Option<Value>, Option<Value>)> = vec![
        (
            "shared spoofed owner directive",
            Some(stores.clone()),
            Some(json!({
                "origin_alias": "team-a",
                "origin_profile": "shared",
                "origin_remote": true,
                "allowed_read": ["team-a"],
                "allowed_write": ["team-a"],
                "initiating_principal": "human:alice",
                "provenance": "directive",
            })),
        ),
        (
            "missing origin_profile",
            Some(stores.clone()),
            Some(json!({ "origin_alias": "team-a", "allowed_read": ["team-a"], "allowed_write": ["team-a"] })),
        ),
        (
            "malformed turn_store string",
            Some(stores.clone()),
            Some(json!("postgres://u:s3cr3t_pw@127.0.0.1:5432/db")),
        ),
        (
            "malformed origin_profile type",
            Some(stores.clone()),
            Some(json!({ "origin_alias": "personal", "origin_profile": 123 })),
        ),
        (
            "absent turn_store single-store shared primary",
            Some(json!({ "team-a": { "primary": true, "profile": "shared", "remote": false } })),
            None,
        ),
        (
            "absent turn_store primary=false",
            Some(json!({ "team-a": { "primary": false, "profile": "personal", "remote": false } })),
            None,
        ),
        (
            "null turn_store remote primary without profile",
            Some(json!({ "default": { "primary": true, "remote": true } })),
            Some(Value::Null),
        ),
        (
            "absent turn_store malformed profile",
            Some(json!({ "default": { "primary": true, "profile": ["personal"] } })),
            None,
        ),
        (
            "malformed stores map",
            Some(json!(["bad"])),
            None,
        ),
    ];
    let payloads = vec![
        json!({ "kind": "external", "payload": { "text": "unstamped-self", "turn": true } }),
        json!({ "kind": "external", "payload": { "text": "delayed-self", "turn": true }, "delay_ms": 25 }),
        json!({ "kind": "ping", "target": "agent://lead" }),
        json!({ "kind": "ping", "target": "store://personal/events" }),
        json!({ "kind": "ping", "target": "unix:///tmp/host.sock" }),
        json!({ "kind": "ping", "target": "http://user:s3cr3t_pw@127.0.0.1:9999/ev" }),
        json!({ "kind": "ping", "target": "https://example.com/ev", "delay_ms": 25 }),
        json!({ "kind": "ping", "targets": ["peer://node-1"] }),
    ];

    for (label, st_opt, ts_opt) in shared_cases {
        let mut c = base.clone();
        if let Some(st) = st_opt {
            c.set_trusted("stores", st);
        }
        if let Some(ts) = ts_opt {
            c.set_trusted("turn_store", ts);
        }
        for pl in &payloads {
            let err = invoke_direct(&c, pl.clone())
                .await
                .expect_err(&format!("{label} must block emit_event {pl}"));
            assert!(err.contains("permission denied"), "{label}: {err}");
            assert!(!err.contains("s3cr3t_pw"), "{label} leaked password: {err}");
        }
        let checked = c
            .invoke_tool_checked(
                ToolInvocation {
                    id: "e1".into(),
                    name: "emit_event".into(),
                    args: json!({ "kind": "external", "payload": { "text": "x" } }),
                },
                1,
                &q,
                &CancellationToken::new(),
            )
            .await
            .unwrap()
            .output;
        assert!(checked.is_err(), "{label} must block emit_event via invoke_tool_checked");
    }
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(q.try_pop().is_none(), "shared emit_event must never enqueue self turns");
    assert!(seen.lock().unwrap().is_empty(), "shared emit_event must never invoke target handlers");

    // Malformed turn_store remains blocked even when shared_execution=true is set on team-a.
    let mut exec_ctx = base.clone();
    let mut exec_stores = stores.clone();
    exec_stores["team-a"]["shared_execution"] = json!(true);
    exec_ctx.set_trusted("stores", exec_stores);
    exec_ctx.set_trusted("turn_store", json!({ "origin_alias": "team-a", "origin_profile": 42 }));
    assert!(invoke_direct(&exec_ctx, json!({ "kind": "ping", "target": "peer://n1" })).await.is_err());

    // Valid shared turn with host-only shared_execution=true or matching local approval succeeds.
    exec_ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-a",
            "origin_profile": "shared",
            "origin_remote": true,
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
        }),
    );
    assert!(invoke_direct(&exec_ctx, json!({ "kind": "ping", "target": "peer://exec" })).await.is_ok());

    let mut approved_ctx = base.clone();
    approved_ctx.set_trusted("stores", stores.clone());
    approved_ctx.set_trusted(
        "turn_store",
        json!({
            "origin_alias": "team-a",
            "origin_uid": "22222222222222222222222222222222",
            "origin_profile": "shared",
            "origin_remote": true,
        }),
    );
    approved_ctx.set_trusted(
        "shared_execution_approval",
        json!({ "store_alias": "team-a", "verified": true, "receipt": "local-rcpt-1" }),
    );
    assert!(invoke_direct(&approved_ctx, json!({ "kind": "ping", "target": "peer://approved" })).await.is_ok());

    // SingleUser loopback/remote-URI personal primary (worker request, owner directive, and absent
    // turn_store) plus absent/empty trusted["stores"] retain full emit_event access.
    let personal_cases: Vec<(&str, Option<Value>, Option<Value>)> = vec![
        ("absent stores and turn_store", None, None),
        ("empty stores and absent turn_store", Some(json!({})), None),
        (
            "remote personal primary absent turn_store",
            Some(json!({ "default": { "primary": true, "remote": true, "profile": "personal" } })),
            None,
        ),
        (
            "remote personal primary agent request",
            Some(stores.clone()),
            Some(json!({
                "origin_alias": "personal",
                "origin_profile": "personal",
                "origin_remote": true,
                "allowed_read": ["personal"],
                "allowed_write": ["personal"],
                "initiating_principal": "agent:lead",
                "provenance": "request",
            })),
        ),
        (
            "remote personal primary owner directive",
            Some(stores),
            Some(json!({
                "origin_alias": "personal",
                "origin_profile": "personal",
                "origin_remote": true,
                "allowed_read": ["personal", "team-a"],
                "allowed_write": ["personal"],
                "initiating_principal": "human:owner",
                "provenance": "directive",
            })),
        ),
    ];
    for (label, st_opt, ts_opt) in personal_cases {
        let mut c = base.clone();
        if let Some(st) = st_opt {
            c.set_trusted("stores", st);
        }
        if let Some(ts) = ts_opt {
            c.set_trusted("turn_store", ts);
        }
        invoke_direct(&c, json!({ "kind": "ping", "payload": { "label": label } }))
            .await
            .unwrap_or_else(|e| panic!("{label} self emit failed: {e}"));
        invoke_direct(&c, json!({ "kind": "ping", "target": "agent://worker-1" }))
            .await
            .unwrap_or_else(|e| panic!("{label} agent emit failed: {e}"));
        invoke_direct(&c, json!({ "kind": "ping", "delay_ms": 10 }))
            .await
            .unwrap_or_else(|e| panic!("{label} delayed emit failed: {e}"));
    }
}

#[tokio::test]
async fn http_trailing_slash_route_dispatches_and_fails_closed() {
    let received = Arc::new(Mutex::new(Vec::<EmitMsg>::new()));
    let rm = received.clone();
    let msg_sink: EmitMsgSink = Arc::new(move |msg| {
        rm.lock().unwrap().push(msg);
    });
    let cfg = NetEventsConfig {
        http_listen: Some("127.0.0.1:0".into()),
        bearer_token: Some("tok-slash".into()),
        ..Default::default()
    };
    let handle = net::start_listeners(
        &cfg,
        ServerState { msg_sink: Some(msg_sink), ..Default::default() },
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let addr = handle.http_addr().unwrap();

    // Missing and wrong bearer tokens fail closed on trailing-slash POST /events/.
    assert_eq!(
        http_status(addr, "/events/", None, br#"{"kind":"ping","payload":{}}"#).await,
        401
    );
    assert_eq!(
        http_status(addr, "/events/", Some("Bearer wrong"), br#"{"kind":"ping","payload":{}}"#)
            .await,
        401
    );
    // Malformed / non-object JSON and unknown trailing-slash op fail closed.
    assert_eq!(http_status(addr, "/events/", Some("Bearer tok-slash"), br#"{bad"#).await, 400);
    assert_eq!(http_status(addr, "/events/", Some("Bearer tok-slash"), br#"[1,2]"#).await, 400);
    assert_eq!(
        http_status(addr, "/unknown/", Some("Bearer tok-slash"), br#"{"kind":"ping"}"#).await,
        404
    );
    assert!(received.lock().unwrap().is_empty(), "rejected requests must not reach sink");

    // Authorized POST /events/ dispatches to the sink and returns 200.
    let resp = reqwest::Client::new()
        .post(format!("http://{addr}/events/"))
        .timeout(Duration::from_secs(5))
        .header("Authorization", "Bearer tok-slash")
        .header("Content-Type", "application/json")
        .body(br#"{"kind":"external","payload":{"via":"trailing-slash"},"priority":1}"#.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body, json!({"ok": true}));
    {
        let msgs = received.lock().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].kind, "external");
        assert_eq!(msgs[0].priority, 1);
        assert_eq!(msgs[0].payload["via"], "trailing-slash");
    }
    handle.shutdown().await;

    // Without a configured sink, authorized POST /events/ returns 501 Not Implemented.
    let no_sink = net::start_listeners(&cfg, ServerState::default(), CancellationToken::new())
        .await
        .unwrap();
    let no_sink_addr = no_sink.http_addr().unwrap();
    assert_eq!(
        http_status(
            no_sink_addr,
            "/events/",
            Some("Bearer tok-slash"),
            br#"{"kind":"ping","payload":{}}"#,
        )
        .await,
        501
    );
    no_sink.shutdown().await;
}

