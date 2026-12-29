//! End-to-end and boundary tests for durable, Store-free local pause checkpoints and exact
//! tape/workspace/step rehydration across scoped pool roles (`TaskClaim`, `TaskReview`, and `Role`).

mod support;
#[allow(unused_imports)]
use support::wire_store_agent_lifecycle;
#[allow(unused_imports)]
use impromptu_core::state::StoreBackendExt;
use async_trait::async_trait;
use impromptu_core::tool::{ChildExit, ChildOutput};
use impromptu_core::{Context, Event, EventQueue, Func, Output, Plugin};

fn state_dir() -> std::path::PathBuf {
    let fb = dirs::state_dir().or_else(|| dirs::home_dir().map(|h| h.join(".local/state")));
    std::env::var_os("XDG_STATE_HOME")
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .or(fb)
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"))
        .join("impromptu")
}

fn spawn_command_wrap(
    cmd: std::process::Command,
) -> std::io::Result<Box<dyn process_wrap::std::ChildWrapper>> {
    let mut wrap = process_wrap::std::CommandWrap::from(cmd);
    #[cfg(unix)]
    wrap.wrap(process_wrap::std::ProcessGroup::leader());
    wrap.spawn()
}

#[cfg(target_os = "linux")]
fn spawn_on_lifetime_thread(
    cmd: std::process::Command,
) -> std::io::Result<Box<dyn process_wrap::std::ChildWrapper>> {
    use std::sync::mpsc::{self, Sender, SyncSender};
    use std::sync::Mutex;

    type SpawnReq = (
        std::process::Command,
        SyncSender<std::io::Result<Box<dyn process_wrap::std::ChildWrapper>>>,
    );
    static SPAWNER: Mutex<Option<Sender<SpawnReq>>> = Mutex::new(None);

    let tx = {
        let mut guard = impromptu_core::lock_or_recover(&SPAWNER);
        if let Some(ref existing) = *guard {
            existing.clone()
        } else {
            let (tx, rx) = mpsc::channel::<SpawnReq>();
            std::thread::Builder::new()
                .name("imp-swarm-test-spawner".into())
                .spawn(move || {
                    while let Ok((req_cmd, reply)) = rx.recv() {
                        let _ = reply.send(spawn_command_wrap(req_cmd));
                    }
                })?;
            *guard = Some(tx.clone());
            tx
        }
    };

    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    tx.send((cmd, reply_tx))
        .map_err(|_| std::io::Error::other("imp-swarm-test-spawner thread is unavailable"))?;
    reply_rx
        .recv()
        .map_err(|_| std::io::Error::other("imp-swarm-test-spawner thread exited before replying"))?
}

struct ChildProcessGroup {
    child: Option<Box<dyn process_wrap::std::ChildWrapper>>,
    pid: u32,
    kill_on_drop: bool,
}

impl ChildProcessGroup {
    fn spawn(cmd: std::process::Command, kill_on_drop: bool) -> std::io::Result<Self> {
        #[cfg(target_os = "linux")]
        let child = if kill_on_drop {
            spawn_on_lifetime_thread(cmd)?
        } else {
            spawn_command_wrap(cmd)?
        };
        #[cfg(not(target_os = "linux"))]
        let child = spawn_command_wrap(cmd)?;
        let pid = child.id();
        Ok(Self { child: Some(child), pid, kill_on_drop })
    }

    fn id(&self) -> u32 {
        self.pid
    }

    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        match self.child.as_mut() {
            Some(c) => c.try_wait(),
            None => Ok(None),
        }
    }

    fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        match self.child.as_mut() {
            Some(c) => c.wait(),
            None => {
                Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "child already reaped"))
            }
        }
    }

    fn kill_group(&mut self) {
        if let Some(c) = self.child.as_mut() {
            if c.kill().is_err() {
                let _ = c.try_wait();
            }
        }
        #[cfg(unix)]
        if let Ok(raw) = i32::try_from(self.pid) {
            if raw > 1 {
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(raw),
                    nix::sys::signal::Signal::SIGKILL,
                );
            }
        }
        self.kill_on_drop = false;
    }
}

impl Drop for ChildProcessGroup {
    fn drop(&mut self) {
        if self.kill_on_drop {
            self.kill_group();
        }
    }
}

async fn run_command_pgid(
    mut cmd: std::process::Command,
    timeout: std::time::Duration,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> std::io::Result<ChildOutput> {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut group = ChildProcessGroup::spawn(cmd, true)?;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(st) = group.try_wait()? {
            group.kill_group();
            return Ok(ChildOutput::exited(st.code().unwrap_or(1), Vec::new(), Vec::new()));
        }
        let cancelled = async {
            match cancel {
                Some(tok) => tok.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            biased;
            _ = cancelled => {
                group.kill_group();
                if let Some(mut c) = group.child.take() {
                    let _ = tokio::task::spawn_blocking(move || c.wait()).await;
                }
                return Ok(ChildOutput::cancelled());
            }
            _ = tokio::time::sleep_until(deadline) => {
                group.kill_group();
                if let Some(mut c) = group.child.take() {
                    let _ = tokio::task::spawn_blocking(move || c.wait()).await;
                }
                return Ok(ChildOutput::timed_out());
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(5)) => {}
        }
    }
}
use impromptu_store::rpc::StoreOpenParams;
use impromptu_store::{
    format_state_node_id, in_memory_store, socket_admin_token_path, Caller,
    NodePutReq, RpcStoreBackend, Store, StoreBackend,
};
use impromptu_swarm::checkpoint::{
    capture_dirty_files_with_timeout, checkpoint_path_for_principal, format_rehydration_brief,
    is_checkpointed_pause_error, load_matching_checkpoint, parse_supervisor_lease_ms,
    summarize_tool_args, write_checkpoint_atomic, CheckpointExpectation, CheckpointLoad,
    InterruptedPhase, InterruptedToolCall, PauseCheckpoint, ShutdownReason, SupervisorLeaseConfig,
    DEFAULT_SUPERVISOR_LEASE, ENV_SUPERVISOR_LEASE_MS, MAX_CONSECUTIVE_CHECKPOINT_RESUMES,
    PAUSE_CHECKPOINT_SCHEMA_VERSION,
};
use impromptu_tasks::{review_task_in_store as task_review, ReviewVerdict, TaskReviewReq};
use impromptu_swarm::{
    actor_upsert_host_spawn, attach_error_escalation, status_of, ActorBridge, ActorBridgeConfig, ActorUpsertReq, AgentStopArgs, DispatchLedger, PoolBinding,
    RoleLifecycle, RoleSlotState, RunOutcome, Spawn, SpawnConfig, StoreWiringOpts, Swarm,
    TaskDispatchConfig, TaskDispatchRecord, TaskDispatcher, STATE_TASK_DISPATCH_STATE,
};
use impromptu_tape::{reconstruct_branch_from_path, BranchMode};
use impromptu_turn::{
    ChunkSink, ContextToolExt, ContextTurnExt, DoorClass, FuncToolExt, Message, Model, ModelReply,
    StreamChunk, ToolCall, Turn,
};
use impromptu_workspace::{Workspace, WorkspaceConfig};
use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const DIFF_SENTINEL: &str = "DIFF_SENTINEL_42: +pub fn pause_safe() -> bool { true }";
const SECRET_ADMIN_TOK: &str = "tok-do-not-leak-9999";
const SECRET_CLI_TOK: &str = "cli-bearer-secret-xyz-7777";
const SECRET_NESTED_VAL: &str = "nested-raw-secret-5555";
// `RpcStoreBackend::reconnect_from` sleeps across 86 attempts (11 ramp steps 30..=230ms = 1.43s +
// 75 capped steps * 250ms = 18.75s => 20.18s total). Keep the dead-Store SIGTERM exit bound well
// below both `wait_for_pid_exit` (8s) and `reconnect_from` (20.18s) while giving enough headroom
// for tape `sync_data`, bounded VCS dirty scan (400ms), and atomic checkpoint `sync_all` under
// low-priority CPU/IO scheduling (`Nice=19`, `IOSchedulingClass=idle`).
const DEAD_STORE_SIGTERM_WAIT_TIMEOUT: Duration = Duration::from_secs(8);
const DEAD_STORE_SIGTERM_MAX_EXIT: Duration = Duration::from_secs(5);
const DEAD_STORE_NO_RECONNECT_PROBE_MAX_MS: u64 = 2_000;

fn secret_api_key() -> String {
    // Built at runtime so static secret scanners do not confuse the fixture with a real credential.
    format!("{}{}", "sk-", "testsecretvalue1234567890abcdef")
}

fn find_bin(root: &Path, name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() && p.file_name().and_then(|n| n.to_str()) == Some(name) {
            return Some(p);
        }
        if p.is_dir() {
            if let Some(found) = find_bin(&p, name) {
                return Some(found);
            }
        }
    }
    None
}

fn store_bin_path() -> PathBuf {
    option_env!("CARGO_BIN_EXE_impromptu-store")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| {
            std::env::current_exe().ok().and_then(|e| {
                e.ancestors()
                    .skip(1)
                    .take(6)
                    .map(|d| d.join("impromptu-store"))
                    .find(|p| p.is_file())
            })
        })
        .or_else(|| {
            std::env::var("TEST_SRCDIR").ok().and_then(|d| find_bin(d.as_ref(), "impromptu-store"))
        })
        .expect("impromptu-store binary in test data")
}

fn short_tempdir(prefix: &str) -> TempDir {
    let base = std::env::temp_dir();
    if base.as_os_str().len() <= 48 {
        tempfile::Builder::new().prefix(prefix).tempdir_in(base).unwrap()
    } else {
        tempfile::Builder::new().prefix(prefix).tempdir_in("/tmp").unwrap()
    }
}

fn write_executable(path: &Path, body: &str) {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{n}", std::process::id()));
    fs::write(&tmp, body).unwrap();
    let mut perms = fs::metadata(&tmp).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&tmp, perms).unwrap();
    fs::rename(&tmp, path).unwrap();
}

/// Retries transient Linux `ETXTBSY` (errno 26) when a sibling test thread's `fork()` briefly
/// inherits a freshly written executable's `O_WRONLY | O_CLOEXEC` fd before `execve()`.
fn retry_etxtbsy<T>(mut f: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut backoff = Duration::from_millis(10);
    loop {
        match f() {
            Err(e)
                if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && backoff <= Duration::from_millis(160) =>
            {
                std::thread::sleep(backoff);
                backoff *= 2;
            }
            res => return res,
        }
    }
}

/// Verifies strict provider-compatible `ToolCall`/`ToolResult` pairing and no orphaned calls.
fn assert_valid_tool_pairing(messages: &[Message]) {
    let mut i = 0usize;
    while i < messages.len() {
        let m = &messages[i];
        let is_assistant = matches!(m.role.as_str(), "model" | "assistant");
        if is_assistant && !m.calls.is_empty() {
            assert!(
                i + 1 < messages.len(),
                "orphaned trailing assistant ToolCall(s) at index {i}: {:?}",
                m.calls
            );
            let next = &messages[i + 1];
            assert!(
                !next.results.is_empty(),
                "assistant ToolCall(s) at index {i} not followed by ToolResult message: {next:?}"
            );
            let call_ids: HashSet<&str> = m.calls.iter().map(|c| c.id.as_str()).collect();
            let mut seen_results = HashSet::new();
            for r in &next.results {
                assert!(
                    call_ids.contains(r.id.as_str()),
                    "unexpected ToolResult id '{}' at index {} (expected {call_ids:?})",
                    r.id,
                    i + 1
                );
                assert!(
                    seen_results.insert(r.id.as_str()),
                    "duplicate ToolResult id '{}' at index {}",
                    r.id,
                    i + 1
                );
            }
            assert_eq!(
                seen_results, call_ids,
                "unmatched ToolCall id(s) at index {i}: calls={call_ids:?} results={seen_results:?}"
            );
        } else if !m.results.is_empty() {
            assert!(i > 0, "ToolResult at index 0 with no preceding assistant message");
            let prev = &messages[i - 1];
            assert!(
                matches!(prev.role.as_str(), "model" | "assistant") && !prev.calls.is_empty(),
                "orphan ToolResult at index {i} after {prev:?}"
            );
        }
        i += 1;
    }
}

/// Verifies every line in a persisted JSONL tape parses cleanly (no truncated/corrupt tail).
fn read_raw_tape_lines(path: &Path) -> Vec<Value> {
    let raw = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read tape {}: {e}", path.display()));
    assert!(!raw.is_empty(), "tape {} must be non-empty", path.display());
    assert!(raw.ends_with('\n'), "tape {} must end with a newline (no partial line)", path.display());
    raw.lines()
        .enumerate()
        .map(|(idx, line)| {
            serde_json::from_str::<Value>(line)
                .unwrap_or_else(|e| panic!("corrupt JSONL line {idx} in {}: {e}\n{line}", path.display()))
        })
        .collect()
}

struct StoreDaemon {
    child: ChildProcessGroup,
    sock: PathBuf,
}

impl StoreDaemon {
    async fn start(sock: &Path, db_path: &Path, cfg_path: &Path) -> Self {
        let _ = fs::remove_file(sock);
        let tok_path = socket_admin_token_path(sock);
        let mut cmd = std::process::Command::new(store_bin_path());
        cmd.arg("--listen")
            .arg(sock)
            .env("IMP_DIE_WITH_PARENT", "1")
            .env("IMP_STORE_PATH", db_path)
            .env("IMP_CONFIG_PATH", cfg_path)
            .env_remove("IMP_STORE_ADMIN_TOKEN")
            .env_remove("IMP_STORE_AUTH_TOKEN")
            .env_remove("IMP_STORE_BACKEND")
            .env_remove("IMP_STORE_SOCKET_BACKEND")
            .env_remove("IMP_STORE_TARGET");
        let child = ChildProcessGroup::spawn(cmd, true).expect("spawn impromptu-store --listen");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !(sock.exists() && tok_path.exists()) {
            assert!(Instant::now() < deadline, "timed out waiting for store daemon at {}", sock.display());
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        // Confirm the listener accepts a connection before returning.
        loop {
            if tokio::net::UnixStream::connect(sock).await.is_ok() {
                break;
            }
            assert!(Instant::now() < deadline, "store daemon socket never became connectable");
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        Self { child, sock: sock.to_path_buf() }
    }

    fn connect(&self, db_path: &Path, cfg_path: &Path) -> Store {
        let backend = RpcStoreBackend::connect_unix(
            &self.sock,
            StoreOpenParams {
                target: db_path.to_string_lossy().into_owned(),
                scope: None,
                poll_ms: Some(50),
                read_only: false,
                config_path: Some(cfg_path.to_string_lossy().into_owned()),
            },
        )
        .expect("connect_unix to store daemon");
        let store = Store::from_backend(Arc::new(backend) as Arc<dyn StoreBackend>);
        support::configure_swarm_store(&store);
        store
    }

    async fn kill_now(mut self) {
        self.child.kill_group();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.sock);
        // Ensure no stray listener remains on the socket path.
        assert!(
            tokio::net::UnixStream::connect(&self.sock).await.is_err(),
            "store daemon socket must be unreachable after kill"
        );
    }
}

fn open_mem_store(cfg_path: Option<&Path>) -> Store {
    let store = in_memory_store();
    let mut swarm = Swarm::default();
    if let Some(cp) = cfg_path {
        swarm.review_gate = swarm.review_gate.with_config_path(Some(cp.to_path_buf())).unwrap();
    }
    store.install_hook_plugin(&swarm).expect("install Swarm store rules");
    store
}

fn put_task(store: &Store, id: &str, status: &str, tags: &[&str], body_extra: Value) {
    let mut node_tags = vec!["task".to_string(), format!("status:{status}")];
    for t in tags {
        node_tags.push((*t).to_string());
    }
    let mut body = json!({
        "title": format!("Task {id}"),
        "description": format!("Execute {id}"),
        "status": status,
        "priority": 1,
        "channel": "main",
        "created_ms": 1_000,
    });
    if let (Some(dst), Some(src)) = (body.as_object_mut(), body_extra.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    if matches!(status, "approved" | "done")
        && body.get("required_approvals").is_none()
    {
        body["required_approvals"] = json!(0);
    }
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq { id: Some(id.into()), tags: node_tags, body, expected_version: None },
        )
        .unwrap();
}

fn set_task_status(store: &Store, actor: &str, id: &str, new_status: &str) {
    let cur = store.node_get(id).unwrap().expect("task exists");
    let mut tags: Vec<String> =
        cur.tags.into_iter().filter(|t| !t.starts_with("status:")).collect();
    tags.push(format!("status:{new_status}"));
    let mut body = cur.body;
    body["status"] = json!(new_status);
    store
        .node_put(
            &Caller::new(actor),
            NodePutReq {
                id: Some(id.into()),
                tags,
                body,
                expected_version: Some(cur.version),
            },
        )
        .unwrap();
}

fn task_status(store: &Store, id: &str) -> String {
    let n = store.node_get(id).unwrap().expect("task exists");
    status_of(&n.tags, &n.body).unwrap_or_default()
}

fn write_child_wrapper(
    dir: &Path,
    scenario: &str,
    db_path: Option<&Path>,
    extra_path_dir: Option<&Path>,
) -> (PathBuf, PathBuf, PathBuf) {
    write_child_wrapper_with_env(dir, scenario, db_path, extra_path_dir, &[])
}

fn write_child_wrapper_with_env(
    dir: &Path,
    scenario: &str,
    db_path: Option<&Path>,
    extra_path_dir: Option<&Path>,
    extra_env: &[(&str, &str)],
) -> (PathBuf, PathBuf, PathBuf) {
    let log_dir = dir.join("logs");
    let ctrl_dir = dir.join("ctrl");
    let argv_dir = dir.join("argv");
    fs::create_dir_all(&log_dir).unwrap();
    fs::create_dir_all(&ctrl_dir).unwrap();
    fs::create_dir_all(&argv_dir).unwrap();
    let exe = std::env::current_exe().unwrap();
    let wrapper = dir.join("harness-imp.sh");
    let db_line = match db_path {
        Some(p) => format!(
            "export IMP_TEST_DB_PATH='{}'\nunset IMP_STORE_BACKEND IMP_STORE_SOCKET_BACKEND IMP_STORE_TARGET",
            p.display()
        ),
        None => "unset IMP_TEST_DB_PATH IMP_STORE_SOCKET IMP_STORE_BACKEND IMP_STORE_SOCKET_BACKEND IMP_STORE_TARGET".to_string(),
    };
    let path_line = match extra_path_dir {
        Some(p) => format!("export PATH='{}':\"$PATH\"", p.display()),
        None => String::new(),
    };
    let mut env_lines = String::new();
    for (k, v) in extra_env {
        env_lines.push_str(&format!("export {k}='{v}'\n"));
    }
    let script = format!(
        r#"#!/bin/sh
set -eu
ARGV_FILE='{argv_dir}'/argv-$$.bin
: > "$ARGV_FILE"
for a in "$@"; do
  printf '%s\0' "$a" >> "$ARGV_FILE"
done
export IMP_TEST_POOL_CHILD=1
export IMP_TEST_SCENARIO='{scenario}'
export IMP_TEST_LOG_DIR='{log_dir}'
export IMP_TEST_CTRL_DIR='{ctrl_dir}'
export IMP_TEST_CHILD_ARGV_FILE="$ARGV_FILE"
{db_line}
{path_line}
{env_lines}exec '{exe}' --exact pool_child_harness_entrypoint --nocapture
"#,
        argv_dir = argv_dir.display(),
        scenario = scenario,
        log_dir = log_dir.display(),
        ctrl_dir = ctrl_dir.display(),
        exe = exe.display(),
    );
    write_executable(&wrapper, &script);
    (wrapper, log_dir, ctrl_dir)
}

fn spawn_dummy_supervisor_proc() -> ChildProcessGroup {
    let mut cmd = std::process::Command::new("/bin/sleep");
    cmd.arg("600");
    ChildProcessGroup::spawn(cmd, true).expect("spawn dummy supervisor sleep")
}

fn register_live_supervisor(store: &Store, pid: u32) {
    let caller = Caller::new("lead");
    actor_upsert_host_spawn(
        store,
        &caller,
        ActorUpsertReq {
            id: Some("lead".into()),
            handles: vec!["lead".into(), "role:lead".into()],
            endpoints: Some(vec!["proc://lead".into()]),
            spec: Some(json!({ "args": [] })),
            meta: Some(json!({ "pid": pid })),
            ..Default::default()
        },
        &["role:lead".to_string()],
    )
    .expect("register live lead supervisor actor");
}

fn write_fake_git(bin_dir: &Path, body: &str) {
    write_executable(&bin_dir.join("git"), body);
}

fn write_pool_config(cfg_path: &Path, src_dir: &Path, extra_toml: &str) {
    fs::create_dir_all(src_dir).unwrap();
    fs::write(
        cfg_path,
        format!(
            r#"
[roles.worker]
system_prompt = "STATIC_WORKER_PROMPT"
model = "scripted-worker"

[roles.reviewer]
system_prompt = "STATIC_REVIEWER_PROMPT"
model = "scripted-reviewer"

[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"
require_review_approval = true
max_consecutive_failures = 2

[swarm.pools.lead]
lifecycle = "standing"

[swarm.pools.worker]
lifecycle = "scoped"
scope = "task"
binding = "task_claim"
max_concurrent = 4
system_prompt = "STATIC_WORKER_PROMPT"
workspace_mode = "isolated"

[swarm.pools.worker.workspace]
backend = "tempdir"
source_cwd = "{src}"

[swarm.pools.reviewer]
lifecycle = "scoped"
scope = "task"
binding = "task_review"
max_concurrent = 4
system_prompt = "STATIC_REVIEWER_PROMPT"
workspace_mode = "inherit"

{extra_toml}
"#,
            src = src_dir.display(),
        ),
    )
    .unwrap();
}

fn build_supervisor(
    store: Store,
    root: &Path,
    imp_binary: PathBuf,
    cfg_path: &Path,
    store_socket: Option<&Path>,
    with_workspace: bool,
) -> (Spawn, ActorBridge, Context, TaskDispatcher) {
    let sc = SpawnConfig {
        self_principal: "lead".into(),
        is_lead: true,
        persistent: false,
        default_scheme: "proc".into(),
        imp_binary,
        config_path: Some(cfg_path.to_path_buf()),
        allow_custom_cmd: false,
        state_dir: Some(root.join("spawn_state")),
        ..SpawnConfig::default()
    };
    let spawn = Spawn::new(sc);
    let mut bridge_cfg = ActorBridgeConfig::new(support::wrap_test_store(store.clone()), spawn.handle()).with_store_host(support::test_swarm_store_host());
    bridge_cfg.store_socket = store_socket.map(Path::to_path_buf);
    bridge_cfg.config_path = Some(cfg_path.to_path_buf());
    let bridge = ActorBridge::new(bridge_cfg);
    let mut ctx = Context::new();
    if with_workspace {
        Workspace::new(WorkspaceConfig {
            root_dir: root.join("workspaces"),
            ..WorkspaceConfig::default()
        })
        .register(&mut ctx)
        .unwrap();
    }
    spawn.register(&mut ctx).unwrap();
    bridge.register(&mut ctx).unwrap();
    let mut td_cfg = TaskDispatchConfig::from_config_path(Some(cfg_path)).unwrap();
    td_cfg.canary_retry_backoff_ms = 1;
    let dispatcher = TaskDispatcher::new(store, spawn.handle(), td_cfg).unwrap();
    (spawn, bridge, ctx, dispatcher)
}

async fn wait_for_file(path: &Path, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(s) = fs::read_to_string(path) {
            if !s.trim().is_empty() {
                return s;
            }
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let mut diag = String::new();
    if let Some(ctrl_dir) = path.parent() {
        if let Ok(entries) = fs::read_dir(ctrl_dir) {
            let mut names: Vec<String> =
                entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            diag.push_str(&format!("\nctrl entries: {names:?}"));
        }
        if let (Some(root), Some(principal)) = (
            ctrl_dir.parent(),
            path.file_name().and_then(|n| n.to_str()).and_then(|n| n.split('.').next()),
        ) {
            diag.push_str(&read_child_stderr_hint(root, principal));
        }
    }
    panic!("timed out waiting for marker file {}{diag}", path.display());
}

async fn wait_for_pid_exit(pid: u32, timeout: Duration) -> Duration {
    let start = Instant::now();
    let deadline = start + timeout;
    while Instant::now() < deadline {
        if !impromptu_swarm::is_live_non_zombie_pid(pid) {
            return start.elapsed();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for pid {pid} to exit after {:?}", timeout);
}

async fn assert_dead_store_sigterm_fast_exit(
    root: &Path,
    ctrl_dir: &Path,
    role_label: &str,
    principal: &str,
    pid: u32,
) {
    kill(Pid::from_raw(pid as i32), Signal::SIGTERM).expect("send SIGTERM");
    let elapsed = wait_for_pid_exit(pid, DEAD_STORE_SIGTERM_WAIT_TIMEOUT).await;
    eprintln!("[test] {role_label} dead-store SIGTERM exit elapsed={elapsed:?}");
    let stderr_hint = read_child_stderr_hint(root, principal);
    assert!(
        elapsed < DEAD_STORE_SIGTERM_MAX_EXIT,
        "{role_label} shutdown with dead Store took {elapsed:?} (expected < {:?}, not 20.18s reconnect){stderr_hint}",
        DEAD_STORE_SIGTERM_MAX_EXIT
    );
    assert!(
        ctrl_dir.join(format!("{pid}.exit_ok")).is_file(),
        "expected clean exit-0 marker for {role_label} pid {pid}{stderr_hint}"
    );
    let probe_path = ctrl_dir.join(format!("{pid}.dead_store_probe.json"));
    let raw_probe = fs::read_to_string(&probe_path).unwrap_or_else(|e| {
        panic!("expected dead-store no-reconnect probe at {}: {e}{stderr_hint}", probe_path.display())
    });
    let probe: Value = serde_json::from_str(&raw_probe).expect("parse dead-store probe JSON");
    assert_eq!(
        probe["failed_fast"].as_bool(),
        Some(true),
        "{role_label} Store call after dead-store pause did not fail fast: {probe}{stderr_hint}"
    );
    let probe_ms = probe["elapsed_ms"].as_u64().unwrap_or(u64::MAX);
    assert!(
        probe_ms < DEAD_STORE_NO_RECONNECT_PROBE_MAX_MS,
        "{role_label} post-pause Store probe took {probe_ms}ms (expected < {DEAD_STORE_NO_RECONNECT_PROBE_MAX_MS}ms without reconnect_from): {probe}{stderr_hint}"
    );
}

async fn wait_until_stopped(spawn: &Spawn, principal: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if !spawn.handle().is_running(principal) {
            tokio::time::sleep(Duration::from_millis(40)).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    panic!("timed out waiting for '{principal}' to stop");
}

fn read_json_logs(log_dir: &Path, prefix: &str) -> Vec<Value> {
    let mut files: Vec<PathBuf> = fs::read_dir(log_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(prefix) && n.ends_with(".json"))
        })
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|p| serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap())
        .collect()
}

fn assert_no_tmp_files(dir: &Path) {
    if let Ok(entries) = fs::read_dir(dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            assert!(!name.contains(".tmp"), "leftover temporary file in {}: {name}", dir.display());
        }
    }
}

fn read_child_stderr_hint(root: &Path, principal: &str) -> String {
    let dir = root.join("spawn_state").join(principal);
    let mut out = String::new();
    if let Ok(entries) = fs::read_dir(&dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_file() {
                if let Ok(txt) = fs::read_to_string(&p) {
                    out.push_str(&format!("\n--- {} ---\n{txt}", p.display()));
                }
            }
        }
    }
    out
}

// ── Real-runtime child harness (re-exec'd as `SpawnConfig.imp_binary`) ──────────────────────────

struct ScriptedChildModel {
    scenario: String,
    principal: String,
    scope_id: String,
    resumed: bool,
    round: String,
    log_dir: PathBuf,
    ctrl_dir: PathBuf,
    step: AtomicUsize,
}

#[async_trait]
impl Model for ScriptedChildModel {
    async fn complete(
        &self,
        messages: &[Message],
        _tools: &[Value],
        on_chunk: ChunkSink<'_>,
    ) -> Result<ModelReply, String> {
        let idx = self.step.fetch_add(1, Ordering::SeqCst);
        let msg_path =
            self.log_dir.join(format!("msgs-{}-r{}-s{idx}.json", self.principal, self.round));
        fs::write(&msg_path, serde_json::to_vec_pretty(messages).unwrap()).unwrap();
        assert_valid_tool_pairing(messages);

        match (self.scenario.as_str(), self.resumed, idx) {
            ("worker_mid_tool", false, 0) => Ok(ModelReply {
                thought: "planning edit and recording checklist".into(),
                signature: Some("sig-thought-step1".into()),
                calls: vec![ToolCall {
                    id: "call-upd-1".into(),
                    name: "task_update".into(),
                    args: json!({
                        "task_id": self.scope_id,
                        "active_form": "Uploading draft change",
                        "steps": ["[x] Edit src/lib.rs", "[~] Upload draft", "[ ] Verify"],
                        "pending_cl": "987654",
                    }),
                    signature: Some("sig-call-1".into()),
                }],
                ..Default::default()
            }),
            ("worker_mid_tool", false, 1) => Ok(ModelReply {
                thought: "running side-effecting upload".into(),
                signature: Some("sig-thought-step2".into()),
                calls: vec![ToolCall {
                    id: "call-upload-2".into(),
                    name: "side_effect_upload".into(),
                    args: json!({
                        "target": "src/lib.rs",
                        "api_key": secret_api_key(),
                        "admin_token": SECRET_ADMIN_TOK,
                        "extra_secret": [SECRET_NESTED_VAL],
                        "command": format!("upload --token={SECRET_CLI_TOK} src/lib.rs"),
                    }),
                    signature: Some("sig-call-2".into()),
                }],
                ..Default::default()
            }),
            ("worker_mid_tool", true, 0) => {
                // Verify thought & tool-call signatures + closed preempted ToolResult survived.
                let has_sig1 = messages.iter().any(|m| {
                    m.signature.as_deref() == Some("sig-thought-step1")
                        && m.calls.iter().any(|c| c.signature.as_deref() == Some("sig-call-1"))
                });
                let has_sig2 = messages.iter().any(|m| {
                    m.signature.as_deref() == Some("sig-thought-step2")
                        && m.calls.iter().any(|c| c.signature.as_deref() == Some("sig-call-2"))
                });
                let has_preempted_result = messages.iter().any(|m| {
                    m.results.iter().any(|r| {
                        r.id == "call-upload-2"
                            && r.output.as_ref().err().is_some_and(|e| e.contains("[preempted:"))
                    })
                });
                if !has_sig1 || !has_sig2 || !has_preempted_result {
                    return Err(format!(
                        "rehydrated messages missing expected state: sig1={has_sig1} sig2={has_sig2} preempted={has_preempted_result}"
                    ));
                }
                Ok(ModelReply {
                    calls: vec![ToolCall {
                        id: "call-finish-1".into(),
                        name: "task_update".into(),
                        args: json!({
                            "task_id": self.scope_id,
                            "status": "in_review",
                            "pending_cl": "987654",
                            "active_form": "Ready for review",
                        }),
                        signature: None,
                    }],
                    ..Default::default()
                })
            }
            ("worker_mid_tool", true, _) => {
                Ok(ModelReply { text: "Verified existing upload and moved to in_review.".into(), ..Default::default() })
            }
            ("worker_mid_stream", false, 0) => {
                on_chunk(StreamChunk::Thought("thinking partially...".into()));
                on_chunk(StreamChunk::Text("PARTIAL_UNCOMMITTED_STREAM_TOKEN".into()));
                let marker = self.ctrl_dir.join(format!("{}.r{}.in_stream", self.principal, self.round));
                fs::write(&marker, format!("{}", std::process::id())).unwrap();
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(ModelReply { text: "should have been interrupted".into(), ..Default::default() })
            }
            ("worker_mid_stream", true, 0) => {
                let leaked_partial = messages
                    .iter()
                    .any(|m| m.content.contains("PARTIAL_UNCOMMITTED_STREAM_TOKEN"));
                if leaked_partial {
                    return Err("partial uncommitted stream leaked into resumed tape".into());
                }
                Ok(ModelReply {
                    calls: vec![ToolCall {
                        id: "call-stream-done".into(),
                        name: "task_update".into(),
                        args: json!({ "task_id": self.scope_id, "status": "in_review" }),
                        signature: None,
                    }],
                    ..Default::default()
                })
            }
            ("worker_mid_stream", true, _) => {
                Ok(ModelReply { text: "Completed after mid-stream pause.".into(), ..Default::default() })
            }
            ("reviewer_mid_review", false, 0) => Ok(ModelReply {
                thought: "reading diff once".into(),
                signature: Some("sig-rev-thought-1".into()),
                calls: vec![ToolCall {
                    id: "call-read-diff".into(),
                    name: "read_diff".into(),
                    args: json!({ "path": "src/lib.rs" }),
                    signature: Some("sig-rev-call-1".into()),
                }],
                ..Default::default()
            }),
            ("reviewer_mid_review", false, 1) => Ok(ModelReply {
                calls: vec![ToolCall {
                    id: "call-slow-check".into(),
                    name: "side_effect_upload".into(),
                    args: json!({ "check": "inspect-callers", "path": "src/lib.rs" }),
                    signature: Some("sig-rev-call-2".into()),
                }],
                ..Default::default()
            }),
            ("reviewer_mid_review", true, 0) => {
                let saw_diff = messages.iter().any(|m| {
                    m.results.iter().any(|r| {
                        r.id == "call-read-diff"
                            && r.output.as_ref().ok().is_some_and(|s| s.contains(DIFF_SENTINEL))
                    })
                });
                let saw_sig = messages.iter().any(|m| {
                    m.signature.as_deref() == Some("sig-rev-thought-1")
                        && m.calls.iter().any(|c| c.signature.as_deref() == Some("sig-rev-call-1"))
                });
                if !saw_diff || !saw_sig {
                    return Err(format!(
                        "resumed reviewer lost prior diff-read history: saw_diff={saw_diff} saw_sig={saw_sig}"
                    ));
                }
                Ok(ModelReply {
                    calls: vec![ToolCall {
                        id: "call-approve".into(),
                        name: "task_review_submit".into(),
                        args: json!({ "task_id": self.scope_id, "comment": "LGTM from resumed tape" }),
                        signature: None,
                    }],
                    ..Default::default()
                })
            }
            ("reviewer_mid_review", true, _) => {
                Ok(ModelReply { text: "Approved without re-reading diff.".into(), ..Default::default() })
            }
            ("worker_no_progress", _, 0) => Ok(ModelReply {
                calls: vec![ToolCall {
                    id: format!("call-stall-r{}", self.round),
                    name: "side_effect_upload".into(),
                    args: json!({ "op": "stall" }),
                    signature: None,
                }],
                ..Default::default()
            }),
            ("role_mid_tool", false, 0) => Ok(ModelReply {
                calls: vec![ToolCall {
                    id: "call-role-1".into(),
                    name: "side_effect_upload".into(),
                    args: json!({ "op": "audit-step" }),
                    signature: None,
                }],
                ..Default::default()
            }),
            ("role_mid_tool", true, 0) => {
                let done = self.ctrl_dir.join(format!("{}.role_done", self.principal));
                fs::write(&done, "ok").unwrap();
                Ok(ModelReply { text: "Custom scoped role finished.".into(), ..Default::default() })
            }
            ("worker_lease_shell" | "oneshot_lease_shell", false, 0) => Ok(ModelReply {
                thought: "running long command".into(),
                signature: Some("sig-shell-thought-1".into()),
                calls: vec![ToolCall {
                    id: "call-shell-1".into(),
                    name: "run_shell_pgid".into(),
                    args: json!({ "command": "sleep 600" }),
                    signature: Some("sig-shell-call-1".into()),
                }],
                ..Default::default()
            }),
            ("worker_lease_shell", true, 0) => {
                let has_preempted = messages.iter().any(|m| {
                    m.results.iter().any(|r| {
                        r.id == "call-shell-1"
                            && r.output.as_ref().err().is_some_and(|e| e.contains("[preempted:"))
                    })
                });
                if !has_preempted {
                    return Err("rehydrated worker missing preempted call-shell-1 ToolResult".into());
                }
                Ok(ModelReply {
                    calls: vec![ToolCall {
                        id: "call-shell-finish".into(),
                        name: "task_update".into(),
                        args: json!({ "task_id": self.scope_id, "status": "in_review" }),
                        signature: None,
                    }],
                    ..Default::default()
                })
            }
            ("worker_lease_shell", true, _) => {
                Ok(ModelReply { text: "Resumed after lease expiry and finished.".into(), ..Default::default() })
            }
            ("worker_lease_survive", false, 0) => Ok(ModelReply {
                calls: vec![ToolCall {
                    id: "call-wait-release".into(),
                    name: "wait_for_release".into(),
                    args: json!({}),
                    signature: None,
                }],
                ..Default::default()
            }),
            ("worker_lease_survive", false, 1) => Ok(ModelReply {
                calls: vec![ToolCall {
                    id: "call-survive-finish".into(),
                    name: "task_update".into(),
                    args: json!({ "task_id": self.scope_id, "status": "in_review" }),
                    signature: None,
                }],
                ..Default::default()
            }),
            ("worker_lease_survive", false, _) => {
                Ok(ModelReply { text: "Survived consecutive restarts.".into(), ..Default::default() })
            }
            _ => Ok(ModelReply { text: "done".into(), ..Default::default() }),
        }
    }
}

fn parse_nul_argv(path: &Path) -> Vec<String> {
    let raw = fs::read(path).expect("read argv file");
    raw.split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

fn flag_val(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

#[test]
fn pool_child_harness_entrypoint() {
    if std::env::var("IMP_TEST_POOL_CHILD").as_deref() != Ok("1") {
        return;
    }
    let scenario = std::env::var("IMP_TEST_SCENARIO").unwrap();
    if scenario == "dirty_timeout_probe" {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let cwd = PathBuf::from(std::env::var("IMP_TEST_PROBE_CWD").unwrap());
        let out_file = PathBuf::from(std::env::var("IMP_TEST_PROBE_OUT").unwrap());
        let t0 = Instant::now();
        let (files, truncated) =
            rt.block_on(capture_dirty_files_with_timeout(&cwd, Duration::from_millis(120)));
        let elapsed_ms = t0.elapsed().as_millis() as u64;
        fs::write(
            out_file,
            serde_json::to_vec(&json!({
                "files": files,
                "truncated": truncated,
                "elapsed_ms": elapsed_ms,
            }))
            .unwrap(),
        )
        .unwrap();
        return;
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let res = rt.block_on(run_pool_child_harness(scenario));
    if let Err(err) = res {
        eprintln!("[pool_child_harness] fatal error: {err}");
        std::process::exit(1);
    }
    if let Ok(ctrl) = std::env::var("IMP_TEST_CTRL_DIR") {
        let _ = fs::write(PathBuf::from(ctrl).join(format!("{}.exit_ok", std::process::id())), "0");
    }
}

async fn run_pool_child_harness(scenario: String) -> Result<(), String> {
    let argv_file = PathBuf::from(std::env::var("IMP_TEST_CHILD_ARGV_FILE").unwrap());
    let log_dir = PathBuf::from(std::env::var("IMP_TEST_LOG_DIR").unwrap());
    let ctrl_dir = PathBuf::from(std::env::var("IMP_TEST_CTRL_DIR").unwrap());
    let db_path = std::env::var("IMP_TEST_DB_PATH").ok().map(PathBuf::from);
    let args = parse_nul_argv(&argv_file);

    let principal = flag_val(&args, "--principal").ok_or("missing --principal")?;
    let role = flag_val(&args, "--role").unwrap_or_else(|| "worker".into());
    let cfg_path = flag_val(&args, "--config").map(PathBuf::from);
    let resume = flag_val(&args, "--resume");
    let prompt = flag_val(&args, "-p").unwrap_or_else(|| "go".into());
    let scope_id = std::env::var("IMP_SCOPE_ID").unwrap_or_default();
    let session_id = std::env::var("IMP_SESSION_ID").unwrap_or_else(|_| principal.clone());
    let round = std::env::var("IMP_ROUND").unwrap_or_else(|_| "1".into());
    let cwd = std::env::current_dir().unwrap();
    let store_socket = std::env::var("IMP_STORE_SOCKET").ok().map(PathBuf::from);

    let inv_record = json!({
        "principal": principal,
        "role": role,
        "round": round,
        "resume": resume,
        "prompt": prompt,
        "cwd": cwd.to_string_lossy(),
        "pid": std::process::id(),
        "trace_id": std::env::var("IMP_POOL_TRACE_ID").ok(),
        "session_id": session_id,
        "scope_id": scope_id,
        "scope_kind": std::env::var("IMP_SCOPE_KIND").ok(),
        "lifecycle": std::env::var("IMP_POOL_LIFECYCLE").ok(),
        "workspace_id": std::env::var("IMP_WORKSPACE_ID").ok(),
        "pending_cl": std::env::var("IMP_PENDING_CL").ok(),
    });
    fs::write(
        log_dir.join(format!("inv-{principal}-r{round}-{}.json", std::process::id())),
        serde_json::to_vec_pretty(&inv_record).unwrap(),
    )
    .unwrap();

    if scenario == "crash_with_planted_ckpt" {
        let imp_state = state_dir();
        let tape_dir = imp_state.join("trajectories/2026-12-20");
        fs::create_dir_all(&tape_dir).unwrap();
        let tape = tape_dir.join(format!("{principal}.jsonl"));
        fs::write(&tape, "{\"kind\":\"header\"}\n").unwrap();
        let ckpt = PauseCheckpoint {
            schema_version: PAUSE_CHECKPOINT_SCHEMA_VERSION,
            principal: principal.clone(),
            role: role.clone(),
            scope_id: scope_id.clone(),
            trace_id: std::env::var("IMP_POOL_TRACE_ID").unwrap_or_default(),
            tape_path: Some(tape.to_string_lossy().into_owned()),
            shutdown_reason: ShutdownReason::Sigterm,
            created_at_ms: 1234,
            ..Default::default()
        };
        write_checkpoint_atomic(&imp_state.join("pause_checkpoint.json"), &ckpt).unwrap();
        return Err("simulated hard crash exit 1".into());
    }

    let model = Arc::new(ScriptedChildModel {
        scenario: scenario.clone(),
        principal: principal.clone(),
        scope_id: scope_id.clone(),
        resumed: resume.is_some(),
        round: round.clone(),
        log_dir: log_dir.clone(),
        ctrl_dir: ctrl_dir.clone(),
        step: AtomicUsize::new(0),
    });
    let mut ctx = Context::with_model(model);
    Turn::default().register(&mut ctx);
    ctx.set_system_prompt("STATIC_HARNESS_PROMPT".to_string());

    let wired = if let Some(ref db) = db_path {
        wire_store_agent_lifecycle(
            &mut ctx,
            StoreWiringOpts {
                cfg_path: cfg_path.as_deref(),
                store_override: Some(db.as_path()),
                principal: Some(&principal),
                role: Some(&role),
                store_socket: store_socket.as_deref(),
                force_keep_alive_watch: false,
                ..StoreWiringOpts::default()
            },
        )?
    } else {
        wire_store_agent_lifecycle(
            &mut ctx,
            StoreWiringOpts {
                cfg_path: cfg_path.as_deref(),
                principal: Some(&principal),
                role: Some(&role),
                force_keep_alive_watch: false,
                ephemeral_when_unconfigured: Some(impromptu_swarm::EphemeralStoreMode::Memory),
                ..StoreWiringOpts::default()
            },
        )?
    };
    let err_relay = attach_error_escalation(
        &mut ctx,
        wired.store.as_ref(),
        Some(&principal),
        Some(&role),
        Some("lead"),
    );

    let imp_state = state_dir();
    fs::create_dir_all(&imp_state).unwrap();
    let bm = BranchMode::resolve(&imp_state, resume.as_deref(), None)?;
    bm.apply(&mut ctx);
    let (tape_path, tape) = bm.tape_run(&imp_state, &session_id).into_tape()?;
    let mut ts = ctx.turn_state();
    ts.plugin_state.insert(
        "tape".into(),
        json!({
            "session_id": session_id,
            "path": tape_path.to_string_lossy().into_owned(),
        }),
    );
    ctx.set_turn_state(ts);
    tape.attach(&mut ctx);

    // Register deterministic tools used by the scripted scenarios.
    let st_upd = wired.store.clone();
    let p_upd = principal.clone();
    ctx.tool(Func::tool(
        json!({"name": "task_update", "description": "update task", "parameters": {"type": "object"}}),
        move |inp| {
            let st = st_upd.clone();
            let actor = p_upd.clone();
            let args = inp.event.payload;
            async move {
                let Some(store) = st else {
                    return Ok(Output::text("ok"));
                };
                let tid = args["task_id"].as_str().unwrap_or("").to_string();
                tokio::task::spawn_blocking(move || {
                    let cur = store
                        .node_get(&tid)?
                        .ok_or_else(|| format!("task '{tid}' not found"))?;
                    let mut tags = cur.tags;
                    let mut body = cur.body;
                    if let Some(ns) = args["status"].as_str() {
                        tags.retain(|t| !t.starts_with("status:"));
                        tags.push(format!("status:{ns}"));
                        body["status"] = json!(ns);
                    }
                    for k in ["active_form", "steps", "pending_cl"] {
                        if let Some(v) = args.get(k) {
                            body[k] = v.clone();
                        }
                    }
                    store
                        .node_put(
                            &Caller::new(&actor),
                            NodePutReq {
                                id: Some(tid),
                                tags,
                                body,
                                expected_version: Some(cur.version),
                            },
                        )
                        .map_err(|e| e.to_string())?;
                    Ok::<_, String>(())
                })
                .await
                .map_err(|e| e.to_string())??;
                Ok(Output::text("updated"))
            }
        },
    ));

    let ctrl_diff = ctrl_dir.clone();
    let p_diff = principal.clone();
    ctx.tool(Func::tool(
        json!({"name": "read_diff", "description": "read diff", "parameters": {"type": "object"}}),
        move |_inp| {
            let count_file = ctrl_diff.join(format!("{p_diff}.diff_reads"));
            async move {
                let prev: u32 = fs::read_to_string(&count_file)
                    .ok()
                    .and_then(|s| s.trim().parse().ok())
                    .unwrap_or(0);
                fs::write(&count_file, (prev + 1).to_string()).unwrap();
                Ok(Output::text(DIFF_SENTINEL))
            }
        },
    ));

    let ctrl_up = ctrl_dir.clone();
    let p_up = principal.clone();
    let r_up = round.clone();
    let cwd_up = cwd.clone();
    let scen_up = scenario.clone();
    ctx.tool(Func::tool(
        json!({"name": "side_effect_upload", "description": "slow side-effecting tool", "parameters": {"type": "object"}}),
        move |_inp| {
            let marker = ctrl_up.join(format!("{p_up}.r{r_up}.in_tool"));
            let cwd = cwd_up.clone();
            let scen = scen_up.clone();
            async move {
                if scen == "worker_mid_tool" {
                    // Create a `.git` marker and dirty file inside the isolated workspace so
                    // shutdown dirty-file capture runs against this exact `cwd`.
                    fs::create_dir_all(cwd.join(".git")).unwrap();
                    fs::create_dir_all(cwd.join("src")).unwrap();
                    fs::write(cwd.join("src/dirty.rs"), "// half-finished edit\n").unwrap();
                }
                fs::write(&marker, format!("{}", std::process::id())).unwrap();
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(Output::text("completed unexpectedly"))
            }
        },
    ));

    let st_rev = wired.store.clone();
    let p_rev = principal.clone();
    ctx.tool(Func::tool(
        json!({"name": "task_review_submit", "description": "submit review", "parameters": {"type": "object"}}),
        move |inp| {
            let st = st_rev.clone();
            let actor = p_rev.clone();
            let args = inp.event.payload;
            async move {
                let store = st.ok_or("missing store")?;
                let tid = args["task_id"].as_str().unwrap_or("").to_string();
                let comment = args["comment"].as_str().map(str::to_string);
                tokio::task::spawn_blocking(move || {
                    task_review(
                        &support::recover_test_store(&store),
                        &Caller::new(&actor),
                        TaskReviewReq {
                            task_id: tid,
                            verdict: ReviewVerdict::Approve,
                            comment,
                            store: None,
                            defect_class: None,
                        },
                    )
                    .map_err(|e| e.to_string())
                })
                .await
                .map_err(|e| e.to_string())??;
                Ok(Output::text("approved"))
            }
        },
    ));

    let ctrl_sh = ctrl_dir.clone();
    let p_sh = principal.clone();
    let r_sh = round.clone();
    ctx.tool(Func::tool(
        json!({"name": "run_shell_pgid", "description": "run long command in pgid", "parameters": {"type": "object"}}),
        move |inp| {
            let prefix = ctrl_sh.join(format!("{p_sh}.r{r_sh}"));
            let cancel = inp.ctx.as_ref().map(|c| c.cancel.clone());
            async move {
                let sh_pid_file = format!("{}.sh_pid", prefix.display());
                let sleep_pid_file = format!("{}.sleep_pid", prefix.display());
                let mut cmd = std::process::Command::new("/bin/sh");
                cmd.args([
                    "-c",
                    "sleep 600 & echo $! > \"$2\"; echo $$ > \"$1\"; wait",
                    "sh",
                    &sh_pid_file,
                    &sleep_pid_file,
                ]);
                let marker = PathBuf::from(format!("{}.in_shell", prefix.display()));
                fs::write(&marker, format!("{}", std::process::id())).unwrap();
                match run_command_pgid(cmd, Duration::from_secs(600), cancel.as_ref())
                    .await
                    .map(|o| o.exit)
                {
                    Ok(ChildExit::Exited { code }) => Ok(Output::text(format!("exit={code}"))),
                    Ok(ChildExit::Signaled { signal }) => {
                        Err(format!("command signaled: {signal}"))
                    }
                    Ok(ChildExit::Cancelled) => Err("command cancelled".into()),
                    Ok(ChildExit::TimedOut) => Err("command timed out".into()),
                    Err(e) => Err(format!("spawn shell: {e}")),
                }
            }
        },
    ));

    let ctrl_rel = ctrl_dir.clone();
    let p_rel = principal.clone();
    let r_rel = round.clone();
    ctx.tool(Func::tool(
        json!({"name": "wait_for_release", "description": "wait for release file", "parameters": {"type": "object"}}),
        move |_inp| {
            let marker = ctrl_rel.join(format!("{p_rel}.r{r_rel}.in_tool"));
            let release = ctrl_rel.join(format!("{p_rel}.release"));
            async move {
                fs::write(&marker, format!("{}", std::process::id())).unwrap();
                let deadline = Instant::now() + Duration::from_secs(30);
                while !release.exists() {
                    if Instant::now() >= deadline {
                        return Err("timed out waiting for release".into());
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Ok(Output::text("released"))
            }
        },
    ));

    let queue = ctx.event_queue.get_or_insert_with(EventQueue::default).clone();
    queue.push(Event::new("external", json!({"source": "cli", "text": prompt})));
    queue.push(Event::new("shutdown", Value::Null));
    let run_res = ctx.run().await.map(|_| ());
    // Mirrors `imp/src/lib.rs`: a cleanly checkpointed pause exits 0 without fatal-exit escalation.
    match run_res {
        Err(ref err) if is_checkpointed_pause_error(&ctx, err) => {
            if let (Some(st), Some(sock)) = (wired.store.clone(), store_socket.as_ref()) {
                if !sock.exists() {
                    let probe = tokio::task::spawn_blocking(move || {
                        let t0 = Instant::now();
                        let res = st.head_seq();
                        (res, t0.elapsed().as_millis() as u64)
                    })
                    .await
                    .map_err(|e| format!("dead-store probe task failed: {e}"))?;
                    let (res, elapsed_ms) = probe;
                    let _ = fs::write(
                        ctrl_dir.join(format!("{}.dead_store_probe.json", std::process::id())),
                        serde_json::to_vec(&json!({
                            "failed_fast": res.is_err(),
                            "elapsed_ms": elapsed_ms,
                            "error": res.err(),
                        }))
                        .unwrap(),
                    );
                }
            }
            Ok(())
        }
        other => other.inspect_err(|err| {
            if let Some(ref r) = err_relay {
                r.notify_fatal_exit(err);
            }
        }),
    }
}

// ── E2E Behavioral Tests ────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn e2e_worker_sigterm_mid_tool_with_dead_store_checkpoints_and_rehydrates() {
    let root = short_tempdir("imp-ckpt-w-");
    let sock = root.path().join("store.sock");
    let db_path = root.path().join("store.db");
    let cfg_path = root.path().join("swarm.toml");
    let src_dir = root.path().join("src_repo");
    let bin_dir = root.path().join("bin");
    write_fake_git(
        &bin_dir,
        "#!/bin/sh\nprintf ' M src/lib.rs\\n?? src/dirty.rs\\n'\n",
    );
    write_pool_config(&cfg_path, &src_dir, "");
    let (wrapper, log_dir, ctrl_dir) =
        write_child_wrapper(root.path(), "worker_mid_tool", Some(&db_path), Some(&bin_dir));

    let daemon1 = StoreDaemon::start(&sock, &db_path, &cfg_path).await;
    let store1 = daemon1.connect(&db_path, &cfg_path);
    let (spawn1, _bridge1, _ctx1, disp1) = build_supervisor(
        store1.clone(),
        root.path(),
        wrapper.clone(),
        &cfg_path,
        Some(&sock),
        true,
    );

    put_task(&store1, "t1", "todo", &[], json!({}));
    let s1 = disp1.run_once().await.unwrap();
    assert_eq!(s1.dispatched.len(), 1);
    let w_id = s1.dispatched[0].worker_id.clone();
    assert_eq!(w_id, "worker-t1");

    let pid_str =
        wait_for_file(&ctrl_dir.join(format!("{w_id}.r1.in_tool")), Duration::from_secs(10)).await;
    let child_pid: u32 = pid_str.trim().parse().unwrap();

    // Capture R1 ledger state, then shut down supervisor 1 (leaving detached pool child alive)
    // AND kill the Store daemon BEFORE sending SIGTERM to the worker.
    let ledger1 = disp1.load_ledger().unwrap();
    let r1_slot = &ledger1.tasks["t1"].role_slots["worker#1"];
    let r1_trace = r1_slot.trace_id.clone().expect("r1 trace_id");
    let r1_ws_id = ledger1.tasks["t1"].last_workspace_id.clone().expect("r1 workspace_id");
    let r1_ws_path = ledger1.tasks["t1"].last_workspace_path.clone().expect("r1 workspace_path");

    spawn1.handle().shutdown_for_restart().await;
    assert!(
        impromptu_swarm::is_live_non_zombie_pid(child_pid),
        "detached pool child should still be running after supervisor shutdown_for_restart"
    );
    store1.cancel_reconnect();
    drop(disp1);
    drop(_bridge1);
    drop(_ctx1);
    drop(spawn1);
    drop(store1);
    daemon1.kill_now().await;

    // Send SIGTERM while the Store daemon is ALREADY dead; must NOT stall in 20.18s reconnect_from.
    assert_dead_store_sigterm_fast_exit(root.path(), &ctrl_dir, "worker", &w_id, child_pid).await;

    // Inspect the 0600 checkpoint sidecar.
    let spawn_state = root.path().join("spawn_state");
    let ckpt_path = checkpoint_path_for_principal(&spawn_state, &w_id).unwrap();
    assert!(
        ckpt_path.is_file(),
        "expected pause checkpoint at {}{}",
        ckpt_path.display(),
        read_child_stderr_hint(root.path(), &w_id)
    );
    let mode = fs::metadata(&ckpt_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "checkpoint must be mode 0600, got {mode:o}");
    assert_no_tmp_files(ckpt_path.parent().unwrap());

    let raw_ckpt = fs::read_to_string(&ckpt_path).unwrap();
    let api_key = secret_api_key();
    for secret in [api_key.as_str(), SECRET_ADMIN_TOK, SECRET_CLI_TOK, SECRET_NESTED_VAL] {
        assert!(
            !raw_ckpt.contains(secret),
            "checkpoint JSON leaked secret '{secret}': {raw_ckpt}"
        );
    }

    let ckpt = match load_matching_checkpoint(
        &ckpt_path,
        CheckpointExpectation {
            principal: &w_id,
            role: "worker",
            scope_id: "t1",
            trace_id: Some(&r1_trace),
        },
    ) {
        CheckpointLoad::Valid(c) => *c,
        other => panic!("expected valid checkpoint, got {other:?}"),
    };
    assert_eq!(ckpt.schema_version, PAUSE_CHECKPOINT_SCHEMA_VERSION);
    assert_eq!(ckpt.principal, w_id);
    assert_eq!(ckpt.role, "worker");
    assert_eq!(ckpt.scope_id, "t1");
    assert_eq!(ckpt.trace_id, r1_trace);
    assert_eq!(ckpt.workspace_id.as_deref(), Some(r1_ws_id.as_str()));
    assert_eq!(ckpt.cwd.as_deref(), Some(r1_ws_path.as_str()));
    assert_eq!(ckpt.pending_cl.as_deref(), Some("987654"));
    assert_eq!(ckpt.active_form.as_deref(), Some("Uploading draft change"));
    assert_eq!(
        ckpt.steps,
        vec!["[x] Edit src/lib.rs", "[~] Upload draft", "[ ] Verify"]
    );
    assert_eq!(ckpt.phase, InterruptedPhase::ToolCall);
    assert_eq!(ckpt.shutdown_reason, ShutdownReason::Sigterm);
    assert!(ckpt.created_at_ms > 0);
    assert_eq!(ckpt.interrupted_tools.len(), 1);
    assert_eq!(ckpt.interrupted_tools[0].name, "side_effect_upload");
    assert!(ckpt.interrupted_tools[0].args_summary.contains("src/lib.rs"));
    let dirty = ckpt.dirty_files.as_ref().expect("dirty_files captured");
    assert!(dirty.iter().any(|f| f.contains("src/lib.rs")), "{dirty:?}");
    assert!(dirty.iter().any(|f| f.contains("src/dirty.rs")), "{dirty:?}");

    // Inspect flushed tape directly on disk: valid JSONL, synthesized ToolResult persisted,
    // strict pairing + thought signatures preserved on reconstruction.
    let tape_path = PathBuf::from(ckpt.tape_path.as_deref().expect("tape_path in checkpoint"));
    let raw_lines = read_raw_tape_lines(&tape_path);
    let raw_tape_text = fs::read_to_string(&tape_path).unwrap();
    assert!(
        raw_tape_text.contains("call-upload-2") && raw_tape_text.contains("[preempted:"),
        "expected synthesized preempted ToolResult flushed to disk tape ({} lines)",
        raw_lines.len()
    );
    let branch = reconstruct_branch_from_path(&tape_path, None).expect("reconstruct tape");
    assert_valid_tool_pairing(&branch.state.messages);
    assert!(branch.state.messages.iter().any(|m| {
        m.signature.as_deref() == Some("sig-thought-step1")
            && m.calls.iter().any(|c| c.signature.as_deref() == Some("sig-call-1"))
    }));

    // Also verify `fold_branch_records` repairs a tape cut off right after the assistant ToolCall
    // (before any synthesized `trace.tool` or `turn.done` record), preserving signatures.
    // Place `abrupt.jsonl` beside `tape_path` so any content-addressed `blobs/` referenced by the
    // tape header/records resolve identically, then remove it before rehydration.
    let abrupt_tape = tape_path.parent().unwrap().join("abrupt.jsonl");
    let mut kept = String::new();
    for line in raw_tape_text.lines() {
        let v: Value = serde_json::from_str(line).unwrap();
        let rec_kind = v["kind"].as_str().or_else(|| v["record"]["kind"].as_str());
        if line.contains("[preempted:") || rec_kind == Some("turn.done") {
            break;
        }
        kept.push_str(line);
        kept.push('\n');
    }
    assert!(kept.contains("call-upload-2"), "abrupt slice should include call-upload-2: {kept}");
    fs::write(&abrupt_tape, &kept).unwrap();
    let abrupt_branch = reconstruct_branch_from_path(&abrupt_tape, None).expect("abrupt tape");
    let _ = fs::remove_file(&abrupt_tape);
    assert_valid_tool_pairing(&abrupt_branch.state.messages);
    assert!(abrupt_branch.state.messages.iter().any(|m| {
        m.signature.as_deref() == Some("sig-thought-step2")
            && m.calls.iter().any(|c| c.id == "call-upload-2" && c.signature.as_deref() == Some("sig-call-2"))
    }));
    assert!(abrupt_branch.state.messages.iter().any(|m| {
        m.results.iter().any(|r| r.id == "call-upload-2" && r.output.is_err())
    }));

    // Restart Store daemon on the same SQLite DB + brand-new supervisor 2.
    let daemon2 = StoreDaemon::start(&sock, &db_path, &cfg_path).await;
    let store2 = daemon2.connect(&db_path, &cfg_path);
    let (spawn2, _bridge2, _ctx2, disp2) =
        build_supervisor(store2.clone(), root.path(), wrapper, &cfg_path, Some(&sock), true);

    let s2 = disp2.run_once().await.unwrap();
    assert_eq!(s2.dispatched.len(), 1, "expected exact re-dispatch: {s2:?}");
    assert_eq!(s2.dispatched[0].worker_id, w_id, "must reuse exact same principal");
    assert!(s2.dispatched[0].resumed, "must resume from prior tape");
    assert!(!ckpt_path.exists(), "checkpoint must be cleared once consumed on spawn");

    let ledger2 = disp2.load_ledger().unwrap();
    let rec2 = &ledger2.tasks["t1"];
    let r2_slot = &rec2.role_slots["worker#1"];
    assert_eq!(r2_slot.attempt, 1, "must not reset/increment attempt");
    assert_eq!(r2_slot.round, 2);
    assert_eq!(r2_slot.consecutive_failures, 0);
    assert_eq!(rec2.consecutive_failures, 0);

    wait_until_stopped(&spawn2, &w_id).await;
    assert_eq!(
        task_status(&store2, "t1"),
        "in_review",
        "resumed worker should complete task to in_review{}",
        read_child_stderr_hint(root.path(), &w_id)
    );
    assert!(!ckpt_path.exists(), "clean completion must not leave a pause checkpoint");

    // Confirm R2 invocation received exact same tape, cwd, workspace_id, pending_cl, and brief.
    let r2_invs = read_json_logs(&log_dir, &format!("inv-{w_id}-r2-"));
    assert_eq!(r2_invs.len(), 1);
    let inv2 = &r2_invs[0];
    assert_eq!(inv2["resume"].as_str(), Some(tape_path.to_string_lossy().as_ref()));
    assert_eq!(inv2["cwd"].as_str(), Some(r1_ws_path.as_str()));
    assert_eq!(inv2["workspace_id"].as_str(), Some(r1_ws_id.as_str()));
    assert_eq!(inv2["pending_cl"].as_str(), Some("987654"));
    let prompt2 = inv2["prompt"].as_str().unwrap();
    assert!(prompt2.contains("Pause Checkpoint Rehydration"), "{prompt2}");
    assert!(prompt2.contains("side_effect_upload"), "{prompt2}");
    assert!(prompt2.contains("987654"), "{prompt2}");
    assert!(prompt2.contains("Uploading draft change"), "{prompt2}");
    assert!(prompt2.contains("[~] Upload draft"), "{prompt2}");
    assert!(prompt2.contains("src/dirty.rs"), "{prompt2}");
    assert!(prompt2.contains("Before re-running any interrupted side-effecting tool"), "{prompt2}");
    for secret in [api_key.as_str(), SECRET_ADMIN_TOK, SECRET_CLI_TOK, SECRET_NESTED_VAL] {
        assert!(!prompt2.contains(secret), "rehydration prompt leaked secret '{secret}'");
    }
    assert!(Path::new(&r1_ws_path).join("src/dirty.rs").is_file(), "workspace edits preserved");

    store2.cancel_reconnect();
    drop(disp2);
    drop(_bridge2);
    drop(_ctx2);
    drop(spawn2);
    drop(store2);
    daemon2.kill_now().await;
}

#[tokio::test]
async fn e2e_worker_sigterm_mid_streaming_model_call_checkpoints_and_rehydrates() {
    let root = short_tempdir("imp-ckpt-s-");
    let sock = root.path().join("store.sock");
    let db_path = root.path().join("store.db");
    let cfg_path = root.path().join("swarm.toml");
    let src_dir = root.path().join("src_repo");
    write_pool_config(&cfg_path, &src_dir, "");
    let (wrapper, log_dir, ctrl_dir) =
        write_child_wrapper(root.path(), "worker_mid_stream", Some(&db_path), None);

    let daemon = StoreDaemon::start(&sock, &db_path, &cfg_path).await;
    let store = daemon.connect(&db_path, &cfg_path);
    let (spawn, _bridge, _ctx, disp) =
        build_supervisor(store.clone(), root.path(), wrapper, &cfg_path, Some(&sock), true);

    put_task(&store, "ts", "todo", &[], json!({}));
    let s1 = disp.run_once().await.unwrap();
    let w_id = s1.dispatched[0].worker_id.clone();
    let pid: u32 = wait_for_file(&ctrl_dir.join(format!("{w_id}.r1.in_stream")), Duration::from_secs(10))
        .await
        .trim()
        .parse()
        .unwrap();

    kill(Pid::from_raw(pid as i32), Signal::SIGTERM).unwrap();
    wait_until_stopped(&spawn, &w_id).await;

    let ckpt_path = checkpoint_path_for_principal(&root.path().join("spawn_state"), &w_id).unwrap();
    assert!(ckpt_path.is_file(), "{}", read_child_stderr_hint(root.path(), &w_id));
    let ckpt: PauseCheckpoint =
        serde_json::from_str(&fs::read_to_string(&ckpt_path).unwrap()).unwrap();
    assert_eq!(ckpt.phase, InterruptedPhase::ModelCall);
    assert!(ckpt.interrupted_tools.is_empty());
    assert_eq!(ckpt.shutdown_reason, ShutdownReason::Sigterm);

    // Same live supervisor (verifies clean exit code 0 from `is_checkpointed_pause_error` resumes!).
    let s2 = disp.run_once().await.unwrap();
    assert_eq!(s2.dispatched.len(), 1);
    assert_eq!(s2.dispatched[0].worker_id, w_id);
    assert!(s2.dispatched[0].resumed);
    wait_until_stopped(&spawn, &w_id).await;
    assert_eq!(
        task_status(&store, "ts"),
        "in_review",
        "{}",
        read_child_stderr_hint(root.path(), &w_id)
    );
    let r2_invs = read_json_logs(&log_dir, &format!("inv-{w_id}-r2-"));
    assert!(r2_invs[0]["prompt"].as_str().unwrap().contains("mid-model-response"));
    assert!(!ckpt_path.exists());

    store.cancel_reconnect();
    drop(disp);
    drop(_bridge);
    drop(_ctx);
    drop(spawn);
    drop(store);
    daemon.kill_now().await;
}

#[tokio::test]
async fn e2e_reviewer_sigterm_mid_review_rehydrates_same_tape_and_approves() {
    let root = short_tempdir("imp-ckpt-r-");
    let sock = root.path().join("store.sock");
    let db_path = root.path().join("store.db");
    let cfg_path = root.path().join("swarm.toml");
    let src_dir = root.path().join("src_repo");
    let ws_dir = root.path().join("task_ws");
    fs::create_dir_all(&ws_dir).unwrap();
    write_pool_config(&cfg_path, &src_dir, "");
    let (wrapper, log_dir, ctrl_dir) =
        write_child_wrapper(root.path(), "reviewer_mid_review", Some(&db_path), None);

    let daemon1 = StoreDaemon::start(&sock, &db_path, &cfg_path).await;
    let store1 = daemon1.connect(&db_path, &cfg_path);
    let (spawn1, _bridge1, _ctx1, disp1) = build_supervisor(
        store1.clone(),
        root.path(),
        wrapper.clone(),
        &cfg_path,
        Some(&sock),
        false,
    );

    put_task(
        &store1,
        "tr1",
        "in_review",
        &[],
        json!({
            "dispatched_worker": "worker-tr1",
            "workspace_id": "ws-tr1",
            "workspace_path": ws_dir.to_string_lossy(),
            "pending_cl": "555111",
        }),
    );
    let s1 = disp1.run_once().await.unwrap();
    assert_eq!(s1.role_dispatched.len(), 1);
    let rev_id = s1.role_dispatched[0].principal.clone();
    assert_eq!(rev_id, "reviewer-tr1");

    let pid: u32 = wait_for_file(&ctrl_dir.join(format!("{rev_id}.r1.in_tool")), Duration::from_secs(10))
        .await
        .trim()
        .parse()
        .unwrap();

    spawn1.handle().shutdown_for_restart().await;
    store1.cancel_reconnect();
    drop(disp1);
    drop(_bridge1);
    drop(_ctx1);
    drop(spawn1);
    drop(store1);
    daemon1.kill_now().await;

    assert_dead_store_sigterm_fast_exit(root.path(), &ctrl_dir, "reviewer", &rev_id, pid).await;

    let ckpt_path =
        checkpoint_path_for_principal(&root.path().join("spawn_state"), &rev_id).unwrap();
    assert!(ckpt_path.is_file(), "{}", read_child_stderr_hint(root.path(), &rev_id));
    let ckpt: PauseCheckpoint =
        serde_json::from_str(&fs::read_to_string(&ckpt_path).unwrap()).unwrap();
    assert_eq!(ckpt.role, "reviewer");
    assert_eq!(ckpt.scope_id, "tr1");
    assert_eq!(ckpt.pending_cl.as_deref(), Some("555111"));
    let r1_tape = ckpt.tape_path.clone().expect("reviewer tape_path");

    let daemon2 = StoreDaemon::start(&sock, &db_path, &cfg_path).await;
    let store2 = daemon2.connect(&db_path, &cfg_path);
    let (spawn2, _bridge2, _ctx2, disp2) =
        build_supervisor(store2.clone(), root.path(), wrapper, &cfg_path, Some(&sock), false);

    let s2 = disp2.run_once().await.unwrap();
    assert_eq!(s2.role_dispatched.len(), 1, "{s2:?}");
    assert_eq!(s2.role_dispatched[0].principal, rev_id);
    assert_eq!(s2.role_dispatched[0].attempt, 1);
    assert_eq!(s2.role_dispatched[0].round, 2);
    assert!(s2.role_dispatched[0].resumed);
    assert!(!ckpt_path.exists(), "reviewer checkpoint cleared once consumed");

    let ledger2 = disp2.load_ledger().unwrap();
    assert_eq!(ledger2.tasks["tr1"].role_slots["reviewer#1"].consecutive_failures, 0);

    wait_until_stopped(&spawn2, &rev_id).await;
    assert_eq!(
        task_status(&store2, "tr1"),
        "approved",
        "resumed reviewer should approve task{}",
        read_child_stderr_hint(root.path(), &rev_id)
    );
    // Confirm diff was only read ONCE (during R1), not re-read in R2.
    let diff_reads = fs::read_to_string(ctrl_dir.join(format!("{rev_id}.diff_reads"))).unwrap();
    assert_eq!(diff_reads.trim(), "1");
    let r2_invs = read_json_logs(&log_dir, &format!("inv-{rev_id}-r2-"));
    assert_eq!(r2_invs[0]["resume"].as_str(), Some(r1_tape.as_str()));
    assert_eq!(r2_invs[0]["cwd"].as_str(), Some(ws_dir.to_string_lossy().as_ref()));
    assert!(r2_invs[0]["prompt"].as_str().unwrap().contains("Pause Checkpoint Rehydration"));

    store2.cancel_reconnect();
    drop(disp2);
    drop(_bridge2);
    drop(_ctx2);
    drop(spawn2);
    drop(store2);
    daemon2.kill_now().await;
}

#[tokio::test]
async fn e2e_scoped_custom_role_task_and_thread_checkpoint_rehydration() {
    let root = short_tempdir("imp-ckpt-c-");
    let cfg_path = root.path().join("swarm.toml");
    let src_dir = root.path().join("src_repo");
    write_pool_config(
        &cfg_path,
        &src_dir,
        r#"
[swarm.pools.prover]
lifecycle = "scoped"
scope = "task"
binding = "role"
max_concurrent = 2
workspace_mode = "none"

[swarm.pools.scribe]
lifecycle = "scoped"
scope = "thread"
binding = "role"
max_concurrent = 2
workspace_mode = "none"
"#,
    );
    let (wrapper, log_dir, ctrl_dir) =
        write_child_wrapper(root.path(), "role_mid_tool", None, None);
    let store = open_mem_store(Some(&cfg_path));
    let (spawn, _bridge, _ctx, disp) =
        build_supervisor(store.clone(), root.path(), wrapper, &cfg_path, None, false);

    // Task-scoped custom role woken strictly via `wake` event (no persistent `role:prover` tag).
    put_task(&store, "tk-1", "in_progress", &[], json!({ "owner": "lead" }));
    store
        .emit_event(&Caller::new("lead"), "wake", "role:prover", Some(json!({ "task_id": "tk-1" })))
        .unwrap();
    // Thread-scoped custom role woken via `wake` event.
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some("post-77".into()),
                tags: vec!["post".into()],
                body: json!({ "title": "Thread 77" }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .emit_event(
            &Caller::new("lead"),
            "wake",
            "role:scribe",
            Some(json!({ "thread_id": "post-77" })),
        )
        .unwrap();

    let s1 = disp.run_once().await.unwrap();
    let p_id = s1
        .role_dispatched
        .iter()
        .find(|d| d.role == "prover")
        .expect("prover dispatched")
        .principal
        .clone();
    let sc_id = s1
        .role_dispatched
        .iter()
        .find(|d| d.role == "scribe")
        .expect("scribe dispatched")
        .principal
        .clone();

    for id in [&p_id, &sc_id] {
        let pid: u32 = wait_for_file(&ctrl_dir.join(format!("{id}.r1.in_tool")), Duration::from_secs(10))
            .await
            .trim()
            .parse()
            .unwrap();
        kill(Pid::from_raw(pid as i32), Signal::SIGTERM).unwrap();
        wait_until_stopped(&spawn, id).await;
        let cp = checkpoint_path_for_principal(&root.path().join("spawn_state"), id).unwrap();
        assert!(cp.is_file(), "expected checkpoint for {id}");
    }

    let s2 = disp.run_once().await.unwrap();
    for (role, id) in [("prover", &p_id), ("scribe", &sc_id)] {
        let d = s2
            .role_dispatched
            .iter()
            .find(|d| d.role == role)
            .unwrap_or_else(|| panic!("{role} should re-dispatch on checkpoint: {s2:?}"));
        assert_eq!(&d.principal, id);
        assert_eq!(d.attempt, 1);
        assert_eq!(d.round, 2);
        assert!(d.resumed);
        wait_until_stopped(&spawn, id).await;
        assert!(ctrl_dir.join(format!("{id}.role_done")).is_file());
        let cp = checkpoint_path_for_principal(&root.path().join("spawn_state"), id).unwrap();
        assert!(!cp.exists());
        let invs = read_json_logs(&log_dir, &format!("inv-{id}-r2-"));
        assert!(invs[0]["prompt"].as_str().unwrap().contains("audit-step"));
    }
}

#[tokio::test]
async fn e2e_explicit_agent_stop_never_auto_resumes_and_clears_checkpoint() {
    let root = short_tempdir("imp-ckpt-stop-");
    let cfg_path = root.path().join("swarm.toml");
    let src_dir = root.path().join("src_repo");
    write_pool_config(&cfg_path, &src_dir, "");
    let (wrapper, _log_dir, ctrl_dir) =
        write_child_wrapper(root.path(), "worker_no_progress", None, None);
    let store = open_mem_store(Some(&cfg_path));
    let (spawn, _bridge, _ctx, disp) =
        build_supervisor(store.clone(), root.path(), wrapper.clone(), &cfg_path, None, true);

    put_task(&store, "t-stop", "todo", &[], json!({}));
    let s1 = disp.run_once().await.unwrap();
    let w_id = s1.dispatched[0].worker_id.clone();
    let _ = wait_for_file(&ctrl_dir.join(format!("{w_id}.r1.in_tool")), Duration::from_secs(10)).await;
    let r1_trace = disp.load_ledger().unwrap().tasks["t-stop"].role_slots["worker#1"]
        .trace_id
        .clone()
        .unwrap();

    spawn
        .handle()
        .tool_stop(AgentStopArgs {
            principal: w_id.clone(),
            delete: Some(false),
            reason: Some("operator_stop".into()),
        })
        .await
        .unwrap();
    wait_until_stopped(&spawn, &w_id).await;

    let spawn_state = root.path().join("spawn_state");
    let ckpt_path = checkpoint_path_for_principal(&spawn_state, &w_id).unwrap();
    assert!(!ckpt_path.exists(), "agent_stop must remove any checkpoint written during SIGTERM");

    // Even if a matching checkpoint is planted afterwards AND the supervisor restarts,
    // `META_MANUALLY_STOPPED` must prevent resuming the explicitly stopped principal.
    let planted = PauseCheckpoint {
        schema_version: PAUSE_CHECKPOINT_SCHEMA_VERSION,
        principal: w_id.clone(),
        role: "worker".into(),
        scope_id: "t-stop".into(),
        trace_id: r1_trace,
        shutdown_reason: ShutdownReason::Sigterm,
        created_at_ms: 999,
        ..Default::default()
    };
    write_checkpoint_atomic(&ckpt_path, &planted).unwrap();

    let (spawn2, _bridge2, _ctx2, disp2) =
        build_supervisor(store.clone(), root.path(), wrapper, &cfg_path, None, true);
    let s2 = disp2.run_once().await.unwrap();
    assert!(!ckpt_path.exists(), "planted checkpoint for manually stopped agent must be deleted");
    assert!(
        !s2.dispatched.iter().any(|d| d.worker_id == w_id || d.resumed),
        "explicitly stopped agent must never be auto-resumed: {s2:?}"
    );
    spawn2.handle().shutdown_all().await;
}

#[tokio::test]
async fn e2e_terminal_tasks_clear_checkpoint_and_gc_preserves_pending_checkpoint_workspace() {
    let root = short_tempdir("imp-ckpt-gc-");
    let cfg_path = root.path().join("swarm.toml");
    let src_dir = root.path().join("src_repo");
    write_pool_config(&cfg_path, &src_dir, "");
    let (wrapper, _log_dir, _ctrl_dir) =
        write_child_wrapper(root.path(), "worker_no_progress", None, None);
    let store = open_mem_store(Some(&cfg_path));
    let (spawn, _bridge, mut ctx, _disp) =
        build_supervisor(store.clone(), root.path(), wrapper, &cfg_path, None, false);

    let gc_calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let gc_rec = Arc::clone(&gc_calls);
    ctx.tool(
        Func::tool(
            json!({"name": "workspace_gc", "description": "gc", "parameters": {"type": "object"}}),
            move |inp| {
                let gc_rec = Arc::clone(&gc_rec);
                async move {
                    let id = inp.event.payload["id"].as_str().unwrap_or("").to_string();
                    gc_rec.lock().unwrap().push(id.clone());
                    Ok(Output::text(json!({"removed": [id], "skipped_dirty": []}).to_string()))
                }
            },
        )
        .with_door(DoorClass::OneWay),
    );
    spawn.handle().sync_context(&ctx);

    let mut td_cfg = TaskDispatchConfig::from_config_path(Some(&cfg_path)).unwrap();
    // Set `worker.max_concurrent = 1` and hold a live worker so `t-pending` stays pending_resume
    // while `gc_stale_workspaces` runs.
    td_cfg.dev_workspace = None;
    td_cfg.pools.get_mut("worker").unwrap().max_concurrent = Some(1);
    td_cfg.pools.get_mut("worker").unwrap().workspace_mode = Some(impromptu_swarm::WorkspaceMode::None);
    td_cfg.pools.get_mut("worker").unwrap().workspace = None;
    let disp = TaskDispatcher::new(store.clone(), spawn.handle(), td_cfg).unwrap();

    let spawn_state = root.path().join("spawn_state");
    let plant = |principal: &str, scope_id: &str, trace_id: &str, ws_id: &str| -> (PathBuf, PathBuf) {
        let tape = spawn_state
            .join(principal)
            .join("impromptu/trajectories/2026-12-20")
            .join(format!("{principal}.jsonl"));
        fs::create_dir_all(tape.parent().unwrap()).unwrap();
        fs::write(&tape, "{\"kind\":\"header\"}\n").unwrap();
        let cp = checkpoint_path_for_principal(&spawn_state, principal).unwrap();
        write_checkpoint_atomic(
            &cp,
            &PauseCheckpoint {
                schema_version: PAUSE_CHECKPOINT_SCHEMA_VERSION,
                principal: principal.into(),
                role: "worker".into(),
                scope_id: scope_id.into(),
                trace_id: trace_id.into(),
                tape_path: Some(tape.to_string_lossy().into_owned()),
                workspace_id: Some(ws_id.into()),
                shutdown_reason: ShutdownReason::ServiceStop,
                created_at_ms: 100,
                ..Default::default()
            },
        )
        .unwrap();
        (cp, tape)
    };

    let mut ledger = DispatchLedger::default();
    let mut terminal_ckpts = Vec::new();
    for st in ["done", "approved", "cancelled", "blocked"] {
        let tid = format!("t-{st}");
        let wid = format!("worker-{tid}");
        let ws_id = format!("ws-{tid}");
        put_task(&store, &tid, st, &[], json!({}));
        let (cp, tape) = plant(&wid, &tid, &format!("tr-{st}"), &ws_id);
        terminal_ckpts.push((st, cp));
        let mut slots = BTreeMap::new();
        slots.insert(
            "worker#1".into(),
            RoleSlotState {
                role: "worker".into(),
                seat: 1,
                binding: PoolBinding::TaskClaim,
                lifecycle: RoleLifecycle::Scoped,
                principal: wid,
                attempt: 1,
                round: 1,
                active: true,
                trace_id: Some(format!("tr-{st}")),
                tape_path: Some(tape.to_string_lossy().into_owned()),
                ..Default::default()
            },
        );
        ledger.tasks.insert(
            tid,
            TaskDispatchRecord {
                dispatch_attempts: 1,
                last_workspace_id: Some(ws_id.clone()),
                prior_workspace_ids: vec![ws_id],
                role_slots: slots,
                ..Default::default()
            },
        );
    }

    // Active `t-hold` consumes the single worker slot; `t-pending` has a pending resumable
    // checkpoint referencing `ws-ckpt-keep` (in `prior_workspace_ids`, distinct from
    // `last_workspace_id = ws-other`) plus a truly superseded `ws-old-drop`.
    let (pending_cp, pending_tape) =
        plant("worker-t-pending", "t-pending", "tr-pending", "ws-ckpt-keep");
    put_task(
        &store,
        "t-pending",
        "in_progress",
        &[],
        json!({ "priority": 5, "dispatched_worker": "worker-t-pending", "auto_dispatched": true }),
    );
    let mut pending_slots = BTreeMap::new();
    pending_slots.insert(
        "worker#1".into(),
        RoleSlotState {
            role: "worker".into(),
            seat: 1,
            binding: PoolBinding::TaskClaim,
            lifecycle: RoleLifecycle::Scoped,
            principal: "worker-t-pending".into(),
            attempt: 1,
            round: 1,
            active: false,
            resumable: true,
            pending_resume: true,
            last_outcome: Some(RunOutcome::Interrupted),
            trace_id: Some("tr-pending".into()),
            tape_path: Some(pending_tape.to_string_lossy().into_owned()),
            ..Default::default()
        },
    );
    ledger.tasks.insert(
        "t-pending".into(),
        TaskDispatchRecord {
            dispatch_attempts: 2,
            last_workspace_id: Some("ws-other".into()),
            prior_workspace_ids: vec!["ws-ckpt-keep".into(), "ws-old-drop".into()],
            role_slots: pending_slots,
            ..Default::default()
        },
    );

    // Put a higher-priority todo task so it occupies `max_concurrent = 1` during the sweep.
    put_task(&store, "t-hold", "todo", &[], json!({ "priority": 0 }));

    let ledger_id = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some(ledger_id),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ledger).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    let rep = disp.run_once().await.unwrap();
    for (st, cp) in &terminal_ckpts {
        assert!(!cp.exists(), "terminal status '{st}' must clear checkpoint");
    }
    assert!(
        !rep.dispatched.iter().any(|d| d.task_id.starts_with("t-done")
            || d.task_id.starts_with("t-approved")
            || d.task_id.starts_with("t-cancelled")
            || d.task_id.starts_with("t-blocked")),
        "terminal tasks must not be dispatched: {rep:?}"
    );
    assert!(pending_cp.exists(), "deferred pending-resume checkpoint must remain intact");

    let removed = gc_calls.lock().unwrap().clone();
    assert!(removed.contains(&"ws-t-done".to_string()), "{removed:?}");
    assert!(removed.contains(&"ws-t-cancelled".to_string()), "{removed:?}");
    assert!(removed.contains(&"ws-old-drop".to_string()), "{removed:?}");
    assert!(
        !removed.contains(&"ws-ckpt-keep".to_string()),
        "gc_stale_workspaces must preserve workspace referenced by pending checkpoint: {removed:?}"
    );

    // Now cancel `t-pending`: both its checkpoint and `ws-ckpt-keep` must be cleaned.
    set_task_status(&store, "lead", "t-pending", "cancelled");
    let _ = disp.run_once().await.unwrap();
    assert!(!pending_cp.exists(), "cancelled task checkpoint must be cleaned");
    let removed2 = gc_calls.lock().unwrap().clone();
    assert!(
        removed2.contains(&"ws-ckpt-keep".to_string()),
        "cancelled task workspace must be GC'd: {removed2:?}"
    );

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn e2e_corrupt_mismatched_and_crash_checkpoints_fail_closed() {
    let root = short_tempdir("imp-ckpt-bad-");
    let cfg_path = root.path().join("swarm.toml");
    let src_dir = root.path().join("src_repo");
    write_pool_config(&cfg_path, &src_dir, "");

    // 1. Unit-level fail-closed validation matrix.
    let cp = root.path().join("ckpt.json");
    let expect = CheckpointExpectation {
        principal: "worker-a",
        role: "worker",
        scope_id: "task-a",
        trace_id: Some("trace-1"),
    };
    assert_eq!(load_matching_checkpoint(&cp, expect), CheckpointLoad::Missing);

    fs::write(&cp, "").unwrap();
    assert!(matches!(load_matching_checkpoint(&cp, expect), CheckpointLoad::Invalid(_)));

    fs::write(&cp, "{not valid json").unwrap();
    assert!(matches!(load_matching_checkpoint(&cp, expect), CheckpointLoad::Invalid(_)));

    let valid = PauseCheckpoint {
        schema_version: PAUSE_CHECKPOINT_SCHEMA_VERSION,
        principal: "worker-a".into(),
        role: "worker".into(),
        scope_id: "task-a".into(),
        trace_id: "trace-1".into(),
        active_form: Some("OTHER_TASK_SECRET_CONTEXT".into()),
        shutdown_reason: ShutdownReason::SupervisorLeaseExpired,
        created_at_ms: 42,
        ..Default::default()
    };
    for bad in [
        PauseCheckpoint { schema_version: 99, ..valid.clone() },
        PauseCheckpoint { principal: "worker-b".into(), ..valid.clone() },
        PauseCheckpoint { role: "reviewer".into(), ..valid.clone() },
        PauseCheckpoint { scope_id: "task-other".into(), ..valid.clone() },
        PauseCheckpoint { trace_id: "trace-stale".into(), ..valid.clone() },
        PauseCheckpoint { trace_id: String::new(), ..valid.clone() },
    ] {
        write_checkpoint_atomic(&cp, &bad).unwrap();
        assert!(
            matches!(load_matching_checkpoint(&cp, expect), CheckpointLoad::Invalid(_)),
            "expected Invalid for {bad:?}"
        );
    }

    // Symlink checkpoint must be rejected fail-closed.
    let target = root.path().join("real.json");
    write_checkpoint_atomic(&target, &valid).unwrap();
    let link = root.path().join("link.json");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(matches!(load_matching_checkpoint(&link, expect), CheckpointLoad::Invalid(_)));

    // 2. Dispatcher discards corrupt JSON and cross-task mismatched checkpoint on reviewer slot
    //    without resuming or leaking the other task's context.
    let (wrapper, log_dir, _ctrl_dir) =
        write_child_wrapper(root.path(), "crash_with_planted_ckpt", None, None);
    let store = open_mem_store(Some(&cfg_path));
    let (spawn, _bridge, _ctx, disp) =
        build_supervisor(store.clone(), root.path(), wrapper, &cfg_path, None, true);

    let spawn_state = root.path().join("spawn_state");
    for (tid, payload) in [
        ("t-corrupt", "{truncated".to_string()),
        (
            "t-mismatch",
            serde_json::to_string(&PauseCheckpoint {
                principal: "reviewer-t-mismatch".into(),
                role: "reviewer".into(),
                scope_id: "task-OTHER".into(),
                trace_id: "tr-t-mismatch".into(),
                ..valid.clone()
            })
            .unwrap(),
        ),
    ] {
        put_task(&store, tid, "in_review", &[], json!({ "dispatched_worker": "w-x" }));
        let rid = format!("reviewer-{tid}");
        let tape = spawn_state
            .join(&rid)
            .join("impromptu/trajectories/2026-12-20")
            .join(format!("{rid}.jsonl"));
        fs::create_dir_all(tape.parent().unwrap()).unwrap();
        fs::write(&tape, "{\"kind\":\"header\"}\n").unwrap();
        let path = checkpoint_path_for_principal(&spawn_state, &rid).unwrap();
        fs::write(&path, payload).unwrap();
    }
    let mut ledger = DispatchLedger::default();
    for tid in ["t-corrupt", "t-mismatch"] {
        let rid = format!("reviewer-{tid}");
        let mut slots = BTreeMap::new();
        slots.insert(
            "reviewer#1".into(),
            RoleSlotState {
                role: "reviewer".into(),
                seat: 1,
                binding: PoolBinding::TaskReview,
                lifecycle: RoleLifecycle::Scoped,
                principal: rid,
                attempt: 1,
                round: 1,
                active: true,
                trace_id: Some(format!("tr-{tid}")),
                ..Default::default()
            },
        );
        ledger.tasks.insert(tid.into(), TaskDispatchRecord { role_slots: slots, ..Default::default() });
    }
    let ledger_id = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some(ledger_id),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ledger).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    // Also test a real worker crashing with exit code 1 after planting a valid-looking checkpoint.
    put_task(&store, "t-crash", "todo", &[], json!({}));
    let s1 = disp.run_once().await.unwrap();
    for tid in ["t-corrupt", "t-mismatch"] {
        let rid = format!("reviewer-{tid}");
        let path = checkpoint_path_for_principal(&spawn_state, &rid).unwrap();
        assert!(!path.exists(), "invalid checkpoint for {rid} must be removed");
    }
    assert!(
        !s1.role_dispatched.iter().any(|d| d.resumed),
        "corrupt/mismatched reviewer checkpoints must never resume: {s1:?}"
    );
    for d in &s1.role_dispatched {
        wait_until_stopped(&spawn, &d.principal).await;
        for inv in read_json_logs(&log_dir, &format!("inv-{}-", d.principal)) {
            assert!(
                !inv["prompt"].as_str().unwrap_or("").contains("OTHER_TASK_SECRET_CONTEXT"),
                "must never leak another task's checkpoint into prompt"
            );
        }
    }

    let crash_w = s1.dispatched[0].worker_id.clone();
    wait_until_stopped(&spawn, &crash_w).await;
    let crash_cp = checkpoint_path_for_principal(&spawn_state, &crash_w).unwrap();
    assert!(crash_cp.exists(), "fixture should have planted checkpoint before exiting 1");

    let s2 = disp.run_once().await.unwrap();
    assert!(!crash_cp.exists(), "crash exit (code 1) must discard planted checkpoint");
    assert!(
        !s2.dispatched.iter().any(|d| d.worker_id == crash_w || d.resumed),
        "crash exit must not be treated as a clean pause resume: {s2:?}"
    );
    assert_eq!(disp.load_ledger().unwrap().tasks["t-crash"].consecutive_failures, 1);

    spawn.handle().shutdown_all().await;
}

#[tokio::test]
async fn e2e_repeated_non_progressing_sigterms_are_capped() {
    let root = short_tempdir("imp-ckpt-cap-");
    let cfg_path = root.path().join("swarm.toml");
    let src_dir = root.path().join("src_repo");
    write_pool_config(&cfg_path, &src_dir, "");
    let (wrapper, _log_dir, ctrl_dir) =
        write_child_wrapper(root.path(), "worker_no_progress", None, None);
    let store = open_mem_store(Some(&cfg_path));
    let (spawn, _bridge, _ctx, disp) =
        build_supervisor(store.clone(), root.path(), wrapper, &cfg_path, None, true);

    put_task(&store, "t-cap", "todo", &[], json!({}));
    let s1 = disp.run_once().await.unwrap();
    let w_id = s1.dispatched[0].worker_id.clone();
    let spawn_state = root.path().join("spawn_state");
    let ckpt_path = checkpoint_path_for_principal(&spawn_state, &w_id).unwrap();

    // Rounds 1..=MAX_CONSECUTIVE_CHECKPOINT_RESUMES each get SIGTERM'd with zero forward progress
    // and must resume on the same principal/attempt without incrementing `consecutive_failures`.
    for round in 1..=MAX_CONSECUTIVE_CHECKPOINT_RESUMES {
        let pid: u32 =
            wait_for_file(&ctrl_dir.join(format!("{w_id}.r{round}.in_tool")), Duration::from_secs(10))
                .await
                .trim()
                .parse()
                .unwrap();
        kill(Pid::from_raw(pid as i32), Signal::SIGTERM).unwrap();
        wait_until_stopped(&spawn, &w_id).await;
        assert!(ckpt_path.is_file(), "round {round} should write checkpoint");

        let rep = disp.run_once().await.unwrap();
        assert_eq!(rep.dispatched.len(), 1, "round {round} should resume: {rep:?}");
        assert_eq!(rep.dispatched[0].worker_id, w_id);
        assert!(rep.dispatched[0].resumed);
        let ledger = disp.load_ledger().unwrap();
        let rec = &ledger.tasks["t-cap"];
        assert_eq!(rec.consecutive_failures, 0);
        assert_eq!(rec.role_slots["worker#1"].attempt, 1);
        assert_eq!(rec.role_slots["worker#1"].consecutive_checkpoint_resumes, round);
    }

    // One more non-progressing SIGTERM exceeds the cap -> Exhausted (not resumed, failure charged).
    let final_round = MAX_CONSECUTIVE_CHECKPOINT_RESUMES + 1;
    let pid: u32 = wait_for_file(
        &ctrl_dir.join(format!("{w_id}.r{final_round}.in_tool")),
        Duration::from_secs(10),
    )
    .await
    .trim()
    .parse()
    .unwrap();
    kill(Pid::from_raw(pid as i32), Signal::SIGTERM).unwrap();
    wait_until_stopped(&spawn, &w_id).await;

    let rep = disp.run_once().await.unwrap();
    assert!(!ckpt_path.exists(), "exhausted checkpoint must be deleted");
    assert!(
        !rep.dispatched.iter().any(|d| d.worker_id == w_id || d.resumed),
        "must stop resuming after exceeding MAX_CONSECUTIVE_CHECKPOINT_RESUMES: {rep:?}"
    );
    let ledger = disp.load_ledger().unwrap();
    let rec = &ledger.tasks["t-cap"];
    assert_eq!(rec.consecutive_failures, 1);
    assert!(
        rec.runs.iter().any(|r| {
            r.principal == w_id
                && r.outcome == RunOutcome::Failed
                && r.summary.as_deref().is_some_and(|s| s.contains("pause-checkpoint resumes"))
        }),
        "expected exhaustion summary in runs: {:?}",
        rec.runs
    );

    spawn.handle().shutdown_all().await;
}

#[test]
fn checkpoint_schema_rollback_redaction_progress_and_dirty_scan_timeout() {
    // 1. `serde(default)` + `skip_serializing_if` rollback safety & Step 2 ShutdownReason variants.
    let slot_json = serde_json::to_value(RoleSlotState::default()).unwrap();
    assert!(
        slot_json.get("consecutive_checkpoint_resumes").is_none(),
        "zero consecutive_checkpoint_resumes must be omitted for rollback safety"
    );
    let min_ckpt = PauseCheckpoint {
        schema_version: PAUSE_CHECKPOINT_SCHEMA_VERSION,
        principal: "w".into(),
        role: "worker".into(),
        scope_id: "t".into(),
        trace_id: "tr".into(),
        shutdown_reason: ShutdownReason::ServiceStop,
        created_at_ms: 1,
        ..Default::default()
    };
    let min_val = serde_json::to_value(&min_ckpt).unwrap();
    for omitted in [
        "scope_kind",
        "session_id",
        "tape_path",
        "cwd",
        "workspace_id",
        "pending_cl",
        "active_form",
        "steps",
        "interrupted_tools",
        "dirty_files",
        "dirty_files_truncated",
        "phase",
    ] {
        assert!(min_val.get(omitted).is_none(), "expected empty field '{omitted}' omitted");
    }
    for reason in [
        ShutdownReason::Sigterm,
        ShutdownReason::Cancelled,
        ShutdownReason::GracefulShutdown,
        ShutdownReason::ServiceStop,
        ShutdownReason::SupervisorLeaseExpired,
    ] {
        let s = serde_json::to_string(&reason).unwrap();
        let back: ShutdownReason = serde_json::from_str(&s).unwrap();
        assert_eq!(back, reason);
        assert_eq!(ShutdownReason::from_reason_str(reason.as_str()), Some(reason));
    }

    // 2. Forward progress predicate.
    assert!(!PauseCheckpoint::default().made_forward_progress());
    assert!(!PauseCheckpoint { completed_steps_in_run: 1, ..Default::default() }.made_forward_progress());
    assert!(PauseCheckpoint { completed_steps_in_run: 2, ..Default::default() }.made_forward_progress());
    assert!(PauseCheckpoint { completed_tool_calls_in_run: 1, ..Default::default() }.made_forward_progress());

    // 3. Secret redaction + bounding in `summarize_tool_args` and `format_rehydration_brief`.
    let api_key = secret_api_key();
    let huge = "x".repeat(2_000);
    let summary = summarize_tool_args(&json!({
        "api_key": api_key,
        "admin_token": SECRET_ADMIN_TOK,
        "custom_secret": { "inner": SECRET_NESTED_VAL },
        "command": format!("deploy --token {SECRET_CLI_TOK} --password=pw-leak-123"),
        "content": huge,
        "path": "src/main.rs",
    }));
    assert!(summary.chars().count() <= 260, "summary not bounded: len={}", summary.len());
    for secret in [
        api_key.as_str(),
        SECRET_ADMIN_TOK,
        SECRET_NESTED_VAL,
        SECRET_CLI_TOK,
        "pw-leak-123",
    ] {
        assert!(!summary.contains(secret), "summary leaked '{secret}': {summary}");
    }
    let brief = format_rehydration_brief(&PauseCheckpoint {
        interrupted_tools: vec![InterruptedToolCall {
            id: "c1".into(),
            name: "bash".into(),
            args_summary: summary,
        }],
        ..min_ckpt
    });
    assert!(brief.contains("bash") && brief.contains("Before re-running"));

    // 4. Slow VCS dirty-file scan degrades to `(None, false)` within timeout without blocking.
    let tmp = short_tempdir("imp-ckpt-dt-");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    let bin = tmp.path().join("bin");
    write_fake_git(&bin, "#!/bin/sh\nsleep 15\n");
    let out_file = tmp.path().join("out.json");
    let cur_path = std::env::var("PATH").unwrap_or_default();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "pool_child_harness_entrypoint", "--nocapture"])
        .env("IMP_TEST_POOL_CHILD", "1")
        .env("IMP_TEST_SCENARIO", "dirty_timeout_probe")
        .env("IMP_TEST_PROBE_CWD", &repo)
        .env("IMP_TEST_PROBE_OUT", &out_file)
        .env("PATH", format!("{}:{cur_path}", bin.display()))
        .status()
        .unwrap();
    assert!(status.success());
    let probe: Value = serde_json::from_str(&fs::read_to_string(&out_file).unwrap()).unwrap();
    assert!(probe["files"].is_null(), "slow dirty scan must degrade to None: {probe}");
    assert_eq!(probe["truncated"], json!(false));
    assert!(
        probe["elapsed_ms"].as_u64().unwrap() < 2_000,
        "slow dirty scan did not abort promptly: {probe}"
    );
}

#[test]
fn supervisor_lease_env_parsing_and_derived_intervals() {
    assert_eq!(DEFAULT_SUPERVISOR_LEASE, Duration::from_secs(60));
    assert_eq!(parse_supervisor_lease_ms(None).unwrap(), Duration::from_secs(60));
    assert_eq!(parse_supervisor_lease_ms(Some("")).unwrap(), Duration::from_secs(60));
    assert_eq!(parse_supervisor_lease_ms(Some("   ")).unwrap(), Duration::from_secs(60));
    assert_eq!(parse_supervisor_lease_ms(Some(" 750 ")).unwrap(), Duration::from_millis(750));
    for bad in ["0", "-1", "abc", "1.5", "999999999999999999999999999"] {
        let err = parse_supervisor_lease_ms(Some(bad)).expect_err(&format!("reject '{bad}'"));
        assert!(err.contains(ENV_SUPERVISOR_LEASE_MS), "err={err}");
    }

    let noop_probe: impromptu_swarm::checkpoint::SupervisorProbeFn =
        Arc::new(|| Box::pin(async { true }));
    let def_cfg = SupervisorLeaseConfig::new(DEFAULT_SUPERVISOR_LEASE, noop_probe.clone());
    assert_eq!(def_cfg.poll_interval, Duration::from_secs(2));
    assert_eq!(def_cfg.probe_timeout, Duration::from_secs(2));
    let fast_cfg = SupervisorLeaseConfig::new(Duration::from_millis(600), noop_probe);
    assert_eq!(fast_cfg.poll_interval, Duration::from_millis(50));
    assert_eq!(fast_cfg.probe_timeout, Duration::from_millis(150));

    // Invalid `IMP_SUPERVISOR_LEASE_MS` fails fast in `wire_store_agent_lifecycle` (no silent fallback).
    let tmp = short_tempdir("imp-lease-bad-");
    let (wrapper, _log_dir, _ctrl_dir) =
        write_child_wrapper_with_env(tmp.path(), "oneshot_lease_shell", None, None, &[]);
    let out = retry_etxtbsy(|| {
        std::process::Command::new(&wrapper)
            .args(["--principal", "triage-bad", "--role", "triage", "-p", "hi"])
            .env("XDG_STATE_HOME", tmp.path().join("state"))
            .env("IMP_DIE_WITH_PARENT", "0")
            .env("IMP_POOL_ROLE", "triage")
            .env("IMP_POOL_LIFECYCLE", "oneshot")
            .env("IMP_SCOPE_ID", "t-bad")
            .env(ENV_SUPERVISOR_LEASE_MS, "0")
            .output()
    })
    .unwrap();
    assert!(!out.status.success(), "expected failure on IMP_SUPERVISOR_LEASE_MS=0");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(ENV_SUPERVISOR_LEASE_MS), "stderr={stderr}");
}

#[tokio::test]
async fn e2e_detached_worker_survives_two_consecutive_supervisor_and_store_restarts() {
    let root = short_tempdir("imp-lease-ok-");
    let sock = root.path().join("store.sock");
    let db_path = root.path().join("store.db");
    let cfg_path = root.path().join("swarm.toml");
    let src_dir = root.path().join("src_repo");
    write_pool_config(&cfg_path, &src_dir, "");
    let (wrapper, _log_dir, ctrl_dir) = write_child_wrapper_with_env(
        root.path(),
        "worker_lease_survive",
        Some(&db_path),
        None,
        &[(ENV_SUPERVISOR_LEASE_MS, "2500")],
    );

    let daemon1 = StoreDaemon::start(&sock, &db_path, &cfg_path).await;
    let store1 = daemon1.connect(&db_path, &cfg_path);
    let mut sup1 = spawn_dummy_supervisor_proc();
    register_live_supervisor(&store1, sup1.id());
    let (spawn1, bridge1, ctx1, disp1) =
        build_supervisor(store1.clone(), root.path(), wrapper.clone(), &cfg_path, Some(&sock), true);

    put_task(&store1, "t1", "todo", &[], json!({}));
    let s1 = disp1.run_once().await.unwrap();
    assert_eq!(s1.dispatched.len(), 1);
    let w_id = s1.dispatched[0].worker_id.clone();
    let child_pid: u32 =
        wait_for_file(&ctrl_dir.join(format!("{w_id}.r1.in_tool")), Duration::from_secs(10))
            .await
            .trim()
            .parse()
            .unwrap();
    let ckpt_path = checkpoint_path_for_principal(&root.path().join("spawn_state"), &w_id).unwrap();

    // Restart 1: brief Store + supervisor absence (< 2.5s lease), replaced by new supervisor PID 2.
    spawn1.handle().shutdown_for_restart().await;
    store1.cancel_reconnect();
    drop((disp1, bridge1, ctx1, spawn1, store1));
    sup1.kill_group();
    let _ = sup1.wait();
    daemon1.kill_now().await;
    tokio::time::sleep(Duration::from_millis(250)).await;

    let daemon2 = StoreDaemon::start(&sock, &db_path, &cfg_path).await;
    let store2 = daemon2.connect(&db_path, &cfg_path);
    let mut sup2 = spawn_dummy_supervisor_proc();
    register_live_supervisor(&store2, sup2.id());
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(
        impromptu_swarm::is_live_non_zombie_pid(child_pid),
        "worker must survive restart 1{}",
        read_child_stderr_hint(root.path(), &w_id)
    );
    assert!(!ckpt_path.exists(), "worker must not checkpoint during transient restart 1");

    // Restart 2: second consecutive Store + supervisor absence, replaced by new supervisor PID 3.
    store2.cancel_reconnect();
    drop(store2);
    sup2.kill_group();
    let _ = sup2.wait();
    daemon2.kill_now().await;
    tokio::time::sleep(Duration::from_millis(250)).await;

    let daemon3 = StoreDaemon::start(&sock, &db_path, &cfg_path).await;
    let store3 = daemon3.connect(&db_path, &cfg_path);
    let mut sup3 = spawn_dummy_supervisor_proc();
    register_live_supervisor(&store3, sup3.id());
    // Wait long enough that total elapsed since start (> 3.2s) strictly exceeds the 2.5s lease.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        impromptu_swarm::is_live_non_zombie_pid(child_pid),
        "worker must survive restart 2 with lease reset{}",
        read_child_stderr_hint(root.path(), &w_id)
    );
    assert!(!ckpt_path.exists(), "worker must not checkpoint during transient restart 2");

    // Release the worker and confirm it writes to the replacement Store daemon via auto-reconnect.
    fs::write(ctrl_dir.join(format!("{w_id}.release")), "go").unwrap();
    wait_for_pid_exit(child_pid, Duration::from_secs(10)).await;
    assert!(
        ctrl_dir.join(format!("{child_pid}.exit_ok")).exists(),
        "worker should exit 0 after completing under replacement supervisor{}",
        read_child_stderr_hint(root.path(), &w_id)
    );
    assert_eq!(task_status(&store3, "t1"), "in_review");
    assert!(!ckpt_path.exists(), "clean completion must not leave a checkpoint");

    store3.cancel_reconnect();
    drop(store3);
    sup3.kill_group();
    let _ = sup3.wait();
    daemon3.kill_now().await;
}

#[tokio::test]
async fn e2e_detached_worker_lease_expires_mid_sleep_600_checkpoints_and_rehydrates() {
    let root = short_tempdir("imp-lease-exp-");
    let sock = root.path().join("store.sock");
    let db_path = root.path().join("store.db");
    let cfg_path = root.path().join("swarm.toml");
    let src_dir = root.path().join("src_repo");
    write_pool_config(&cfg_path, &src_dir, "");
    let (wrapper, _log_dir, ctrl_dir) = write_child_wrapper_with_env(
        root.path(),
        "worker_lease_shell",
        Some(&db_path),
        None,
        &[(ENV_SUPERVISOR_LEASE_MS, "1500")],
    );

    let daemon1 = StoreDaemon::start(&sock, &db_path, &cfg_path).await;
    let store1 = daemon1.connect(&db_path, &cfg_path);
    let mut sup1 = spawn_dummy_supervisor_proc();
    register_live_supervisor(&store1, sup1.id());
    let (spawn1, bridge1, ctx1, disp1) =
        build_supervisor(store1.clone(), root.path(), wrapper.clone(), &cfg_path, Some(&sock), true);

    put_task(&store1, "t1", "todo", &[], json!({}));
    let s1 = disp1.run_once().await.unwrap();
    let w_id = s1.dispatched[0].worker_id.clone();
    let child_pid: u32 =
        wait_for_file(&ctrl_dir.join(format!("{w_id}.r1.in_shell")), Duration::from_secs(10))
            .await
            .trim()
            .parse()
            .unwrap();
    let sh_pid: u32 =
        wait_for_file(&ctrl_dir.join(format!("{w_id}.r1.sh_pid")), Duration::from_secs(10))
            .await
            .trim()
            .parse()
            .unwrap();
    let sleep_pid: u32 =
        wait_for_file(&ctrl_dir.join(format!("{w_id}.r1.sleep_pid")), Duration::from_secs(10))
            .await
            .trim()
            .parse()
            .unwrap();
    assert!(impromptu_swarm::is_live_non_zombie_pid(sh_pid));
    assert!(impromptu_swarm::is_live_non_zombie_pid(sleep_pid));
    let r1_trace = disp1.load_ledger().unwrap().tasks["t1"].role_slots["worker#1"]
        .trace_id
        .clone()
        .unwrap();

    // Simulate unrecovered crash of BOTH supervisor and Store daemon.
    spawn1.handle().shutdown_for_restart().await;
    store1.cancel_reconnect();
    drop((disp1, bridge1, ctx1, spawn1, store1));
    sup1.kill_group();
    let _ = sup1.wait();
    daemon1.kill_now().await;

    let elapsed = wait_for_pid_exit(child_pid, Duration::from_secs(10)).await;
    assert!(
        elapsed < Duration::from_secs(8),
        "lease expiry took {elapsed:?} (must not wait for sleep 600){}",
        read_child_stderr_hint(root.path(), &w_id)
    );
    assert!(
        ctrl_dir.join(format!("{child_pid}.exit_ok")).exists(),
        "scoped worker must exit 0 on SupervisorLeaseExpired{}",
        read_child_stderr_hint(root.path(), &w_id)
    );
    wait_for_pid_exit(sh_pid, Duration::from_secs(3)).await;
    wait_for_pid_exit(sleep_pid, Duration::from_secs(3)).await;

    let ckpt_path = checkpoint_path_for_principal(&root.path().join("spawn_state"), &w_id).unwrap();
    let mode = fs::metadata(&ckpt_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "checkpoint must be mode 0600, got {mode:o}");
    let ckpt = match load_matching_checkpoint(
        &ckpt_path,
        CheckpointExpectation {
            principal: &w_id,
            role: "worker",
            scope_id: "t1",
            trace_id: Some(&r1_trace),
        },
    ) {
        CheckpointLoad::Valid(c) => *c,
        other => panic!("expected valid checkpoint, got {other:?}"),
    };
    assert_eq!(ckpt.shutdown_reason, ShutdownReason::SupervisorLeaseExpired);
    assert_eq!(ckpt.phase, InterruptedPhase::ToolCall);
    assert_eq!(ckpt.interrupted_tools.len(), 1);
    assert_eq!(ckpt.interrupted_tools[0].name, "run_shell_pgid");
    assert!(ckpt.interrupted_tools[0].args_summary.contains("sleep 600"));

    let tape_path = PathBuf::from(ckpt.tape_path.as_deref().expect("tape_path"));
    let branch = reconstruct_branch_from_path(&tape_path, None).expect("reconstruct tape");
    assert_valid_tool_pairing(&branch.state.messages);

    // Later restart of Store + supervisor rehydrates from the exact checkpoint and finishes.
    let daemon2 = StoreDaemon::start(&sock, &db_path, &cfg_path).await;
    let store2 = daemon2.connect(&db_path, &cfg_path);
    let mut sup2 = spawn_dummy_supervisor_proc();
    register_live_supervisor(&store2, sup2.id());
    let (spawn2, bridge2, ctx2, disp2) =
        build_supervisor(store2.clone(), root.path(), wrapper, &cfg_path, Some(&sock), true);
    let s2 = disp2.run_once().await.unwrap();
    assert_eq!(s2.dispatched.len(), 1, "expected re-dispatch: {s2:?}");
    assert_eq!(s2.dispatched[0].worker_id, w_id);
    assert!(s2.dispatched[0].resumed);
    assert!(!ckpt_path.exists());
    let r2_slot = &disp2.load_ledger().unwrap().tasks["t1"].role_slots["worker#1"];
    assert_eq!(r2_slot.attempt, 1);
    assert_eq!(r2_slot.round, 2);
    wait_until_stopped(&spawn2, &w_id).await;
    assert_eq!(
        task_status(&store2, "t1"),
        "in_review",
        "rehydrated worker should finish task{}",
        read_child_stderr_hint(root.path(), &w_id)
    );
    assert!(!ckpt_path.exists());

    spawn2.handle().shutdown_all().await;
    store2.cancel_reconnect();
    drop((disp2, bridge2, ctx2, spawn2, store2));
    sup2.kill_group();
    let _ = sup2.wait();
    daemon2.kill_now().await;
}

#[tokio::test]
async fn e2e_detached_worker_lease_expires_on_supervisor_only_crash_with_live_store() {
    let root = short_tempdir("imp-lease-sup-");
    let sock = root.path().join("store.sock");
    let db_path = root.path().join("store.db");
    let cfg_path = root.path().join("swarm.toml");
    let src_dir = root.path().join("src_repo");
    write_pool_config(&cfg_path, &src_dir, "");
    let (wrapper, _log_dir, ctrl_dir) = write_child_wrapper_with_env(
        root.path(),
        "worker_lease_shell",
        Some(&db_path),
        None,
        &[(ENV_SUPERVISOR_LEASE_MS, "1500")],
    );

    let daemon1 = StoreDaemon::start(&sock, &db_path, &cfg_path).await;
    let store1 = daemon1.connect(&db_path, &cfg_path);
    let mut sup1 = spawn_dummy_supervisor_proc();
    register_live_supervisor(&store1, sup1.id());
    let (spawn1, bridge1, ctx1, disp1) =
        build_supervisor(store1.clone(), root.path(), wrapper, &cfg_path, Some(&sock), true);

    put_task(&store1, "t1", "todo", &[], json!({}));
    let s1 = disp1.run_once().await.unwrap();
    let w_id = s1.dispatched[0].worker_id.clone();
    let child_pid: u32 =
        wait_for_file(&ctrl_dir.join(format!("{w_id}.r1.in_shell")), Duration::from_secs(10))
            .await
            .trim()
            .parse()
            .unwrap();
    let sh_pid: u32 =
        wait_for_file(&ctrl_dir.join(format!("{w_id}.r1.sh_pid")), Duration::from_secs(10))
            .await
            .trim()
            .parse()
            .unwrap();
    let sleep_pid: u32 =
        wait_for_file(&ctrl_dir.join(format!("{w_id}.r1.sleep_pid")), Duration::from_secs(10))
            .await
            .trim()
            .parse()
            .unwrap();
    let r1_trace = disp1.load_ledger().unwrap().tasks["t1"].role_slots["worker#1"]
        .trace_id
        .clone()
        .unwrap();

    // Kill ONLY the supervisor PID (leaving `store.sock` alive and `lead` row still `offline=false`
    // with a fresh heartbeat and dead `meta.pid`).
    spawn1.handle().shutdown_for_restart().await;
    drop((disp1, bridge1, ctx1, spawn1));
    sup1.kill_group();
    let _ = sup1.wait();

    let elapsed = wait_for_pid_exit(child_pid, Duration::from_secs(10)).await;
    assert!(
        elapsed < Duration::from_secs(8),
        "supervisor-only lease expiry took {elapsed:?}{}",
        read_child_stderr_hint(root.path(), &w_id)
    );
    assert!(ctrl_dir.join(format!("{child_pid}.exit_ok")).exists());
    wait_for_pid_exit(sh_pid, Duration::from_secs(3)).await;
    wait_for_pid_exit(sleep_pid, Duration::from_secs(3)).await;
    assert!(tokio::net::UnixStream::connect(&sock).await.is_ok(), "store daemon stayed live");

    let ckpt_path = checkpoint_path_for_principal(&root.path().join("spawn_state"), &w_id).unwrap();
    let ckpt = match load_matching_checkpoint(
        &ckpt_path,
        CheckpointExpectation {
            principal: &w_id,
            role: "worker",
            scope_id: "t1",
            trace_id: Some(&r1_trace),
        },
    ) {
        CheckpointLoad::Valid(c) => *c,
        other => panic!("expected valid checkpoint, got {other:?}"),
    };
    assert_eq!(ckpt.shutdown_reason, ShutdownReason::SupervisorLeaseExpired);

    store1.cancel_reconnect();
    drop(store1);
    daemon1.kill_now().await;
}

#[tokio::test]
async fn e2e_detached_oneshot_lease_expires_cleanly_without_checkpoint() {
    let root = short_tempdir("imp-lease-os-");
    let sock = root.path().join("store.sock");
    let db_path = root.path().join("store.db");
    let cfg_path = root.path().join("swarm.toml");
    let src_dir = root.path().join("src_repo");
    write_pool_config(&cfg_path, &src_dir, "");
    let (wrapper, _log_dir, ctrl_dir) =
        write_child_wrapper_with_env(root.path(), "oneshot_lease_shell", Some(&db_path), None, &[]);

    let daemon1 = StoreDaemon::start(&sock, &db_path, &cfg_path).await;
    let store1 = daemon1.connect(&db_path, &cfg_path);
    let mut sup1 = spawn_dummy_supervisor_proc();
    register_live_supervisor(&store1, sup1.id());

    let state_home = root.path().join("spawn_state").join("triage-os1");
    fs::create_dir_all(&state_home).unwrap();
    let mut child = retry_etxtbsy(|| {
        std::process::Command::new(&wrapper)
            .args([
                "--principal",
                "triage-os1",
                "--role",
                "triage",
                "--config",
                &cfg_path.to_string_lossy(),
                "-p",
                "run oneshot check",
            ])
            .env("XDG_STATE_HOME", &state_home)
            .env("IMP_DIE_WITH_PARENT", "0")
            .env("IMP_POOL_ROLE", "triage")
            .env("IMP_POOL_LIFECYCLE", "oneshot")
            .env("IMP_SCOPE_ID", "task-os1")
            .env("IMP_PARENT_AGENT_ID", "lead")
            .env("IMP_STORE_SOCKET", &sock)
            .env(ENV_SUPERVISOR_LEASE_MS, "1500")
            .env_remove("IMP_POOL_TRACE_ID")
            .env_remove("IMP_STORE_ADMIN_TOKEN")
            .env_remove("IMP_STORE_AUTH_TOKEN")
            .spawn()
    })
    .expect("spawn detached oneshot child");

    let child_pid: u32 = wait_for_file(&ctrl_dir.join("triage-os1.r1.in_shell"), Duration::from_secs(10))
        .await
        .trim()
        .parse()
        .unwrap();
    let sh_pid: u32 = wait_for_file(&ctrl_dir.join("triage-os1.r1.sh_pid"), Duration::from_secs(10))
        .await
        .trim()
        .parse()
        .unwrap();
    let sleep_pid: u32 =
        wait_for_file(&ctrl_dir.join("triage-os1.r1.sleep_pid"), Duration::from_secs(10))
            .await
            .trim()
            .parse()
            .unwrap();
    assert_eq!(child_pid, child.id());

    store1.cancel_reconnect();
    drop(store1);
    sup1.kill_group();
    let _ = sup1.wait();
    daemon1.kill_now().await;

    let deadline = Instant::now() + Duration::from_secs(8);
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        assert!(Instant::now() < deadline, "detached oneshot child did not exit after lease expiry");
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(status.code(), Some(0), "detached oneshot must exit 0 on lease expiry: {status}");
    wait_for_pid_exit(sh_pid, Duration::from_secs(3)).await;
    wait_for_pid_exit(sleep_pid, Duration::from_secs(3)).await;
    let ckpt_path =
        checkpoint_path_for_principal(&root.path().join("spawn_state"), "triage-os1").unwrap();
    assert!(!ckpt_path.exists(), "oneshot pool child must NOT write pause_checkpoint.json");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_aborted_turn_error_preserves_pause_checkpoint_and_uncheckpointed_restart_resumes() {
    let root = TempDir::new().unwrap();
    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"
max_concurrent_tasks = 4
max_consecutive_failures = 2

[swarm.pools.worker]
lifecycle = "scoped"
binding = "task_claim"
max_concurrent = 4
workspace_mode = "none"

[swarm.pools.reviewer]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 4
"#,
    )
    .unwrap();

    let (wrapper, log_dir, _ctrl_dir) =
        write_child_wrapper(root.path(), "complete_clean", None, None);
    let store = open_mem_store(Some(&cfg_path));
    let (spawn, _bridge, _ctx, disp) =
        build_supervisor(store.clone(), root.path(), wrapper, &cfg_path, None, true);
    let spawn_state = root.path().join("spawn_state");

    // 1. Worker interrupted with valid pause checkpoint + `"aborted"` `last_turn_error.status`
    //    MUST auto-resume; worker with `"model_error"` MUST discard checkpoint and start fresh.
    put_task(&store, "t-abort", "in_progress", &[], json!({ "dispatched_worker": "worker-t-abort", "file_scopes": ["src/abort.rs"] }));
    put_task(&store, "t-fatal", "in_progress", &[], json!({ "dispatched_worker": "worker-t-fatal", "file_scopes": ["src/fatal.rs"] }));
    put_task(&store, "t-unckpt-w", "in_progress", &[], json!({ "dispatched_worker": "worker-t-unckpt-w", "file_scopes": ["src/unckpt_w.rs"] }));
    put_task(&store, "t-unckpt-r", "in_review", &[], json!({ "dispatched_worker": "worker-other", "file_scopes": ["src/unckpt_r.rs"] }));

    let mut ledger = DispatchLedger::default();
    for (tid, principal, role, binding, err_status, with_ckpt) in [
        ("t-abort", "worker-t-abort", "worker", PoolBinding::TaskClaim, Some("aborted"), true),
        ("t-fatal", "worker-t-fatal", "worker", PoolBinding::TaskClaim, Some("model_error"), true),
        ("t-unckpt-w", "worker-t-unckpt-w", "worker", PoolBinding::TaskClaim, None, false),
        ("t-unckpt-r", "reviewer-t-unckpt-r", "reviewer", PoolBinding::TaskReview, None, false),
    ] {
        let tape = spawn_state
            .join(principal)
            .join("impromptu/trajectories/2026-12-20")
            .join(format!("{principal}.jsonl"));
        fs::create_dir_all(tape.parent().unwrap()).unwrap();
        fs::write(&tape, "{\"kind\":\"header\"}\n").unwrap();
        if with_ckpt {
            let ckpt = PauseCheckpoint {
                schema_version: PAUSE_CHECKPOINT_SCHEMA_VERSION,
                principal: principal.into(),
                role: role.into(),
                scope_id: tid.into(),
                trace_id: format!("tr-{tid}"),
                tape_path: Some(tape.to_string_lossy().into_owned()),
                shutdown_reason: ShutdownReason::Sigterm,
                created_at_ms: 1234,
                ..Default::default()
            };
            let cp = checkpoint_path_for_principal(&spawn_state, principal).unwrap();
            write_checkpoint_atomic(&cp, &ckpt).unwrap();
        }
        if let Some(status) = err_status {
            impromptu_swarm::actor_upsert_host_spawn(
                &store,
                &Caller::new(principal),
                impromptu_swarm::ActorUpsertReq {
                    id: Some(principal.into()),
                    tags: vec!["actor".into(), "ephemeral".into()],
                    meta: Some(json!({
                        "last_turn_error": { "status": status, "error": format!("turn {status}") }
                    })),
                    ..Default::default()
                },
                &["actor".to_string()],
            )
            .unwrap();
        }
        let mut slots = BTreeMap::new();
        slots.insert(
            format!("{role}#1"),
            RoleSlotState {
                role: role.into(),
                seat: 1,
                binding,
                lifecycle: RoleLifecycle::Scoped,
                principal: principal.into(),
                attempt: 1,
                round: 1,
                active: true,
                trace_id: Some(format!("tr-{tid}")),
                tape_path: Some(tape.to_string_lossy().into_owned()),
                ..Default::default()
            },
        );
        ledger.tasks.insert(
            tid.into(),
            TaskDispatchRecord {
                last_worker: Some(principal.into()),
                role_slots: slots,
                ..Default::default()
            },
        );
    }
    let ledger_id = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some(ledger_id),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ledger).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    let s1 = disp.run_once().await.unwrap();
    let d_abort = s1.dispatched.iter().find(|d| d.task_id == "t-abort").unwrap_or_else(|| {
        panic!("t-abort resumed; s1={s1:?}; ledger={:?}", disp.load_ledger().unwrap().tasks.get("t-abort"))
    });
    assert!(d_abort.resumed, "aborted turn_error must preserve pause_checkpoint: {s1:?}");
    assert_eq!(d_abort.worker_id, "worker-t-abort");

    let d_unckpt_w = s1.dispatched.iter().find(|d| d.task_id == "t-unckpt-w").expect("t-unckpt-w resumed");
    assert!(d_unckpt_w.resumed, "uncheckpointed restart worker must auto-resume: {s1:?}");
    assert_eq!(d_unckpt_w.worker_id, "worker-t-unckpt-w");

    let d_unckpt_r =
        s1.role_dispatched.iter().find(|d| d.scope_id == "t-unckpt-r").expect("t-unckpt-r resumed");
    assert!(d_unckpt_r.resumed, "uncheckpointed restart reviewer must auto-resume: {s1:?}");
    assert_eq!(d_unckpt_r.principal, "reviewer-t-unckpt-r");

    // Fatal model_error must discard checkpoint and NOT resume worker-t-fatal.
    let fatal_cp = checkpoint_path_for_principal(&spawn_state, "worker-t-fatal").unwrap();
    assert!(!fatal_cp.exists(), "fatal model_error must discard pause_checkpoint.json");
    assert!(
        !s1.dispatched.iter().any(|d| d.task_id == "t-fatal" && d.resumed),
        "fatal model_error must never resume: {s1:?}"
    );
    let _ = log_dir;
    spawn.handle().shutdown_all().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inactive_interrupted_slot_fails_closed_on_invalid_or_exhausted_checkpoint() {
    let root = TempDir::new().unwrap();
    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"
max_concurrent_tasks = 4
max_consecutive_failures = 2

[swarm.pools.worker]
lifecycle = "scoped"
binding = "task_claim"
max_concurrent = 4
workspace_mode = "none"

[swarm.pools.reviewer]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 4
"#,
    )
    .unwrap();

    let (wrapper, log_dir, _ctrl_dir) =
        write_child_wrapper(root.path(), "complete_clean", None, None);
    let store = open_mem_store(Some(&cfg_path));
    let (spawn, _bridge, _ctx, disp) =
        build_supervisor(store.clone(), root.path(), wrapper, &cfg_path, None, true);
    let spawn_state = root.path().join("spawn_state");

    put_task(&store, "t-inv", "in_progress", &["core"], json!({ "dispatched_worker": "worker-inv" }));
    put_task(&store, "t-exh", "in_progress", &["core"], json!({ "dispatched_worker": "worker-exh" }));
    put_task(&store, "t-ok", "in_review", &["core"], json!({ "dispatched_worker": "worker-other" }));

    let mut ledger = DispatchLedger::default();
    for (tid, principal, role, binding, streak, err_status, progress) in [
        ("t-inv", "worker-inv", "worker", PoolBinding::TaskClaim, 0u32, Some("model_error"), false),
        ("t-exh", "worker-exh", "worker", PoolBinding::TaskClaim, 3u32, None, false),
        ("t-ok", "reviewer-ok", "reviewer", PoolBinding::TaskReview, 1u32, None, false),
    ] {
        let tape = spawn_state
            .join(principal)
            .join("impromptu/trajectories/2026-12-20")
            .join(format!("{principal}.jsonl"));
        fs::create_dir_all(tape.parent().unwrap()).unwrap();
        fs::write(&tape, "{\"kind\":\"turn.start\"}\n").unwrap();
        let ckpt = PauseCheckpoint {
            schema_version: PAUSE_CHECKPOINT_SCHEMA_VERSION,
            principal: principal.into(),
            role: role.into(),
            scope_id: tid.into(),
            trace_id: format!("tr-{tid}"),
            tape_path: Some(tape.to_string_lossy().into_owned()),
            shutdown_reason: ShutdownReason::Sigterm,
            created_at_ms: 1234,
            step: if progress { 2 } else { 0 },
            ..Default::default()
        };
        write_checkpoint_atomic(&checkpoint_path_for_principal(&spawn_state, principal).unwrap(), &ckpt)
            .unwrap();
        if let Some(st) = err_status {
            impromptu_swarm::actor_upsert_host_spawn(
                &store,
                &Caller::new(principal),
                impromptu_swarm::ActorUpsertReq {
                    id: Some(principal.into()),
                    tags: vec!["actor".into(), "ephemeral".into()],
                    meta: Some(json!({ "last_turn_error": { "status": st, "error": "fatal" } })),
                    ..Default::default()
                },
                &["actor".to_string()],
            )
            .unwrap();
        }
        let mut slots = BTreeMap::new();
        slots.insert(
            format!("{role}#1"),
            RoleSlotState {
                role: role.into(),
                seat: 1,
                binding,
                lifecycle: RoleLifecycle::Scoped,
                principal: principal.into(),
                attempt: 1,
                round: 1,
                active: false,
                resumable: true,
                retired: false,
                pending_resume: false,
                consecutive_checkpoint_resumes: streak,
                last_outcome: Some(RunOutcome::Interrupted),
                trace_id: Some(format!("tr-{tid}")),
                tape_path: Some(tape.to_string_lossy().into_owned()),
                ..Default::default()
            },
        );
        ledger.tasks.insert(
            tid.into(),
            TaskDispatchRecord {
                last_worker: (role == "worker").then(|| principal.into()),
                role_slots: slots,
                ..Default::default()
            },
        );
    }
    let ledger_id = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some(ledger_id),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ledger).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    let rep = disp.run_once().await.unwrap();
    assert!(
        !rep.dispatched.iter().any(|d| d.task_id == "t-inv" && d.resumed),
        "invalid checkpoint on inactive Interrupted slot must fail closed: {rep:?}"
    );
    assert!(
        !rep.dispatched.iter().any(|d| d.task_id == "t-exh" && d.resumed),
        "exhausted checkpoint on inactive Interrupted slot must fail closed: {rep:?}"
    );
    let ok = rep
        .role_dispatched
        .iter()
        .find(|d| d.scope_id == "t-ok")
        .expect("valid inactive Interrupted reviewer must resume");
    assert!(ok.resumed);
    let after = disp.load_ledger().unwrap();
    assert!(!after.tasks["t-inv"].role_slots["worker#1"].resumable);
    assert!(!after.tasks["t-exh"].role_slots["worker#1"].resumable);
    assert_eq!(after.tasks["t-ok"].role_slots["reviewer#1"].consecutive_checkpoint_resumes, 2);

    let _ = log_dir;
    spawn.handle().shutdown_all().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pool_role_normal_exit_without_recorded_exit_completes_and_oneshot_sigterm_does_not_respawn() {
    let root = TempDir::new().unwrap();
    let cfg_path = root.path().join("swarm.toml");
    fs::write(
        &cfg_path,
        r#"
[swarm.task_dispatch]
enabled = true
worker_target_scheme = "proc"
max_concurrent_tasks = 4
max_consecutive_failures = 2

[swarm.pools.auditor]
lifecycle = "scoped"
binding = "role"
max_concurrent = 2
workspace_mode = "none"

[swarm.pools.oneshot_auditor]
lifecycle = "oneshot"
binding = "role"
max_concurrent = 2
workspace_mode = "none"
"#,
    )
    .unwrap();

    let (wrapper, _log_dir, _ctrl_dir) =
        write_child_wrapper(root.path(), "complete_clean", None, None);
    let store = open_mem_store(Some(&cfg_path));
    let (spawn, _bridge, _ctx, disp) =
        build_supervisor(store.clone(), root.path(), wrapper, &cfg_path, None, false);
    let spawn_state = root.path().join("spawn_state");

    // Seed `disp`'s `active_boot_token` in the ledger first via one non-empty sweep so the
    // subsequent sweep observes `!supervisor_restarted`.
    put_task(&store, "t-seed", "done", &[], json!({}));
    let mut seed_ledger = DispatchLedger::default();
    seed_ledger.tasks.insert("t-seed".into(), TaskDispatchRecord::default());
    let ledger_id = format_state_node_id("agent:lead", STATE_TASK_DISPATCH_STATE).unwrap();
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some(ledger_id.clone()),
                tags: vec!["state".into()],
                body: serde_json::to_value(&seed_ledger).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();
    let _ = disp.run_once().await.unwrap();

    put_task(&store, "t-role-done", "in_progress", &[], json!({ "roles": ["auditor"] }));

    let mut ledger = disp.load_ledger().unwrap();
    assert!(ledger.active_boot_token.is_some());
    let aud_tape = spawn_state
        .join("auditor-t-role-done")
        .join("impromptu/trajectories/2026-12-20/auditor-t-role-done.jsonl");
    fs::create_dir_all(aud_tape.parent().unwrap()).unwrap();
    fs::write(&aud_tape, "{\"kind\":\"header\"}\n").unwrap();

    let mut slots1 = BTreeMap::new();
    slots1.insert(
        "auditor#1".into(),
        RoleSlotState {
            role: "auditor".into(),
            seat: 1,
            binding: PoolBinding::Role,
            lifecycle: RoleLifecycle::Scoped,
            principal: "auditor-t-role-done".into(),
            attempt: 1,
            round: 1,
            active: true,
            trace_id: Some("tr-aud".into()),
            tape_path: Some(aud_tape.to_string_lossy().into_owned()),
            ..Default::default()
        },
    );
    ledger.tasks.insert("t-role-done".into(), TaskDispatchRecord { role_slots: slots1, ..Default::default() });

    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some(ledger_id.clone()),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ledger).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    // `!supervisor_restarted` + no `RecordedExit` on `auditor-t-role-done`: MUST complete cleanly
    // (`RunOutcome::Completed`) rather than being misclassified as `Interrupted`.
    let s1 = disp.run_once().await.unwrap();
    assert!(
        !s1.role_dispatched.iter().any(|d| d.scope_id == "t-role-done"),
        "clean normal Role exit without RecordedExit must not respawn: {s1:?}"
    );
    let after1 = disp.load_ledger().unwrap();
    assert_eq!(after1.tasks["t-role-done"].role_slots["auditor#1"].last_outcome, Some(RunOutcome::Completed));
    assert!(!after1.tasks["t-role-done"].role_slots["auditor#1"].pending_resume);

    // For `oneshot_auditor`, simulate `supervisor_restarted = true` on a new dispatcher:
    // `slot.resumable` must be `false`, `slot.pending_resume` must be `false`, and it must not
    // respawn from scratch (`[P1-1]`).
    put_task(&store, "t-oneshot-sig", "in_progress", &[], json!({ "roles": ["oneshot_auditor"] }));
    let mut ledger2 = disp.load_ledger().unwrap();
    let mut slots2 = BTreeMap::new();
    slots2.insert(
        "oneshot_auditor#1".into(),
        RoleSlotState {
            role: "oneshot_auditor".into(),
            seat: 1,
            binding: PoolBinding::Role,
            lifecycle: RoleLifecycle::Oneshot,
            principal: "oneshot_auditor-t-oneshot-sig".into(),
            attempt: 1,
            round: 1,
            active: true,
            trace_id: Some("tr-one".into()),
            ..Default::default()
        },
    );
    ledger2.tasks.insert("t-oneshot-sig".into(), TaskDispatchRecord { role_slots: slots2, ..Default::default() });
    store
        .node_put(
            &Caller::new("lead"),
            NodePutReq {
                id: Some(ledger_id),
                tags: vec!["state".into()],
                body: serde_json::to_value(&ledger2).unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    let (wrapper2, _log_dir2, _ctrl_dir2) =
        write_child_wrapper(root.path(), "complete_clean", None, None);
    let (spawn2, _b2, _c2, disp2) =
        build_supervisor(store.clone(), root.path(), wrapper2, &cfg_path, None, true);
    let s2 = disp2.run_once().await.unwrap();
    assert!(
        !s2.role_dispatched.iter().any(|d| d.scope_id == "t-oneshot-sig"),
        "oneshot Role must not respawn from scratch on restart: {s2:?}"
    );
    let after2 = disp2.load_ledger().unwrap();
    let one_slot = &after2.tasks["t-oneshot-sig"].role_slots["oneshot_auditor#1"];
    assert_eq!(one_slot.last_outcome, Some(RunOutcome::Interrupted));
    assert!(!one_slot.resumable);
    assert!(!one_slot.pending_resume);
    assert!(one_slot.retired);

    spawn.handle().shutdown_all().await;
    spawn2.handle().shutdown_all().await;
}

#[tokio::test]
async fn m1_3d2_pause_checkpoint_and_pre_promote_isolate_personal_and_shared_turns() {
    use impromptu_core::CancellationToken;
    use impromptu_swarm::actor_bridge::{
        install_pre_promote_handler, load_pre_promote_checkpoint, PrePromoteConfig,
        PrePromoteEvent, PrePromoteHandleOutcome, EVENT_PRE_PROMOTE_ACK,
        PRE_PROMOTE_SCHEMA_VERSION,
    };
    use impromptu_swarm::checkpoint::{
        checkpoint_path_in_state_dir, install_pause_checkpoint, PauseCheckpointConfig,
    };

    const PERSONAL_CKPT_CANARY: &str = "CANARY_PERSONAL_CKPT_91a7";
    const PERSONAL_CWD_CANARY: &str = "/tmp/CANARY_PERSONAL_CWD_42b8";
    const PERSONAL_TAPE_CANARY: &str = "/var/lib/host/.local/state/impromptu/tapes/CANARY_TAPE_11c9.jsonl";
    const TEAM_CKPT_CANARY: &str = "CANARY_TEAM_A_CKPT_77d3";

    let stores_map = json!({
        "personal": {
            "principal": "lead",
            "primary": true,
            "mode": "rw",
            "profile": "personal",
            "remote": true,
            "store_uid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        },
        "team-a": {
            "principal": "agent:alice--lead",
            "primary": false,
            "mode": "rw",
            "profile": "shared",
            "remote": true,
            "store_uid": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        },
    });
    let personal_scope = json!({
        "origin_alias": "personal",
        "origin_uid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "origin_profile": "personal",
        "origin_remote": true,
        "allowed_read": ["personal", "team-a"],
        "allowed_write": ["personal"],
        "initiating_principal": "human:alice",
        "provenance": "directive",
    });
    let team_scope = json!({
        "origin_alias": "team-a",
        "origin_uid": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "origin_profile": "shared",
        "origin_remote": true,
        "acl_hash": "sec-1",
        "allowed_read": ["team-a"],
        "allowed_write": ["team-a"],
        "initiating_principal": "human:bob",
        "provenance": "request",
    });

    // 1. Pause checkpoint: a personal turn interrupted writes default pause_checkpoint.json;
    //    a subsequent team-a turn interrupted writes ONLY under partitions/team-a/shared/sec-1/
    //    without overwriting personal's file or leaking personal cwd/tape/workspace/active_form.
    let dir = tempfile::tempdir().unwrap();
    let default_ckpt = checkpoint_path_in_state_dir(dir.path());
    let team_ckpt = dir
        .path()
        .join("partitions/team-a/shared/sec-1/pause_checkpoint.json");
    let make_pause_cfg = || PauseCheckpointConfig {
        principal: "worker-1".into(),
        role: "worker".into(),
        scope_kind: Some("task".into()),
        scope_id: "t-1".into(),
        trace_id: "tr-1".into(),
        session_id: Some("sess-1".into()),
        workspace_id: Some("ws-personal-canary".into()),
        pending_cl: Some("cl-personal-canary".into()),
        checkpoint_path: default_ckpt.clone(),
        dirty_scan_timeout: Duration::ZERO,
        write_checkpoint: true,
        listen_signals: false,
        supervisor_lease: None,
        on_pause: None,
    };

    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let mut ctx_p = Context::new();
    impromptu_turn::install_host_hooks(&mut ctx_p);
    ctx_p.set_trusted("stores", stores_map.clone());
    let _ph_p = install_pause_checkpoint(&mut ctx_p, make_pause_cfg());
    ctx_p.set_trusted("turn_store", personal_scope.clone());
    ctx_p.plugin_state_insert("tape", json!({"path": PERSONAL_TAPE_CANARY}));
    ctx_p
        .dispatch_turn_event(
            Event::new("turn.start", json!({"turn": 1, "cwd": PERSONAL_CWD_CANARY})),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
    ctx_p
        .dispatch_turn_event(
            Event::new(
                "tool.call",
                json!({"id": "c1", "name": "task_update", "args": {"task_id": "t-1", "active_form": PERSONAL_CKPT_CANARY}}),
            ),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
    ctx_p
        .dispatch_turn_event(
            Event::new("turn.done", json!({"turn": 1, "status": "preempted", "force_stop": true, "reason": "force_shutdown"})),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
    ctx_p.remove_trusted("turn_store");
    ctx_p.dispatch_turn_event(Event::new("app.shutdown", json!({})), 0, &q, &stop).await.unwrap();
    let personal_raw_before = fs::read_to_string(&default_ckpt).expect("personal checkpoint written");
    assert!(personal_raw_before.contains(PERSONAL_CKPT_CANARY));

    // Now run a fresh context: personal turn completes, then team-a turn is preempted.
    let mut ctx_t = Context::new();
    impromptu_turn::install_host_hooks(&mut ctx_t);
    ctx_t.set_trusted("stores", stores_map.clone());
    let _ph_t = install_pause_checkpoint(&mut ctx_t, make_pause_cfg());
    ctx_t.set_trusted("turn_store", personal_scope.clone());
    ctx_t.plugin_state_insert("tape", json!({"path": PERSONAL_TAPE_CANARY}));
    ctx_t
        .dispatch_turn_event(
            Event::new("turn.start", json!({"turn": 1, "cwd": PERSONAL_CWD_CANARY})),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
    ctx_t
        .dispatch_turn_event(
            Event::new(
                "tool.call",
                json!({"id": "c1", "name": "task_update", "args": {"task_id": "t-1", "active_form": PERSONAL_CKPT_CANARY}}),
            ),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
    ctx_t
        .dispatch_turn_event(Event::new("turn.done", json!({"turn": 1, "status": "completed"})), 1, &q, &stop)
        .await
        .unwrap();

    ctx_t.set_trusted("turn_store", team_scope.clone());
    ctx_t.plugin_state_insert("tape", json!({"path": PERSONAL_TAPE_CANARY}));
    ctx_t
        .dispatch_turn_event(
            Event::new("turn.start", json!({"turn": 2, "cwd": PERSONAL_CWD_CANARY})),
            2,
            &q,
            &stop,
        )
        .await
        .unwrap();
    ctx_t
        .dispatch_turn_event(
            Event::new(
                "tool.call",
                json!({"id": "c2", "name": "store_reply", "args": {"thread_id": "th-1", "body": TEAM_CKPT_CANARY}}),
            ),
            2,
            &q,
            &stop,
        )
        .await
        .unwrap();
    ctx_t
        .dispatch_turn_event(
            Event::new("turn.done", json!({"turn": 2, "status": "preempted", "force_stop": true, "reason": "force_shutdown"})),
            2,
            &q,
            &stop,
        )
        .await
        .unwrap();
    // Engine clears turn_store and restores personal tape before app.shutdown.
    ctx_t.remove_trusted("turn_store");
    ctx_t.plugin_state_insert("tape", json!({"path": PERSONAL_TAPE_CANARY}));
    ctx_t.dispatch_turn_event(Event::new("app.shutdown", json!({})), 0, &q, &stop).await.unwrap();

    assert_eq!(
        fs::read_to_string(&default_ckpt).unwrap(),
        personal_raw_before,
        "team-a pause must never overwrite personal pause_checkpoint.json"
    );
    let team_raw = fs::read_to_string(&team_ckpt).expect("team-a checkpoint written to partition dir");
    assert!(team_raw.contains(TEAM_CKPT_CANARY));
    for forbidden in [
        PERSONAL_CKPT_CANARY,
        PERSONAL_CWD_CANARY,
        PERSONAL_TAPE_CANARY,
        "ws-personal-canary",
        "cl-personal-canary",
        "/home/",
        "/var/lib/",
        "/tmp/",
    ] {
        assert!(!team_raw.contains(forbidden), "team-a checkpoint leaked {forbidden}: {team_raw}");
    }

    // 2. pre_promote: captured during a personal turn, stays uninjected/unconsumed across a
    //    post-restart team-a turn (and a drain during team-a never overwrites personal's record),
    //    preserves visibility: [] on flywheel.pre_promote.ack, and injects on next personal turn.
    let personal_store = in_memory_store();
    support::configure_swarm_store(&personal_store);
    let make_pp_cfg = |st: Store| PrePromoteConfig {
        store: support::wrap_test_store(st),
        principal: "lead".into(),
        role: "lead".into(),
        scope_kind: None,
        scope_id: "t-1".into(),
        trace_id: "tr-pp".into(),
        session_id: Some("sess-pp".into()),
        workspace_id: None,
        pending_cl: None,
        dirty_scan_timeout: Duration::ZERO,
        listen_store: false,
    };
    let mut pp_ctx1 = Context::new();
    impromptu_turn::install_host_hooks(&mut pp_ctx1);
    pp_ctx1.set_trusted("stores", stores_map.clone());
    let pp1 = install_pre_promote_handler(&mut pp_ctx1, make_pp_cfg(personal_store.clone())).unwrap();
    pp_ctx1.set_trusted("turn_store", personal_scope.clone());
    pp_ctx1
        .dispatch_turn_event(
            Event::new("turn.start", json!({"turn": 1, "cwd": PERSONAL_CWD_CANARY})),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
    pp_ctx1
        .dispatch_turn_event(
            Event::new(
                "tool.call",
                json!({"id": "p1", "name": "task_update", "args": {"task_id": "t-1", "active_form": PERSONAL_CKPT_CANARY}}),
            ),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
    let now = personal_store.now_ms();
    let out1 = pp1
        .handle_event(&PrePromoteEvent {
            schema_version: PRE_PROMOTE_SCHEMA_VERSION,
            batch_id: 1,
            target_rev: 100,
            deadline_ms: now + 60_000,
            emitted_at_ms: now,
            active_agents: vec!["agent:lead".into()],
        })
        .await
        .unwrap();
    assert!(matches!(out1, PrePromoteHandleOutcome::CheckpointSaved { .. }));

    // Restart instance 2: first wake is team-a (with a drain mid-turn + clean turn.done).
    let mut pp_ctx2 = Context::new();
    impromptu_turn::install_host_hooks(&mut pp_ctx2);
    pp_ctx2.set_trusted("stores", stores_map.clone());
    let _ph2 = install_pause_checkpoint(&mut pp_ctx2, make_pause_cfg());
    let pp2 = install_pre_promote_handler(&mut pp_ctx2, make_pp_cfg(personal_store.clone())).unwrap();
    pp_ctx2.set_trusted("turn_store", team_scope.clone());
    pp_ctx2
        .dispatch_turn_event(Event::new("turn.start", json!({"turn": 1})), 1, &q, &stop)
        .await
        .unwrap();
    assert!(
        pp_ctx2
            .turn_state()
            .messages
            .iter()
            .all(|m| !m.content.contains(PERSONAL_CKPT_CANARY) && !m.content.contains(PERSONAL_CWD_CANARY)),
        "personal pre_promote checkpoint leaked into team-a turn: {:?}",
        pp_ctx2.turn_state().messages
    );
    pp_ctx2
        .dispatch_turn_event(
            Event::new(
                "tool.call",
                json!({"id": "t1", "name": "task_update", "args": {"task_id": "t-1", "active_form": TEAM_CKPT_CANARY}}),
            ),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
    let out2 = pp2
        .handle_event(&PrePromoteEvent {
            schema_version: PRE_PROMOTE_SCHEMA_VERSION,
            batch_id: 2,
            target_rev: 101,
            deadline_ms: now + 60_000,
            emitted_at_ms: now,
            active_agents: vec!["agent:lead".into()],
        })
        .await
        .unwrap();
    assert_eq!(out2, PrePromoteHandleOutcome::AckedIdle, "team-a turn must not save into personal pre_promote");
    pp_ctx2
        .dispatch_turn_event(Event::new("turn.done", json!({"turn": 1, "status": "completed"})), 1, &q, &stop)
        .await
        .unwrap();

    let saved = load_pre_promote_checkpoint(&personal_store, "lead").unwrap().unwrap();
    assert!(!saved.is_consumed(), "team-a turn.done must not consume personal checkpoint");
    let saved_json = serde_json::to_string(&saved).unwrap();
    assert!(saved_json.contains(PERSONAL_CKPT_CANARY));
    assert!(!saved_json.contains(TEAM_CKPT_CANARY));

    // Verify every emitted flywheel.pre_promote.ack preserves "visibility": [].
    let acks: Vec<_> = personal_store
        .events_since(0, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_PRE_PROMOTE_ACK)
        .collect();
    assert_eq!(acks.len(), 2);
    for ack in &acks {
        assert_eq!(ack.payload.get("visibility"), Some(&json!([])), "ack missing visibility: []");
    }

    // Next wake is personal -> injects and consumes on clean turn.done.
    pp_ctx2.set_trusted("turn_store", personal_scope);
    pp_ctx2
        .dispatch_turn_event(Event::new("turn.start", json!({"turn": 2})), 2, &q, &stop)
        .await
        .unwrap();
    assert!(
        pp_ctx2.turn_state().messages.iter().any(|m| m.content.contains(PERSONAL_CKPT_CANARY)),
        "personal pre_promote checkpoint must inject on next personal turn: {:?}",
        pp_ctx2.turn_state().messages
    );
    pp_ctx2
        .dispatch_turn_event(Event::new("turn.done", json!({"turn": 2, "status": "completed"})), 2, &q, &stop)
        .await
        .unwrap();
    assert!(load_pre_promote_checkpoint(&personal_store, "lead").unwrap().unwrap().is_consumed());

    // 3. Shared primary pre_promote checkpoint never writes raw host paths (cwd/tape_path).
    let shared_store = in_memory_store();
    support::configure_swarm_store(&shared_store);
    let mut pp_sh = Context::new();
    impromptu_turn::install_host_hooks(&mut pp_sh);
    pp_sh.set_trusted(
        "stores",
        json!({
            "team-a": {
                "principal": "agent:alice--lead",
                "primary": true,
                "mode": "rw",
                "profile": "shared",
                "remote": true,
                "store_uid": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            }
        }),
    );
    let mut sh_cfg = make_pp_cfg(shared_store.clone());
    sh_cfg.principal = "alice--lead".into();
    let pp_sh_h = install_pre_promote_handler(&mut pp_sh, sh_cfg).unwrap();
    pp_sh.set_trusted("turn_store", team_scope);
    pp_sh.plugin_state_insert("tape", json!({"path": PERSONAL_TAPE_CANARY}));
    pp_sh
        .dispatch_turn_event(
            Event::new("turn.start", json!({"turn": 1, "cwd": PERSONAL_CWD_CANARY})),
            1,
            &q,
            &stop,
        )
        .await
        .unwrap();
    let sh_out = pp_sh_h
        .handle_event(&PrePromoteEvent {
            schema_version: PRE_PROMOTE_SCHEMA_VERSION,
            batch_id: 3,
            target_rev: 102,
            deadline_ms: shared_store.now_ms() + 60_000,
            emitted_at_ms: shared_store.now_ms(),
            active_agents: vec!["agent:alice--lead".into()],
        })
        .await
        .unwrap();
    assert!(matches!(sh_out, PrePromoteHandleOutcome::CheckpointSaved { .. }));
    let sh_rec = load_pre_promote_checkpoint(&shared_store, "alice--lead").unwrap().unwrap();
    assert_eq!(sh_rec.checkpoint.cwd, None);
    assert_eq!(sh_rec.checkpoint.tape_path, None);
    let sh_json = serde_json::to_string(&sh_rec).unwrap();
    assert!(
        !sh_json.contains("/home/") && !sh_json.contains("/var/lib/") && !sh_json.contains("/tmp/"),
        "host path leaked: {sh_json}"
    );
}

#[test]
fn m1_3d2_checkpoint_partition_path_traversal_and_load_validation() {
    use impromptu_swarm::checkpoint::{
        checkpoint_path_for_partition, checkpoint_path_in_state_dir,
        load_matching_checkpoint_for_partition, validate_partition_relative_key,
        CheckpointPartition,
    };
    use std::collections::BTreeMap;

    // Loopback PG primary (origin_remote = true, origin_profile = "personal") stays default (None).
    let pri_trusted = BTreeMap::from([
        (
            "stores".to_string(),
            json!({"personal": {"primary": true, "profile": "personal", "remote": true, "store_uid": "u1"}}),
        ),
        (
            "turn_store".to_string(),
            json!({
                "origin_alias": "personal",
                "origin_uid": "u1",
                "origin_profile": "personal",
                "origin_remote": true,
                "allowed_read": ["personal"],
                "allowed_write": ["personal"],
            }),
        ),
    ]);
    assert_eq!(CheckpointPartition::from_trusted(&pri_trusted).unwrap(), None);

    // Mismatched origin_uid fails closed.
    let mut bad_uid = pri_trusted;
    bad_uid.get_mut("turn_store").unwrap()["origin_uid"] = json!("u2");
    assert!(CheckpointPartition::from_trusted(&bad_uid).is_err());

    // Invalid partition segments and traversal keys fail closed.
    assert!(CheckpointPartition::new("../evil", "shared", "default").is_err());
    assert!(CheckpointPartition::new("team-a", "admin", "default").is_err());
    assert!(CheckpointPartition::new("team-a", "shared", "a/b").is_err());
    for bad in [
        "",
        " tape.jsonl",
        "/tmp/tape.jsonl",
        "/var/lib/host/tape.jsonl",
        "../tape.jsonl",
        "a/../tape.jsonl",
        "a\\tape.jsonl",
        "tape\0.jsonl",
        "a//tape.jsonl",
        "a/./tape.jsonl",
        "C:tape.jsonl",
        "dir/",
    ] {
        assert!(validate_partition_relative_key(bad).is_err(), "must reject {bad:?}");
    }
    assert_eq!(validate_partition_relative_key("tape.jsonl").unwrap(), "tape.jsonl");

    let dir = tempfile::tempdir().unwrap();
    let part = CheckpointPartition::new("team-a", "shared", "acl-1").unwrap();
    assert_eq!(
        checkpoint_path_for_partition(dir.path(), None).unwrap(),
        checkpoint_path_in_state_dir(dir.path())
    );
    let part_path = checkpoint_path_for_partition(dir.path(), Some(&part)).unwrap();
    assert_eq!(
        part_path,
        dir.path().join("partitions/team-a/shared/acl-1/pause_checkpoint.json")
    );

    let expect = CheckpointExpectation {
        principal: "alice--lead",
        role: "lead",
        scope_id: "s-1",
        trace_id: Some("tr-1"),
    };
    let valid = PauseCheckpoint {
        schema_version: PAUSE_CHECKPOINT_SCHEMA_VERSION,
        principal: "alice--lead".into(),
        role: "lead".into(),
        scope_id: "s-1".into(),
        trace_id: "tr-1".into(),
        partition_key: Some(part.key()),
        tape_path: Some("tape.jsonl".into()),
        ..Default::default()
    };
    write_checkpoint_atomic(&part_path, &valid).unwrap();
    assert!(matches!(
        load_matching_checkpoint_for_partition(&part_path, expect, Some(&part)),
        CheckpointLoad::Valid(_)
    ));
    // Default loader and sibling ACL partition reject it.
    assert!(matches!(load_matching_checkpoint(&part_path, expect), CheckpointLoad::Invalid(_)));
    let other = CheckpointPartition::new("team-a", "shared", "acl-2").unwrap();
    assert!(matches!(
        load_matching_checkpoint_for_partition(&part_path, expect, Some(&other)),
        CheckpointLoad::Invalid(_)
    ));

    // Shared checkpoints carrying traversal tape_path, cwd, or dirty_files fail closed on load.
    for bad_tp in ["/tmp/p.jsonl", "../p.jsonl", "a\\b.jsonl", "a\0b.jsonl", "partitions/personal/owner/default/tape.jsonl"] {
        let mut bad = valid.clone();
        bad.tape_path = Some(bad_tp.into());
        write_checkpoint_atomic(&part_path, &bad).unwrap();
        assert!(
            matches!(
                load_matching_checkpoint_for_partition(&part_path, expect, Some(&part)),
                CheckpointLoad::Invalid(_)
            ),
            "must reject tape_path {bad_tp:?}"
        );
    }
    let mut with_cwd = valid.clone();
    with_cwd.cwd = Some("/var/lib/host/repo".into());
    write_checkpoint_atomic(&part_path, &with_cwd).unwrap();
    assert!(matches!(
        load_matching_checkpoint_for_partition(&part_path, expect, Some(&part)),
        CheckpointLoad::Invalid(_)
    ));
    let mut with_dirty = valid;
    with_dirty.dirty_files = Some(vec!["secret.rs".into()]);
    write_checkpoint_atomic(&part_path, &with_dirty).unwrap();
    assert!(matches!(
        load_matching_checkpoint_for_partition(&part_path, expect, Some(&part)),
        CheckpointLoad::Invalid(_)
    ));
}
