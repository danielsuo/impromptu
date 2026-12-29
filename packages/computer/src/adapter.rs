//! Thin model-native `0..=1000` `computer_use` action adapter
//! (`specs/computer-use.md` §5.2).
//!
//! Translates Gemini's 13 predefined `computer_use` function calls 1:1 onto
//! Impromptu's canonical `computer_session`, `computer_act`, and
//! `computer_navigate` tool calls without duplicating backend or policy logic.
//! Every translated call preserves optional `safety_decision` and `approval_id`
//! so `computer_policy` enforces the exact same fail-closed §6.2 approval gate.

use crate::contract::{
    ActArgs, ActKind, NavigateAction, NavigateArgs, SafetyDecision, SessionAction, SessionArgs,
    TOOL_COMPUTER_ACT, TOOL_COMPUTER_NAVIGATE, TOOL_COMPUTER_SESSION,
};
use crate::coords::NORM_MAX;
use serde_json::{json, Map, Value};

/// Predefined Gemini `computer_use` function names supported by this adapter.
pub const GEMINI_NATIVE_COMPUTER_FNS: &[&str] = &[
    "open_web_browser",
    "navigate",
    "search",
    "click_at",
    "hover_at",
    "type_text_at",
    "key_combination",
    "scroll_document",
    "scroll_at",
    "drag_and_drop",
    "go_back",
    "go_forward",
    "wait_5_seconds",
];

/// Canonical translated tool invocation targeting `packages/computer`.
#[derive(Debug, Clone, PartialEq)]
pub struct TranslatedNativeCall {
    pub tool_name: &'static str,
    pub args: Value,
}

/// Default scroll magnitude in logical pixels for `scroll_document` / `scroll_at`.
pub const DEFAULT_NATIVE_SCROLL_PX: f64 = 480.0;

fn parse_norm_coord(args: &Map<String, Value>, key: &str) -> Result<f64, String> {
    let val = args
        .get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("missing numeric '{key}' coordinate in 0..=1000"))?;
    if !val.is_finite() || !(0.0..=NORM_MAX).contains(&val) {
        return Err(format!("coordinate '{key}' ({val}) must be finite in 0..=1000"));
    }
    Ok(val)
}

fn parse_safety_decision(args: &Map<String, Value>) -> Result<Option<SafetyDecision>, String> {
    let Some(raw) = args.get("safety_decision").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    serde_json::from_value::<SafetyDecision>(raw.clone())
        .map(Some)
        .map_err(|e| format!("invalid safety_decision: {e}"))
}

fn parse_approval_id(args: &Map<String, Value>) -> Option<String> {
    args.get("approval_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn parse_session_id(args: &Map<String, Value>) -> Option<String> {
    args.get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn direction_to_scroll_delta(direction: &str, magnitude: f64) -> Result<(f64, f64), String> {
    if !magnitude.is_finite() || magnitude <= 0.0 || magnitude > 20_000.0 {
        return Err(format!("invalid scroll magnitude ({magnitude})"));
    }
    match direction.trim().to_ascii_lowercase().as_str() {
        "down" => Ok((0.0, magnitude)),
        "up" => Ok((0.0, -magnitude)),
        "right" => Ok((magnitude, 0.0)),
        "left" => Ok((-magnitude, 0.0)),
        other => Err(format!(
            "unsupported scroll direction '{other}' (expected up, down, left, or right)"
        )),
    }
}

/// Returns `true` when `name` is one of Gemini's 13 predefined `computer_use` functions.
pub fn is_gemini_native_computer_fn(name: &str) -> bool {
    GEMINI_NATIVE_COMPUTER_FNS.contains(&name)
}

/// Translates one Gemini native `0..=1000` `computer_use` call into a canonical
/// `computer_session`, `computer_act`, or `computer_navigate` call.
pub fn translate_gemini_computer_call(
    native_name: &str,
    raw_args: &Value,
    search_url_template: Option<&str>,
) -> Result<TranslatedNativeCall, String> {
    let args = raw_args
        .as_object()
        .ok_or_else(|| format!("native computer_use call '{native_name}' requires a JSON object"))?;
    let safety_decision = parse_safety_decision(args)?;
    let approval_id = parse_approval_id(args);
    let session_id = parse_session_id(args);
    let native_fn = Some(native_name.to_string());

    match native_name {
        "open_web_browser" => {
            let a = SessionArgs {
                action: SessionAction::Open,
                session_id,
                backend: None,
                mode: None,
                driver: None,
                profile: None,
                cdp_url: None,
                container_endpoint: None,
                xauthority_path: None,
                app_cmd: Vec::new(),
                window_id: None,
                url: args
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                viewport_width: None,
                viewport_height: None,
                device_scale_factor: None,
                reason: None,
                _native_fn: native_fn,
                safety_decision,
                approval_id,
            };
            Ok(TranslatedNativeCall {
                tool_name: TOOL_COMPUTER_SESSION,
                args: serde_json::to_value(a).map_err(|e| e.to_string())?,
            })
        }
        "navigate" => {
            let url = args
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "navigate requires a non-empty 'url'".to_string())?;
            let a = NavigateArgs {
                action: NavigateAction::Goto,
                session_id,
                url: Some(url.to_string()),
                tab_id: None,
                _native_fn: native_fn,
                safety_decision,
                approval_id,
            };
            Ok(TranslatedNativeCall {
                tool_name: TOOL_COMPUTER_NAVIGATE,
                args: serde_json::to_value(a).map_err(|e| e.to_string())?,
            })
        }
        "search" => {
            let tmpl = search_url_template
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "native 'search' is disabled unless search_url_template is configured"
                        .to_string()
                })?;
            let query = args
                .get("query")
                .or_else(|| args.get("text"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let encoded_q = percent_encode_query(query);
            let url = if tmpl.contains("{query}") {
                tmpl.replace("{query}", &encoded_q)
            } else {
                format!("{tmpl}{encoded_q}")
            };
            let a = NavigateArgs {
                action: NavigateAction::Goto,
                session_id,
                url: Some(url),
                tab_id: None,
                _native_fn: native_fn,
                safety_decision,
                approval_id,
            };
            Ok(TranslatedNativeCall {
                tool_name: TOOL_COMPUTER_NAVIGATE,
                args: serde_json::to_value(a).map_err(|e| e.to_string())?,
            })
        }
        "go_back" | "go_forward" => {
            let a = NavigateArgs {
                action: if native_name == "go_back" {
                    NavigateAction::Back
                } else {
                    NavigateAction::Forward
                },
                session_id,
                url: None,
                tab_id: None,
                _native_fn: native_fn,
                safety_decision,
                approval_id,
            };
            Ok(TranslatedNativeCall {
                tool_name: TOOL_COMPUTER_NAVIGATE,
                args: serde_json::to_value(a).map_err(|e| e.to_string())?,
            })
        }
        "click_at" => {
            let x = parse_norm_coord(args, "x")?;
            let y = parse_norm_coord(args, "y")?;
            let a = ActArgs {
                action: ActKind::Click,
                session_id,
                x: Some(x),
                y: Some(y),
                screenshot: true,
                _native_fn: native_fn,
                safety_decision,
                approval_id,
                ..ActArgs::default_for(ActKind::Click)
            };
            Ok(TranslatedNativeCall {
                tool_name: TOOL_COMPUTER_ACT,
                args: serde_json::to_value(a).map_err(|e| e.to_string())?,
            })
        }
        "hover_at" => {
            let x = parse_norm_coord(args, "x")?;
            let y = parse_norm_coord(args, "y")?;
            let a = ActArgs {
                action: ActKind::Move,
                session_id,
                x: Some(x),
                y: Some(y),
                screenshot: true,
                _native_fn: native_fn,
                safety_decision,
                approval_id,
                ..ActArgs::default_for(ActKind::Move)
            };
            Ok(TranslatedNativeCall {
                tool_name: TOOL_COMPUTER_ACT,
                args: serde_json::to_value(a).map_err(|e| e.to_string())?,
            })
        }
        "type_text_at" => {
            let x = parse_norm_coord(args, "x")?;
            let y = parse_norm_coord(args, "y")?;
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| "type_text_at requires string 'text'".to_string())?;
            let clear_first = args
                .get("clear_before_typing")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let press_enter = args
                .get("press_enter")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let a = ActArgs {
                action: ActKind::Type,
                session_id,
                x: Some(x),
                y: Some(y),
                text: Some(text.to_string()),
                clear_first,
                press_enter,
                screenshot: true,
                _native_fn: native_fn,
                safety_decision,
                approval_id,
                ..ActArgs::default_for(ActKind::Type)
            };
            Ok(TranslatedNativeCall {
                tool_name: TOOL_COMPUTER_ACT,
                args: serde_json::to_value(a).map_err(|e| e.to_string())?,
            })
        }
        "key_combination" => {
            let key = args
                .get("keys")
                .or_else(|| args.get("key"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "key_combination requires non-empty 'keys'".to_string())?;
            let a = ActArgs {
                action: ActKind::Key,
                session_id,
                key: Some(key.to_string()),
                screenshot: true,
                _native_fn: native_fn,
                safety_decision,
                approval_id,
                ..ActArgs::default_for(ActKind::Key)
            };
            Ok(TranslatedNativeCall {
                tool_name: TOOL_COMPUTER_ACT,
                args: serde_json::to_value(a).map_err(|e| e.to_string())?,
            })
        }
        "scroll_document" | "scroll_at" => {
            let direction = args
                .get("direction")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{native_name} requires 'direction'"))?;
            let magnitude = args
                .get("magnitude")
                .and_then(Value::as_f64)
                .unwrap_or(DEFAULT_NATIVE_SCROLL_PX);
            let (dx, dy) = direction_to_scroll_delta(direction, magnitude)?;
            let (x, y) = if native_name == "scroll_at" {
                (
                    Some(parse_norm_coord(args, "x")?),
                    Some(parse_norm_coord(args, "y")?),
                )
            } else {
                (None, None)
            };
            let a = ActArgs {
                action: ActKind::Scroll,
                session_id,
                x,
                y,
                delta_x: Some(dx),
                delta_y: Some(dy),
                screenshot: true,
                _native_fn: native_fn,
                safety_decision,
                approval_id,
                ..ActArgs::default_for(ActKind::Scroll)
            };
            Ok(TranslatedNativeCall {
                tool_name: TOOL_COMPUTER_ACT,
                args: serde_json::to_value(a).map_err(|e| e.to_string())?,
            })
        }
        "drag_and_drop" => {
            let x = parse_norm_coord(args, "x")?;
            let y = parse_norm_coord(args, "y")?;
            let to_x = parse_norm_coord(args, "destination_x")?;
            let to_y = parse_norm_coord(args, "destination_y")?;
            let a = ActArgs {
                action: ActKind::Drag,
                session_id,
                x: Some(x),
                y: Some(y),
                to_x: Some(to_x),
                to_y: Some(to_y),
                screenshot: true,
                _native_fn: native_fn,
                safety_decision,
                approval_id,
                ..ActArgs::default_for(ActKind::Drag)
            };
            Ok(TranslatedNativeCall {
                tool_name: TOOL_COMPUTER_ACT,
                args: serde_json::to_value(a).map_err(|e| e.to_string())?,
            })
        }
        "wait_5_seconds" => {
            let a = ActArgs {
                action: ActKind::Wait,
                session_id,
                wait_ms: Some(5_000),
                screenshot: true,
                _native_fn: native_fn,
                safety_decision,
                approval_id,
                ..ActArgs::default_for(ActKind::Wait)
            };
            Ok(TranslatedNativeCall {
                tool_name: TOOL_COMPUTER_ACT,
                args: serde_json::to_value(a).map_err(|e| e.to_string())?,
            })
        }
        other => Err(format!("unsupported Gemini native computer_use function '{other}'")),
    }
}

/// Builds a Gemini `computerUse` tool declaration entry (`specs/computer-use.md` §5.2).
pub fn build_gemini_computer_use_decl(
    environment: &str,
    search_url_template: Option<&str>,
) -> Value {
    let mut excluded = Vec::new();
    if search_url_template
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
    {
        excluded.push("search");
    }
    json!({
        "computerUse": {
            "environment": environment,
            "excludedPredefinedFunctions": excluded,
        }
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
