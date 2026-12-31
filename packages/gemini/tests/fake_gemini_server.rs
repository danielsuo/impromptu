//! Deterministic, zero-network fake Gemini Developer API server for hermetic protocol testing of
//! `impromptu_gemini`, built on top of [`agent_test_common::http::LoopbackServer`].
//!
//! Routes `/v1beta/models` (and `/v1alpha/models`) with deterministic cursor pagination,
//! `:generateContent` (unary JSON), and `:streamGenerateContent` (SSE with thought/text/tool-call
//! frames, `usageMetadata`, and `[DONE]`), enforces optional `x-goog-api-key` auth, and supports
//! queued one-shot fault injection (401/403/429/500/503, malformed JSON, and malformed SSE).

use agent_test_common::http::{LoopbackServer, RecordedReq, Resp};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// One-shot fault injected ahead of normal routing on [`FakeGeminiServer`].
#[derive(Debug, Clone)]
pub enum FakeGeminiFault {
    RateLimited { message: String, retry_delay: String },
    HttpError { status: u16, code_name: String, message: String },
    MalformedJson,
    MalformedSse,
}

/// Scripted completion reply returned by `:generateContent` or `:streamGenerateContent`.
#[derive(Debug, Clone)]
pub struct FakeGeminiReply {
    pub thought: Option<String>,
    pub text: String,
    pub function_call: Option<(String, Value)>,
    pub prompt_tokens: u64,
    pub candidate_tokens: u64,
    pub thought_tokens: u64,
}

impl FakeGeminiReply {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            thought: None,
            text: text.into(),
            function_call: None,
            prompt_tokens: 10,
            candidate_tokens: 5,
            thought_tokens: 0,
        }
    }

    pub fn with_thought(mut self, thought: impl Into<String>, thought_tokens: u64) -> Self {
        self.thought = Some(thought.into());
        self.thought_tokens = thought_tokens;
        self
    }

    pub fn with_function_call(mut self, name: impl Into<String>, args: Value) -> Self {
        self.function_call = Some((name.into(), args));
        self
    }

    fn to_unary_resp(&self) -> Resp {
        let mut parts = Vec::new();
        if let Some(thought) = &self.thought {
            parts.push(json!({ "text": thought, "thought": true }));
        }
        if !self.text.is_empty() {
            parts.push(json!({ "text": self.text }));
        }
        if let Some((name, args)) = &self.function_call {
            parts.push(json!({ "functionCall": { "name": name, "args": args } }));
        }
        Resp::ok(json!({
            "candidates": [{
                "finishReason": "STOP",
                "content": { "role": "model", "parts": parts },
            }],
            "usageMetadata": {
                "promptTokenCount": self.prompt_tokens,
                "candidatesTokenCount": self.candidate_tokens,
                "thoughtsTokenCount": self.thought_tokens,
            },
        }))
    }

    fn to_sse_resp(&self) -> Resp {
        let mut frames = String::new();
        if let Some(thought) = &self.thought {
            let chunk = json!({
                "candidates": [{
                    "content": { "role": "model", "parts": [{ "text": thought, "thought": true }] }
                }]
            });
            frames.push_str(&format!("data: {chunk}\n\n"));
        }
        let mut final_parts = Vec::new();
        if !self.text.is_empty() {
            final_parts.push(json!({ "text": self.text }));
        }
        if let Some((name, args)) = &self.function_call {
            final_parts.push(json!({ "functionCall": { "name": name, "args": args } }));
        }
        let final_chunk = json!({
            "candidates": [{
                "finishReason": "STOP",
                "content": { "role": "model", "parts": final_parts },
            }],
            "usageMetadata": {
                "promptTokenCount": self.prompt_tokens,
                "candidatesTokenCount": self.candidate_tokens,
                "thoughtsTokenCount": self.thought_tokens,
            },
        });
        frames.push_str(&format!("data: {final_chunk}\n\ndata: [DONE]\n\n"));
        Resp::sse(frames)
    }
}

/// Configuration for [`FakeGeminiServer`].
#[derive(Debug, Clone)]
pub struct FakeGeminiConfig {
    pub expected_api_key: Option<String>,
    pub models: Vec<Value>,
    pub page_size: usize,
}

impl Default for FakeGeminiConfig {
    fn default() -> Self {
        Self {
            expected_api_key: None,
            models: vec![
                json!({
                    "name": "models/gemini-2.5-flash",
                    "displayName": "Gemini 2.5 Flash",
                    "supportedGenerationMethods": ["generateContent", "countTokens"],
                    "inputTokenLimit": 1_000_000,
                    "outputTokenLimit": 65_536,
                    "thinking": true,
                }),
                json!({
                    "name": "models/gemini-2.5-pro",
                    "displayName": "Gemini 2.5 Pro",
                    "supportedGenerationMethods": ["generateContent"],
                    "thinking": true,
                }),
                json!({
                    "name": "models/text-embedding-004",
                    "supportedGenerationMethods": ["embedContent"],
                }),
            ],
            page_size: 2,
        }
    }
}

struct SharedState {
    cfg: FakeGeminiConfig,
    faults: VecDeque<FakeGeminiFault>,
    replies: VecDeque<FakeGeminiReply>,
}

/// Running loopback fake Gemini Developer API server.
pub struct FakeGeminiServer {
    inner: LoopbackServer,
    state: Arc<Mutex<SharedState>>,
}

fn query_param<'a>(path: &'a str, key: &str) -> Option<&'a str> {
    let (_, query) = path.split_once('?')?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v);
            }
        }
    }
    None
}

fn render_fault(fault: FakeGeminiFault) -> Resp {
    match fault {
        FakeGeminiFault::RateLimited { message, retry_delay } => Resp::raw(
            429,
            "application/json\r\nretry-after: 0",
            json!({
                "error": {
                    "code": 429,
                    "status": "RESOURCE_EXHAUSTED",
                    "message": message,
                    "details": [{
                        "@type": "type.googleapis.com/google.rpc.RetryInfo",
                        "retryDelay": retry_delay,
                    }],
                }
            })
            .to_string(),
        ),
        FakeGeminiFault::HttpError { status, code_name, message } => Resp::raw(
            status,
            "application/json",
            json!({
                "error": {
                    "code": status,
                    "status": code_name,
                    "message": message,
                }
            })
            .to_string(),
        ),
        FakeGeminiFault::MalformedJson => Resp::raw(200, "application/json", "{not-valid-json"),
        FakeGeminiFault::MalformedSse => Resp::sse("data: {broken-sse-frame\n\ndata: [DONE]\n\n"),
    }
}

impl FakeGeminiServer {
    pub async fn start(cfg: FakeGeminiConfig) -> Self {
        let state = Arc::new(Mutex::new(SharedState {
            cfg,
            faults: VecDeque::new(),
            replies: VecDeque::new(),
        }));
        let handler_state = Arc::clone(&state);
        let inner = LoopbackServer::start_handler(move |req| {
            let mut st = handler_state.lock().expect("fake gemini state lock");
            if let Some(expected) = &st.cfg.expected_api_key {
                let got = req.headers.get("x-goog-api-key").map(String::as_str);
                if got != Some(expected.as_str()) {
                    return render_fault(FakeGeminiFault::HttpError {
                        status: 401,
                        code_name: "UNAUTHENTICATED".to_string(),
                        message: "invalid or missing x-goog-api-key".to_string(),
                    });
                }
            }
            if let Some(fault) = st.faults.pop_front() {
                return render_fault(fault);
            }
            let route = req.path.split('?').next().unwrap_or("");
            if route.ends_with("/models") {
                let page_size = st.cfg.page_size.max(1);
                let offset = query_param(&req.path, "pageToken")
                    .and_then(|tok| tok.strip_prefix("p"))
                    .and_then(|n| n.parse::<usize>().ok())
                    .unwrap_or(0);
                let end = offset.saturating_add(page_size).min(st.cfg.models.len());
                let slice = if offset < st.cfg.models.len() {
                    &st.cfg.models[offset..end]
                } else {
                    &[]
                };
                let mut body = json!({ "models": slice });
                if end < st.cfg.models.len() {
                    body["nextPageToken"] = json!(format!("p{end}"));
                }
                return Resp::ok(body);
            }
            if route.ends_with(":streamGenerateContent") {
                let reply = st
                    .replies
                    .pop_front()
                    .unwrap_or_else(|| FakeGeminiReply::text("fake-sse-ok"));
                return reply.to_sse_resp();
            }
            if route.ends_with(":generateContent") {
                let reply = st
                    .replies
                    .pop_front()
                    .unwrap_or_else(|| FakeGeminiReply::text("fake-unary-ok"));
                return reply.to_unary_resp();
            }
            render_fault(FakeGeminiFault::HttpError {
                status: 404,
                code_name: "NOT_FOUND".to_string(),
                message: format!("unknown fake gemini route: {route}"),
            })
        })
        .await;
        Self { inner, state }
    }

    pub fn base_url(&self) -> &str {
        &self.inner.base_url
    }

    pub fn enqueue_reply(&self, reply: FakeGeminiReply) {
        self.state
            .lock()
            .expect("fake gemini state lock")
            .replies
            .push_back(reply);
    }

    pub fn enqueue_fault(&self, fault: FakeGeminiFault) {
        self.state
            .lock()
            .expect("fake gemini state lock")
            .faults
            .push_back(fault);
    }

    pub fn recorded(&self) -> Vec<RecordedReq> {
        self.inner.recorded()
    }
}
