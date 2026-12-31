//! Real binary E2E tests for `imp agent mcp` (Streamable HTTP + `--stdio`) and
//! `imp agent mcp config` against a live `imp state --http` SQLite Store server.

use agent_test_common as common;
use clap::Parser;
use impromptu::cli::AgentSubcommand;
use impromptu::{AgentCli, EngineCommand};
use impromptu_core::state::StoreBackendExt;
use impromptu_store_http::{
    digest_bearer_token, BearerToken, HttpStoreBackend, HttpStoreClientConfig, ReconnectBackoff,
};
use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const OWNER_TOKEN: &str = "tok-mcp-cli-alice-owner-1111";
const MUSE_A_STORE_TOK: &str = "tok-mcp-cli-muse-a-store-2222";
const MUSE_B_STORE_TOK: &str = "tok-mcp-cli-muse-b-store-3333";
const MUSE_STDIO_STORE_TOK: &str = "tok-mcp-cli-muse-stdio-4444";

fn isolated_imp_cmd(home: &Path, state_home: &Path) -> Command {
    let mut cmd = common::agent_cmd(home, state_home);
    for key in [
        "DATABASE_URL",
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "GEMINI_API_KEY",
        "IMP_STORE_SOCKET",
        "IMP_STORE_PATH",
        "IMP_STORE_TARGET",
        "IMP_STORE_URL",
        "IMP_STORE_URL_FILE",
        "IMP_STORE_PASSWORD_FILE",
        "IMP_STORE_TOKEN",
        "IMP_STORE_TOKEN_FILE",
        "IMP_CONFIG_PATH",
        "IMP_AGENT",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

fn free_loopback_addr() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local_addr").to_string()
}

struct SpawnedProc {
    child: Child,
    lines_rx: mpsc::Receiver<String>,
    stderr_path: PathBuf,
}

impl SpawnedProc {
    fn spawn(
        home: &Path,
        state_home: &Path,
        stderr_path: PathBuf,
        args: &[&str],
        envs: &[(&str, &str)],
    ) -> Self {
        let stderr_file = fs::File::create(&stderr_path).expect("create stderr file");
        let mut cmd = isolated_imp_cmd(home, state_home);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr_file));
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn imp");
        let stdout = child.stdout.take().expect("stdout pipe");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            lines_rx: rx,
            stderr_path,
        }
    }

    fn next_json_line(&self, timeout: Duration) -> Value {
        let deadline = Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                let err = fs::read_to_string(&self.stderr_path).unwrap_or_default();
                panic!("timed out waiting for JSON line; stderr:\n{err}");
            }
            match self.lines_rx.recv_timeout(rem) {
                Ok(line) if !line.trim().is_empty() => {
                    return serde_json::from_str(&line).unwrap_or_else(|e| {
                        panic!("invalid JSON line '{line}': {e}");
                    });
                }
                Ok(_) => continue,
                Err(_) => {
                    let err = fs::read_to_string(&self.stderr_path).unwrap_or_default();
                    panic!("process stdout closed before JSON line; stderr:\n{err}");
                }
            }
        }
    }

    fn terminate_gracefully(&mut self, timeout: Duration) {
        let _ = kill(Pid::from_raw(self.child.id() as i32), Signal::SIGTERM);
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        panic!("process did not exit within {timeout:?} after SIGTERM");
    }
}

impl Drop for SpawnedProc {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[test]
fn cli_parse_redaction_and_fail_closed_flags() {
    let secret = "tok-raw-secret-xyz-9876";
    let pw_url = "http://alice:pw_secret_999@127.0.0.1:7710";
    let cli = AgentCli::try_parse_from([
        "imp",
        "agent",
        "mcp",
        "--name",
        "muse-a",
        "--token-env",
        secret,
        "--endpoint",
        pw_url,
    ])
    .expect("parse mcp args");
    let dbg = format!("{cli:?}");
    assert!(!dbg.contains(secret), "Debug leaked token-env: {dbg}");
    assert!(!dbg.contains("pw_secret_999"), "Debug leaked url pw: {dbg}");

    // Top-level `imp mcp` alias parses identically to `imp agent mcp` and redacts secrets.
    let alias_cli = AgentCli::try_parse_from([
        "imp",
        "mcp",
        "--name",
        "muse-a",
        "--token-env",
        secret,
        "--endpoint",
        pw_url,
    ])
    .expect("parse imp mcp alias");
    let alias_dbg = format!("{alias_cli:?}");
    assert!(!alias_dbg.contains(secret) && !alias_dbg.contains("pw_secret_999"));
    let Some(EngineCommand::Agent(agent_cmd)) = cli.command else {
        panic!("expected EngineCommand::Agent");
    };
    let Some(AgentSubcommand::Mcp(agent_mcp_args)) = agent_cmd.agent.command else {
        panic!("expected AgentSubcommand::Mcp");
    };
    let Some(EngineCommand::Mcp(alias_mcp_args)) = alias_cli.command else {
        panic!("expected EngineCommand::Mcp");
    };
    assert_eq!(alias_mcp_args, agent_mcp_args);
    assert!(AgentCli::try_parse_from([
        "imp",
        "mcp",
        "--static-agent",
        "--session-idle-ttl-secs",
        "120",
    ])
    .is_ok());
    assert!(AgentCli::try_parse_from(["imp", "mcp", "--session-idle-ttl-secs", "0"]).is_err());
    assert!(AgentCli::try_parse_from([
        "imp",
        "mcp",
        "--stdio",
        "--name",
        "muse-a",
        "--session-idle-ttl-secs",
        "10",
    ])
    .is_err());

    // --stdio requires --name and conflicts with --bind.
    assert!(AgentCli::try_parse_from(["imp", "agent", "mcp", "--stdio"]).is_err());
    assert!(AgentCli::try_parse_from([
        "imp",
        "agent",
        "mcp",
        "--stdio",
        "--name",
        "muse-a",
        "--bind",
        "127.0.0.1:7720",
    ])
    .is_err());

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state_home = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state_home).unwrap();

    // Missing tokens file fails closed (never starts unauthenticated HTTP server).
    let out = isolated_imp_cmd(&home, &state_home)
        .args(["agent", "mcp", "--endpoint", "memory://", "--bind", "127.0.0.1:0"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("imp agent mcp config"), "{stderr}");

    // --service cannot be combined with `imp agent mcp`.
    let out = isolated_imp_cmd(&home, &state_home)
        .args(["agent", "--service", "mcp", "--endpoint", "memory://"])
        .output()
        .unwrap();
    assert!(!out.status.success());

    // Reserved `lead` cannot be minted as an external MCP agent.
    let out = isolated_imp_cmd(&home, &state_home)
        .args(["agent", "mcp", "config", "--name", "lead"])
        .output()
        .unwrap();
    assert!(!out.status.success());

    // `imp agent mcp config --stdio --json` prints ready-to-paste config without minting a file.
    let out = isolated_imp_cmd(&home, &state_home)
        .args([
            "--json",
            "agent",
            "mcp",
            "config",
            "--stdio",
            "--name",
            "muse-local",
            "--endpoint",
            "http://127.0.0.1:7710",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let val: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(val["transport"], "stdio");
    assert_eq!(val["agent"], "agent:muse-local");
    assert_eq!(val["client_config"]["mcpServers"]["impromptu"]["command"], "imp");
    assert!(val["client_config"]["mcpServers"]["impromptu"]["args"]
        .as_array()
        .unwrap()
        .contains(&json!("--static-agent")));

    // Top-level `imp mcp --help` and `imp mcp config --help` work cleanly.
    let help = isolated_imp_cmd(&home, &state_home)
        .args(["mcp", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success(), "{}", String::from_utf8_lossy(&help.stderr));
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("--static-agent"), "{help_text}");
    assert!(help_text.contains("--session-idle-ttl-secs"), "{help_text}");
    assert!(help_text.contains("config"), "{help_text}");

    let cfg_help = isolated_imp_cmd(&home, &state_home)
        .args(["mcp", "config", "--help"])
        .output()
        .unwrap();
    assert!(cfg_help.status.success(), "{}", String::from_utf8_lossy(&cfg_help.stderr));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_config_multi_muse_http_and_stdio_against_real_store_http() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state_home = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state_home).unwrap();

    let cfg_path = tmp.path().join("store.toml");
    fs::write(
        &cfg_path,
        "[models]\nretry = \"invalid\"\n\n[store.http]\nsse_catchup_poll_ms = 50\nsse_heartbeat_ms = 500\n",
    )
    .unwrap();
    let auth_path = tmp.path().join("auth.toml");
    let auth_toml = format!(
        r#"instance_id = "inst-mcp-cli"

[[tokens]]
principal = "human:alice"
scope = "owner"
digest_sha256 = "{}"

[[tokens]]
principal = "agent:muse-a"
scope = "peer"
digest_sha256 = "{}"

[[tokens]]
principal = "agent:muse-b"
scope = "peer"
digest_sha256 = "{}"

[[tokens]]
principal = "agent:muse-stdio"
scope = "peer"
digest_sha256 = "{}"
"#,
        hex::encode(digest_bearer_token(OWNER_TOKEN).unwrap()),
        hex::encode(digest_bearer_token(MUSE_A_STORE_TOK).unwrap()),
        hex::encode(digest_bearer_token(MUSE_B_STORE_TOK).unwrap()),
        hex::encode(digest_bearer_token(MUSE_STDIO_STORE_TOK).unwrap()),
    );
    fs::write(&auth_path, auth_toml).unwrap();

    let db_path = tmp.path().join("store.db");
    let store_addr = free_loopback_addr();
    let store_url = format!("http://{store_addr}");
    let _store_proc = SpawnedProc::spawn(
        &home,
        &state_home,
        tmp.path().join("store.stderr"),
        &[
            "--config",
            &cfg_path.to_string_lossy(),
            "--state",
            &db_path.to_string_lossy(),
            "state",
            "--http",
            &store_addr,
            "--backend",
            "sqlite",
            "--auth-config",
            &auth_path.to_string_lossy(),
            "--output-format",
            "jsonl",
        ],
        &[],
    );
    let banner = _store_proc.next_json_line(Duration::from_secs(20));
    assert_eq!(banner["event"], "listening", "{banner}");

    let muse_b_tok_file = tmp.path().join("muse-b.store.token");
    fs::write(&muse_b_tok_file, MUSE_B_STORE_TOK).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&muse_b_tok_file, fs::Permissions::from_mode(0o600)).unwrap();
    }

    // 1. Mint tokens for muse-a (env) and muse-b (file) via `imp agent mcp config`.
    let tokens_file = tmp.path().join("mcp-agents.toml");
    let tokens_s = tokens_file.to_string_lossy().into_owned();
    let out_a = isolated_imp_cmd(&home, &state_home)
        .args([
            "--json",
            "agent",
            "mcp",
            "config",
            "--name",
            "muse-a",
            "--display-name",
            "Muse Personal",
            "--tokens-file",
            &tokens_s,
            "--state-token-env",
            "MUSE_A_STORE_TOK",
        ])
        .output()
        .unwrap();
    assert!(out_a.status.success(), "{}", String::from_utf8_lossy(&out_a.stderr));
    let cfg_a: Value = serde_json::from_slice(&out_a.stdout).unwrap();
    let mcp_tok_a = cfg_a["bearer_token"].as_str().unwrap().to_string();
    assert_eq!(
        cfg_a["client_config"]["mcpServers"]["impromptu"]["headers"]["Authorization"],
        format!("Bearer {mcp_tok_a}")
    );

    // Duplicate without --rotate fails closed.
    let dup = isolated_imp_cmd(&home, &state_home)
        .args(["agent", "mcp", "config", "--name", "muse-a", "--tokens-file", &tokens_s])
        .output()
        .unwrap();
    assert!(!dup.status.success());

    let out_b = isolated_imp_cmd(&home, &state_home)
        .args([
            "--json",
            "agent",
            "mcp",
            "config",
            "--name",
            "muse-b",
            "--display-name",
            "Muse Work",
            "--tokens-file",
            &tokens_s,
            "--state-token-file",
            &muse_b_tok_file.to_string_lossy(),
        ])
        .output()
        .unwrap();
    assert!(out_b.status.success(), "{}", String::from_utf8_lossy(&out_b.stderr));
    let cfg_b: Value = serde_json::from_slice(&out_b.stdout).unwrap();
    let mcp_tok_b = cfg_b["bearer_token"].as_str().unwrap().to_string();

    let reg_raw = fs::read_to_string(&tokens_file).unwrap();
    assert!(!reg_raw.contains(&mcp_tok_a) && !reg_raw.contains(&mcp_tok_b));

    // Reject single-agent `--scope-token-env` and `--state-token-env` up front for multi-agent.
    for (args, expected) in [
        (
            vec![
                "agent",
                "--scope-token-env",
                "MUSE_A_STORE_TOK",
                "mcp",
                "--endpoint",
                store_url.as_str(),
                "--tokens-file",
                tokens_s.as_str(),
            ],
            "--scope-token-env applies only to a single agent",
        ),
        (
            vec![
                "agent",
                "mcp",
                "--endpoint",
                store_url.as_str(),
                "--tokens-file",
                tokens_s.as_str(),
                "--state-token-env",
                "MUSE_A_STORE_TOK",
            ],
            "--state-token-env applies only to a single agent",
        ),
    ] {
        let bad = isolated_imp_cmd(&home, &state_home)
            .args(&args)
            .output()
            .unwrap();
        assert!(!bad.status.success(), "expected rejection for {args:?}");
        let err = String::from_utf8_lossy(&bad.stderr);
        assert!(err.contains(expected), "args={args:?} stderr={err}");
    }

    // Upstream HTTP State peer tokens are bound to a single principal: dynamic mode
    // fails closed at startup unless --static-agent is passed (no silent downgrade).
    let no_static = isolated_imp_cmd(&home, &state_home)
        .args([
            "agent",
            "mcp",
            "--bind",
            "127.0.0.1:0",
            "--endpoint",
            &store_url,
            "--tokens-file",
            &tokens_s,
        ])
        .env("MUSE_A_STORE_TOK", MUSE_A_STORE_TOK)
        .output()
        .unwrap();
    assert!(!no_static.status.success());
    assert!(
        String::from_utf8_lossy(&no_static.stderr).contains("--static-agent"),
        "{}",
        String::from_utf8_lossy(&no_static.stderr)
    );

    // 2. Start `imp agent mcp --static-agent` serving both Muses over Streamable HTTP against real Store HTTP.
    let mut mcp_proc = SpawnedProc::spawn(
        &home,
        &state_home,
        tmp.path().join("mcp.stderr"),
        &[
            "--json",
            "agent",
            "mcp",
            "--static-agent",
            "--bind",
            "127.0.0.1:0",
            "--endpoint",
            &store_url,
            "--tokens-file",
            &tokens_s,
        ],
        &[("MUSE_A_STORE_TOK", MUSE_A_STORE_TOK)],
    );
    let mcp_banner = mcp_proc.next_json_line(Duration::from_secs(20));
    assert_eq!(mcp_banner["event"], "mcp.listening", "{mcp_banner}");
    assert_eq!(mcp_banner["session_mode"], "static", "{mcp_banner}");
    let banner_str = mcp_banner.to_string();
    assert!(!banner_str.contains(&mcp_tok_a) && !banner_str.contains(MUSE_A_STORE_TOK));
    let mcp_url = mcp_banner["url"].as_str().unwrap().to_string();

    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    // 401 without token, 403 on bad Origin.
    assert_eq!(
        client
            .post(&mcp_url)
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .post(&mcp_url)
            .bearer_auth(&mcp_tok_a)
            .header("origin", "https://evil.example")
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // Initialize both Muses (proves actor registration with empty delegated_tags over HTTP Store).
    let init_a_resp = client
        .post(&mcp_url)
        .bearer_auth(&mcp_tok_a)
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }))
        .send()
        .await
        .unwrap();
    assert_eq!(init_a_resp.status(), StatusCode::OK);
    let sid_a = init_a_resp
        .headers()
        .get("mcp-session-id")
        .map(|v| v.to_str().unwrap().to_string());
    let init_a_body: Value = init_a_resp.json().await.unwrap();
    assert!(init_a_body.get("error").is_none(), "{init_a_body}");
    let sid_a = sid_a.expect("sid_a");

    let init_b_resp = client
        .post(&mcp_url)
        .bearer_auth(&mcp_tok_b)
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }))
        .send()
        .await
        .unwrap();
    let sid_b = init_b_resp
        .headers()
        .get("mcp-session-id")
        .map(|v| v.to_str().unwrap().to_string());
    let init_b_body: Value = init_b_resp.json().await.unwrap();
    assert!(init_b_body.get("error").is_none(), "{init_b_body}");
    let sid_b = sid_b.expect("sid_b");

    // muse-a posts mentioning @muse-b; muse-b reads it via check_messages and creates a task.
    let post_resp: Value = client
        .post(&mcp_url)
        .bearer_auth(&mcp_tok_a)
        .header("mcp-session-id", &sid_a)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "post_message",
                "arguments": { "channel": "main", "content": "hey @muse-b from HTTP CLI" }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(post_resp["result"]["isError"], false, "{post_resp}");
    assert_eq!(
        post_resp["result"]["structuredContent"]["author"],
        "agent:muse-a"
    );
    assert_eq!(post_resp["result"]["structuredContent"]["session_id"], sid_a);
    assert_eq!(
        post_resp["result"]["structuredContent"]["agent_id"],
        "agent:muse-a"
    );

    let check_b: Value = client
        .post(&mcp_url)
        .bearer_auth(&mcp_tok_b)
        .header("mcp-session-id", &sid_b)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "check_messages", "arguments": {} }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(check_b["result"]["isError"], false, "{check_b}");
    assert_eq!(check_b["result"]["structuredContent"]["count"], 1, "{check_b}");

    let task_b: Value = client
        .post(&mcp_url)
        .bearer_auth(&mcp_tok_b)
        .header("mcp-session-id", &sid_b)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "create_task",
                "arguments": { "title": "Follow up from muse-b" }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(task_b["result"]["isError"], false, "{task_b}");

    // DELETE muse-a -> offline; SIGTERM server -> muse-b offline.
    assert_eq!(
        client
            .delete(&mcp_url)
            .bearer_auth(&mcp_tok_a)
            .header("mcp-session-id", &sid_a)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );

    let store_url_c = store_url.clone();
    let owner_store = tokio::task::spawn_blocking(move || {
        let mut cfg = HttpStoreClientConfig::new(
            &store_url_c,
            BearerToken::new(OWNER_TOKEN).unwrap(),
        );
        cfg.backoff = ReconnectBackoff {
            initial_ms: 25,
            max_ms: 150,
            jitter_ratio: 0.0,
        };
        std::sync::Arc::new(HttpStoreBackend::connect(cfg).unwrap())
    })
    .await
    .unwrap();

    let os = std::sync::Arc::clone(&owner_store);
    tokio::task::spawn_blocking(move || {
        let a = os.node_get("agent:muse-a").unwrap().expect("muse-a");
        assert!(a.has_tag("mcp") && a.has_tag("offline"), "{:?}", a.tags);
        let b = os.node_get("agent:muse-b").unwrap().expect("muse-b");
        assert!(b.has_tag("mcp") && !b.has_tag("offline"), "{:?}", b.tags);
    })
    .await
    .unwrap();

    mcp_proc.terminate_gracefully(Duration::from_secs(10));
    let os = std::sync::Arc::clone(&owner_store);
    tokio::task::spawn_blocking(move || {
        let b = os.node_get("agent:muse-b").unwrap().expect("muse-b");
        assert!(b.has_tag("offline"), "{:?}", b.tags);
    })
    .await
    .unwrap();

    // 3. Run `imp agent mcp --stdio --static-agent --name muse-stdio --endpoint <store_url>` with IMP_STORE_TOKEN.
    let stdio_no_static = isolated_imp_cmd(&home, &state_home)
        .args([
            "agent",
            "mcp",
            "--stdio",
            "--name",
            "muse-stdio",
            "--endpoint",
            &store_url,
        ])
        .env("IMP_STORE_TOKEN", MUSE_STDIO_STORE_TOK)
        .output()
        .unwrap();
    assert!(!stdio_no_static.status.success());
    assert!(
        String::from_utf8_lossy(&stdio_no_static.stderr).contains("--static-agent"),
        "{}",
        String::from_utf8_lossy(&stdio_no_static.stderr)
    );

    let stdio_stderr = tmp.path().join("stdio.stderr");
    let mut stdio_child = isolated_imp_cmd(&home, &state_home)
        .args([
            "agent",
            "mcp",
            "--stdio",
            "--static-agent",
            "--name",
            "muse-stdio",
            "--endpoint",
            &store_url,
        ])
        .env("IMP_STORE_TOKEN", MUSE_STDIO_STORE_TOK)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(fs::File::create(&stdio_stderr).unwrap()))
        .spawn()
        .expect("spawn stdio mcp");
    {
        let mut stdin = stdio_child.stdin.take().unwrap();
        let mut stdout = BufReader::new(stdio_child.stdout.take().unwrap());
        let mut rpc = |req: Value| -> Value {
            writeln!(stdin, "{}", serde_json::to_string(&req).unwrap()).unwrap();
            stdin.flush().unwrap();
            let mut line = String::new();
            let n = stdout.read_line(&mut line).unwrap();
            assert!(
                n > 0,
                "unexpected EOF; stderr: {}",
                fs::read_to_string(&stdio_stderr).unwrap_or_default()
            );
            serde_json::from_str(&line).expect("valid NDJSON line")
        };
        let init = rpc(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }));
        assert!(init.get("error").is_none(), "{init}");
        let read = rpc(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "read_channel", "arguments": { "channel": "main" } }
        }));
        assert_eq!(read["result"]["isError"], false, "{read}");
        assert!(
            read["result"]["structuredContent"]
                .to_string()
                .contains("hey @muse-b from HTTP CLI"),
            "{read}"
        );
        let post = rpc(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "post_message", "arguments": { "content": "hi from stdio CLI" } }
        }));
        assert_eq!(
            post["result"]["structuredContent"]["author"],
            "agent:muse-stdio",
            "{post}"
        );
    }
    let status = stdio_child.wait().unwrap();
    assert!(
        status.success(),
        "stdio exit {status}; stderr: {}",
        fs::read_to_string(&stdio_stderr).unwrap_or_default()
    );
    let os = std::sync::Arc::clone(&owner_store);
    tokio::task::spawn_blocking(move || {
        let s = os.node_get("agent:muse-stdio").unwrap().expect("muse-stdio");
        assert!(s.has_tag("mcp") && s.has_tag("offline"), "{:?}", s.tags);
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_top_level_imp_mcp_dynamic_sessions_against_direct_sqlite() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state_home = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state_home).unwrap();

    let db_path = tmp.path().join("dynamic.db");
    let tokens_file = tmp.path().join("mcp-agents.toml");
    let tokens_s = tokens_file.to_string_lossy().into_owned();

    let mint = |name: &str| -> String {
        let out = isolated_imp_cmd(&home, &state_home)
            .args([
                "--json",
                "mcp",
                "config",
                "--name",
                name,
                "--tokens-file",
                &tokens_s,
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let val: Value = serde_json::from_slice(&out.stdout).unwrap();
        val["bearer_token"].as_str().unwrap().to_string()
    };
    let tok_a = mint("muse-a");
    let tok_b = mint("muse-b");

    let mut mcp_proc = SpawnedProc::spawn(
        &home,
        &state_home,
        tmp.path().join("mcp-dyn.stderr"),
        &[
            "--json",
            "mcp",
            "--bind",
            "127.0.0.1:0",
            "--endpoint",
            &db_path.to_string_lossy(),
            "--tokens-file",
            &tokens_s,
            "--session-idle-ttl-secs",
            "60",
        ],
        &[],
    );
    let banner = mcp_proc.next_json_line(Duration::from_secs(20));
    assert_eq!(banner["event"], "mcp.listening", "{banner}");
    assert_eq!(banner["session_mode"], "dynamic", "{banner}");
    let mcp_url = banner["url"].as_str().unwrap().to_string();

    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    let init_conn = |tok: &str| {
        let client = client.clone();
        let url = mcp_url.clone();
        let tok = tok.to_string();
        async move {
            let resp = client
                .post(&url)
                .bearer_auth(&tok)
                .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let sid = resp
                .headers()
                .get("mcp-session-id")
                .expect("mcp-session-id")
                .to_str()
                .unwrap()
                .to_string();
            let body: Value = resp.json().await.unwrap();
            assert!(body.get("error").is_none(), "{body}");
            let agent_id = body["result"]["_meta"]["agent_id"]
                .as_str()
                .unwrap()
                .to_string();
            let agent_name = body["result"]["_meta"]["agent_name"]
                .as_str()
                .unwrap()
                .to_string();
            (sid, agent_id, agent_name, body)
        }
    };

    let (sid_a1, agent_a1, _, init_a1) = init_conn(&tok_a).await;
    let (sid_a2, agent_a2, name_a2, _) = init_conn(&tok_a).await;
    assert_ne!(sid_a1, sid_a2);
    assert_ne!(agent_a1, agent_a2);
    assert!(agent_a1.starts_with("agent:muse-a-"), "{agent_a1}");
    assert!(agent_a2.starts_with("agent:muse-a-"), "{agent_a2}");
    let instr = init_a1["result"]["instructions"].as_str().unwrap();
    assert!(instr.contains(&sid_a1) && instr.contains(&agent_a1), "{instr}");
    assert!(instr.contains("brand-new UUID"), "{instr}");

    // a1 posts to a2; a2 receives it while a1's inbox stays empty.
    let post_a1: Value = client
        .post(&mcp_url)
        .bearer_auth(&tok_a)
        .header("mcp-session-id", &sid_a1)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "post_message",
                "arguments": { "channel": "main", "content": format!("hi @{name_a2}") }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(post_a1["result"]["isError"], false, "{post_a1}");
    assert_eq!(post_a1["result"]["structuredContent"]["author"], agent_a1);

    let check_a2: Value = client
        .post(&mcp_url)
        .bearer_auth(&tok_a)
        .header("mcp-session-id", &sid_a2)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "check_messages", "arguments": {} }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(check_a2["result"]["structuredContent"]["count"], 1, "{check_a2}");

    // Fresh session_id tool arg over sid_a1 spawns a3; switching back to sid_a1 resumes a1.
    let sid_a3 = "550e8400-e29b-41d4-a716-446655440099";
    let call_a3: Value = client
        .post(&mcp_url)
        .bearer_auth(&tok_a)
        .header("mcp-session-id", &sid_a1)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "check_messages",
                "arguments": { "session_id": sid_a3 }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(call_a3["result"]["isError"], false, "{call_a3}");
    let agent_a3 = call_a3["result"]["structuredContent"]["agent_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(call_a3["result"]["structuredContent"]["session_id"], sid_a3);
    assert_ne!(agent_a3, agent_a1);
    assert_ne!(agent_a3, agent_a2);

    // Cross-token session_id fails closed with 403.
    let cross = client
        .post(&mcp_url)
        .bearer_auth(&tok_b)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "check_messages",
                "arguments": { "session_id": sid_a1 }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cross.status(), StatusCode::FORBIDDEN);

    // DELETE sid_a1 marks only a1 offline; a2 and a3 remain online.
    assert_eq!(
        client
            .delete(&mcp_url)
            .bearer_auth(&tok_a)
            .header("mcp-session-id", &sid_a1)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    let online: Value = client
        .post(&mcp_url)
        .bearer_auth(&tok_a)
        .header("mcp-session-id", &sid_a2)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": { "name": "list_agents", "arguments": { "online_only": true } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let online_ids: Vec<&str> = online["result"]["structuredContent"]["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["actor_id"].as_str().unwrap())
        .collect();
    assert!(!online_ids.contains(&agent_a1.as_str()), "{online_ids:?}");
    assert!(online_ids.contains(&agent_a2.as_str()), "{online_ids:?}");
    assert!(online_ids.contains(&agent_a3.as_str()), "{online_ids:?}");

    mcp_proc.terminate_gracefully(Duration::from_secs(10));
}
