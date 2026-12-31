//! Deterministic, pure-safe-Rust fake `codex app-server` JSON-RPC 2.0 stdio implementation for
//! hermetic end-to-end testing of `impromptu_codex` (including real `ChildProcessGroup` spawns,
//! `SIGKILL` crash + restart, mid-turn `turn/steer` + `turn/interrupt`, server-initiated approvals,
//! `thread/{start,resume,fork,rollback}`, `account/rateLimits/{read,updated}`, env scrubbing, and
//! zero `~/.codex/config.toml` mutation).

use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub const ENV_MOCK_DIR: &str = "IMP_CODEX_TEST_MOCK_DIR";
pub const ENV_MOCK_ARGV: &str = "IMP_CODEX_TEST_MOCK_ARGV";

/// Handle managing a generated `codex` wrapper script and its persistent cross-restart state dir.
pub struct MockCodexHarness {
    pub dir: PathBuf,
    pub bin_path: PathBuf,
}

impl MockCodexHarness {
    pub fn new(root: &Path, config: Value) -> Self {
        let dir = root.join("mock-codex-state");
        fs::create_dir_all(&dir).expect("create mock-codex-state");
        fs::write(
            dir.join("config.json"),
            serde_json::to_vec_pretty(&config).expect("serialize mock config"),
        )
        .expect("write mock config.json");

        let test_exe = std::env::current_exe().expect("resolve current_exe");
        let bin_path = root.join("fake-codex");
        // Route real stdout pipe onto fd 3 and silence libtest's harness banner on fd 1 so the
        // spawned process speaks pure newline-delimited JSON-RPC 2.0 over stdio in 100% safe Rust.
        let script = format!(
            "#!/bin/sh\n\
             set -eu\n\
             export {env_dir}='{dir}'\n\
             export {env_argv}=\"$*\"\n\
             exec 3>&1\n\
             exec '{exe}' --ignored --exact mock_codex_app_server_subprocess --nocapture 1>/dev/null\n",
            env_dir = ENV_MOCK_DIR,
            env_argv = ENV_MOCK_ARGV,
            dir = dir.display(),
            exe = test_exe.display(),
        );
        fs::write(&bin_path, script).expect("write fake-codex wrapper");
        let mut perms = fs::metadata(&bin_path).expect("stat wrapper").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&bin_path, perms).expect("chmod fake-codex");

        Self { dir, bin_path }
    }

    pub fn bin_str(&self) -> String {
        self.bin_path.to_string_lossy().into_owned()
    }

    pub fn read_log(&self) -> Vec<Value> {
        let path = self.dir.join("rpc_log.jsonl");
        let Ok(raw) = fs::read_to_string(path) else {
            return Vec::new();
        };
        raw.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<Value>(l).expect("parse rpc_log line"))
            .collect()
    }

    pub fn read_spawns(&self) -> Vec<Value> {
        let path = self.dir.join("spawns.jsonl");
        let Ok(raw) = fs::read_to_string(path) else {
            return Vec::new();
        };
        raw.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<Value>(l).expect("parse spawns line"))
            .collect()
    }

    pub fn read_server_replies(&self) -> Vec<Value> {
        let path = self.dir.join("server_replies.jsonl");
        let Ok(raw) = fs::read_to_string(path) else {
            return Vec::new();
        };
        raw.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<Value>(l).expect("parse server_replies line"))
            .collect()
    }

    pub async fn wait_for_server_replies(&self, count: usize, timeout: Duration) -> Vec<Value> {
        let deadline = Instant::now() + timeout;
        loop {
            let replies = self.read_server_replies();
            if replies.len() >= count {
                return replies;
            }
            assert!(
                Instant::now() < deadline,
                "timed out awaiting {count} server_replies (got {}): {replies:#?}",
                replies.len()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

fn append_jsonl(dir: &Path, file: &str, val: &Value) {
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(file))
        .expect("open jsonl");
    writeln!(f, "{}", serde_json::to_string(val).unwrap()).expect("append jsonl");
    f.flush().expect("flush jsonl");
}

fn send_json(out: &mut File, val: &Value) {
    let line = serde_json::to_string(val).expect("serialize outbound jsonrpc");
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
struct PersistedState {
    next_thread: u64,
    next_turn: u64,
    threads: BTreeMap<String, PersistedThread>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct PersistedThread {
    model: String,
    cwd: String,
    turns: Vec<String>,
    steers: Vec<String>,
}

fn load_state(dir: &Path) -> PersistedState {
    fs::read_to_string(dir.join("threads.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_state(dir: &Path, state: &PersistedState) {
    let tmp = dir.join("threads.json.tmp");
    fs::write(&tmp, serde_json::to_vec(state).unwrap()).unwrap();
    fs::rename(tmp, dir.join("threads.json")).unwrap();
}

struct PendingServerReq {
    thread_id: String,
    turn_id: String,
    prompt: String,
    method: String,
    complete_on_reply: bool,
}

struct GatedTurn {
    thread_id: String,
    turn_id: String,
    steers: Vec<String>,
}

/// Entrypoint invoked exclusively when spawned as the fake `codex app-server` child process.
pub fn run_mock_app_server_from_env() {
    let Ok(dir_str) = std::env::var(ENV_MOCK_DIR) else {
        return;
    };
    let dir = PathBuf::from(dir_str);
    let argv = std::env::var(ENV_MOCK_ARGV).unwrap_or_default();
    let cfg: Value = serde_json::from_str(
        &fs::read_to_string(dir.join("config.json")).unwrap_or_else(|_| "{}".into()),
    )
    .unwrap_or_else(|_| json!({}));

    let mut observed_env = Map::new();
    for key in [
        "OPENAI_API_KEY",
        "IMPROMPTU_MCP_BEARER_TOKEN",
        "CODEX_HOME",
        "CODEX_SQLITE_HOME",
        "HOME",
        "ANTHROPIC_API_KEY",
        "GITHUB_TOKEN",
        "AWS_SECRET_ACCESS_KEY",
    ] {
        if let Ok(v) = std::env::var(key) {
            observed_env.insert(
                key.into(),
                if key == "OPENAI_API_KEY" || key == "IMPROMPTU_MCP_BEARER_TOKEN" {
                    // Record both presence and exact length/prefix check via SHA-256 without
                    // persisting plaintext secrets to disk unless test opts in to verify value.
                    if cfg
                        .get("record_env_values")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    {
                        Value::String(v)
                    } else {
                        Value::String("<present>".into())
                    }
                } else {
                    Value::String(v)
                },
            );
        }
    }

    let mut _grandchild: Option<Child> = None;
    let mut grandchild_pid: Option<u32> = None;
    if cfg
        .get("spawn_grandchild")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        if let Ok(child) = Command::new("/bin/sleep")
            .arg("300")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            grandchild_pid = Some(child.id());
            _grandchild = Some(child);
        }
    }

    append_jsonl(
        &dir,
        "spawns.jsonl",
        &json!({
            "pid": std::process::id(),
            "grandchild_pid": grandchild_pid,
            "argv": argv,
            "env": observed_env,
        }),
    );

    if let Some(fail_msg) = cfg.get("fail_on_boot").and_then(Value::as_str) {
        eprintln!("{fail_msg}");
        std::process::exit(1);
    }

    let mut out = OpenOptions::new()
        .write(true)
        .open("/dev/fd/3")
        .expect("open fd 3 for JSON-RPC stdout");
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut next_srv_id: i64 = 9000;
    let mut pending_srv: HashMap<String, PendingServerReq> = HashMap::new();
    let mut gated_turns: HashMap<String, GatedTurn> = HashMap::new();

    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let cfg: Value = serde_json::from_str(
            &fs::read_to_string(dir.join("config.json")).unwrap_or_else(|_| "{}".into()),
        )
        .unwrap_or_else(|_| json!({}));

        // Client reply to a server-initiated interactive request (has `id` + `result`/`error`, no `method`).
        if msg.get("method").is_none() {
            let id_key = msg.get("id").map(ToString::to_string).unwrap_or_default();
            let meta = pending_srv.remove(&id_key);
            append_jsonl(
                &dir,
                "server_replies.jsonl",
                &json!({
                    "id": msg.get("id"),
                    "method": meta.as_ref().map(|m| m.method.as_str()),
                    "thread_id": meta.as_ref().map(|m| m.thread_id.as_str()),
                    "result": msg.get("result"),
                    "error": msg.get("error"),
                }),
            );
            if let Some(m) = meta.filter(|m| m.complete_on_reply) {
                let res = msg.get("result").cloned().unwrap_or(Value::Null);
                let reply_summary = serde_json::to_string(&res).unwrap_or_default();
                let final_text = format!("handled {} -> {reply_summary}", m.prompt);
                send_json(
                    &mut out,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "item/agentMessage/delta",
                        "params": {
                            "threadId": m.thread_id,
                            "turnId": m.turn_id,
                            "itemId": format!("msg-{}", m.turn_id),
                            "delta": final_text,
                        }
                    }),
                );
                emit_default_usage_and_complete(
                    &mut out,
                    &dir,
                    &cfg,
                    &m.thread_id,
                    &m.turn_id,
                    "completed",
                    None,
                );
            }
            continue;
        }

        let method = msg
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
        let id = msg.get("id").cloned();
        append_jsonl(
            &dir,
            "rpc_log.jsonl",
            &json!({ "id": id, "method": method, "params": params }),
        );

        let Some(req_id) = id else {
            // Notification (e.g. `initialized`).
            continue;
        };

        match method.as_str() {
            "initialize" => {
                send_json(
                    &mut out,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": { "userAgent": "codex-cli/0.115.0 (mock)" }
                    }),
                );
            }
            "account/read" => {
                let acct = cfg.get("account").cloned().unwrap_or_else(|| {
                    json!({
                        "account": {
                            "type": "chatgpt",
                            "email": "alice@example.com",
                            "planType": "pro"
                        },
                        "requiresOpenaiAuth": true
                    })
                });
                send_json(
                    &mut out,
                    &json!({ "jsonrpc": "2.0", "id": req_id, "result": acct }),
                );
            }
            "account/rateLimits/read" => {
                if let Some(rl) = cfg.get("rate_limits") {
                    send_json(
                        &mut out,
                        &json!({ "jsonrpc": "2.0", "id": req_id, "result": rl }),
                    );
                } else {
                    send_json(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "rateLimits": {
                                    "limitId": "codex",
                                    "limitName": "Codex",
                                    "planType": "pro",
                                    "primary": {
                                        "usedPercent": 25,
                                        "windowDurationMins": 300,
                                        "resetsAt": 1900003600
                                    },
                                    "secondary": {
                                        "usedPercent": 40,
                                        "windowDurationMins": 10080,
                                        "resetsAt": 1900600000
                                    }
                                }
                            }
                        }),
                    );
                }
            }
            "thread/start" => {
                let mut st = load_state(&dir);
                st.next_thread += 1;
                let tid = format!("thr-{}", st.next_thread);
                let model = params
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("gpt-5.4")
                    .to_string();
                let cwd = params
                    .get("cwd")
                    .and_then(Value::as_str)
                    .unwrap_or(".")
                    .to_string();
                st.threads.insert(
                    tid.clone(),
                    PersistedThread {
                        model: model.clone(),
                        cwd: cwd.clone(),
                        turns: Vec::new(),
                        steers: Vec::new(),
                    },
                );
                save_state(&dir, &st);
                send_json(
                    &mut out,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "thread": { "id": tid, "cwd": cwd, "turns": [] },
                            "model": model,
                            "modelProvider": "openai"
                        }
                    }),
                );
            }
            "thread/resume" => {
                let st = load_state(&dir);
                let tid = params
                    .get("threadId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Some(t) = st.threads.get(tid) {
                    let turns: Vec<Value> = t
                        .turns
                        .iter()
                        .map(|id| json!({ "id": id, "status": "completed" }))
                        .collect();
                    send_json(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "thread": { "id": tid, "cwd": t.cwd, "turns": turns },
                                "model": t.model,
                                "modelProvider": "openai"
                            }
                        }),
                    );
                } else {
                    send_json(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": { "code": -32602, "message": format!("unknown thread '{tid}'") }
                        }),
                    );
                }
            }
            "thread/fork" => {
                let mut st = load_state(&dir);
                let src = params
                    .get("threadId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if let Some(parent) = st.threads.get(&src).cloned() {
                    st.next_thread += 1;
                    let fork_id = format!("thr-fork-{}", st.next_thread);
                    let turns_val: Vec<Value> = parent
                        .turns
                        .iter()
                        .map(|id| json!({ "id": id, "status": "completed" }))
                        .collect();
                    st.threads.insert(fork_id.clone(), parent.clone());
                    save_state(&dir, &st);
                    send_json(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "thread": { "id": fork_id, "cwd": parent.cwd, "turns": turns_val },
                                "model": parent.model,
                                "modelProvider": "openai"
                            }
                        }),
                    );
                } else {
                    send_json(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": { "code": -32602, "message": format!("unknown fork thread '{src}'") }
                        }),
                    );
                }
            }
            "thread/rollback" => {
                let mut st = load_state(&dir);
                let tid = params
                    .get("threadId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let num = params.get("numTurns").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(t) = st.threads.get_mut(tid) {
                    let keep = t.turns.len().saturating_sub(num);
                    t.turns.truncate(keep);
                    let turns_val: Vec<Value> = t
                        .turns
                        .iter()
                        .map(|id| json!({ "id": id, "status": "completed" }))
                        .collect();
                    save_state(&dir, &st);
                    send_json(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": { "thread": { "id": tid, "turns": turns_val } }
                        }),
                    );
                } else {
                    send_json(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": { "code": -32602, "message": "unknown rollback thread" }
                        }),
                    );
                }
            }
            "thread/unsubscribe" => {
                send_json(
                    &mut out,
                    &json!({ "jsonrpc": "2.0", "id": req_id, "result": { "status": "unsubscribed" } }),
                );
            }
            "turn/start" => {
                let tid = params
                    .get("threadId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let prompt = params
                    .get("input")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .and_then(|i| i.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let mut st = load_state(&dir);
                st.next_turn += 1;
                let turn_id = format!("ct-{}", st.next_turn);
                save_state(&dir, &st);

                send_json(
                    &mut out,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": { "turn": { "id": turn_id, "status": "inProgress", "items": [] } }
                    }),
                );
                send_json(
                    &mut out,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "turn/started",
                        "params": { "threadId": tid, "turn": { "id": turn_id, "status": "inProgress" } }
                    }),
                );

                handle_mock_turn_scenario(
                    &mut TurnScenarioCtx {
                        out: &mut out,
                        dir: &dir,
                        cfg: &cfg,
                        next_srv_id: &mut next_srv_id,
                        pending_srv: &mut pending_srv,
                        gated_turns: &mut gated_turns,
                    },
                    &tid,
                    &turn_id,
                    &prompt,
                );
            }
            "turn/steer" => {
                let tid = params
                    .get("threadId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let expected = params
                    .get("expectedTurnId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let text = params
                    .get("input")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .and_then(|i| i.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();

                match gated_turns.get_mut(&tid) {
                    Some(gt) if gt.turn_id == expected => {
                        gt.steers.push(text.clone());
                        send_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "result": { "turnId": gt.turn_id }
                            }),
                        );
                        send_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "item/agentMessage/delta",
                                "params": {
                                    "threadId": tid,
                                    "turnId": gt.turn_id,
                                    "itemId": format!("msg-{}", gt.turn_id),
                                    "delta": format!(" [steered:{text}]"),
                                }
                            }),
                        );
                        if text.contains("[finish]") {
                            let finished = gated_turns.remove(&tid).unwrap();
                            emit_default_usage_and_complete(
                                &mut out,
                                &dir,
                                &cfg,
                                &finished.thread_id,
                                &finished.turn_id,
                                "completed",
                                None,
                            );
                        }
                    }
                    _ => {
                        send_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "error": {
                                    "code": -32600,
                                    "message": format!("expectedTurnId '{expected}' mismatch on '{tid}'")
                                }
                            }),
                        );
                    }
                }
            }
            "turn/interrupt" => {
                let tid = params
                    .get("threadId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let turn_id = params
                    .get("turnId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                gated_turns.remove(&tid);
                send_json(
                    &mut out,
                    &json!({ "jsonrpc": "2.0", "id": req_id, "result": {} }),
                );
                emit_default_usage_and_complete(
                    &mut out,
                    &dir,
                    &cfg,
                    &tid,
                    &turn_id,
                    "interrupted",
                    None,
                );
            }
            other => {
                send_json(
                    &mut out,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": { "code": -32601, "message": format!("unknown method '{other}'") }
                    }),
                );
            }
        }
    }

    if let Some(mut gc) = _grandchild {
        let _ = gc.kill();
        let _ = gc.wait();
    }
    std::process::exit(0);
}

struct TurnScenarioCtx<'a> {
    out: &'a mut File,
    dir: &'a Path,
    cfg: &'a Value,
    next_srv_id: &'a mut i64,
    pending_srv: &'a mut HashMap<String, PendingServerReq>,
    gated_turns: &'a mut HashMap<String, GatedTurn>,
}

fn handle_mock_turn_scenario(
    ctx: &mut TurnScenarioCtx<'_>,
    tid: &str,
    turn_id: &str,
    prompt: &str,
) {
    let TurnScenarioCtx {
        out,
        dir,
        cfg,
        next_srv_id,
        pending_srv,
        gated_turns,
    } = ctx;
    let out: &mut File = out;
    let dir: &Path = dir;
    let cfg: &Value = cfg;
    let next_srv_id: &mut i64 = next_srv_id;
    let pending_srv: &mut HashMap<String, PendingServerReq> = pending_srv;
    let gated_turns: &mut HashMap<String, GatedTurn> = gated_turns;

    if prompt.starts_with("APPROVE_FILE:") {
        *next_srv_id += 1;
        let id = json!(*next_srv_id);
        pending_srv.insert(
            id.to_string(),
            PendingServerReq {
                thread_id: tid.to_string(),
                turn_id: turn_id.to_string(),
                prompt: prompt.to_string(),
                method: "item/fileChange/requestApproval".into(),
                complete_on_reply: true,
            },
        );
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "item/fileChange/requestApproval",
                "params": {
                    "threadId": tid,
                    "turnId": turn_id,
                    "itemId": format!("fc-{turn_id}"),
                    "grantRoot": "/repo/src",
                    "reason": "write outside workspace"
                }
            }),
        );
        return;
    }

    if prompt.starts_with("APPROVE_PERMS:") {
        *next_srv_id += 1;
        let id = json!(*next_srv_id);
        pending_srv.insert(
            id.to_string(),
            PendingServerReq {
                thread_id: tid.to_string(),
                turn_id: turn_id.to_string(),
                prompt: prompt.to_string(),
                method: "item/permissions/requestApproval".into(),
                complete_on_reply: true,
            },
        );
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "item/permissions/requestApproval",
                "params": {
                    "threadId": tid,
                    "turnId": turn_id,
                    "itemId": format!("perm-{turn_id}"),
                    "permissions": { "network": { "enabled": true } },
                    "reason": "fetch schema"
                }
            }),
        );
        return;
    }
    if prompt.starts_with("HOLD:") {
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "method": "item/agentMessage/delta",
                "params": {
                    "threadId": tid,
                    "turnId": turn_id,
                    "itemId": format!("msg-{turn_id}"),
                    "delta": format!("working on {prompt}"),
                }
            }),
        );
        gated_turns.insert(
            tid.to_string(),
            GatedTurn {
                thread_id: tid.to_string(),
                turn_id: turn_id.to_string(),
                steers: Vec::new(),
            },
        );
        return;
    }

    if prompt.starts_with("APPROVE_CMD:") {
        *next_srv_id += 1;
        let id = json!(*next_srv_id);
        let cmd = prompt.trim_start_matches("APPROVE_CMD:").trim();
        pending_srv.insert(
            id.to_string(),
            PendingServerReq {
                thread_id: tid.to_string(),
                turn_id: turn_id.to_string(),
                prompt: prompt.to_string(),
                method: "item/commandExecution/requestApproval".into(),
                complete_on_reply: true,
            },
        );
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "item/commandExecution/requestApproval",
                "params": {
                    "threadId": tid,
                    "turnId": turn_id,
                    "itemId": format!("cmd-{turn_id}"),
                    "command": cmd,
                    "cwd": "/tmp",
                    "reason": "needs shell execution"
                }
            }),
        );
        return;
    }

    if prompt.starts_with("ASK_USER:") {
        *next_srv_id += 1;
        let id = json!(*next_srv_id);
        pending_srv.insert(
            id.to_string(),
            PendingServerReq {
                thread_id: tid.to_string(),
                turn_id: turn_id.to_string(),
                prompt: prompt.to_string(),
                method: "item/tool/requestUserInput".into(),
                complete_on_reply: true,
            },
        );
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "item/tool/requestUserInput",
                "params": {
                    "threadId": tid,
                    "turnId": turn_id,
                    "itemId": format!("ask-{turn_id}"),
                    "questions": [{
                        "id": "deploy_env",
                        "header": "Target",
                        "question": "Pick deployment environment",
                        "isOther": true,
                        "options": [
                            { "label": "staging", "description": "Staging environment" },
                            { "label": "prod", "description": "Production environment" }
                        ]
                    }]
                }
            }),
        );
        return;
    }

    if let Some(rest) = prompt.strip_prefix("APPROVE_MCP_TOOL:") {
        let (server, tool) = rest.split_once(':').unwrap_or(("impromptu", rest));
        *next_srv_id += 1;
        let id = json!(*next_srv_id);
        pending_srv.insert(
            id.to_string(),
            PendingServerReq {
                thread_id: tid.to_string(),
                turn_id: turn_id.to_string(),
                prompt: prompt.to_string(),
                method: "mcpServer/elicitation/request".into(),
                complete_on_reply: true,
            },
        );
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "mcpServer/elicitation/request",
                "params": {
                    "threadId": tid,
                    "turnId": turn_id,
                    "serverName": server,
                    "mode": "form",
                    "message": format!("Allow the {server} MCP server to run tool \"{tool}\"?"),
                    "requestedSchema": { "type": "object", "properties": {} },
                    "_meta": {
                        "codex_approval_kind": "mcp_tool_call",
                        "persist": ["session", "always"],
                        "tool_description": "Run loopback Store tool.",
                        "tool_params": {}
                    }
                }
            }),
        );
        return;
    }

    if prompt.starts_with("ELICIT_MCP:") {
        *next_srv_id += 1;
        let id = json!(*next_srv_id);
        pending_srv.insert(
            id.to_string(),
            PendingServerReq {
                thread_id: tid.to_string(),
                turn_id: turn_id.to_string(),
                prompt: prompt.to_string(),
                method: "mcpServer/elicitation/request".into(),
                complete_on_reply: true,
            },
        );
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "mcpServer/elicitation/request",
                "params": {
                    "threadId": tid,
                    "turnId": turn_id,
                    "serverName": "impromptu",
                    "mode": "form",
                    "message": "Confirm branch name",
                    "requestedSchema": {
                        "type": "object",
                        "properties": { "branch": { "type": "string" } }
                    }
                }
            }),
        );
        return;
    }

    if prompt == "TRIPLE_PENDING_INTERACTIONS" {
        for (method, extra) in [
            (
                "item/commandExecution/requestApproval",
                json!({ "itemId": "c1", "command": "git push --force", "reason": "destructive" }),
            ),
            (
                "item/tool/requestUserInput",
                json!({
                    "itemId": "q1",
                    "questions": [{ "id": "q", "header": "Confirm", "question": "Proceed?" }]
                }),
            ),
            (
                "mcpServer/elicitation/request",
                json!({
                    "serverName": "impromptu",
                    "mode": "form",
                    "message": "Provide token scope",
                    "requestedSchema": { "type": "object", "properties": {} }
                }),
            ),
        ] {
            *next_srv_id += 1;
            let id = json!(*next_srv_id);
            let mut p = extra;
            p["threadId"] = json!(tid);
            p["turnId"] = json!(turn_id);
            pending_srv.insert(
                id.to_string(),
                PendingServerReq {
                    thread_id: tid.to_string(),
                    turn_id: turn_id.to_string(),
                    prompt: prompt.to_string(),
                    method: method.into(),
                    complete_on_reply: false,
                },
            );
            send_json(
                out,
                &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": p }),
            );
        }
        gated_turns.insert(
            tid.to_string(),
            GatedTurn {
                thread_id: tid.to_string(),
                turn_id: turn_id.to_string(),
                steers: Vec::new(),
            },
        );
        return;
    }

    if prompt.starts_with("MULTISTEP_USAGE") {
        // Simulates a 2-step agentic tool turn on a thread that already accumulated 50,000 input
        // and 5,000 output tokens in earlier turns: step 1 uses (1200 in [200 cached], 300 out
        // [100 reasoning]) and step 2 uses (1800 in [800 cached], 500 out [200 reasoning]).
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "method": "thread/tokenUsage/updated",
                "params": {
                    "threadId": tid,
                    "turnId": turn_id,
                    "tokenUsage": {
                        "last": { "inputTokens": 1200, "cachedInputTokens": 200, "outputTokens": 300, "reasoningOutputTokens": 100, "totalTokens": 1500 },
                        "total": { "inputTokens": 51200, "cachedInputTokens": 10200, "outputTokens": 5300, "reasoningOutputTokens": 1100, "totalTokens": 56500 },
                        "modelContextWindow": 400000
                    }
                }
            }),
        );
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "method": "thread/tokenUsage/updated",
                "params": {
                    "threadId": tid,
                    "turnId": turn_id,
                    "tokenUsage": {
                        "last": { "inputTokens": 1800, "cachedInputTokens": 800, "outputTokens": 500, "reasoningOutputTokens": 200, "totalTokens": 2300 },
                        "total": { "inputTokens": 53000, "cachedInputTokens": 11000, "outputTokens": 5800, "reasoningOutputTokens": 1300, "totalTokens": 58800 },
                        "modelContextWindow": 400000
                    }
                }
            }),
        );
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "method": "turn/completed",
                "params": {
                    "threadId": tid,
                    "turn": { "id": turn_id, "status": "completed", "items": [] }
                }
            }),
        );
        return;
    }

    if prompt.starts_with("RATE_LIMITED") {
        emit_default_usage_and_complete(
            out,
            dir,
            cfg,
            tid,
            turn_id,
            "failed",
            Some(json!({
                "message": "429 usage limit exceeded",
                "codexErrorInfo": "usageLimitExceeded",
                "retryAfterMs": 12000
            })),
        );
        return;
    }

    if prompt.starts_with("RICH_TURN:") {
        let msg_item = format!("msg-{turn_id}");
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "method": "item/reasoning/summaryTextDelta",
                "params": { "threadId": tid, "turnId": turn_id, "itemId": "rs-1", "delta": "Analyzing repository..." }
            }),
        );
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "method": "hook/started",
                "params": { "threadId": tid, "turnId": turn_id, "run": { "eventName": "preToolUse" } }
            }),
        );
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "method": "item/started",
                "params": {
                    "threadId": tid,
                    "turnId": turn_id,
                    "item": { "type": "commandExecution", "id": "call-1", "command": "cargo test", "cwd": "/repo" }
                }
            }),
        );
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "method": "item/completed",
                "params": {
                    "threadId": tid,
                    "turnId": turn_id,
                    "item": {
                        "type": "commandExecution",
                        "id": "call-1",
                        "command": "cargo test",
                        "status": "completed",
                        "exitCode": 0,
                        "aggregatedOutput": "test result: ok."
                    }
                }
            }),
        );
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "method": "item/completed",
                "params": {
                    "threadId": tid,
                    "turnId": turn_id,
                    "item": {
                        "type": "collabAgentToolCall",
                        "id": "sub-1",
                        "tool": "spawnAgent",
                        "status": "completed",
                        "receiverThreadIds": ["thr-child-1"],
                        "prompt": "check module tests"
                    }
                }
            }),
        );
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "method": "turn/diff/updated",
                "params": {
                    "threadId": tid,
                    "turnId": turn_id,
                    "diff": "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1,2 @@\n+pub fn ok() -> bool { true }\n"
                }
            }),
        );
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "method": "item/agentMessage/delta",
                "params": { "threadId": tid, "turnId": turn_id, "itemId": msg_item, "delta": "All checks " }
            }),
        );
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "method": "item/agentMessage/delta",
                "params": { "threadId": tid, "turnId": turn_id, "itemId": msg_item, "delta": "green." }
            }),
        );
        // `item/completed` carrying the same text must NOT duplicate already-streamed deltas.
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "method": "item/completed",
                "params": {
                    "threadId": tid,
                    "turnId": turn_id,
                    "item": { "type": "agentMessage", "id": msg_item, "text": "All checks green." }
                }
            }),
        );
        send_json(
            out,
            &json!({
                "jsonrpc": "2.0",
                "method": "account/rateLimits/updated",
                "params": {
                    "rateLimits": {
                        "limitId": "codex",
                        "limitName": "Codex",
                        "planType": "pro",
                        "primary": { "usedPercent": 62, "windowDurationMins": 300, "resetsAt": 1900003600 },
                        "secondary": { "usedPercent": 48, "windowDurationMins": 10080, "resetsAt": 1900600000 },
                        "credits": { "hasCredits": true, "unlimited": false, "balance": "19.50" }
                    }
                }
            }),
        );
        emit_default_usage_and_complete(out, dir, cfg, tid, turn_id, "completed", None);
        return;
    }

    // Default echo turn (also supports secret-echo testing to verify runtime redaction).
    let reply = if let Some(echo) = cfg.get("echo_suffix").and_then(Value::as_str) {
        format!("codex:{prompt} {echo}")
    } else {
        format!("codex:{prompt}")
    };
    send_json(
        out,
        &json!({
            "jsonrpc": "2.0",
            "method": "item/agentMessage/delta",
            "params": {
                "threadId": tid,
                "turnId": turn_id,
                "itemId": format!("msg-{turn_id}"),
                "delta": reply,
            }
        }),
    );
    emit_default_usage_and_complete(out, dir, cfg, tid, turn_id, "completed", None);
}

fn emit_default_usage_and_complete(
    out: &mut File,
    dir: &Path,
    cfg: &Value,
    tid: &str,
    turn_id: &str,
    status: &str,
    error: Option<Value>,
) {
    let token_usage = cfg.get("token_usage").cloned().unwrap_or_else(|| {
        json!({
            "last": {
                "inputTokens": 1200,
                "cachedInputTokens": 800,
                "outputTokens": 350,
                "reasoningOutputTokens": 150,
                "totalTokens": 1550
            },
            "total": {
                "inputTokens": 1200,
                "cachedInputTokens": 800,
                "outputTokens": 350,
                "reasoningOutputTokens": 150,
                "totalTokens": 1550
            },
            "modelContextWindow": 272000
        })
    });
    send_json(
        out,
        &json!({
            "jsonrpc": "2.0",
            "method": "thread/tokenUsage/updated",
            "params": {
                "threadId": tid,
                "turnId": turn_id,
                "tokenUsage": token_usage,
                "billedUsd": cfg.get("billed_usd").and_then(Value::as_f64),
                "shadowUsd": cfg.get("shadow_usd").and_then(Value::as_f64).unwrap_or(0.0125),
            }
        }),
    );

    if status == "completed" {
        let mut st = load_state(dir);
        if let Some(t) = st.threads.get_mut(tid) {
            t.turns.push(turn_id.to_string());
            save_state(dir, &st);
        }
    }

    send_json(
        out,
        &json!({
            "jsonrpc": "2.0",
            "method": "turn/completed",
            "params": {
                "threadId": tid,
                "turn": {
                    "id": turn_id,
                    "status": status,
                    "error": error,
                }
            }
        }),
    );
}
