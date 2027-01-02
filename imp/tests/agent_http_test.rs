//! Real E2E tests for `imp agent` (`EngineCommand::Agent`), `AgentStorePool`
//! multi-store bipartite isolation, subsystem-scoped boot, and `INV-TOPO-16`
//! zero-interrupt `imp store --http` kill/restart survival.

use agent_test_common as common;
use clap::{CommandFactory, Parser};
use impromptu::{
    resolve_agent_pool_config, AgentCli, AgentStorePool, EngineCommand, OutputFormat,
    PRIMARY_STORE_ID,
};
use impromptu_store::{
    generate_store_secret, mint_store_auth_token, CommitError, CommitMeta, CommitOp, NodeQuery,
    Precondition, StoreBackend, StoreRead, StoreReadResult,
};
use impromptu_store_http::{
    digest_bearer_token, BearerToken, HttpEventStream, HttpStoreBackend, HttpStoreClientConfig,
    HttpStoreError, HttpWatchOptions, LeaseAcquireRequest, LeaseReleaseRequest, LeaseRenewRequest,
    ReconnectBackoff, SseMessage,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const ALICE: &str = "human:alice";
const BOB: &str = "human:bob";
const WORKER: &str = "agent:worker-1";

const ALICE_TOKEN: &str = "tok-s2-alice-owner-1122";
const BOB_TOKEN: &str = "tok-s2-bob-owner-3344";
const PRIMARY_WORKER_TOKEN: &str = "tok-s2-worker-primary-5566";
const SECONDARY_WORKER_TOKEN: &str = "tok-s2-worker-secondary-7788";
const READER_B_TOKEN: &str = "tok-s2-reader-b-secondary-9900";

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
        "IMP_POSTGRES_URL",
        "IMP_POSTGRES_URL_FILE",
        "IMP_POSTGRES_PASSWORD_FILE",
        "IMP_POSTGRES_ALLOW_INSECURE_TLS",
        "IMP_POSTGRES_DATABASE",
        "IMP_POSTGRES_TARGET",
        "IMP_CONFIG_PATH",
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
    buffered_lines: Vec<String>,
    stderr_path: PathBuf,
}

impl SpawnedProc {
    fn spawn(
        home: &Path,
        state_home: &Path,
        stderr_path: PathBuf,
        args: &[&str],
        envs: &[(&str, &str)],
    ) -> Result<Self, String> {
        let stderr_file =
            fs::File::create(&stderr_path).map_err(|e| format!("create stderr log: {e}"))?;
        let mut cmd = isolated_imp_cmd(home, state_home);
        cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::from(stderr_file));
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().map_err(|e| format!("spawn imp: {e}"))?;
        let stdout = child.stdout.take().ok_or_else(|| "missing child stdout".to_string())?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Ok(Self { child, lines_rx: rx, buffered_lines: Vec::new(), stderr_path })
    }

    fn next_json_line(&mut self, timeout: Duration) -> Result<Value, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(format!(
                    "timed out waiting for JSON line; stderr={}",
                    self.stderr_text()
                ));
            }
            let line = self.lines_rx.recv_timeout(rem).map_err(|e| {
                format!(
                    "stdout line recv failed ({e}); status={:?}; stderr={}",
                    self.child.try_wait(),
                    self.stderr_text()
                )
            })?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            self.buffered_lines.push(trimmed.to_string());
            return serde_json::from_str(trimmed).map_err(|e| {
                format!("invalid JSON line '{trimmed}': {e}; stderr={}", self.stderr_text())
            });
        }
    }

    fn stderr_text(&self) -> String {
        fs::read_to_string(&self.stderr_path).unwrap_or_default()
    }

    fn stdout_text(&self) -> String {
        self.buffered_lines.join("\n")
    }

    fn stop_gracefully(&mut self) -> std::process::ExitStatus {
        #[cfg(unix)]
        {
            use nix::sys::signal::{kill, Signal};
            use nix::unistd::Pid;
            let _ = kill(Pid::from_raw(self.child.id() as i32), Signal::SIGTERM);
        }
        #[cfg(not(unix))]
        {
            let _ = self.child.kill();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait child") {
                return status;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                return self.child.wait().expect("wait killed child");
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn kill_and_wait(&mut self) -> std::process::ExitStatus {
        let _ = self.child.kill();
        self.child.wait().expect("wait killed child")
    }
}

impl Drop for SpawnedProc {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn spawn_store_http(
    home: &Path,
    state_home: &Path,
    stderr_path: PathBuf,
    bind_addr: &str,
    db_path: &Path,
    auth_cfg: &Path,
    extra_cfg: &Path,
) -> SpawnedProc {
    let db_s = db_path.to_string_lossy().into_owned();
    let auth_s = auth_cfg.to_string_lossy().into_owned();
    let cfg_s = extra_cfg.to_string_lossy().into_owned();
    let mut proc = SpawnedProc::spawn(
        home,
        state_home,
        stderr_path,
        &[
            "--config",
            &cfg_s,
            "--state",
            &db_s,
            "state",
            "--http",
            bind_addr,
            "--backend",
            "sqlite",
            "--auth-config",
            &auth_s,
            "--output-format",
            "jsonl",
        ],
        &[],
    )
    .expect("spawn imp store --http");
    let banner = proc.next_json_line(Duration::from_secs(20)).expect("store listening banner");
    assert_eq!(banner["event"], "listening", "{banner}");
    proc
}

fn write_fast_http_config(dir: &Path, name: &str) -> PathBuf {
    let cfg = dir.join(name);
    // Deliberately include invalid [models] to prove both `imp store --http` and
    // `imp agent` skip `AgentServices` / model config loading.
    fs::write(
        &cfg,
        "[models]\nretry = \"invalid\"\n\n[store.http]\nsse_catchup_poll_ms = 50\nsse_heartbeat_ms = 500\n",
    )
    .expect("write store.toml");
    cfg
}

fn write_single_store_auth(
    dir: &Path,
    file_name: &str,
    instance_id: &str,
    owner_principal: &str,
    owner_token: &str,
    worker_token: &str,
) -> PathBuf {
    let owner_digest = hex::encode(digest_bearer_token(owner_token).expect("owner digest"));
    let worker_digest = hex::encode(digest_bearer_token(worker_token).expect("worker digest"));
    let path = dir.join(file_name);
    let body = format!(
        r#"instance_id = "{instance_id}"

[[tokens]]
principal = "{owner_principal}"
scope = "owner"
digest_sha256 = "{owner_digest}"

[[tokens]]
principal = "{WORKER}"
scope = "peer"
digest_sha256 = "{worker_digest}"
"#
    );
    fs::write(&path, body).expect("write auth.toml");
    path
}

fn connect_http_client(base_url: &str, token: &str) -> HttpStoreBackend {
    let mut cfg =
        HttpStoreClientConfig::new(base_url, BearerToken::new(token).expect("valid token"));
    cfg.connect_timeout = Duration::from_secs(2);
    cfg.request_timeout = Duration::from_secs(5);
    cfg.sse_idle_timeout = Duration::from_secs(5);
    cfg.max_retries = 16;
    cfg.backoff = ReconnectBackoff { initial_ms: 25, max_ms: 150, jitter_ratio: 0.0 };
    HttpStoreBackend::connect(cfg).expect("connect HttpStoreBackend")
}

fn put_msg(id: &str, owner: &str, target: &str, text: &str) -> CommitOp {
    CommitOp::PutNode {
        id: Some(id.to_string()),
        tags: vec!["message".to_string()],
        owner: owner.to_string(),
        body: json!({ "text": text, "target": target }),
    }
}

async fn next_non_heartbeat_sse(stream: &mut HttpEventStream) -> SseMessage {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let msg = tokio::time::timeout_at(deadline, stream.recv())
            .await
            .expect("SSE timeout")
            .expect("SSE closed");
        if !matches!(msg, SseMessage::Heartbeat { .. }) {
            return msg;
        }
    }
}

fn wait_for_agent_event_target(
    agent: &mut SpawnedProc,
    expected_store: &str,
    expected_target: &str,
    timeout: Duration,
) -> Value {
    let deadline = Instant::now() + timeout;
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        assert!(!rem.is_zero(), "timed out waiting for {expected_store}:{expected_target}");
        let line = agent.next_json_line(rem).expect("read imp agent stdout JSONL");
        if line["event"] == "store_event"
            && line["store"] == expected_store
            && line["target"] == expected_target
        {
            return line;
        }
    }
}

#[cfg(target_os = "linux")]
fn process_listening_tcp_ports(pid: u32) -> Vec<u16> {
    let mut socket_inodes = BTreeSet::new();
    let fd_dir = format!("/proc/{pid}/fd");
    if let Ok(entries) = fs::read_dir(&fd_dir) {
        for entry in entries.flatten() {
            if let Ok(link) = fs::read_link(entry.path()) {
                let s = link.to_string_lossy();
                if let Some(inode) = s.strip_prefix("socket:[").and_then(|x| x.strip_suffix(']')) {
                    socket_inodes.insert(inode.to_string());
                }
            }
        }
    }
    let mut ports = Vec::new();
    for table in ["tcp", "tcp6"] {
        let path = format!("/proc/{pid}/net/{table}");
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        for line in raw.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            // col 1 = local_address (hex_ip:hex_port), col 3 = st ("0A" == TCP_LISTEN), col 9 = inode
            if cols.len() > 9 && cols[3] == "0A" && socket_inodes.contains(cols[9]) {
                if let Some((_, hex_port)) = cols[1].split_once(':') {
                    if let Ok(port) = u16::from_str_radix(hex_port, 16) {
                        ports.push(port);
                    }
                }
            }
        }
    }
    ports
}

#[test] // allow_core_test
fn cli_surface_and_fail_closed_validation() {
    let root = AgentCli::command();
    assert!(root.find_subcommand("swarm").is_none());
    assert!(root.find_subcommand("store").is_none());
    assert!(root.find_subcommand("state").is_some_and(|s| !s.is_hide_set()));
    assert!(root.find_subcommand("agent").is_some_and(|s| !s.is_hide_set()));
    let serve = root.find_subcommand("serve").expect("hidden serve compat shim");
    assert!(serve.is_hide_set());
    assert!(serve.find_subcommand("state").is_some());
    assert!(serve.find_subcommand("agent").is_some());

    let parsed = AgentCli::try_parse_from([
        "imp",
        "agent",
        "--state-url",
        "http://127.0.0.1:7710",
        "--state-token-env",
        "MY_PRI_TOK",
        "--secondary-state",
        "shared=https://shared.example",
        "--secondary-token-env",
        "shared=MY_SEC_TOK",
        "--name",
        "worker-1",
        "--role",
        "worker",
        "--once",
    ])
    .expect("parse imp agent");
    let args = match parsed.command.as_ref() {
        Some(EngineCommand::Agent(a)) => &a.agent,
        _ => panic!("expected EngineCommand::Agent"),
    };
    assert_eq!(args.store_url.as_deref(), Some("http://127.0.0.1:7710"));
    assert_eq!(args.store_token_env.as_deref(), Some("MY_PRI_TOK"));
    assert_eq!(args.secondary_stores, ["shared=https://shared.example"]);
    assert_eq!(args.secondary_token_envs, ["shared=MY_SEC_TOK"]);
    assert_eq!(args.name.as_deref(), Some("worker-1"));
    assert_eq!(args.role.as_deref(), Some("worker"));
    assert!(args.once);

    // Non-loopback plaintext HTTP rejected unless --allow-insecure-http is passed.
    std::env::set_var("IMP_S2_CLI_TEST_TOK", "tok-val");
    let bad_http = AgentCli::try_parse_from([
        "imp",
        "agent",
        "--state-url",
        "http://10.20.30.40:7710",
        "--state-token-env",
        "IMP_S2_CLI_TEST_TOK",
    ])
    .unwrap();
    let bad_args = match bad_http.command.as_ref() {
        Some(EngineCommand::Agent(a)) => &a.agent,
        _ => panic!("expected Agent"),
    };
    assert!(resolve_agent_pool_config(&bad_args.as_cli_opts(&bad_http.opts, None))
        .unwrap_err()
        .contains("--allow-insecure-http"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)] // allow_core_test
async fn subsystem_scoped_boot_skips_ui_db_and_opens_zero_listeners() {
    let tmp = tempfile::tempdir().unwrap();
    let [home, state] = ["home", "state"].map(|d| tmp.path().join(d));
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();

    let cfg = write_fast_http_config(tmp.path(), "store.toml");
    let auth = write_single_store_auth(
        tmp.path(),
        "auth.toml",
        "inst_s2_boot",
        ALICE,
        ALICE_TOKEN,
        PRIMARY_WORKER_TOKEN,
    );
    let db = tmp.path().join("store.db");
    let addr = free_loopback_addr();
    let mut store_proc = spawn_store_http(
        &home,
        &state,
        tmp.path().join("store.stderr.log"),
        &addr,
        &db,
        &auth,
        &cfg,
    );

    let agent_home = tmp.path().join("agent_home");
    let agent_state = tmp.path().join("agent_state");
    fs::create_dir_all(&agent_home).unwrap();
    fs::create_dir_all(&agent_state).unwrap();

    let store_url = format!("http://{addr}");
    let mut agent_proc = SpawnedProc::spawn(
        &agent_home,
        &agent_state,
        tmp.path().join("agent.stderr.log"),
        &[
            "--config",
            cfg.to_str().unwrap(),
            "agent",
            "--state-url",
            &store_url,
            "--state-token-env",
            "S2_BOOT_WORKER_TOK",
            "--name",
            "worker-1",
            "--role",
            "worker",
            "--output-format",
            "jsonl",
        ],
        &[("S2_BOOT_WORKER_TOK", PRIMARY_WORKER_TOKEN)],
    )
    .expect("spawn imp agent");

    let ready = agent_proc.next_json_line(Duration::from_secs(15)).expect("imp agent ready banner");
    assert_eq!(ready["event"], "ready", "{ready}");
    assert_eq!(ready["principal"], WORKER, "{ready}");
    assert_eq!(ready["role"], "worker", "{ready}");
    assert_eq!(ready["listening"], false, "{ready}");

    // Zero local DB files / sockets opened in agent state dir.
    assert!(!agent_state.join("impromptu/store.db").exists());
    assert!(!agent_state.join("impromptu/store.db.sock").exists());

    // Zero inbound TCP listeners opened by `imp agent`.
    #[cfg(target_os = "linux")]
    {
        let ports = process_listening_tcp_ports(agent_proc.child.id());
        assert!(
            ports.is_empty(),
            "imp agent must open zero inbound TCP listeners, found {ports:?}"
        );
    }

    let agent_exit = agent_proc.stop_gracefully();
    assert!(
        agent_exit.success(),
        "imp agent exit={agent_exit:?} stderr={}",
        agent_proc.stderr_text()
    );
    let store_exit = store_proc.stop_gracefully();
    assert!(store_exit.success());

    for text in [
        agent_proc.stdout_text(),
        agent_proc.stderr_text(),
        store_proc.stdout_text(),
        store_proc.stderr_text(),
    ] {
        assert!(!text.contains(PRIMARY_WORKER_TOKEN));
        assert!(!text.contains(ALICE_TOKEN));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)] // allow_core_test
async fn multi_store_bipartite_pool_and_credential_isolation() {
    let tmp = tempfile::tempdir().unwrap();
    let [home, state] = ["home", "state"].map(|d| tmp.path().join(d));
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();

    let cfg = write_fast_http_config(tmp.path(), "store.toml");
    let auth_a = write_single_store_auth(
        tmp.path(),
        "auth_a.toml",
        "inst_s2_primary",
        ALICE,
        ALICE_TOKEN,
        PRIMARY_WORKER_TOKEN,
    );
    let auth_b = write_single_store_auth(
        tmp.path(),
        "auth_b.toml",
        "inst_s2_secondary",
        BOB,
        BOB_TOKEN,
        SECONDARY_WORKER_TOKEN,
    );
    let reader_b_digest = hex::encode(digest_bearer_token(READER_B_TOKEN).unwrap());
    fs::OpenOptions::new()
        .append(true)
        .open(&auth_b)
        .and_then(|mut f| {
            use std::io::Write;
            writeln!(
                f,
                "\n[[tokens]]\nprincipal = \"agent:reader-b\"\nscope = \"peer\"\ndigest_sha256 = \"{reader_b_digest}\""
            )
        })
        .expect("append reader-b token to auth_b");

    let db_a = tmp.path().join("primary.db");
    let db_b = tmp.path().join("secondary.db");
    let addr_a = free_loopback_addr();
    let addr_b = free_loopback_addr();
    let mut store_a = spawn_store_http(
        &home,
        &state,
        tmp.path().join("store_a.stderr.log"),
        &addr_a,
        &db_a,
        &auth_a,
        &cfg,
    );
    let mut store_b = spawn_store_http(
        &home,
        &state,
        tmp.path().join("store_b.stderr.log"),
        &addr_b,
        &db_b,
        &auth_b,
        &cfg,
    );

    let url_a = format!("http://{addr_a}");
    let url_b = format!("http://{addr_b}");

    // Cross-token rejection check: primary token MUST fail on secondary Store (and vice versa).
    let cross_b = HttpStoreBackend::connect(HttpStoreClientConfig::new(
        &url_b,
        BearerToken::new(PRIMARY_WORKER_TOKEN).unwrap(),
    ));
    assert!(
        matches!(cross_b, Err(HttpStoreError::Unauthorized(_))),
        "secondary store must reject primary token: {cross_b:?}"
    );
    let cross_a = HttpStoreBackend::connect(HttpStoreClientConfig::new(
        &url_a,
        BearerToken::new(SECONDARY_WORKER_TOKEN).unwrap(),
    ));
    assert!(
        matches!(cross_a, Err(HttpStoreError::Unauthorized(_))),
        "primary store must reject secondary token: {cross_a:?}"
    );

    // Connect AgentStorePool using distinct env vars per Store via `--states-config` TOML.
    std::env::set_var("S2_MULTI_PRI_TOK", PRIMARY_WORKER_TOKEN);
    std::env::set_var("S2_MULTI_SEC_TOK", SECONDARY_WORKER_TOKEN);
    let stores_cfg_path = tmp.path().join("stores.toml");
    fs::write(
        &stores_cfg_path,
        format!(
            r#"[primary]
url = "{url_a}"
token_env = "S2_MULTI_PRI_TOK"

[secondary.shared]
url = "{url_b}"
token_env = "S2_MULTI_SEC_TOK"
"#
        ),
    )
    .unwrap();

    let cli = AgentCli::try_parse_from([
        "imp",
        "agent",
        "--states-config",
        stores_cfg_path.to_str().unwrap(),
        "--name",
        "worker-1",
        "--role",
        "worker",
    ])
    .unwrap();
    let args = match cli.command.as_ref() {
        Some(EngineCommand::Agent(a)) => &a.agent,
        _ => panic!("expected Agent"),
    };
    let cli_opts = args.as_cli_opts(&cli.opts, None);
    let pool_cfg = resolve_agent_pool_config(&cli_opts).expect("resolve stores config");
    let pool_dbg = format!("{pool_cfg:?}");
    assert!(!pool_dbg.contains(PRIMARY_WORKER_TOKEN));
    assert!(!pool_dbg.contains(SECONDARY_WORKER_TOKEN));

    let pool = tokio::task::spawn_blocking(move || AgentStorePool::connect(pool_cfg))
        .await
        .unwrap()
        .expect("connect AgentStorePool");
    assert_eq!(pool.store_ids(), [PRIMARY_STORE_ID, "shared"]);
    assert_ne!(
        pool.primary().sync_meta().store_uid,
        pool.get("shared").unwrap().sync_meta().store_uid
    );

    // Also spawn a real `imp agent` process attached to both Stores via CLI flags.
    let agent_home = tmp.path().join("agent_home");
    let agent_state = tmp.path().join("agent_state");
    fs::create_dir_all(&agent_home).unwrap();
    fs::create_dir_all(&agent_state).unwrap();
    let mut agent_proc = SpawnedProc::spawn(
        &agent_home,
        &agent_state,
        tmp.path().join("agent.stderr.log"),
        &[
            "agent",
            "--state-url",
            &url_a,
            "--state-token-env",
            "S2_PROC_PRI_TOK",
            "--secondary-state",
            &format!("shared={url_b}"),
            "--secondary-token-env",
            "shared=S2_PROC_SEC_TOK",
            "--name",
            "worker-1",
            "--role",
            "worker",
            "--output-format",
            "jsonl",
        ],
        &[("S2_PROC_PRI_TOK", PRIMARY_WORKER_TOKEN), ("S2_PROC_SEC_TOK", SECONDARY_WORKER_TOKEN)],
    )
    .expect("spawn multi-store imp agent");
    let ready = agent_proc.next_json_line(Duration::from_secs(15)).expect("agent ready");
    assert_eq!(ready["event"], "ready", "{ready}");
    assert_eq!(ready["secondary_ids"], json!(["shared"]), "{ready}");

    // Isolated commits to primary vs secondary ("shared") never cross stores.
    pool.commit_with_retry(
        PRIMARY_STORE_ID,
        &[Precondition::NodeVersion { id: "pri-only-1".into(), expected: 0 }],
        &[put_msg("pri-only-1", WORKER, ALICE, "private-msg")],
        &CommitMeta::with_client_op_id("s2-pri-1"),
    )
    .await
    .expect("commit on primary");

    pool.commit_with_retry(
        "shared",
        &[Precondition::NodeVersion { id: "sec-only-1".into(), expected: 0 }],
        &[put_msg("sec-only-1", WORKER, BOB, "shared-msg")],
        &CommitMeta::with_client_op_id("s2-sec-1"),
    )
    .await
    .expect("commit on shared");

    // Primary and secondary streams deliver independently, so accept either arrival order
    // without discarding the other store's event.
    let mut ev_pri = None;
    let mut ev_sec = None;
    let ev_deadline = Instant::now() + Duration::from_secs(10);
    while ev_pri.is_none() || ev_sec.is_none() {
        let rem = ev_deadline.saturating_duration_since(Instant::now());
        assert!(
            !rem.is_zero(),
            "timed out waiting for pri-only-1/sec-only-1 (pri={}, sec={}, seen={:?})",
            ev_pri.is_some(),
            ev_sec.is_some(),
            agent_proc.buffered_lines
        );
        let line = agent_proc.next_json_line(rem).unwrap_or_else(|e| {
            panic!(
                "read imp agent stdout JSONL: {e} (pri={}, sec={}, seen={:?})",
                ev_pri.is_some(),
                ev_sec.is_some(),
                agent_proc.buffered_lines
            )
        });
        if line["event"] == "store_event" {
            if line["store"] == PRIMARY_STORE_ID && line["target"] == "pri-only-1" {
                ev_pri = Some(line);
            } else if line["store"] == "shared" && line["target"] == "sec-only-1" {
                ev_sec = Some(line);
            }
        }
    }
    assert_eq!(ev_pri.unwrap()["store"], PRIMARY_STORE_ID);
    assert_eq!(ev_sec.unwrap()["store"], "shared");

    // Verify StoreRouter isolates nodes across primary vs shared.
    let router = pool.into_store_router().expect("StoreRouter");
    let pri_slot = router.resolve(Some(PRIMARY_STORE_ID)).unwrap();
    let sec_slot = router.resolve(Some("shared")).unwrap();
    assert!(matches!(
        pri_slot.store.read(StoreRead::Node { id: "sec-only-1".into() }).unwrap(),
        StoreReadResult::Node(None)
    ));
    assert!(matches!(
        sec_slot.store.read(StoreRead::Node { id: "pri-only-1".into() }).unwrap(),
        StoreReadResult::Node(None)
    ));

    // Verify read_only = true + distinct per-store scoped secondary principal (agent:reader-b).
    std::env::set_var("S2_RO_PRI_TOK", PRIMARY_WORKER_TOKEN);
    std::env::set_var("S2_RO_READER_TOK", READER_B_TOKEN);
    let ro_cfg_path = tmp.path().join("stores_ro.toml");
    fs::write(
        &ro_cfg_path,
        format!(
            r#"[primary]
url = "{url_a}"
token_env = "S2_RO_PRI_TOK"

[secondary.shared]
url = "{url_b}"
token_env = "S2_RO_READER_TOK"
read_only = true
"#
        ),
    )
    .unwrap();
    let ro_cli = AgentCli::try_parse_from([
        "imp",
        "agent",
        "--states-config",
        ro_cfg_path.to_str().unwrap(),
        "--name",
        "worker-1",
    ])
    .unwrap();
    let ro_args = match ro_cli.command.as_ref() {
        Some(EngineCommand::Agent(a)) => &a.agent,
        _ => panic!("expected Agent"),
    };
    let ro_pool_cfg = resolve_agent_pool_config(&ro_args.as_cli_opts(&ro_cli.opts, None)).unwrap();
    let ro_pool = tokio::task::spawn_blocking(move || AgentStorePool::connect(ro_pool_cfg))
        .await
        .unwrap()
        .expect("connect pool with distinct secondary principal");
    assert_eq!(ro_pool.agent_principal(), WORKER);
    assert_eq!(ro_pool.get("shared").unwrap().caller_principal(), "agent:reader-b");
    assert!(ro_pool.get("shared").unwrap().is_read_only());

    assert!(matches!(
        ro_pool
            .commit_with_retry(
                "shared",
                &[],
                &[put_msg("ro-blocked-node", "agent:reader-b", BOB, "must fail")],
                &CommitMeta::with_client_op_id("s2-ro-blocked-1"),
            )
            .await,
        Err(CommitError::PermissionDenied(_))
    ));
    assert!(matches!(
        ro_pool
            .acquire_lease_with_retry(
                "shared",
                &LeaseAcquireRequest {
                    namespace: "worker".into(),
                    key: "ro-slot".into(),
                    holder_boot_id: "boot_ro".into(),
                    ttl_ms: Some(10_000),
                },
            )
            .await,
        Err(HttpStoreError::Forbidden(_))
    ));
    assert!(matches!(
        ro_pool
            .renew_lease_with_retry(
                "shared",
                &LeaseRenewRequest {
                    namespace: "worker".into(),
                    key: "ro-slot".into(),
                    holder_boot_id: "boot_ro".into(),
                    fencing_token: 1,
                    ttl_ms: Some(10_000),
                },
            )
            .await,
        Err(HttpStoreError::Forbidden(_))
    ));
    assert!(matches!(
        ro_pool
            .release_lease_with_retry(
                "shared",
                &LeaseReleaseRequest {
                    namespace: "worker".into(),
                    key: "ro-slot".into(),
                    holder_boot_id: "boot_ro".into(),
                    fencing_token: 1,
                    complete: true,
                },
            )
            .await,
        Err(HttpStoreError::Forbidden(_))
    ));
    assert!(matches!(
        ro_pool
            .get("shared")
            .unwrap()
            .store()
            .read(StoreRead::Node { id: "ro-blocked-node".into() })
            .unwrap(),
        StoreReadResult::Node(None)
    ));
    drop(ro_pool);

    // Verify HMAC tokens minted for distinct stores also stay isolated.
    let secret = generate_store_secret().unwrap();
    let tok_a = mint_store_auth_token(&secret, Some("scope-a"), WORKER).unwrap();
    let tok_b = mint_store_auth_token(&secret, Some("scope-b"), WORKER).unwrap();
    assert_ne!(tok_a, tok_b);

    let _ = agent_proc.stop_gracefully();
    let _ = store_a.stop_gracefully();
    let _ = store_b.stop_gracefully();

    for text in [
        agent_proc.stdout_text(),
        agent_proc.stderr_text(),
        store_a.stderr_text(),
        store_b.stderr_text(),
    ] {
        assert!(!text.contains(PRIMARY_WORKER_TOKEN));
        assert!(!text.contains(SECONDARY_WORKER_TOKEN));
        assert!(!text.contains(READER_B_TOKEN));
        assert!(!text.contains(ALICE_TOKEN));
        assert!(!text.contains(BOB_TOKEN));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)] // allow_core_test
async fn inv_topo_16_zero_interrupt_rolling_promote_survival() {
    let tmp = tempfile::tempdir().unwrap();
    let [home, state] = ["home", "state"].map(|d| tmp.path().join(d));
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();

    let cfg = write_fast_http_config(tmp.path(), "store.toml");
    let auth = write_single_store_auth(
        tmp.path(),
        "auth.toml",
        "inst_s2_rolling",
        ALICE,
        ALICE_TOKEN,
        PRIMARY_WORKER_TOKEN,
    );
    let db = tmp.path().join("rolling.db");
    let addr = free_loopback_addr();
    let url = format!("http://{addr}");

    let mut store_v1 = spawn_store_http(
        &home,
        &state,
        tmp.path().join("store_v1.stderr.log"),
        &addr,
        &db,
        &auth,
        &cfg,
    );

    let agent_home = tmp.path().join("agent_home");
    let agent_state = tmp.path().join("agent_state");
    fs::create_dir_all(&agent_home).unwrap();
    fs::create_dir_all(&agent_state).unwrap();

    // 1. Spawn real `imp agent` child process + AgentStorePool client.
    let mut agent_proc = SpawnedProc::spawn(
        &agent_home,
        &agent_state,
        tmp.path().join("agent.stderr.log"),
        &[
            "--config",
            cfg.to_str().unwrap(),
            "agent",
            "--state-url",
            &url,
            "--state-token-env",
            "S2_ROLLING_WORKER_TOK",
            "--name",
            "worker-1",
            "--role",
            "worker",
            "--output-format",
            "jsonl",
        ],
        &[("S2_ROLLING_WORKER_TOK", PRIMARY_WORKER_TOKEN)],
    )
    .expect("spawn imp agent");

    let ready = agent_proc.next_json_line(Duration::from_secs(15)).expect("agent ready banner");
    assert_eq!(ready["event"], "ready", "{ready}");
    assert!(ready["fencing_token"].as_u64().is_some(), "{ready}");
    assert_eq!(ready["listening"], false, "{ready}");

    std::env::set_var("S2_POOL_ROLLING_TOK", PRIMARY_WORKER_TOKEN);
    let cli = AgentCli::try_parse_from([
        "imp",
        "agent",
        "--state-url",
        &url,
        "--state-token-env",
        "S2_POOL_ROLLING_TOK",
        "--name",
        "worker-1",
        "--role",
        "worker",
    ])
    .unwrap();
    let args = match cli.command.as_ref() {
        Some(EngineCommand::Agent(a)) => &a.agent,
        _ => panic!("expected Agent"),
    };
    let pool_cfg = resolve_agent_pool_config(&args.as_cli_opts(&cli.opts, None)).unwrap();
    let pool = tokio::task::spawn_blocking(move || AgentStorePool::connect(pool_cfg))
        .await
        .unwrap()
        .expect("pool connect");
    let alice = connect_http_client(&url, ALICE_TOKEN);

    // 2. Open SSE stream on pool + verify pre-restart lease, wake, and commit.
    let base_seq = ready["primary_head_seq"].as_u64().unwrap();
    let mut pool_sse = pool
        .watch_events(
            PRIMARY_STORE_ID,
            HttpWatchOptions { since_seq: Some(base_seq), ..Default::default() },
        )
        .unwrap();
    assert!(matches!(next_non_heartbeat_sse(&mut pool_sse).await, SseMessage::Hello(_)));

    let acq = pool
        .acquire_lease_with_retry(
            PRIMARY_STORE_ID,
            &LeaseAcquireRequest {
                namespace: "worker".into(),
                key: "slot-1".into(),
                holder_boot_id: "boot_test_pool_1".into(),
                ttl_ms: Some(30_000),
            },
        )
        .await
        .expect("acquire worker lease");
    assert_eq!(acq.lease.fencing_token, 1);

    // Wake round-trip before Store restart.
    alice
        .commit_with_meta(
            ALICE,
            &[Precondition::NodeVersion { id: "wake-pre-1".into(), expected: 0 }],
            &[put_msg("wake-pre-1", ALICE, WORKER, "hello before restart")],
            &CommitMeta::with_client_op_id("op-wake-pre-1"),
        )
        .expect("commit wake-pre-1");

    let _ = wait_for_agent_event_target(
        &mut agent_proc,
        PRIMARY_STORE_ID,
        "wake-pre-1",
        Duration::from_secs(10),
    );
    let mut pool_targets = Vec::new();
    while !pool_targets.iter().any(|t| t == "wake-pre-1") {
        if let SseMessage::Event(ev) = next_non_heartbeat_sse(&mut pool_sse).await {
            pool_targets.push(ev.target);
        }
    }

    // Commit a pre-restart idempotent op whose retry must deduplicate post-restart.
    let inflight_op = [put_msg("msg-inflight-1", WORKER, ALICE, "inflight payload")];
    let c_pre = pool
        .commit_with_retry(
            PRIMARY_STORE_ID,
            &[Precondition::NodeVersion { id: "msg-inflight-1".into(), expected: 0 }],
            &inflight_op,
            &CommitMeta::with_client_op_id("op-inflight-1"),
        )
        .await
        .expect("commit op-inflight-1");
    assert!(!c_pre.deduped);

    // 3. Kill `imp store --http` v1 while agent & pool SSE/retry loops are active!
    drop(alice);
    let _kill_status = tokio::task::spawn_blocking(move || store_v1.kill_and_wait()).await.unwrap();

    // Wait briefly while Store is down and assert `imp agent` never exited/aborted.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        agent_proc.child.try_wait().unwrap().is_none(),
        "imp agent exited when imp store --http died; stderr={}",
        agent_proc.stderr_text()
    );

    // Launch an in-flight lease renewal + idempotent commit while Store is down,
    // then restart `imp store --http` on the exact same address.
    let pool_for_commit = pool.clone();
    let restart_commit_task = tokio::spawn(async move {
        pool_for_commit
            .commit_with_retry(
                PRIMARY_STORE_ID,
                &[Precondition::NodeVersion { id: "msg-during-restart".into(), expected: 0 }],
                &[put_msg("msg-during-restart", WORKER, ALICE, "committed across restart")],
                &CommitMeta::with_client_op_id("op-during-restart"),
            )
            .await
    });
    let pool_for_lease = pool.clone();
    let restart_lease_task = tokio::spawn(async move {
        pool_for_lease
            .renew_lease_with_retry(
                PRIMARY_STORE_ID,
                &LeaseRenewRequest {
                    namespace: "worker".into(),
                    key: "slot-1".into(),
                    holder_boot_id: "boot_test_pool_1".into(),
                    fencing_token: acq.lease.fencing_token,
                    ttl_ms: Some(45_000),
                },
            )
            .await
    });

    // Restart `imp store --http` v2 on the same address and same SQLite backing DB.
    let mut store_v2 = tokio::task::spawn_blocking({
        let home = home.clone();
        let state = state.clone();
        let err_p = tmp.path().join("store_v2.stderr.log");
        let addr = addr.clone();
        let db = db.clone();
        let auth = auth.clone();
        let cfg = cfg.clone();
        move || spawn_store_http(&home, &state, err_p, &addr, &db, &auth, &cfg)
    })
    .await
    .unwrap();

    let during_res =
        restart_commit_task.await.unwrap().expect("commit_with_retry survived store restart");
    assert!(!during_res.deduped);
    let renewed =
        restart_lease_task.await.unwrap().expect("renew_lease_with_retry survived store restart");
    assert_eq!(renewed.lease.fencing_token, 1);

    // 4. Emit post-restart wake & verify Last-Event-ID resume with zero missed events.
    let alice_v2 = connect_http_client(&url, ALICE_TOKEN);
    alice_v2
        .commit_with_meta(
            ALICE,
            &[Precondition::NodeVersion { id: "wake-post-1".into(), expected: 0 }],
            &[put_msg("wake-post-1", ALICE, WORKER, "hello after restart")],
            &CommitMeta::with_client_op_id("op-wake-post-1"),
        )
        .expect("commit wake-post-1");

    // Agent must STILL be alive and receive both `msg-during-restart` and `wake-post-1`.
    assert!(
        agent_proc.child.try_wait().unwrap().is_none(),
        "imp agent must stay alive across Store restart"
    );
    let _ = wait_for_agent_event_target(
        &mut agent_proc,
        PRIMARY_STORE_ID,
        "msg-during-restart",
        Duration::from_secs(15),
    );
    let _ = wait_for_agent_event_target(
        &mut agent_proc,
        PRIMARY_STORE_ID,
        "wake-post-1",
        Duration::from_secs(15),
    );
    // Ensure `wake-pre-1` was NOT re-delivered after reconnect.
    let pre_count = agent_proc
        .buffered_lines
        .iter()
        .filter(|l| l.contains("\"target\":\"wake-pre-1\""))
        .count();
    assert_eq!(pre_count, 1, "expected wake-pre-1 exactly once");

    // Pool SSE stream also resumed via Last-Event-ID with zero missed events.
    while !pool_targets.iter().any(|t| t == "wake-post-1") {
        match next_non_heartbeat_sse(&mut pool_sse).await {
            SseMessage::Hello(_) => {}
            SseMessage::Event(ev) => pool_targets.push(ev.target),
            other => panic!("unexpected SSE message after restart: {other:?}"),
        }
    }
    assert!(pool_targets.iter().any(|t| t == "msg-inflight-1"));
    assert!(pool_targets.iter().any(|t| t == "msg-during-restart"));
    assert!(pool_targets.iter().any(|t| t == "wake-post-1"));

    // 5. Retrying `op-inflight-1` after restart deduplicates cleanly via `client_op_id`.
    let c_retry = pool
        .commit_with_retry(
            PRIMARY_STORE_ID,
            &[Precondition::NodeVersion { id: "msg-inflight-1".into(), expected: 0 }],
            &inflight_op,
            &CommitMeta::with_client_op_id("op-inflight-1"),
        )
        .await
        .expect("idempotent retry after restart");
    assert!(c_retry.deduped, "retry must deduplicate via client_op_id");
    assert_eq!(c_retry.head_seq, c_pre.head_seq);

    // Verify only one `msg-inflight-1` node exists and release lease.
    let queried = pool.primary().store().node_query(NodeQuery::default()).expect("node_query");
    assert_eq!(queried.iter().filter(|n| n.id == "msg-inflight-1").count(), 1);
    let rel = pool
        .release_lease_with_retry(
            PRIMARY_STORE_ID,
            &LeaseReleaseRequest {
                namespace: "worker".into(),
                key: "slot-1".into(),
                holder_boot_id: "boot_test_pool_1".into(),
                fencing_token: renewed.lease.fencing_token,
                complete: true,
            },
        )
        .await
        .expect("release lease");
    assert!(rel.completed);

    // 6. Graceful shutdown of `imp agent` exits 0 and releases its actor lease.
    let agent_exit = agent_proc.stop_gracefully();
    assert!(
        agent_exit.success(),
        "imp agent shutdown status={agent_exit:?} stderr={}",
        agent_proc.stderr_text()
    );
    match alice_v2.read(StoreRead::Node { id: "lease:actor:worker-1".into() }).unwrap() {
        StoreReadResult::Node(Some(n)) => {
            assert_eq!(n.body["expires_at_ms"], 0, "actor lease must release on shutdown");
        }
        other => panic!("expected released actor lease node, got {other:?}"),
    }

    drop(pool_sse);
    drop(pool);
    drop(alice_v2);
    let _ = store_v2.stop_gracefully();

    for text in [agent_proc.stdout_text(), agent_proc.stderr_text(), store_v2.stderr_text()] {
        assert!(!text.contains(PRIMARY_WORKER_TOKEN));
        assert!(!text.contains(ALICE_TOKEN));
    }
    let _ = OutputFormat::Jsonl;
}

async fn read_pool_primary(pool: &AgentStorePool, req: StoreRead) -> StoreReadResult {
    let store = pool.primary().store().clone();
    tokio::task::spawn_blocking(move || store.backend().read(req))
        .await
        .expect("join store read")
        .expect("store read")
}

async fn connect_pool_from_cli_args(
    args: &[&str],
    cfg_path: Option<&Path>,
) -> Result<AgentStorePool, String> {
    let cli = AgentCli::try_parse_from(args).map_err(|e| e.to_string())?;
    let a = match cli.command.as_ref() {
        Some(EngineCommand::Agent(a)) => &a.agent,
        _ => panic!("expected EngineCommand::Agent"),
    };
    let mut cli_opts = a.as_cli_opts(&cli.opts, None);
    if cfg_path.is_some() {
        cli_opts.config_path = cfg_path;
    }
    let pool_cfg = resolve_agent_pool_config(&cli_opts)?;
    tokio::task::spawn_blocking(move || AgentStorePool::connect(pool_cfg))
        .await
        .expect("join AgentStorePool::connect")
}

/// Shared behavioral conformance suite executed identically across SQLite, HTTP Store,
/// registered custom plugin backend, and real ephemeral TCP+TLS PostgreSQL.
async fn run_agent_backend_conformance<F>(
    label: &str,
    pool_a: &AgentStorePool,
    pool_b: &AgentStorePool,
    seed_owner_policy: F,
) where
    F: FnOnce(Value) -> Result<(), String> + Send + 'static,
{
    use impromptu_store::{Handle, OMITTED_ACTOR, POLICY_PROTECTED_WRITES};

    assert_eq!(pool_a.agent_principal(), "agent:worker-1", "{label}");
    assert_eq!(pool_b.agent_principal(), "agent:worker-2", "{label}");
    let pfx = format!("conf_{}", label.replace('-', "_"));
    let tag = format!("tag_{pfx}");
    let n1 = format!("{pfx}:n1");
    let n2 = format!("{pfx}:n2");

    // 1. Nodes + idempotent client_op_id replay + cross-agent read.
    let create_meta = CommitMeta {
        client_op_id: Some(format!("op-{pfx}-create-1")),
        ..Default::default()
    };
    let create_ops = vec![
        CommitOp::PutNode {
            id: Some(n1.clone()),
            tags: vec![tag.clone()],
            owner: "agent:worker-1".into(),
            body: json!({ "v": 1, "backend": label }),
        },
        CommitOp::PutNode {
            id: Some(n2.clone()),
            tags: vec![tag.clone()],
            owner: "agent:worker-1".into(),
            body: json!({ "v": 1, "backend": label }),
        },
    ];
    let r1 = pool_a
        .commit_with_retry(PRIMARY_STORE_ID, &[], &create_ops, &create_meta)
        .await
        .unwrap_or_else(|e| panic!("{label}: create nodes: {e:?}"));
    let r1_dup = pool_a
        .commit_with_retry(PRIMARY_STORE_ID, &[], &create_ops, &create_meta)
        .await
        .unwrap_or_else(|e| panic!("{label}: replay create nodes: {e:?}"));
    assert_eq!(r1.nodes.len(), r1_dup.nodes.len(), "{label}: dedupe replay");
    match read_pool_primary(pool_b, StoreRead::Node { id: n1.clone() }).await {
        StoreReadResult::Node(Some(n)) => {
            assert_eq!(n.version, 1, "{label}: dedupe must not bump version");
            assert_eq!(n.body["backend"], label, "{label}");
        }
        other => panic!("{label}: expected {n1}, got {other:?}"),
    }

    // 2. Edges & bounded queries.
    pool_a
        .commit_with_retry(
            PRIMARY_STORE_ID,
            &[],
            &[CommitOp::PutEdge {
                actor: "agent:worker-1".into(),
                src: n1.clone(),
                dst: Handle::Node(n2.clone()),
                kind: Some("links".into()),
            }],
            &CommitMeta::default(),
        )
        .await
        .unwrap_or_else(|e| panic!("{label}: put edge: {e:?}"));
    match read_pool_primary(
        pool_b,
        StoreRead::Nodes {
            owner: None,
            tags: vec![tag.clone()],
            any_tags: vec![],
            exclude_tags: vec![],
            order_by: None,
            limit: Some(10),
        },
    )
    .await
    {
        StoreReadResult::Nodes(nodes) => {
            let ids: BTreeSet<String> = nodes.into_iter().map(|n| n.id).collect();
            assert_eq!(ids, BTreeSet::from([n1.clone(), n2.clone()]), "{label}: node query");
        }
        other => panic!("{label}: expected Nodes, got {other:?}"),
    }
    match read_pool_primary(
        pool_b,
        StoreRead::Edges {
            src: Some(n1.clone()),
            dst: None,
            kind: Some("links".into()),
        },
    )
    .await
    {
        StoreReadResult::Edges(edges) => {
            assert_eq!(edges.len(), 1, "{label}: edge count");
            assert_eq!(edges[0].dst, Handle::Node(n2.clone()).as_str(), "{label}: edge dst");
        }
        other => panic!("{label}: expected Edges, got {other:?}"),
    }

    // 3. CAS version conflict returns typed PreconditionFailed.
    pool_a
        .commit_with_retry(
            PRIMARY_STORE_ID,
            &[Precondition::NodeVersion { id: n1.clone(), expected: 1 }],
            &[CommitOp::PatchNode {
                id: n1.clone(),
                patch: json!({ "v": 2 }),
                actor: "agent:worker-1".into(),
            }],
            &CommitMeta::default(),
        )
        .await
        .unwrap_or_else(|e| panic!("{label}: advance n1 to v2: {e:?}"));
    let stale = pool_b
        .commit_with_retry(
            PRIMARY_STORE_ID,
            &[Precondition::NodeVersion { id: n1.clone(), expected: 1 }],
            &[CommitOp::PatchNode {
                id: n1.clone(),
                patch: json!({ "v": 99 }),
                actor: "agent:worker-2".into(),
            }],
            &CommitMeta::default(),
        )
        .await;
    assert!(
        matches!(stale, Err(CommitError::PreconditionFailed(_))),
        "{label}: expected PreconditionFailed, got {stale:?}"
    );

    // 4. Multi-agent concurrent CAS commits: strictly 1 winner, 1 PreconditionFailed.
    for round in 0..6 {
        let rid = format!("{pfx}:race:{round}");
        pool_a
            .commit_with_retry(
                PRIMARY_STORE_ID,
                &[],
                &[CommitOp::PutNode {
                    id: Some(rid.clone()),
                    tags: vec!["race".into()],
                    owner: "agent:worker-1".into(),
                    body: json!({ "winner": "none" }),
                }],
                &CommitMeta::default(),
            )
            .await
            .unwrap_or_else(|e| panic!("{label}: seed {rid}: {e:?}"));
        let pre = vec![Precondition::NodeVersion { id: rid.clone(), expected: 1 }];
        let ops_a = vec![CommitOp::PatchNode {
            id: rid.clone(),
            patch: json!({ "winner": "worker-1" }),
            actor: "agent:worker-1".into(),
        }];
        let ops_b = vec![CommitOp::PatchNode {
            id: rid.clone(),
            patch: json!({ "winner": "worker-2" }),
            actor: "agent:worker-2".into(),
        }];
        let meta_a = CommitMeta {
            client_op_id: Some(format!("op-{rid}-a")),
            ..Default::default()
        };
        let meta_b = CommitMeta {
            client_op_id: Some(format!("op-{rid}-b")),
            ..Default::default()
        };
        let (ra, rb) = tokio::join!(
            pool_a.commit_with_retry(PRIMARY_STORE_ID, &pre, &ops_a, &meta_a),
            pool_b.commit_with_retry(PRIMARY_STORE_ID, &pre, &ops_b, &meta_b),
        );
        let expected_winner = match (&ra, &rb) {
            (Ok(_), Err(CommitError::PreconditionFailed(_))) => "worker-1",
            (Err(CommitError::PreconditionFailed(_)), Ok(_)) => "worker-2",
            _ => panic!("{label}: round {round} unexpected CAS race outcome: a={ra:?} b={rb:?}"),
        };
        match read_pool_primary(pool_a, StoreRead::Node { id: rid.clone() }).await {
            StoreReadResult::Node(Some(n)) => {
                assert_eq!(n.version, 2, "{label}: {rid} version");
                assert_eq!(n.body["winner"], expected_winner, "{label}: {rid} winner");
            }
            other => panic!("{label}: expected {rid}, got {other:?}"),
        }
    }

    // 5. Events / watch streaming across agents.
    let head_before = {
        let st = pool_b.primary().store().clone();
        tokio::task::spawn_blocking(move || st.sync_meta().expect("sync_meta").head_seq)
            .await
            .unwrap()
    };
    let mut stream = pool_b
        .watch_store_events(
            PRIMARY_STORE_ID,
            HttpWatchOptions { since_seq: Some(head_before), ..Default::default() },
        )
        .unwrap_or_else(|e| panic!("{label}: watch_store_events: {e}"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let msg = tokio::time::timeout_at(deadline, stream.recv())
            .await
            .unwrap_or_else(|_| panic!("{label}: watch hello timeout"))
            .unwrap_or_else(|| panic!("{label}: watch closed before hello"));
        match msg {
            SseMessage::Hello(_) => break,
            SseMessage::Heartbeat { .. } => continue,
            other => panic!("{label}: expected Hello, got {other:?}"),
        }
    }
    let watched_id = format!("{pfx}:watched");
    pool_a
        .commit_with_retry(
            PRIMARY_STORE_ID,
            &[],
            &[CommitOp::PutNode {
                id: Some(watched_id.clone()),
                tags: vec!["watched".into()],
                owner: "agent:worker-1".into(),
                body: json!({ "ok": true }),
            }],
            &CommitMeta::default(),
        )
        .await
        .unwrap_or_else(|e| panic!("{label}: commit watched: {e:?}"));
    let ev_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let msg = tokio::time::timeout_at(ev_deadline, stream.recv())
            .await
            .unwrap_or_else(|_| panic!("{label}: watch event timeout for {watched_id}"))
            .unwrap_or_else(|| panic!("{label}: watch closed before event"));
        if let SseMessage::Event(ev) = msg {
            if ev.target == watched_id {
                break;
            }
        }
    }
    drop(stream);

    // 6. Fenced leases (acquire, renew, mutual exclusion, release/complete).
    let lease_key = format!("slot_{pfx}");
    let acq = pool_a
        .acquire_lease_with_retry(
            PRIMARY_STORE_ID,
            &LeaseAcquireRequest {
                namespace: "worker".into(),
                key: lease_key.clone(),
                holder_boot_id: "boot_a".into(),
                ttl_ms: Some(30_000),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{label}: acquire lease: {e}"));
    let ren = pool_a
        .renew_lease_with_retry(
            PRIMARY_STORE_ID,
            &LeaseRenewRequest {
                namespace: "worker".into(),
                key: lease_key.clone(),
                holder_boot_id: "boot_a".into(),
                fencing_token: acq.lease.fencing_token,
                ttl_ms: Some(30_000),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{label}: renew lease: {e}"));
    assert_eq!(ren.lease.fencing_token, acq.lease.fencing_token, "{label}");
    let contend = pool_b
        .acquire_lease_with_retry(
            PRIMARY_STORE_ID,
            &LeaseAcquireRequest {
                namespace: "worker".into(),
                key: lease_key.clone(),
                holder_boot_id: "boot_b".into(),
                ttl_ms: Some(30_000),
            },
        )
        .await;
    assert!(contend.is_err(), "{label}: active lease must reject second holder");
    let rel = pool_a
        .release_lease_with_retry(
            PRIMARY_STORE_ID,
            &LeaseReleaseRequest {
                namespace: "worker".into(),
                key: lease_key,
                holder_boot_id: "boot_a".into(),
                fencing_token: acq.lease.fencing_token,
                complete: true,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{label}: release lease: {e}"));
    assert!(rel.completed, "{label}");

    // 7. `policy:*` enforcement: agents cannot write `policy:*` or owner-protected prefixes.
    let policy_body = json!({
        "replace_defaults": false,
        "protected_node_id_prefixes": ["secret_cfg:"]
    });
    let agent_pol = pool_a
        .commit_with_retry(
            PRIMARY_STORE_ID,
            &[],
            &[CommitOp::PutNode {
                id: Some(POLICY_PROTECTED_WRITES.into()),
                tags: vec!["policy".into()],
                owner: OMITTED_ACTOR.into(),
                body: policy_body.clone(),
            }],
            &CommitMeta::default(),
        )
        .await;
    assert!(
        matches!(agent_pol, Err(CommitError::PermissionDenied(_))),
        "{label}: agent write to policy:* must be denied, got {agent_pol:?}"
    );
    tokio::task::spawn_blocking(move || seed_owner_policy(policy_body))
        .await
        .unwrap()
        .unwrap_or_else(|e| panic!("{label}: seed owner policy: {e}"));
    let blocked = pool_a
        .commit_with_retry(
            PRIMARY_STORE_ID,
            &[],
            &[CommitOp::PutNode {
                id: Some(format!("secret_cfg:{pfx}")),
                tags: vec!["cfg".into()],
                owner: "agent:worker-1".into(),
                body: json!({ "x": 1 }),
            }],
            &CommitMeta::default(),
        )
        .await;
    assert!(
        matches!(blocked, Err(CommitError::PermissionDenied(_))),
        "{label}: policy:protected_writes must block secret_cfg:, got {blocked:?}"
    );
    pool_a
        .commit_with_retry(
            PRIMARY_STORE_ID,
            &[],
            &[CommitOp::PutNode {
                id: Some(format!("{pfx}:allowed")),
                tags: vec!["ok".into()],
                owner: "agent:worker-1".into(),
                body: json!({ "x": 1 }),
            }],
            &CommitMeta::default(),
        )
        .await
        .unwrap_or_else(|e| panic!("{label}: non-protected write should succeed: {e:?}"));
}

#[cfg(unix)]
#[test] // allow_core_test
fn agent_sigterm_immediately_after_ready_shuts_down_gracefully() {
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;

    // Signal from the reading thread itself and run agents concurrently: both widen the gap
    // between printing `ready` and the agent's next statement.
    let tmp = tempfile::tempdir().unwrap();
    std::thread::scope(|scope| {
        for i in 0..48 {
            let dir = tmp.path().join(format!("agent-{i}"));
            scope.spawn(move || {
                let [home, state] = ["home", "state"].map(|d| dir.join(d));
                fs::create_dir_all(&home).unwrap();
                fs::create_dir_all(&state).unwrap();
                let uri = format!("sqlite://{}", dir.join("store.db").display());
                let mut child = isolated_imp_cmd(&home, &state)
                    .args(["agent", "--name", "worker", "--state-url", &uri])
                    .args(["--output-format", "jsonl"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("spawn imp agent");
                let mut stdout = BufReader::new(child.stdout.take().unwrap());
                let mut line = String::new();
                stdout.read_line(&mut line).expect("read ready line");
                kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM).expect("send SIGTERM");
                let out = child.wait_with_output().expect("wait imp agent");
                let stderr = String::from_utf8_lossy(&out.stderr);
                assert!(line.contains("\"ready\""), "agent {i}: {line:?}: {stderr}");
                assert!(out.status.success(), "agent {i}: {:?}: {stderr}", out.status);
            });
        }
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)] // allow_core_test
async fn multi_backend_agent_conformance_sqlite_http_and_plugin() {
    use impromptu::{
        register_store_backend, AgentStoreTarget, StoreBackendCaps, StoreBackendEntry,
    };
    use impromptu_core::rpc::RpcError;
    use impromptu_store::{
        Caller, MemoryBackend, OpenedStore, StoreBackendKind, StoreOpenParams, StoreServerOpener,
        OMITTED_ACTOR, POLICY_PROTECTED_WRITES,
    };
    use std::sync::Arc;

    let tmp = tempfile::tempdir().unwrap();
    let [home, state] = ["home", "state"].map(|d| tmp.path().join(d));
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();

    // A. SQLite conformance via `sqlite://` + `imp agent` subprocess E2E & `[store.sqlite]`.
    let sq_db = tmp.path().join("agent_conf.db");
    let sq_uri = format!("sqlite://{}", sq_db.display());
    let sq_a = connect_pool_from_cli_args(
        &["imp", "agent", "--state-url", &sq_uri, "--name", "worker-1"],
        None,
    )
    .await
    .expect("connect sqlite worker-1");
    let sq_b = connect_pool_from_cli_args(
        &["imp", "agent", "--state-url", &sq_uri, "--name", "worker-2"],
        None,
    )
    .await
    .expect("connect sqlite worker-2");
    assert_eq!(sq_a.primary().backend_kind(), "sqlite");
    let sq_seed_store = sq_a.primary().store().clone();
    run_agent_backend_conformance("sqlite", &sq_a, &sq_b, move |body| {
        sq_seed_store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some(POLICY_PROTECTED_WRITES.into()),
                    tags: vec!["policy".into()],
                    owner: OMITTED_ACTOR.into(),
                    body,
                }],
            )
            .map(|_| ())
            .map_err(|e| format!("{e:?}"))
    })
    .await;

    let sq_cfg = tmp.path().join("sqlite_agent.toml");
    fs::write(
        &sq_cfg,
        format!(
            "[models]\nretry = \"invalid\"\n[store]\nprincipal = \"worker-sq\"\n[store.sqlite]\npath = {:?}\n",
            sq_db.to_string_lossy()
        ),
    )
    .unwrap();
    let mut sq_proc = SpawnedProc::spawn(
        &home,
        &state,
        tmp.path().join("sq_agent.err"),
        &["--config", &sq_cfg.to_string_lossy(), "agent", "--output-format", "jsonl"],
        &[],
    )
    .expect("spawn sqlite imp agent");
    let sq_ready = sq_proc.next_json_line(Duration::from_secs(20)).expect("sqlite ready");
    assert_eq!(sq_ready["event"], "ready", "{sq_ready}");
    assert_eq!(sq_ready["primary_backend"], "sqlite", "{sq_ready}");
    assert_eq!(sq_ready["listening"], false, "{sq_ready}");
    #[cfg(target_os = "linux")]
    assert!(process_listening_tcp_ports(sq_proc.child.id()).is_empty());
    assert!(sq_proc.stop_gracefully().success(), "{}", sq_proc.stderr_text());
    match read_pool_primary(&sq_a, StoreRead::Node { id: "lease:actor:worker-sq".into() }).await {
        StoreReadResult::Node(Some(n)) => assert_eq!(n.body["expires_at_ms"], 0),
        other => panic!("expected released sqlite actor lease, got {other:?}"),
    }

    // B. HTTP Store conformance + `IMP_STORE_URL`/`IMP_STORE_TOKEN_FILE` & `[store.http]`.
    let w2_token = "tok-mb-worker-2-7487";
    let http_auth = tmp.path().join("mb_auth.toml");
    fs::write(
        &http_auth,
        format!(
            r#"instance_id = "mb-http-1"

[[tokens]]
principal = "{ALICE}"
scope = "owner"
digest_sha256 = "{}"

[[tokens]]
principal = "agent:worker-1"
scope = "peer"
digest_sha256 = "{}"

[[tokens]]
principal = "agent:worker-2"
scope = "peer"
digest_sha256 = "{}"
"#,
            hex::encode(digest_bearer_token(ALICE_TOKEN).unwrap()),
            hex::encode(digest_bearer_token(PRIMARY_WORKER_TOKEN).unwrap()),
            hex::encode(digest_bearer_token(w2_token).unwrap()),
        ),
    )
    .unwrap();
    let http_srv_cfg = write_fast_http_config(tmp.path(), "mb_http_srv.toml");
    let http_addr = free_loopback_addr();
    let http_url = format!("http://{http_addr}");
    {
        let st = impromptu::supervise::open_sqlite_store_at(&tmp.path().join("mb_http.db"), false).await.unwrap();
        st.seed_owner(ALICE).unwrap();
    }
    let mut http_srv = spawn_store_http(
        &home,
        &state,
        tmp.path().join("mb_http_srv.err"),
        &http_addr,
        &tmp.path().join("mb_http.db"),
        &http_auth,
        &http_srv_cfg,
    );
    let w1_tok_file = tmp.path().join("w1.tok");
    let w2_tok_file = tmp.path().join("w2.tok");
    fs::write(&w1_tok_file, format!("{PRIMARY_WORKER_TOKEN}\n")).unwrap();
    fs::write(&w2_tok_file, format!("{w2_token}\n")).unwrap();
    let http_cfg_a = tmp.path().join("http_a.toml");
    let http_cfg_b = tmp.path().join("http_b.toml");
    fs::write(
        &http_cfg_a,
        format!("[store.http]\nurl = {http_url:?}\ntoken_file = {:?}\n", w1_tok_file.to_string_lossy()),
    )
    .unwrap();
    fs::write(
        &http_cfg_b,
        format!("[store.http]\nurl = {http_url:?}\ntoken_file = {:?}\n", w2_tok_file.to_string_lossy()),
    )
    .unwrap();
    let http_a = connect_pool_from_cli_args(&["imp", "agent", "--name", "worker-1"], Some(&http_cfg_a))
        .await
        .expect("connect http worker-1 via [store.http]");
    let http_b = connect_pool_from_cli_args(&["imp", "agent", "--name", "worker-2"], Some(&http_cfg_b))
        .await
        .expect("connect http worker-2 via [store.http]");
    assert_eq!(http_a.primary().backend_kind(), "http");
    let alice_url = http_url.clone();
    run_agent_backend_conformance("http", &http_a, &http_b, move |body| {
        let alice = connect_http_client(&alice_url, ALICE_TOKEN);
        alice
            .commit_with_meta(
                ALICE,
                &[],
                &[CommitOp::PutNode {
                    id: Some(POLICY_PROTECTED_WRITES.into()),
                    tags: vec!["policy".into()],
                    owner: OMITTED_ACTOR.into(),
                    body,
                }],
                &CommitMeta::default(),
            )
            .map(|_| ())
            .map_err(|e| format!("{e:?}"))
    })
    .await;
    let http_env_out = isolated_imp_cmd(&home, &state)
        .args(["agent", "--name", "worker-1", "--once", "--output-format", "jsonl"])
        .env("IMP_STORE_URL", &http_url)
        .env("IMP_STORE_TOKEN_FILE", &w1_tok_file)
        .output()
        .expect("run imp agent with IMP_STORE_URL + IMP_STORE_TOKEN_FILE");
    assert!(
        http_env_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&http_env_out.stderr)
    );
    let http_env_stdout = String::from_utf8_lossy(&http_env_out.stdout);
    assert!(http_env_stdout.contains("\"primary_backend\":\"http\""), "{http_env_stdout}");
    assert!(!http_env_stdout.contains(PRIMARY_WORKER_TOKEN));

    // P1-2: ambient IMP_STORE_TOKEN works for primary --state-url when no conflicting primary
    // URL is configured, but NEVER leaks to a foreign HTTP origin or secondary --states entry.
    let http_direct_tok = isolated_imp_cmd(&home, &state)
        .args([
            "agent",
            "--state-url",
            &http_url,
            "--name",
            "worker-1",
            "--once",
            "--output-format",
            "jsonl",
        ])
        .env("IMP_STORE_TOKEN", PRIMARY_WORKER_TOKEN)
        .output()
        .expect("run imp agent with IMP_STORE_TOKEN and primary --state-url");
    assert!(
        http_direct_tok.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&http_direct_tok.stderr)
    );

    let foreign_listener = TcpListener::bind("127.0.0.1:0").expect("bind foreign sink");
    foreign_listener.set_nonblocking(true).unwrap();
    let foreign_url = format!("http://{}", foreign_listener.local_addr().unwrap());
    let no_cron_cfg = tmp.path().join("no_cron.toml");
    fs::write(&no_cron_cfg, "[plugins.cron]\nenabled = false\n").unwrap();
    let empty_url_http_cfg = tmp.path().join("http_empty_url.toml");
    fs::write(
        &empty_url_http_cfg,
        format!(
            "[plugins.cron]\nenabled = false\n[store.http]\ntoken_file = {:?}\n",
            w1_tok_file.to_string_lossy()
        ),
    )
    .unwrap();
    for (tok_key, tok_val) in [
        ("IMP_STORE_TOKEN", PRIMARY_WORKER_TOKEN.to_string()),
        ("IMP_STORE_TOKEN_FILE", w1_tok_file.to_string_lossy().into_owned()),
    ] {
        let foreign_agent = isolated_imp_cmd(&home, &state)
            .args(["agent", "--state-url", &foreign_url, "--name", "worker-1", "--once"])
            .env("IMP_STORE_URL", &http_url)
            .env(tok_key, &tok_val)
            .output()
            .unwrap();
        assert!(!foreign_agent.status.success(), "{tok_key} must not attach to foreign origin");
        let err = String::from_utf8_lossy(&foreign_agent.stderr);
        assert!(err.contains("--state-token-env") && !err.contains(PRIMARY_WORKER_TOKEN), "{err}");
    }
    let foreign_cfg_agent = isolated_imp_cmd(&home, &state)
        .args([
            "--config",
            &http_cfg_a.to_string_lossy(),
            "agent",
            "--state-url",
            &foreign_url,
            "--name",
            "worker-1",
            "--once",
        ])
        .env("IMP_STORE_TOKEN", PRIMARY_WORKER_TOKEN)
        .output()
        .unwrap();
    assert!(!foreign_cfg_agent.status.success());
    assert!(String::from_utf8_lossy(&foreign_cfg_agent.stderr).contains("--state-token-env"));

    let no_cron_s = no_cron_cfg.to_string_lossy().into_owned();
    let pri_http_spec = format!("default={http_url}");
    let pri_main_spec = format!("main={http_url}");
    let pri_sq_spec = format!("default={}", sq_db.display());
    let sec_spec = format!("other={foreign_url}");
    for (label, extra_args, envs) in [
        (
            "sqlite-primary-plus-http-secondary",
            vec!["run", "--states", pri_sq_spec.as_str(), "--states", sec_spec.as_str(), "-p", "hi"],
            vec![("IMP_STORE_TOKEN", PRIMARY_WORKER_TOKEN)],
        ),
        (
            "env-primary-plus-secondary",
            vec![
                "--config",
                no_cron_s.as_str(),
                "run",
                "--states",
                pri_main_spec.as_str(),
                "--states",
                sec_spec.as_str(),
                "-p",
                "hi",
            ],
            vec![("IMP_STORE_URL", http_url.as_str()), ("IMP_STORE_TOKEN", PRIMARY_WORKER_TOKEN)],
        ),
        (
            "cli-primary-plus-secondary",
            vec![
                "--config",
                no_cron_s.as_str(),
                "--state",
                http_url.as_str(),
                "run",
                "--states",
                pri_main_spec.as_str(),
                "--states",
                sec_spec.as_str(),
                "-p",
                "hi",
            ],
            vec![("IMP_STORE_TOKEN", PRIMARY_WORKER_TOKEN)],
        ),
    ] {
        let mut cmd = isolated_imp_cmd(&home, &state);
        cmd.args(&extra_args);
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let out = cmd.output().unwrap();
        assert!(!out.status.success(), "{label} must fail closed");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("cannot inherit ambient primary credentials"),
            "{label}: unexpected stderr: {err}"
        );
        assert!(!err.contains(PRIMARY_WORKER_TOKEN), "{label}: leaked token");
    }
    let sec_empty_cfg = isolated_imp_cmd(&home, &state)
        .args([
            "--config",
            &empty_url_http_cfg.to_string_lossy(),
            "run",
            "--states",
            &pri_http_spec,
            "--states",
            &sec_spec,
            "-p",
            "hi",
        ])
        .output()
        .unwrap();
    assert!(!sec_empty_cfg.status.success());
    assert!(
        String::from_utf8_lossy(&sec_empty_cfg.stderr)
            .contains("cannot inherit ambient primary credentials"),
        "stderr={}",
        String::from_utf8_lossy(&sec_empty_cfg.stderr)
    );
    assert_eq!(
        foreign_listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "foreign HTTP origin must never receive a connection"
    );
    drop(foreign_listener);
    let _ = http_srv.stop_gracefully();

    // C. Registered custom plugin backend (`custommem://`) via `StoreBackendRegistry`.
    struct SharedMemPluginOpener(Arc<dyn StoreBackend>);
    impl StoreServerOpener for SharedMemPluginOpener {
        fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            Ok(OpenedStore {
                backend: Arc::clone(&self.0),
                backend_name: "custommem".into(),
                path: Some(params.target.clone()),
                shared_hooks: None,
            })
        }
    }
    let shared_mem: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let mem_for_reg = Arc::clone(&shared_mem);
    register_store_backend(
        StoreBackendEntry::from_opener(
            StoreBackendKind::Plugin("custommem".into()),
            "custommem_store",
            Vec::<&str>::new(),
            StoreBackendCaps { accepts_database_url: false, accepts_scope: true },
            move |_ctx| Ok(Arc::new(SharedMemPluginOpener(Arc::clone(&mem_for_reg)))),
        )
        .expect("build custommem entry"),
    );
    let pl_a = connect_pool_from_cli_args(
        &["imp", "agent", "--state-url", "custommem://ns/one", "--name", "worker-1"],
        None,
    )
    .await
    .expect("connect custommem worker-1");
    let pl_b = connect_pool_from_cli_args(
        &["imp", "agent", "--state-url", "custommem://ns/one", "--name", "worker-2"],
        None,
    )
    .await
    .expect("connect custommem worker-2");
    assert_eq!(pl_a.primary().backend_kind(), "custommem");
    let pl_seed = pl_a.primary().store().clone();
    run_agent_backend_conformance("custommem", &pl_a, &pl_b, move |body| {
        pl_seed
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some(POLICY_PROTECTED_WRITES.into()),
                    tags: vec!["policy".into()],
                    owner: OMITTED_ACTOR.into(),
                    body,
                }],
            )
            .map(|_| ())
            .map_err(|e| format!("{e:?}"))
    })
    .await;

    // D. CLI/config fail-closed validation, argv secret ban, TLS policy, & redaction.
    let secret = "supersecret_cli_7487";
    let secret_dsn = format!("postgres://user:{secret}@db.example.com:5432/imp?sslmode=verify-full");
    for args in [
        vec!["agent", "--state-url", &secret_dsn, "--name", "w1", "--once"],
        vec!["--state", &secret_dsn, "agent", "--name", "w1", "--once"],
        vec!["--state", &secret_dsn, "run", "-p", "hi"],
        vec!["run", "--states", &secret_dsn, "-p", "hi"],
    ] {
        let out = isolated_imp_cmd(&home, &state).args(&args).output().unwrap();
        assert!(!out.status.success(), "argv secret must be rejected for {args:?}");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!combined.contains(secret), "argv secret leaked: {combined}");
        assert!(
            combined.contains("E_SECRET_IN_ARGV") || combined.contains("password"),
            "expected argv-secret rejection error, got: {combined}"
        );
    }

    // Non-loopback sslmode=disable rejected fail-closed with redacted password.
    let bad_tls_out = isolated_imp_cmd(&home, &state)
        .args(["agent", "--name", "w1", "--once"])
        .env(
            "IMP_STORE_URL",
            format!("postgres://user:{secret}@10.0.0.5:5432/imp?sslmode=disable"),
        )
        .output()
        .unwrap();
    assert!(!bad_tls_out.status.success());
    let bad_tls_err = String::from_utf8_lossy(&bad_tls_out.stderr);
    assert!(bad_tls_err.contains("allow_insecure_tls"), "{bad_tls_err}");
    assert!(bad_tls_err.contains("<redacted>") && !bad_tls_err.contains(secret), "{bad_tls_err}");

    // Failed connect redacts password from stdout and stderr.
    let closed_addr = free_loopback_addr();
    let closed_out = isolated_imp_cmd(&home, &state)
        .args(["agent", "--name", "w1", "--once"])
        .env(
            "IMP_STORE_URL",
            format!("postgres://user:{secret}@{closed_addr}/imp?sslmode=verify-full&connect_timeout=1"),
        )
        .output()
        .unwrap();
    assert!(!closed_out.status.success());
    let closed_combined = format!(
        "{}{}",
        String::from_utf8_lossy(&closed_out.stdout),
        String::from_utf8_lossy(&closed_out.stderr)
    );
    assert!(!closed_combined.contains(secret), "leaked secret: {closed_combined}");
    assert!(closed_combined.contains("<redacted>"), "missing redacted target: {closed_combined}");

    // IMP_STORE_URL + IMP_STORE_URL_FILE conflict and missing --name on non-HTTP primary.
    let dummy_uf = tmp.path().join("dummy.url");
    fs::write(&dummy_uf, "memory://\n").unwrap();
    let both_out = isolated_imp_cmd(&home, &state)
        .args(["agent", "--name", "w1", "--once"])
        .env("IMP_STORE_URL", "memory://")
        .env("IMP_STORE_URL_FILE", &dummy_uf)
        .output()
        .unwrap();
    assert!(!both_out.status.success());
    let noname_out = isolated_imp_cmd(&home, &state)
        .args(["agent", "--state-url", "memory://", "--once"])
        .output()
        .unwrap();
    assert!(!noname_out.status.success());
    assert!(String::from_utf8_lossy(&noname_out.stderr).contains("--name"));

    // Omitted sslmode on non-loopback defaults to verify-full; --allow-insecure-tls opts in;
    // secondary postgres store in --states-config does not inherit primary password_file.
    let def_cli = AgentCli::try_parse_from([
        "imp",
        "agent",
        "--state-url",
        "postgres://user@db.example.com:5432/imp",
        "--name",
        "w1",
    ])
    .unwrap();
    let def_args = match def_cli.command.as_ref() {
        Some(EngineCommand::Agent(a)) => &a.agent,
        _ => unreachable!(),
    };
    let def_cfg = resolve_agent_pool_config(&def_args.as_cli_opts(&def_cli.opts, None)).unwrap();
    assert!(def_cfg.primary.target.redacted_url().contains("sslmode=verify-full"));

    let opt_cli = AgentCli::try_parse_from([
        "imp",
        "agent",
        "--state-url",
        "postgres://user@10.0.0.5:5432/imp?sslmode=disable",
        "--allow-insecure-tls",
        "--name",
        "w1",
    ])
    .unwrap();
    let opt_args = match opt_cli.command.as_ref() {
        Some(EngineCommand::Agent(a)) => &a.agent,
        _ => unreachable!(),
    };
    assert!(resolve_agent_pool_config(&opt_args.as_cli_opts(&opt_cli.opts, None)).is_ok());

    let pri_pw = tmp.path().join("pri.pw");
    fs::write(&pri_pw, format!("{secret}\n")).unwrap();
    let stores_cfg = tmp.path().join("multi_pg.toml");
    fs::write(
        &stores_cfg,
        format!(
            r#"[primary]
url = "postgres://user@db1.example.com:5432/imp"
password_file = {:?}

[secondary.other]
url = "postgres://user@db2.example.com:5432/imp"
"#,
            pri_pw.to_string_lossy()
        ),
    )
    .unwrap();
    let sc_cli = AgentCli::try_parse_from([
        "imp",
        "agent",
        "--states-config",
        &stores_cfg.to_string_lossy(),
        "--name",
        "w1",
    ])
    .unwrap();
    let sc_args = match sc_cli.command.as_ref() {
        Some(EngineCommand::Agent(a)) => &a.agent,
        _ => unreachable!(),
    };
    let sc_cfg = resolve_agent_pool_config(&sc_args.as_cli_opts(&sc_cli.opts, None)).unwrap();
    assert!(!format!("{sc_cfg:?}").contains(secret));
    match (&sc_cfg.primary.target, &sc_cfg.secondary[0].target) {
        (AgentStoreTarget::Postgres(p), AgentStoreTarget::Postgres(s)) => {
            assert_eq!(p.password(), Some(secret));
            assert_eq!(s.password(), None, "secondary must not inherit primary password");
        }
        other => panic!("expected Postgres targets, got {other:?}"),
    }

    // P2-6: --states-config primary.password_env takes precedence over [store.postgres].password_file.
    let ep_pw_var = "IMP_TEST_R2_EP_PW_7487";
    let ep_pw_val = "endpoint_env_pw_7487";
    std::env::set_var(ep_pw_var, ep_pw_val);
    let base_pg_cfg = tmp.path().join("base_pg_pw.toml");
    fs::write(
        &base_pg_cfg,
        format!(
            "[store.postgres]\ntarget = \"postgres://user@db1.example.com:5432/imp\"\npassword_file = {:?}\n",
            pri_pw.to_string_lossy()
        ),
    )
    .unwrap();
    let ep_env_sc = tmp.path().join("ep_env_stores.toml");
    fs::write(
        &ep_env_sc,
        format!(
            "[primary]\nurl = \"postgres://user@db1.example.com:5432/imp\"\npassword_env = {ep_pw_var:?}\n"
        ),
    )
    .unwrap();
    let ep_cli = AgentCli::try_parse_from([
        "imp",
        "--config",
        &base_pg_cfg.to_string_lossy(),
        "agent",
        "--states-config",
        &ep_env_sc.to_string_lossy(),
        "--name",
        "w1",
    ])
    .unwrap();
    let ep_args = match ep_cli.command.as_ref() {
        Some(EngineCommand::Agent(a)) => &a.agent,
        _ => unreachable!(),
    };
    let ep_resolved = resolve_agent_pool_config(&ep_args.as_cli_opts(&ep_cli.opts, None)).unwrap();
    match &ep_resolved.primary.target {
        AgentStoreTarget::Postgres(p) => assert_eq!(p.password(), Some(ep_pw_val)),
        other => panic!("expected Postgres target, got {other:?}"),
    }

    // P3-3: [store].principal from --config applies even when --state-url supplies the target.
    let mem_with_cfg_name = isolated_imp_cmd(&home, &state)
        .args([
            "--config",
            &sq_cfg.to_string_lossy(),
            "agent",
            "--state-url",
            "memory://",
            "--once",
            "--output-format",
            "jsonl",
        ])
        .output()
        .unwrap();
    assert!(
        mem_with_cfg_name.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&mem_with_cfg_name.stderr)
    );
    assert!(String::from_utf8_lossy(&mem_with_cfg_name.stdout).contains("\"agent:worker-sq\""));

    // P2-1: IMP_POSTGRES_URL_FILE is not shadowed by [store].path in `imp store --backend postgres`.
    let old_pg_cfg = tmp.path().join("old_pg_path.toml");
    fs::write(
        &old_pg_cfg,
        "[store]\npath = \"postgres://user@old.example.com:5432/imp?sslmode=verify-full\"\n",
    )
    .unwrap();
    let new_pg_uf = tmp.path().join("new_pg_insecure.url");
    fs::write(&new_pg_uf, "postgres://user@10.0.0.77:5432/imp?sslmode=disable\n").unwrap();
    let store_uf_out = isolated_imp_cmd(&home, &state)
        .args([
            "--config",
            &old_pg_cfg.to_string_lossy(),
            "state",
            "--backend",
            "postgres",
            "--http",
            "127.0.0.1:0",
            "--auth-config",
            &http_auth.to_string_lossy(),
        ])
        .env("IMP_POSTGRES_URL_FILE", &new_pg_uf)
        .output()
        .unwrap();
    assert!(!store_uf_out.status.success());
    let store_uf_err = String::from_utf8_lossy(&store_uf_out.stderr);
    assert!(store_uf_err.contains("10.0.0.77"), "expected IMP_POSTGRES_URL_FILE target: {store_uf_err}");

    // P2-5: direct watch rejects unsupported filter options, closes on store_uid mismatch, and
    // updates expected_schema after a single SchemaChanged resync instead of looping.
    assert!(matches!(
        sq_a.watch_store_events(
            PRIMARY_STORE_ID,
            HttpWatchOptions { topics: vec!["t".into()], ..Default::default() },
        ),
        Err(HttpStoreError::NotImplemented(_))
    ));
    let mut bad_uid_stream = sq_a
        .watch_store_events(
            PRIMARY_STORE_ID,
            HttpWatchOptions {
                store_uid: Some("00000000000000000000000000000000".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(matches!(bad_uid_stream.recv().await, Some(SseMessage::Hello(_))));
    assert!(matches!(
        bad_uid_stream.recv().await,
        Some(SseMessage::Resync(r)) if r.reason == impromptu_store_http::ResyncReason::StoreChanged
    ));
    assert!(matches!(bad_uid_stream.recv().await, Some(SseMessage::Closed(_))));

    let mut stale_schema_stream = sq_a
        .watch_store_events(
            PRIMARY_STORE_ID,
            HttpWatchOptions {
                schema_version: Some(sq_a.primary().sync_meta().schema_version + 999),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(matches!(stale_schema_stream.recv().await, Some(SseMessage::Hello(_))));
    assert!(matches!(
        stale_schema_stream.recv().await,
        Some(SseMessage::Resync(r)) if r.reason == impromptu_store_http::ResyncReason::SchemaChanged
    ));
    sq_a.commit_with_retry(
        PRIMARY_STORE_ID,
        &[],
        &[put_msg("conf_sqlite:after_schema_resync", WORKER, "w1", "ok")],
        &CommitMeta::default(),
    )
    .await
    .unwrap();
    let next_msg = tokio::time::timeout(Duration::from_secs(5), stale_schema_stream.recv())
        .await
        .expect("event after schema resync");
    assert!(
        matches!(next_msg, Some(SseMessage::Event(ref ev)) if ev.target == "conf_sqlite:after_schema_resync"),
        "expected Event without repeated Resync, got {next_msg:?}"
    );
}

fn find_pg_bin_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(dir) = std::env::var_os("IMP_TEST_PG_BIN_DIR") {
        candidates.push(PathBuf::from(dir));
    }
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".local/opt/postgresql-17.12/bin"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path));
    }
    candidates
        .into_iter()
        .find(|d| d.join("initdb").is_file() && d.join("pg_ctl").is_file())
}

fn run_checked(program: &str, args: &[&str]) -> Result<(), String> {
    let out = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("spawn {program}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{program} failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

struct EphemeralPgCluster {
    pg_ctl: PathBuf,
    data_dir: PathBuf,
    sock_dir: PathBuf,
    port: u16,
    _tmp: tempfile::TempDir,
}

impl EphemeralPgCluster {
    fn start(
        pg_bin: &Path,
        pw_file: &Path,
        tls: Option<(&Path, &Path)>,
    ) -> Result<Self, String> {
        let tmp = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
        let data_dir = tmp.path().join("data");
        let sock_dir = tmp.path().join("sock");
        let log_file = tmp.path().join("pg.log");
        fs::create_dir_all(&sock_dir).map_err(|e| format!("mkdir sock: {e}"))?;

        let initdb = pg_bin.join("initdb");
        run_checked(
            &initdb.to_string_lossy(),
            &[
                "-D",
                &data_dir.to_string_lossy(),
                "-U",
                "imp",
                "--pwfile",
                &pw_file.to_string_lossy(),
                "--auth-local=trust",
                "--auth-host=scram-sha-256",
                "--no-sync",
                "--encoding=UTF8",
                "--locale=C",
            ],
        )?;

        let port = loop {
            let probe = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
            let p = probe.local_addr().map_err(|e| format!("addr: {e}"))?.port();
            if p != 55430 && p != 7700 && p != 7701 {
                break p;
            }
        };

        let mut conf = format!(
            "\nlisten_addresses = '127.0.0.1'\nport = {port}\nunix_socket_directories = '{}'\nfsync = off\nfull_page_writes = off\nsynchronous_commit = off\n",
            sock_dir.display()
        );
        let hba = if let Some((cert, key)) = tls {
            conf.push_str(&format!(
                "ssl = on\nssl_cert_file = '{}'\nssl_key_file = '{}'\n",
                cert.display(),
                key.display()
            ));
            "local all all trust\nhostssl all all 127.0.0.1/32 scram-sha-256\nhostnossl all all 127.0.0.1/32 reject\n"
        } else {
            conf.push_str("ssl = off\n");
            "local all all trust\nhost all all 127.0.0.1/32 scram-sha-256\n"
        };
        let conf_path = data_dir.join("postgresql.conf");
        let mut existing = fs::read_to_string(&conf_path).map_err(|e| format!("read conf: {e}"))?;
        existing.push_str(&conf);
        fs::write(&conf_path, existing).map_err(|e| format!("write conf: {e}"))?;
        fs::write(data_dir.join("pg_hba.conf"), hba).map_err(|e| format!("write hba: {e}"))?;

        let pg_ctl = pg_bin.join("pg_ctl");
        if let Err(e) = run_checked(
            &pg_ctl.to_string_lossy(),
            &[
                "-D",
                &data_dir.to_string_lossy(),
                "-l",
                &log_file.to_string_lossy(),
                "-w",
                "-t",
                "15",
                "start",
            ],
        ) {
            let log = fs::read_to_string(&log_file).unwrap_or_default();
            return Err(format!("{e}\npg.log:\n{log}"));
        }
        Ok(Self { pg_ctl, data_dir, sock_dir, port, _tmp: tmp })
    }
}

impl Drop for EphemeralPgCluster {
    fn drop(&mut self) {
        let _ = Command::new(&self.pg_ctl)
            .args(["-D", &self.data_dir.to_string_lossy(), "-m", "immediate", "-w", "stop"])
            .output();
    }
}

fn generate_ephemeral_tls_certs(dir: &Path) -> Result<(PathBuf, PathBuf, PathBuf, PathBuf), String> {
    let ca_key = dir.join("ca.key");
    let ca_crt = dir.join("ca.crt");
    let srv_key = dir.join("server.key");
    let srv_csr = dir.join("server.csr");
    let srv_crt = dir.join("server.crt");
    let srv_ext = dir.join("server.ext");
    let other_key = dir.join("other_ca.key");
    let other_crt = dir.join("other_ca.crt");

    run_checked(
        "openssl",
        &[
            "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
            "-nodes", "-keyout", &ca_key.to_string_lossy(), "-out", &ca_crt.to_string_lossy(),
            "-days", "2", "-subj", "/CN=imp-test-ca",
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign",
        ],
    )?;
    run_checked(
        "openssl",
        &[
            "req", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
            "-nodes", "-keyout", &srv_key.to_string_lossy(), "-out", &srv_csr.to_string_lossy(),
            "-subj", "/CN=127.0.0.1",
        ],
    )?;
    // Deliberately include only IP:127.0.0.1 so `localhost` exercises SAN-mismatch rejection.
    fs::write(
        &srv_ext,
        "basicConstraints=CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\nsubjectAltName=IP:127.0.0.1\n",
    )
    .map_err(|e| format!("write ext: {e}"))?;
    run_checked(
        "openssl",
        &[
            "x509", "-req", "-in", &srv_csr.to_string_lossy(),
            "-CA", &ca_crt.to_string_lossy(), "-CAkey", &ca_key.to_string_lossy(),
            "-CAcreateserial", "-out", &srv_crt.to_string_lossy(),
            "-days", "2", "-extfile", &srv_ext.to_string_lossy(),
        ],
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&srv_key, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("chmod server.key: {e}"))?;
    }
    run_checked(
        "openssl",
        &[
            "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
            "-nodes", "-keyout", &other_key.to_string_lossy(), "-out", &other_crt.to_string_lossy(),
            "-days", "2", "-subj", "/CN=imp-untrusted-ca",
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign",
        ],
    )?;
    Ok((ca_crt, srv_crt, srv_key, other_crt))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)] // allow_core_test
async fn ephemeral_postgres_tcp_tls_conformance_and_agent_e2e_if_available() {
    use impromptu_store::{Caller, OMITTED_ACTOR, POLICY_PROTECTED_WRITES};

    let required = std::env::var("IMP_TEST_REQUIRE_PG_TLS").as_deref() == Ok("1");
    let Some(pg_bin) = find_pg_bin_dir() else {
        assert!(!required, "IMP_TEST_REQUIRE_PG_TLS=1 but initdb/pg_ctl not found");
        eprintln!("skipping ephemeral PG TLS E2E: initdb/pg_ctl not found");
        return;
    };
    if !Command::new("openssl").arg("version").output().is_ok_and(|o| o.status.success()) {
        assert!(!required, "IMP_TEST_REQUIRE_PG_TLS=1 but openssl not found");
        eprintln!("skipping ephemeral PG TLS E2E: openssl not found");
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let [home, state, certs] = ["home", "state", "certs"].map(|d| tmp.path().join(d));
    for d in [&home, &state, &certs] {
        fs::create_dir_all(d).unwrap();
    }
    let secret = "pg_tls_s3cr3t_7487";
    let pw_file = tmp.path().join("pg.pw");
    fs::write(&pw_file, format!("{secret}\n")).unwrap();
    let wrong_pw_file = tmp.path().join("wrong.pw");
    fs::write(&wrong_pw_file, "wrong_s3cr3t_7487\n").unwrap();

    let (ca_crt, srv_crt, srv_key, other_crt) =
        generate_ephemeral_tls_certs(&certs).expect("generate ephemeral TLS certs");

    let pg_bin_tls = pg_bin.clone();
    let pw_tls = pw_file.clone();
    let (tls_cluster, plain_cluster) = tokio::task::spawn_blocking(move || {
        let t = EphemeralPgCluster::start(&pg_bin_tls, &pw_tls, Some((&srv_crt, &srv_key)))?;
        let p = EphemeralPgCluster::start(&pg_bin_tls, &pw_tls, None)?;
        Ok::<_, String>((t, p))
    })
    .await
    .unwrap()
    .expect("start ephemeral TLS and plaintext PG clusters");

    let tls_port = tls_cluster.port;
    let plain_port = plain_cluster.port;
    let pwless_tls_url = format!(
        "postgres://imp@127.0.0.1:{tls_port}/postgres?sslmode=verify-full&sslrootcert={}",
        ca_crt.display()
    );
    let full_tls_dsn = format!(
        "postgres://imp:{secret}@127.0.0.1:{tls_port}/postgres?sslmode=verify-full&sslrootcert={}",
        ca_crt.display()
    );
    let dsn_file = tmp.path().join("pg_tls.url");
    fs::write(&dsn_file, format!("{full_tls_dsn}\n")).unwrap();

    // 1. Connect two independent agents over TCP+TLS (idempotent schema migration on connect).
    let pg_a = match connect_pool_from_cli_args(
        &[
            "imp",
            "agent",
            "--state-url",
            &pwless_tls_url,
            "--state-password-file",
            &pw_file.to_string_lossy(),
            "--name",
            "worker-1",
        ],
        None,
    )
    .await
    {
        Ok(pool) => pool,
        Err(err)
            if !required
                && err.contains(impromptu_core::state::DRIVERLESS_BACKEND_ERR_MARKER) =>
        {
            eprintln!("skipping ephemeral PG TLS E2E: driverless build without OOP binary");
            return;
        }
        Err(err) => panic!("connect pg TLS worker-1: {err}"),
    };
    let pg_b = connect_pool_from_cli_args(
        &[
            "imp",
            "agent",
            "--state-url-file",
            &dsn_file.to_string_lossy(),
            "--name",
            "worker-2",
        ],
        None,
    )
    .await
    .expect("connect pg TLS worker-2");
    assert_eq!(pg_a.primary().backend_kind(), "postgres");
    assert_eq!(pg_a.primary().sync_meta().store_uid, pg_b.primary().sync_meta().store_uid);
    assert_eq!(
        pg_a.primary().sync_meta().schema_version,
        pg_b.primary().sync_meta().schema_version
    );
    assert!(!pg_a.primary().base_url().contains(secret));
    assert!(pg_a.primary().base_url().contains("<redacted>"));

    // 2. Full shared behavioral conformance over TCP+TLS PostgreSQL.
    let pg_seed = pg_a.primary().store().clone();
    run_agent_backend_conformance("postgres-tcp-tls", &pg_a, &pg_b, move |body| {
        pg_seed
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some(POLICY_PROTECTED_WRITES.into()),
                    tags: vec!["policy".into()],
                    owner: OMITTED_ACTOR.into(),
                    body,
                }],
            )
            .map(|_| ())
            .map_err(|e| format!("{e:?}"))
    })
    .await;

    // 3. Negative TLS & auth checks (untrusted CA, missing CA, SAN mismatch, wrong password,
    //    and plaintext-downgrade rejection against ssl=off cluster).
    let neg_cases = [
        (
            "untrusted-ca",
            format!(
                "postgres://imp:{secret}@127.0.0.1:{tls_port}/postgres?sslmode=verify-full&sslrootcert={}",
                other_crt.display()
            ),
            secret,
        ),
        (
            "no-sslrootcert",
            format!("postgres://imp:{secret}@127.0.0.1:{tls_port}/postgres?sslmode=verify-full"),
            secret,
        ),
        (
            "san-mismatch",
            format!(
                "postgres://imp:{secret}@localhost:{tls_port}/postgres?sslmode=verify-full&sslrootcert={}",
                ca_crt.display()
            ),
            secret,
        ),
        (
            "plaintext-downgrade-verify-full",
            format!(
                "postgres://imp:{secret}@127.0.0.1:{plain_port}/postgres?sslmode=verify-full&sslrootcert={}",
                ca_crt.display()
            ),
            secret,
        ),
        (
            "plaintext-downgrade-require",
            format!(
                "postgres://imp:{secret}@127.0.0.1:{plain_port}/postgres?sslmode=require&sslrootcert={}",
                ca_crt.display()
            ),
            secret,
        ),
    ];
    for (case, dsn, needle) in neg_cases {
        let f = tmp.path().join(format!("neg_{case}.url"));
        fs::write(&f, format!("{dsn}\n")).unwrap();
        let err = connect_pool_from_cli_args(
            &["imp", "agent", "--state-url-file", &f.to_string_lossy(), "--name", "worker-neg"],
            None,
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("{case}: expected fail-closed error"));
        assert!(!err.contains(needle), "{case}: leaked secret in error: {err}");
        assert!(err.contains("<redacted>"), "{case}: expected redacted URL in error: {err}");
    }
    let wrong_err = connect_pool_from_cli_args(
        &[
            "imp",
            "agent",
            "--state-url",
            &pwless_tls_url,
            "--state-password-file",
            &wrong_pw_file.to_string_lossy(),
            "--name",
            "worker-neg",
        ],
        None,
    )
    .await
    .expect_err("wrong password must fail");
    assert!(!wrong_err.contains("wrong_s3cr3t_7487") && !wrong_err.contains(secret), "{wrong_err}");

    // 4. Local Unix-socket backward compatibility (omitted sslmode -> disable).
    let unix_url = format!(
        "postgres://imp@/postgres?host={}&port={tls_port}",
        tls_cluster.sock_dir.display()
    );
    let pg_unix = connect_pool_from_cli_args(
        &["imp", "agent", "--state-url", &unix_url, "--name", "worker-unix"],
        None,
    )
    .await
    .expect("connect pg over local Unix socket");
    assert_eq!(pg_unix.primary().sync_meta().store_uid, pg_a.primary().sync_meta().store_uid);
    drop(pg_unix);

    // 5. Real `imp agent` subprocess E2E over TCP+TLS Postgres:
    //    - `IMP_STORE_URL` + `IMP_STORE_PASSWORD_FILE` (`--once`)
    //    - `IMP_STORE_URL_FILE` (`--once`)
    //    - `--config` with `[store.postgres]` `password_file` + `sslrootcert` (standing watch +
    //      zero listeners + pg_stat_ssl check + graceful SIGTERM lease release).
    let env_pw_out = isolated_imp_cmd(&home, &state)
        .args(["agent", "--name", "worker-env", "--once", "--output-format", "jsonl"])
        .env("IMP_STORE_URL", &pwless_tls_url)
        .env("IMP_STORE_PASSWORD_FILE", &pw_file)
        .output()
        .expect("run imp agent with IMP_STORE_URL + IMP_STORE_PASSWORD_FILE");
    assert!(
        env_pw_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&env_pw_out.stderr)
    );
    let env_uf_out = isolated_imp_cmd(&home, &state)
        .args(["agent", "--name", "worker-uf", "--once", "--output-format", "jsonl"])
        .env("IMP_STORE_URL_FILE", &dsn_file)
        .output()
        .expect("run imp agent with IMP_STORE_URL_FILE");
    assert!(
        env_uf_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&env_uf_out.stderr)
    );
    for out in [&env_pw_out, &env_uf_out] {
        let s = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!s.contains(secret), "leaked secret: {s}");
        assert!(s.contains("\"primary_backend\":\"postgres\""), "{s}");
    }

    let pg_cfg_path = tmp.path().join("pg_agent.toml");
    fs::write(
        &pg_cfg_path,
        format!(
            r#"[models]
retry = "invalid"

[store]
backend = "postgres"
principal = "worker-pg"

[store.postgres]
target = "postgres://imp@127.0.0.1:{tls_port}/postgres"
sslmode = "verify-full"
sslrootcert = {:?}
password_file = {:?}
"#,
            ca_crt.to_string_lossy(),
            pw_file.to_string_lossy(),
        ),
    )
    .unwrap();
    let mut agent_proc = SpawnedProc::spawn(
        &home,
        &state,
        tmp.path().join("pg_agent.err"),
        &[
            "--config",
            &pg_cfg_path.to_string_lossy(),
            "agent",
            "--role",
            "worker",
            "--output-format",
            "jsonl",
        ],
        &[],
    )
    .expect("spawn imp agent against TLS PG");
    let ready = agent_proc.next_json_line(Duration::from_secs(20)).expect("pg agent ready");
    assert_eq!(ready["event"], "ready", "{ready}");
    assert_eq!(ready["primary_backend"], "postgres", "{ready}");
    assert_eq!(ready["principal"], "agent:worker-pg", "{ready}");
    assert_eq!(ready["listening"], false, "{ready}");
    let ready_url = ready["primary_url"].as_str().expect("primary_url string");
    assert!(ready_url.contains("<redacted>") && !ready_url.contains(secret), "{ready_url}");
    #[cfg(target_os = "linux")]
    assert!(process_listening_tcp_ports(agent_proc.child.id()).is_empty());

    // Confirm server-side via pg_stat_ssl that active TCP sessions are truly TLS-encrypted.
    let psql = pg_bin.join("psql");
    if psql.is_file() {
        let ssl_out = Command::new(&psql)
            .args([
                "-h",
                &tls_cluster.sock_dir.to_string_lossy(),
                "-p",
                &tls_port.to_string(),
                "-U",
                "imp",
                "-d",
                "postgres",
                "-tAc",
                "SELECT count(*) FROM pg_stat_ssl WHERE ssl = true;",
            ])
            .output()
            .expect("query pg_stat_ssl");
        assert!(ssl_out.status.success(), "{}", String::from_utf8_lossy(&ssl_out.stderr));
        let ssl_count: usize = String::from_utf8_lossy(&ssl_out.stdout).trim().parse().unwrap();
        assert!(ssl_count >= 1, "expected >= 1 active TLS session, got {ssl_count}");
    }

    // Commit a node over TCP+TLS and verify the standing `imp agent` observes it live.
    pg_a.commit_with_retry(
        PRIMARY_STORE_ID,
        &[],
        &[put_msg("pg_e2e:live_1", WORKER, "worker-pg", "hello over tls")],
        &CommitMeta::default(),
    )
    .await
    .expect("commit live_1");
    let _ev = wait_for_agent_event_target(
        &mut agent_proc,
        PRIMARY_STORE_ID,
        "pg_e2e:live_1",
        Duration::from_secs(15),
    );

    // Graceful disconnect exits 0 and releases actor lease; zero secret leakage in logs.
    let status = agent_proc.stop_gracefully();
    assert!(status.success(), "status={status:?} stderr={}", agent_proc.stderr_text());
    match read_pool_primary(&pg_a, StoreRead::Node { id: "lease:actor:worker-pg".into() }).await {
        StoreReadResult::Node(Some(n)) => assert_eq!(n.body["expires_at_ms"], 0),
        other => panic!("expected released pg actor lease, got {other:?}"),
    }
    for text in [agent_proc.stdout_text(), agent_proc.stderr_text()] {
        assert!(!text.contains(secret), "leaked secret in imp agent output: {text}");
    }

    drop(pg_a);
    drop(pg_b);
    drop(tls_cluster);
    drop(plain_cluster);
}
