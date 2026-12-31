//! OpenAI-compatible xAI `/v1/chat/completions` request encoder, response parser, and SSE decoder.

use crate::{redact_grok_with_secret, GrokError};
use impromptu_core::agent::{
    ChunkSink, Message, ModelReply, Part, ReasoningEffort, StreamChunk, ToolCall, ToolResult,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::time::Instant;

/// xAI reports `usage.cost_in_usd_ticks` with `10_000_000_000` ticks per USD (`1e8` per cent).
const USD_TICKS_PER_DOLLAR: f64 = 10_000_000_000.0;
const MAX_SSE_LINE_BYTES: usize = 4 * 1024 * 1024;
const MAX_SSE_FRAME_BYTES: usize = 4 * 1024 * 1024;
const MAX_SSE_TOTAL_BYTES: usize = 64 * 1024 * 1024;
const MAX_ERROR_MESSAGE_CHARS: usize = 512;

/// Request options controlling xAI `/v1/chat/completions` serialization.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GrokRequestOpts {
    pub stream: bool,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f64>,
    pub configured_effort: Option<String>,
    pub request_effort: Option<ReasoningEffort>,
}

/// Returns `true` when `bare_model` accepts an implicit per-request `reasoning_effort`.
///
/// Per xAI docs, `grok-4.20` non-multi-agent variants and `*-non-reasoning` models do not accept
/// `reasoning_effort`, whereas `grok-4.3`+ and `grok-4.20-multi-agent` do.
pub fn supports_implicit_reasoning_effort(bare_model: &str) -> bool {
    let low = bare_model.trim().to_ascii_lowercase();
    if low.contains("non-reasoning") {
        return false;
    }
    if low.starts_with("grok-4.20") && !low.contains("multi-agent") {
        return false;
    }
    true
}

fn tool_result_text(res: &ToolResult) -> String {
    res.output
        .as_ref()
        .map_or_else(|e| format!("Error executing {}: {e}", res.name), Clone::clone)
}

fn encode_part(part: &Part) -> Value {
    match part {
        Part::Text { text } => json!({ "type": "text", "text": text }),
        Part::InlineData { mime_type, data_base64 } if mime_type.starts_with("image/") => {
            json!({
                "type": "image_url",
                "image_url": { "url": format!("data:{mime_type};base64,{data_base64}") },
            })
        }
        Part::InlineData { mime_type, .. } => {
            json!({ "type": "text", "text": format!("[unsupported inline media: {mime_type}]") })
        }
        Part::FileUri { mime_type, uri }
            if mime_type.starts_with("image/") && uri.starts_with("https://") =>
        {
            json!({ "type": "image_url", "image_url": { "url": uri } })
        }
        Part::FileUri { mime_type, uri } => {
            json!({ "type": "text", "text": format!("[file:{mime_type} {uri}]") })
        }
    }
}

fn push_message(wire: &mut Vec<Value>, msg: &Message) {
    match msg.role.as_str() {
        "system" => {
            if !msg.content.is_empty() {
                wire.push(json!({ "role": "system", "content": msg.content }));
            }
        }
        "user" | "tool" => {
            let mut media = Vec::new();
            for res in &msg.results {
                wire.push(json!({
                    "role": "tool",
                    "tool_call_id": res.id,
                    "content": tool_result_text(res),
                }));
                media.extend(res.parts.iter());
            }
            if !msg.parts.is_empty() || !media.is_empty() {
                let mut encoded = Vec::new();
                if msg.parts.is_empty() {
                    if !msg.content.is_empty() {
                        encoded.push(json!({ "type": "text", "text": msg.content }));
                    }
                } else {
                    encoded.extend(msg.parts.iter().map(encode_part));
                }
                encoded.extend(media.into_iter().map(encode_part));
                wire.push(json!({ "role": "user", "content": encoded }));
            } else if !msg.content.is_empty() || msg.results.is_empty() {
                wire.push(json!({ "role": "user", "content": msg.content }));
            }
        }
        _ => {
            let content = (!msg.content.is_empty() || msg.calls.is_empty()).then_some(&msg.content);
            let mut entry = json!({ "role": "assistant", "content": content });
            if !msg.calls.is_empty() {
                entry["tool_calls"] = Value::Array(
                    msg.calls
                        .iter()
                        .map(|c| {
                            let args =
                                serde_json::to_string(&c.args).unwrap_or_else(|_| "{}".into());
                            json!({
                                "id": c.id,
                                "type": "function",
                                "function": { "name": c.name, "arguments": args },
                            })
                        })
                        .collect(),
                );
            }
            wire.push(entry);
        }
    }
}

fn encode_tools(tools: &[Value]) -> Result<Vec<Value>, GrokError> {
    let mut out = Vec::with_capacity(tools.len());
    for (idx, t) in tools.iter().enumerate() {
        let name = t
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                GrokError::InvalidConfig(format!("tool_specs[{idx}] is missing a non-empty name"))
            })?;
        let mut func = Map::new();
        func.insert("name".into(), Value::String(name.to_string()));
        if let Some(desc) = t.get("description").and_then(Value::as_str) {
            func.insert("description".into(), Value::String(desc.to_string()));
        }
        let params = match t.get("parameters") {
            Some(v) if v.is_object() => v.clone(),
            _ => json!({ "type": "object", "properties": {} }),
        };
        func.insert("parameters".into(), params);
        out.push(json!({ "type": "function", "function": Value::Object(func) }));
    }
    Ok(out)
}

/// Builds an xAI-compatible `POST /v1/chat/completions` JSON payload.
///
/// Intentionally omits `presence_penalty`, `frequency_penalty`, and `stop` (which xAI rejects with
/// HTTP 400 on current/reasoning Chat Completions models) and emits `max_completion_tokens`
/// instead of deprecated `max_tokens`.
pub fn build_chat_request(
    bare_model: &str,
    messages: &[Message],
    tools: &[Value],
    opts: &GrokRequestOpts,
) -> Result<Value, GrokError> {
    let mut wire_messages = Vec::with_capacity(messages.len());
    for msg in messages {
        push_message(&mut wire_messages, msg);
    }
    if wire_messages.is_empty() {
        return Err(GrokError::InvalidConfig("messages must not be empty".into()));
    }

    let mut req = Map::new();
    req.insert("model".into(), Value::String(bare_model.to_string()));
    req.insert("messages".into(), Value::Array(wire_messages));
    if !tools.is_empty() {
        req.insert("tools".into(), Value::Array(encode_tools(tools)?));
    }
    if let Some(limit) = opts.max_tokens {
        req.insert("max_completion_tokens".into(), json!(limit));
    }
    if let Some(temp) = opts.temperature {
        req.insert("temperature".into(), json!(temp));
    }
    let effort = opts
        .request_effort
        .filter(|_| supports_implicit_reasoning_effort(bare_model))
        .map(|e| e.as_str().to_string())
        .or_else(|| {
            opts.configured_effort
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
        });
    if let Some(eff) = effort {
        req.insert("reasoning_effort".into(), Value::String(eff));
    }
    if opts.stream {
        req.insert("stream".into(), Value::Bool(true));
        req.insert("stream_options".into(), json!({ "include_usage": true }));
    }
    Ok(Value::Object(req))
}

fn first_str<'a>(val: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| val.get(*k).and_then(Value::as_str).filter(|s| !s.is_empty()))
}

fn first_u64(val: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|k| val.get(*k).and_then(Value::as_u64))
}

fn bad_response(model: &str, reason: impl AsRef<str>, secret: Option<&str>) -> GrokError {
    GrokError::InvalidResponse {
        model: model.to_string(),
        reason: redact_grok_with_secret(reason.as_ref(), secret),
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let mut out: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        out.push_str("...");
    }
    out
}

fn error_field_text(val: &Value) -> Option<String> {
    let err = val.get("error").filter(|e| !e.is_null())?;
    let msg = first_str(err, &["message"])
        .or_else(|| err.as_str().filter(|s| !s.trim().is_empty()))
        .unwrap_or("provider error");
    let code = first_str(err, &["code"]).or_else(|| first_str(val, &["code"]));
    Some(match code {
        Some(c) if !msg.contains(c) => format!("{msg} ({c})"),
        _ => msg.to_string(),
    })
}

/// Extracts a concise, secret-scrubbed diagnostic from an xAI or OpenAI-shaped HTTP error body.
pub fn extract_error_message(body: &str, secret: Option<&str>) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let raw = serde_json::from_str::<Value>(trimmed)
        .ok()
        .and_then(|v| {
            error_field_text(&v)
                .or_else(|| first_str(&v, &["message", "detail"]).map(str::to_string))
        })
        .unwrap_or_else(|| trimmed.to_string());
    let scrubbed = redact_grok_with_secret(&raw, secret);
    truncate_chars(scrubbed.trim(), MAX_ERROR_MESSAGE_CHARS)
}

fn parse_json_checked(
    model: &str,
    raw: &str,
    ctx: &str,
    secret: Option<&str>,
) -> Result<Value, GrokError> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| bad_response(model, format!("{ctx}: {e}"), secret))?;
    if let Some(msg) = error_field_text(&val) {
        return Err(bad_response(model, msg, secret));
    }
    Ok(val)
}

fn push_tool_call(
    reply: &mut ModelReply,
    model: &str,
    id: Option<&str>,
    name: &str,
    raw_args: Option<&Value>,
    secret: Option<&str>,
) -> Result<(), GrokError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(bad_response(model, "tool call missing name", secret));
    }
    let args = match raw_args {
        None | Some(Value::Null) => json!({}),
        Some(v @ Value::Object(_)) => v.clone(),
        Some(Value::String(s)) if s.trim().is_empty() => json!({}),
        Some(Value::String(s)) => {
            let parsed: Value = serde_json::from_str(s).map_err(|e| {
                bad_response(model, format!("tool call '{name}' invalid arguments: {e}"), secret)
            })?;
            if !parsed.is_object() {
                return Err(bad_response(
                    model,
                    format!("tool call '{name}' arguments must be a JSON object"),
                    secret,
                ));
            }
            parsed
        }
        Some(_) => {
            return Err(bad_response(
                model,
                format!("tool call '{name}' arguments must be a JSON object"),
                secret,
            ));
        }
    };
    let call_id = id
        .filter(|s| !s.is_empty())
        .map_or_else(|| format!("call_{}", reply.calls.len() + 1), str::to_string);
    reply.calls.push(ToolCall {
        id: call_id,
        name: name.to_string(),
        args,
        signature: None,
    });
    Ok(())
}

fn emit_text(
    reply: &mut ModelReply,
    is_thought: bool,
    text: &str,
    sink: Option<&mut ChunkSink<'_>>,
) {
    if text.is_empty() {
        return;
    }
    if is_thought {
        reply.thought.push_str(text);
    } else {
        reply.text.push_str(text);
    }
    if let Some(cb) = sink {
        cb(if is_thought {
            StreamChunk::Thought(text.to_string())
        } else {
            StreamChunk::Text(text.to_string())
        });
    }
}

fn apply_usage(reply: &mut ModelReply, root: &Value, usage: &Value) {
    if !usage.is_object() {
        return;
    }
    let set_u = |meta: &mut Map<String, Value>, key: &str, val: Option<u64>| {
        if let Some(n) = val {
            meta.insert(key.into(), json!(n));
        }
    };
    let raw_in = first_u64(usage, &["prompt_tokens", "input_tokens"]);
    let raw_out = first_u64(usage, &["completion_tokens", "output_tokens"]);
    let total = first_u64(usage, &["total_tokens"]);
    let cached = first_u64(&usage["prompt_tokens_details"], &["cached_tokens"])
        .or_else(|| first_u64(&usage["input_tokens_details"], &["cached_tokens"]))
        .or_else(|| first_u64(usage, &["cached_tokens"]));
    let thought = first_u64(&usage["completion_tokens_details"], &["reasoning_tokens"])
        .or_else(|| first_u64(&usage["output_tokens_details"], &["reasoning_tokens"]))
        .or_else(|| first_u64(usage, &["reasoning_tokens"]));
    // Support both OpenAI-style inclusive `completion_tokens` and responses where
    // `total_tokens == prompt_tokens + completion_tokens + reasoning_tokens`.
    let visible_out = raw_out.map(|out| {
        let t = thought.unwrap_or(0);
        if t > 0
            && raw_in
                .zip(total)
                .is_some_and(|(inp, tot)| tot == inp.saturating_add(out).saturating_add(t))
        {
            out
        } else {
            out.saturating_sub(t)
        }
    });
    set_u(&mut reply.meta, "tokens_in", raw_in);
    set_u(&mut reply.meta, "tokens_cached", cached);
    set_u(&mut reply.meta, "tokens_thought", thought);
    set_u(&mut reply.meta, "tokens_out", visible_out);

    let cost_usd = usage
        .get("cost_in_usd_ticks")
        .and_then(Value::as_u64)
        .map(|ticks| (ticks as f64) / USD_TICKS_PER_DOLLAR)
        .or_else(|| {
            ["cost", "cost_usd", "total_cost", "costUsd"].iter().find_map(|k| {
                usage
                    .get(*k)
                    .and_then(Value::as_f64)
                    .or_else(|| root.get(*k).and_then(Value::as_f64))
            })
        })
        .filter(|v| v.is_finite() && *v >= 0.0);
    if let Some(usd) = cost_usd {
        reply.meta.insert("cost_usd".into(), json!(usd));
    }
}

fn apply_message_or_delta(
    reply: &mut ModelReply,
    obj: &Value,
    model: &str,
    secret: Option<&str>,
    mut sink: Option<&mut ChunkSink<'_>>,
    mut calls: Option<&mut BTreeMap<usize, (String, String, String)>>,
) -> Result<(), GrokError> {
    if let Some(thought) = first_str(obj, &["reasoning_content", "reasoning"]) {
        emit_text(reply, true, thought, sink.as_deref_mut());
    }
    match obj.get("content") {
        Some(Value::Array(items)) => {
            for item in items {
                if let Some(text) = first_str(item, &["text"]) {
                    emit_text(reply, false, text, sink.as_deref_mut());
                }
            }
        }
        Some(Value::String(text)) => emit_text(reply, false, text, sink),
        _ => {}
    }
    for tc in obj["tool_calls"].as_array().into_iter().flatten() {
        let func = &tc["function"];
        if let Some(map) = calls.as_deref_mut() {
            let tc_id = first_str(tc, &["id"]);
            let idx = match tc.get("index").and_then(Value::as_u64) {
                Some(i) => usize::try_from(i).unwrap_or(usize::MAX),
                None => match tc_id {
                    Some(id) => map
                        .iter()
                        .find(|(_, (existing_id, _, _))| existing_id == id)
                        .map_or_else(
                            || map.last_key_value().map_or(0, |(k, _)| k.saturating_add(1)),
                            |(&k, _)| k,
                        ),
                    None => 0,
                },
            };
            let entry = map.entry(idx).or_default();
            if let Some(id) = tc_id {
                entry.0 = id.to_string();
            }
            if let Some(name) = first_str(func, &["name"]) {
                entry.1.push_str(name);
            }
            if let Some(args) = first_str(func, &["arguments"]) {
                entry.2.push_str(args);
            }
        } else {
            let name = first_str(func, &["name"]).unwrap_or("");
            push_tool_call(
                reply,
                model,
                first_str(tc, &["id"]),
                name,
                func.get("arguments"),
                secret,
            )?;
        }
    }
    Ok(())
}

/// Parses a unary `/v1/chat/completions` JSON response into a [`ModelReply`].
pub fn parse_chat_response(
    model: &str,
    raw: &str,
    secret: Option<&str>,
) -> Result<ModelReply, GrokError> {
    let val = parse_json_checked(model, raw, "invalid JSON", secret)?;
    let msg = val
        .pointer("/choices/0/message")
        .filter(|v| v.is_object())
        .ok_or_else(|| bad_response(model, "missing choices[0].message", secret))?;
    let mut reply = ModelReply::default();
    apply_message_or_delta(&mut reply, msg, model, secret, None, None)?;
    apply_usage(&mut reply, &val, &val["usage"]);
    Ok(reply)
}

/// Incremental, UTF-8-safe, bounded SSE decoder for streaming `/v1/chat/completions` responses.
pub struct SseStreamDecoder<'a> {
    model: &'a str,
    secret: Option<&'a str>,
    started: Instant,
    total_bytes: usize,
    pending: Vec<u8>,
    data_buf: String,
    has_data: bool,
    saw_event: bool,
    ttft_ms: Option<u64>,
    reply: ModelReply,
    calls: BTreeMap<usize, (String, String, String)>,
}

impl<'a> SseStreamDecoder<'a> {
    pub fn new(model: &'a str, secret: Option<&'a str>, started: Instant) -> Self {
        Self {
            model,
            secret,
            started,
            total_bytes: 0,
            pending: Vec::new(),
            data_buf: String::new(),
            has_data: false,
            saw_event: false,
            ttft_ms: None,
            reply: ModelReply::default(),
            calls: BTreeMap::new(),
        }
    }

    pub fn feed_bytes(&mut self, chunk: &[u8], sink: &mut ChunkSink<'_>) -> Result<(), GrokError> {
        if self.total_bytes.saturating_add(chunk.len()) > MAX_SSE_TOTAL_BYTES {
            return Err(bad_response(
                self.model,
                "SSE stream exceeded 64 MiB limit",
                self.secret,
            ));
        }
        self.total_bytes += chunk.len();
        let mut rest = chunk;
        while let Some(nl) = rest.iter().position(|&b| b == b'\n') {
            let head = &rest[..nl];
            if self.pending.len().saturating_add(head.len()) > MAX_SSE_LINE_BYTES {
                return Err(bad_response(
                    self.model,
                    "SSE line exceeded 4 MiB limit",
                    self.secret,
                ));
            }
            if self.pending.is_empty() {
                self.feed_raw_line(head, sink)?;
            } else {
                self.pending.extend_from_slice(head);
                let line = std::mem::take(&mut self.pending);
                self.feed_raw_line(&line, sink)?;
            }
            rest = &rest[nl + 1..];
        }
        if !rest.is_empty() {
            if self.pending.len().saturating_add(rest.len()) > MAX_SSE_LINE_BYTES {
                return Err(bad_response(
                    self.model,
                    "SSE line exceeded 4 MiB limit",
                    self.secret,
                ));
            }
            self.pending.extend_from_slice(rest);
        }
        Ok(())
    }

    fn feed_raw_line(&mut self, raw: &[u8], sink: &mut ChunkSink<'_>) -> Result<(), GrokError> {
        let trimmed = raw.strip_suffix(b"\r").unwrap_or(raw);
        let line = std::str::from_utf8(trimmed)
            .map_err(|e| bad_response(self.model, format!("invalid UTF-8 in SSE: {e}"), self.secret))?;
        if line.is_empty() {
            return self.flush_frame(sink);
        }
        if line.starts_with(':') {
            return Ok(());
        }
        if let Some(after) = line.strip_prefix("data:") {
            let payload = after.strip_prefix(' ').unwrap_or(after);
            let extra = usize::from(self.has_data) + payload.len();
            if self.data_buf.len().saturating_add(extra) > MAX_SSE_FRAME_BYTES {
                return Err(bad_response(
                    self.model,
                    "SSE event frame exceeded 4 MiB limit",
                    self.secret,
                ));
            }
            if self.has_data {
                self.data_buf.push('\n');
            }
            self.data_buf.push_str(payload);
            self.has_data = true;
        }
        Ok(())
    }

    fn flush_frame(&mut self, sink: &mut ChunkSink<'_>) -> Result<(), GrokError> {
        if !self.has_data {
            return Ok(());
        }
        let data = std::mem::take(&mut self.data_buf);
        self.has_data = false;
        let trimmed = data.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        if trimmed == "[DONE]" {
            self.saw_event = true;
            return Ok(());
        }
        let val = parse_json_checked(self.model, trimmed, "invalid SSE JSON", self.secret)?;
        self.saw_event = true;
        if let Some(delta) = val.pointer("/choices/0/delta").filter(|v| v.is_object()) {
            let before_len = self.reply.text.len() + self.reply.thought.len();
            let before_calls = self.calls.len();
            apply_message_or_delta(
                &mut self.reply,
                delta,
                self.model,
                self.secret,
                Some(sink),
                Some(&mut self.calls),
            )?;
            if self.ttft_ms.is_none()
                && (self.reply.text.len() + self.reply.thought.len() > before_len
                    || self.calls.len() > before_calls)
            {
                self.ttft_ms = Some(self.started.elapsed().as_millis() as u64);
            }
        }
        apply_usage(&mut self.reply, &val, &val["usage"]);
        Ok(())
    }

    pub fn finish(mut self, sink: &mut ChunkSink<'_>) -> Result<ModelReply, GrokError> {
        if !self.pending.is_empty() {
            let tail = std::mem::take(&mut self.pending);
            self.feed_raw_line(&tail, sink)?;
        }
        self.flush_frame(sink)?;
        if !self.saw_event {
            return Err(bad_response(self.model, "empty SSE stream", self.secret));
        }
        for (id, name, args) in self.calls.into_values() {
            let raw_args = Value::String(args);
            push_tool_call(
                &mut self.reply,
                self.model,
                (!id.is_empty()).then_some(id.as_str()),
                &name,
                Some(&raw_args),
                self.secret,
            )?;
        }
        self.reply.ttft_ms = self.ttft_ms;
        Ok(self.reply)
    }
}
