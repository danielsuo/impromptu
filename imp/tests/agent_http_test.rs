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
            "--store",
            &db_s,
            "store",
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
    assert!(root.find_subcommand("store").is_some());
    assert!(root.find_subcommand("agent").is_some());

    let parsed = AgentCli::try_parse_from([
        "imp",
        "agent",
        "--store-url",
        "http://127.0.0.1:7710",
        "--store-token-env",
        "MY_PRI_TOK",
        "--secondary-store",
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
    let EngineCommand::Agent(ref args) = *parsed.command.as_ref().unwrap() else {
        panic!("expected EngineCommand::Agent");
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
        "--store-url",
        "http://10.20.30.40:7710",
        "--store-token-env",
        "IMP_S2_CLI_TEST_TOK",
    ])
    .unwrap();
    let EngineCommand::Agent(ref bad_args) = *bad_http.command.as_ref().unwrap() else {
        panic!("expected Agent");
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
            "--store-url",
            &store_url,
            "--store-token-env",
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

    // Connect AgentStorePool using distinct env vars per Store via `--stores-config` TOML.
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
        "--stores-config",
        stores_cfg_path.to_str().unwrap(),
        "--name",
        "worker-1",
        "--role",
        "worker",
    ])
    .unwrap();
    let EngineCommand::Agent(ref args) = *cli.command.as_ref().unwrap() else {
        panic!("expected Agent");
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
            "--store-url",
            &url_a,
            "--store-token-env",
            "S2_PROC_PRI_TOK",
            "--secondary-store",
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

    let ev_pri = wait_for_agent_event_target(
        &mut agent_proc,
        PRIMARY_STORE_ID,
        "pri-only-1",
        Duration::from_secs(10),
    );
    assert_eq!(ev_pri["store"], PRIMARY_STORE_ID);
    let ev_sec = wait_for_agent_event_target(
        &mut agent_proc,
        "shared",
        "sec-only-1",
        Duration::from_secs(10),
    );
    assert_eq!(ev_sec["store"], "shared");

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
        "--stores-config",
        ro_cfg_path.to_str().unwrap(),
        "--name",
        "worker-1",
    ])
    .unwrap();
    let EngineCommand::Agent(ref ro_args) = *ro_cli.command.as_ref().unwrap() else {
        panic!("expected Agent");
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
            "--store-url",
            &url,
            "--store-token-env",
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
        "--store-url",
        &url,
        "--store-token-env",
        "S2_POOL_ROLLING_TOK",
        "--name",
        "worker-1",
        "--role",
        "worker",
    ])
    .unwrap();
    let EngineCommand::Agent(ref args) = *cli.command.as_ref().unwrap() else {
        panic!("expected Agent");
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
