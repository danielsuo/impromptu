//! Gemini Developer API JSON request encoder and unary/SSE response decoder.

use super::{
    parse_retry_after_duration_ms, retry::parse_retry_after_header_ms, GeminiConfig, GeminiError,
    GeminiModelPricing, GeminiQuotaHint, GeminiUsage,
};
use impromptu_core::agent::{
    ChunkSink, Message, ModelReply, Part, StreamChunk, ToolCall, ToolResult,
};
use reqwest::header::HeaderMap;
use serde_json::{json, Map, Value};
use std::borrow::Cow;
use std::collections::HashMap;
use std::time::Instant;

/// The six canonical `computer_*` tool names required to activate Gemini's
/// opt-in native `computerUse` wire adapter (`specs/computer-use.md` §5.2).
pub const CANONICAL_COMPUTER_TOOLS: &[&str] = &[
    "computer_session",
    "computer_snapshot",
    "computer_screenshot",
    "computer_zoom",
    "computer_act",
    "computer_navigate",
];
const HYBRID_OMITTED_COMPUTER_TOOLS: &[&str] = &[
    "computer_act",
    "computer_navigate",
    "computer_screenshot",
];
const DEFAULT_NATIVE_SCROLL_PX: f64 = 480.0;
const NORM_MAX: f64 = 1000.0;

/// Options controlling Gemini's opt-in native `computerUse` wire translation
/// (zero crate dependency on `packages/computer`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GeminiComputerUseOpts<'a> {
    pub hybrid_tools: bool,
    pub environment: Option<&'a str>,
    pub search_url_template: Option<&'a str>,
}

/// Returns `true` iff all six canonical `computer_*` tool specs appear in `tools`.
pub fn has_canonical_computer_tools(tools: &[Value]) -> bool {
    CANONICAL_COMPUTER_TOOLS.iter().all(|want| {
        tools
            .iter()
            .any(|t| t.get("name").and_then(Value::as_str) == Some(*want))
    })
}

fn percent_encode_query(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode_query(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = std::str::from_utf8(&bytes[i + 1..i + 3])
                .map_err(|_| ())
                .and_then(|h| u8::from_str_radix(h, 16).map_err(|_| ()))
            {
                out.push(v);
                i += 3;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_norm_coord(args: &Map<String, Value>, key: &str) -> Result<f64, String> {
    let v = args
        .get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("missing numeric '{key}' coordinate in 0..=1000"))?;
    if !v.is_finite() || !(0.0..=NORM_MAX).contains(&v) {
        return Err(format!("coordinate '{key}' ({v}) must be finite in 0..=1000"));
    }
    Ok(v)
}

fn is_native_computer_fn(name: &str) -> bool {
    matches!(
        name,
        "open_web_browser"
            | "navigate"
            | "search"
            | "click_at"
            | "hover_at"
            | "type_text_at"
            | "key_combination"
            | "scroll_document"
            | "scroll_at"
            | "drag_and_drop"
            | "go_back"
            | "go_forward"
            | "wait_5_seconds"
    )
}

/// Translates one Gemini predefined `0..=1000` `computer_use` call into a
/// canonical `(tool_name, args)` pair (`None` when `name` is not a predefined
/// `computer_use` function). Preserves `safety_decision` and `approval_id` so
/// every call flows through `computer_policy` unchanged.
pub fn translate_computer_use_call(
    name: &str,
    raw_args: &Value,
    search_url_template: Option<&str>,
) -> Result<Option<(&'static str, Value)>, String> {
    if !is_native_computer_fn(name) {
        return Ok(None);
    }
    let args = raw_args
        .as_object()
        .ok_or_else(|| format!("native computer_use call '{name}' requires a JSON object"))?;
    let mut out = Map::new();
    out.insert("_native_fn".into(), json!(name));
    if let Some(sd) = args.get("safety_decision").filter(|v| !v.is_null()) {
        out.insert("safety_decision".into(), sd.clone());
    }
    for opt_k in ["approval_id", "session_id"] {
        if let Some(s) = args.get(opt_k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            out.insert(opt_k.into(), json!(s));
        }
    }
    let tool = match name {
        "open_web_browser" => {
            out.insert("action".into(), json!("open"));
            if let Some(u) = args.get("url").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                out.insert("url".into(), json!(u));
            }
            "computer_session"
        }
        "navigate" => {
            let u = args
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "navigate requires a non-empty 'url'".to_string())?;
            out.insert("action".into(), json!("goto"));
            out.insert("url".into(), json!(u));
            "computer_navigate"
        }
        "search" => {
            let tmpl = search_url_template
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "native 'search' is disabled unless computer_use_search_url_template is configured"
                        .to_string()
                })?;
            let q = args
                .get("query")
                .or_else(|| args.get("text"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let enc = percent_encode_query(q);
            let url = if tmpl.contains("{query}") {
                tmpl.replace("{query}", &enc)
            } else {
                format!("{tmpl}{enc}")
            };
            out.insert("action".into(), json!("goto"));
            out.insert("url".into(), json!(url));
            "computer_navigate"
        }
        "go_back" | "go_forward" => {
            out.insert(
                "action".into(),
                json!(if name == "go_back" { "back" } else { "forward" }),
            );
            "computer_navigate"
        }
        "click_at" | "hover_at" => {
            out.insert(
                "action".into(),
                json!(if name == "click_at" { "click" } else { "move" }),
            );
            out.insert("x".into(), json!(parse_norm_coord(args, "x")?));
            out.insert("y".into(), json!(parse_norm_coord(args, "y")?));
            out.insert("screenshot".into(), json!(true));
            "computer_act"
        }
        "type_text_at" => {
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| "type_text_at requires string 'text'".to_string())?;
            out.insert("action".into(), json!("type"));
            out.insert("x".into(), json!(parse_norm_coord(args, "x")?));
            out.insert("y".into(), json!(parse_norm_coord(args, "y")?));
            out.insert("text".into(), json!(text));
            out.insert(
                "clear_first".into(),
                json!(args.get("clear_before_typing").and_then(Value::as_bool).unwrap_or(true)),
            );
            out.insert(
                "press_enter".into(),
                json!(args.get("press_enter").and_then(Value::as_bool).unwrap_or(true)),
            );
            out.insert("screenshot".into(), json!(true));
            "computer_act"
        }
        "key_combination" => {
            let keys = args
                .get("keys")
                .or_else(|| args.get("key"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "key_combination requires non-empty 'keys'".to_string())?;
            out.insert("action".into(), json!("key"));
            out.insert("key".into(), json!(keys));
            out.insert("screenshot".into(), json!(true));
            "computer_act"
        }
        "scroll_document" | "scroll_at" => {
            let dir = args
                .get("direction")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{name} requires 'direction'"))?;
            let mag = args
                .get("magnitude")
                .and_then(Value::as_f64)
                .unwrap_or(DEFAULT_NATIVE_SCROLL_PX);
            if !mag.is_finite() || mag <= 0.0 || mag > 20_000.0 {
                return Err(format!("invalid scroll magnitude ({mag})"));
            }
            let (dx, dy) = match dir.trim().to_ascii_lowercase().as_str() {
                "down" => (0.0, mag),
                "up" => (0.0, -mag),
                "right" => (mag, 0.0),
                "left" => (-mag, 0.0),
                other => return Err(format!("unsupported scroll direction '{other}'")),
            };
            out.insert("action".into(), json!("scroll"));
            if name == "scroll_at" {
                out.insert("x".into(), json!(parse_norm_coord(args, "x")?));
                out.insert("y".into(), json!(parse_norm_coord(args, "y")?));
            }
            out.insert("delta_x".into(), json!(dx));
            out.insert("delta_y".into(), json!(dy));
            out.insert("screenshot".into(), json!(true));
            "computer_act"
        }
        "drag_and_drop" => {
            out.insert("action".into(), json!("drag"));
            out.insert("x".into(), json!(parse_norm_coord(args, "x")?));
            out.insert("y".into(), json!(parse_norm_coord(args, "y")?));
            out.insert("to_x".into(), json!(parse_norm_coord(args, "destination_x")?));
            out.insert("to_y".into(), json!(parse_norm_coord(args, "destination_y")?));
            out.insert("screenshot".into(), json!(true));
            "computer_act"
        }
        "wait_5_seconds" => {
            out.insert("action".into(), json!("wait"));
            out.insert("wait_ms".into(), json!(5_000));
            out.insert("screenshot".into(), json!(true));
            "computer_act"
        }
        _ => return Ok(None),
    };
    Ok(Some((tool, Value::Object(out))))
}

/// Translates any predefined Gemini `computer_use` calls on `reply` in place,
/// preserving `call.id` and `call.signature` (`thoughtSignature`).
pub fn translate_computer_use_reply_calls(
    reply: &mut ModelReply,
    model: &str,
    search_url_template: Option<&str>,
) -> Result<(), GeminiError> {
    for call in &mut reply.calls {
        match translate_computer_use_call(&call.name, &call.args, search_url_template) {
            Ok(Some((tool, args))) => {
                call.name = tool.to_string();
                call.args = args;
            }
            Ok(None) => {}
            Err(reason) => {
                return Err(GeminiError::InvalidFunctionCall {
                    model: model.to_string(),
                    finish_reason: None,
                    reason,
                });
            }
        }
    }
    Ok(())
}

/// Restores a canonical `computer_*` call carrying `_native_fn` back to its
/// Gemini predefined `functionCall.{name, args}` for multi-turn history replay.
pub fn restore_native_computer_use_call(
    tool_name: &str,
    args: &Value,
    search_url_template: Option<&str>,
) -> Option<(String, Value)> {
    if !matches!(tool_name, "computer_session" | "computer_act" | "computer_navigate") {
        return None;
    }
    let map = args.as_object()?;
    let nf = map.get("_native_fn")?.as_str()?.trim();
    if !is_native_computer_fn(nf) {
        return None;
    }
    let mut out = Map::new();
    let copy = |dst: &mut Map<String, Value>, src_k: &str, dst_k: &str| {
        if let Some(v) = map.get(src_k).filter(|v| !v.is_null()) {
            dst.insert(dst_k.into(), v.clone());
        }
    };
    match nf {
        "open_web_browser" | "navigate" => copy(&mut out, "url", "url"),
        "search" => {
            if let (Some(url), Some(tmpl)) = (
                map.get("url").and_then(Value::as_str),
                search_url_template.map(str::trim).filter(|s| !s.is_empty()),
            ) {
                let enc = if let Some((pre, post)) = tmpl.split_once("{query}") {
                    url.strip_prefix(pre).and_then(|r| r.strip_suffix(post))
                } else {
                    url.strip_prefix(tmpl)
                };
                if let Some(q) = enc {
                    out.insert("query".into(), json!(percent_decode_query(q)));
                }
            }
        }
        "click_at" | "hover_at" => {
            copy(&mut out, "x", "x");
            copy(&mut out, "y", "y");
        }
        "type_text_at" => {
            copy(&mut out, "x", "x");
            copy(&mut out, "y", "y");
            copy(&mut out, "text", "text");
            copy(&mut out, "clear_first", "clear_before_typing");
            copy(&mut out, "press_enter", "press_enter");
        }
        "key_combination" => copy(&mut out, "key", "keys"),
        "scroll_document" | "scroll_at" => {
            if nf == "scroll_at" {
                copy(&mut out, "x", "x");
                copy(&mut out, "y", "y");
            }
            let dx = map.get("delta_x").and_then(Value::as_f64).unwrap_or(0.0);
            let dy = map.get("delta_y").and_then(Value::as_f64).unwrap_or(0.0);
            let (dir, mag) = if dx.abs() > dy.abs() {
                (if dx >= 0.0 { "right" } else { "left" }, dx.abs())
            } else {
                (if dy >= 0.0 { "down" } else { "up" }, dy.abs())
            };
            out.insert("direction".into(), json!(dir));
            if nf == "scroll_at" || (mag > 0.0 && (mag - DEFAULT_NATIVE_SCROLL_PX).abs() > f64::EPSILON) {
                out.insert("magnitude".into(), json!(mag));
            }
        }
        "drag_and_drop" => {
            copy(&mut out, "x", "x");
            copy(&mut out, "y", "y");
            copy(&mut out, "to_x", "destination_x");
            copy(&mut out, "to_y", "destination_y");
        }
        "go_back" | "go_forward" | "wait_5_seconds" => {}
        _ => return None,
    }
    copy(&mut out, "safety_decision", "safety_decision");
    Some((nf.to_string(), Value::Object(out)))
}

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

fn encode_gemini_turn(
    msg: &Message,
    split_tool_error: bool,
    cu: Option<GeminiComputerUseOpts<'_>>,
    native_calls: &mut HashMap<String, (String, String)>,
) -> Value {
    let mut parts = Vec::new();
    for res in &msg.results {
        let native_name = cu.and_then(|_| {
            if res.id.is_empty() {
                return None;
            }
            let matches = native_calls
                .get(&res.id)
                .is_some_and(|(canon, _)| canon == &res.name);
            matches
                .then(|| native_calls.remove(&res.id).map(|(_, nf)| nf))
                .flatten()
        });
        if let Some(native_name) = native_name {
            let mut resp = format_tool_result(res, split_tool_error);
            if let (Ok(text), Some(obj)) = (&res.output, resp.as_object_mut()) {
                if let Ok(parsed) = serde_json::from_str::<Value>(text) {
                    if let Some(url) = parsed
                        .get("url")
                        .or_else(|| parsed.pointer("/target/url"))
                        .or_else(|| parsed.pointer("/session/target/url"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        obj.insert("url".into(), json!(url));
                    }
                    if parsed
                        .get("safety_acknowledgement")
                        .and_then(Value::as_str)
                        == Some("true")
                    {
                        obj.insert("safety_acknowledgement".into(), json!("true"));
                    }
                }
            }
            let mut fr = json!({
                "name": native_name,
                "id": res.id,
                "response": resp,
            });
            // Gemini's FunctionResponsePart accepts only inlineData and fileData;
            // emit text parts (such as pruned-screenshot receipts) as sibling
            // Content parts after the functionResponse.
            let mut fr_parts = Vec::new();
            let mut sibling_parts = Vec::new();
            for p in &res.parts {
                match p {
                    Part::InlineData { .. } | Part::FileUri { .. } => {
                        fr_parts.push(encode_gemini_part(p));
                    }
                    Part::Text { .. } => {
                        sibling_parts.push(encode_gemini_part(p));
                    }
                }
            }
            if !fr_parts.is_empty() {
                fr["parts"] = Value::Array(fr_parts);
            }
            parts.push(json!({ "functionResponse": fr }));
            parts.extend(sibling_parts);
        } else {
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
        let mut fc = if let Some((nf, nargs)) = cu.and_then(|c| {
            restore_native_computer_use_call(&call.name, &call.args, c.search_url_template)
        }) {
            if !call.id.is_empty() {
                native_calls.insert(call.id.clone(), (call.name.clone(), nf.clone()));
            }
            json!({ "functionCall": { "name": nf, "id": call.id, "args": nargs } })
        } else {
            if !call.id.is_empty() {
                native_calls.remove(&call.id);
            }
            json!({ "functionCall": { "name": call.name, "id": call.id, "args": call.args } })
        };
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

/// Field names shared by Gemini Developer API (`v1beta`) and Vertex AI `Schema` protos.
const GEMINI_SCHEMA_ALLOWED_KEYS: &[&str] = &[
    "type",
    "format",
    "title",
    "description",
    "nullable",
    "default",
    "items",
    "minItems",
    "maxItems",
    "enum",
    "properties",
    "propertyOrdering",
    "required",
    "minProperties",
    "maxProperties",
    "minimum",
    "maximum",
    "minLength",
    "maxLength",
    "pattern",
    "example",
    "anyOf",
];

/// Fields permitted alongside `anyOf` by Gemini/Vertex function-schema validation.
const GEMINI_ANY_OF_SIBLING_KEYS: &[&str] =
    &["anyOf", "title", "description", "default", "nullable"];

/// Fields permitted when `type` is omitted on a schema node.
const GEMINI_UNTYPED_ALLOWED_KEYS: &[&str] = &["anyOf", "title", "description", "default"];

const GEMINI_VALID_TYPES: &[&str] =
    &["string", "number", "integer", "boolean", "array", "object", "null"];

const MAX_SCHEMA_SANITIZE_DEPTH: usize = 64;
const MAX_SCHEMA_NOTE_VALUE_LEN: usize = 120;

fn is_valid_gemini_type(s: &str) -> bool {
    GEMINI_VALID_TYPES.iter().any(|t| s.eq_ignore_ascii_case(t))
}

fn schema_type_is(obj: &Map<String, Value>, expected: &str) -> bool {
    obj.get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| t.eq_ignore_ascii_case(expected))
}

fn is_null_schema_branch(v: &Value) -> bool {
    let Some(o) = v.as_object() else {
        return false;
    };
    if schema_type_is(o, "null") {
        return true;
    }
    if o.get("type").is_none() && o.get("const").is_some_and(Value::is_null) {
        return true;
    }
    o.get("type")
        .and_then(Value::as_array)
        .is_some_and(|a| a.len() == 1 && a[0].as_str().is_some_and(|t| t.eq_ignore_ascii_case("null")))
}

fn append_schema_note(obj: &mut Map<String, Value>, note: String) {
    match obj.get_mut("description") {
        Some(Value::String(existing)) if !existing.trim().is_empty() => {
            if !existing.contains(&note) {
                let trimmed = existing.trim_end();
                let merged = format!("{trimmed} ({note})");
                *existing = merged;
            }
        }
        _ => {
            obj.insert("description".into(), Value::String(note));
        }
    }
}

fn infer_scalar_value_type(v: &Value) -> Option<&'static str> {
    match v {
        Value::String(_) => Some("string"),
        Value::Bool(_) => Some("boolean"),
        Value::Number(n) if n.is_i64() || n.is_u64() => Some("integer"),
        Value::Number(_) => Some("number"),
        Value::Array(_) => Some("array"),
        Value::Object(_) => Some("object"),
        Value::Null => None,
    }
}

fn push_unique_string(arr: &mut Vec<Value>, s: String) {
    if !arr.iter().any(|v| v.as_str() == Some(s.as_str())) {
        arr.push(Value::String(s));
    }
}

fn merge_schema_object_into(dst: &mut Map<String, Value>, src: Map<String, Value>) {
    for (k, v) in src {
        match k.as_str() {
            "properties" => {
                if let Value::Object(src_props) = v {
                    if let Some(Value::Object(dst_props)) = dst.get_mut("properties") {
                        for (pk, pv) in src_props {
                            dst_props.entry(pk).or_insert(pv);
                        }
                    } else {
                        dst.insert("properties".into(), Value::Object(src_props));
                    }
                }
            }
            "required" => {
                if let Value::Array(src_req) = v {
                    let entry = dst
                        .entry("required")
                        .or_insert_with(|| Value::Array(Vec::new()));
                    if let Value::Array(dst_req) = entry {
                        for item in src_req {
                            if let Value::String(s) = item {
                                push_unique_string(dst_req, s);
                            }
                        }
                    }
                }
            }
            _ => {
                dst.entry(k).or_insert(v);
            }
        }
    }
}

fn resolve_local_ref<'a>(raw_ref: &str, defs: &'a Map<String, Value>) -> Option<(String, &'a Value)> {
    let raw_key = raw_ref
        .strip_prefix("#/$defs/")
        .or_else(|| raw_ref.strip_prefix("#/definitions/"))?;
    if raw_key.contains('/') {
        return None;
    }
    let key = raw_key.replace("~1", "/").replace("~0", "~");
    let target = defs.get(&key)?;
    Some((key, target))
}

fn sanitize_combinator_branches(
    variants: Vec<Value>,
    defs: &Map<String, Value>,
    active_refs: &mut Vec<String>,
    depth: usize,
) -> (Vec<Value>, bool) {
    let mut had_null = false;
    let mut out = Vec::new();
    for v in variants {
        if v == Value::Bool(false) {
            continue;
        }
        if is_null_schema_branch(&v) {
            had_null = true;
            continue;
        }
        let mut branch = v;
        sanitize_gemini_schema_inner(&mut branch, defs, active_refs, depth + 1);
        if branch.as_object().is_some_and(|o| schema_type_is(o, "null")) {
            had_null = true;
            continue;
        }
        // Flatten pure nested `{"anyOf": [...]}` wrappers to avoid redundant nesting.
        let nested = branch.as_object().and_then(|o| {
            (o.len() == 1)
                .then(|| o.get("anyOf").and_then(Value::as_array).cloned())
                .flatten()
        });
        if let Some(inner) = nested {
            out.extend(inner);
        } else {
            out.push(branch);
        }
    }
    (out, had_null)
}

fn is_object_branch(v: &Value) -> bool {
    v.as_object().is_some_and(|o| {
        schema_type_is(o, "object") || (o.get("type").is_none() && o.contains_key("properties"))
    })
}

fn distribute_shared_object_fields_into_any_of(obj: &mut Map<String, Value>) {
    let shared_props = match obj.remove("properties") {
        Some(Value::Object(m)) if !m.is_empty() => Some(m),
        _ => None,
    };
    let shared_req: Vec<String> = match obj.remove("required") {
        Some(Value::Array(a)) => a
            .into_iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    };
    if shared_props.is_none() && shared_req.is_empty() {
        return;
    }
    let Some(Value::Array(branches)) = obj.get_mut("anyOf") else {
        return;
    };
    if branches.is_empty() || !branches.iter().all(is_object_branch) {
        return;
    }
    for branch in branches.iter_mut() {
        let Some(b_obj) = branch.as_object_mut() else {
            continue;
        };
        b_obj.entry("type").or_insert_with(|| json!("object"));
        if !b_obj.get("properties").is_some_and(Value::is_object) {
            b_obj.insert("properties".into(), Value::Object(Map::new()));
        }
        let Some(Value::Object(b_props)) = b_obj.get_mut("properties") else {
            continue;
        };
        if let Some(sp) = &shared_props {
            for (pk, pv) in sp {
                b_props.entry(pk.clone()).or_insert_with(|| pv.clone());
            }
        }
        let valid_reqs: Vec<String> = shared_req
            .iter()
            .filter(|r| b_props.contains_key(r.as_str()))
            .cloned()
            .collect();
        if !valid_reqs.is_empty() {
            let entry = b_obj
                .entry("required")
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Value::Array(b_req) = entry {
                for r in valid_reqs {
                    push_unique_string(b_req, r);
                }
            }
        }
    }
}

fn sanitize_const_and_enum(obj: &mut Map<String, Value>) {
    if let Some(const_val) = obj.remove("const") {
        obj.remove("enum");
        match const_val {
            Value::String(s) if !s.is_empty() => {
                let explicit_non_string = obj
                    .get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|t| !t.eq_ignore_ascii_case("string"));
                if explicit_non_string {
                    if obj.get("format").and_then(Value::as_str) == Some("enum") {
                        obj.remove("format");
                    }
                    if s.len() <= MAX_SCHEMA_NOTE_VALUE_LEN {
                        append_schema_note(obj, format!("Must be {s:?}."));
                    }
                } else {
                    obj.entry("type").or_insert_with(|| json!("string"));
                    obj.insert("enum".into(), json!([s]));
                }
            }
            Value::String(_) => {
                if obj.get("format").and_then(Value::as_str) == Some("enum") {
                    obj.remove("format");
                }
                if obj.get("type").is_none() {
                    obj.insert("type".into(), json!("string"));
                }
                if schema_type_is(obj, "string") {
                    obj.entry("maxLength").or_insert_with(|| json!(0));
                }
                append_schema_note(obj, "Must be \"\".".into());
            }
            Value::Null => {
                if obj.contains_key("type") || obj.contains_key("anyOf") {
                    obj.entry("nullable").or_insert_with(|| json!(true));
                } else {
                    obj.insert("type".into(), json!("null"));
                }
            }
            other => {
                if let Some(inferred) = infer_scalar_value_type(&other) {
                    obj.entry("type").or_insert_with(|| json!(inferred));
                }
                if let Ok(rendered) = serde_json::to_string(&other) {
                    if rendered.len() <= MAX_SCHEMA_NOTE_VALUE_LEN {
                        append_schema_note(obj, format!("Must be {rendered}."));
                    }
                }
            }
        }
        return;
    }

    let Some(enum_val) = obj.remove("enum") else {
        return;
    };
    let Value::Array(items) = enum_val else {
        return;
    };
    let non_null: Vec<Value> = items.into_iter().filter(|v| !v.is_null()).collect();
    if non_null.is_empty() {
        if obj.get("format").and_then(Value::as_str) == Some("enum") {
            obj.remove("format");
        }
        return;
    }
    let explicit_non_string = obj
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| !t.eq_ignore_ascii_case("string"));
    let all_non_empty_strings = non_null
        .iter()
        .all(|v| v.as_str().is_some_and(|s| !s.is_empty()));
    if !explicit_non_string && all_non_empty_strings {
        obj.entry("type").or_insert_with(|| json!("string"));
        obj.insert("enum".into(), Value::Array(non_null));
        return;
    }
    if obj.get("format").and_then(Value::as_str) == Some("enum") {
        obj.remove("format");
    }
    if obj.get("type").is_none() {
        let mut inferred: Option<&'static str> = None;
        let mut uniform = true;
        for v in &non_null {
            let cur = infer_scalar_value_type(v);
            match (inferred, cur) {
                (None, Some(t)) => inferred = Some(t),
                (Some(a), Some(b)) if a == b => {}
                (Some("integer"), Some("number")) | (Some("number"), Some("integer")) => {
                    inferred = Some("number");
                }
                _ => {
                    uniform = false;
                    break;
                }
            }
        }
        if uniform {
            if let Some(t) = inferred {
                obj.insert("type".into(), json!(t));
            }
        }
    }
    if let Ok(rendered) = serde_json::to_string(&non_null) {
        if rendered.len() <= MAX_SCHEMA_NOTE_VALUE_LEN {
            append_schema_note(obj, format!("Allowed values: {rendered}."));
        }
    }
}

fn sanitize_gemini_schema_inner(
    val: &mut Value,
    defs: &Map<String, Value>,
    active_refs: &mut Vec<String>,
    depth: usize,
) {
    if depth > MAX_SCHEMA_SANITIZE_DEPTH || val.is_boolean() {
        *val = json!({});
        return;
    }
    if let Some(arr) = val.as_array_mut() {
        for item in arr {
            sanitize_gemini_schema_inner(item, defs, active_refs, depth + 1);
        }
        return;
    }
    let Some(obj) = val.as_object_mut() else {
        return;
    };

    // Capture any local `definitions` / `$defs` before stripping so `$ref` targets inline cleanly.
    let mut scoped_defs: Cow<'_, Map<String, Value>> = Cow::Borrowed(defs);
    for defs_key in ["definitions", "$defs"] {
        if let Some(Value::Object(local)) = obj.remove(defs_key) {
            scoped_defs.to_mut().extend(local);
        }
    }

    let mut pushed_ref: Option<String> = None;
    if let Some(ref_val) = obj.remove("$ref") {
        let resolved = ref_val
            .as_str()
            .and_then(|r| resolve_local_ref(r, &scoped_defs))
            .map(|(k, target)| (k, target.clone()));
        match resolved {
            Some((key, Value::Object(target_obj))) if !active_refs.contains(&key) => {
                active_refs.push(key.clone());
                pushed_ref = Some(key);
                merge_schema_object_into(obj, target_obj);
            }
            Some((_, Value::Bool(_))) => {}
            _ => {
                if !obj.contains_key("type")
                    && !obj.contains_key("anyOf")
                    && !obj.contains_key("oneOf")
                    && !obj.contains_key("allOf")
                {
                    obj.insert("type".into(), json!("object"));
                }
            }
        }
    }

    obj.remove("$schema");
    obj.remove("$id");
    obj.remove("additionalProperties");

    // Merge `allOf` subschemas (absent from public Gemini/Vertex `Schema`).
    if let Some(Value::Array(subs)) = obj.remove("allOf") {
        for mut sub in subs {
            sanitize_gemini_schema_inner(&mut sub, &scoped_defs, active_refs, depth + 1);
            if let Value::Object(sub_obj) = sub {
                merge_schema_object_into(obj, sub_obj);
            }
        }
    }

    // Collapse nullable/singleton `anyOf`/`oneOf` and normalize multi-variant unions to `anyOf`
    // (the sole union keyword in public Gemini/Vertex `Schema`).
    let mut normalized_any_of: Option<Vec<Value>> = None;
    for comb in ["anyOf", "oneOf"] {
        let Some(Value::Array(variants)) = obj.remove(comb) else {
            continue;
        };
        let (mut branches, had_null) =
            sanitize_combinator_branches(variants, &scoped_defs, active_refs, depth);
        match branches.len() {
            0 => {
                if had_null && !obj.contains_key("type") && normalized_any_of.is_none() {
                    obj.insert("type".into(), json!("null"));
                }
            }
            1 => {
                if let Value::Object(inner) = branches.remove(0) {
                    merge_schema_object_into(obj, inner);
                }
            }
            _ => {
                if had_null {
                    obj.entry("nullable").or_insert_with(|| json!(true));
                }
                normalized_any_of.get_or_insert(branches);
            }
        }
    }
    if let Some(branches) = normalized_any_of {
        obj.insert("anyOf".into(), Value::Array(branches));
    }

    // Normalize `type` (single string or JSON Schema union array `["string", "null"]`).
    if let Some(type_val) = obj.remove("type") {
        match type_val {
            Value::String(s) if is_valid_gemini_type(&s) => {
                obj.insert("type".into(), Value::String(s));
            }
            Value::Array(ts) => {
                let mut had_null = false;
                let mut non_null: Vec<String> = Vec::new();
                for t in ts {
                    let Some(s) = t.as_str() else {
                        continue;
                    };
                    if s.eq_ignore_ascii_case("null") {
                        had_null = true;
                    } else if is_valid_gemini_type(s)
                        && !non_null.iter().any(|e| e.eq_ignore_ascii_case(s))
                    {
                        non_null.push(s.to_owned());
                    }
                }
                match non_null.len() {
                    0 if had_null && !obj.contains_key("anyOf") => {
                        obj.insert("type".into(), json!("null"));
                    }
                    1 => {
                        obj.insert("type".into(), Value::String(non_null.remove(0)));
                    }
                    n if n > 1 && !obj.contains_key("anyOf") => {
                        if had_null {
                            obj.entry("nullable").or_insert_with(|| json!(true));
                        }
                        let branches = non_null.into_iter().map(|t| json!({ "type": t })).collect();
                        obj.insert("anyOf".into(), Value::Array(branches));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    sanitize_const_and_enum(obj);

    // Map numeric draft-07 `exclusiveMinimum`/`exclusiveMaximum` onto `minimum`/`maximum`.
    let is_int = schema_type_is(obj, "integer");
    if let Some(ex_min) = obj.remove("exclusiveMinimum") {
        if ex_min.is_number() && !obj.contains_key("minimum") {
            let bound = match ex_min.as_i64() {
                Some(i) if is_int => i.checked_add(1).map_or(ex_min, |n| json!(n)),
                _ => ex_min,
            };
            obj.insert("minimum".into(), bound);
        }
    }
    if let Some(ex_max) = obj.remove("exclusiveMaximum") {
        if ex_max.is_number() && !obj.contains_key("maximum") {
            let bound = match ex_max.as_i64() {
                Some(i) if is_int => i.checked_sub(1).map_or(ex_max, |n| json!(n)),
                _ => ex_max,
            };
            obj.insert("maximum".into(), bound);
        }
    }

    // Normalize draft 2020-12 `prefixItems` and draft-07 tuple `items: [...]` into a single Schema.
    if let Some(prefix) = obj.remove("prefixItems") {
        let replace_items =
            !obj.contains_key("items") || obj.get("items").is_some_and(Value::is_boolean);
        if replace_items && prefix.is_array() {
            obj.insert("items".into(), prefix);
        }
    }
    if let Some(items_val) = obj.remove("items") {
        match items_val {
            Value::Bool(false) => {
                obj.entry("maxItems").or_insert_with(|| json!(0));
            }
            Value::Bool(true) => {
                obj.insert("items".into(), json!({}));
            }
            Value::Object(_) => {
                let mut sub = items_val;
                sanitize_gemini_schema_inner(&mut sub, &scoped_defs, active_refs, depth + 1);
                obj.insert("items".into(), sub);
            }
            Value::Array(arr) => {
                let (mut branches, had_null) =
                    sanitize_combinator_branches(arr, &scoped_defs, active_refs, depth);
                let collapsed = match branches.len() {
                    0 => json!({}),
                    1 => {
                        let mut single = branches.remove(0);
                        if had_null {
                            if let Some(so) = single.as_object_mut() {
                                if so.contains_key("type") || so.contains_key("anyOf") {
                                    so.entry("nullable").or_insert_with(|| json!(true));
                                }
                            }
                        }
                        single
                    }
                    _ => {
                        let mut m = Map::new();
                        m.insert("anyOf".into(), Value::Array(branches));
                        if had_null {
                            m.insert("nullable".into(), json!(true));
                        }
                        Value::Object(m)
                    }
                };
                obj.insert("items".into(), collapsed);
            }
            _ => {}
        }
    }

    // Recurse into each property's schema without mutating user property keys (e.g. `const`, `$id`).
    if let Some(Value::Object(mut props)) = obj.remove("properties") {
        props.retain(|k, _| !k.is_empty());
        for prop_schema in props.values_mut() {
            sanitize_gemini_schema_inner(prop_schema, &scoped_defs, active_refs, depth + 1);
        }
        obj.insert("properties".into(), Value::Object(props));
    }

    if obj.contains_key("anyOf") {
        // Handle `#[serde(flatten)]` tagged enums that emit sibling `properties`/`required` next to
        // `oneOf`/`anyOf`: Gemini/Vertex reject non-metadata fields alongside `anyOf`.
        distribute_shared_object_fields_into_any_of(obj);
        obj.retain(|k, v| {
            GEMINI_ANY_OF_SIBLING_KEYS.contains(&k.as_str())
                && match k.as_str() {
                    "title" | "description" => v.is_string(),
                    "nullable" => v.is_boolean(),
                    _ => true,
                }
        });
        if pushed_ref.is_some() {
            active_refs.pop();
        }
        return;
    }

    // Fail-closed allowlist & scalar type check against the Gemini/Vertex `Schema` proto
    // (leaves `default` and `example` literal JSON payloads untouched).
    obj.retain(|k, v| {
        if !GEMINI_SCHEMA_ALLOWED_KEYS.contains(&k.as_str()) {
            return false;
        }
        match k.as_str() {
            "minItems" | "maxItems" | "minProperties" | "maxProperties" | "minLength"
            | "maxLength" => v.as_i64().is_some(),
            "minimum" | "maximum" => v.is_number(),
            "format" | "title" | "description" | "pattern" => v.is_string(),
            "nullable" => v.is_boolean(),
            "required" | "propertyOrdering" => v.is_array(),
            _ => true,
        }
    });

    // Ensure `type` is populated whenever type-specific constraints are present.
    if !obj.contains_key("type") {
        let inferred = if obj.contains_key("properties")
            || obj.contains_key("minProperties")
            || obj.contains_key("maxProperties")
        {
            Some("object")
        } else if obj.contains_key("items")
            || obj.contains_key("minItems")
            || obj.contains_key("maxItems")
        {
            Some("array")
        } else if obj.contains_key("enum")
            || obj.contains_key("minLength")
            || obj.contains_key("maxLength")
            || obj.contains_key("pattern")
            || obj.contains_key("format")
        {
            Some("string")
        } else if obj.contains_key("minimum") || obj.contains_key("maximum") {
            Some("number")
        } else {
            None
        };
        if let Some(ty) = inferred {
            obj.insert("type".into(), json!(ty));
        } else {
            obj.retain(|k, _| GEMINI_UNTYPED_ALLOWED_KEYS.contains(&k.as_str()));
        }
    }

    if !schema_type_is(obj, "array") {
        obj.remove("items");
    }
    if !schema_type_is(obj, "object") {
        obj.remove("properties");
    }

    // `required` and `propertyOrdering` are only valid when `properties` is non-empty, and every
    // `required` entry must exist in `properties`.
    let prop_keys: Vec<String> = obj
        .get("properties")
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty())
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    if prop_keys.is_empty() {
        obj.remove("required");
        obj.remove("propertyOrdering");
    } else {
        if let Some(Value::Array(req)) = obj.remove("required") {
            let mut clean = Vec::new();
            for r in req {
                if let Value::String(s) = r {
                    if prop_keys.iter().any(|k| k == &s) {
                        push_unique_string(&mut clean, s);
                    }
                }
            }
            if !clean.is_empty() {
                obj.insert("required".into(), Value::Array(clean));
            }
        }
        if let Some(Value::Array(ord)) = obj.remove("propertyOrdering") {
            let mut clean = Vec::new();
            for o in ord {
                if let Value::String(s) = o {
                    if prop_keys.iter().any(|k| k == &s) {
                        push_unique_string(&mut clean, s);
                    }
                }
            }
            if !clean.is_empty() {
                obj.insert("propertyOrdering".into(), Value::Array(clean));
            }
        }
    }

    if pushed_ref.is_some() {
        active_refs.pop();
    }
}

/// Sanitizes an arbitrary JSON Schema node into the subset accepted by Gemini Developer API and
/// Vertex AI `Schema` protos (rewriting string `"const"` to `"enum"`, dropping
/// non-string `"const"`/`"enum"`, resolving non-cyclic local `$ref`/`$defs`, normalizing
/// `oneOf`/`allOf`/tuple `items`, and stripping unsupported JSON Schema draft keywords).
pub fn sanitize_gemini_schema(val: &mut Value) {
    let empty = Map::new();
    let mut active_refs = Vec::new();
    sanitize_gemini_schema_inner(val, &empty, &mut active_refs, 0);
}

/// Sanitizes a root `FunctionDeclaration.parameters` schema, ensuring top-level `type: "object"`
/// as required by Gemini/Vertex `ValidateFunctionDeclaration` (flattening top-level `anyOf`
/// object unions when present).
pub fn sanitize_gemini_parameters_schema(val: &mut Value) {
    sanitize_gemini_schema(val);
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    if let Some(Value::Array(branches)) = obj.remove("anyOf") {
        obj.remove("nullable");
        if !branches.is_empty() && branches.iter().all(is_object_branch) {
            let mut merged_props = Map::new();
            let mut common_req: Option<Vec<String>> = None;
            for branch in branches {
                let Some(mut b_obj) = branch.as_object().cloned() else {
                    continue;
                };
                let b_req: Vec<String> = match b_obj.remove("required") {
                    Some(Value::Array(a)) => a
                        .into_iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect(),
                    _ => Vec::new(),
                };
                common_req = Some(match common_req {
                    None => b_req,
                    Some(mut prev) => {
                        prev.retain(|k| b_req.iter().any(|r| r == k));
                        prev
                    }
                });
                if let Some(Value::Object(b_props)) = b_obj.remove("properties") {
                    for (pk, pv) in b_props {
                        match merged_props.get_mut(&pk) {
                            None => {
                                merged_props.insert(pk, pv);
                            }
                            Some(existing) if *existing == pv => {}
                            Some(existing) => merge_union_property_schema(existing, pv),
                        }
                    }
                }
            }
            obj.insert("type".into(), json!("object"));
            if !merged_props.is_empty() {
                let req: Vec<Value> = common_req
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|k| merged_props.contains_key(k.as_str()))
                    .map(Value::String)
                    .collect();
                obj.insert("properties".into(), Value::Object(merged_props));
                if !req.is_empty() {
                    obj.insert("required".into(), Value::Array(req));
                }
            }
            return;
        }
        obj.insert("type".into(), json!("object"));
        return;
    }
    if !schema_type_is(obj, "object") {
        obj.retain(|k, _| matches!(k.as_str(), "title" | "description"));
        obj.insert("type".into(), json!("object"));
    }
}

fn merge_union_property_schema(existing: &mut Value, incoming: Value) {
    // Merge string enum discriminators (e.g. `{"type":"string","enum":["a"]}` U `["b"]`).
    let enum_merge = existing.as_object().zip(incoming.as_object()).and_then(|(a, b)| {
        if !schema_type_is(a, "string") || !schema_type_is(b, "string") {
            return None;
        }
        let ea = a.get("enum")?.as_array()?;
        let eb = b.get("enum")?.as_array()?;
        let mut combined = ea.clone();
        for item in eb {
            if let Some(s) = item.as_str() {
                push_unique_string(&mut combined, s.to_owned());
            }
        }
        Some(combined)
    });
    if let Some(combined) = enum_merge {
        if let Some(a) = existing.as_object_mut() {
            a.insert("enum".into(), Value::Array(combined));
        }
        return;
    }
    if let Some(arr) = existing
        .as_object_mut()
        .and_then(|o| o.get_mut("anyOf"))
        .and_then(Value::as_array_mut)
    {
        if !arr.contains(&incoming) {
            arr.push(incoming);
        }
        return;
    }
    let prev = existing.take();
    *existing = json!({ "anyOf": [prev, incoming] });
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
    /// Opt-in Gemini native `computerUse` wire adapter (activated only when all
    /// six canonical `computer_*` specs are present in `tools`).
    pub computer_use: Option<GeminiComputerUseOpts<'a>>,
}

fn build_gemini_tools_array(
    tools: &[Value],
    google_search: bool,
    url_context: bool,
    cu: Option<GeminiComputerUseOpts<'_>>,
) -> Vec<Value> {
    let mut out = Vec::new();
    let omitted: &[&str] = match cu {
        Some(c) if c.hybrid_tools => HYBRID_OMITTED_COMPUTER_TOOLS,
        Some(_) => CANONICAL_COMPUTER_TOOLS,
        None => &[],
    };
    if !tools.is_empty() {
        let decls: Vec<Value> = tools
            .iter()
            .filter(|t| {
                !t.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| omitted.contains(&n))
            })
            .map(|t| {
                let mut decl = json!({
                    "name": t["name"],
                    "description": t["description"],
                });
                if t["parameters"].is_object() {
                    let mut params = t["parameters"].clone();
                    sanitize_gemini_parameters_schema(&mut params);
                    decl["parameters"] = params;
                }
                decl
            })
            .collect();
        if !decls.is_empty() {
            out.push(json!({ "functionDeclarations": decls }));
        }
    }
    if let Some(c) = cu {
        let env = c
            .environment
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("ENVIRONMENT_BROWSER");
        let mut excluded = Vec::new();
        if c.search_url_template
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
        {
            excluded.push("search");
        }
        out.push(json!({
            "computerUse": {
                "environment": env,
                "excludedPredefinedFunctions": excluded,
            }
        }));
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

fn split_leading_now_stamp(text: &str) -> Option<(&str, Option<&str>)> {
    let (first_line, tail) = match text.split_once('\n') {
        Some((head, rest)) => (head, (!rest.is_empty()).then_some(rest)),
        None => (text, None),
    };
    let stamp = first_line.strip_prefix("now: ")?;
    let b = stamp.as_bytes();
    if b.len() < 24 || !stamp.ends_with(')') || stamp.contains('\r') {
        return None;
    }
    const DIGITS: [usize; 14] = [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18];
    let valid = DIGITS.iter().all(|&i| b[i].is_ascii_digit())
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b'T'
        && b[13] == b':'
        && b[16] == b':'
        && &b[19..22] == b"Z (";
    valid.then_some((stamp, tail))
}

fn fold_trailing_now_stamp(turn: &mut Value) {
    let Some(parts) = turn.get_mut("parts").and_then(Value::as_array_mut) else {
        return;
    };
    let (stamp, remainder) = {
        let Some(last_obj) = parts.last().and_then(Value::as_object) else {
            return;
        };
        if last_obj.len() != 1 {
            return;
        }
        let Some(text) = last_obj.get("text").and_then(Value::as_str) else {
            return;
        };
        let Some((stamp, remainder)) = split_leading_now_stamp(text) else {
            return;
        };
        (stamp.to_string(), remainder.map(str::to_string))
    };
    let last_idx = parts.len() - 1;
    let Some(resp) = parts[..last_idx]
        .iter_mut()
        .rev()
        .find_map(|p| p.get_mut("functionResponse"))
        .and_then(|fr| fr.get_mut("response"))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    if resp.contains_key("timestamp") {
        return;
    }
    resp.insert("timestamp".into(), Value::String(stamp));
    match remainder {
        Some(rest) => {
            if let Some(last_obj) = parts.last_mut().and_then(Value::as_object_mut) {
                last_obj.insert("text".into(), Value::String(rest));
            }
        }
        None => {
            parts.pop();
        }
    }
}

/// Sanitizes serialized Gemini `contents` turns so requests never start with `role = "model"`
/// (e.g., `functionCall` immediately after `systemInstruction`), never have a mid-stream
/// `model -> model(functionCall)` transition, drop orphaned leading `functionResponse`-only turns,
/// strip persisted `[model error: ...]` text-only turns, and fold a trailing `now: <UTC> (<tz>)`
/// stamp on an anchored `functionResponse` turn into the last `functionResponse.response.timestamp`.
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
    for mut turn in contents.drain(..) {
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
        } else if sanitized.last().is_some_and(|prev: &Value| {
            prev.get("role").and_then(Value::as_str) == Some("model")
                && turn_has_function_call(prev)
        }) {
            fold_trailing_now_stamp(&mut turn);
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
    let cu_active = opts
        .computer_use
        .filter(|_| has_canonical_computer_tools(tools));
    let mut native_calls = HashMap::new();
    let mut contents: Vec<Value> = msgs
        .iter()
        .filter(|m| m.role != "system")
        .map(|m| match target {
            Some(t) if super::message_is_cross_model(m, t) => {
                let (clean, _) = super::sanitize_cross_model_message(m, t, true);
                encode_gemini_turn(&clean, opts.split_tool_error, cu_active, &mut native_calls)
            }
            _ => encode_gemini_turn(m, opts.split_tool_error, cu_active, &mut native_calls),
        })
        .collect();
    sanitize_gemini_contents_json(&mut contents);
    body.insert("contents".into(), Value::Array(contents));

    let tool_entries =
        build_gemini_tools_array(tools, opts.google_search, opts.url_context, cu_active);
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
            computer_use: cfg.computer_use.then_some(GeminiComputerUseOpts {
                hybrid_tools: cfg.computer_use_hybrid_tools,
                environment: cfg.computer_use_environment.as_deref(),
                search_url_template: cfg.computer_use_search_url_template.as_deref(),
            }),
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
