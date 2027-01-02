//! Real multi-process E2E tests for outbound `imp agent` `agent_command` execution over
//! pure 6-primitive `imp store --http`:
//! 1. Lease-fenced `cmd:<uuid>` claim/execution/result round-trip (`lease:cmd:<uuid>`).
//! 2. Fail-closed `expires_at_ms` TTL (`status:expired`), unapproved/forged `one_way`
//!    (`status:failed` / `E_APPROVAL_REQUIRED`), approved `one_way`, and unknown op (`E_UNKNOWN_OP`).
//! 3. `INV-TOPO-16` zero-interrupt `imp store --http` kill/restart survival + `client_op_id`
//!    2-phase `op_dedupe` preventing double-execution across Store restart.
//! 4. Competing `imp agent` processes racing on `role:worker` queue (single winner executes).

use agent_test_common as common;
use impromptu_agents::{
    AgentCommandNode, AgentCommandSpec, AgentCommandStatus, OneWayApproval,
    E_APPROVAL_REQUIRED, E_EXPIRED, E_UNKNOWN_OP,
};
use impromptu_store::{CommitMeta, CommitOp, Handle, Node, Precondition, StoreBackend, StoreRead, StoreReadResult};
use impromptu_store_http::{
    digest_bearer_token, BearerToken, HttpStoreBackend, HttpStoreClientConfig, ReconnectBackoff,
};
use impromptu_turn::DoorClass;
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const ALICE: &str = "human:alice";
const WORKER_1: &str = "agent:worker-1";
const WORKER_2: &str = "agent:worker-2";

const ALICE_TOKEN: &str = "tok-cmd-alice-owner-1122";
const WORKER_1_TOKEN: &str = "tok-cmd-worker-1-3344";
const WORKER_2_TOKEN: &str = "tok-cmd-worker-2-5566";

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
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr_file));
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().map_err(|e| format!("spawn imp: {e}"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "missing child stdout".to_string())?;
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
        Ok(Self {
            child,
            lines_rx: rx,
            buffered_lines: Vec::new(),
            stderr_path,
        })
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
                format!(
                    "invalid JSON line '{trimmed}': {e}; stderr={}",
                    self.stderr_text()
                )
            });
        }
    }

    fn stderr_text(&self) -> String {
        fs::read_to_string(&self.stderr_path).unwrap_or_default()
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

fn write_fast_http_config(dir: &Path, name: &str) -> PathBuf {
    let cfg = dir.join(name);
    fs::write(
        &cfg,
        "[store.http]\nsse_catchup_poll_ms = 50\nsse_heartbeat_ms = 500\n",
    )
    .expect("write store.toml");
    cfg
}

fn write_auth_toml(dir: &Path, name: &str, instance_id: &str) -> PathBuf {
    let alice_digest = hex::encode(digest_bearer_token(ALICE_TOKEN).unwrap());
    let w1_digest = hex::encode(digest_bearer_token(WORKER_1_TOKEN).unwrap());
    let w2_digest = hex::encode(digest_bearer_token(WORKER_2_TOKEN).unwrap());
    let path = dir.join(name);
    let body = format!(
        r#"instance_id = "{instance_id}"

[[tokens]]
principal = "{ALICE}"
scope = "owner"
digest_sha256 = "{alice_digest}"

[[tokens]]
principal = "{WORKER_1}"
scope = "peer"
digest_sha256 = "{w1_digest}"

[[tokens]]
principal = "{WORKER_2}"
scope = "peer"
digest_sha256 = "{w2_digest}"
"#
    );
    fs::write(&path, body).expect("write auth.toml");
    path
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
    if !db_path.exists() {
        impromptu_store::seed_store_owner_path(db_path, "human:alice").expect("seed owner");
    }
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
    let banner = proc
        .next_json_line(Duration::from_secs(20))
        .expect("store listening banner");
    assert_eq!(banner["event"], "listening", "{banner}");
    proc
}

struct SpawnAgentOpts<'a> {
    home: &'a Path,
    state_home: &'a Path,
    stderr_path: PathBuf,
    cfg_path: &'a Path,
    store_url: &'a str,
    token_env_name: &'a str,
    token_value: &'a str,
    agent_name: &'a str,
    role: &'a str,
}

fn spawn_imp_agent(opts: SpawnAgentOpts<'_>) -> (SpawnedProc, Value) {
    let cfg_s = opts.cfg_path.to_string_lossy().into_owned();
    let mut proc = SpawnedProc::spawn(
        opts.home,
        opts.state_home,
        opts.stderr_path,
        &[
            "--config",
            &cfg_s,
            "agent",
            "--state-url",
            opts.store_url,
            "--state-token-env",
            opts.token_env_name,
            "--name",
            opts.agent_name,
            "--role",
            opts.role,
            "--output-format",
            "jsonl",
        ],
        &[(opts.token_env_name, opts.token_value)],
    )
    .expect("spawn imp agent");
    let ready = proc
        .next_json_line(Duration::from_secs(20))
        .expect("agent ready banner");
    assert_eq!(ready["event"], "ready", "{ready}");
    (proc, ready)
}

fn connect_http_client(base_url: &str, token: &str) -> HttpStoreBackend {
    let mut cfg = HttpStoreClientConfig::new(base_url, BearerToken::new(token).unwrap());
    cfg.connect_timeout = Duration::from_secs(2);
    cfg.request_timeout = Duration::from_secs(5);
    cfg.sse_idle_timeout = Duration::from_secs(5);
    cfg.max_retries = 16;
    cfg.backoff = ReconnectBackoff {
        initial_ms: 25,
        max_ms: 150,
        jitter_ratio: 0.0,
    };
    HttpStoreBackend::connect(cfg).expect("connect HttpStoreBackend")
}

fn commit_cmd(client: &HttpStoreBackend, caller: &str, spec: AgentCommandSpec) {
    let ops = spec.to_commit_ops(caller).expect("build command ops");
    client
        .commit_with_meta(
            caller,
            &[Precondition::NodeVersion {
                id: spec.id.clone(),
                expected: 0,
            }],
            &ops,
            &CommitMeta::default(),
        )
        .expect("commit agent_command");
}

fn read_node(client: &HttpStoreBackend, id: &str) -> Option<Node> {
    match client.read(StoreRead::Node { id: id.to_string() }).unwrap() {
        StoreReadResult::Node(n) => n.filter(|node| !node.deleted),
        other => panic!("unexpected StoreReadResult: {other:?}"),
    }
}

fn wait_for_terminal_command(
    client: &HttpStoreBackend,
    cmd_id: &str,
    timeout: Duration,
) -> AgentCommandNode {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(node) = read_node(client, cmd_id) {
            let edges = match client
                .read(StoreRead::Edges {
                    src: Some(cmd_id.to_string()),
                    dst: None,
                    kind: Some("assigned_to".to_string()),
                })
                .unwrap()
            {
                StoreReadResult::Edges(e) => e,
                other => panic!("unexpected edges result: {other:?}"),
            };
            let parsed =
                AgentCommandNode::from_node_and_edges(&node, &edges).expect("parse AgentCommandNode");
            if parsed.status.is_terminal() {
                return parsed;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for '{cmd_id}' to reach terminal status"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn wait_for_lease_completed(client: &HttpStoreBackend, lease_id: &str, timeout: Duration) -> Node {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(node) = read_node(client, lease_id) {
            if node.has_tag("status:completed") {
                return node;
            }
        }
        assert!(
            Instant::now() < deadline,
            "{lease_id} did not reach status:completed within {timeout:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn agent_command_e2e_roundtrip_ttl_one_way_and_unknown_op() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();

    let addr = free_loopback_addr();
    let url = format!("http://{addr}");
    let db = tmp.path().join("store.db");
    let auth = write_auth_toml(tmp.path(), "auth.toml", "inst_cmd_e2e_1");
    let cfg = write_fast_http_config(tmp.path(), "store.toml");

    let mut store = spawn_store_http(
        &home,
        &state,
        tmp.path().join("store.stderr.log"),
        &addr,
        &db,
        &auth,
        &cfg,
    );
    let alice = connect_http_client(&url, ALICE_TOKEN);
    let worker1_client = connect_http_client(&url, WORKER_1_TOKEN);

    // Queue one command BEFORE `imp agent` starts to verify startup catch-up scan too!
    let mut pre_ok = AgentCommandSpec::new(
        "cmd:e2e-ok-1",
        Handle::Agent("worker-1".into()),
        "agent.ping",
        DoorClass::Read,
    );
    pre_ok.params = json!({"hello": "world"});
    commit_cmd(&alice, ALICE, pre_ok);

    let (mut agent, _) = spawn_imp_agent(SpawnAgentOpts {
        home: &home,
        state_home: &state,
        stderr_path: tmp.path().join("agent1.stderr.log"),
        cfg_path: &cfg,
        store_url: &url,
        token_env_name: "IMP_TEST_CMD_W1",
        token_value: WORKER_1_TOKEN,
        agent_name: "worker-1",
        role: "worker",
    });

    let ok_res = wait_for_terminal_command(&alice, "cmd:e2e-ok-1", Duration::from_secs(15));
    assert_eq!(ok_res.status, AgentCommandStatus::Succeeded);
    assert_eq!(ok_res.claimed_by.as_deref(), Some(WORKER_1));
    assert_eq!(ok_res.fencing_token, Some(1));
    let res_body = ok_res.result.expect("result present");
    assert_eq!(res_body["ok"], true);
    assert_eq!(res_body["agent"], "worker-1");
    assert_eq!(res_body["echo"]["hello"], "world");

    let _lease_node = wait_for_lease_completed(&alice, "lease:cmd:e2e-ok-1", Duration::from_secs(5));

    // Expired command fails closed without running handler.
    let mut exp_spec = AgentCommandSpec::new(
        "cmd:e2e-expired-1",
        Handle::Agent("worker-1".into()),
        "agent.ping",
        DoorClass::Read,
    );
    exp_spec.expires_at_ms = Some(1_000);
    commit_cmd(&alice, ALICE, exp_spec);
    let exp_res = wait_for_terminal_command(&alice, "cmd:e2e-expired-1", Duration::from_secs(15));
    assert_eq!(exp_res.status, AgentCommandStatus::Expired);
    assert!(exp_res.result.is_none());
    assert_eq!(exp_res.error.unwrap().code, E_EXPIRED);

    // Unapproved `door: one_way` fails closed (`E_APPROVAL_REQUIRED`).
    commit_cmd(
        &alice,
        ALICE,
        AgentCommandSpec::new(
            "cmd:e2e-oneway-unapproved",
            Handle::Agent("worker-1".into()),
            "agent.ping",
            DoorClass::OneWay,
        ),
    );
    let ow_unappr =
        wait_for_terminal_command(&alice, "cmd:e2e-oneway-unapproved", Duration::from_secs(15));
    assert_eq!(ow_unappr.status, AgentCommandStatus::Failed);
    assert!(ow_unappr.result.is_none());
    assert_eq!(ow_unappr.error.unwrap().code, E_APPROVAL_REQUIRED);

    // Forged `door: one_way` authored by agent fails closed (`E_APPROVAL_REQUIRED`).
    let mut forged = AgentCommandSpec::new(
        "cmd:e2e-oneway-forged",
        Handle::Agent("worker-1".into()),
        "agent.ping",
        DoorClass::OneWay,
    );
    forged.approval = Some(OneWayApproval {
        approval_ref: "forged-ref".into(),
        approved_by: ALICE.into(),
        approved_at_ms: Some(12345),
    });
    commit_cmd(&worker1_client, WORKER_1, forged);
    let ow_forged =
        wait_for_terminal_command(&alice, "cmd:e2e-oneway-forged", Duration::from_secs(15));
    assert_eq!(ow_forged.status, AgentCommandStatus::Failed);
    assert_eq!(ow_forged.error.unwrap().code, E_APPROVAL_REQUIRED);

    // Agent-forged `approval:e2e-forged` Store node fails closed (`E_APPROVAL_REQUIRED`).
    worker1_client
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("approval:e2e-forged".into()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: WORKER_1.into(),
                body: json!({
                    "approved_by": ALICE,
                    "command_id": "cmd:e2e-oneway-forged-node",
                    "op": "agent.ping",
                }),
            }],
        )
        .expect("commit forged approval node");
    let mut forged_node_cmd = AgentCommandSpec::new(
        "cmd:e2e-oneway-forged-node",
        Handle::Agent("worker-1".into()),
        "agent.ping",
        DoorClass::OneWay,
    );
    forged_node_cmd.approval = Some(OneWayApproval {
        approval_ref: "approval:e2e-forged".into(),
        approved_by: ALICE.into(),
        approved_at_ms: None,
    });
    commit_cmd(&worker1_client, WORKER_1, forged_node_cmd);
    let ow_forged_node = wait_for_terminal_command(
        &alice,
        "cmd:e2e-oneway-forged-node",
        Duration::from_secs(15),
    );
    assert_eq!(ow_forged_node.status, AgentCommandStatus::Failed);
    assert_eq!(ow_forged_node.error.unwrap().code, E_APPROVAL_REQUIRED);

    // Arbitrary human-owned node (`note:e2e-1`) fails closed (`E_APPROVAL_REQUIRED`).
    alice
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("note:e2e-1".into()),
                tags: vec!["note".into()],
                owner: ALICE.into(),
                body: json!({ "text": "hello", "command_id": "cmd:e2e-oneway-note-ref" }),
            }],
        )
        .expect("commit note node");
    let mut note_ref_cmd = AgentCommandSpec::new(
        "cmd:e2e-oneway-note-ref",
        Handle::Agent("worker-1".into()),
        "agent.ping",
        DoorClass::OneWay,
    );
    note_ref_cmd.approval = Some(OneWayApproval {
        approval_ref: "note:e2e-1".into(),
        approved_by: ALICE.into(),
        approved_at_ms: None,
    });
    commit_cmd(&worker1_client, WORKER_1, note_ref_cmd);
    let ow_note_ref =
        wait_for_terminal_command(&alice, "cmd:e2e-oneway-note-ref", Duration::from_secs(15));
    assert_eq!(ow_note_ref.status, AgentCommandStatus::Failed);
    assert_eq!(ow_note_ref.error.unwrap().code, E_APPROVAL_REQUIRED);

    // Agent-submitted `one_way` command backed by real human-authored `approval:e2e-valid` succeeds.
    alice
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("approval:e2e-valid".into()),
                tags: vec!["approval".into(), "status:approved".into()],
                owner: ALICE.into(),
                body: json!({
                    "command_id": "cmd:e2e-oneway-node-ok",
                    "op": "agent.ping",
                }),
            }],
        )
        .expect("commit valid approval node");
    let mut appr_node_cmd = AgentCommandSpec::new(
        "cmd:e2e-oneway-node-ok",
        Handle::Agent("worker-1".into()),
        "agent.ping",
        DoorClass::OneWay,
    );
    appr_node_cmd.approval = Some(OneWayApproval {
        approval_ref: "approval:e2e-valid".into(),
        approved_by: ALICE.into(),
        approved_at_ms: None,
    });
    commit_cmd(&worker1_client, WORKER_1, appr_node_cmd);
    let ow_node_ok =
        wait_for_terminal_command(&alice, "cmd:e2e-oneway-node-ok", Duration::from_secs(15));
    assert_eq!(ow_node_ok.status, AgentCommandStatus::Succeeded);

    // Approved `door: one_way` authored by human succeeds.
    let mut approved = AgentCommandSpec::new(
        "cmd:e2e-oneway-approved",
        Handle::Agent("worker-1".into()),
        "agent.ping",
        DoorClass::OneWay,
    );
    approved.approval = Some(OneWayApproval {
        approval_ref: "ui-confirm-1".into(),
        approved_by: ALICE.into(),
        approved_at_ms: Some(12345),
    });
    commit_cmd(&alice, ALICE, approved);
    let ow_ok =
        wait_for_terminal_command(&alice, "cmd:e2e-oneway-approved", Duration::from_secs(15));
    assert_eq!(ow_ok.status, AgentCommandStatus::Succeeded);
    assert_eq!(ow_ok.result.unwrap()["ok"], true);

    // Unknown op fails closed with `E_UNKNOWN_OP`.
    commit_cmd(
        &alice,
        ALICE,
        AgentCommandSpec::new(
            "cmd:e2e-unknown-op",
            Handle::Agent("worker-1".into()),
            "unknown.op",
            DoorClass::Read,
        ),
    );
    let unk = wait_for_terminal_command(&alice, "cmd:e2e-unknown-op", Duration::from_secs(15));
    assert_eq!(unk.status, AgentCommandStatus::Failed);
    assert_eq!(unk.error.unwrap().code, E_UNKNOWN_OP);

    let exit = agent.stop_gracefully();
    assert!(exit.success(), "stderr={}", agent.stderr_text());
    let _ = store.stop_gracefully();
}

#[test]
fn agent_command_e2e_store_restart_survival_and_client_op_id_dedupe() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();

    let addr = free_loopback_addr();
    let url = format!("http://{addr}");
    let db = tmp.path().join("store.db");
    let auth = write_auth_toml(tmp.path(), "auth.toml", "inst_cmd_e2e_2");
    let cfg = write_fast_http_config(tmp.path(), "store.toml");

    let mut store_v1 = spawn_store_http(
        &home,
        &state,
        tmp.path().join("store_v1.stderr.log"),
        &addr,
        &db,
        &auth,
        &cfg,
    );
    let (mut agent, _) = spawn_imp_agent(SpawnAgentOpts {
        home: &home,
        state_home: &state,
        stderr_path: tmp.path().join("agent1.stderr.log"),
        cfg_path: &cfg,
        store_url: &url,
        token_env_name: "IMP_TEST_CMD_R1",
        token_value: WORKER_1_TOKEN,
        agent_name: "worker-1",
        role: "worker",
    });

    let alice_v1 = connect_http_client(&url, ALICE_TOKEN);
    let mut cmd1 = AgentCommandSpec::new(
        "cmd:e2e-dedupe-1",
        Handle::Agent("worker-1".into()),
        "agent.ping",
        DoorClass::TwoWay,
    );
    cmd1.params = json!({"step": 1});
    cmd1.client_op_id = Some("e2e-op-dedupe-1".into());
    commit_cmd(&alice_v1, ALICE, cmd1);

    let res1 = wait_for_terminal_command(&alice_v1, "cmd:e2e-dedupe-1", Duration::from_secs(15));
    assert_eq!(res1.status, AgentCommandStatus::Succeeded);
    assert_eq!(res1.result.as_ref().unwrap()["command_id"], "cmd:e2e-dedupe-1");
    drop(alice_v1);

    // Kill `imp store --http` v1 mid-loop; `imp agent` MUST stay alive (`INV-TOPO-16`).
    let _ = store_v1.kill_and_wait();
    std::thread::sleep(Duration::from_millis(150));
    assert!(
        agent.child.try_wait().unwrap().is_none(),
        "imp agent exited on Store kill; stderr={}",
        agent.stderr_text()
    );

    // Restart `imp store --http` v2 on same address + DB.
    let mut store_v2 = spawn_store_http(
        &home,
        &state,
        tmp.path().join("store_v2.stderr.log"),
        &addr,
        &db,
        &auth,
        &cfg,
    );
    let alice_v2 = connect_http_client(&url, ALICE_TOKEN);

    // Post-restart command arrives and succeeds via SSE Last-Event-ID / Hello catch-up.
    let mut post_cmd = AgentCommandSpec::new(
        "cmd:e2e-post-restart",
        Handle::Agent("worker-1".into()),
        "agent.ping",
        DoorClass::Read,
    );
    post_cmd.params = json!({"after_restart": true});
    commit_cmd(&alice_v2, ALICE, post_cmd);
    let post_res =
        wait_for_terminal_command(&alice_v2, "cmd:e2e-post-restart", Duration::from_secs(15));
    assert_eq!(post_res.status, AgentCommandStatus::Succeeded);
    assert_eq!(post_res.result.unwrap()["echo"]["after_restart"], true);

    // Retrying same `client_op_id` on a new command node after Store restart replays cached
    // `op_dedupe` outcome from `cmd:e2e-dedupe-1` without re-executing the handler.
    let mut cmd2 = AgentCommandSpec::new(
        "cmd:e2e-dedupe-2",
        Handle::Agent("worker-1".into()),
        "agent.ping",
        DoorClass::TwoWay,
    );
    cmd2.params = json!({"step": 1});
    cmd2.client_op_id = Some("e2e-op-dedupe-1".into());
    commit_cmd(&alice_v2, ALICE, cmd2);

    let res2 = wait_for_terminal_command(&alice_v2, "cmd:e2e-dedupe-2", Duration::from_secs(15));
    assert_eq!(res2.status, AgentCommandStatus::Succeeded);
    assert_eq!(
        res2.result.as_ref().unwrap()["command_id"],
        "cmd:e2e-dedupe-1",
        "expected cached op_dedupe outcome from cmd:e2e-dedupe-1 across Store restart"
    );

    let exit = agent.stop_gracefully();
    assert!(exit.success(), "stderr={}", agent.stderr_text());
    let _ = store_v2.stop_gracefully();
}

#[test]
fn agent_command_e2e_competing_agents_role_queue_single_winner() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();

    let addr = free_loopback_addr();
    let url = format!("http://{addr}");
    let db = tmp.path().join("store.db");
    let auth = write_auth_toml(tmp.path(), "auth.toml", "inst_cmd_e2e_3");
    let cfg = write_fast_http_config(tmp.path(), "store.toml");

    let mut store = spawn_store_http(
        &home,
        &state,
        tmp.path().join("store.stderr.log"),
        &addr,
        &db,
        &auth,
        &cfg,
    );
    let (mut agent1, _) = spawn_imp_agent(SpawnAgentOpts {
        home: &home,
        state_home: &state,
        stderr_path: tmp.path().join("agent1.stderr.log"),
        cfg_path: &cfg,
        store_url: &url,
        token_env_name: "IMP_TEST_CMD_COMP_1",
        token_value: WORKER_1_TOKEN,
        agent_name: "worker-1",
        role: "worker",
    });
    let (mut agent2, _) = spawn_imp_agent(SpawnAgentOpts {
        home: &home,
        state_home: &state,
        stderr_path: tmp.path().join("agent2.stderr.log"),
        cfg_path: &cfg,
        store_url: &url,
        token_env_name: "IMP_TEST_CMD_COMP_2",
        token_value: WORKER_2_TOKEN,
        agent_name: "worker-2",
        role: "worker",
    });

    let alice = connect_http_client(&url, ALICE_TOKEN);
    let cmd_ids: Vec<String> = (1..=6).map(|i| format!("cmd:e2e-race-{i}")).collect();
    for (i, cmd_id) in cmd_ids.iter().enumerate() {
        let mut spec = AgentCommandSpec::new(
            cmd_id,
            Handle::Role("worker".into()),
            "agent.ping",
            DoorClass::TwoWay,
        );
        spec.params = json!({"idx": i + 1});
        commit_cmd(&alice, ALICE, spec);
    }

    for cmd_id in &cmd_ids {
        let done = wait_for_terminal_command(&alice, cmd_id, Duration::from_secs(20));
        assert_eq!(done.status, AgentCommandStatus::Succeeded, "{cmd_id}");
        assert_eq!(done.fencing_token, Some(1), "{cmd_id} executed more than once");
        let winner = done.claimed_by.clone().expect("claimed_by set");
        let winner_short = winner.strip_prefix("agent:").unwrap();
        assert_eq!(done.result.as_ref().unwrap()["agent"], winner_short);

        let lease_id = format!("lease:{cmd_id}");
        let lease = wait_for_lease_completed(&alice, &lease_id, Duration::from_secs(5));
        assert!(lease.has_tag("status:completed"));
        assert_eq!(lease.body["holder_principal"], winner);
        assert_eq!(lease.body["fencing_token"], 1);
    }

    let e1 = agent1.stop_gracefully();
    let e2 = agent2.stop_gracefully();
    assert!(e1.success(), "agent1 stderr={}", agent1.stderr_text());
    assert!(e2.success(), "agent2 stderr={}", agent2.stderr_text());

    // Drain any remaining stdout lines and assert each command emitted `status == "succeeded"`
    // from at most 1 agent process across both agents combined.
    for cmd_id in &cmd_ids {
        while let Ok(v) = agent1.next_json_line(Duration::from_millis(20)) {
            let _ = v;
        }
        while let Ok(v) = agent2.next_json_line(Duration::from_millis(20)) {
            let _ = v;
        }
        let succeeded_count = agent1
            .buffered_lines
            .iter()
            .chain(agent2.buffered_lines.iter())
            .filter(|line| {
                serde_json::from_str::<Value>(line).is_ok_and(|v| {
                    v["event"] == "agent_command"
                        && v["command_id"] == *cmd_id
                        && v["status"] == "succeeded"
                })
            })
            .count();
        assert_eq!(
            succeeded_count, 1,
            "expected exactly 1 execution emission for {cmd_id}, got {succeeded_count}"
        );
    }

    let _ = store.stop_gracefully();
}

#[test]
fn agent_command_e2e_builtin_plugin_handlers_and_tasks_after_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();

    let addr = free_loopback_addr();
    let url = format!("http://{addr}");
    let db = tmp.path().join("store.db");
    let auth = write_auth_toml(tmp.path(), "auth.toml", "inst_cmd_e2e_builtins");
    let cfg = write_fast_http_config(tmp.path(), "store.toml");

    let mut store = spawn_store_http(
        &home,
        &state,
        tmp.path().join("store.stderr.log"),
        &addr,
        &db,
        &auth,
        &cfg,
    );
    let (mut agent, _) = spawn_imp_agent(SpawnAgentOpts {
        home: &home,
        state_home: &state,
        stderr_path: tmp.path().join("agent1.stderr.log"),
        cfg_path: &cfg,
        store_url: &url,
        token_env_name: "IMP_TEST_CMD_BUILTINS",
        token_value: WORKER_1_TOKEN,
        agent_name: "worker-1",
        role: "worker",
    });

    let alice = connect_http_client(&url, ALICE_TOKEN);
    let worker1 = connect_http_client(&url, WORKER_1_TOKEN);

    // 1. Seed a task owned by `worker-1` in `status:in_review` plus an active `lock` bound to
    //    `task:w3-wire-1`, and test ALL wired `CommandHandler` families through live `imp agent`:
    //    `agent.ping`, `session.status`, `models.list`, `computer.sessions.list`,
    //    `diff.status`, `flywheel.status`, `tasks.triage`, `skills.list`, and `inspect.status`.
    let lock_expires_ms = alice.now_ms() + 120_000;
    worker1
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("task:w3-wire-1".into()),
                    tags: vec!["task".into(), "status:in_review".into()],
                    owner: WORKER_1.into(),
                    body: json!({
                        "title": "Verify wired handlers",
                        "description": "e2e check",
                        "required_approvals": 1
                    }),
                },
                CommitOp::PutNode {
                    id: Some("lock:w3-wire-2".into()),
                    tags: vec!["lock".into()],
                    owner: WORKER_1.into(),
                    body: json!({
                        "paths": ["imp/src/builtins.rs"],
                        "mode": "exclusive",
                        "task_id": "task:w3-wire-1",
                        "expires_at_ms": lock_expires_ms
                    }),
                },
                CommitOp::PutEdge {
                    src: WORKER_1.into(),
                    dst: Handle::Node("lock:w3-wire-2".into()),
                    kind: Some("claims".into()),
                    actor: WORKER_1.into(),
                },
            ],
        )
        .expect("seed task and lock nodes");

    for (cmd_id, op, door, params) in [
        ("cmd:e2e-agent-ping", "agent.ping", DoorClass::Read, json!({})),
        ("cmd:e2e-models-list", "models.list", DoorClass::Read, json!({})),
        (
            "cmd:e2e-computer-sessions",
            "computer.sessions.list",
            DoorClass::Read,
            json!({}),
        ),
        ("cmd:e2e-flywheel-status", "flywheel.status", DoorClass::Read, json!({})),
        (
            "cmd:e2e-tasks-triage",
            "tasks.triage",
            DoorClass::TwoWay,
            json!({ "action": "list" }),
        ),
        ("cmd:e2e-skills-list", "skills.list", DoorClass::Read, json!({})),
        ("cmd:e2e-inspect-status", "inspect.status", DoorClass::Read, json!({})),
    ] {
        let mut spec = AgentCommandSpec::new(
            cmd_id,
            Handle::Agent("worker-1".into()),
            op,
            door,
        );
        spec.params = params;
        commit_cmd(&alice, ALICE, spec);
        let done = wait_for_terminal_command(&alice, cmd_id, Duration::from_secs(15));
        assert_eq!(done.status, AgentCommandStatus::Succeeded, "{op} failed: {done:?}");
        assert!(done.result.is_some(), "{op} missing result");
        if op == "flywheel.status" {
            assert_eq!(
                done.result.as_ref().unwrap()["enabled"],
                json!(false),
                "fresh default flywheel.status must report enabled=false: {done:?}"
            );
        }
    }

    // `session.status` and `diff.status` are registered in `CommandExecutor`
    // (must dispatch to their plugin handlers rather than failing with `E_UNKNOWN_OP`).
    for (cmd_id, op, params) in [
        (
            "cmd:e2e-session-status",
            "session.status",
            json!({ "session_id": "asess-nonexistent-e2e" }),
        ),
        (
            "cmd:e2e-diff-status",
            "diff.status",
            json!({ "repo": tmp.path().to_str().unwrap() }),
        ),
    ] {
        let mut cmd = AgentCommandSpec::new(
            cmd_id,
            Handle::Agent("worker-1".into()),
            op,
            DoorClass::Read,
        );
        cmd.params = params;
        commit_cmd(&alice, ALICE, cmd);
        let done = wait_for_terminal_command(&alice, cmd_id, Duration::from_secs(15));
        if done.status == AgentCommandStatus::Failed {
            let err = done.error.as_ref().expect("error body");
            assert_ne!(
                err.code, E_UNKNOWN_OP,
                "{op} should be registered in CommandExecutor"
            );
        }
    }

    // 2. Verify `tasks` AfterCommitHandler (`tasks.review_gate`) fires live inside `imp agent`:
    //    committing an `approves` edge auto-transitions `task:w3-wire-1` -> `status:approved`.
    alice
        .commit(
            &[],
            &[CommitOp::PutEdge {
                src: ALICE.into(),
                dst: Handle::Node("task:w3-wire-1".into()),
                kind: Some("approves".into()),
                actor: ALICE.into(),
            }],
        )
        .expect("commit approves edge");

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut approved = false;
    while Instant::now() < deadline {
        if let StoreReadResult::Node(Some(node)) = alice
            .read(StoreRead::Node {
                id: "task:w3-wire-1".into(),
            })
            .expect("read task:w3-wire-1")
        {
            if node.has_tag("status:approved") {
                approved = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        approved,
        "expected tasks.review_gate AfterCommitHandler in imp agent to flip task:w3-wire-1 to status:approved; stderr={}",
        agent.stderr_text()
    );

    // 3. Verify `PathLocksAfterCommitHandler` (`swarm.path_locks`) fires live inside `imp agent`:
    //    transitioning `task:w3-wire-1` -> `status:done` releases `lock:w3-wire-2` (`lock:released`).
    assert!(
        matches!(
            alice.read(StoreRead::Node { id: "lock:w3-wire-2".into() }).expect("read lock before done"),
            StoreReadResult::Node(Some(ref n)) if !n.deleted
        ),
        "expected lock:w3-wire-2 to exist before task:w3-wire-1 moves to done"
    );
    worker1
        .commit(
            &[],
            &[
                CommitOp::RemoveTags {
                    id: "task:w3-wire-1".into(),
                    tags: vec!["status:approved".into()],
                    actor: WORKER_1.into(),
                },
                CommitOp::AddTags {
                    id: "task:w3-wire-1".into(),
                    tags: vec!["status:done".into()],
                    actor: WORKER_1.into(),
                },
            ],
        )
        .expect("transition task:w3-wire-1 to status:done");

    let lock_deadline = Instant::now() + Duration::from_secs(15);
    let mut lock_released = false;
    while Instant::now() < lock_deadline {
        if let StoreReadResult::Node(opt_lock) = alice
            .read(StoreRead::Node {
                id: "lock:w3-wire-2".into(),
            })
            .expect("read lock:w3-wire-2")
        {
            if opt_lock.is_none_or(|n| n.deleted || n.has_tag("lock:released")) {
                lock_released = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        lock_released,
        "expected PathLocksAfterCommitHandler in imp agent to release/delete lock:w3-wire-2; stderr={}",
        agent.stderr_text()
    );

    let exit = agent.stop_gracefully();
    assert!(exit.success(), "stderr={}", agent.stderr_text());
    let _ = store.stop_gracefully();
}

