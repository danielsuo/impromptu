//! Deterministic, zero-network fake MCP protocol server for hermetic testing of `impromptu_mcp`.
//!
//! Provides both:
//! - [`FakeMcpHttpServer`]: an `axum`-backed loopback Streamable-HTTP MCP server supporting
//!   `initialize` + `Mcp-Session-Id` propagation, optional `Authorization: Bearer` checks,
//!   paginated `tools/list`, `tools/call` (JSON and SSE with interleaved notifications),
//!   `resources/list`, `resources/read`, `prompts/list`, `prompts/get`, `ping`, request recording,
//!   and queued fault injection (HTTP 401/404/500, JSON-RPC error, malformed JSON).
//! - [`FakeMcpStdioHarness`]: a pure-safe-Rust stdio NDJSON JSON-RPC 2.0 MCP server (routing the
//!   protocol stream over fd 3 so libtest's banner stays off stdout) sharing the exact same
//!   deterministic request dispatcher.

use axum::body::Body;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const ENV_FAKE_MCP_DIR: &str = "IMP_MCP_TEST_FAKE_DIR";

/// One-shot fault injected into [`FakeMcpHttpServer`].
#[derive(Debug, Clone)]
pub enum FakeMcpFault {
    HttpStatus(StatusCode, String),
    JsonRpcError { code: i64, message: String },
    MalformedJson,
}

/// Recorded inbound MCP HTTP request.
#[derive(Debug, Clone)]
pub struct RecordedMcpRequest {
    pub method: String,
    pub session_id: Option<String>,
}

/// Configuration for [`FakeMcpHttpServer`].
#[derive(Debug, Clone)]
pub struct FakeMcpConfig {
    pub server_name: String,
    pub session_id: String,
    pub expected_bearer: Option<String>,
    pub sse_tool_calls: bool,
}

impl Default for FakeMcpConfig {
    fn default() -> Self {
        Self {
            server_name: "fake-mcp".to_string(),
            session_id: "fake-sess-1".to_string(),
            expected_bearer: None,
            sse_tool_calls: false,
        }
    }
}

/// Dispatch a single MCP JSON-RPC 2.0 request payload deterministically.
/// Returns `None` for notifications (no `id`).
fn dispatch_mcp_request(server_name: &str, body: &Value) -> Option<Value> {
    let method = body.get("method").and_then(Value::as_str).unwrap_or("");
    let id = body.get("id").cloned()?;
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {
                "tools": { "listChanged": true },
                "resources": { "subscribe": true },
                "prompts": {},
            },
            "serverInfo": { "name": server_name, "version": "1.0.0" },
        })),
        "ping" => Ok(json!({})),
        "tools/list" => {
            let cursor = body.pointer("/params/cursor").and_then(Value::as_str);
            if cursor.is_none() {
                Ok(json!({
                    "tools": [{
                        "name": "echo",
                        "description": "Echo input message",
                        "inputSchema": {
                            "type": "object",
                            "properties": { "msg": { "type": "string" } },
                        },
                        "annotations": { "readOnlyHint": true },
                    }],
                    "nextCursor": "page-2",
                }))
            } else {
                Ok(json!({
                    "tools": [{
                        "name": "fail",
                        "description": "Return a deterministic tool error",
                        "inputSchema": { "type": "object" },
                    }],
                }))
            }
        }
        "tools/call" => {
            let name = body
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or("");
            match name {
                "echo" => {
                    let msg = body
                        .pointer("/params/arguments/msg")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    Ok(json!({
                        "content": [{ "type": "text", "text": format!("echo:{msg}") }],
                    }))
                }
                "fail" => Ok(json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": "deterministic tool failure" }],
                })),
                other => Err((-32602, format!("unknown tool: {other}"))),
            }
        }
        "resources/list" => Ok(json!({
            "resources": [{
                "uri": "mem://readme",
                "name": "readme",
                "mimeType": "text/plain",
            }],
        })),
        "resources/read" => {
            let uri = body
                .pointer("/params/uri")
                .and_then(Value::as_str)
                .unwrap_or("");
            if uri == "mem://readme" {
                Ok(json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": "text/plain",
                        "text": "fake-mcp-resource-body",
                    }],
                }))
            } else {
                Err((-32002, format!("resource not found: {uri}")))
            }
        }
        "prompts/list" => Ok(json!({
            "prompts": [{
                "name": "greet",
                "description": "Deterministic greeting prompt",
            }],
        })),
        "prompts/get" => {
            let who = body
                .pointer("/params/arguments/who")
                .and_then(Value::as_str)
                .unwrap_or("world");
            Ok(json!({
                "description": "Greeting",
                "messages": [{
                    "role": "user",
                    "content": { "type": "text", "text": format!("hello {who}") },
                }],
            }))
        }
        other => Err((-32601, format!("method not found: {other}"))),
    };

    Some(match result {
        Ok(val) => json!({ "jsonrpc": "2.0", "id": id, "result": val }),
        Err((code, message)) => {
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
        }
    })
}

struct HttpState {
    cfg: FakeMcpConfig,
    faults: VecDeque<FakeMcpFault>,
    recorded: Vec<RecordedMcpRequest>,
}

/// Running loopback `axum` Streamable-HTTP fake MCP server.
pub struct FakeMcpHttpServer {
    pub url: String,
    state: Arc<Mutex<HttpState>>,
    task: tokio::task::JoinHandle<()>,
}

impl FakeMcpHttpServer {
    pub async fn start(cfg: FakeMcpConfig) -> Self {
        let state = Arc::new(Mutex::new(HttpState {
            cfg,
            faults: VecDeque::new(),
            recorded: Vec::new(),
        }));
        let st_handle = Arc::clone(&state);
        let app = Router::new().route(
            "/mcp",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let st_handle = Arc::clone(&st_handle);
                async move {
                    let method = body
                        .get("method")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let session_id = headers
                        .get("mcp-session-id")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    let auth_hdr = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok());
                    let (cfg, authorized, fault) = {
                        let mut st = st_handle.lock().expect("fake mcp state lock");
                        st.recorded.push(RecordedMcpRequest {
                            method: method.clone(),
                            session_id,
                        });
                        let authorized = match &st.cfg.expected_bearer {
                            Some(expected) => {
                                auth_hdr == Some(format!("Bearer {expected}").as_str())
                            }
                            None => true,
                        };
                        let fault = if authorized {
                            st.faults.pop_front()
                        } else {
                            None
                        };
                        (st.cfg.clone(), authorized, fault)
                    };
                    if !authorized {
                        return Response::builder()
                            .status(StatusCode::UNAUTHORIZED)
                            .body(Body::from("unauthorized"))
                            .expect("build 401 response");
                    }
                    if let Some(fault) = fault {
                        return match fault {
                            FakeMcpFault::HttpStatus(status, msg) => Response::builder()
                                .status(status)
                                .body(Body::from(msg))
                                .expect("build fault response"),
                            FakeMcpFault::JsonRpcError { code, message } => {
                                let payload = json!({
                                    "jsonrpc": "2.0",
                                    "id": body.get("id").cloned().unwrap_or(Value::Null),
                                    "error": { "code": code, "message": message },
                                });
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header(header::CONTENT_TYPE, "application/json")
                                    .body(Body::from(payload.to_string()))
                                    .expect("build jsonrpc error response")
                            }
                            FakeMcpFault::MalformedJson => Response::builder()
                                .status(StatusCode::OK)
                                .header(header::CONTENT_TYPE, "application/json")
                                .body(Body::from("{malformed-mcp-json"))
                                .expect("build malformed json response"),
                        };
                    }
                    let Some(reply) = dispatch_mcp_request(&cfg.server_name, &body) else {
                        return Response::builder()
                            .status(StatusCode::ACCEPTED)
                            .body(Body::empty())
                            .expect("build 202 response");
                    };
                    if method == "initialize" {
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/json")
                            .header("mcp-session-id", cfg.session_id)
                            .body(Body::from(reply.to_string()))
                            .expect("build initialize response");
                    }
                    if method == "tools/call" && cfg.sse_tool_calls {
                        let note = json!({
                            "jsonrpc": "2.0",
                            "method": "notifications/resources/updated",
                            "params": { "uri": "mem://readme" },
                        });
                        let sse = format!(
                            "event: message\ndata: {note}\n\nevent: message\ndata: {reply}\n\n"
                        );
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "text/event-stream")
                            .body(Body::from(sse))
                            .expect("build sse response");
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(reply.to_string()))
                        .expect("build json response")
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake mcp loopback");
        let addr = listener.local_addr().expect("fake mcp local_addr");
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            url: format!("http://{addr}/mcp"),
            state,
            task,
        }
    }

    pub fn enqueue_fault(&self, fault: FakeMcpFault) {
        self.state
            .lock()
            .expect("fake mcp state lock")
            .faults
            .push_back(fault);
    }

    pub fn recorded(&self) -> Vec<RecordedMcpRequest> {
        self.state
            .lock()
            .expect("fake mcp state lock")
            .recorded
            .clone()
    }
}

impl Drop for FakeMcpHttpServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Handle managing a generated pure-Rust `fake-mcp-stdio` wrapper script.
#[cfg(unix)]
pub struct FakeMcpStdioHarness {
    dir: PathBuf,
    pub bin_path: PathBuf,
}

#[cfg(unix)]
fn sh_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

#[cfg(unix)]
impl FakeMcpStdioHarness {
    pub fn new(root: &Path) -> Self {
        let dir = root.join("fake-mcp-stdio-state");
        fs::create_dir_all(&dir).expect("create fake-mcp-stdio-state");
        let test_exe = std::env::current_exe().expect("resolve current_exe");
        let bin_path = root.join("fake-mcp-stdio");
        let dir_q = sh_quote(&dir.to_string_lossy());
        let exe_q = sh_quote(&test_exe.to_string_lossy());
        let script = format!(
            "#!/bin/sh\n\
             set -eu\n\
             export {ENV_FAKE_MCP_DIR}={dir_q}\n\
             exec 3>&1\n\
             exec {exe_q} --ignored --exact fake_mcp_stdio_subprocess --nocapture 1>/dev/null\n"
        );
        crate::write_executable(&bin_path, &script);
        Self { dir, bin_path }
    }

    pub fn read_methods(&self) -> Vec<String> {
        fs::read_to_string(self.dir.join("methods.log"))
            .map(|raw| {
                raw.lines()
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Entrypoint invoked exclusively by the `#[ignore]` subprocess test in `tests/mcp_test.rs`.
pub fn run_fake_mcp_stdio_from_env() {
    let Ok(dir_raw) = std::env::var(ENV_FAKE_MCP_DIR) else {
        return;
    };
    let log_path = PathBuf::from(dir_raw).join("methods.log");
    let mut out = OpenOptions::new()
        .write(true)
        .open("/dev/fd/3")
        .expect("open fd 3 for fake mcp stdout");
    let stdin = std::io::stdin();
    let reader = BufReader::new(stdin.lock());
    for line in reader.lines() {
        let Ok(line) = line else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(body) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(method) = body.get("method").and_then(Value::as_str) {
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&log_path) {
                let _ = writeln!(f, "{method}");
            }
        }
        if let Some(reply) = dispatch_mcp_request("fake-mcp-stdio", &body) {
            let _ = writeln!(out, "{reply}");
            let _ = out.flush();
        }
    }
}
