//! Generic `Store`-backed [`GetInput`] handler (`input.requested` <-> `input.responded` over `Inbox`).

use crate::inbox::{
    create_inbox_node_and_emit, event_targets_inbox, normalize_blocked_kind,
    wait_for_inbox_resolution_until, InboxCreateSpec, InboxWaitOpts, InboxWaitOutcome,
    INBOX_KIND_INPUT_REQUEST,
};
use impromptu_core::rpc::validate_json_schema;
use impromptu_core::rpc::MethodSpec;
use impromptu_core::agent::Part;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use crate::input::{err_if, parse_terminal_input_line, GetInput, InputRequest, InputResponse};
use crate::services::resolve_turn_store;
use impromptu_core::Context;
use impromptu_core::state::{
    canonical_caller_principal, Caller, Node, StoreAccessKind, StoreBackend, StoreEvent,
};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// JSON-RPC method name for host-bound UI prompts (`ctx.ui.prompt`).
pub const METHOD_UI_PROMPT: &str = "ui/prompt";

/// Host-bound UI prompt request sent by a plugin (`ctx.ui.prompt`) with an explicit
/// `blocked_kind` classification (for example `input_request`, `tool_access_request`,
/// `review_request`, `digest`, `one_way_gate`, or a plugin-defined reason).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct UiPromptRequest {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accept_media: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

/// Host response returned to a plugin for [`METHOD_UI_PROMPT`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct UiPromptResponse {
    pub value: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub parts: Vec<Part>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_kind: Option<String>,
}

/// Returns the canonical [`MethodSpec`] for `ui/prompt`.
pub fn ui_prompt_method_spec() -> MethodSpec {
    MethodSpec::rpc::<UiPromptRequest, UiPromptResponse>(METHOD_UI_PROMPT)
}

pub const DEFAULT_INPUT_TIMEOUT_MS: u64 = 300_000;
pub const INPUT_REQUEST_KIND: &str = INBOX_KIND_INPUT_REQUEST;
pub const INPUT_REQUESTED_EVENT: &str = "input.requested";
pub const INPUT_RESPONDED_EVENT: &str = "input.responded";

fn is_cancelled_status(raw: Option<&str>) -> bool {
    raw.is_some_and(|s| {
        let t = s.trim();
        t.eq_ignore_ascii_case("cancelled") || t.eq_ignore_ascii_case("canceled")
    })
}

fn parse_media_entry(item: &Value) -> Result<Part, String> {
    if let Ok(part) = serde_json::from_value::<Part>(item.clone()) {
        return Ok(part);
    }
    let obj = item
        .as_object()
        .ok_or_else(|| "invalid inbox media entry: expected object or Part".to_string())?;
    let mime_type = obj
        .get("mime_type")
        .or_else(|| obj.get("mime"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "invalid inbox media entry: missing mime_type".to_string())?
        .to_string();

    if let Some(data_base64) = obj.get("data_base64").and_then(Value::as_str) {
        return Ok(Part::InlineData {
            mime_type,
            data_base64: data_base64.to_string(),
        });
    }
    if let Some(uri) = obj.get("uri").or_else(|| obj.get("url")).and_then(Value::as_str) {
        return Ok(Part::FileUri {
            mime_type,
            uri: uri.to_string(),
        });
    }
    if let Some(sha) = obj.get("blob_sha256").or_else(|| obj.get("sha256")).and_then(Value::as_str)
    {
        let trimmed = sha.trim();
        if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid inbox media entry: blob_sha256 must be 64 hex chars".into());
        }
        let clean = trimmed.to_ascii_lowercase();
        return Ok(Part::FileUri {
            mime_type,
            uri: format!("/api/blobs/{clean}"),
        });
    }
    Err("invalid inbox media entry: missing uri, data_base64, or blob_sha256".into())
}

fn parse_inbox_parts(raw: &Value) -> Result<Vec<Part>, String> {
    let mut parts = Vec::new();
    if let Some(ps) = raw.get("parts").filter(|v| !v.is_null()) {
        let parsed: Vec<Part> = serde_json::from_value(ps.clone())
            .map_err(|e| format!("invalid inbox response parts: {e}"))?;
        parts.extend(parsed);
    }
    if let Some(ms) = raw.get("media").filter(|v| !v.is_null()) {
        let arr = ms
            .as_array()
            .ok_or_else(|| "invalid inbox response media: expected array".to_string())?;
        for item in arr {
            parts.push(parse_media_entry(item)?);
        }
    }
    Ok(parts)
}

fn should_parse_text_with_schema(schema: Option<&Value>) -> bool {
    let Some(s) = schema else {
        return false;
    };
    if let Some(ty) = s["type"].as_str() {
        return !ty.eq_ignore_ascii_case("string");
    }
    s["enum"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| !v.is_string()))
}

/// Normalizes either native `{ value, parts }` or UI `{ text, data, media }` inbox payloads into
/// a typed [`InputResponse`], validating `value` against `schema` when provided.
pub fn parse_inbox_input_response(
    raw: &Value,
    schema: Option<&Value>,
) -> Result<InputResponse, String> {
    let parts = if raw.is_object() { parse_inbox_parts(raw)? } else { Vec::new() };

    let value = if let Some(obj) = raw.as_object() {
        if let Some(v) = obj.get("value").filter(|v| !v.is_null()) {
            v.clone()
        } else if let Some(d) = obj.get("data").filter(|v| !v.is_null()) {
            d.clone()
        } else if let Some(text) = obj.get("text").and_then(Value::as_str) {
            if should_parse_text_with_schema(schema) {
                parse_terminal_input_line(text, schema)?
            } else {
                Value::String(text.to_string())
            }
        } else if obj.contains_key("value") {
            Value::Null
        } else {
            return Err("inbox input response missing value, data, or text".into());
        }
    } else {
        raw.clone()
    };

    if let Some(s) = schema {
        validate_json_schema(s, &value)?;
    }

    Ok(InputResponse { value, parts })
}

fn evaluate_input_wait(
    inbox_id: &str,
    schema: Option<&Value>,
    node: Option<&Node>,
    events: &[StoreEvent],
) -> InboxWaitOutcome<InputResponse> {
    for ev in events {
        if !ev.kind.eq_ignore_ascii_case(INPUT_RESPONDED_EVENT)
            || !event_targets_inbox(ev, inbox_id)
        {
            continue;
        }
        if is_cancelled_status(ev.payload["status"].as_str())
            || ev.payload["cancelled"].as_bool() == Some(true)
        {
            return InboxWaitOutcome::Rejected("cancelled".into());
        }
        let raw_resp = ev
            .payload
            .get("response")
            .filter(|v| !v.is_null())
            .unwrap_or(&ev.payload);
        return match parse_inbox_input_response(raw_resp, schema) {
            Ok(resp) => InboxWaitOutcome::Resolved(resp),
            Err(err) => InboxWaitOutcome::Rejected(err),
        };
    }

    if let Some(n) = node.filter(|n| !n.deleted) {
        let status = n.body["status"].as_str().map(str::trim);
        if is_cancelled_status(status) {
            return InboxWaitOutcome::Rejected("cancelled".into());
        }
        if status.is_some_and(|s| s.eq_ignore_ascii_case("responded")) {
            let raw_resp = n
                .body
                .get("response")
                .filter(|v| !v.is_null())
                .unwrap_or(&n.body);
            return match parse_inbox_input_response(raw_resp, schema) {
                Ok(resp) => InboxWaitOutcome::Resolved(resp),
                Err(err) => InboxWaitOutcome::Rejected(err),
            };
        }
    }

    InboxWaitOutcome::Pending
}

struct InboxPromptMeta<'a> {
    blocked_kind: Option<&'a str>,
    title: Option<&'a str>,
    metadata: Option<&'a Value>,
    started: Instant,
}

async fn request_prompt_via_inbox(
    store: &Arc<dyn StoreBackend>,
    principal: &str,
    req: &InputRequest,
    meta: InboxPromptMeta<'_>,
    cancel: Option<&CancellationToken>,
) -> Result<(InputResponse, String), String> {
    err_if(
        req.prompt.trim().is_empty(),
        "get_input invalid prompt: must not be empty",
    )?;
    err_if(
        req.input_schema.as_ref().is_some_and(|s| !s.is_object()),
        "get_input invalid input_schema: must be an object",
    )?;
    let timeout_ms = req.timeout_ms.unwrap_or(DEFAULT_INPUT_TIMEOUT_MS);
    err_if(timeout_ms == 0, "get_input invalid timeout_ms: must be > 0")?;
    let timeout = Duration::from_millis(timeout_ms);
    let deadline = meta.started + timeout;

    let actor = principal.trim();
    let eff_principal = if actor.is_empty() { "agent" } else { actor };
    let eff_blocked_kind = normalize_blocked_kind(meta.blocked_kind, INPUT_REQUEST_KIND);
    let caller = Caller::new(eff_principal);
    let schema = req.input_schema.clone();
    let prompt = req.prompt.clone();
    let accept_media = req.accept_media.clone();
    let title_str = meta.title.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let meta_val = meta.metadata.filter(|v| !v.is_null()).cloned();
    let bk_clone = eff_blocked_kind.clone();

    let actor_handle = canonical_caller_principal(eff_principal)?;
    let (inbox_id, since_seq) = create_inbox_node_and_emit(
        store.as_ref(),
        InboxCreateSpec {
            id_prefix: "inbox_input",
            node_owner: eff_principal.to_string(),
            event_kind: INPUT_REQUESTED_EVENT.to_string(),
            event_actor: eff_principal.to_string(),
            handles: vec!["role:human".into(), actor_handle],
        },
        move |id| {
            let mut body = json!({
                "kind": INPUT_REQUEST_KIND,
                "inbox_kind": INPUT_REQUEST_KIND,
                "blocked_kind": bk_clone,
                "request_id": id,
                "agent": eff_principal,
                "principal": eff_principal,
                "prompt": prompt,
                "input_schema": schema,
                "accept_media": accept_media,
                "timeout_ms": timeout_ms,
                "status": "pending",
            });
            if let Some(t) = &title_str {
                body["title"] = json!(t);
            }
            if let Some(m) = &meta_val {
                body["metadata"] = m.clone();
            }
            body
        },
    )?;

    let resp = wait_for_inbox_resolution_until(
        store,
        InboxWaitOpts {
            caller: &caller,
            inbox_id: &inbox_id,
            since_seq,
            timeout,
            cancel,
        },
        deadline,
        |node, events| evaluate_input_wait(&inbox_id, req.input_schema.as_ref(), node, events),
    )
    .await?;
    Ok((resp, eff_blocked_kind))
}

fn resolve_input_store(
    ctx: Option<&Context>,
    store_arg: Option<&str>,
    fallback_store: &Arc<dyn StoreBackend>,
    fallback_principal: &str,
) -> Result<(Arc<dyn StoreBackend>, String), String> {
    let active = if ctx.is_some() { None } else { impromptu_core::tool::current_tool_auth_context() };
    let eff_ctx = ctx.or(active.as_deref());
    let actor = fallback_principal.trim();
    let eff_principal = if actor.is_empty() { "agent" } else { actor };
    let resolved = resolve_turn_store(
        eff_ctx,
        store_arg,
        Some(fallback_store),
        &Caller::raw(eff_principal),
        StoreAccessKind::Write,
    )?;
    Ok((resolved.store, resolved.caller.principal))
}

/// Bridges a plugin [`UiPromptRequest`] (`ui/prompt` with `blocked_kind`) through the unified
/// Store Inbox (`kind = "inbox"`), returning [`UiPromptResponse`] on human resolution.
pub async fn request_ui_prompt_via_inbox(
    store: impl Into<Arc<dyn StoreBackend>>,
    principal: &str,
    req: &UiPromptRequest,
    cancel: Option<&CancellationToken>,
) -> Result<UiPromptResponse, String> {
    let store: Arc<dyn StoreBackend> = store.into();
    let started = Instant::now();
    let (eff_store, eff_principal) = resolve_input_store(None, None, &store, principal)?;
    let input_req = InputRequest {
        prompt: req.prompt.clone(),
        input_schema: req.input_schema.clone(),
        accept_media: req.accept_media.clone(),
        timeout_ms: req.timeout_ms,
    };
    let (resp, resolved_bk) = request_prompt_via_inbox(
        &eff_store,
        &eff_principal,
        &input_req,
        InboxPromptMeta {
            blocked_kind: req.blocked_kind.as_deref(),
            title: req.title.as_deref(),
            metadata: req.metadata.as_ref(),
            started,
        },
        cancel,
    )
    .await?;
    Ok(UiPromptResponse {
        value: resp.value,
        parts: resp.parts,
        blocked_kind: Some(resolved_bk),
    })
}

async fn run_scoped_store_input(
    store: Arc<dyn StoreBackend>,
    principal: String,
    req: InputRequest,
    store_arg: Option<String>,
    ctx: Option<Arc<Context>>,
    cancel: Option<CancellationToken>,
    started: Instant,
) -> Result<InputResponse, String> {
    let (eff_store, eff_principal) =
        resolve_input_store(ctx.as_deref(), store_arg.as_deref(), &store, &principal)?;
    let (resp, _) = request_prompt_via_inbox(
        &eff_store,
        &eff_principal,
        &req,
        InboxPromptMeta {
            blocked_kind: Some(INPUT_REQUEST_KIND),
            title: None,
            metadata: None,
            started,
        },
        cancel.as_ref(),
    )
    .await?;
    Ok(resp)
}

/// Builds a [`GetInput`] backed by `Store` `kind = "inbox"` nodes and `"input.requested"` <->
/// `"input.responded"` events so headless / non-TTY agents can prompt humans asynchronously.
pub fn store_get_input_handler(
    store: impl Into<Arc<dyn StoreBackend>>,
    principal: impl Into<String>,
    cancel: Option<CancellationToken>,
) -> GetInput {
    let store: Arc<dyn StoreBackend> = store.into();
    let principal = principal.into();
    let bridge_cancel = cancel.clone();
    let (ctx_store, ctx_principal, ctx_cancel) =
        (Arc::clone(&store), principal.clone(), cancel.clone());
    GetInput::handler(move |req: InputRequest| {
        // Capture `started` eagerly before returning the lazy `async fn` future so our deadline
        // precedes `run_get_input`'s outer timeout timer even if first poll is delayed.
        let started = Instant::now();
        let active = impromptu_core::tool::current_tool_auth_context();
        run_scoped_store_input(
            store.clone(),
            principal.clone(),
            req,
            None,
            active,
            cancel.clone(),
            started,
        )
    })
    .with_context_handler(move |req, store_arg, ctx| {
        let started = Instant::now();
        run_scoped_store_input(
            ctx_store.clone(),
            ctx_principal.clone(),
            req,
            store_arg,
            ctx,
            ctx_cancel.clone(),
            started,
        )
    })
    .with_store_backed(bridge_cancel)
}
