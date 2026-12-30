//! In-process and standalone OOP JSON-RPC contract tests for `impromptu-slack`.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use impromptu_core::plugin::{
    METHOD_CONFIG_RELOAD, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_LIST,
    PluginManifest,
};
use impromptu_core::redact::ScopedSecretEnv;
use impromptu_core::rpc::{RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_core::{Context, Plugin};
use impromptu_slack::{
    ENV_SLACK_APP_TOKEN, ENV_SLACK_BOT_TOKEN, METHOD_SLACK_AUTH_TEST, METHOD_SLACK_MANIFEST,
    METHOD_SLACK_SEND, METHOD_SLACK_STATUS, METHOD_SLACK_VERIFY_APP_TOKEN, PLUGIN_NAME,
    RPC_VERSION, SLACK_BIN_NAME, SLACK_MANIFEST_YAML, SLACK_PLUGIN_TOML, Slack,
    run_plugin_io_with_env_and_secrets,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

fn bot_token() -> String {
    ["xoxb", "-9999-8888-rpcbotsecret"].concat()
}

fn app_token() -> String {
    ["xapp", "-1-A09RPC-7777-rpcappsecret"].concat()
}

#[derive(Clone)]
struct RpcMock {
    auth_ok: Arc<AtomicBool>,
    posted: Arc<Mutex<Vec<Value>>>,
}

async fn start_rpc_mock() -> (String, RpcMock) {
    let state = RpcMock {
        auth_ok: Arc::new(AtomicBool::new(true)),
        posted: Arc::new(Mutex::new(Vec::new())),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/api/{method}",
            post(
                |State(st): State<RpcMock>,
                 axum::extract::Path(method): axum::extract::Path<String>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    match method.as_str() {
                        "auth.test" => {
                            if st.auth_ok.load(Ordering::SeqCst)
                                && auth == format!("Bearer {}", bot_token())
                            {
                                Json(json!({
                                    "ok": true,
                                    "team_id": "T09RPC",
                                    "user_id": "U09BOT",
                                    "bot_id": "B09BOT",
                                }))
                            } else {
                                Json(json!({ "ok": false, "error": "invalid_auth" }))
                            }
                        }
                        "apps.connections.open" => {
                            if auth == format!("Bearer {}", app_token()) {
                                Json(json!({
                                    "ok": true,
                                    "url": "wss://wss-primary.slack.com/link/?ticket=MUST_NOT_LEAK",
                                }))
                            } else {
                                Json(json!({ "ok": false, "error": "not_allowed_token_type" }))
                            }
                        }
                        "chat.postMessage" => {
                            st.posted.lock().unwrap().push(body.clone());
                            Json(json!({
                                "ok": true,
                                "channel": body["channel"],
                                "ts": "1735000999.000001",
                            }))
                        }
                        _ => Json(json!({ "ok": false, "error": "unknown_method" })),
                    }
                },
            ),
        )
        .with_state(state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (base, state)
}

fn find_slack_bin() -> Option<PathBuf> {
    if let Some(p) = option_env!("CARGO_BIN_EXE_impromptu-slack") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for cand in [
                dir.join(SLACK_BIN_NAME),
                dir.parent().unwrap_or(dir).join(SLACK_BIN_NAME),
            ] {
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        let root = PathBuf::from(srcdir);
        if let Some(found) = walk_for_bin(&root, 8) {
            return Some(found);
        }
    }
    None
}

fn walk_for_bin(dir: &std::path::Path, depth: usize) -> Option<PathBuf> {
    if depth == 0 {
        return None;
    }
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if p.is_file() && p.file_name().is_some_and(|n| n == SLACK_BIN_NAME) {
            return Some(p);
        }
        if p.is_dir() {
            if let Some(found) = walk_for_bin(&p, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

#[tokio::test]
async fn inproc_rpc_contract_with_scoped_secrets() {
    let plugin = Slack::default();
    assert_eq!(plugin.name(), PLUGIN_NAME);
    let mut ctx = Context::default();
    ctx.install(&plugin).unwrap();

    let (api_base, mock) = start_rpc_mock().await;
    let secrets = vec![
        ScopedSecretEnv::new("slack:bot", ENV_SLACK_BOT_TOKEN, bot_token()).unwrap(),
        ScopedSecretEnv::new("slack:app", ENV_SLACK_APP_TOKEN, app_token()).unwrap(),
    ];
    let (cli_stream, srv_stream) = tokio::io::duplex(64 * 1024);
    let (cli_r, cli_w) = tokio::io::split(cli_stream);
    let (srv_r, srv_w) = tokio::io::split(srv_stream);
    let server = tokio::spawn(async move {
        run_plugin_io_with_env_and_secrets(srv_r, srv_w, &BTreeMap::new(), secrets).await
    });
    let peer = RpcPeer::spawn(
        tokio::io::BufReader::new(cli_r),
        cli_w,
        RpcRegistry::default(),
    );

    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "agent_id": "lead",
                "rpc_version": RPC_VERSION,
                "capabilities": ["events.emit", "graph.read", "graph.write"],
                "config": {
                    "enabled": true,
                    "api_base": api_base,
                    "allowed_channels": ["C09OK"]
                }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello["name"], PLUGIN_NAME);
    // No Store target configured -> background source stays idle.
    assert_eq!(hello["has_background_source"], json!(false));

    let tools: Value = peer
        .call(METHOD_TOOLS_LIST, json!({}), None, None)
        .await
        .unwrap();
    assert_eq!(tools["tools"], json!([]));

    // slack/auth_test passes on ok=true and fails on HTTP 200 ok=false.
    let auth_ok: Value = peer
        .call(METHOD_SLACK_AUTH_TEST, json!({}), None, None)
        .await
        .unwrap();
    assert_eq!(auth_ok["ok"], json!(true));
    assert_eq!(auth_ok["authenticated"], json!(true));
    assert_eq!(auth_ok["identity"]["user_id"], "U09BOT");

    mock.auth_ok.store(false, Ordering::SeqCst);
    let auth_bad: Value = peer
        .call(METHOD_SLACK_AUTH_TEST, json!({}), None, None)
        .await
        .unwrap();
    assert_eq!(auth_bad["ok"], json!(false));
    assert_eq!(auth_bad["authenticated"], json!(false));
    assert!(auth_bad["detail"].as_str().unwrap().contains("invalid_auth"));
    assert!(auth_bad["remediation"].as_str().is_some());

    // slack/verify_app_token verifies without leaking the signed wss:// ticket.
    let app_ok: Value = peer
        .call(METHOD_SLACK_VERIFY_APP_TOKEN, json!({}), None, None)
        .await
        .unwrap();
    assert_eq!(app_ok["ok"], json!(true));
    assert!(!app_ok.to_string().contains("MUST_NOT_LEAK"));

    // slack/manifest returns the bundled YAML.
    let mf: Value = peer
        .call(METHOD_SLACK_MANIFEST, json!({}), None, None)
        .await
        .unwrap();
    assert_eq!(mf["format"], "yaml");
    assert_eq!(mf["manifest"], SLACK_MANIFEST_YAML);

    // slack/send enforces allowed_channels and converts Markdown -> mrkdwn.
    let denied = peer
        .call(
            METHOD_SLACK_SEND,
            json!({ "channel": "C99NO", "text": "hi" }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(denied.code, RpcErrorCode::Forbidden.code());

    let sent: Value = peer
        .call(
            METHOD_SLACK_SEND,
            json!({ "channel": "C09OK", "thread_ts": "1.2", "text": "**done**" }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(sent["ts"], json!(["1735000999.000001"]));
    assert_eq!(mock.posted.lock().unwrap()[0]["text"], "*done*");

    // config/reload updates target_agent and rejects plaintext secrets.
    let reload_ok: Value = peer
        .call(
            METHOD_CONFIG_RELOAD,
            json!({ "config": { "api_base": api_base, "target_agent": "agent:ops" } }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(reload_ok["ok"], json!(true));
    let status: Value = peer
        .call(METHOD_SLACK_STATUS, json!({}), None, None)
        .await
        .unwrap();
    assert_eq!(status["target_agent"], "agent:ops");
    assert_eq!(status["credentials_ready"], json!(true));
    assert!(!status.to_string().contains(&bot_token()));

    let reload_bad = peer
        .call(
            METHOD_CONFIG_RELOAD,
            json!({ "config": { "bot_token": "leak" } }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(reload_bad.code, RpcErrorCode::InvalidParams.code());

    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await.unwrap();
    peer.close();
    server.await.unwrap().expect("server exit clean");
}

#[tokio::test]
async fn standalone_oop_binary_handshake_and_shutdown() {
    let pm: PluginManifest = toml::from_str(SLACK_PLUGIN_TOML).unwrap();
    assert_eq!(serde_json::to_value(pm.cmd).unwrap(), json!([SLACK_BIN_NAME]));

    let bin = find_slack_bin().expect("locate compiled impromptu-slack binary");
    let mut child = tokio::process::Command::new(&bin)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn impromptu-slack");
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let peer = RpcPeer::spawn(
        tokio::io::BufReader::new(stdout),
        stdin,
        RpcRegistry::default(),
    );
    let hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "agent_id": "lead",
                "rpc_version": RPC_VERSION,
                "capabilities": [],
                "config": {}
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello["name"], PLUGIN_NAME);
    assert_eq!(hello["has_background_source"], json!(false));

    let status: Value = peer
        .call(METHOD_SLACK_STATUS, json!({}), None, None)
        .await
        .unwrap();
    assert_eq!(status["credentials_ready"], json!(false));

    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await.unwrap();
    peer.close();
    let exit = tokio::time::timeout(std::time::Duration::from_secs(10), child.wait())
        .await
        .expect("child exit timeout")
        .expect("child wait");
    assert!(exit.success(), "impromptu-slack exited with {exit}");
}
