//! Gemini Developer API JSON request encoder and unary/SSE response decoder.

use super::{
    parse_retry_after_duration_ms, retry::parse_retry_after_header_ms, GeminiConfig, GeminiError,
    GeminiModelPricing, GeminiQuotaHint, GeminiUsage,
};
use impromptu_turn::{ChunkSink, Message, ModelReply, Part, StreamChunk, ToolCall, ToolResult};
use reqwest::header::HeaderMap;
use serde_json::{json, Map, Value};
use std::time::Instant;

fn encode_gemini_part(part: &Part) -> Value {
    match part {
        Part::Text { text } => json!({ "text": text }),
        Part::InlineData {
            mime_type,
            data_base64,
        } => json!({
            "inlineData": { "mimeType": mime_type, "data": data_base64 }
        }),
        Part::FileUri { mime_type, uri } => json!({
            "fileData": { "mimeType": mime_type, "fileUri": uri }
        }),
    }
}

fn format_tool_result(res: &ToolResult, split_tool_error: bool) -> Value {
    if split_tool_error {
        match &res.output {
            Ok(text) => json!({ "result": text }),
            Err(err) => json!({ "error": err }),
        }
    } else {
        let text = res.output.as_ref().map_or_else(
            |e| format!("Error executing {}: {e}", res.name),
            Clone::clone,
        );
        json!({ "result": text })
    }
}

fn encode_gemini_turn(msg: &Message, split_tool_error: bool) -> Value {
    let mut parts = Vec::new();
    for res in &msg.results {
        parts.push(json!({
            "functionResponse": {
                "name": res.name,
                "id": res.id,
                "response": format_tool_result(res, split_tool_error),
            }
        }));
        for p in &res.parts {
            parts.push(encode_gemini_part(p));
        }
    }
    let mut text_sig = if msg.calls.is_empty() {
        msg.signature.as_deref()
    } else {
        None
    };
    if msg.parts.is_empty() {
        if !msg.content.is_empty() {
            let mut p = json!({ "text": msg.content });
            if let Some(s) = text_sig.take() {
                p["thoughtSignature"] = json!(s);
            }
            parts.push(p);
        }
    } else {
        for p in &msg.parts {
            let mut gp = encode_gemini_part(p);
            if let Some(s) = text_sig.take() {
                gp["thoughtSignature"] = json!(s);
            }
            parts.push(gp);
        }
    }
    if let Some(s) = text_sig {
        parts.push(json!({ "text": "", "thoughtSignature": s }));
    }
    for call in &msg.calls {
        let mut fc = json!({
            "functionCall": { "name": call.name, "id": call.id, "args": call.args }
        });
        if let Some(sig) = &call.signature {
            fc["thoughtSignature"] = json!(sig);
        }
        parts.push(fc);
    }
    if parts.is_empty() {
        parts.push(json!({ "text": "" }));
    }
    let role = if msg.role == "user" { "user" } else { "model" };
    json!({ "role": role, "parts": parts })
}

pub fn sanitize_gemini_schema(val: &mut Value) {
    if *val == Value::Bool(true) {
        *val = json!({});
        return;
    }
    if let Some(arr) = val.as_array_mut() {
        for item in arr {
            sanitize_gemini_schema(item);
        }
        return;
    }
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    obj.remove("$schema");
    obj.remove("$id");
    obj.remove("additionalProperties");
    for k in ["anyOf", "oneOf", "allOf"] {
        if let Some(variants) = obj.get(k).and_then(Value::as_array) {
            let non_null: Vec<_> = variants
                .iter()
                .filter(|v| v["type"].as_str() != Some("null"))
                .collect();
            if variants.len() > 1
                && non_null.len() == 1
                && (k == "anyOf" || obj.get("type").is_none())
            {
                if let Some(inner) = non_null[0].as_object().cloned() {
                    obj.remove(k);
                    for (ik, iv) in inner {
                        obj.entry(ik).or_insert(iv);
                    }
                }
            }
        }
    }
    if let Some(Value::Array(ts)) = obj.get_mut("type") {
        ts.retain(|t| t != "null");
        if ts.len() == 1 {
            let single = ts.remove(0);
            obj.insert("type".into(), single);
        }
    }
    if let Some(Value::Array(es)) = obj.get_mut("enum") {
        es.retain(|v| !v.is_null());
    }
    for v in obj.values_mut() {
        sanitize_gemini_schema(v);
    }
}

#[derive(Debug, Clone, Default)]
pub struct GeminiRequestOpts<'a> {
    pub max_tokens: Option<u32>,
    pub temperature: Option<f64>,
    pub include_thoughts: Option<bool>,
    pub thinking_budget: Option<i32>,
    pub thinking_level: Option<&'a str>,
    pub google_search: bool,
    pub url_context: bool,
    pub split_tool_error: bool,
    pub join_system_prompt: bool,
    /// Optional canonical target model identifier; when set, prior assistant turns stamped with a
    /// different [`Message::model`] have foreign thought signatures sanitized for cross-model
    /// continuity.
    pub target_model: Option<&'a str>,
}

fn build_gemini_tools_array(tools: &[Value], google_search: bool, url_context: bool) -> Vec<Value> {
    let mut out = Vec::new();
    if !tools.is_empty() {
        let decls: Vec<Value> = tools
            .iter()
            .map(|t| {
                let mut decl = json!({
                    "name": t["name"],
                    "description": t["description"],
                });
                if t["parameters"].is_object() {
                    let mut params = t["parameters"].clone();
                    sanitize_gemini_schema(&mut params);
                    decl["parameters"] = params;
                }
                decl
            })
            .collect();
        out.push(json!({ "functionDeclarations": decls }));
    }
    if google_search {
        out.push(json!({ "googleSearch": {} }));
    }
    if url_context {
        out.push(json!({ "urlContext": {} }));
    }
    out
}

fn turn_has_function_call(turn: &Value) -> bool {
    turn.get("parts").and_then(Value::as_array).is_some_and(|ps| {
        ps.iter()
            .any(|p| p.get("functionCall").is_some() || p.get("function_call").is_some())
    })
}

/// Sanitizes serialized Gemini `contents` turns so requests never start with `role = "model"`
/// (e.g., `functionCall` immediately after `systemInstruction`), never have a mid-stream
/// `model -> model(functionCall)` transition, drop orphaned leading `functionResponse`-only turns,
/// and strip persisted `[model error: ...]` text-only turns.
pub fn sanitize_gemini_contents_json(contents: &mut Vec<Value>) {
    contents.retain(|c| {
        let Some(parts) = c.get("parts").and_then(Value::as_array) else {
            return false;
        };
        if parts.is_empty() {
            return false;
        }
        if c.get("role").and_then(Value::as_str) == Some("model")
            && parts.len() == 1
            && parts[0]
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|t| t.trim_start().starts_with("[model error:"))
        {
            return false;
        }
        true
    });
    while contents.first().is_some_and(|c| {
        c.get("role").and_then(Value::as_str) != Some("model")
            && c.get("parts")
                .and_then(Value::as_array)
                .is_some_and(|ps| {
                    !ps.is_empty() && ps.iter().all(|p| p.get("functionResponse").is_some())
                })
    }) {
        contents.remove(0);
    }
    let mut sanitized = Vec::with_capacity(contents.len() + 1);
    for turn in contents.drain(..) {
        let is_model = turn.get("role").and_then(Value::as_str) == Some("model");
        if is_model {
            let prev_is_user = sanitized
                .last()
                .is_some_and(|prev: &Value| prev.get("role").and_then(Value::as_str) != Some("model"));
            if sanitized.is_empty() || (!prev_is_user && turn_has_function_call(&turn)) {
                sanitized.push(json!({
                    "role": "user",
                    "parts": [{ "text": "[Compacted history] (resumed before model turn)" }],
                }));
            }
        }
        sanitized.push(turn);
    }
    *contents = sanitized;
}

pub fn build_gemini_request_body(
    msgs: &[Message],
    tools: &[Value],
    opts: &GeminiRequestOpts<'_>,
) -> Value {
    let mut body = Map::new();
    if opts.join_system_prompt {
        let sys: Vec<_> = msgs
            .iter()
            .filter(|m| m.role == "system")
            .map(|m| m.content.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if !sys.is_empty() {
            body.insert(
                "systemInstruction".into(),
                json!({ "parts": [{ "text": sys.join("\n\n") }] }),
            );
        }
    } else {
        let system_parts: Vec<Value> = msgs
            .iter()
            .filter(|m| m.role == "system" && !m.content.trim().is_empty())
            .map(|m| json!({ "text": m.content }))
            .collect();
        if !system_parts.is_empty() {
            body.insert("systemInstruction".into(), json!({ "parts": system_parts }));
        }
    }
    let target = opts.target_model.map(str::trim).filter(|s| !s.is_empty());
    let mut contents: Vec<Value> = msgs
        .iter()
        .filter(|m| m.role != "system")
        .map(|m| match target {
            Some(t) if super::message_is_cross_model(m, t) => {
                let (clean, _) = super::sanitize_cross_model_message(m, t, true);
                encode_gemini_turn(&clean, opts.split_tool_error)
            }
            _ => encode_gemini_turn(m, opts.split_tool_error),
        })
        .collect();
    sanitize_gemini_contents_json(&mut contents);
    body.insert("contents".into(), Value::Array(contents));

    let tool_entries = build_gemini_tools_array(tools, opts.google_search, opts.url_context);
    if !tool_entries.is_empty() {
        body.insert("tools".into(), Value::Array(tool_entries));
    }

    let mut gen = Map::new();
    if let Some(max_tok) = opts.max_tokens {
        gen.insert("maxOutputTokens".into(), json!(max_tok));
    }
    if let Some(temp) = opts.temperature {
        gen.insert("temperature".into(), json!(temp));
    }
    let mut thinking = Map::new();
    if let Some(inc) = opts.include_thoughts {
        thinking.insert("includeThoughts".into(), json!(inc));
    }
    if let Some(budget) = opts.thinking_budget {
        thinking.insert("thinkingBudget".into(), json!(budget));
    }
    if let Some(level) = opts.thinking_level.map(str::trim).filter(|s| !s.is_empty()) {
        thinking.insert("thinkingLevel".into(), json!(level));
    }
    if !thinking.is_empty() {
        gen.insert("thinkingConfig".into(), Value::Object(thinking));
    }
    if !gen.is_empty() {
        body.insert("generationConfig".into(), Value::Object(gen));
    }
    Value::Object(body)
}

pub(crate) fn build_generate_payload(
    cfg: &GeminiConfig,
    bare_model: &str,
    msgs: &[Message],
    tools: &[Value],
) -> Value {
    let target = super::canonical_provider_model_id("gemini", None, bare_model);
    build_gemini_request_body(
        msgs,
        tools,
        &GeminiRequestOpts {
            max_tokens: cfg.max_tokens,
            temperature: cfg.temperature,
            include_thoughts: cfg.include_thoughts,
            thinking_budget: cfg.thinking_budget,
            thinking_level: cfg.thinking_level.as_deref(),
            google_search: cfg.google_search,
            url_context: cfg.url_context,
            split_tool_error: true,
            join_system_prompt: false,
            target_model: target.as_deref(),
        },
    )
}

fn pick_str_field<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| v.get(*k).and_then(Value::as_str))
}

fn read_f64_field(v: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(Value::as_f64))
        .filter(|c| c.is_finite() && *c >= 0.0)
}

fn builtin_gemini_rates(bare_model: &str, tokens_in: u64) -> Option<GeminiModelPricing> {
    let m = bare_model.to_ascii_lowercase();
    if m.starts_with("gemini-2.5-pro") {
        let high = tokens_in > 200_000;
        return Some(GeminiModelPricing {
            input_per_1m: if high { 2.50 } else { 1.25 },
            cached_input_per_1m: Some(if high { 0.625 } else { 0.3125 }),
            output_per_1m: if high { 15.0 } else { 10.0 },
        });
    }
    if m.starts_with("gemini-2.5-flash-lite") {
        return Some(GeminiModelPricing {
            input_per_1m: 0.10,
            cached_input_per_1m: Some(0.025),
            output_per_1m: 0.40,
        });
    }
    if m.starts_with("gemini-2.5-flash") {
        return Some(GeminiModelPricing {
            input_per_1m: 0.30,
            cached_input_per_1m: Some(0.075),
            output_per_1m: 2.50,
        });
    }
    if m.starts_with("gemini-2.0-flash-lite") {
        return Some(GeminiModelPricing {
            input_per_1m: 0.075,
            cached_input_per_1m: Some(0.075),
            output_per_1m: 0.30,
        });
    }
    if m.starts_with("gemini-2.0-flash") {
        return Some(GeminiModelPricing {
            input_per_1m: 0.10,
            cached_input_per_1m: Some(0.025),
            output_per_1m: 0.40,
        });
    }
    None
}

pub(crate) fn compute_usage_cost(cfg: &GeminiConfig, bare_model: &str, usage: &mut GeminiUsage) {
    if usage.cost_usd.is_some() {
        return;
    }
    if cfg
        .tier
        .as_deref()
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("free"))
    {
        usage.cost_usd = Some(0.0);
        return;
    }
    let rate = cfg
        .pricing
        .get(bare_model)
        .copied()
        .or_else(|| {
            cfg.pricing
                .iter()
                .filter(|(k, _)| bare_model.starts_with(k.as_str()))
                .max_by_key(|(k, _)| k.len())
                .map(|(_, v)| *v)
        })
        .or_else(|| builtin_gemini_rates(bare_model, usage.tokens_in));
    let Some(r) = rate else { return };
    if usage.tokens_in == 0 && usage.tokens_out == 0 && usage.tokens_thought == 0 {
        return;
    }
    let cached = usage.tokens_cached.min(usage.tokens_in);
    let fresh_in = usage.tokens_in.saturating_sub(cached) as f64;
    let cached_rate = r.cached_input_per_1m.unwrap_or(r.input_per_1m);
    let out_toks = usage.tokens_out.saturating_add(usage.tokens_thought) as f64;
    let usd =
        (fresh_in * r.input_per_1m + (cached as f64) * cached_rate + out_toks * r.output_per_1m)
            / 1_000_000.0;
    if usd.is_finite() && usd >= 0.0 {
        usage.cost_usd = Some(usd);
    }
}

fn merge_gemini_usage(meta: &mut Map<String, Value>, val: &Value) {
    let val = val.get("response").filter(|r| r.is_object()).unwrap_or(val);
    let cost_keys = ["cost", "cost_usd", "total_cost", "costUsd"];
    if let Some(c) = read_f64_field(val, &cost_keys) {
        meta.insert("cost_usd".into(), json!(c));
    }
    let Some(um) = val
        .get("usageMetadata")
        .or_else(|| val.get("usage_metadata"))
    else {
        return;
    };
    if !um.is_object() {
        return;
    }
    let prompt_toks = ["promptTokenCount", "prompt_token_count"]
        .iter()
        .find_map(|k| um.get(*k).and_then(Value::as_u64));
    let tool_use_toks = ["toolUsePromptTokenCount", "tool_use_prompt_token_count"]
        .iter()
        .find_map(|k| um.get(*k).and_then(Value::as_u64));
    if let Some(tu) = tool_use_toks {
        meta.insert("tokens_tool_use".into(), json!(tu));
    }
    if prompt_toks.is_some() || tool_use_toks.is_some() {
        let total_in = prompt_toks.unwrap_or(0).saturating_add(tool_use_toks.unwrap_or(0));
        meta.insert("tokens_in".into(), json!(total_in));
    }
    for (dst, keys) in [
        (
            "tokens_out",
            &["candidatesTokenCount", "candidates_token_count"][..],
        ),
        (
            "tokens_thought",
            &["thoughtsTokenCount", "thoughts_token_count"],
        ),
        (
            "tokens_cached",
            &["cachedContentTokenCount", "cached_content_token_count"],
        ),
    ] {
        if let Some(n) = keys.iter().find_map(|k| um.get(*k).and_then(Value::as_u64)) {
            meta.insert(dst.into(), json!(n));
        }
    }
    if let Some(c) = read_f64_field(um, &cost_keys) {
        meta.insert("cost_usd".into(), json!(c));
    }
}

fn hdr_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn hdr_f64(headers: &HeaderMap, name: &str) -> Option<f64> {
    hdr_str(headers, name)?
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
}

pub(crate) fn extract_quota_hint(
    status: u16,
    headers: &HeaderMap,
    body: Option<&str>,
    surface: &str,
    tier: &str,
    now_ms: i64,
) -> Option<GeminiQuotaHint> {
    let lim_req = hdr_f64(headers, "x-ratelimit-limit-requests")
        .or_else(|| hdr_f64(headers, "x-ratelimit-limit"));
    let rem_req = hdr_f64(headers, "x-ratelimit-remaining-requests")
        .or_else(|| hdr_f64(headers, "x-ratelimit-remaining"));
    let lim_tok = hdr_f64(headers, "x-ratelimit-limit-tokens");
    let rem_tok = hdr_f64(headers, "x-ratelimit-remaining-tokens");
    let (cap, rem_units, unit, reset_raw) = if lim_req.is_some() || rem_req.is_some() {
        (
            lim_req,
            rem_req,
            Some("requests".to_string()),
            hdr_str(headers, "x-ratelimit-reset-requests")
                .or_else(|| hdr_str(headers, "x-ratelimit-reset")),
        )
    } else if lim_tok.is_some() || rem_tok.is_some() {
        (
            lim_tok,
            rem_tok,
            Some("tokens".to_string()),
            hdr_str(headers, "x-ratelimit-reset-tokens")
                .or_else(|| hdr_str(headers, "x-ratelimit-reset")),
        )
    } else {
        (None, None, None, hdr_str(headers, "x-ratelimit-reset"))
    };

    let mut reset_after_ms = reset_raw
        .and_then(parse_retry_after_duration_ms)
        .or_else(|| {
            hdr_str(headers, "retry-after")
                .and_then(|v| parse_retry_after_header_ms(v, (now_ms.max(0) as u64) / 1_000))
        });
    let mut bucket_id = hdr_str(headers, "x-ratelimit-bucket").map(str::to_string);
    let mut quota_metric: Option<String> = None;

    if status == 429 {
        if let Some(details) = body
            .and_then(|b| serde_json::from_str::<Value>(b).ok())
            .and_then(|v| v.pointer("/error/details").cloned())
            .and_then(|d| d.as_array().cloned())
        {
            for det in details {
                if let Some(delay) = det
                    .get("retryDelay")
                    .and_then(Value::as_str)
                    .and_then(parse_retry_after_duration_ms)
                {
                    reset_after_ms = Some(reset_after_ms.map_or(delay, |prev| prev.max(delay)));
                }
                if let Some(viol) = det
                    .get("violations")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                {
                    if bucket_id.is_none() {
                        bucket_id = viol
                            .get("quotaId")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                    }
                    if quota_metric.is_none() {
                        quota_metric = viol
                            .get("quotaMetric")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                    }
                }
            }
        }
    }

    let remaining_fraction = match (rem_units, cap) {
        (Some(r), Some(c)) if c > 0.0 => Some((r / c).clamp(0.0, 1.0)),
        _ if status == 429 => Some(0.0),
        _ => None,
    };
    if status != 429
        && remaining_fraction.is_none()
        && cap.is_none()
        && reset_after_ms.is_none()
        && bucket_id.is_none()
    {
        return None;
    }
    let bid = bucket_id.unwrap_or_else(|| tier.to_string());
    let reset_time_ms = reset_after_ms.map(|ms| now_ms.saturating_add(ms as i64));
    let ratelimit_headers: Vec<(String, String)> = headers
        .iter()
        .filter_map(|(k, v)| {
            let name = k.as_str();
            if !(name.starts_with("x-ratelimit") || name.starts_with("retry-after")) {
                return None;
            }
            let val = v.to_str().ok()?.trim();
            (!val.is_empty()).then(|| (name.to_string(), val.to_string()))
        })
        .collect();
    Some(GeminiQuotaHint {
        bucket_key: format!("gemini:{surface}:{bid}"),
        bucket_id: bid,
        surface: surface.to_string(),
        remaining_fraction,
        capacity: cap,
        capacity_unit: unit.or(quota_metric),
        remaining_units_est: rem_units,
        reset_time_ms,
        reset_after_ms,
        ratelimit_headers,
    })
}

#[derive(Debug, Clone, Default)]
pub struct GeminiChunkMeta {
    pub had_parts: bool,
    pub finish_reason: Option<String>,
    pub finish_message: Option<String>,
}

fn is_invalid_function_call_finish(reason: &str) -> bool {
    matches!(
        reason.trim().to_ascii_uppercase().as_str(),
        "MALFORMED_FUNCTION_CALL" | "INVALID_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL"
    )
}

fn parse_tool_args(raw: Option<&Value>, model: &str, name: &str) -> Result<Value, GeminiError> {
    match raw {
        None | Some(Value::Null) => Ok(json!({})),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(json!({})),
        Some(Value::String(s)) => {
            let parsed: Value =
                serde_json::from_str(s).map_err(|e| GeminiError::InvalidFunctionCall {
                    model: model.into(),
                    finish_reason: Some("INVALID_FUNCTION_CALL".into()),
                    reason: format!("{name}: invalid JSON arguments: {e}"),
                })?;
            if parsed.is_object() {
                Ok(parsed)
            } else {
                Err(GeminiError::InvalidFunctionCall {
                    model: model.into(),
                    finish_reason: Some("INVALID_FUNCTION_CALL".into()),
                    reason: format!("unexpected {name} arguments type (expected JSON object)"),
                })
            }
        }
        Some(v @ Value::Object(_)) => Ok(v.clone()),
        Some(_) => Err(GeminiError::InvalidFunctionCall {
            model: model.into(),
            finish_reason: Some("INVALID_FUNCTION_CALL".into()),
            reason: format!("unexpected {name} arguments type (expected JSON object)"),
        }),
    }
}

pub fn decode_gemini_candidate(
    rep: &mut ModelReply,
    val: &Value,
    model: &str,
    mut sink: Option<&mut ChunkSink<'_>>,
    show_thoughts: bool,
    require_tool_name: bool,
) -> Result<GeminiChunkMeta, GeminiError> {
    let val = val.get("response").filter(|r| r.is_object()).unwrap_or(val);
    merge_gemini_usage(&mut rep.meta, val);
    let cand = val.pointer("/candidates/0");
    let non_empty_fld = |keys: &[&str]| {
        cand.and_then(|c| pick_str_field(c, keys))
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
    };
    let mut meta = GeminiChunkMeta {
        had_parts: false,
        finish_reason: non_empty_fld(&["finishReason", "finish_reason"]),
        finish_message: non_empty_fld(&["finishMessage", "finish_message"]),
    };
    let Some(parts) = cand
        .and_then(|c| c.pointer("/content/parts"))
        .and_then(Value::as_array)
    else {
        return Ok(meta);
    };
    meta.had_parts = true;
    for part in parts {
        let is_thought = part["thought"] == Value::Bool(true)
            || part["rawThought"] == Value::Bool(true)
            || part["raw_thought"] == Value::Bool(true);
        let sig =
            pick_str_field(part, &["thoughtSignature", "thought_signature"]).map(str::to_string);
        if let Some(txt) = part
            .get("text")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        {
            if is_thought {
                if show_thoughts {
                    rep.thought.push_str(txt);
                    if let Some(cb) = sink.as_deref_mut() {
                        cb(StreamChunk::Thought(txt.into()));
                    }
                }
            } else {
                rep.text.push_str(txt);
                if let Some(cb) = sink.as_deref_mut() {
                    cb(StreamChunk::Text(txt.into()));
                }
            }
        }
        if !is_thought {
            if let Some(fc) = part
                .get("functionCall")
                .or_else(|| part.get("function_call"))
            {
                let name = fc.get("name").and_then(Value::as_str).unwrap_or("").trim();
                if require_tool_name && name.is_empty() {
                    return Err(GeminiError::InvalidFunctionCall {
                        model: model.into(),
                        finish_reason: meta.finish_reason.clone(),
                        reason: "functionCall missing tool name".into(),
                    });
                }
                let id = fc
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("call_{}", rep.calls.len() + 1));
                let args = parse_tool_args(fc.get("args"), model, name)?;
                rep.calls.push(ToolCall {
                    id,
                    name: name.into(),
                    args,
                    signature: sig,
                });
                continue;
            }
        }
        if let Some(s) = sig {
            rep.signature = Some(s);
        }
    }
    Ok(meta)
}

pub fn decode_gemini_chunk(
    val: &Value,
    rep: &mut ModelReply,
    sink: Option<&mut ChunkSink<'_>>,
) -> Result<(Option<String>, Option<String>), GeminiError> {
    let meta = decode_gemini_candidate(rep, val, "", sink, true, true)?;
    Ok((meta.finish_reason, meta.finish_message))
}

fn check_empty_finish(
    rep: &ModelReply,
    val: &Value,
    finish: Option<&str>,
    finish_msg: Option<&str>,
    model: &str,
) -> Result<(), GeminiError> {
    if let Some(fr) = finish.filter(|r| is_invalid_function_call_finish(r)) {
        if rep.calls.is_empty() {
            let reason = finish_msg.filter(|m| !m.trim().is_empty()).map_or_else(
                || format!("model returned finishReason={fr}"),
                str::to_string,
            );
            return Err(GeminiError::InvalidFunctionCall {
                model: model.into(),
                finish_reason: Some(fr.to_string()),
                reason,
            });
        }
    }
    if !rep.text.is_empty() || !rep.thought.is_empty() || !rep.calls.is_empty() {
        return Ok(());
    }
    if let Some(block) = val
        .pointer("/promptFeedback/blockReason")
        .and_then(Value::as_str)
    {
        return Err(GeminiError::InvalidResponse {
            model: model.into(),
            reason: format!("prompt blocked ({block})"),
        });
    }
    if let Some(fr) = finish.filter(|r| !matches!(*r, "STOP" | "MAX_TOKENS")) {
        return Err(GeminiError::InvalidResponse {
            model: model.into(),
            reason: format!("empty candidate (finishReason={fr})"),
        });
    }
    Ok(())
}

pub(crate) fn parse_unary_reply(raw: &str, model: &str) -> Result<ModelReply, GeminiError> {
    let val: Value = serde_json::from_str(raw).map_err(|e| GeminiError::InvalidResponse {
        model: model.into(),
        reason: format!("invalid JSON: {e}"),
    })?;
    let mut rep = ModelReply::default();
    let meta = decode_gemini_candidate(&mut rep, &val, model, None, true, true)?;
    check_empty_finish(
        &rep,
        &val,
        meta.finish_reason.as_deref(),
        meta.finish_message.as_deref(),
        model,
    )?;
    if !meta.had_parts && rep.text.is_empty() && rep.calls.is_empty() {
        return Err(GeminiError::InvalidResponse {
            model: model.into(),
            reason: "missing candidate content parts".into(),
        });
    }
    Ok(rep)
}

#[derive(Debug, Default)]
pub struct SseFrameBuffer {
    event: String,
    data: String,
}

impl SseFrameBuffer {
    pub fn feed_line(&mut self, raw: &str) -> Option<(String, String)> {
        let line = raw.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            return self.flush();
        }
        if let Some(ev) = line.strip_prefix("event:") {
            self.event = ev.trim().into();
        } else if let Some(d) = line.strip_prefix("data:") {
            if !self.data.is_empty() {
                self.data.push('\n');
            }
            self.data.push_str(d.strip_prefix(' ').unwrap_or(d));
        }
        None
    }

    pub fn flush(&mut self) -> Option<(String, String)> {
        let (ev, data) = (
            std::mem::take(&mut self.event),
            std::mem::take(&mut self.data),
        );
        let trimmed = data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return None;
        }
        Some((ev, trimmed.to_string()))
    }
}

pub fn drain_sse_bytes<E>(
    buf: &mut Vec<u8>,
    mut on_line: impl FnMut(&str) -> Result<(), E>,
) -> Result<(), E> {
    while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
        let line: Vec<u8> = buf.drain(..=pos).collect();
        on_line(&String::from_utf8_lossy(&line))?;
    }
    Ok(())
}

pub fn drain_sse_tail<E>(
    buf: &mut Vec<u8>,
    mut on_line: impl FnMut(&str) -> Result<(), E>,
) -> Result<(), E> {
    if !buf.is_empty() {
        on_line(&String::from_utf8_lossy(buf))?;
        buf.clear();
    }
    Ok(())
}

pub(crate) struct GeminiStreamDecoder {
    model: String,
    started: Instant,
    frame: SseFrameBuffer,
    ttft_ms: Option<u64>,
    reply: ModelReply,
    last_val: Value,
    last_finish: Option<String>,
    last_finish_msg: Option<String>,
}

impl GeminiStreamDecoder {
    pub(crate) fn new(model: &str, started: Instant) -> Self {
        Self {
            model: model.into(),
            started,
            frame: SseFrameBuffer::default(),
            ttft_ms: None,
            reply: ModelReply::default(),
            last_val: Value::Null,
            last_finish: None,
            last_finish_msg: None,
        }
    }

    pub(crate) fn feed_line(
        &mut self,
        raw: &str,
        sink: &mut ChunkSink<'_>,
    ) -> Result<(), GeminiError> {
        if let Some((_, payload)) = self.frame.feed_line(raw) {
            self.apply_payload(&payload, sink)?;
        }
        Ok(())
    }

    fn apply_payload(
        &mut self,
        payload: &str,
        sink: &mut ChunkSink<'_>,
    ) -> Result<(), GeminiError> {
        let val: Value =
            serde_json::from_str(payload).map_err(|e| GeminiError::InvalidResponse {
                model: self.model.clone(),
                reason: format!("invalid SSE JSON: {e}"),
            })?;
        let prev = (self.reply.thought.len(), self.reply.text.len());
        let meta =
            decode_gemini_candidate(&mut self.reply, &val, &self.model, Some(sink), true, true)?;
        if meta.finish_reason.is_some() {
            self.last_finish = meta.finish_reason;
        }
        if meta.finish_message.is_some() {
            self.last_finish_msg = meta.finish_message;
        }
        self.last_val = val;
        if (self.reply.thought.len(), self.reply.text.len()) != prev {
            self.ttft_ms
                .get_or_insert_with(|| self.started.elapsed().as_millis() as u64);
        }
        Ok(())
    }

    pub(crate) fn finish(mut self, sink: &mut ChunkSink<'_>) -> Result<ModelReply, GeminiError> {
        if let Some((_, payload)) = self.frame.flush() {
            self.apply_payload(&payload, sink)?;
        }
        check_empty_finish(
            &self.reply,
            &self.last_val,
            self.last_finish.as_deref(),
            self.last_finish_msg.as_deref(),
            &self.model,
        )?;
        self.reply.ttft_ms = self.ttft_ms;
        Ok(self.reply)
    }
}
