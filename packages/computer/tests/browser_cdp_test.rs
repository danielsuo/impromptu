//! CDP protocol tests (unconditional hermetic fake CDP WebSocket server) and
//! end-to-end live headless Chromium tests (skipped cleanly only when no
//! Chromium binary is present, unless `IMP_REQUIRE_CDP=1`).

use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Redirect};
use axum::routing::get;
use axum::Router;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use image::{Rgba, RgbaImage};
use impromptu_computer::browser::cdp::resolve_cdp_ws_url;
use impromptu_computer::{
    decode_png_base64, encode_png_bytes, find_chromium_bin, ActArgs, ActKind, BackendKind,
    BrowserBackend, BrowserOpenOptions, CallContext, ComputerConfig, ComputerPolicyConfig,
    ControlAction, CoordSpace, DisplayBackend, ImageEncoding, LaunchOptions, ManagedChromium,
    NavigateAction, NavigateArgs, PolicyHandle, ScreenshotArgs, SessionAction, SessionArgs,
    SessionManager, SessionMode, SnapshotArgs, ZoomArgs, POLICY_BLOCKED_PREFIX, RPC_VERSION,
};
use impromptu_core::agent::Part;
use impromptu_core::plugin::{
    ToolCallResult, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::CancellationToken;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as WsMessage;

fn chrome_bin_or_skip() -> Option<PathBuf> {
    let require = std::env::var("IMP_REQUIRE_CDP").is_ok_and(|v| v == "1" || v == "true");
    let explicit = std::env::var("IMP_CHROME_BIN").ok();
    let found = find_chromium_bin(explicit.as_deref());
    if found.is_none() {
        assert!(
            !require,
            "IMP_REQUIRE_CDP=1: no Chromium/Chrome binary found (set IMP_CHROME_BIN)"
        );
        eprintln!("[browser_cdp_test] skipping live Chromium test: no Chromium binary found");
    }
    found
}

fn find_oop_bin() -> PathBuf {
    if let Some(bin) = option_env!("CARGO_BIN_EXE_impromptu-computer") {
        let p = PathBuf::from(bin);
        if p.is_file() {
            return p.canonicalize().unwrap_or(p);
        }
    }
    if let (Some(rel), Some(srcdir)) = (
        option_env!("IMP_COMPUTER_BIN_REL"),
        std::env::var_os("TEST_SRCDIR"),
    ) {
        let base = PathBuf::from(srcdir);
        if let Some(ws) = std::env::var_os("TEST_WORKSPACE") {
            let p = base.join(ws).join(rel);
            if p.is_file() {
                return p.canonicalize().unwrap_or(p);
            }
        }
        let p = base.join(rel);
        if p.is_file() {
            return p.canonicalize().unwrap_or(p);
        }
    }
    panic!("cannot locate compiled impromptu-computer binary");
}

#[cfg(unix)]
fn is_pgid_alive(pid: u32) -> bool {
    nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pid as i32), None).is_ok()
}

#[cfg(not(unix))]
fn is_pgid_alive(_pid: u32) -> bool {
    false
}

#[cfg(unix)]
fn force_kill_pgid(pid: u32) {
    let _ = nix::sys::signal::killpg(
        nix::unistd::Pid::from_raw(pid as i32),
        nix::sys::signal::Signal::SIGKILL,
    );
}

#[cfg(not(unix))]
fn force_kill_pgid(_pid: u32) {}

#[derive(Default)]
struct LiveE2eGuard {
    pgids: Mutex<Vec<u32>>,
    profiles: Mutex<Vec<PathBuf>>,
}

impl LiveE2eGuard {
    fn track_pid(&self, pid: u32) {
        self.pgids.lock().unwrap_or_else(|e| e.into_inner()).push(pid);
    }

    fn track_profile(&self, dir: PathBuf) {
        self.profiles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(dir);
    }
}

impl Drop for LiveE2eGuard {
    fn drop(&mut self) {
        let pgids: Vec<u32> = std::mem::take(&mut *self.pgids.lock().unwrap_or_else(|e| e.into_inner()));
        for pid in pgids {
            if is_pgid_alive(pid) {
                force_kill_pgid(pid);
            }
        }
        let profiles: Vec<PathBuf> =
            std::mem::take(&mut *self.profiles.lock().unwrap_or_else(|e| e.into_inner()));
        for dir in profiles {
            if dir.exists() {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }
}

fn blank_act(action: ActKind) -> ActArgs {
    ActArgs {
        settle_ms: Some(100),
        ..ActArgs::default_for(action)
    }
}

fn find_ref_for(snapshot_text: &str, needle: &str) -> String {
    for line in snapshot_text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("@e") && trimmed.contains(needle) {
            return trimmed.split_whitespace().next().unwrap().to_string();
        }
    }
    panic!("could not find @eN ref matching {needle:?} in:\n{snapshot_text}");
}

/// Unconditional hermetic test against a fake CDP WebSocket server verifying:
/// - `Browser.setDownloadBehavior(deny)` and `Fetch.enable` are armed on attach,
/// - `Fetch.requestPaused` blocks HTTP 302 redirects to disallowed hosts and
///   `Content-Disposition: attachment` downloads while allowing permitted hosts,
/// - `Browser.downloadWillBegin` cancels downloads and `Fetch.authRequired` cancels auth,
/// - `Page.captureScreenshot` decodes 2x PNG into `RawCapture`,
/// - `close()` in `attach` mode disables `Fetch`, detaches the session, and
///   NEVER sends `Browser.close`,
/// - `resolve_cdp_ws_url` rejects mismatched `webSocketDebuggerUrl` hosts.
#[tokio::test]
async fn fake_cdp_attach_redirect_download_interception_and_clean_detach() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ws_url = format!("ws://{addr}/devtools/browser/fake");

    let mut img = RgbaImage::from_pixel(800, 600, Rgba([12, 34, 56, 255]));
    img.put_pixel(400, 300, Rgba([250, 10, 20, 255]));
    let png_b64 = B64.encode(encode_png_bytes(&img).unwrap());

    let seen_methods = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let seen_c = Arc::clone(&seen_methods);
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let (mut sink, mut rx) = ws.split();
        let mut pending_nav: Option<(u64, String)> = None;
        while let Some(Ok(msg)) = rx.next().await {
            let WsMessage::Text(text) = msg else { continue };
            let val: Value = serde_json::from_str(text.as_str()).unwrap();
            let id = val["id"].as_u64().unwrap();
            let method = val["method"].as_str().unwrap().to_string();
            let params = val["params"].clone();
            let sid = val.get("sessionId").and_then(Value::as_str).map(str::to_string);
            seen_c.lock().unwrap().push((method.clone(), params.clone()));

            let reply = |id: u64, sid: Option<&str>, result: Value| -> WsMessage {
                let mut m = json!({ "id": id, "result": result });
                if let Some(s) = sid {
                    m["sessionId"] = json!(s);
                }
                WsMessage::Text(m.to_string().into())
            };

            match method.as_str() {
                "Target.getTargets" => {
                    sink.send(reply(
                        id,
                        None,
                        json!({ "targetInfos": [{ "targetId": "t1", "type": "page", "url": "http://127.0.0.1:4500/", "title": "Fake" }] }),
                    ))
                    .await
                    .unwrap();
                }
                "Target.attachToTarget" => {
                    sink.send(reply(id, None, json!({ "sessionId": "s1" })))
                        .await
                        .unwrap();
                }
                "Target.getTargetInfo" => {
                    sink.send(reply(
                        id,
                        sid.as_deref(),
                        json!({ "targetInfo": { "targetId": "t1", "type": "page", "url": "http://127.0.0.1:4500/", "title": "Fake" } }),
                    ))
                    .await
                    .unwrap();
                }
                "Runtime.evaluate" => {
                    sink.send(reply(
                        id,
                        sid.as_deref(),
                        json!({ "result": { "value": { "w": 400, "h": 300, "dpr": 2.0 } } }),
                    ))
                    .await
                    .unwrap();
                }
                "Page.captureScreenshot" => {
                    sink.send(reply(id, sid.as_deref(), json!({ "data": png_b64 })))
                        .await
                        .unwrap();
                }
                "Page.navigate" => {
                    let url = params["url"].as_str().unwrap().to_string();
                    pending_nav = Some((id, url.clone()));
                    if url.ends_with("/redirect-evil") {
                        let ev = json!({
                            "method": "Fetch.requestPaused",
                            "sessionId": "s1",
                            "params": {
                                "requestId": "req-redir",
                                "resourceType": "Document",
                                "request": { "url": url },
                                "responseStatusCode": 302,
                                "responseHeaders": [{ "name": "Location", "value": "http://169.254.169.254/latest/" }]
                            }
                        });
                        sink.send(WsMessage::Text(ev.to_string().into())).await.unwrap();
                    } else if url.ends_with("/attach-dl") {
                        let ev = json!({
                            "method": "Fetch.requestPaused",
                            "sessionId": "s1",
                            "params": {
                                "requestId": "req-dl",
                                "resourceType": "Document",
                                "request": { "url": url },
                                "responseStatusCode": 200,
                                "responseHeaders": [{ "name": "Content-Disposition", "value": "attachment; filename=x.bin" }]
                            }
                        });
                        sink.send(WsMessage::Text(ev.to_string().into())).await.unwrap();
                    } else {
                        let ev = json!({
                            "method": "Fetch.requestPaused",
                            "sessionId": "s1",
                            "params": {
                                "requestId": "req-ok",
                                "resourceType": "Document",
                                "request": { "url": url }
                            }
                        });
                        sink.send(WsMessage::Text(ev.to_string().into())).await.unwrap();
                        let auth = json!({
                            "method": "Fetch.authRequired",
                            "sessionId": "s1",
                            "params": { "requestId": "req-auth" }
                        });
                        sink.send(WsMessage::Text(auth.to_string().into())).await.unwrap();
                        let dl = json!({
                            "method": "Browser.downloadWillBegin",
                            "params": { "guid": "dl-1", "url": "http://127.0.0.1:4500/file.zip" }
                        });
                        sink.send(WsMessage::Text(dl.to_string().into())).await.unwrap();
                    }
                }
                "Fetch.failRequest" => {
                    sink.send(reply(id, sid.as_deref(), json!({}))).await.unwrap();
                    if let Some((nav_id, _)) = pending_nav.take() {
                        sink.send(reply(
                            nav_id,
                            Some("s1"),
                            json!({ "frameId": "f1", "errorText": "net::ERR_BLOCKED_BY_CLIENT" }),
                        ))
                        .await
                        .unwrap();
                    }
                }
                "Fetch.continueRequest" => {
                    sink.send(reply(id, sid.as_deref(), json!({}))).await.unwrap();
                    if let Some((nav_id, _)) = pending_nav.take() {
                        sink.send(reply(
                            nav_id,
                            Some("s1"),
                            json!({ "frameId": "f1", "loaderId": "l1" }),
                        ))
                        .await
                        .unwrap();
                        let loaded = json!({
                            "method": "Page.loadEventFired",
                            "sessionId": "s1",
                            "params": {}
                        });
                        sink.send(WsMessage::Text(loaded.to_string().into())).await.unwrap();
                    }
                }
                _ => {
                    sink.send(reply(id, sid.as_deref(), json!({}))).await.unwrap();
                }
            }
        }
    });

    let policy = PolicyHandle::new(ComputerPolicyConfig {
        allow_attach: true,
        allow_hosts: vec!["127.0.0.1:4500".into()],
        ..Default::default()
    });
    let cancel = CancellationToken::new();
    let backend = BrowserBackend::open(
        BrowserOpenOptions {
            mode: SessionMode::Attach,
            browser_bin: None,
            headless: true,
            no_sandbox: false,
            viewport_width: 1280,
            viewport_height: 800,
            device_scale_factor: 1.0,
            override_attached_viewport: false,
            persistent_profile_dir: None,
            cdp_url: Some(ws_url),
            action_timeout: Duration::from_secs(5),
            navigation_timeout: Duration::from_secs(5),
            policy,
            principal: Some("agent:test".into()),
        },
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(backend.managed_pid(), None);

    let cap = backend.capture(&cancel).await.unwrap();
    assert_eq!((cap.geometry.logical_width, cap.geometry.logical_height), (400, 300));
    assert_eq!((cap.geometry.physical_width, cap.geometry.physical_height), (800, 600));
    assert!(cap.target.untrusted);

    let nav = backend.navigation().unwrap();
    nav.navigate_url("http://127.0.0.1:4500/ok", &cancel)
        .await
        .unwrap();
    let redir_err = nav
        .navigate_url("http://127.0.0.1:4500/redirect-evil", &cancel)
        .await
        .unwrap_err();
    assert!(redir_err.contains("metadata"), "{redir_err}");
    let dl_err = nav
        .navigate_url("http://127.0.0.1:4500/attach-dl", &cancel)
        .await
        .unwrap_err();
    assert!(dl_err.contains("attachment download blocked"), "{dl_err}");
    assert!(nav.close_tab(None, &cancel).await.is_err());

    tokio::time::sleep(Duration::from_millis(50)).await;
    backend.close().await.unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;

    let methods: Vec<String> = seen_methods
        .lock()
        .unwrap()
        .iter()
        .map(|(m, _)| m.clone())
        .collect();
    assert!(methods.contains(&"Browser.setDownloadBehavior".to_string()));
    assert!(methods.contains(&"Fetch.enable".to_string()));
    assert!(methods.contains(&"Fetch.continueWithAuth".to_string()));
    assert!(methods.contains(&"Browser.cancelDownload".to_string()));
    assert!(methods.contains(&"Fetch.disable".to_string()));
    assert!(methods.contains(&"Target.detachFromTarget".to_string()));
    assert!(!methods.contains(&"Browser.close".to_string()));

    // HTTP /json/version discovery rejects spoofed cross-host webSocketDebuggerUrl.
    let spoof_app = Router::new().route(
        "/json/version",
        get(|| async {
            axum::Json(json!({ "webSocketDebuggerUrl": "ws://127.0.0.1:1/devtools/browser/evil" }))
        }),
    );
    let http_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = http_l.local_addr().unwrap();
    let _srv = tokio::spawn(async move {
        let _ = axum::serve(http_l, spoof_app).await;
    });
    assert!(resolve_cdp_ws_url(&format!("http://{http_addr}"), Duration::from_secs(2))
        .await
        .unwrap_err()
        .contains("did not match"));
}

/// Regression test (Chromium-free) proving `SessionManager::handle_navigate`,
/// `handle_act`, `control`, and `list_summaries` never re-entrantly deadlock on
/// `SessionFence` (neither on `current_thread` nor `multi_thread` Tokio runtimes).
/// Runs each runtime inside a bounded worker thread so a synchronous futex
/// deadlock fails fast instead of hanging the test runner.
#[test]
fn session_manager_navigate_and_act_do_not_self_deadlock_on_fence() {
    for multi_thread in [false, true] {
        let label = if multi_thread {
            "multi_thread"
        } else {
            "current_thread"
        };
        let (done_tx, done_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let handle = std::thread::Builder::new()
            .name(format!("nav-fence-{label}"))
            .spawn(move || {
                let rt = if multi_thread {
                    tokio::runtime::Builder::new_multi_thread()
                        .worker_threads(2)
                        .enable_all()
                        .build()
                } else {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                };
                let outcome = match rt {
                    Ok(rt) => rt.block_on(run_fake_cdp_session_navigate_smoke()),
                    Err(e) => Err(format!("build runtime: {e}")),
                };
                let _ = done_tx.send(outcome);
            })
            .expect("spawn regression thread");

        match done_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {
                handle.join().expect("join regression thread");
            }
            Ok(Err(err)) => {
                handle.join().expect("join regression thread");
                panic!("fake CDP SessionManager navigate smoke ({label}) failed: {err}");
            }
            Err(err) => {
                panic!(
                    "fake CDP SessionManager navigate smoke ({label}) timed out \
                     (likely synchronous SessionFence re-entrant deadlock): {err}"
                );
            }
        }
    }
}

async fn run_fake_cdp_session_navigate_smoke() -> Result<(), String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("bind fake CDP: {e}"))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("local_addr: {e}"))?;
    let ws_url = format!("ws://{addr}/devtools/browser/fake-nav");

    let server = tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
            return;
        };
        let (mut sink, mut rx) = ws.split();
        let mut current_url = "http://127.0.0.1:4500/".to_string();
        let mut pending_nav: Option<(u64, String)> = None;
        while let Some(Ok(msg)) = rx.next().await {
            let WsMessage::Text(text) = msg else { continue };
            let Ok(val) = serde_json::from_str::<Value>(text.as_str()) else {
                continue;
            };
            let Some(id) = val["id"].as_u64() else { continue };
            let method = val["method"].as_str().unwrap_or("");
            let params = val["params"].clone();
            let sid = val
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_string);

            let reply = |id: u64, sid: Option<&str>, result: Value| -> WsMessage {
                let mut m = json!({ "id": id, "result": result });
                if let Some(s) = sid {
                    m["sessionId"] = json!(s);
                }
                WsMessage::Text(m.to_string().into())
            };

            let send_res = match method {
                "Target.getTargets" => {
                    sink.send(reply(
                        id,
                        None,
                        json!({
                            "targetInfos": [{
                                "targetId": "t1",
                                "type": "page",
                                "url": current_url,
                                "title": "Fake"
                            }]
                        }),
                    ))
                    .await
                }
                "Target.attachToTarget" => {
                    sink.send(reply(id, None, json!({ "sessionId": "s1" })))
                        .await
                }
                "Target.getTargetInfo" => {
                    sink.send(reply(
                        id,
                        sid.as_deref(),
                        json!({
                            "targetInfo": {
                                "targetId": "t1",
                                "type": "page",
                                "url": current_url,
                                "title": "Fake"
                            }
                        }),
                    ))
                    .await
                }
                "Runtime.evaluate" => {
                    sink.send(reply(
                        id,
                        sid.as_deref(),
                        json!({ "result": { "value": { "w": 800, "h": 600, "dpr": 1.0 } } }),
                    ))
                    .await
                }
                "Page.navigate" => {
                    let url = params["url"]
                        .as_str()
                        .unwrap_or("http://127.0.0.1:4500/page2")
                        .to_string();
                    pending_nav = Some((id, url.clone()));
                    let ev = json!({
                        "method": "Fetch.requestPaused",
                        "sessionId": "s1",
                        "params": {
                            "requestId": "req-ok",
                            "resourceType": "Document",
                            "request": { "url": url }
                        }
                    });
                    sink.send(WsMessage::Text(ev.to_string().into())).await
                }
                "Fetch.continueRequest" => {
                    let _ = sink.send(reply(id, sid.as_deref(), json!({}))).await;
                    if let Some((nav_id, url)) = pending_nav.take() {
                        current_url = url;
                        let _ = sink
                            .send(reply(
                                nav_id,
                                Some("s1"),
                                json!({ "frameId": "f1", "loaderId": "l1" }),
                            ))
                            .await;
                        let loaded = json!({
                            "method": "Page.loadEventFired",
                            "sessionId": "s1",
                            "params": {}
                        });
                        sink.send(WsMessage::Text(loaded.to_string().into())).await
                    } else {
                        Ok(())
                    }
                }
                _ => sink.send(reply(id, sid.as_deref(), json!({}))).await,
            };
            if send_res.is_err() {
                break;
            }
        }
    });

    let policy = PolicyHandle::new(ComputerPolicyConfig {
        allow_attach: true,
        allow_hosts: vec!["127.0.0.1:4500".into()],
        ..Default::default()
    });
    let cfg = ComputerConfig {
        settle_ms: 0,
        ..Default::default()
    };
    let mgr = SessionManager::new(cfg, None, policy);
    let ctx = CallContext {
        principal: Some("agent:regression".into()),
        turn: 1,
        cancel: CancellationToken::new(),
        is_subagent: false,
    };

    let opened = mgr
        .handle_session(
            SessionArgs {
                action: SessionAction::Open,
                backend: Some(BackendKind::Browser),
                mode: Some(SessionMode::Attach),
                cdp_url: Some(ws_url),
                ..SessionArgs::default_for(SessionAction::Open)
            },
            &ctx,
        )
        .await?;
    let open_v: Value = serde_json::from_str(&opened.text).map_err(|e| e.to_string())?;
    let sid = open_v["session"]["session_id"]
        .as_str()
        .ok_or("missing session_id")?
        .to_string();

    // Populate `fence.cursor_norm` via a pointer move before navigating so
    // `handle_navigate` exercises action-log recording with a live cursor.
    let mut mv = blank_act(ActKind::Move);
    mv.session_id = Some(sid.clone());
    mv.x = Some(250.0);
    mv.y = Some(500.0);
    mv.settle_ms = Some(0);
    mgr.handle_act(mv, &ctx).await?;

    mgr.control(Some(&sid), ControlAction::Takeover, Some("check"), Some("human:owner"))
        .await?;
    mgr.control(Some(&sid), ControlAction::Resume, None, Some("human:owner"))
        .await?;

    let nav = mgr
        .handle_navigate(
            NavigateArgs {
                action: NavigateAction::Goto,
                session_id: Some(sid.clone()),
                url: Some("http://127.0.0.1:4500/page2".into()),
                ..NavigateArgs::default_for(NavigateAction::Goto)
            },
            &ctx,
        )
        .await?;
    let nav_v: Value = serde_json::from_str(&nav.text).map_err(|e| e.to_string())?;
    if !nav_v["target"]["url"]
        .as_str()
        .unwrap_or("")
        .ends_with("/page2")
    {
        return Err(format!("unexpected navigated url: {nav_v}"));
    }

    let summaries = mgr.list_summaries();
    let summary = summaries
        .iter()
        .find(|s| s.session_id == sid)
        .ok_or("session missing from list_summaries")?;
    let kinds: Vec<&str> = summary.action_log.iter().map(|e| e.kind.as_str()).collect();
    if kinds != vec!["move", "navigate"] {
        return Err(format!("unexpected action_log kinds: {kinds:?}"));
    }
    let nav_entry = summary.action_log.last().ok_or("missing navigate log entry")?;
    if nav_entry.cursor_norm.is_none() {
        return Err("expected navigate action_log entry to snapshot cursor_norm".into());
    }

    mgr.shutdown_all().await;
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
    Ok(())
}

async fn start_fixture_servers() -> (SocketAddr, SocketAddr, Arc<AtomicUsize>) {
    let blocked_hits = Arc::new(AtomicUsize::new(0));
    let hits_c = Arc::clone(&blocked_hits);
    let blocked_app = Router::new().fallback(move || {
        let h = Arc::clone(&hits_c);
        async move {
            h.fetch_add(1, Ordering::SeqCst);
            Html("<h1>SHOULD NEVER LOAD</h1>")
        }
    });
    let blocked_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let blocked_addr = blocked_l.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(blocked_l, blocked_app).await;
    });

    let blocked_url = format!("http://{blocked_addr}/secret");
    let blocked_http = blocked_url.clone();
    let blocked_js = blocked_url.clone();
    let allowed_app = Router::new()
        .route(
            "/",
            get(|| async {
                Html(
                    r#"<!doctype html><html><head><title>Fixture Home</title>
<style>
  html, body { margin: 0; padding: 0; width: 800px; height: 600px; background: #ffffff; overflow: hidden; }
  #green { position: fixed; left: 200px; top: 150px; width: 200px; height: 150px; background: rgb(0, 200, 0); }
  #tiny { position: fixed; left: 296px; top: 221px; width: 8px; height: 8px; background: rgb(0, 0, 255); border: 0; padding: 0; }
  #controls { position: fixed; left: 20px; top: 360px; }
</style></head><body>
  <div id="green"></div>
  <button id="tiny" aria-label="Tiny Target"></button>
  <div id="controls">
    <input id="name" type="text" aria-label="Username" />
    <input id="pw" type="password" aria-label="Secret Password" value="top-secret-123" />
    <input id="up" type="file" aria-label="Upload File" />
    <button id="inc" type="button">Increment</button>
    <a id="dl" href="/download" download="report.txt">Download Report</a>
    <div id="out" role="status">ready</div>
  </div>
  <script>
    let count = 0;
    const out = document.getElementById('out');
    document.getElementById('inc').addEventListener('click', () => {
      count += 1;
      out.textContent = 'inc=' + count + ' name=' + document.getElementById('name').value;
    });
    document.getElementById('tiny').addEventListener('click', (e) => {
      out.textContent = 'tiny@' + Math.round(e.clientX) + ',' + Math.round(e.clientY);
    });
  </script>
</body></html>"#,
                )
            }),
        )
        .route(
            "/page2",
            get(|| async {
                Html("<!doctype html><html><head><title>Page Two</title></head><body><h1>Second</h1></body></html>")
            }),
        )
        .route(
            "/redirect-http",
            get(move || {
                let target = blocked_http.clone();
                async move { Redirect::temporary(&target) }
            }),
        )
        .route(
            "/redirect-js",
            get(move || {
                let target = blocked_js.clone();
                async move {
                    Html(format!(
                        "<!doctype html><html><head><title>JS Redir</title></head>\
                         <body><script>window.location.replace({target:?});</script></body></html>"
                    ))
                }
            }),
        )
        .route(
            "/download",
            get(|| async {
                (
                    StatusCode::OK,
                    [(header::CONTENT_DISPOSITION, "attachment; filename=\"report.txt\"")],
                    "payload",
                )
                    .into_response()
            }),
        )
        .route(
            "/persist",
            get(|| async {
                Html(
                    r#"<!doctype html><html><head><title>Persist</title></head><body>
<div role="status" id="s"></div>
<script>
  const n = Number(localStorage.getItem('visits') || '0') + 1;
  localStorage.setItem('visits', String(n));
  document.getElementById('s').textContent = 'visits=' + n;
</script></body></html>"#,
                )
            }),
        );
    let allowed_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let allowed_addr = allowed_l.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(allowed_l, allowed_app).await;
    });

    (allowed_addr, blocked_addr, blocked_hits)
}

#[tokio::test]
async fn live_chromium_e2e_hidpi_a11y_nav_ssrf_gates_persist_attach_and_pgid() {
    let Some(chrome) = chrome_bin_or_skip() else {
        return;
    };
    let guard = LiveE2eGuard::default();
    let res = tokio::time::timeout(
        Duration::from_secs(120),
        run_live_chromium_e2e(&chrome, &guard),
    )
    .await;
    drop(guard);
    res.expect("live_chromium_e2e timed out after 120s");
}

async fn run_live_chromium_e2e(chrome: &std::path::Path, guard: &LiveE2eGuard) {
    let (allowed, blocked, blocked_hits) = start_fixture_servers().await;
    let state_tmp = tempfile::tempdir().unwrap();
    let base_url = format!("http://{allowed}");

    // 1. Direct BrowserBackend check for ephemeral profile dir deletion & PGID reap.
    let policy = PolicyHandle::new(ComputerPolicyConfig {
        allow_hosts: vec![allowed.to_string()],
        ..Default::default()
    });
    let cancel = CancellationToken::new();
    let direct = BrowserBackend::open(
        BrowserOpenOptions {
            mode: SessionMode::Isolated,
            browser_bin: Some(chrome.to_string_lossy().into_owned()),
            headless: true,
            no_sandbox: true,
            viewport_width: 800,
            viewport_height: 600,
            device_scale_factor: 1.0,
            override_attached_viewport: false,
            persistent_profile_dir: None,
            cdp_url: None,
            action_timeout: Duration::from_secs(15),
            navigation_timeout: Duration::from_secs(15),
            policy: policy.clone(),
            principal: Some("agent:e2e".into()),
        },
        &cancel,
    )
    .await
    .unwrap();
    let direct_pid = direct.managed_pid().expect("managed pid");
    let direct_profile = direct.profile_dir().expect("temp profile").to_path_buf();
    guard.track_pid(direct_pid);
    guard.track_profile(direct_profile.clone());
    assert!(direct_profile.is_dir());
    direct.close().await.unwrap();
    assert!(!is_pgid_alive(direct_pid), "PGID {direct_pid} leaked");
    assert!(!direct_profile.exists(), "temp profile leaked: {direct_profile:?}");

    // 2. Full SessionManager E2E at HiDPI 2x (800x600 logical -> 1600x1200 physical).
    let cfg = ComputerConfig {
        browser_bin: Some(chrome.to_string_lossy().into_owned()),
        headless: true,
        browser_no_sandbox: true,
        viewport_width: 800,
        viewport_height: 600,
        device_scale_factor: 2.0,
        max_capture_width: 800,
        max_capture_height: 600,
        settle_ms: 120,
        ..Default::default()
    };
    let mgr = SessionManager::new(cfg.clone(), Some(state_tmp.path().to_path_buf()), policy.clone());
    let ctx = CallContext {
        principal: Some("agent:e2e".into()),
        turn: 1,
        cancel: CancellationToken::new(),
        is_subagent: false,
    };

    let opened = mgr
        .handle_session(
            SessionArgs {
                action: SessionAction::Open,
                session_id: None,
                backend: Some(BackendKind::Browser),
                mode: Some(SessionMode::Isolated),
                driver: None,
                profile: None,
                cdp_url: None,
                container_endpoint: None,
                xauthority_path: None,
                app_cmd: Vec::new(),
                window_id: None,
                url: Some(format!("{base_url}/")),
                viewport_width: Some(800),
                viewport_height: Some(600),
                device_scale_factor: Some(2.0),
                reason: None,
                ..SessionArgs::default_for(SessionAction::Open)
            },
            &ctx,
        )
        .await
        .unwrap();
    assert!(opened.untrusted);
    let open_v: Value = serde_json::from_str(&opened.text).unwrap();
    let sid = open_v["session"]["session_id"].as_str().unwrap().to_string();
    let pid = open_v["session"]["managed_pid"].as_u64().unwrap() as u32;
    guard.track_pid(pid);

    // 2x screenshot downscaled to 800x600; zoom [250..500, 250..500] gives full-res 400x300
    // with the blue 8x8 CSS button (16x16 physical) centered at (200, 150) inside green.
    let shot = mgr
        .handle_screenshot(ScreenshotArgs::default(), &ctx)
        .await
        .unwrap();
    let shot_v: Value = serde_json::from_str(&shot.text).unwrap();
    assert_eq!(shot_v["geometry"]["physical_width"], 1600);
    assert_eq!(shot_v["geometry"]["physical_height"], 1200);
    assert_eq!((shot_v["width"].as_u64(), shot_v["height"].as_u64()), (Some(800), Some(600)));

    let zoom = mgr
        .handle_zoom(
            ZoomArgs {
                session_id: Some(sid.clone()),
                x1: 250.0,
                y1: 250.0,
                x2: 500.0,
                y2: 500.0,
                refresh: false,
                format: Some(ImageEncoding::Png),
                draw_cursor: Some(false),
            },
            &ctx,
        )
        .await
        .unwrap();
    let zoom_v: Value = serde_json::from_str(&zoom.text).unwrap();
    let zoom_id = zoom_v["zoom_id"].as_str().unwrap().to_string();
    let Part::InlineData { data_base64, .. } = &zoom.parts[0] else {
        panic!("expected InlineData");
    };
    let zimg = decode_png_base64(data_base64).unwrap();
    assert_eq!((zimg.width(), zimg.height()), (400, 300));
    let corner = zimg.get_pixel(20, 20);
    assert!(corner.0[1] > 170 && corner.0[0] < 30, "expected green, got {corner:?}");
    let center = zimg.get_pixel(200, 150);
    assert!(center.0[2] > 200 && center.0[0] < 30, "expected blue tiny button, got {center:?}");

    // Click the 8x8 button via zoom-relative (500, 500) at 2x HiDPI.
    let mut zclick = blank_act(ActKind::Click);
    zclick.x = Some(500.0);
    zclick.y = Some(500.0);
    zclick.coord_space = Some(CoordSpace::Zoom);
    zclick.zoom_id = Some(zoom_id);
    mgr.handle_act(zclick, &ctx).await.unwrap();

    let snap = mgr
        .handle_snapshot(SnapshotArgs::default(), &ctx)
        .await
        .unwrap();
    assert!(snap.text.contains("<untrusted_computer nonce=\""));
    assert!(snap.text.contains("tiny@300,225"), "snapshot:\n{}", snap.text);
    assert!(!snap.text.contains("top-secret-123"), "password leaked!");

    // @eN type + click on normal controls.
    let name_ref = find_ref_for(&snap.text, "Username");
    let inc_ref = find_ref_for(&snap.text, "Increment");
    let pw_ref = find_ref_for(&snap.text, "Secret Password");
    let up_ref = find_ref_for(&snap.text, "Upload File");
    let dl_ref = find_ref_for(&snap.text, "Download Report");

    let mut type_name = blank_act(ActKind::Type);
    type_name.target_ref = Some(name_ref);
    type_name.text = Some("ada".into());
    mgr.handle_act(type_name, &ctx).await.unwrap();

    let mut click_inc = blank_act(ActKind::Click);
    click_inc.target_ref = Some(inc_ref);
    mgr.handle_act(click_inc, &ctx).await.unwrap();

    let snap2 = mgr
        .handle_snapshot(SnapshotArgs::default(), &ctx)
        .await
        .unwrap();
    assert!(snap2.text.contains("inc=1 name=ada"), "snapshot:\n{}", snap2.text);

    // Password, file upload, and download link gates fail closed in real Chromium.
    let mut pw_act = blank_act(ActKind::Type);
    pw_act.target_ref = Some(pw_ref);
    pw_act.text = Some("nope".into());
    assert!(mgr
        .handle_act(pw_act, &ctx)
        .await
        .unwrap_err()
        .starts_with(POLICY_BLOCKED_PREFIX));
    let mut up_act = blank_act(ActKind::Click);
    up_act.target_ref = Some(up_ref);
    assert!(mgr
        .handle_act(up_act, &ctx)
        .await
        .unwrap_err()
        .starts_with(POLICY_BLOCKED_PREFIX));
    let mut dl_act = blank_act(ActKind::Click);
    dl_act.target_ref = Some(dl_ref);
    assert!(mgr
        .handle_act(dl_act, &ctx)
        .await
        .unwrap_err()
        .starts_with(POLICY_BLOCKED_PREFIX));

    // Pause/takeover blocks real actions until human resume.
    mgr.control(Some(&sid), ControlAction::Takeover, Some("login"), Some("human:owner"))
        .await
        .unwrap();
    let mut blocked_click = blank_act(ActKind::Click);
    blocked_click.x = Some(100.0);
    blocked_click.y = Some(100.0);
    assert!(mgr.handle_act(blocked_click, &ctx).await.is_err());
    mgr.control(Some(&sid), ControlAction::Resume, None, Some("human:owner"))
        .await
        .unwrap();

    // Navigation: goto, back, forward, reload, new_tab, switch_tab, close_tab.
    let nav2 = mgr
        .handle_navigate(
            NavigateArgs {
                action: NavigateAction::Goto,
                session_id: Some(sid.clone()),
                url: Some(format!("{base_url}/page2")),
                tab_id: None,
                ..NavigateArgs::default_for(NavigateAction::Goto)
            },
            &ctx,
        )
        .await
        .unwrap();
    let nav2_v: Value = serde_json::from_str(&nav2.text).unwrap();
    assert!(nav2_v["target"]["url"].as_str().unwrap().ends_with("/page2"));
    let tab1 = nav2_v["target"]["target_id"].as_str().unwrap().to_string();

    let back = mgr
        .handle_navigate(
            NavigateArgs {
                action: NavigateAction::Back,
                session_id: Some(sid.clone()),
                url: None,
                tab_id: None,
                ..NavigateArgs::default_for(NavigateAction::Back)
            },
            &ctx,
        )
        .await
        .unwrap();
    assert!(serde_json::from_str::<Value>(&back.text).unwrap()["target"]["url"]
        .as_str()
        .unwrap()
        .ends_with('/'));

    let fwd = mgr
        .handle_navigate(
            NavigateArgs {
                action: NavigateAction::Forward,
                session_id: Some(sid.clone()),
                url: None,
                tab_id: None,
                ..NavigateArgs::default_for(NavigateAction::Forward)
            },
            &ctx,
        )
        .await
        .unwrap();
    assert!(serde_json::from_str::<Value>(&fwd.text).unwrap()["target"]["url"]
        .as_str()
        .unwrap()
        .ends_with("/page2"));

    mgr.handle_navigate(
        NavigateArgs {
            action: NavigateAction::Reload,
            session_id: Some(sid.clone()),
            url: None,
            tab_id: None,
            ..NavigateArgs::default_for(NavigateAction::Reload)
        },
        &ctx,
    )
    .await
    .unwrap();

    let nt = mgr
        .handle_navigate(
            NavigateArgs {
                action: NavigateAction::NewTab,
                session_id: Some(sid.clone()),
                url: Some(format!("{base_url}/")),
                tab_id: None,
                ..NavigateArgs::default_for(NavigateAction::NewTab)
            },
            &ctx,
        )
        .await
        .unwrap();
    let nt_v: Value = serde_json::from_str(&nt.text).unwrap();
    assert_eq!(nt_v["tabs"].as_array().unwrap().len(), 2);
    let tab2 = nt_v["target"]["target_id"].as_str().unwrap().to_string();
    assert_ne!(tab1, tab2);

    let sw = mgr
        .handle_navigate(
            NavigateArgs {
                action: NavigateAction::SwitchTab,
                session_id: Some(sid.clone()),
                url: None,
                tab_id: Some(tab1.clone()),
                ..NavigateArgs::default_for(NavigateAction::SwitchTab)
            },
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&sw.text).unwrap()["target"]["target_id"],
        json!(tab1)
    );
    let cl = mgr
        .handle_navigate(
            NavigateArgs {
                action: NavigateAction::CloseTab,
                session_id: Some(sid.clone()),
                url: None,
                tab_id: Some(tab2),
                ..NavigateArgs::default_for(NavigateAction::CloseTab)
            },
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&cl.text).unwrap()["tabs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // SSRF, file://, disallowed port, HTTP 302 redirect, JS redirect, and attachment download.
    for bad in [
        "file:///etc/passwd".to_string(),
        "chrome://version".to_string(),
        "http://169.254.169.254/".to_string(),
        format!("http://{blocked}/secret"),
        format!("{base_url}/redirect-http"),
        format!("{base_url}/download"),
    ] {
        let err = mgr
            .handle_navigate(
                NavigateArgs {
                    action: NavigateAction::Goto,
                    session_id: Some(sid.clone()),
                    url: Some(bad.clone()),
                    tab_id: None,
                    ..NavigateArgs::default_for(NavigateAction::Goto)
                },
                &ctx,
            )
            .await
            .expect_err(&format!("expected block for {bad}"));
        assert!(err.starts_with(POLICY_BLOCKED_PREFIX), "{bad}: {err}");
    }
    let _ = mgr
        .handle_navigate(
            NavigateArgs {
                action: NavigateAction::Goto,
                session_id: Some(sid.clone()),
                url: Some(format!("{base_url}/redirect-js")),
                tab_id: None,
                ..NavigateArgs::default_for(NavigateAction::Goto)
            },
            &ctx,
        )
        .await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        blocked_hits.load(Ordering::SeqCst),
        0,
        "disallowed server must receive 0 requests across HTTP & JS redirects"
    );

    mgr.shutdown_all().await;
    assert!(!is_pgid_alive(pid), "managed PGID {pid} leaked after shutdown_all");

    // 3. Named confined persistent profile survives close/reopen.
    for expected in ["visits=1", "visits=2"] {
        let p_open = mgr
            .handle_session(
                SessionArgs {
                    action: SessionAction::Open,
                    session_id: None,
                    backend: Some(BackendKind::Browser),
                    mode: Some(SessionMode::Persistent),
                    driver: None,
                    profile: Some("demo-prof".into()),
                    cdp_url: None,
                    container_endpoint: None,
                    xauthority_path: None,
                    app_cmd: Vec::new(),
                    window_id: None,
                    url: Some(format!("{base_url}/persist")),
                    viewport_width: None,
                    viewport_height: None,
                    device_scale_factor: None,
                    reason: None,
                    ..SessionArgs::default_for(SessionAction::Open)
                },
                &ctx,
            )
            .await
            .unwrap();
        let p_pid = serde_json::from_str::<Value>(&p_open.text).unwrap()["session"]["managed_pid"]
            .as_u64()
            .unwrap() as u32;
        guard.track_pid(p_pid);
        let psnap = mgr
            .handle_snapshot(SnapshotArgs::default(), &ctx)
            .await
            .unwrap();
        assert!(psnap.text.contains(expected), "expected {expected} in:\n{}", psnap.text);
        mgr.shutdown_all().await;
        assert!(!is_pgid_alive(p_pid), "persistent PGID {p_pid} leaked");
    }

    // 4. Attached CDP session detaches cleanly WITHOUT killing the external browser.
    let mut external = ManagedChromium::launch(
        LaunchOptions {
            browser_bin: Some(chrome.to_string_lossy().into_owned()),
            headless: true,
            no_sandbox: true,
            viewport_width: 800,
            viewport_height: 600,
            device_scale_factor: 1.0,
            persistent_profile_dir: None,
        },
        &cancel,
    )
    .await
    .unwrap();
    let ext_pid = external.pid();
    let ext_profile = external.profile_dir().to_path_buf();
    guard.track_pid(ext_pid);
    guard.track_profile(ext_profile.clone());
    let ext_ws = external.ws_url().to_string();

    // Denied while allow_attach = false.
    let attach_req = SessionArgs {
        action: SessionAction::Open,
        session_id: None,
        backend: Some(BackendKind::Browser),
        mode: Some(SessionMode::Attach),
        driver: None,
        profile: None,
        cdp_url: Some(ext_ws.clone()),
        container_endpoint: None,
        xauthority_path: None,
        app_cmd: Vec::new(),
        window_id: None,
        url: None,
        viewport_width: None,
        viewport_height: None,
        device_scale_factor: None,
        reason: None,
        ..SessionArgs::default_for(SessionAction::Open)
    };
    assert!(mgr.handle_session(attach_req.clone(), &ctx).await.is_err());

    policy.update(
        true,
        ComputerPolicyConfig {
            allow_attach: true,
            allow_hosts: vec![allowed.to_string()],
            ..Default::default()
        },
    );
    let att = mgr.handle_session(attach_req.clone(), &ctx).await.unwrap();
    assert!(att.untrusted);
    mgr.handle_navigate(
        NavigateArgs {
            action: NavigateAction::Goto,
            session_id: None,
            url: Some(format!("{base_url}/page2")),
            tab_id: None,
            ..NavigateArgs::default_for(NavigateAction::Goto)
        },
        &ctx,
    )
    .await
    .unwrap();
    mgr.shutdown_all().await;
    assert!(is_pgid_alive(ext_pid), "closing attached session killed external browser!");
    // Prove external browser is still responsive by re-attaching once.
    mgr.handle_session(attach_req, &ctx).await.unwrap();
    mgr.shutdown_all().await;
    assert!(is_pgid_alive(ext_pid));
    external.shutdown().await;
    assert!(!is_pgid_alive(ext_pid));
    assert!(!ext_profile.exists(), "external temp profile leaked: {ext_profile:?}");

    // 5. Standalone OOP `impromptu-computer` binary launches headless Chromium
    //    even with stalled ambient D-Bus sockets and reaps its PGID on plugin/shutdown.
    let bin = find_oop_bin();
    let mut oop_cmd = tokio::process::Command::new(&bin);
    oop_cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    let _stalled_dbus = {
        let rt = impromptu_computer::desktop::isolation::RuntimeDir::create().unwrap();
        let bus = rt.root().join("bus");
        let listener = std::os::unix::net::UnixListener::bind(&bus).unwrap();
        let addr = format!("unix:path={}", bus.display());
        oop_cmd
            .env("DBUS_SESSION_BUS_ADDRESS", &addr)
            .env("DBUS_SYSTEM_BUS_ADDRESS", &addr)
            .env("AT_SPI_BUS_ADDRESS", &addr)
            .env("XDG_RUNTIME_DIR", rt.root());
        (rt, listener)
    };
    let mut child = oop_cmd.spawn().unwrap();
    let peer = RpcPeer::spawn(
        tokio::io::BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::default(),
    );
    let _: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "oop-pgid",
                "group_configs": {
                    "computer": {
                        "enabled": true,
                        "config": {
                            "browser_bin": chrome.to_string_lossy(),
                            "browser_no_sandbox": true
                        }
                    },
                    "computer_policy": { "enabled": true, "config": {} }
                }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    let oop_open: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &json!({ "name": "computer_session", "args": { "action": "open" }, "turn": 1 }),
            None,
            None,
        )
        .await
        .unwrap();
    let oop_chrome_pid = serde_json::from_str::<Value>(&oop_open.text.unwrap()).unwrap()
        ["session"]["managed_pid"]
        .as_u64()
        .unwrap() as u32;
    guard.track_pid(oop_chrome_pid);
    assert!(is_pgid_alive(oop_chrome_pid));
    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({ "reason": "test complete" }))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    peer.close();
    drop(peer);
    let status = tokio::time::timeout(Duration::from_secs(15), child.wait())
        .await
        .expect("impromptu-computer exit timeout")
        .expect("wait impromptu-computer");
    assert!(status.success(), "impromptu-computer exited {status}");
    assert!(
        !is_pgid_alive(oop_chrome_pid),
        "OOP plugin/shutdown leaked Chromium PGID {oop_chrome_pid}"
    );
}
