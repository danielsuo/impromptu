//! Behavioral, mock-HTTP, and duplex RPC tests for `impromptu_grok`.

use agent_test_common::{env_lock, EnvRestore};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use impromptu_core::agent::{
    Message, Model, ModelCompleteParams, ModelCompleteResult, ModelErrorKind, ModelRpcError, Part,
    ReasoningEffort, StreamChunk, ToolCall, ToolResult, METHOD_MODEL_COMPLETE,
};
use impromptu_core::plugin::{
    ConfigReloadParams, ConfigReloadResult, EmitMsg, GroupConfigEntry, HelloParams, HelloReply,
    HostContext, ShutdownParams, ToolCallParams, ToolCallResult, CORE_PLUGIN_RPC_VERSION,
    METHOD_CONFIG_RELOAD, METHOD_EVENT_EMIT, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
};
use impromptu_core::redact::{is_sensitive_env_var, redact_secrets, ScopedSecretEnv, REDACTED};
use impromptu_core::rpc::{RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_grok::wire::{
    build_chat_request, extract_error_message, parse_chat_response,
    supports_implicit_reasoning_effort, GrokRequestOpts, SseStreamDecoder,
};
use impromptu_grok::{
    default_grok_catalog, discover_grok_models, discover_grok_models_with_scoped_secrets,
    load_grok_config_from_path, run_grok_plugin_io_with_runtime,
    run_grok_plugin_io_with_scoped_secrets, GrokConfig, GrokError, GrokModel, GrokRuntime,
    DEFAULT_GROK_MODEL, EVENT_CATALOG_DELTA, EVENT_GROK_DISCOVERED, EVENT_GROK_USAGE,
    META_CATALOG_DELTA, TOOL_GROK_DISCOVER,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use tokio::io::BufReader;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

fn fake_key(suffix: &str) -> String {
    format!("{}{}", "xai-", suffix)
}

#[derive(Debug, Clone)]
struct CapturedReq {
    path: String,
    headers: BTreeMap<String, String>,
    body: Option<Value>,
}

type MockReplyFn = Box<dyn FnOnce() -> Response + Send>;

#[derive(Default)]
struct MockState {
    reqs: Vec<CapturedReq>,
    queue: VecDeque<MockReplyFn>,
}

struct MockXai {
    base_url: String,
    state: Arc<Mutex<MockState>>,
    task: JoinHandle<()>,
}

impl Drop for MockXai {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockXai {
    async fn start() -> Self {
        let state = Arc::new(Mutex::new(MockState::default()));
        let app = Router::new()
            .route("/v1/models", get(handle_models))
            .route("/v1/chat/completions", post(handle_chat))
            .route("/redirected", get(handle_redirected).post(handle_redirected))
            .with_state(Arc::clone(&state));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base_url: format!("http://{addr}"),
            state,
            task,
        }
    }

    fn push(&self, f: impl FnOnce() -> Response + Send + 'static) {
        self.state.lock().unwrap().queue.push_back(Box::new(f));
    }

    fn push_json(&self, status: StatusCode, body: Value) {
        self.push(move || {
            (status, [("content-type", "application/json")], body.to_string()).into_response()
        });
    }

    fn push_sse_chunks(&self, chunks: Vec<Vec<u8>>) {
        self.push(move || {
            let stream = tokio_stream::iter(chunks.into_iter().map(Ok::<_, Infallible>));
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream; charset=utf-8")
                .body(Body::from_stream(stream))
                .unwrap()
        });
    }

    fn recorded(&self) -> Vec<CapturedReq> {
        self.state.lock().unwrap().reqs.clone()
    }
}

fn record_and_pop(
    state: &Arc<Mutex<MockState>>,
    path: &str,
    headers: &HeaderMap,
    body: Option<Value>,
) -> Response {
    let hdrs = headers
        .iter()
        .map(|(k, v)| (k.as_str().to_ascii_lowercase(), v.to_str().unwrap_or("").to_string()))
        .collect();
    let mut g = state.lock().unwrap();
    g.reqs.push(CapturedReq { path: path.to_string(), headers: hdrs, body });
    match g.queue.pop_front() {
        Some(f) => f(),
        None => (StatusCode::INTERNAL_SERVER_ERROR, "empty mock queue").into_response(),
    }
}

async fn handle_models(State(st): State<Arc<Mutex<MockState>>>, headers: HeaderMap) -> Response {
    record_and_pop(&st, "/v1/models", &headers, None)
}

async fn handle_chat(
    State(st): State<Arc<Mutex<MockState>>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let parsed = serde_json::from_str(&body).ok();
    record_and_pop(&st, "/v1/chat/completions", &headers, parsed)
}

async fn handle_redirected(
    State(st): State<Arc<Mutex<MockState>>>,
    headers: HeaderMap,
) -> Response {
    record_and_pop(&st, "/redirected", &headers, None)
}

fn spawn_host_peer(
    client_out: tokio::io::DuplexStream,
    client_in: tokio::io::DuplexStream,
) -> (RpcPeer, Arc<Mutex<Vec<EmitMsg>>>) {
    let emits = Arc::new(Mutex::new(Vec::new()));
    let emits_c = Arc::clone(&emits);
    let mut reg = RpcRegistry::new();
    reg.register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
        let emits_c = Arc::clone(&emits_c);
        async move {
            emits_c.lock().unwrap().push(msg);
            Ok(())
        }
    })
    .unwrap();
    (RpcPeer::spawn(BufReader::new(client_out), client_in, reg), emits)
}

#[test]
fn default_catalog_and_secret_debug_redaction() {
    assert!(is_sensitive_env_var("XAI_API_KEY"));
    assert_eq!(DEFAULT_GROK_MODEL, "grok-4.7");
    let cat = default_grok_catalog();
    let ids: Vec<&str> = cat.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "grok/grok-4.7",
            "grok/grok-4.6",
            "grok/grok-4.5",
            "grok/grok-4.3",
            "grok/grok-4.20-reasoning",
            "grok/grok-4.20-non-reasoning",
        ]
    );
    assert_eq!(cat[0].thinking_supported, Some(true));
    assert_eq!(cat[5].thinking_supported, Some(false));

    let key = fake_key("debug-secret-11223344");
    let mut headers = BTreeMap::new();
    headers.insert("x-custom-auth".into(), "hdr-secret-value".into());
    let cfg = GrokConfig {
        api_key: Some(key.clone()),
        headers,
        ..Default::default()
    };
    let dbg = format!("{cfg:?}");
    assert!(!dbg.contains(&key) && !dbg.contains("hdr-secret-value"), "{dbg}");
    assert!(dbg.contains(REDACTED));
    let ser = serde_json::to_string(&cfg).unwrap();
    assert!(
        !ser.contains(&key) && !ser.contains("\"api_key\"") && !ser.contains("hdr-secret-value"),
        "{ser}"
    );
}

#[test]
fn wire_request_encodes_messages_tools_media_and_effort_rules() {
    assert!(supports_implicit_reasoning_effort("grok-4.7"));
    assert!(supports_implicit_reasoning_effort("grok-4.3"));
    assert!(supports_implicit_reasoning_effort("grok-4.20-multi-agent"));
    assert!(!supports_implicit_reasoning_effort("grok-4.20-reasoning"));
    assert!(!supports_implicit_reasoning_effort("grok-4.20-0309-reasoning"));
    assert!(!supports_implicit_reasoning_effort("grok-4.20-non-reasoning"));

    let empty_sys = vec![Message { role: "system".into(), ..Default::default() }];
    assert!(build_chat_request("grok-4.7", &empty_sys, &[], &GrokRequestOpts::default()).is_err());

    let msgs = vec![
        Message { role: "system".into(), content: "Be concise.".into(), ..Default::default() },
        Message {
            role: "user".into(),
            parts: vec![
                Part::Text { text: "Look".into() },
                Part::InlineData { mime_type: "image/png".into(), data_base64: "AAAA".into() },
                Part::FileUri {
                    mime_type: "image/jpeg".into(),
                    uri: "https://example.com/a.jpg".into(),
                },
                Part::FileUri {
                    mime_type: "image/jpeg".into(),
                    uri: "http://example.com/insecure.jpg".into(),
                },
            ],
            ..Default::default()
        },
        Message {
            role: "model".into(),
            calls: vec![ToolCall {
                id: "call_1".into(),
                name: "read_file".into(),
                args: json!({ "path": "a.rs" }),
                signature: None,
            }],
            ..Default::default()
        },
        Message {
            role: "user".into(),
            results: vec![
                ToolResult {
                    id: "call_1".into(),
                    name: "read_file".into(),
                    output: Ok("fn main() {}".into()),
                    parts: Vec::new(),
                },
                ToolResult {
                    id: "call_2".into(),
                    name: "bash".into(),
                    output: Err("denied".into()),
                    parts: Vec::new(),
                },
            ],
            ..Default::default()
        },
    ];
    let tools = vec![
        json!({ "name": "read_file", "description": "Read", "parameters": { "type": "object", "properties": { "path": { "type": "string" } } } }),
        json!({ "name": "ping" }),
    ];
    let opts = GrokRequestOpts {
        stream: true,
        max_tokens: Some(2048),
        temperature: Some(0.2),
        configured_effort: Some("xhigh".into()),
        request_effort: Some(ReasoningEffort::Low),
    };
    let req = build_chat_request("grok-4.7", &msgs, &tools, &opts).unwrap();
    assert_eq!(req["model"], "grok-4.7");
    assert_eq!(req["max_completion_tokens"], 2048);
    assert!(req.get("max_tokens").is_none());
    assert!(req.get("presence_penalty").is_none());
    assert!(req.get("frequency_penalty").is_none());
    assert!(req.get("stop").is_none());
    assert_eq!(req["reasoning_effort"], "low");
    assert_eq!(req["stream"], true);
    assert_eq!(req["stream_options"], json!({ "include_usage": true }));
    assert_eq!(req["messages"][1]["content"][1]["image_url"]["url"], "data:image/png;base64,AAAA");
    assert_eq!(req["messages"][1]["content"][2]["image_url"]["url"], "https://example.com/a.jpg");
    assert_eq!(req["messages"][1]["content"][3]["type"], "text");
    assert_eq!(req["messages"][2]["role"], "assistant");
    assert!(req["messages"][2]["content"].is_null());
    assert_eq!(req["messages"][2]["tool_calls"][0]["function"]["name"], "read_file");
    assert_eq!(req["messages"][3], json!({ "role": "tool", "tool_call_id": "call_1", "content": "fn main() {}" }));
    assert_eq!(req["messages"][4]["content"], "Error executing bash: denied");
    assert_eq!(req["tools"][1]["function"]["parameters"], json!({ "type": "object", "properties": {} }));

    // Implicit request_effort is omitted on grok-4.20-reasoning; explicit config is honored.
    let r_420 = build_chat_request(
        "grok-4.20-reasoning",
        &[Message::user("hi")],
        &[],
        &GrokRequestOpts { request_effort: Some(ReasoningEffort::High), ..Default::default() },
    )
    .unwrap();
    assert!(r_420.get("reasoning_effort").is_none());
    let r_420_cfg = build_chat_request(
        "grok-4.20-reasoning",
        &[Message::user("hi")],
        &[],
        &GrokRequestOpts {
            configured_effort: Some("HIGH".into()),
            request_effort: Some(ReasoningEffort::Low),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r_420_cfg["reasoning_effort"], "high");
}

#[test]
fn usage_and_error_shapes_handle_inclusive_separate_and_xai_string_errors() {
    let inclusive = parse_chat_response(
        "grok-4.7",
        &json!({
            "choices": [{ "message": { "role": "assistant", "content": "ok" } }],
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": 60,
                "total_tokens": 160,
                "prompt_tokens_details": { "cached_tokens": 40 },
                "completion_tokens_details": { "reasoning_tokens": 25 },
                "cost_in_usd_ticks": 12_500_000
            }
        })
        .to_string(),
        None,
    )
    .unwrap();
    assert_eq!(inclusive.meta["tokens_in"], 100);
    assert_eq!(inclusive.meta["tokens_cached"], 40);
    assert_eq!(inclusive.meta["tokens_thought"], 25);
    assert_eq!(inclusive.meta["tokens_out"], 35);
    assert!((inclusive.meta["cost_usd"].as_f64().unwrap() - 0.00125).abs() < 1e-12);

    let separate = parse_chat_response(
        "grok-4.7",
        &json!({
            "choices": [{ "message": { "role": "assistant", "content": "ok" } }],
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": 35,
                "total_tokens": 160,
                "completion_tokens_details": { "reasoning_tokens": 25 }
            }
        })
        .to_string(),
        None,
    )
    .unwrap();
    assert_eq!(separate.meta["tokens_out"], 35);
    assert_eq!(separate.meta["tokens_thought"], 25);

    let key = fake_key("err-echo-9988776655");
    let xai_err = extract_error_message(
        &format!(r#"{{"code":"unauthenticated:bad-key","error":"Invalid key {key}"}}"#),
        Some(&key),
    );
    assert!(!xai_err.contains(&key), "{xai_err}");
    assert!(xai_err.contains("unauthenticated:bad-key"), "{xai_err}");

    let oai_err = extract_error_message(
        &format!(r#"{{"error":{{"message":"Rejected {key}","code":"invalid_api_key"}}}}"#),
        None,
    );
    assert!(!oai_err.contains(&key), "{oai_err}");
    assert!(oai_err.contains("invalid_api_key"), "{oai_err}");
}

#[tokio::test]
async fn discover_models_success_auth_errors_redirect_and_offline() {
    let mock = MockXai::start().await;
    let key = fake_key("discover-key-01234567");
    let cfg = GrokConfig {
        base_url: Some(mock.base_url.clone()),
        api_key: Some(key.clone()),
        timeout_secs: Some(5),
        ..Default::default()
    };

    mock.push_json(
        StatusCode::OK,
        json!({
            "object": "list",
            "data": [
                { "id": "grok-4.7", "object": "model", "owned_by": "xai", "context_length": 500000 },
                { "id": "grok-4.7", "object": "model", "owned_by": "xai" },
                { "id": "grok-4.6", "display_name": "Grok 4.6", "capabilities": { "reasoning": true } },
                { "id": "../bad-traversal" },
                { "id": "-bad-flag" }
            ]
        }),
    );
    let rep = discover_grok_models(&cfg).await.expect("discover ok");
    assert_eq!(rep.endpoint, format!("{}/v1", mock.base_url));
    let ids: Vec<&str> = rep.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["grok/grok-4.7", "grok/grok-4.6"]);
    assert_eq!(rep.models[0].context_length, Some(500_000));
    assert_eq!(rep.models[0].thinking_supported, Some(true));
    assert_eq!(rep.models[1].display_name, "Grok 4.6");
    let req0 = &mock.recorded()[0];
    assert_eq!(req0.path, "/v1/models");
    assert_eq!(req0.headers.get("authorization").map(String::as_str), Some(format!("Bearer {key}").as_str()));
    assert_eq!(req0.headers.get("accept").map(String::as_str), Some("application/json"));
    assert!(!req0.headers.contains_key("content-type"));

    // 401 and 403 scrub echoed key and preserve status.
    for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
        mock.push_json(
            status,
            json!({ "code": "auth_err", "error": format!("bad credential {key}") }),
        );
        let err = discover_grok_models(&cfg).await.expect_err("auth error");
        let msg = err.to_string();
        assert!(!msg.contains(&key), "{msg}");
        assert!(matches!(err, GrokError::HttpStatus { status: s, .. } if s == status.as_u16()));
    }

    // 302 redirect is blocked without following `/redirected`.
    let loc = format!("{}/redirected", mock.base_url);
    mock.push(move || {
        (StatusCode::FOUND, [("location", loc)], "").into_response()
    });
    let redir_err = discover_grok_models(&cfg).await.expect_err("redirect blocked");
    assert!(matches!(redir_err, GrokError::HttpStatus { status: 302, .. }), "{redir_err:?}");
    assert!(!mock.recorded().iter().any(|r| r.path == "/redirected"));

    // Offline server returns Transport error (caller falls back to default_grok_catalog).
    let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead_listener.local_addr().unwrap();
    drop(dead_listener);
    let dead_cfg = GrokConfig {
        base_url: Some(format!("http://{dead_addr}")),
        api_key: Some(key),
        timeout_secs: Some(2),
        ..Default::default()
    };
    let off_err = discover_grok_models(&dead_cfg).await.expect_err("offline");
    assert!(matches!(off_err, GrokError::Transport { .. }), "{off_err:?}");
    assert!(!default_grok_catalog().is_empty());
}

#[tokio::test]
async fn streaming_and_unary_completions_tool_calls_and_errors() {
    let mock = MockXai::start().await;
    let key = fake_key("chat-secret-44556677");
    let model = GrokModel::new(GrokConfig {
        base_url: Some(format!("{}/v1", mock.base_url)),
        api_key: Some(key.clone()),
        stream: Some(true),
        max_tokens: Some(512),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(model.model_id().as_deref(), Some("grok/grok-4.7"));

    // Split multi-byte UTF-8 ("héllo 🚀") + CRLF + comment + multi-index tool_calls + usage.
    let sse = concat!(
        ": keepalive\r\n",
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"thinking...\"}}]}\r\n\r\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"héllo 🚀\"}}]}\r\n\r\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"c2\",\"function\":{\"name\":\"b\",\"arguments\":\"{\\\"y\\\":\"}},{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"a\",\"arguments\":\"{\\\"x\\\":1}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"function\":{\"arguments\":\"2}\"}}]}}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":20,\"total_tokens\":30,\"completion_tokens_details\":{\"reasoning_tokens\":5},\"cost_in_usd_ticks\":5000000}}\n\n",
        "data: [DONE]\n\n",
    );
    let raw_bytes = sse.as_bytes();
    let chunks: Vec<Vec<u8>> = raw_bytes.chunks(7).map(<[u8]>::to_vec).collect();
    mock.push_sse_chunks(chunks);

    let mut seen = Vec::new();
    let reply = model
        .complete_model_with_effort(
            "grok/grok-4.7",
            &[Message::user("run tools")],
            &[],
            Some(ReasoningEffort::Medium),
            &mut |c| seen.push(c),
        )
        .await
        .expect("stream ok");
    assert_eq!(reply.thought, "thinking...");
    assert_eq!(reply.text, "héllo 🚀");
    assert_eq!(
        seen,
        vec![
            StreamChunk::Thought("thinking...".into()),
            StreamChunk::Text("héllo 🚀".into()),
        ]
    );
    assert!(reply.ttft_ms.is_some());
    assert_eq!(reply.calls.len(), 2);
    assert_eq!(reply.calls[0].id, "c1");
    assert_eq!(reply.calls[0].name, "a");
    assert_eq!(reply.calls[0].args, json!({ "x": 1 }));
    assert_eq!(reply.calls[1].id, "c2");
    assert_eq!(reply.calls[1].name, "b");
    assert_eq!(reply.calls[1].args, json!({ "y": 2 }));
    assert_eq!(reply.meta["tokens_in"], 10);
    assert_eq!(reply.meta["tokens_out"], 15);
    assert_eq!(reply.meta["tokens_thought"], 5);
    assert_eq!(mock.recorded()[0].body.as_ref().unwrap()["reasoning_effort"], "medium");
    assert_eq!(mock.recorded()[0].body.as_ref().unwrap()["max_completion_tokens"], 512);

    // Unary response (including tool call) and JSON fallback when stream=false.
    let unary = GrokModel::new(GrokConfig {
        base_url: Some(mock.base_url.clone()),
        api_key: Some(key.clone()),
        stream: Some(false),
        ..Default::default()
    })
    .unwrap();
    mock.push_json(
        StatusCode::OK,
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "done",
                    "tool_calls": [{
                        "id": "tc_9",
                        "type": "function",
                        "function": { "name": "ping", "arguments": "" }
                    }]
                }
            }]
        }),
    );
    let mut u_chunks = Vec::new();
    let u_rep = unary
        .complete(&[Message::user("ping")], &[], &mut |c| u_chunks.push(c))
        .await
        .expect("unary ok");
    assert_eq!(u_rep.text, "done");
    assert_eq!(u_chunks, vec![StreamChunk::Text("done".into())]);
    assert_eq!(u_rep.calls[0].args, json!({}));

    // Malformed tool-call JSON and non-object args fail cleanly.
    mock.push_sse_chunks(vec![
        b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"bad\",\"arguments\":\"{nope\"}}]}}]}\n\ndata: [DONE]\n\n".to_vec(),
    ]);
    let bad_tc = model
        .complete_model_with_effort("grok-4.7", &[Message::user("x")], &[], None, &mut |_| {})
        .await
        .expect_err("bad tool json");
    assert!(matches!(bad_tc, GrokError::InvalidResponse { .. }), "{bad_tc:?}");

    mock.push_json(
        StatusCode::OK,
        json!({
            "choices": [{ "message": { "tool_calls": [{ "id": "c1", "function": { "name": "bad", "arguments": "[1,2]" } }] } }]
        }),
    );
    let arr_tc = unary
        .complete_model_with_effort("grok-4.7", &[Message::user("x")], &[], None, &mut |_| {})
        .await
        .expect_err("array tool args");
    assert!(arr_tc.to_string().contains("JSON object"), "{arr_tc}");

    // In-stream error scrubs key.
    mock.push_sse_chunks(vec![
        format!("data: {{\"error\":\"stream broke for {key}\"}}\n\n").into_bytes(),
    ]);
    let stream_err = model
        .complete_model_with_effort("grok-4.7", &[Message::user("x")], &[], None, &mut |_| {})
        .await
        .expect_err("in-stream error");
    assert!(!stream_err.to_string().contains(&key), "{stream_err}");

    // 429 parses Retry-After header.
    mock.push(|| {
        (
            StatusCode::TOO_MANY_REQUESTS,
            [("content-type", "application/json"), ("retry-after", "7")],
            r#"{"code":"rate_limit","error":"Too many requests"}"#,
        )
            .into_response()
    });
    let rl_err = model
        .complete_model_with_effort("grok-4.7", &[Message::user("x")], &[], None, &mut |_| {})
        .await
        .expect_err("429");
    assert!(
        matches!(rl_err, GrokError::HttpStatus { status: 429, retry_after_ms: Some(7_000), .. }),
        "{rl_err:?}"
    );

    // Pre-cancelled token returns cancelled without hitting the server.
    let before = mock.recorded().len();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let c_err = model
        .complete_cancellable(&[Message::user("x")], &[], cancel, &mut |_| {})
        .await
        .expect_err("cancelled");
    assert_eq!(c_err, "cancelled");
    assert_eq!(mock.recorded().len(), before);
}

#[test]
fn scoped_secrets_isolate_from_ambient_env_and_survive_reload() {
    let _guard = env_lock();
    let _restore = EnvRestore::capture("XAI_API_KEY");
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(scoped_secrets_isolate_inner());
}

async fn scoped_secrets_isolate_inner() {
    let mock = MockXai::start().await;
    let ambient = fake_key("ambient-must-not-leak-1");
    let vault = fake_key("vault-only-secret-2222");
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!("[grok]\nbase_url = \"{}\"\ndefault_model = \"grok-4.6\"\n", mock.base_url),
    )
    .unwrap();
    let loaded = load_grok_config_from_path(Some(&cfg_path)).unwrap();
    assert_eq!(loaded.resolved_default_model(), "grok-4.6");

    std::env::set_var("XAI_API_KEY", &ambient);

    // Empty scoped secrets MUST NOT fall back to ambient XAI_API_KEY.
    let missing = discover_grok_models_with_scoped_secrets(&loaded, &[])
        .await
        .expect_err("must not read ambient env");
    assert!(matches!(missing, GrokError::MissingApiKey { .. }), "{missing:?}");

    // Vault-scoped secret overrides ambient env and registers literal for core redact_secrets.
    let scoped = vec![
        ScopedSecretEnv::new("plugin:grok/XAI_API_KEY", "XAI_API_KEY", vault.clone()).unwrap(),
        ScopedSecretEnv::new("plugin:codex/OPENAI_API_KEY", "OPENAI_API_KEY", "other").unwrap(),
    ];
    let (w, srv_in) = tokio::io::duplex(64 * 1024);
    let (srv_out, client_out) = tokio::io::duplex(64 * 1024);
    let io_task = tokio::spawn(run_grok_plugin_io_with_scoped_secrets(srv_in, srv_out, scoped));
    let (peer, emits) = spawn_host_peer(client_out, w);

    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test".into(),
                runtime_id: 1,
                granted: vec!["models".into(), "tools".into(), "events.emit".into()],
                host: HostContext {
                    config_path: Some(cfg_path.clone()),
                    ..Default::default()
                },
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello.models[0].name, "grok");
    assert_eq!(hello.tools[0].name, TOOL_GROK_DISCOVER);

    // Reload config overlay and verify scoped secret persists and grok_discover emits deltas.
    let mut gcs = BTreeMap::new();
    gcs.insert(
        "grok".into(),
        GroupConfigEntry { enabled: true, config: json!({ "default_model": "grok-4.7" }) },
    );
    let rel: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams { group_configs: gcs, ..Default::default() },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(rel.ok);

    mock.push_json(StatusCode::OK, json!({ "data": [{ "id": "grok-4.7" }] }));
    let tc: ToolCallResult = peer
        .call_typed(
            METHOD_TOOLS_CALL,
            &ToolCallParams {
                name: TOOL_GROK_DISCOVER.into(),
                args: json!({ "write_store": true }),
                turn: 1,
            },
            None,
            None,
        )
        .await
        .unwrap();
    let tc_json: Value = serde_json::from_str(tc.text.as_deref().unwrap()).unwrap();
    assert_eq!(tc_json["count"], 1);
    assert_eq!(tc_json["catalog_delta"]["provider"], "grok");
    assert_eq!(
        mock.recorded()[0].headers.get("authorization").map(String::as_str),
        Some(format!("Bearer {vault}").as_str())
    );
    assert!(!redact_secrets(&format!("leak {vault}")).contains(&vault));

    // Wait briefly for async notify delivery.
    for _ in 0..20 {
        if emits.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let kinds: Vec<String> = emits.lock().unwrap().iter().map(|e| e.kind.clone()).collect();
    assert!(kinds.contains(&EVENT_CATALOG_DELTA.to_string()), "{kinds:?}");
    assert!(kinds.contains(&EVENT_GROK_DISCOVERED.to_string()), "{kinds:?}");

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "test".into() }).unwrap(),
    )
    .await
    .unwrap();
    let _ = io_task.await;
}

#[tokio::test]
async fn rpc_model_complete_streams_and_maps_typed_errors() {
    let mock = MockXai::start().await;
    let key = fake_key("rpc-secret-88990011");
    let rt = GrokRuntime::from_config(GrokConfig {
        base_url: Some(mock.base_url.clone()),
        api_key: Some(key.clone()),
        ..Default::default()
    });
    let (w, srv_in) = tokio::io::duplex(64 * 1024);
    let (srv_out, client_out) = tokio::io::duplex(64 * 1024);
    let io_task = tokio::spawn(run_grok_plugin_io_with_runtime(srv_in, srv_out, rt));
    let (peer, emits) = spawn_host_peer(client_out, w);

    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "lead".into(),
                runtime_id: 1,
                granted: vec!["models".into(), "tools".into(), "events.emit".into()],
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();

    // Bare "grok" resolves to default grok-4.7 and attaches catalog_delta.
    mock.push_sse_chunks(vec![
        b"data: {\"choices\":[{\"delta\":{\"content\":\"hi from grok\"}}]}\n\ndata: [DONE]\n\n"
            .to_vec(),
    ]);
    let chunks = Arc::new(Mutex::new(Vec::new()));
    let chunks_c = Arc::clone(&chunks);
    let res = peer
        .stream_typed::<ModelCompleteParams, StreamChunk, ModelCompleteResult, _>(
            METHOD_MODEL_COMPLETE,
            &ModelCompleteParams {
                model: "grok".into(),
                messages: vec![Message::user("hello")],
                stream: true,
                ..Default::default()
            },
            None,
            None,
            move |c| {
                chunks_c.lock().unwrap().push(c);
                Ok(())
            },
        )
        .await
        .expect("rpc complete ok");
    assert_eq!(res.reply.text, "hi from grok");
    assert_eq!(*chunks.lock().unwrap(), vec![StreamChunk::Text("hi from grok".into())]);
    assert_eq!(res.reply.meta[META_CATALOG_DELTA]["provider"], "grok");
    assert_eq!(mock.recorded()[0].body.as_ref().unwrap()["model"], "grok-4.7");

    // 401 -> Permanent, 429 -> RateLimited (with retry_after_ms + grok.usage emit), 503 -> Transient.
    mock.push_json(
        StatusCode::UNAUTHORIZED,
        json!({ "code": "unauthenticated", "error": format!("bad {key}") }),
    );
    let e401 = peer
        .stream_typed::<ModelCompleteParams, StreamChunk, ModelCompleteResult, _>(
            METHOD_MODEL_COMPLETE,
            &ModelCompleteParams {
                model: "grok/grok-4.7".into(),
                messages: vec![Message::user("hello")],
                stream: false,
                ..Default::default()
            },
            None,
            None,
            |_| Ok(()),
        )
        .await
        .expect_err("401");
    assert_eq!(e401.code, RpcErrorCode::Upstream as i64);
    assert!(!e401.message.contains(&key), "{}", e401.message);
    let m401 = ModelRpcError::from_rpc_error(e401);
    assert_eq!(m401.kind, ModelErrorKind::Permanent);
    assert_eq!(m401.http_status, Some(401));
    assert_eq!(m401.provider.as_deref(), Some("grok"));

    mock.push(|| {
        (
            StatusCode::TOO_MANY_REQUESTS,
            [("content-type", "application/json"), ("retry-after-ms", "1500")],
            r#"{"error":"slow down"}"#,
        )
            .into_response()
    });
    let e429 = peer
        .stream_typed::<ModelCompleteParams, StreamChunk, ModelCompleteResult, _>(
            METHOD_MODEL_COMPLETE,
            &ModelCompleteParams {
                model: "grok/grok-4.7".into(),
                messages: vec![Message::user("hello")],
                stream: false,
                ..Default::default()
            },
            None,
            None,
            |_| Ok(()),
        )
        .await
        .expect_err("429");
    let m429 = ModelRpcError::from_rpc_error(e429);
    assert_eq!(m429.kind, ModelErrorKind::RateLimited);
    assert_eq!(m429.retry_after_ms, Some(1500));

    mock.push_json(StatusCode::SERVICE_UNAVAILABLE, json!({ "error": "overloaded" }));
    let e503 = peer
        .stream_typed::<ModelCompleteParams, StreamChunk, ModelCompleteResult, _>(
            METHOD_MODEL_COMPLETE,
            &ModelCompleteParams {
                model: "grok/grok-4.7".into(),
                messages: vec![Message::user("hello")],
                stream: false,
                ..Default::default()
            },
            None,
            None,
            |_| Ok(()),
        )
        .await
        .expect_err("503");
    let m503 = ModelRpcError::from_rpc_error(e503);
    assert_eq!(m503.kind, ModelErrorKind::Transient);
    assert_eq!(m503.http_status, Some(503));

    for _ in 0..20 {
        if emits.lock().unwrap().iter().any(|e| e.kind == EVENT_GROK_USAGE) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(emits.lock().unwrap().iter().any(|e| e.kind == EVENT_GROK_USAGE));

    // Disabling group rejects model/complete and grok_discover.
    let mut gcs = BTreeMap::new();
    gcs.insert("grok".into(), GroupConfigEntry { enabled: false, config: Value::Null });
    let rel: ConfigReloadResult = peer
        .call_typed(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams { group_configs: gcs, ..Default::default() },
            None,
            None,
        )
        .await
        .unwrap();
    assert!(rel.active_groups.is_empty() && rel.tools.is_empty());
    let dis = peer
        .stream_typed::<ModelCompleteParams, StreamChunk, ModelCompleteResult, _>(
            METHOD_MODEL_COMPLETE,
            &ModelCompleteParams {
                model: "grok/grok-4.7".into(),
                messages: vec![Message::user("hello")],
                ..Default::default()
            },
            None,
            None,
            |_| Ok(()),
        )
        .await
        .expect_err("disabled");
    assert_eq!(dis.code, RpcErrorCode::InvalidParams as i64);

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "test".into() }).unwrap(),
    )
    .await
    .unwrap();
    let _ = io_task.await;
}

#[tokio::test]
async fn group_config_redaction_and_refresh_events_and_hello_config() {
    use impromptu_core::agent::models_wire::MODELS_REFRESH_EVENT;
    use impromptu_core::plugin::{
        EventHandleResult, EventParams, PluginPeerSlot, METHOD_EVENT_HANDLE, METHOD_EVENT_OBSERVE,
    };
    use impromptu_grok::contract::{GrokDiscoverArgs, GrokGroupConfig, EVENT_STORE_EVENT};
    use impromptu_grok::plugin::{
        discover_grok_rpc, is_grok_refresh_trigger, run_grok_plugin_io, GrokRuntime,
    };

    // 1. GrokGroupConfig: full apply_to, Debug/Serialize redaction, and validation errors.
    let key = fake_key("group-cfg-secret-9999");
    let gcfg = GrokGroupConfig::from_group_value(&json!({
        "default_model": "grok-4.6",
        "model": "grok-4.5",
        "base_url": "http://127.0.0.1:18080",
        "api_key": key,
        "api_key_env": "CUSTOM_XAI_KEY",
        "allow_unauthenticated": true,
        "headers": { "x-extra-auth": "hdr-secret-9999" },
        "timeout_secs": 45,
        "stream": false,
        "max_tokens": 512,
        "temperature": 0.5,
        "reasoning_effort": "high",
        "tier": "enterprise"
    }))
    .expect("parse group cfg");
    let dbg = format!("{gcfg:?}");
    assert!(!dbg.contains(&key) && !dbg.contains("hdr-secret-9999"), "{dbg}");
    assert!(dbg.contains(REDACTED));
    let ser = serde_json::to_string(&gcfg).unwrap();
    assert!(!ser.contains(&key) && !ser.contains("\"api_key\"") && !ser.contains("hdr-secret-9999"));
    assert!(gcfg.validate().is_ok());
    let mut applied = GrokConfig::default();
    gcfg.apply_to(&mut applied);
    assert_eq!(applied.default_model.as_deref(), Some("grok-4.6"));
    assert_eq!(applied.model.as_deref(), Some("grok-4.5"));
    assert_eq!(applied.api_key_env.as_deref(), Some("CUSTOM_XAI_KEY"));
    assert_eq!(applied.timeout_secs, Some(45));
    assert_eq!(applied.stream, Some(false));
    assert_eq!(applied.max_tokens, Some(512));
    assert_eq!(applied.temperature, Some(0.5));
    assert_eq!(applied.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(applied.tier.as_deref(), Some("enterprise"));
    assert!(applied.allow_unauthenticated);
    assert_eq!(applied.headers.get("x-extra-auth").map(String::as_str), Some("hdr-secret-9999"));
    assert!(GrokGroupConfig::from_group_value(&json!({ "timeout_secs": 0 })).is_err());
    assert!(GrokGroupConfig::from_group_value(&json!("not-an-object")).is_err());

    // 2. GrokRuntime::from_config_path & from_config error paths + discover_grok_rpc errors.
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("ok.toml");
    std::fs::write(&cfg_path, "[grok]\ndefault_model = \"grok-4.6\"\n").unwrap();
    let rt_ok = GrokRuntime::from_config_path(Some(&cfg_path));
    assert!(rt_ok.config_err.is_none());
    assert_eq!(rt_ok.cfg.default_model.as_deref(), Some("grok-4.6"));

    let bad_path = tmp.path().join("bad.toml");
    std::fs::write(&bad_path, "[grok\nbroken = ").unwrap();
    let rt_bad = GrokRuntime::from_config_path(Some(&bad_path));
    assert!(rt_bad.config_err.is_some());
    let bad_disc = discover_grok_rpc(rt_bad, GrokDiscoverArgs::default(), PluginPeerSlot::default())
        .await
        .expect_err("invalid config");
    assert_eq!(bad_disc.code, RpcErrorCode::InvalidParams as i64);

    let rt_inv = GrokRuntime::from_config(GrokConfig {
        base_url: Some("http://example.com".into()),
        ..Default::default()
    });
    assert!(rt_inv.config_err.is_some());

    // 3. Refresh trigger filter + event/handle & event/observe + inline hello config + run_grok_plugin_io.
    assert!(is_grok_refresh_trigger(MODELS_REFRESH_EVENT, &json!({})));
    assert!(is_grok_refresh_trigger(MODELS_REFRESH_EVENT, &json!({ "target": "grok" })));
    assert!(is_grok_refresh_trigger(MODELS_REFRESH_EVENT, &json!({ "target": "grok/grok-4.7" })));
    assert!(is_grok_refresh_trigger(MODELS_REFRESH_EVENT, &json!({ "target": "grok:grok-4.7" })));
    assert!(!is_grok_refresh_trigger(MODELS_REFRESH_EVENT, &json!({ "target": "gemini" })));
    assert!(!is_grok_refresh_trigger(MODELS_REFRESH_EVENT, &json!({ "payload": {} })));
    assert!(is_grok_refresh_trigger(
        EVENT_STORE_EVENT,
        &json!({ "kind": MODELS_REFRESH_EVENT, "payload": { "target": "grok" } })
    ));
    assert!(!is_grok_refresh_trigger(EVENT_STORE_EVENT, &json!({ "kind": "other" })));
    assert!(!is_grok_refresh_trigger("unrelated", &json!({})));

    let srv = MockXai::start().await;
    for _ in 0..2 {
        srv.push_json(
            StatusCode::OK,
            json!({ "object": "list", "data": [{ "id": "grok-4.7" }] }),
        );
    }
    let (w, srv_in) = tokio::io::duplex(64 * 1024);
    let (srv_out, client_out) = tokio::io::duplex(64 * 1024);
    let io_task = tokio::spawn(run_grok_plugin_io(srv_in, srv_out));
    let (peer, emits) = spawn_host_peer(client_out, w);
    let _hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test".into(),
                runtime_id: 2,
                granted: vec!["models".into(), "tools".into(), "events.emit".into()],
                config: json!({
                    "base_url": srv.base_url,
                    "allow_unauthenticated": true,
                }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .expect("hello with inline config");

    let _: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: MODELS_REFRESH_EVENT.into(),
                payload: json!({ "target": "grok" }),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .expect("event/handle");
    peer.notify(
        METHOD_EVENT_OBSERVE,
        serde_json::to_value(EventParams {
            kind: MODELS_REFRESH_EVENT.into(),
            payload: json!({ "target": "grok/grok-4.7" }),
            ..Default::default()
        })
        .unwrap(),
    )
    .await
    .expect("event/observe");

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while emits
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e.kind == EVENT_GROK_DISCOVERED)
        .count()
        < 2
    {
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for refresh emits");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    // Invalid config/reload fails cleanly with InvalidParams.
    let bad_rel = peer
        .call_typed::<ConfigReloadParams, ConfigReloadResult>(
            METHOD_CONFIG_RELOAD,
            &ConfigReloadParams {
                group_configs: [(
                    "grok".to_string(),
                    GroupConfigEntry {
                        enabled: true,
                        config: json!({ "base_url": "http://example.com" }),
                    },
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .expect_err("invalid reload");
    assert_eq!(bad_rel.code, RpcErrorCode::InvalidParams as i64);

    // Malformed config file passed in hello fails closed with InvalidParams.
    let (w2, srv_in2) = tokio::io::duplex(64 * 1024);
    let (srv_out2, client_out2) = tokio::io::duplex(64 * 1024);
    let io_task2 = tokio::spawn(run_grok_plugin_io(srv_in2, srv_out2));
    let (peer2, _) = spawn_host_peer(client_out2, w2);
    let bad_hello = peer2
        .call_typed::<HelloParams, HelloReply>(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test".into(),
                runtime_id: 3,
                granted: vec!["models".into(), "tools".into()],
                host: HostContext { config_path: Some(bad_path), ..Default::default() },
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .expect_err("hello with bad config file must fail closed");
    assert_eq!(bad_hello.code, RpcErrorCode::InvalidParams as i64);
    peer2
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "test".into() }).unwrap(),
        )
        .await
        .unwrap();
    peer2.close();
    let _ = io_task2.await;

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "test".into() }).unwrap(),
    )
    .await
    .unwrap();
    peer.close();
    let _ = io_task.await;
}

#[test]
fn wire_fallbacks_sparse_tool_index_and_cumulative_sse_cap() {
    // Empty first string key and null first cost key must fall through to subsequent keys.
    assert_eq!(
        extract_error_message(r#"{"message":"","detail":"bad key"}"#, None),
        "bad key"
    );
    let reply = parse_chat_response(
        "grok-4.7",
        &json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "reasoning_content": "",
                    "reasoning": "step",
                    "content": "done"
                }
            }],
            "usage": { "cost": null, "cost_usd": 0.01 }
        })
        .to_string(),
        None,
    )
    .expect("parse fallback fields");
    assert_eq!(reply.thought, "step");
    assert_eq!(reply.meta.get("cost_usd").and_then(Value::as_f64), Some(0.01));

    // Sparse tool-call index followed by an index-less new id must not collide.
    let mut noop = |_: StreamChunk| {};
    let mut sink: &mut (dyn FnMut(StreamChunk) + Send) = &mut noop;
    let mut dec = SseStreamDecoder::new("grok-4.7", None, std::time::Instant::now());
    dec.feed_bytes(
        b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"c1\",\"function\":{\"name\":\"first\",\"arguments\":\"{}\"}}]}}]}\n\n",
        &mut sink,
    )
    .unwrap();
    dec.feed_bytes(
        b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"id\":\"c2\",\"function\":{\"name\":\"second\",\"arguments\":\"{}\"}}]}}]}\n\n",
        &mut sink,
    )
    .unwrap();
    let streamed = dec.finish(&mut sink).unwrap();
    let ids: Vec<&str> = streamed.calls.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, vec!["c1", "c2"]);

    // Cumulative SSE stream bytes are bounded at 64 MiB even across <4 MiB lines.
    let mut line = vec![b' '; 4 * 1024 * 1024];
    line[0] = b':';
    *line.last_mut().unwrap() = b'\n';
    let mut big = SseStreamDecoder::new("grok-4.7", None, std::time::Instant::now());
    for _ in 0..16 {
        big.feed_bytes(&line, &mut sink).unwrap();
    }
    let err = big.feed_bytes(b":\n", &mut sink).expect_err("exceeds 64 MiB cap");
    assert!(err.to_string().contains("64 MiB"), "{err}");
}
