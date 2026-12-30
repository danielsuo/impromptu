//! Authenticated `imp ui {state, tools, call}` HTTP relay client (`clients/web/SPEC.md` §5.3).
//! Reads `IMP_TURN_TOKEN` strictly from environment/headers (never `argv`).

use crate::runtime::{default_state_dir, sibling_db_path_for_store};
use impromptu_core::pkg::runtime::{is_loopback_host, strip_brackets};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::path::Path;
use std::time::Duration;

pub const TURN_TOKEN_ENV: &str = "IMP_TURN_TOKEN";
pub const TURN_TOKEN_HEADER: &str = "x-imp-turn-token";
pub const UI_URL_ENV: &str = "IMP_UI_URL";
const MAX_DRIVE_BODY_BYTES: usize = 64 * 1024;
const MAX_DRIVE_REPLY_BYTES: usize = 256 * 1024;
const DEFAULT_TIMEOUT_MS: u64 = 10_000;
const MAX_TIMEOUT_MS: u64 = 125_000;

#[derive(Debug, Clone)]
pub struct UiCliError {
    pub code: String,
    pub exit_code: i32,
    pub status: u16,
    pub message: String,
    pub body: Box<Value>,
    pub as_json: bool,
}

impl UiCliError {
    fn local(code: &str, message: impl Into<String>, as_json: bool) -> Self {
        let message = message.into();
        let exit_code = exit_code_for(code, 0);
        let body = Box::new(json!({ "ok": false, "code": code, "error": message }));
        Self { code: code.into(), exit_code, status: 0, message, body, as_json }
    }
}

pub fn exit_code_for(code: &str, status: u16) -> i32 {
    match code {
        "E_INVALID_ARGS" | "E_BAD_REQUEST" | "E_DISABLED_WHEN" | "E_PROTO_KEY" => 2,
        "E_AMBIGUOUS_CLIENT" => 3,
        "E_STALE_TARGET" => 4,
        "E_HUMAN_ACTIVE" => 5,
        "E_TAINTED" | "E_TAINT_BLOCKED" | "E_CAP_DENIED" | "E_CAPABILITY_DENIED"
        | "E_UNAUTHORIZED" | "E_FORBIDDEN" => 6,
        "E_NO_UI_CLIENT" | "E_NOT_FOUND" | "E_UNREACHABLE" => 7,
        "E_ABORTED" | "E_CANCELLED" | "E_TIMEOUT" | "E_CONFIRM_TIMEOUT"
        | "E_OFFLINE_ONE_WAY" | "E_OUTCOME_UNKNOWN" | "E_TOO_MANY_INFLIGHT"
        | "E_TOO_LARGE" | "E_REPLY_TOO_LARGE" => 8,
        _ => match status {
            400 => 2,
            401 | 403 => 6,
            404 | 503 => 7,
            408 | 413 | 429 | 504 => 8,
            _ => 1,
        },
    }
}

pub(super) fn is_proto_key(k: &str) -> bool {
    matches!(
        k,
        "__proto__"
            | "constructor"
            | "prototype"
            | "toString"
            | "valueOf"
            | "hasOwnProperty"
            | "isPrototypeOf"
            | "propertyIsEnumerable"
            | "toLocaleString"
            | "__defineGetter__"
            | "__defineSetter__"
            | "__lookupGetter__"
            | "__lookupSetter__"
    )
}

pub(super) fn has_proto_key(v: &Value, depth: usize) -> bool {
    if depth > 32 {
        return true;
    }
    match v {
        Value::Object(m) => m.iter().any(|(k, c)| is_proto_key(k) || has_proto_key(c, depth + 1)),
        Value::Array(a) => a.iter().any(|c| has_proto_key(c, depth + 1)),
        _ => false,
    }
}

#[derive(Deserialize)]
struct PeerDesc { url: String }

fn resolve_base_url(explicit: Option<&str>, store: Option<&Path>, as_json: bool) -> Result<reqwest::Url, UiCliError> {
    let env_url = std::env::var(UI_URL_ENV).ok().filter(|s| !s.trim().is_empty());
    let disc_url = || {
        let sp = store.map(Path::to_path_buf).unwrap_or_else(|| default_state_dir().join("store.db"));
        let dp = sibling_db_path_for_store(&sp, "store-ui.json");
        std::fs::read_to_string(dp).ok().and_then(|s| serde_json::from_str::<PeerDesc>(&s).ok()).map(|d| d.url)
    };
    let raw = explicit.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
        .or(env_url)
        .or_else(disc_url)
        .unwrap_or_else(|| "http://127.0.0.1:7700".into());
    let url = reqwest::Url::parse(raw.trim().trim_end_matches('/'))
        .map_err(|e| UiCliError::local("E_INVALID_ARGS", format!("invalid UI URL '{raw}': {e}"), as_json))?;
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some()
        || url.query().is_some() || url.fragment().is_some() || url.host_str().is_none()
    {
        return Err(UiCliError::local("E_INVALID_ARGS", format!("unsupported UI URL '{raw}'"), as_json));
    }
    if url.scheme() == "http" && !url.host_str().is_some_and(|h| is_loopback_host(strip_brackets(h))) {
        return Err(UiCliError::local(
            "E_FORBIDDEN",
            "refusing to transmit IMP_TURN_TOKEN over cleartext http:// to non-loopback host (use https://)",
            as_json,
        ));
    }
    Ok(url)
}

fn read_turn_token(as_json: bool) -> Result<String, UiCliError> {
    let tok = std::env::var(TURN_TOKEN_ENV).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
        .ok_or_else(|| UiCliError::local("E_UNAUTHORIZED", "IMP_TURN_TOKEN environment variable is required", as_json))?;
    if tok.bytes().any(|b| b.is_ascii_control()) {
        return Err(UiCliError::local("E_UNAUTHORIZED", "IMP_TURN_TOKEN contains invalid control bytes", as_json));
    }
    Ok(tok)
}

async fn post_drive(
    endpoint: &str,
    explicit_url: Option<&str>,
    store: Option<&Path>,
    payload: Map<String, Value>,
    timeout_ms: Option<u64>,
    as_json: bool,
) -> Result<Value, UiCliError> {
    let mut base = resolve_base_url(explicit_url, store, as_json)?;
    if !base.path().ends_with('/') {
        base.set_path(&format!("{}/", base.path()));
    }
    let token = read_turn_token(as_json)?;
    let default_ms = if endpoint.ends_with("/call") { MAX_TIMEOUT_MS } else { DEFAULT_TIMEOUT_MS };
    let to_ms = timeout_ms.unwrap_or(default_ms).clamp(25, MAX_TIMEOUT_MS);
    let mut body_map = payload;
    if let Some(explicit_ms) = timeout_ms {
        body_map.insert("timeout_ms".into(), explicit_ms.clamp(25, MAX_TIMEOUT_MS).into());
    }
    let encoded = serde_json::to_vec(&Value::Object(body_map))
        .map_err(|e| UiCliError::local("E_INVALID_ARGS", format!("serialize request: {e}"), as_json))?;
    if encoded.len() > MAX_DRIVE_BODY_BYTES {
        return Err(UiCliError::local("E_TOO_LARGE", "UI drive request exceeds 64 KiB cap", as_json));
    }
    let target = base.join(endpoint.trim_start_matches('/'))
        .map_err(|e| UiCliError::local("E_INVALID_ARGS", format!("invalid endpoint: {e}"), as_json))?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(to_ms.saturating_add(2_000)))
        .build()
        .map_err(|e| UiCliError::local("E_UNREACHABLE", format!("HTTP client error: {e}"), as_json))?;
    let mut resp = client
        .post(target)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(TURN_TOKEN_HEADER, &token)
        .bearer_auth(&token)
        .body(encoded)
        .send()
        .await
        .map_err(|e| {
            let code = if e.is_timeout() { "E_TIMEOUT" } else { "E_UNREACHABLE" };
            UiCliError::local(code, format!("UI drive request failed: {e}"), as_json)
        })?;
    let status = resp.status().as_u16();
    if resp.content_length().is_some_and(|n| n > MAX_DRIVE_REPLY_BYTES as u64) {
        return Err(UiCliError::local("E_REPLY_TOO_LARGE", "UI drive response exceeds 256 KiB cap", as_json));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| UiCliError::local("E_UNREACHABLE", format!("read reply: {e}"), as_json))? {
        if buf.len().saturating_add(chunk.len()) > MAX_DRIVE_REPLY_BYTES {
            return Err(UiCliError::local("E_REPLY_TOO_LARGE", "UI drive response exceeds 256 KiB cap", as_json));
        }
        buf.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&buf);
    let body: Value = serde_json::from_str(&text)
        .unwrap_or_else(|_| json!({ "ok": false, "code": "E_BAD_GATEWAY", "error": text.trim() }));
    if (200..300).contains(&status) && body.get("ok").and_then(Value::as_bool) != Some(false) {
        return Ok(body);
    }
    let code = body.get("code").and_then(Value::as_str).unwrap_or(match status {
        401 => "E_UNAUTHORIZED", 403 => "E_FORBIDDEN", 404 | 503 => "E_NO_UI_CLIENT", 413 => "E_REPLY_TOO_LARGE", _ => "E_DRIVE_FAILED",
    }).to_string();
    let mut message = body.get("error").or_else(|| body.get("message")).and_then(Value::as_str).unwrap_or(&code).to_string();
    if code == "E_AMBIGUOUS_CLIENT" {
        if let Some(tabs) = body.get("tabs").and_then(Value::as_array) {
            let ids: Vec<&str> = tabs.iter().filter_map(|t| t.get("tab_id").and_then(Value::as_str)).collect();
            if !ids.is_empty() { message = format!("{message} (active tabs: {})", ids.join(", ")); }
        }
    }
    let exit_code = exit_code_for(&code, status);
    Err(UiCliError { code, exit_code, status, message, body: Box::new(body), as_json })
}

fn opt_str(m: &mut Map<String, Value>, k: &str, v: Option<&str>) {
    if let Some(s) = v.map(str::trim).filter(|s| !s.is_empty()) { m.insert(k.into(), s.into()); }
}

fn print_val(v: &Value, as_json: bool, summary: impl FnOnce(&Value)) -> Result<(), UiCliError> {
    if as_json {
        let s = crate::cli::style::format_json(v).map_err(|e| UiCliError::local("E_INTERNAL", e, true))?;
        println!("{s}");
    } else {
        summary(v);
    }
    Ok(())
}

pub(super) struct DriveStateOpts<'a> {
    pub tab: Option<&'a str>, pub pane: Option<&'a str>, pub key: Option<&'a str>, pub target_ref: Option<&'a str>,
    pub depth: Option<u32>, pub max_bytes: Option<u32>, pub cursor: Option<&'a str>,
    pub url: Option<&'a str>, pub store: Option<&'a Path>, pub timeout_ms: Option<u64>, pub as_json: bool,
}

pub(super) async fn cmd_state(o: DriveStateOpts<'_>) -> Result<(), UiCliError> {
    let mut m = Map::new();
    opt_str(&mut m, "tab_id", o.tab); opt_str(&mut m, "pane_id", o.pane);
    opt_str(&mut m, "key", o.key); opt_str(&mut m, "ref", o.target_ref); opt_str(&mut m, "cursor", o.cursor);
    if let Some(d) = o.depth { m.insert("depth".into(), d.into()); }
    if let Some(b) = o.max_bytes { m.insert("max_bytes".into(), b.into()); }
    let body = post_drive("/api/ui/state", o.url, o.store, m, o.timeout_ms, o.as_json).await?;
    print_val(&body, o.as_json, |b| {
        let tab = b.get("tab_id").and_then(Value::as_str).unwrap_or("-");
        let taint = b.get("surface_tainted").and_then(Value::as_bool).unwrap_or(false);
        println!("tab={tab} surface_tainted={taint}");
        if let Ok(s) = crate::cli::style::format_json(b.get("state").unwrap_or(b)) { println!("{s}"); }
    })
}

pub(super) async fn cmd_tools(
    tab: Option<&str>, pane: Option<&str>, url: Option<&str>, store: Option<&Path>, timeout_ms: Option<u64>, as_json: bool,
) -> Result<(), UiCliError> {
    let mut m = Map::new();
    opt_str(&mut m, "tab_id", tab); opt_str(&mut m, "pane_id", pane);
    let body = post_drive("/api/ui/tools", url, store, m, timeout_ms, as_json).await?;
    print_val(&body, as_json, |b| {
        let tab = b.get("tab_id").and_then(Value::as_str).unwrap_or("-");
        let taint = b.get("surface_tainted").and_then(Value::as_bool).unwrap_or(false);
        let tools = b.get("tools").and_then(Value::as_array).cloned().unwrap_or_default();
        println!("tab={tab} tools={} surface_tainted={taint}", tools.len());
        for t in &tools {
            let name = t.get("name").and_then(Value::as_str).unwrap_or("?");
            let ann = t.get("annotations").unwrap_or(t);
            let door = ann.get("door").and_then(Value::as_str).unwrap_or("read");
            let caps: Vec<&str> = ann.get("capabilities").and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            println!("  {name} [{door}] caps=[{}]", caps.join(","));
        }
    })
}

pub(super) struct DriveCallOpts<'a> {
    pub tool: &'a str, pub raw_args: Option<&'a str>, pub tab: Option<&'a str>, pub pane: Option<&'a str>,
    pub key: Option<&'a str>, pub target_ref: Option<&'a str>, pub item_key: Option<&'a str>,
    pub expect_epoch: Option<u64>, pub batch: Option<&'a str>, pub timeout_ms: Option<u64>,
    pub url: Option<&'a str>, pub store: Option<&'a Path>, pub as_json: bool,
}

pub(super) async fn cmd_call(o: DriveCallOpts<'_>) -> Result<(), UiCliError> {
    let tool = o.tool.trim();
    if tool.is_empty() || is_proto_key(tool) {
        return Err(UiCliError::local("E_INVALID_ARGS", "tool name must be a valid identifier", o.as_json));
    }
    let args = match o.raw_args.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let v: Value = serde_json::from_str(raw)
                .map_err(|e| UiCliError::local("E_INVALID_ARGS", format!("invalid args JSON: {e}"), o.as_json))?;
            if !v.is_object() || has_proto_key(&v, 0) {
                return Err(UiCliError::local("E_INVALID_ARGS", "args must be a JSON object without prototype keys", o.as_json));
            }
            v
        }
        None => Value::Object(Map::new()),
    };
    let mut m = Map::new();
    m.insert("tool".into(), tool.into());
    m.insert("args".into(), args);
    opt_str(&mut m, "tab_id", o.tab); opt_str(&mut m, "pane_id", o.pane);
    opt_str(&mut m, "key", o.key); opt_str(&mut m, "ref", o.target_ref);
    opt_str(&mut m, "item_key", o.item_key); opt_str(&mut m, "batch_id", o.batch);
    if let Some(ep) = o.expect_epoch { m.insert("expect_epoch".into(), ep.into()); }
    let body = post_drive("/api/ui/call", o.url, o.store, m, o.timeout_ms, o.as_json).await?;
    print_val(&body, o.as_json, |b| {
        if let Ok(s) = crate::cli::style::format_json(b.get("result").unwrap_or(b)) { println!("{s}"); }
    })
}
