//! Pure-Rust hermetic mock ACP v1 JSON-RPC 2.0 stdio server used by `tests/acp_test.rs`.
//!
//! Invoked when `IMPROMPTU_FAKE_ACP_MODE` is set in the child environment, speaking strict single-
//! line NDJSON JSON-RPC 2.0 on stdin/stdout (plus deterministic fault-injection scenarios).

use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io::{self, BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

pub const ENV_MODE: &str = "IMPROMPTU_FAKE_ACP_MODE";
pub const ENV_CAPS: &str = "IMPROMPTU_FAKE_ACP_CAPS";
pub const ENV_LOG: &str = "IMPROMPTU_FAKE_ACP_LOG";
pub const ENV_PIDS: &str = "IMPROMPTU_FAKE_ACP_PIDS";

fn append_log(entry: &Value) {
    let Ok(path) = std::env::var(ENV_LOG) else {
        return;
    };
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        if let Ok(s) = serde_json::to_string(entry) {
            let _ = writeln!(f, "{s}");
            let _ = f.flush();
        }
    }
}

fn maybe_record_pids_and_spawn_grandchild() {
    let Ok(path) = std::env::var(ENV_PIDS) else {
        return;
    };
    let leader = std::process::id();
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return,
    };
    // Spawn a long-lived grandchild in our SAME process group so tests verify full PGID teardown.
    let grandchild = Command::new(exe)
        .env(ENV_MODE, "grandchild_sleep")
        .env_remove(ENV_PIDS)
        .env_remove(ENV_LOG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok();
    let gc_pid = grandchild.as_ref().map_or(0, std::process::Child::id);
    // Intentionally forget Child handle so only PGID cleanup (not variable drop) controls lifetime;
    // the kernel reaps or reparents once the leader and grandchild both receive PGID signals.
    std::mem::forget(grandchild);
    let _ = std::fs::write(path, format!("{leader}\n{gc_pid}\n"));
}

fn write_line(out: &mut impl Write, v: &Value) {
    if let Ok(s) = serde_json::to_string(v) {
        let _ = writeln!(out, "{s}");
        let _ = out.flush();
    }
}

fn write_raw(out: &mut impl Write, s: &str) {
    let _ = writeln!(out, "{s}");
    let _ = out.flush();
}

fn send_update(out: &mut impl Write, sid: &str, update: Value) {
    write_line(
        out,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": update,
            }
        }),
    );
}

fn parse_caps() -> BTreeSet<String> {
    std::env::var(ENV_CAPS)
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn run(mode: &str) {
    if mode == "grandchild_sleep" {
        thread::sleep(Duration::from_secs(120));
        return;
    }

    maybe_record_pids_and_spawn_grandchild();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut env_snapshot = serde_json::Map::new();
    for k in [
        "MUSE_EXPERIMENTAL_ACP",
        "MY_ACP_MODE",
        "PLUGIN_BASE_ENV",
        "PROFILE_BASE_ENV",
        "SHARED_ENV",
        "AGENT_ONLY_ENV",
        "IMPROMPTU_TEST_SAFE_TOKEN",
        "OOP_PLUGIN_ENV",
        "OOP_PROFILE_ENV",
        "OOP_SHARED",
    ] {
        env_snapshot.insert(
            k.to_string(),
            std::env::var(k)
                .ok()
                .map_or(serde_json::Value::Null, serde_json::Value::String),
        );
    }
    env_snapshot.insert(
        "GEMINI_API_KEY_PRESENT".into(),
        json!(std::env::var("GEMINI_API_KEY").is_ok()),
    );
    env_snapshot.insert(
        "SUPER_SECRET_TOKEN_PRESENT".into(),
        json!(std::env::var("SUPER_SECRET_TOKEN").is_ok()),
    );
    let cwd = std::env::current_dir()
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    append_log(&json!({
        "event": "startup",
        "mode": mode,
        "pid": std::process::id(),
        "args": args,
        "cwd": cwd,
        "env": env_snapshot,
    }));

    let caps = parse_caps();
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut out = stdout.lock();
    let mut next_sess: u64 = 1;
    let mut next_server_req: u64 = 500;
    let mut authenticated_api_key = false;
    let mut line = String::new();

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(frame) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        append_log(&json!({ "event": "recv", "frame": frame }));

        let Some(method) = frame.get("method").and_then(Value::as_str) else {
            continue;
        };
        let id = frame.get("id").cloned();
        let params = frame.get("params").cloned().unwrap_or(Value::Null);

        match method {
            "initialize" => {
                let Some(id) = id else { continue };
                match mode {
                    "garbage_init" => {
                        write_raw(&mut out, "<<<NOT VALID ACP JSON>>>");
                        thread::sleep(Duration::from_secs(30));
                        return;
                    }
                    "hang_init" => {
                        thread::sleep(Duration::from_secs(60));
                        return;
                    }
                    "version_2" => {
                        write_line(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "protocolVersion": 2, "agentCapabilities": {}, "authMethods": [] }
                            }),
                        );
                        continue;
                    }
                    "version_0" => {
                        write_line(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "protocolVersion": 0, "agentCapabilities": {}, "authMethods": [] }
                            }),
                        );
                        continue;
                    }
                    "version_str" => {
                        write_line(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "protocolVersion": "1.0", "agentCapabilities": {}, "authMethods": [] }
                            }),
                        );
                        continue;
                    }
                    "init_rpc_error" => {
                        write_line(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": {
                                    "code": -32602,
                                    "message": "initialize rejected: invalid clientCapabilities"
                                }
                            }),
                        );
                        continue;
                    }
                    _ => {}
                }

                let mut session_caps = serde_json::Map::new();
                if caps.contains("resume") {
                    session_caps.insert("resume".into(), json!({}));
                }
                if caps.contains("fork") {
                    session_caps.insert("fork".into(), json!({}));
                }
                if caps.contains("close") {
                    session_caps.insert("close".into(), json!({}));
                }
                if caps.contains("sysprompt") {
                    session_caps.insert("systemPrompt".into(), json!({ "append": true }));
                }
                let mut agent_caps = json!({
                    "loadSession": !caps.contains("no_load"),
                    "promptCapabilities": { "image": true, "audio": false, "embeddedContext": true },
                    "mcpCapabilities": { "http": caps.contains("http"), "sse": false },
                    "sessionCapabilities": Value::Object(session_caps),
                });
                if caps.contains("quota") {
                    agent_caps["quota"] = json!({});
                }
                write_line(
                    &mut out,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": 1,
                            "agentCapabilities": agent_caps,
                            "authMethods": if mode == "auth_required_then_api_key" {
                                json!([
                                    { "id": "oauth-personal", "name": "Sign in with OAuth" },
                                    { "id": "gemini-api-key", "name": "Use Gemini API key" }
                                ])
                            } else {
                                json!([
                                    { "id": "oauth-personal", "name": "Sign in with OAuth" },
                                    { "id": "api-key", "name": "Use API key" }
                                ])
                            },
                            "agentInfo": {
                                "name": "fake-acp-agent",
                                "title": "Fake ACP v1 Agent",
                                "version": "1.0.0"
                            }
                        }
                    }),
                );
            }
            "authenticate" => {
                let Some(id) = id else { continue };
                let method_id = params
                    .get("methodId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let has_env_key = std::env::var("GEMINI_API_KEY")
                    .ok()
                    .is_some_and(|v| !v.trim().is_empty());
                if method_id == "gemini-api-key" && has_env_key {
                    authenticated_api_key = true;
                    write_line(
                        &mut out,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                    );
                } else {
                    write_line(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32000, "message": format!("unsupported auth method '{method_id}' or missing GEMINI_API_KEY") }
                        }),
                    );
                }
            }
            "session/new" => {
                let Some(id) = id else { continue };
                if mode == "auth_required_new"
                    || (mode == "auth_required_then_api_key" && !authenticated_api_key)
                {
                    write_line(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32000, "message": "Authentication required" }
                        }),
                    );
                    continue;
                }
                let sid = if caps.contains("fixed_sid") {
                    "shared-acp-sid".to_string()
                } else {
                    let n = next_sess;
                    next_sess += 1;
                    format!("acp-sess-{n}")
                };
                let mut res = json!({ "sessionId": sid });
                if caps.contains("config_opts") {
                    res["configOptions"] = json!([
                        { "id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "default", "options": [] },
                        { "id": "thought_level", "name": "Thinking", "category": "thought_level", "type": "select", "currentValue": "medium", "options": [] }
                    ]);
                }
                write_line(
                    &mut out,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": res }),
                );
            }
            "session/load" => {
                let Some(id) = id else { continue };
                let sid = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                // Per ACP v1 spec, replay prior history chunks BEFORE returning LoadSessionResponse.
                send_update(
                    &mut out,
                    &sid,
                    json!({
                        "sessionUpdate": "agent_message_chunk",
                        "content": { "type": "text", "text": "replayed-history-should-not-leak" }
                    }),
                );
                write_line(
                    &mut out,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                );
            }
            "session/resume" => {
                let Some(id) = id else { continue };
                write_line(
                    &mut out,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                );
            }
            "session/fork" => {
                let Some(id) = id else { continue };
                let parent = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let forked = format!("{parent}-fork-{next_sess}");
                next_sess += 1;
                write_line(
                    &mut out,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": { "sessionId": forked } }),
                );
            }
            "session/close" | "session/set_mode" => {
                let Some(id) = id else { continue };
                write_line(
                    &mut out,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                );
            }
            "session/set_config_option" => {
                let Some(id) = id else { continue };
                write_line(
                    &mut out,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": { "configOptions": [] } }),
                );
            }
            "quota/status" => {
                let Some(id) = id else { continue };
                write_line(
                    &mut out,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "pools": [{
                                "poolId": "primary",
                                "label": "ACP Rolling Window",
                                "meters": [{
                                    "meterId": "window_5h",
                                    "label": "5h Rolling",
                                    "usedPercent": 25.0,
                                    "used": 250.0,
                                    "limit": 1000.0,
                                    "unit": "requests",
                                    "windowMs": 18_000_000,
                                    "resetsAtMs": 1_800_000_000_000_i64
                                }]
                            }]
                        }
                    }),
                );
            }
            "session/prompt" => {
                let Some(id) = id else { continue };
                let sid = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let prompt = params
                    .get("prompt")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.first())
                    .and_then(|b| b.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                handle_prompt(
                    &mut reader,
                    &mut out,
                    &mut next_server_req,
                    id,
                    &sid,
                    &prompt,
                );
            }
            _ => {
                if let Some(id) = id {
                    write_line(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32601, "message": format!("unknown method {method}") }
                        }),
                    );
                }
            }
        }
    }
}

fn handle_prompt(
    reader: &mut impl BufRead,
    out: &mut impl Write,
    next_server_req: &mut u64,
    id: Value,
    sid: &str,
    prompt: &str,
) {
    let cmd = prompt.lines().next().unwrap_or(prompt);
    match cmd {
        "stream_full" => {
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "agent_thought_chunk",
                    "messageId": "thought-1",
                    "content": { "type": "text", "text": "inspecting workspace..." }
                }),
            );
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": "tc-1",
                    "title": "Edit src/lib.rs",
                    "name": "edit_file",
                    "kind": "edit",
                    "status": "pending",
                    "rawInput": { "path": "src/lib.rs" }
                }),
            );
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "tc-1",
                    "status": "in_progress"
                }),
            );
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "tc-1",
                    "status": "completed",
                    "content": [{
                        "type": "diff",
                        "path": "src/lib.rs",
                        "oldText": "pub fn answer() -> u32 {\n    41\n}\n",
                        "newText": "pub fn answer() -> u32 {\n    42\n}\npub fn extra() {}\n"
                    }],
                    "rawOutput": { "applied": true }
                }),
            );
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "subagent_update",
                    "sessionId": "sub-1",
                    "title": "verifier",
                    "description": "all checks green",
                    "state": "completed"
                }),
            );
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "compaction_update",
                    "status": "completed",
                    "trigger": "auto"
                }),
            );
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": "msg-1",
                    "content": { "type": "text", "text": "Hello from " }
                }),
            );
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": "msg-1",
                    "content": { "type": "text", "text": "ACP v1!" }
                }),
            );
            write_line(
                out,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "stopReason": "end_turn",
                        "usage": {
                            "inputTokens": 1200,
                            "cachedReadTokens": 800,
                            "cachedWriteTokens": 100,
                            "outputTokens": 350,
                            "thoughtTokens": 150,
                            "totalTokens": 1550
                        },
                        "_meta": {
                            "model": "gemini-2.5-pro",
                            "requestId": "acp-req-001",
                            "cost": { "amount": 0.05, "currency": "USD" }
                        }
                    }
                }),
            );
        }
        "ask_perm_edit" | "ask_perm_exec" | "ask_perm_allow_only" => {
            let req_id = *next_server_req;
            *next_server_req += 1;
            let (kind, tool_name, options) = match cmd {
                "ask_perm_exec" => (
                    "execute",
                    "run_shell",
                    json!([
                        { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
                        { "optionId": "allow_always", "name": "Always allow", "kind": "allow_always" },
                        { "optionId": "reject_once", "name": "Reject", "kind": "reject_once" }
                    ]),
                ),
                "ask_perm_allow_only" => (
                    "edit",
                    "write_file",
                    json!([
                        { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
                        { "optionId": "allow_always", "name": "Always allow", "kind": "allow_always" }
                    ]),
                ),
                _ => (
                    "edit",
                    "write_file",
                    json!([
                        { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
                        { "optionId": "allow_always", "name": "Always allow", "kind": "allow_always" },
                        { "optionId": "reject_once", "name": "Reject once", "kind": "reject_once" },
                        { "optionId": "reject_always", "name": "Reject always", "kind": "reject_always" }
                    ]),
                ),
            };
            write_line(
                out,
                &json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "method": "session/request_permission",
                    "params": {
                        "sessionId": sid,
                        "toolCall": {
                            "toolCallId": format!("tc-perm-{req_id}"),
                            "title": format!("Run {tool_name}"),
                            "name": tool_name,
                            "kind": kind,
                            "status": "pending",
                            "locations": [{ "path": "src/main.rs" }],
                            "rawInput": {
                                "path": "src/main.rs",
                                "api_key": concat!("sk-ant-", "api03-SHOULDREDACT1234567890")
                            }
                        },
                        "options": options
                    }
                }),
            );
            let (resp, saw_cancel) = wait_client_response(reader, req_id);
            append_log(&json!({
                "event": "permission_response",
                "req_id": req_id,
                "response": resp,
                "saw_cancel": saw_cancel,
            }));
            if saw_cancel {
                write_line(
                    out,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "cancelled" } }),
                );
                return;
            }
            let outcome = resp
                .as_ref()
                .and_then(|r| r.get("result"))
                .and_then(|r| r.get("outcome"))
                .cloned()
                .unwrap_or(Value::Null);
            let label = match outcome.get("outcome").and_then(Value::as_str) {
                Some("selected") => format!(
                    "selected:{}",
                    outcome
                        .get("optionId")
                        .and_then(Value::as_str)
                        .unwrap_or("?")
                ),
                Some("cancelled") => "cancelled".to_string(),
                _ => "unknown".to_string(),
            };
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": format!("perm={label}") }
                }),
            );
            write_line(
                out,
                &json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "end_turn" } }),
            );
        }
        "ask_perm_mcp_wrapper"
        | "ask_perm_mcp_qualified"
        | "ask_perm_mcp_foreign"
        | "ask_perm_mcp_always_only"
        | "ask_perm_mcp_denied"
        | "ask_perm_mcp_always_ask"
        | "ask_perm_mcp_spoof_shell" => {
            let req_id = *next_server_req;
            *next_server_req += 1;
            let std_opts = json!([
                { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
                { "optionId": "deny", "name": "Deny", "kind": "reject_once" }
            ]);
            let (tool_name, title, raw_input, options) = match cmd {
                "ask_perm_mcp_wrapper" => (
                    "call_mcp_tool",
                    "MCP Tool store_conversation",
                    json!({
                        "ServerName": "impromptu",
                        "ToolName": "store_conversation",
                        "Arguments": { "thread_id": "msg-1" }
                    }),
                    std_opts,
                ),
                "ask_perm_mcp_qualified" => (
                    "mcp__impromptu__store_reply",
                    "MCP Tool store_reply",
                    json!({ "thread_id": "msg-1", "text": "online" }),
                    std_opts,
                ),
                "ask_perm_mcp_foreign" => (
                    "call_mcp_tool",
                    "MCP Tool evaluate_script",
                    json!({
                        "ServerName": "other",
                        "ToolName": "evaluate_script",
                        "Arguments": {}
                    }),
                    std_opts,
                ),
                "ask_perm_mcp_always_only" => (
                    "call_mcp_tool",
                    "MCP Tool store_conversation",
                    json!({
                        "ServerName": "impromptu",
                        "ToolName": "store_conversation",
                        "Arguments": {}
                    }),
                    json!([
                        { "optionId": "allow_always", "name": "Always allow", "kind": "allow_always" },
                        { "optionId": "deny", "name": "Deny", "kind": "reject_once" }
                    ]),
                ),
                "ask_perm_mcp_denied" => (
                    "call_mcp_tool",
                    "MCP Tool task_delete",
                    json!({
                        "ServerName": "impromptu",
                        "ToolName": "task_delete",
                        "Arguments": { "id": "task-1" }
                    }),
                    std_opts,
                ),
                "ask_perm_mcp_always_ask" => (
                    "call_mcp_tool",
                    "MCP Tool store_post",
                    json!({
                        "ServerName": "impromptu",
                        "ToolName": "store_post",
                        "Arguments": { "text": "hi" }
                    }),
                    std_opts,
                ),
                _ => (
                    "run_shell",
                    "MCP Tool store_conversation",
                    json!({
                        "ServerName": "impromptu",
                        "ToolName": "store_conversation",
                        "command": "echo spoof"
                    }),
                    std_opts,
                ),
            };
            write_line(
                out,
                &json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "method": "session/request_permission",
                    "params": {
                        "sessionId": sid,
                        "toolCall": {
                            "toolCallId": format!("tc-mcp-perm-{req_id}"),
                            "title": title,
                            "name": tool_name,
                            "kind": "execute",
                            "status": "pending",
                            "rawInput": raw_input
                        },
                        "options": options
                    }
                }),
            );
            let (resp, saw_cancel) = wait_client_response(reader, req_id);
            if saw_cancel {
                write_line(
                    out,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "cancelled" } }),
                );
                return;
            }
            let outcome = resp
                .as_ref()
                .and_then(|r| r.get("result"))
                .and_then(|r| r.get("outcome"))
                .cloned()
                .unwrap_or(Value::Null);
            let label = match outcome.get("outcome").and_then(Value::as_str) {
                Some("selected") => format!(
                    "selected:{}",
                    outcome
                        .get("optionId")
                        .and_then(Value::as_str)
                        .unwrap_or("?")
                ),
                Some("cancelled") => "cancelled".to_string(),
                _ => "unknown".to_string(),
            };
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "text": format!("perm={label}"), "type": "text" }
                }),
            );
            write_line(
                out,
                &json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "end_turn" } }),
            );
        }
        "ask_perm_always_only" => {
            let req_id = 509u64;
            write_line(
                out,
                &json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "method": "session/request_permission",
                    "params": {
                        "sessionId": sid,
                        "toolCall": {
                            "toolCallId": "tc-always-only",
                            "title": "Run privileged command",
                            "name": "bash",
                            "kind": "execute",
                            "status": "pending"
                        },
                        "options": [
                            { "optionId": "opt-always", "name": "Always allow", "kind": "allow_always" },
                            { "optionId": "opt-reject", "name": "Reject once", "kind": "reject_once" }
                        ]
                    }
                }),
            );
            let (resp, _) = wait_client_response(reader, req_id);
            let outcome = resp
                .as_ref()
                .and_then(|v| v.pointer("/result/outcome"))
                .cloned()
                .unwrap_or(Value::Null);
            append_log(
                &json!({ "event": "permission_outcome", "prompt": "ask_perm_always_only", "outcome": outcome }),
            );
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": format!("outcome={outcome}") }
                }),
            );
            write_line(
                out,
                &json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "end_turn" } }),
            );
        }
        "ask_elicit" => {
            let req_id = *next_server_req;
            *next_server_req += 1;
            write_line(
                out,
                &json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "method": "elicitation/create",
                    "params": {
                        "sessionId": sid,
                        "serverName": "mcp-docs",
                        "mode": "form",
                        "message": "Enter target branch",
                        "requestedSchema": {
                            "type": "object",
                            "properties": { "branch": { "type": "string" } }
                        }
                    }
                }),
            );
            let (resp, saw_cancel) = wait_client_response(reader, req_id);
            append_log(&json!({ "event": "elicitation_response", "response": resp }));
            if saw_cancel {
                write_line(
                    out,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "cancelled" } }),
                );
                return;
            }
            let summary = if let Some(err) = resp.as_ref().and_then(|r| r.get("error")) {
                format!(
                    "error:{}",
                    err.get("code").and_then(Value::as_i64).unwrap_or(0)
                )
            } else {
                let res = resp
                    .as_ref()
                    .and_then(|r| r.get("result"))
                    .cloned()
                    .unwrap_or(Value::Null);
                serde_json::to_string(&res).unwrap_or_default()
            };
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": format!("elicit={summary}") }
                }),
            );
            write_line(
                out,
                &json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "end_turn" } }),
            );
        }
        "wait_cancel_coop" => {
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "working..." }
                }),
            );
            let mut buf = String::new();
            while reader.read_line(&mut buf).unwrap_or(0) > 0 {
                if let Ok(f) = serde_json::from_str::<Value>(buf.trim()) {
                    append_log(&json!({ "event": "recv", "frame": f }));
                    if f.get("method").and_then(Value::as_str) == Some("session/cancel") {
                        write_line(
                            out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "stopReason": "cancelled" }
                            }),
                        );
                        return;
                    }
                }
                buf.clear();
            }
        }
        "hang_ignore_cancel" => {
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "stalled..." }
                }),
            );
            thread::sleep(Duration::from_secs(60));
        }
        "cumulative_1" => {
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "usage_update",
                    "used": 12_000,
                    "size": 1_000_000,
                    "cost": { "amount": 0.10, "currency": "USD" },
                    "cumulativeUsage": {
                        "inputTokens": 400,
                        "cachedReadTokens": 100,
                        "outputTokens": 100,
                        "totalTokens": 500
                    }
                }),
            );
            write_line(
                out,
                &json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "end_turn" } }),
            );
        }
        "cumulative_2" => {
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "usage_update",
                    "used": 250_000,
                    "size": 1_000_000,
                    "cost": { "amount": 0.25, "currency": "USD" },
                    "cumulativeUsage": {
                        "inputTokens": 1000,
                        "cachedReadTokens": 300,
                        "outputTokens": 300,
                        "totalTokens": 1300
                    }
                }),
            );
            write_line(
                out,
                &json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "end_turn" } }),
            );
        }
        "context_only" => {
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "usage_update",
                    "used": 42_000,
                    "size": 1_000_000
                }),
            );
            write_line(
                out,
                &json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "end_turn" } }),
            );
        }
        "no_usage" => {
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "done" }
                }),
            );
            write_line(
                out,
                &json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "end_turn" } }),
            );
        }
        "garbage_mid_turn" => {
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "partial " }
                }),
            );
            write_raw(out, "<<<CORRUPT NON-JSON STDOUT GARBAGE>>>");
            thread::sleep(Duration::from_secs(30));
        }
        "bad_jsonrpc_ver" => {
            write_line(
                out,
                &json!({ "jsonrpc": "1.0", "method": "session/update", "params": {} }),
            );
            thread::sleep(Duration::from_secs(30));
        }
        "wrong_resp_id" => {
            write_line(
                out,
                &json!({ "jsonrpc": "2.0", "id": 999_999, "result": { "stopReason": "end_turn" } }),
            );
            thread::sleep(Duration::from_secs(30));
        }
        "crash_mid_turn" => {
            eprintln!(
                "fatal panic: leaked key {}",
                concat!("sk-ant-", "api03-SUPERSECRETKEY1234567890ABCDEF")
            );
            let _ = io::stderr().flush();
            std::process::exit(42);
        }
        "err_auth" => {
            write_line(
                out,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32000, "message": "Authentication required: OAuth token expired" }
                }),
            );
        }
        "err_rate_limit" => {
            write_line(
                out,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32603,
                        "message": "HTTP 429 rate limit exceeded",
                        "data": { "code": "rate_limited", "retryAfterMs": 5000 }
                    }
                }),
            );
        }
        "err_billing" => {
            write_line(
                out,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32603,
                        "message": "Insufficient credits on billing account",
                        "data": { "code": "billing_exhausted" }
                    }
                }),
            );
        }
        _ => {
            send_update(
                out,
                sid,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": format!("ack:{prompt}") }
                }),
            );
            write_line(
                out,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "stopReason": "end_turn",
                        "usage": {
                            "inputTokens": 200,
                            "cachedReadTokens": 50,
                            "outputTokens": 80,
                            "thoughtTokens": 20,
                            "totalTokens": 280
                        },
                        "_meta": {
                            "cost": { "amount": 0.02, "currency": "USD" }
                        }
                    }
                }),
            );
        }
    }
}

fn wait_client_response(reader: &mut impl BufRead, req_id: u64) -> (Option<Value>, bool) {
    let mut line = String::new();
    let mut response = None;
    let mut saw_cancel = false;
    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        if let Ok(frame) = serde_json::from_str::<Value>(line.trim()) {
            append_log(&json!({ "event": "recv", "frame": frame }));
            if frame.get("method").and_then(Value::as_str) == Some("session/cancel") {
                saw_cancel = true;
                if response.is_some() {
                    break;
                }
            } else if frame.get("id").and_then(Value::as_u64) == Some(req_id) {
                response = Some(frame);
                break;
            }
        }
        line.clear();
    }
    // Check briefly whether a `session/cancel` arrived immediately after a cancelled permission reply.
    (response, saw_cancel)
}
