//! Deterministic, pure-safe-Rust fake `claude` CLI `stream-json` NDJSON stdio server for hermetic
//! end-to-end protocol testing of `impromptu_claude` (matching `packages/codex/tests/mock_server.rs`
//! and `packages/acp/tests/fake_acp_server.rs`).
//!
//! Speaks Claude Code's bidirectional NDJSON wire protocol over stdin/stdout (via fd 3 so the
//! libtest harness banner stays off the protocol stream), supporting `system/init`,
//! `stream_event` deltas, `assistant` frames, `control_request`/`control_response` (`set_model`,
//! `rewind_files`, `interrupt`, and server-initiated `can_use_tool`), `result` success/error
//! frames with usage counters, and deterministic fault injection (malformed NDJSON, error result,
//! and abrupt non-zero crash exit).

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub const ENV_FAKE_DIR: &str = "IMP_CLAUDE_TEST_FAKE_DIR";
pub const ENV_FAKE_ARGV_FILE: &str = "IMP_CLAUDE_TEST_FAKE_ARGV_FILE";

/// Configuration persisted to `config.json` for a [`FakeClaudeHarness`] instance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FakeClaudeConfig {
    pub model: String,
    pub version: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

impl Default for FakeClaudeConfig {
    fn default() -> Self {
        Self {
            model: "sonnet".to_string(),
            version: "2.1.12 (Claude Code)".to_string(),
            input_tokens: 40,
            output_tokens: 15,
        }
    }
}

/// Handle managing a generated `fake-claude` wrapper executable and its recorded state directory.
pub struct FakeClaudeHarness {
    dir: PathBuf,
    pub bin_path: PathBuf,
}

fn sh_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

impl FakeClaudeHarness {
    pub fn new(root: &Path, config: &FakeClaudeConfig) -> Self {
        let dir = root.join("fake-claude-state");
        fs::create_dir_all(&dir).expect("create fake-claude-state");
        fs::write(
            dir.join("config.json"),
            serde_json::to_vec_pretty(config).expect("serialize fake claude config"),
        )
        .expect("write fake claude config");

        let test_exe = std::env::current_exe().expect("resolve current_exe");
        let bin_path = root.join("fake-claude");
        let dir_q = sh_quote(&dir.to_string_lossy());
        let exe_q = sh_quote(&test_exe.to_string_lossy());
        // Preserve exact argv entries (including spaces) in a per-pid file, and route the real
        // stdout pipe onto fd 3 so libtest's stdout banner never contaminates NDJSON frames.
        let script = format!(
            "#!/bin/sh\n\
             set -eu\n\
             argv_file={dir_q}/argv.$$\n\
             : > \"$argv_file\"\n\
             for arg in \"$@\"; do\n\
               printf '%s\\0' \"$arg\" >> \"$argv_file\"\n\
             done\n\
             export {ENV_FAKE_DIR}={dir_q}\n\
             export {ENV_FAKE_ARGV_FILE}=\"$argv_file\"\n\
             exec 3>&1\n\
             exec {exe_q} --ignored --exact fake_claude_server_subprocess --nocapture 1>/dev/null\n"
        );
        fs::write(&bin_path, script).expect("write fake-claude wrapper");
        fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o755))
            .expect("chmod fake-claude wrapper");
        Self { dir, bin_path }
    }

    /// Return all parsed inbound JSON frames written to the fake CLI's stdin across spawns.
    pub fn read_inbound(&self) -> Vec<Value> {
        read_jsonl(&self.dir.join("inbound.jsonl"))
    }

    /// Return recorded spawn metadata (`mode`, `session_id`, `argv`) across spawns.
    pub fn read_spawns(&self) -> Vec<Value> {
        read_jsonl(&self.dir.join("spawns.jsonl"))
    }
}

fn read_jsonl(path: &Path) -> Vec<Value> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn append_jsonl(path: &Path, entry: &Value) {
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        if let Ok(s) = serde_json::to_string(entry) {
            let _ = writeln!(f, "{s}");
            let _ = f.flush();
        }
    }
}

fn send_frame(out: &mut File, frame: &Value) {
    let encoded = serde_json::to_string(frame).expect("encode fake claude frame");
    let _ = writeln!(out, "{encoded}");
    let _ = out.flush();
}

fn extract_prompt(msg: &Value) -> String {
    match msg.pointer("/message/content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Entrypoint invoked exclusively by the `#[ignore]` subprocess test in `tests/claude_test.rs`.
pub fn run_fake_claude_from_env() {
    let Ok(dir_raw) = std::env::var(ENV_FAKE_DIR) else {
        return;
    };
    let dir = PathBuf::from(dir_raw);
    let cfg_bytes = fs::read(dir.join("config.json")).expect("read fake claude config");
    let cfg: FakeClaudeConfig =
        serde_json::from_slice(&cfg_bytes).expect("parse fake claude config");

    let argv: Vec<String> = std::env::var(ENV_FAKE_ARGV_FILE)
        .ok()
        .and_then(|p| fs::read(p).ok())
        .map(|bytes| {
            if bytes.is_empty() {
                return Vec::new();
            }
            let trimmed = bytes.strip_suffix(b"\0").unwrap_or(&bytes);
            trimmed
                .split(|&b| b == 0)
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .collect()
        })
        .unwrap_or_default();

    let mut out = OpenOptions::new()
        .write(true)
        .open("/dev/fd/3")
        .expect("open fd 3 for fake claude stdout");

    if argv.iter().any(|a| a == "--version" || a == "-v") {
        let _ = writeln!(out, "{}", cfg.version);
        let _ = out.flush();
        return;
    }

    let mut resumed = false;
    let mut forked = false;
    let mut session_id = "fake-claude-session".to_string();
    let mut active_model = cfg.model.clone();
    let mut prev = "";
    for arg in &argv {
        match prev {
            "--session-id" => session_id = arg.clone(),
            "--resume" => {
                session_id = arg.clone();
                resumed = true;
            }
            "--model" => active_model = arg.clone(),
            _ => {}
        }
        if arg == "--fork-session" {
            forked = true;
        }
        prev = arg.as_str();
    }
    let mode = if forked {
        "fork"
    } else if resumed {
        "resume"
    } else {
        "create"
    }
    .to_string();

    let inbound_log = dir.join("inbound.jsonl");
    append_jsonl(
        &dir.join("spawns.jsonl"),
        &json!({ "mode": mode, "session_id": session_id, "argv": argv }),
    );

    send_frame(
        &mut out,
        &json!({
            "type": "system",
            "subtype": "init",
            "session_id": session_id,
            "model": active_model,
        }),
    );

    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut line = String::new();
    let mut turn: u64 = 0;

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
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            append_jsonl(&inbound_log, &json!({ "raw_invalid": trimmed }));
            continue;
        };
        append_jsonl(&inbound_log, &msg);

        match msg.get("type").and_then(Value::as_str) {
            Some("control_request") => {
                let req_id = msg
                    .get("request_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let subtype = msg
                    .pointer("/request/subtype")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match subtype {
                    "set_model" => {
                        if let Some(m) = msg.pointer("/request/model").and_then(Value::as_str) {
                            active_model = m.to_string();
                        }
                        send_frame(
                            &mut out,
                            &json!({
                                "type": "control_response",
                                "response": {
                                    "subtype": "success",
                                    "request_id": req_id,
                                    "response": {},
                                },
                            }),
                        );
                    }
                    "rewind_files" => {
                        let ckpt = msg
                            .pointer("/request/user_message_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        send_frame(
                            &mut out,
                            &json!({
                                "type": "control_response",
                                "response": {
                                    "subtype": "success",
                                    "request_id": req_id,
                                    "response": { "checkpoint_id": ckpt },
                                },
                            }),
                        );
                    }
                    "interrupt" => {
                        send_frame(
                            &mut out,
                            &json!({
                                "type": "control_response",
                                "response": {
                                    "subtype": "success",
                                    "request_id": req_id,
                                    "response": {},
                                },
                            }),
                        );
                    }
                    other => {
                        send_frame(
                            &mut out,
                            &json!({
                                "type": "control_response",
                                "response": {
                                    "subtype": "error",
                                    "request_id": req_id,
                                    "error": format!("unsupported control subtype: {other}"),
                                },
                            }),
                        );
                    }
                }
            }
            Some("user") => {
                turn += 1;
                let prompt = extract_prompt(&msg);
                if prompt.contains("CRASH_NOW") {
                    eprintln!("fatal: fake claude injected crash");
                    std::process::exit(137);
                }
                if prompt.contains("MALFORMED_LINE") {
                    let _ = writeln!(out, "{{not-valid-ndjson-frame");
                    let _ = out.flush();
                }
                if prompt.contains("ERROR_RESULT") {
                    send_frame(
                        &mut out,
                        &json!({
                            "type": "result",
                            "subtype": "error_during_execution",
                            "is_error": true,
                            "session_id": session_id,
                            "result": "injected execution failure",
                            "usage": {
                                "input_tokens": cfg.input_tokens,
                                "output_tokens": 0,
                            },
                        }),
                    );
                    continue;
                }
                let mut reply_text = format!("ok:{mode}:{active_model}:{turn}");
                if prompt.contains("APPROVE_BASH") {
                    let req_id = format!("fake_perm_{turn}");
                    send_frame(
                        &mut out,
                        &json!({
                            "type": "control_request",
                            "request_id": req_id,
                            "request": {
                                "subtype": "can_use_tool",
                                "tool_name": "Bash",
                                "tool_use_id": format!("tu_{turn}"),
                                "input": { "command": "echo fake-check" },
                            },
                        }),
                    );
                    let mut resp_line = String::new();
                    match reader.read_line(&mut resp_line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                    if let Ok(resp) = serde_json::from_str::<Value>(resp_line.trim()) {
                        let behavior = resp
                            .pointer("/response/response/behavior")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown");
                        reply_text = format!("perm:{behavior}:{turn}");
                        append_jsonl(&inbound_log, &resp);
                    }
                }
                let msg_id = format!("fake_msg_{turn}");
                if prompt.contains("STREAM_TEXT") {
                    let mid = reply_text.floor_char_boundary(reply_text.len() / 2);
                    let (first, second) = reply_text.split_at(mid);
                    send_frame(
                        &mut out,
                        &json!({
                            "type": "stream_event",
                            "event": {
                                "type": "message_start",
                                "message": { "id": msg_id, "model": active_model },
                            },
                        }),
                    );
                    send_frame(
                        &mut out,
                        &json!({
                            "type": "stream_event",
                            "event": {
                                "type": "content_block_start",
                                "index": 0,
                                "content_block": { "type": "text", "text": "" },
                            },
                        }),
                    );
                    for part in [first, second] {
                        send_frame(
                            &mut out,
                            &json!({
                                "type": "stream_event",
                                "event": {
                                    "type": "content_block_delta",
                                    "index": 0,
                                    "delta": { "type": "text_delta", "text": part },
                                },
                            }),
                        );
                    }
                    send_frame(
                        &mut out,
                        &json!({
                            "type": "stream_event",
                            "event": { "type": "content_block_stop", "index": 0 },
                        }),
                    );
                }
                send_frame(
                    &mut out,
                    &json!({
                        "type": "user",
                        "uuid": format!("fake_ckpt_{turn}"),
                        "message": { "role": "user", "content": [] },
                    }),
                );
                send_frame(
                    &mut out,
                    &json!({
                        "type": "assistant",
                        "message": {
                            "id": msg_id,
                            "model": active_model,
                            "content": [{ "type": "text", "text": reply_text }],
                        },
                    }),
                );
                send_frame(
                    &mut out,
                    &json!({
                        "type": "result",
                        "subtype": "success",
                        "is_error": false,
                        "session_id": session_id,
                        "result": reply_text,
                        "usage": {
                            "input_tokens": cfg.input_tokens,
                            "output_tokens": cfg.output_tokens,
                        },
                    }),
                );
            }
            _ => {}
        }
    }
}
