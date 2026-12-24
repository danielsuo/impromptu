//! External plugin widget/layout, lifecycle, and live update/upgrade HTTP handlers for `ui`.

use crate::api::require_ui_roster_admin;
use crate::auth::{is_http_untrusted, resolve_http_caller};
use crate::multistore::{extract_store_id_param, resolve_target_store};
use crate::server::{blocking, json_ok, parse_req_json, req_str, ApiErr, AppState};
use crate::upgrade::ApplyOutcome;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use impromptu_core::redact::redact_secrets;
use impromptu_core::plugin::is_valid_plugin_ident;
use impromptu_core::plugin::validate_and_load_plugin_path;
use impromptu_services::plugin_host::PluginRunState;
use impromptu_services::plugin_bridge::{
    ensure_plugin_tables, list_plugins, remove_plugin, set_plugin_enabled, upsert_plugin_spec,
};
use impromptu_services::{PreflightVerdict, ToolAccessPolicy, ToolAccessRuntime};
use impromptu_store::{
    epoch_now_ms as now_epoch_ms, human_caller, sha256_hex_json, validate_client_op_id, Caller,
    CommitError, CommitOp, OpCompletion, OpReserveResult, OpStatusKind, OpStatusRecord, Store,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn refresh_transcribe_config(state: &AppState, cfg_path: Option<&std::path::Path>, force_disable: bool) {
    let mut next = match impromptu_speech2text::Speech2TextConfig::load_from_path(cfg_path) {
        Ok(c) => c,
        Err(err) => {
            eprintln!(
                "[ui] speech2text config reload (failing closed): {}",
                redact_secrets(&err)
            );
            impromptu_speech2text::Speech2TextConfig {
                enabled: false,
                ..Default::default()
            }
        }
    };
    if force_disable {
        next.enabled = false;
    }
    state.transcribe.update_config(next);
}

pub(crate) async fn handle_get_plugin_widget(
    State(state): State<AppState>,
    Path((plugin, file)): Path<(String, String)>,
) -> Result<Response, ApiErr> {
    let active = state.active.borrow().clone();
    let cfg_path = state.cfg.config_path.clone();
    let roots = state.cfg.plugin_roots.clone();
    if let Some(kind) = file.strip_suffix(".js").or_else(|| file.strip_suffix(".mjs")) {
        let kind = kind.to_string();
        let js = tokio::task::spawn_blocking(move || {
            crate::plugins::read_plugin_widget_js(
                &active.store,
                cfg_path.as_deref(),
                &plugin,
                &kind,
                &roots,
            )
        })
        .await
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, format!("plugin worker: {e}")))?
        .map_err(|(code, msg)| {
            ApiErr(StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), msg)
        })?;
        return Ok((
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "application/javascript; charset=utf-8"),
                (header::CACHE_CONTROL, "no-store"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            js,
        )
            .into_response());
    }
    if let Some(kind) = file.strip_suffix(".spec.json") {
        let kind = kind.to_string();
        let spec = tokio::task::spawn_blocking(move || {
            crate::plugins::read_plugin_widget_spec(
                &active.store,
                cfg_path.as_deref(),
                &plugin,
                &kind,
                &roots,
            )
        })
        .await
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, format!("plugin worker: {e}")))?
        .map_err(|(code, msg)| {
            ApiErr(StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), msg)
        })?;
        return Ok(json_ok(StatusCode::OK, spec));
    }
    if let Some(kind) = file.strip_suffix(".json") {
        let kind = kind.to_string();
        let (title, html) = tokio::task::spawn_blocking(move || {
            crate::plugins::read_plugin_widget_html(
                &active.store,
                cfg_path.as_deref(),
                &plugin,
                &kind,
                &roots,
            )
        })
        .await
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, format!("plugin worker: {e}")))?
        .map_err(|(code, msg)| {
            ApiErr(StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), msg)
        })?;
        return Ok(json_ok(StatusCode::OK, json!({ "ok": true, "title": title, "html": html })));
    }
    Err(ApiErr::not_found("unsupported plugin widget asset extension"))
}

pub(crate) async fn handle_get_plugin_widget_tables(
    State(state): State<AppState>,
    Path((plugin, kind)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let active = state.active.borrow().clone();
    let cfg_path = state.cfg.config_path.clone();
    let roots = state.cfg.plugin_roots.clone();
    let filter_table = q.get("table").cloned();
    let tables = tokio::task::spawn_blocking(move || {
        crate::plugins::read_plugin_widget_tables(
            &active.store,
            cfg_path.as_deref(),
            &roots,
            &plugin,
            &kind,
            filter_table.as_deref(),
        )
    })
    .await
    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, format!("plugin worker: {e}")))?
    .map_err(|(code, msg)| {
        ApiErr(StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), msg)
    })?;
    Ok(json_ok(StatusCode::OK, json!({ "ok": true, "tables": tables })))
}

pub(crate) async fn handle_post_plugin_widget_store(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((plugin, kind)): Path<(String, String)>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    let raw: Value = parse_req_json(&body, "widget store")?;
    let (method, params) = if let Some(m) = raw.get("method").and_then(Value::as_str) {
        (m.to_string(), raw.get("params").cloned().unwrap_or_else(|| json!({})))
    } else {
        let action = raw
            .get("action")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ApiErr::bad("missing widget store action"))?;
        let method = match action {
            "query" => impromptu_store::rpc::METHOD_STORE_TABLE_QUERY,
            "get" => impromptu_store::rpc::METHOD_STORE_TABLE_GET,
            "put" => impromptu_store::rpc::METHOD_STORE_TABLE_PUT,
            "patch" => impromptu_store::rpc::METHOD_STORE_TABLE_PATCH,
            "delete" => impromptu_store::rpc::METHOD_STORE_TABLE_DELETE,
            other => return Err(ApiErr::bad(format!("unsupported store rpc action '{other}'"))),
        };
        (method.to_string(), raw)
    };
    let is_write = matches!(
        method.as_str(),
        impromptu_store::rpc::METHOD_STORE_TABLE_PUT
            | impromptu_store::rpc::METHOD_STORE_TABLE_PATCH
            | impromptu_store::rpc::METHOD_STORE_TABLE_DELETE
    );
    let active = state.active.borrow().clone();
    if is_write {
        if untrusted {
            return Err(ApiErr(
                StatusCode::FORBIDDEN,
                "permission denied: untrusted_data provenance cannot mutate widget store".into(),
            ));
        }
        require_ui_roster_admin(&state.cfg, &active.store, untrusted, &caller)?;
    }
    let cfg_path = state.cfg.config_path.clone();
    let roots = state.cfg.plugin_roots.clone();
    let data = tokio::task::spawn_blocking(move || {
        crate::plugins::plugin_widget_store_rpc(
            &active.store,
            cfg_path.as_deref(),
            &roots,
            &plugin,
            &kind,
            &method,
            params,
        )
    })
    .await
    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, format!("plugin worker: {e}")))?
    .map_err(|(code, msg)| {
        ApiErr(StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), msg)
    })?;
    Ok(json_ok(StatusCode::OK, json!({ "ok": true, "data": data })))
}

#[derive(Deserialize)]
struct WidgetActionReq {
    #[serde(default)]
    action: String,
    #[serde(default)]
    cmd: String,
    #[serde(default)]
    payload: Value,
    #[serde(default)]
    client_op_id: Option<String>,
}

/// Drop guard that seals an in-flight same-boot 2-phase `one-way` reservation to `unknown` if the
/// executing future is cancelled or unwinds before `complete_op` runs.
pub(crate) struct InflightOpGuard {
    armed: bool,
    store: Store,
    caller: Caller,
    client_op_id: String,
    boot_id: String,
}

impl InflightOpGuard {
    pub(crate) fn arm(store: Store, caller: Caller, client_op_id: String, boot_id: String) -> Self {
        Self { armed: true, store, caller, client_op_id, boot_id }
    }

    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for InflightOpGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let store = self.store.clone();
        let caller = self.caller.clone();
        let op_id = std::mem::take(&mut self.client_op_id);
        let boot_id = std::mem::take(&mut self.boot_id);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || {
                let _ = store.fail_op_unknown(&caller, &op_id, &boot_id);
            });
        } else {
            let _ = store.fail_op_unknown(&caller, &op_id, &boot_id);
        }
    }
}

pub(crate) const HEADER_IDEMPOTENCY_KEY: &str = "idempotency-key";

/// Resolves an optional `client_op_id` from a JSON body value and the `Idempotency-Key` header,
/// failing closed with `400` if either is malformed or the two disagree.
pub(crate) fn resolve_client_op_id(
    headers: &HeaderMap,
    body_op_id: Option<&str>,
) -> Result<Option<String>, ApiErr> {
    let from_body = body_op_id.map(validate_client_op_id).transpose().map_err(ApiErr::bad)?;
    let from_hdr = match headers.get(HEADER_IDEMPOTENCY_KEY) {
        None => None,
        Some(v) => {
            let raw = v
                .to_str()
                .map_err(|_| ApiErr::bad("invalid Idempotency-Key header"))?
                .trim();
            Some(validate_client_op_id(raw).map_err(ApiErr::bad)?)
        }
    };
    match (from_body, from_hdr) {
        (Some(b), Some(h)) if b != h => {
            Err(ApiErr::bad("client_op_id does not match Idempotency-Key header"))
        }
        (b, h) => Ok(b.or(h)),
    }
}

/// Strips `client_op_id` (plus optional legacy alias keys, e.g. `send_dedupe`/`idempotency_key` on
/// `/api/reply`) from a JSON request body and reconciles with the `Idempotency-Key` header.
pub(crate) fn extract_client_op_id(
    headers: &HeaderMap,
    val: &mut Value,
    legacy_keys: &[&str],
) -> Result<Option<String>, ApiErr> {
    let mut chosen: Option<String> = None;
    if let Some(obj) = val.as_object_mut() {
        for (idx, key) in std::iter::once("client_op_id").chain(legacy_keys.iter().copied()).enumerate() {
            let Some(raw_v) = obj.remove(key) else {
                continue;
            };
            if raw_v.is_null() {
                continue;
            }
            let raw = raw_v
                .as_str()
                .ok_or_else(|| ApiErr::bad(format!("{key} must be a string")))?;
            let candidate = if idx == 0 { raw } else { raw.trim() };
            let valid = validate_client_op_id(candidate).map_err(ApiErr::bad)?;
            if let Some(ref prev) = chosen {
                if prev != &valid {
                    return Err(ApiErr::bad(format!("{key} does not match client_op_id")));
                }
            } else {
                chosen = Some(valid);
            }
        }
    }
    resolve_client_op_id(headers, chosen.as_deref())
}

pub(crate) fn idempotency_mismatch_pair(msg: String) -> (StatusCode, Value) {
    (
        StatusCode::CONFLICT,
        json!({
            "ok": false,
            "code": "E_IDEMPOTENCY_MISMATCH",
            "error": msg,
        }),
    )
}

pub(crate) fn existing_reserved_op_pair(rec: OpStatusRecord) -> (StatusCode, Value) {
    match rec.status {
        OpStatusKind::Committed => {
            let mut body = match rec.outcome {
                Some(Value::Object(map)) => Value::Object(map),
                Some(other) => json!({ "ok": true, "outcome": other }),
                None => json!({ "ok": true }),
            };
            if let Some(obj) = body.as_object_mut() {
                obj.insert("client_op_id".into(), json!(rec.client_op_id));
                obj.insert("deduped".into(), json!(true));
                if let Some(seq) = rec.seq {
                    obj.insert("seq".into(), json!(seq));
                }
            }
            (StatusCode::OK, body)
        }
        OpStatusKind::Pending => (
            StatusCode::ACCEPTED,
            json!({
                "ok": true,
                "status": "pending",
                "client_op_id": rec.client_op_id,
                "deduped": true,
            }),
        ),
        OpStatusKind::Rejected => {
            let err = rec.error.unwrap_or_else(|| "operation was rejected".into());
            let mut status = StatusCode::BAD_REQUEST;
            let mut body = match rec.outcome {
                Some(Value::Object(map)) => Value::Object(map),
                _ => json!({ "ok": false, "error": err }),
            };
            if let Some(obj) = body.as_object_mut() {
                if let Some(code) = obj
                    .remove("http_status")
                    .and_then(|v| v.as_u64())
                    .and_then(|n| u16::try_from(n).ok())
                    .and_then(|n| StatusCode::from_u16(n).ok())
                    .filter(|s| s.is_client_error())
                {
                    status = code;
                }
                obj.insert("ok".into(), json!(false));
                obj.entry("error".to_string()).or_insert_with(|| json!(err));
                obj.insert("status".into(), json!("rejected"));
                obj.insert("client_op_id".into(), json!(rec.client_op_id));
                obj.insert("deduped".into(), json!(true));
            }
            (status, body)
        }
        OpStatusKind::Unknown => (
            StatusCode::CONFLICT,
            json!({
                "ok": false,
                "code": "E_OP_UNKNOWN",
                "status": "unknown",
                "client_op_id": rec.client_op_id,
                "error": "operation outcome is unknown after disconnect or server restart; inspect state before retrying with a new client_op_id",
            }),
        ),
    }
}

pub(crate) fn existing_reserved_op_response(rec: OpStatusRecord) -> Response {
    let (status, body) = existing_reserved_op_pair(rec);
    json_ok(status, body)
}

/// Returns `compact()` when `body` exceeds `OP_DEDUPE_MAX_OUTCOME_BYTES` so replayed outcomes keep
/// key identifiers instead of collapsing to bare `{"truncated": true}`.
pub(crate) fn bounded_op_outcome(body: &Value, compact: impl FnOnce() -> Value) -> Option<Value> {
    let oversized = serde_json::to_vec(body)
        .map(|b| b.len() > impromptu_store::backend::OP_DEDUPE_MAX_OUTCOME_BYTES)
        .unwrap_or(true);
    oversized.then(compact)
}

pub(crate) struct ReservedOpCtx<'a> {
    pub(crate) store: &'a Store,
    pub(crate) store_id: &'a str,
    pub(crate) caller: &'a Caller,
    pub(crate) boot_id: &'a str,
    pub(crate) presence: &'a crate::api_presence::PresenceRegistry,
    /// Optional `(client_op_id, request_hash)` pair; `None` executes without reservation.
    pub(crate) client_op: Option<(&'a str, &'a str)>,
}

pub(crate) struct OpExecOk<E = ()> {
    pub(crate) status: StatusCode,
    pub(crate) body: Value,
    pub(crate) stored_outcome: Option<Value>,
    pub(crate) seq: Option<u64>,
    pub(crate) extra: E,
}

impl OpExecOk<()> {
    pub(crate) fn simple(status: StatusCode, body: Value) -> Self {
        Self { status, body, stored_outcome: None, seq: None, extra: () }
    }
}

pub(crate) enum ReservedOpResult<E = ()> {
    Executed { status: StatusCode, body: Value, extra: E },
    Replayed { status: StatusCode, body: Value },
}

impl<E> ReservedOpResult<E> {
    pub(crate) fn into_pair(self) -> (StatusCode, Value) {
        match self {
            Self::Executed { status, body, .. } | Self::Replayed { status, body } => (status, body),
        }
    }
}

/// Runs a blocking Store mutation under canonical 2-phase `boot_id`-leased `client_op_id`
/// idempotency (`reserve_op` -> `exec` -> `complete_op` / `fail_op_unknown`), serialized per
/// `(store_id, caller, client_op_id)` within the process so concurrent double-submits replay the
/// completed outcome instead of duplicating writes or agent wakes.
pub(crate) fn run_reserved_op_sync<E>(
    ctx: &ReservedOpCtx<'_>,
    exec: impl FnOnce() -> Result<OpExecOk<E>, ApiErr>,
) -> Result<ReservedOpResult<E>, ApiErr> {
    let Some((op_id, req_hash)) = ctx.client_op else {
        let ok = exec()?;
        return Ok(ReservedOpResult::Executed { status: ok.status, body: ok.body, extra: ok.extra });
    };
    let lock_key = format!("{}:{}:{op_id}", ctx.caller.principal.len(), ctx.caller.principal);
    let mtx = ctx.presence.acquire_dedupe_lock(ctx.store_id, &lock_key);
    let _lock = mtx.lock().unwrap_or_else(|e| e.into_inner());

    match ctx.store.reserve_op(ctx.caller, op_id, ctx.boot_id, req_hash) {
        Ok(OpReserveResult::Reserved) => {}
        Ok(OpReserveResult::Existing { record }) => {
            let (status, body) = existing_reserved_op_pair(record);
            return Ok(ReservedOpResult::Replayed { status, body });
        }
        Err(CommitError::IdempotencyConflict(msg)) => {
            let (status, body) = idempotency_mismatch_pair(msg);
            return Ok(ReservedOpResult::Replayed { status, body });
        }
        Err(other) => return Err(other.into()),
    }

    let mut guard = InflightOpGuard::arm(
        ctx.store.clone(),
        ctx.caller.clone(),
        op_id.to_string(),
        ctx.boot_id.to_string(),
    );
    match exec() {
        Ok(mut ok) => {
            let seq = ok.seq.or_else(|| ctx.store.head_seq().ok());
            let outcome = ok.stored_outcome.unwrap_or_else(|| ok.body.clone());
            match ctx.store.complete_op(
                ctx.caller,
                op_id,
                ctx.boot_id,
                OpCompletion::Committed { seq, outcome },
            ) {
                Ok(_) => guard.disarm(),
                Err(err) => {
                    if ctx.store.fail_op_unknown(ctx.caller, op_id, ctx.boot_id).is_ok() {
                        guard.disarm();
                    }
                    return Err(err.into());
                }
            }
            if let Some(obj) = ok.body.as_object_mut() {
                obj.insert("client_op_id".into(), json!(op_id));
                obj.entry("deduped".to_string()).or_insert_with(|| json!(false));
                if let Some(s) = seq {
                    obj.entry("seq".to_string()).or_insert_with(|| json!(s));
                }
            }
            Ok(ReservedOpResult::Executed { status: ok.status, body: ok.body, extra: ok.extra })
        }
        Err(err) => {
            let finalized = if err.0.is_server_error() {
                ctx.store.fail_op_unknown(ctx.caller, op_id, ctx.boot_id).is_ok()
            } else {
                let mut outcome = json!({
                    "ok": false,
                    "error": &err.1,
                    "http_status": err.0.as_u16(),
                });
                if err.0 == StatusCode::CONFLICT {
                    outcome["code"] = json!("E_CAS_CONFLICT");
                }
                ctx.store
                    .complete_op(
                        ctx.caller,
                        op_id,
                        ctx.boot_id,
                        OpCompletion::Rejected { error: err.1.clone(), outcome: Some(outcome) },
                    )
                    .is_ok()
                    || ctx.store.fail_op_unknown(ctx.caller, op_id, ctx.boot_id).is_ok()
            };
            if finalized {
                guard.disarm();
            }
            Err(err)
        }
    }
}

/// Caller-scoped lookup of a committed `Store` mutation or 2-phase `boot_id`-leased operation
/// (`pending | committed | rejected | unknown`).
pub(crate) async fn handle_get_op_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_op_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let op_id = validate_client_op_id(&raw_op_id).map_err(ApiErr::bad)?;
    let sid = extract_store_id_param(&q, None)?;
    let target = resolve_target_store(&state, sid.as_deref())?;
    let boot_id = state.boot_id.clone();
    let store_id = target.store_id.clone();
    let rec = blocking(move || {
        target.store.op_status(&caller, &op_id, &boot_id).map_err(ApiErr::from)
    })
    .await?;
    let Some(rec) = rec else {
        return Ok(json_ok(
            StatusCode::NOT_FOUND,
            json!({
                "ok": false,
                "code": "E_OP_NOT_FOUND",
                "client_op_id": raw_op_id,
                "error": format!("operation '{raw_op_id}' not found"),
            }),
        ));
    };
    let mut payload = json!({
        "ok": true,
        "store_id": store_id,
        "boot_id": state.boot_id,
        "client_op_id": rec.client_op_id,
        "status": rec.status,
        "created_at": rec.created_at,
        "updated_at": rec.updated_at,
    });
    if let Some(obj) = payload.as_object_mut() {
        if let Some(seq) = rec.seq {
            obj.insert("seq".into(), json!(seq));
        }
        if let Some(outcome) = rec.outcome {
            obj.insert("outcome".into(), outcome);
        }
        if let Some(err) = rec.error {
            obj.insert("error".into(), json!(err));
        }
    }
    Ok(json_ok(StatusCode::OK, payload))
}

pub(crate) async fn handle_post_plugin_widget_action(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((plugin, kind)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    if !impromptu_core::plugin::is_valid_plugin_ident(&plugin)
        || !impromptu_core::plugin::is_valid_plugin_ident(&kind)
    {
        return Err(ApiErr::bad("invalid plugin widget identifier"));
    }
    let http_caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    let mut raw_val: Value = parse_req_json(&body, "widget action")?;
    let sid = crate::multistore::extract_and_strip_store_id(&q, &mut raw_val)?;
    let req: WidgetActionReq = serde_json::from_value(raw_val)
        .map_err(|e| ApiErr::bad(format!("invalid widget action JSON: {e}")))?;
    let client_op_id = req
        .client_op_id
        .as_deref()
        .map(validate_client_op_id)
        .transpose()
        .map_err(ApiErr::bad)?;
    if untrusted && client_op_id.is_some() {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "permission denied: untrusted_data provenance cannot reserve widget actions".into(),
        ));
    }
    let action = if !req.action.trim().is_empty() {
        req.action.trim().to_string()
    } else if !req.cmd.trim().is_empty() {
        req.cmd.trim().to_string()
    } else {
        return Err(ApiErr::bad("missing widget action"));
    };
    let payload = if req.payload.is_null() { json!({}) } else { req.payload };
    let target_store = resolve_target_store(&state, sid.as_deref())?.store;
    // Pin `tool_grants` authorization to the primary active store since `state.plugin_host` is
    // host-global (a secondary store must not grant itself permissions on host-wide plugins).
    let auth_store = state.active.borrow().store.clone();
    let ensure_store = auth_store.clone();
    blocking(move || {
        impromptu_services::tool_access::ensure_tool_grant_table(&ensure_store)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, format!("tool_grants init failed: {e}")))
    })
    .await?;
    let (_, tctx) = crate::api::resolve_ui_trusted_context(&state.cfg, untrusted, &http_caller)?;
    let policy = ToolAccessPolicy::new(
        impromptu_services::ToolPolicy::default(),
        ToolAccessRuntime::with_store(auth_store, http_caller.principal.clone())
            .with_trusted_context(tctx),
    );
    let call = impromptu_turn::ToolCall {
        id: String::new(),
        name: format!("{plugin}.{kind}.{action}"),
        args: payload.clone(),
        signature: None,
    };
    let eff_door = policy.resolve_door_for(&call);
    match policy.preflight_tool(&impromptu_turn::TurnState::default(), &call, eff_door).await {
        PreflightVerdict::Allowed => {}
        PreflightVerdict::WouldRefuse { reason, .. }
        | PreflightVerdict::WouldPrompt { reason, .. } => {
            return Err(ApiErr(StatusCode::FORBIDDEN, reason));
        }
    }

    let mut op_guard: Option<InflightOpGuard> = None;
    if let Some(ref op_id) = client_op_id {
        let req_hash = sha256_hex_json(&json!({
            "op": "widget_action",
            "plugin": &plugin,
            "kind": &kind,
            "action": &action,
            "payload": &payload,
        }));
        let rs = target_store.clone();
        let rc = http_caller.clone();
        let rid = op_id.clone();
        let rboot = state.boot_id.clone();
        let reserve_res = blocking(move || Ok(rs.reserve_op(&rc, &rid, &rboot, &req_hash))).await?;
        match reserve_res {
            Ok(OpReserveResult::Reserved) => {
                op_guard = Some(InflightOpGuard::arm(
                    target_store.clone(),
                    http_caller.clone(),
                    op_id.clone(),
                    state.boot_id.clone(),
                ));
            }
            Ok(OpReserveResult::Existing { record }) => {
                return Ok(existing_reserved_op_response(record));
            }
            Err(CommitError::IdempotencyConflict(msg)) => {
                return Ok(json_ok(
                    StatusCode::CONFLICT,
                    json!({
                        "ok": false,
                        "code": "E_IDEMPOTENCY_MISMATCH",
                        "error": msg,
                    }),
                ));
            }
            Err(other) => return Err(other.into()),
        }
    }

    let res: impromptu_core::plugin::WidgetActionResult = match state
        .plugin_host
        .dispatch_widget_action(&plugin, &kind, &action, payload)
        .await
    {
        Ok(res) => res,
        Err(e) => {
            use impromptu_core::plugin::WidgetActionError as E;
            let err_msg = e.to_string();
            let (code, indeterminate) = match &e {
                E::Forbidden(_) => (StatusCode::FORBIDDEN, false),
                E::NotFound(_) => (StatusCode::NOT_FOUND, false),
                E::BadRequest(_) => (StatusCode::BAD_REQUEST, false),
                E::Upstream(_) => (StatusCode::BAD_GATEWAY, true),
            };
            if let (Some(ref mut guard), Some(ref op_id)) = (&mut op_guard, &client_op_id) {
                let fs = target_store.clone();
                let fc = http_caller.clone();
                let fid = op_id.clone();
                let fboot = state.boot_id.clone();
                let fmsg = err_msg.clone();
                let finalized = blocking(move || {
                    let ok = if indeterminate {
                        fs.fail_op_unknown(&fc, &fid, &fboot).is_ok()
                    } else {
                        fs.complete_op(
                            &fc,
                            &fid,
                            &fboot,
                            OpCompletion::Rejected { error: fmsg, outcome: None },
                        )
                        .is_ok()
                    };
                    Ok(ok)
                })
                .await
                .unwrap_or(false);
                if finalized {
                    guard.disarm();
                }
            }
            return Err(ApiErr(code, err_msg));
        }
    };

    let mut committed_seq: Option<u64> = None;
    if !res.emit.is_empty() {
        let store = target_store.clone();
        let emit_caller = if plugin.trim().is_empty() {
            human_caller()
        } else {
            Caller::new(format!("plugin.{plugin}"))
        };
        let actor = emit_caller.principal.clone();
        let ops: Vec<CommitOp> = res
            .emit
            .iter()
            .map(|ev| CommitOp::EmitEvent {
                kind: ev.kind.clone(),
                actor: actor.clone(),
                target: "human".into(),
                payload: ev.payload.clone(),
            })
            .collect();
        let c = tokio::task::spawn_blocking(move || store.commit_as(&emit_caller, &[], &ops))
            .await
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, format!("emit commit: {e}")))?
            .map_err(ApiErr::from)?;
        committed_seq = Some(c.head_seq);
    }

    let mut resp_body = json!({
        "ok": res.ok,
        "state": res.state,
        "emit": res.emit,
        "error": res.error,
    });
    if let (Some(ref mut guard), Some(ref op_id)) = (&mut op_guard, &client_op_id) {
        let fs = target_store.clone();
        let fc = http_caller;
        let fid = op_id.clone();
        let fboot = state.boot_id.clone();
        let ok = res.ok;
        let err_str = res.error.clone().unwrap_or_else(|| "widget action failed".into());
        let outcome_for_store = resp_body.clone();
        let final_seq = blocking(move || {
            let seq = match committed_seq {
                Some(s) => Some(s),
                None if ok => fs.head_seq().ok(),
                None => None,
            };
            let completion = if ok {
                OpCompletion::Committed { seq, outcome: outcome_for_store }
            } else {
                OpCompletion::Rejected { error: err_str, outcome: Some(outcome_for_store) }
            };
            fs.complete_op(&fc, &fid, &fboot, completion)?;
            Ok(seq)
        })
        .await?;
        guard.disarm();
        if let Some(obj) = resp_body.as_object_mut() {
            obj.insert("client_op_id".into(), json!(op_id));
            if let Some(seq) = final_seq {
                obj.insert("seq".into(), json!(seq));
            }
        }
    }

    let status = if res.ok { StatusCode::OK } else { StatusCode::BAD_REQUEST };
    Ok(json_ok(status, resp_body))
}

pub(crate) fn clear_upgrade_logs(buf: &std::sync::Mutex<std::collections::VecDeque<String>>) {
    if let Ok(mut g) = buf.lock() {
        g.clear();
    }
}

pub(crate) fn push_upgrade_log_buf(buf: &std::sync::Mutex<std::collections::VecDeque<String>>, line: &str) {
    if let Ok(mut g) = buf.lock() {
        if g.len() >= 64 {
            g.pop_front();
        }
        g.push_back(line.to_string());
    }
}

pub(crate) fn snapshot_update_status(state: &AppState) -> crate::upgrade::UpdateStatus {
    let mut st = crate::upgrade::normalize_update_status(
        state.cfg.allow_remote,
        state.cfg.upgrade.allow_remote,
        state.update_status.borrow().clone(),
    );
    if st.logs.is_empty() && (st.status == "updating" || st.status == "restarting") {
        if let Ok(g) = state.upgrade_logs.lock() {
            if !g.is_empty() {
                st.logs = g.iter().cloned().collect();
            }
        }
    }
    st
}

pub(crate) async fn handle_post_update_check(
    State(state): State<AppState>,
) -> Result<Response, ApiErr> {
    if state.upgrade_lock.try_lock().is_err() {
        return Ok(json_ok(StatusCode::OK, json!({ "ok": true, "update_status": snapshot_update_status(&state) })));
    }
    let _guard = state.check_lock.lock().await;
    let next = match state.effective_checker.as_ref() {
        Some(checker) => {
            let st = crate::upgrade::normalize_update_status(
                state.cfg.allow_remote,
                state.cfg.upgrade.allow_remote,
                checker.check().await,
            );
            let cur = state.update_status.borrow().clone();
            if st != cur {
                let _ = state.update_status.send(st.clone());
            }
            st
        }
        None => snapshot_update_status(&state),
    };
    Ok(json_ok(StatusCode::OK, json!({ "ok": true, "update_status": next })))
}

fn ensure_upgrade_authorized(state: &AppState) -> Result<(), ApiErr> {
    if !state.cfg.upgrade.enabled {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "upgrades are disabled; set [upgrade].enabled = true".into(),
        ));
    }
    if state.cfg.allow_remote && !state.cfg.upgrade.allow_remote {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "remote upgrades are disabled; set [upgrade].allow_remote = true".into(),
        ));
    }
    Ok(())
}

fn ensure_restart_authorized(state: &AppState) -> Result<(), ApiErr> {
    if !state.cfg.allow_restart {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "server restarts are disabled; set [ui].allow_restart = true".into(),
        ));
    }
    if state.cfg.allow_remote && !state.cfg.upgrade.allow_remote {
        return Err(ApiErr(
            StatusCode::FORBIDDEN,
            "remote restarts are disabled; set [upgrade].allow_remote = true".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn execute_restart_handoff(
    checker: Option<&Arc<dyn crate::upgrade::UpstreamUpdateChecker>>,
    restart_target: &std::sync::Mutex<Option<std::path::PathBuf>>,
    stop: &tokio_util::sync::CancellationToken,
    target: Option<std::path::PathBuf>,
) {
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    if let Some(c) = checker {
        match c.schedule_process_restart(target.as_deref()) {
            Ok(true) => return,
            Ok(false) => {}
            Err(err) => {
                eprintln!(
                    "[upgrade] schedule_process_restart failed, falling back to in-process restart: {err}"
                );
            }
        }
    }
    if let Some(t) = target {
        if let Ok(mut g) = restart_target.lock() {
            *g = Some(t);
        }
    }
    stop.cancel();
}

pub(crate) fn spawn_upgrade_log_collector(
    mut log_rx: tokio::sync::mpsc::UnboundedReceiver<String>,
    ev_tx: tokio::sync::broadcast::Sender<(String, Value)>,
    upd_tx: Option<tokio::sync::watch::Sender<crate::upgrade::UpdateStatus>>,
    log_buf: Option<Arc<std::sync::Mutex<std::collections::VecDeque<String>>>>,
) -> tokio::task::JoinHandle<Vec<String>> {
    tokio::spawn(async move {
        let mut tail = Vec::new();
        while let Some(line) = log_rx.recv().await {
            if let Some(ref buf) = log_buf {
                push_upgrade_log_buf(buf, &line);
            }
            if let (Some(ref tx), Some(stage)) = (&upd_tx, crate::upgrade::infer_upgrade_stage(&line)) {
                if tx.borrow().stage.as_deref() != Some(stage) {
                    tx.send_modify(|s| {
                        s.stage = Some(stage.to_string());
                    });
                }
            }
            let _ = ev_tx.send(("upgrade_log".into(), json!({ "line": line })));
            if tail.len() >= 64 {
                tail.remove(0);
            }
            tail.push(line);
        }
        tail
    })
}

fn trigger_post_response_restart(
    state: &AppState,
    checker: Option<Arc<dyn crate::upgrade::UpstreamUpdateChecker>>,
    target: Option<std::path::PathBuf>,
) {
    let checker = checker.or_else(|| state.effective_checker.clone());
    let restart_target = Arc::clone(&state.restart_target);
    let stop = state.stop.clone();
    tokio::spawn(async move {
        execute_restart_handoff(checker.as_ref(), &restart_target, &stop, target).await;
    });
}

pub(crate) async fn handle_post_restart(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    let act = state.active.borrow().clone();
    require_ui_roster_admin(&state.cfg, &act.store, untrusted, &caller)?;
    ensure_restart_authorized(&state)?;
    let Ok(_guard) = state.upgrade_lock.try_lock() else {
        return Err(ApiErr(StatusCode::CONFLICT, "upgrade or restart already in progress".into()));
    };
    let target = std::env::current_exe().map_err(|e| {
        ApiErr(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("cannot resolve executable for hot restart: {e}"),
        )
    })?;
    clear_upgrade_logs(&state.upgrade_logs);
    let started_ms = now_epoch_ms();
    let logs = vec!["Hot-restarting UI server...".to_string()];
    push_upgrade_log_buf(&state.upgrade_logs, &logs[0]);
    state.update_status.send_modify(|s| {
        s.status = "restarting".into();
        s.stage = Some("restarting".into());
        s.started_at_ms = Some(started_ms);
        s.can_apply = false;
    });
    let _ = state.upgrade_events.send(("upgrade_log".into(), json!({ "line": logs[0] })));
    let _ = state
        .upgrade_events
        .send(("upgrade_done".into(), json!({ "restarting": true, "logs": logs })));
    trigger_post_response_restart(&state, None, Some(target));
    Ok(json_ok(StatusCode::OK, json!({ "ok": true, "restarting": true, "logs": logs })))
}

pub(crate) async fn handle_post_upgrade(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    let act = state.active.borrow().clone();
    require_ui_roster_admin(&state.cfg, &act.store, untrusted, &caller)?;
    ensure_upgrade_authorized(&state)?;
    let Ok(_guard) = state.upgrade_lock.try_lock() else {
        return Err(ApiErr(StatusCode::CONFLICT, "upgrade already in progress".into()));
    };
    let checker = state
        .effective_checker
        .as_ref()
        .cloned()
        .ok_or_else(|| ApiErr::bad("no update checker configured"))?;

    let mut cur = state.update_status.borrow().clone();
    if cur.status == "unknown" {
        cur = checker.check().await;
        let _ = state.update_status.send(cur.clone());
    }
    if !cur.can_apply {
        return Err(ApiErr::bad("no applicable update available"));
    }

    let prev = cur.clone();
    clear_upgrade_logs(&state.upgrade_logs);
    let started_ms = now_epoch_ms();
    let start_line = format!(
        "Starting update{}...",
        cur.latest.as_deref().map(|v| format!(" to {v}")).unwrap_or_default()
    );
    push_upgrade_log_buf(&state.upgrade_logs, &start_line);
    state.update_status.send_modify(|s| {
        s.status = "updating".into();
        s.stage = Some("syncing".into());
        s.started_at_ms = Some(started_ms);
        s.can_apply = false;
    });
    let _ = state.upgrade_events.send(("upgrade_log".into(), json!({ "line": start_line })));

    let (log_tx, log_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let log_task = spawn_upgrade_log_collector(
        log_rx,
        state.upgrade_events.clone(),
        Some(state.update_status.clone()),
        Some(Arc::clone(&state.upgrade_logs)),
    );

    let res = checker.apply(log_tx).await;
    let logs = log_task.await.unwrap_or_default();

    match res {
        Err(err) => {
            state.update_status.send_modify(|s| {
                *s = prev;
            });
            let _ = state
                .upgrade_events
                .send(("upgrade_failed".into(), json!({ "error": err, "logs": logs })));
            Ok(json_ok(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({ "ok": false, "error": err, "logs": logs }),
            ))
        }
        Ok(ApplyOutcome::RestartRequired { exec_path }) => {
            let target = exec_path.or_else(|| std::env::current_exe().ok());
            state.update_status.send_modify(|s| {
                s.status = "restarting".into();
                s.stage = Some("restarting".into());
                s.can_apply = false;
            });
            let _ = state
                .upgrade_events
                .send(("upgrade_done".into(), json!({ "restarting": true, "logs": logs })));
            trigger_post_response_restart(&state, Some(checker), target);
            Ok(json_ok(StatusCode::OK, json!({ "ok": true, "restarting": true, "logs": logs })))
        }
        Ok(ApplyOutcome::Complete) => {
            let next = checker.check().await;
            let _ = state.update_status.send(next.clone());
            let _ = state
                .upgrade_events
                .send(("upgrade_done".into(), json!({ "restarting": false, "logs": logs })));
            Ok(json_ok(
                StatusCode::OK,
                json!({ "ok": true, "restarting": false, "update_status": next, "logs": logs }),
            ))
        }
    }
}

async fn poke_and_settle_plugin_host(
    state: &AppState,
    plugin: &str,
    expect_running: bool,
    is_restart: bool,
) {
    let prev = state.plugin_host.status(plugin);
    let require_fresh = is_restart
        || (expect_running
            && prev.as_ref().is_some_and(|s| s.state == PluginRunState::Error));
    let mut rx = state.plugin_host.subscribe_status();
    let _ = *rx.borrow_and_update();
    if is_restart {
        state.plugin_host.restart_plugin(plugin);
    } else {
        state.plugin_host.notify_reconcile();
    }
    let deadline = Instant::now() + Duration::from_millis(500);
    let mut saw_change = !require_fresh;
    loop {
        if saw_change {
            if let Some(st) = state.plugin_host.status(plugin) {
                let settled = if expect_running {
                    matches!(st.state, PluginRunState::Running | PluginRunState::Error)
                        || st.lock_held
                } else {
                    st.state == PluginRunState::Stopped
                };
                if settled {
                    break;
                }
            } else if !expect_running {
                break;
            }
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        tokio::select! {
            _ = state.stop.cancelled() => break,
            _ = tokio::time::sleep(rem) => break,
            res = rx.changed() => {
                if res.is_err() {
                    break;
                }
                let _ = *rx.borrow_and_update();
                saw_change = true;
            }
        }
    }
}

#[derive(Deserialize)]
struct PluginAddReq {
    #[serde(default)]
    path: String,
    #[serde(default)]
    store: Option<String>,
}

#[derive(Deserialize, Default)]
struct PluginToggleReq {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    store: Option<String>,
}

fn plugin_store_param(q: &HashMap<String, String>) -> Result<Option<String>, ApiErr> {
    if let Some(sid) = extract_store_id_param(q, None)? {
        return Ok(Some(sid));
    }
    Ok(q.get("store").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
}

fn reject_if_builtin_plugin(store: &crate::Store, name: &str) -> Result<(), ApiErr> {
    let rows = list_plugins(store).map_err(ApiErr::from)?;
    if rows.iter().any(|r| r.name == name && !r.removed && r.source == "builtin") {
        return Err(ApiErr::bad(format!(
            "built-in core plugin '{name}' is managed by the host runtime"
        )));
    }
    Ok(())
}

pub(crate) async fn handle_get_plugins(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let store_id = plugin_store_param(&q)?;
    let scope_filter = q
        .get("scope")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s != "all");
    if let Some(ref sc) = scope_filter {
        if sc != "agent" && sc != "store" {
            return Err(ApiErr::bad(format!(
                "invalid scope '{sc}' (expected 'all', 'agent', or 'store')"
            )));
        }
    }
    let target = resolve_target_store(&state, store_id.as_deref())?;
    let cfg_path = state.cfg.config_path.clone();
    let roots = state.cfg.plugin_roots.clone();
    let builtin_roots = state.cfg.builtin_plugin_roots.clone();
    let statuses = state.plugin_host.statuses();
    let lock_held = state.plugin_host.lock_held();
    let active_id = state.active.borrow().store_id.clone();
    let include_store_inproc = scope_filter.as_deref() == Some("store");
    let (mut rows, mut graph) = blocking(move || {
        let records = crate::plugins::seed_and_list_plugins_with_builtins(
            &target.store,
            cfg_path.as_deref(),
            &roots,
            &builtin_roots,
        )?;
        let merge_runtime = target.store_id == active_id;
        Ok(crate::plugin_graph::build_enriched_plugins_and_graph_with_store(
            Some(&target.store),
            &records,
            cfg_path.as_deref(),
            &statuses,
            lock_held,
            merge_runtime,
            include_store_inproc,
        ))
    })
    .await?;
    if let Some(ref sc) = scope_filter {
        filter_plugin_rows_by_scope(&mut rows, sc);
        filter_plugin_graph(&mut graph, Some(sc.as_str()), false);
    }
    Ok(json_ok(
        StatusCode::OK,
        json!({ "ok": true, "plugins": rows, "graph": graph, "lock_held": lock_held }),
    ))
}

pub(crate) async fn handle_post_plugins(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    let req: PluginAddReq = parse_req_json(&body, "add plugin")?;
    let path = req_str("path", &req.path)?;
    let store_id = req.store.clone().or(plugin_store_param(&q)?);
    let target = resolve_target_store(&state, store_id.as_deref())?;
    require_ui_roster_admin(&state.cfg, &target.store, untrusted, &caller)?;
    let is_active = target.store_id == state.active.borrow().store_id;
    let cfg_path = state.cfg.config_path.clone();
    let plugin_roots = state.cfg.plugin_roots.clone();
    let builtin_roots = state.cfg.builtin_plugin_roots.clone();
    let target_store_for_sync = target.store.clone();
    let row = blocking(move || {
        let cfg_p = cfg_path.as_deref();
        let spec = validate_and_load_plugin_path(&path, cfg_p).map_err(ApiErr::bad)?;
        ensure_plugin_tables(&target_store_for_sync, std::slice::from_ref(&spec), cfg_p.is_some())
            .map_err(ApiErr::bad)?;
        let out = upsert_plugin_spec(&target_store_for_sync, &caller, &spec, "ui")
            .map_err(ApiErr::from)?;
        if let Err(e) = crate::plugins::sync_plugin_skills_to_store(
            &target_store_for_sync,
            cfg_p,
            &plugin_roots,
            &builtin_roots,
        ) {
            eprintln!("[ui] sync_plugin_skills_to_store (/api/plugins/add): {e}");
        }
        Ok(out)
    })
    .await?;
    let name = row.name.clone();
    state.plugin_bridge.invalidate_schemas(Some(&name));
    state.read_cache.invalidate_catalog();
    let mut plugin_json = serde_json::to_value(&row).unwrap_or(Value::Null);
    if is_active {
        poke_and_settle_plugin_host(&state, &name, row.enabled, false).await;
        let runtime = state.plugin_host.status(&name);
        if let (Some(obj), Some(rt)) = (plugin_json.as_object_mut(), runtime.as_ref()) {
            obj.insert("runtime".into(), json!(rt));
        }
        return Ok(json_ok(
            StatusCode::OK,
            json!({
                "ok": true,
                "plugin": plugin_json,
                "runtime": runtime,
                "lock_held": state.plugin_host.lock_held(),
            }),
        ));
    }
    Ok(json_ok(StatusCode::OK, json!({ "ok": true, "plugin": plugin_json })))
}

pub(crate) async fn handle_post_plugin_toggle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    if !is_valid_plugin_ident(&name) {
        return Err(ApiErr::bad("invalid plugin name"));
    }
    let req: PluginToggleReq = if body.iter().all(|b| b.is_ascii_whitespace()) {
        PluginToggleReq::default()
    } else {
        parse_req_json(&body, "toggle plugin")?
    };
    let store_id = req.store.clone().or(plugin_store_param(&q)?);
    let enabled = req.enabled;
    let target = resolve_target_store(&state, store_id.as_deref())?;
    require_ui_roster_admin(&state.cfg, &target.store, untrusted, &caller)?;
    let is_active = target.store_id == state.active.borrow().store_id;
    let name_q = name.clone();
    let cfg_p = state.cfg.config_path.clone();
    let user_cfg_p = crate::api_settings::resolve_settings_paths(&state.cfg)
        .user_path
        .filter(|up| cfg_p.as_ref() != Some(up));
    let cfg_p_after = cfg_p.clone();
    let plugin_roots = state.cfg.plugin_roots.clone();
    let builtin_roots = state.cfg.builtin_plugin_roots.clone();
    let row = blocking(move || {
        reject_if_builtin_plugin(&target.store, &name_q)?;
        let root_obj = impromptu_services::plugin_setup::load_merged_config_root(
            cfg_p.as_deref(),
            user_cfg_p.as_deref(),
        )
        .map_err(ApiErr::from)?;
        let cfg_disabled =
            impromptu_core::plugin::collect_disabled_group_names(root_obj.as_ref(), "agent");
        let existing_rec = list_plugins(&target.store)
            .map_err(ApiErr::from)?
            .into_iter()
            .find(|r| r.name == name_q && !r.removed);
        let is_cfg_disabled = match existing_rec.as_ref() {
            Some(rec) => crate::plugins::is_plugin_record_config_disabled(
                &rec.record,
                cfg_p.as_deref(),
                root_obj.as_ref(),
                &cfg_disabled,
            ),
            None => cfg_disabled.contains(&name_q),
        };
        if is_cfg_disabled {
            return Err(ApiErr(
                StatusCode::CONFLICT,
                format!(
                    "plugin '{name_q}' is disabled in config.toml; re-enable its group(s) or edit config.toml"
                ),
            ));
        }
        let updated = set_plugin_enabled(&target.store, &caller, &name_q, enabled)
            .map_err(ApiErr::from)?
            .ok_or_else(|| ApiErr::not_found(format!("plugin '{name_q}' not found")))?;
        if let Err(e) = crate::plugins::sync_plugin_skills_to_store(
            &target.store,
            cfg_p.as_deref(),
            &plugin_roots,
            &builtin_roots,
        ) {
            eprintln!("[ui] sync_plugin_skills_to_store (/api/plugins/toggle): {e}");
        }
        if let Err(e) = crate::plugins::sync_plugin_channels_to_store(
            &target.store,
            cfg_p.as_deref(),
            &plugin_roots,
            &builtin_roots,
        ) {
            eprintln!("[ui] sync_plugin_channels_to_store (/api/plugins/toggle): {e}");
        }
        Ok(updated)
    })
    .await?;
    state.plugin_bridge.invalidate_schemas(Some(&name));
    state.read_cache.invalidate_catalog();
    if is_active && name == impromptu_speech2text::PLUGIN_NAME {
        refresh_transcribe_config(&state, cfg_p_after.as_deref(), !row.enabled);
    }
    let mut plugin_json = serde_json::to_value(&row).unwrap_or(Value::Null);
    if is_active {
        poke_and_settle_plugin_host(&state, &name, row.enabled, false).await;
        let runtime = state.plugin_host.status(&name);
        if let (Some(obj), Some(rt)) = (plugin_json.as_object_mut(), runtime.as_ref()) {
            obj.insert("runtime".into(), json!(rt));
        }
        return Ok(json_ok(
            StatusCode::OK,
            json!({
                "ok": true,
                "plugin": plugin_json,
                "runtime": runtime,
                "lock_held": state.plugin_host.lock_held(),
            }),
        ));
    }
    Ok(json_ok(StatusCode::OK, json!({ "ok": true, "plugin": plugin_json })))
}

pub(crate) async fn handle_post_plugin_restart(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    if !is_valid_plugin_ident(&name) {
        return Err(ApiErr::bad("invalid plugin name"));
    }
    let store_id = plugin_store_param(&q)?;
    let target = resolve_target_store(&state, store_id.as_deref())?;
    require_ui_roster_admin(&state.cfg, &target.store, untrusted, &caller)?;
    if target.store_id != state.active.borrow().store_id {
        return Err(ApiErr::bad(format!(
            "cannot restart plugin '{name}' on non-active store '{}'",
            target.store_id
        )));
    }
    let name_q = name.clone();
    let rec = blocking(move || {
        reject_if_builtin_plugin(&target.store, &name_q)?;
        let rows = list_plugins(&target.store).map_err(ApiErr::from)?;
        rows.into_iter()
            .find(|r| r.name == name_q && !r.removed)
            .ok_or_else(|| ApiErr::not_found(format!("plugin '{name_q}' not found")))
    })
    .await?;
    if !rec.enabled {
        return Err(ApiErr::bad(format!("plugin '{name}' is disabled")));
    }
    state.plugin_bridge.invalidate_schemas(Some(&name));
    state.read_cache.invalidate_catalog();
    poke_and_settle_plugin_host(&state, &name, true, true).await;
    let runtime = state.plugin_host.status(&name);
    Ok(json_ok(
        StatusCode::OK,
        json!({
            "ok": true,
            "plugin": name,
            "runtime": runtime,
            "lock_held": state.plugin_host.lock_held(),
        }),
    ))
}

pub(crate) async fn handle_delete_plugin(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    if !is_valid_plugin_ident(&name) {
        return Err(ApiErr::bad("invalid plugin name"));
    }
    let store_id = plugin_store_param(&q)?;
    let target = resolve_target_store(&state, store_id.as_deref())?;
    require_ui_roster_admin(&state.cfg, &target.store, untrusted, &caller)?;
    let is_active = target.store_id == state.active.borrow().store_id;
    let name_q = name.clone();
    let cfg_p = state.cfg.config_path.clone();
    let plugin_roots = state.cfg.plugin_roots.clone();
    let builtin_roots = state.cfg.builtin_plugin_roots.clone();
    blocking(move || {
        reject_if_builtin_plugin(&target.store, &name_q)?;
        if !remove_plugin(&target.store, &caller, &name_q).map_err(ApiErr::from)? {
            return Err(ApiErr::not_found(format!("plugin '{name_q}' not found")));
        }
        if let Err(e) = crate::plugins::sync_plugin_skills_to_store(
            &target.store,
            cfg_p.as_deref(),
            &plugin_roots,
            &builtin_roots,
        ) {
            eprintln!("[ui] sync_plugin_skills_to_store (/api/plugins/remove): {e}");
        }
        Ok(())
    })
    .await?;
    state.plugin_bridge.invalidate_schemas(Some(&name));
    state.read_cache.invalidate_catalog();
    if is_active {
        poke_and_settle_plugin_host(&state, &name, false, false).await;
    }
    Ok(json_ok(StatusCode::OK, json!({ "ok": true, "removed": name })))
}

fn is_valid_group_ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 96
        && !s.starts_with('.')
        && !s.ends_with('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PluginGraphCheckReq {
    strict: Option<bool>,
    store: Option<String>,
    toggles: Vec<crate::plugin_graph::GroupToggleSpec>,
}

#[derive(Debug, Deserialize)]
struct PluginGroupToggleReq {
    #[serde(default = "default_true_group")]
    enabled: bool,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    force: bool,
    #[serde(default, alias = "cascade")]
    co_toggle: bool,
    #[serde(default)]
    store: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct PluginGroupConfigReq {
    config: Value,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    store: Option<String>,
}

fn default_true_group() -> bool {
    true
}

fn filter_plugin_rows_by_scope(rows: &mut Value, scope: &str) {
    let Some(arr) = rows.as_array_mut() else {
        return;
    };
    arr.retain(|r| {
        let ps = r.get("scope").and_then(Value::as_str).unwrap_or("");
        if ps == scope || ps == "both" {
            return true;
        }
        r.pointer("/details/groups")
            .and_then(Value::as_array)
            .is_some_and(|gs| {
                gs.iter()
                    .any(|g| g.get("scope").and_then(Value::as_str) == Some(scope))
            })
    });
}

fn filter_plugin_graph(
    graph: &mut crate::plugin_graph::PluginGraphPayload,
    scope_filter: Option<&str>,
    only_issues: bool,
) {
    if scope_filter.is_none() && !only_issues {
        return;
    }
    let keep_ids: std::collections::BTreeSet<String> = graph
        .nodes
        .iter()
        .filter(|n| {
            let sc_ok = scope_filter.is_none_or(|want| {
                n.meta
                    .get("scope")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s == want || s == "bridge")
            });
            let iss_ok =
                !only_issues || n.meta.get("is_issue").and_then(Value::as_bool) == Some(true);
            sc_ok && iss_ok
        })
        .map(|n| n.id.clone())
        .collect();
    graph
        .edges
        .retain(|e| keep_ids.contains(&e.src) || keep_ids.contains(&e.dst));
    let mut expanded = keep_ids;
    for e in &graph.edges {
        if !only_issues || e.meta.get("is_issue").and_then(Value::as_bool) == Some(true) {
            expanded.insert(e.src.clone());
            expanded.insert(e.dst.clone());
        }
    }
    graph.nodes.retain(|n| expanded.contains(&n.id));
}

pub(crate) async fn handle_get_plugin_graph(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let store_id = plugin_store_param(&q)?;
    let scope_filter = q
        .get("scope")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s != "all");
    if let Some(ref sc) = scope_filter {
        if sc != "agent" && sc != "store" {
            return Err(ApiErr::bad(format!(
                "invalid scope '{sc}' (expected 'all', 'agent', or 'store')"
            )));
        }
    }
    let only_issues = q
        .get("only_issues")
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
    let target = resolve_target_store(&state, store_id.as_deref())?;
    let cfg_path = state.cfg.config_path.clone();
    let roots = state.cfg.plugin_roots.clone();
    let builtin_roots = state.cfg.builtin_plugin_roots.clone();
    let statuses = state.plugin_host.statuses();
    let lock_held = state.plugin_host.lock_held();
    let active_id = state.active.borrow().store_id.clone();
    let (mut rows, mut graph, recent_events) = blocking(move || {
        let records = crate::plugins::seed_and_list_plugins_with_builtins(
            &target.store,
            cfg_path.as_deref(),
            &roots,
            &builtin_roots,
        )?;
        let merge_runtime = target.store_id == active_id;
        let (rows, graph) = crate::plugin_graph::build_enriched_plugins_and_graph_with_store(
            Some(&target.store),
            &records,
            cfg_path.as_deref(),
            &statuses,
            lock_held,
            merge_runtime,
            true,
        );
        let tail_since = target.store.head_seq().unwrap_or(0).saturating_sub(30);
        let recent: Vec<Value> = target
            .store
            .events_since(tail_since, Some(30))
            .unwrap_or_default()
            .into_iter()
            .map(|ev| {
                json!({
                    "seq": ev.seq,
                    "kind": ev.kind,
                    "actor": ev.actor,
                    "target": ev.target,
                    "created_at": ev.created_at,
                    "payload": ev.payload,
                })
            })
            .collect();
        Ok((rows, graph, recent))
    })
    .await?;

    if let Some(ref sc) = scope_filter {
        filter_plugin_rows_by_scope(&mut rows, sc);
    }
    filter_plugin_graph(&mut graph, scope_filter.as_deref(), only_issues);

    let checks = graph.checks.clone();
    let report = graph.report.clone();
    let relays = graph.relays.clone();
    Ok(json_ok(
        StatusCode::OK,
        json!({
            "ok": true,
            "plugins": rows,
            "graph": graph,
            "checks": checks,
            "report": report,
            "relays": relays,
            "recent_events": recent_events,
            "lock_held": lock_held,
        }),
    ))
}

pub(crate) async fn handle_get_plugin_graph_check(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let store_id = plugin_store_param(&q)?;
    let strict = q
        .get("strict")
        .is_none_or(|v| !matches!(v.trim(), "0" | "false" | "no"));
    let mut toggles = Vec::new();
    if let Some(grp) = q.get("toggle").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let enabled = q
            .get("enabled")
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
        toggles.push(crate::plugin_graph::GroupToggleSpec {
            group: grp.to_string(),
            scope: q.get("scope").cloned(),
            enabled,
        });
    }
    run_plugin_graph_check(state, store_id, strict, toggles).await
}

pub(crate) async fn handle_post_plugin_graph_check(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let req: PluginGraphCheckReq = if body.iter().all(|b| b.is_ascii_whitespace()) {
        PluginGraphCheckReq::default()
    } else {
        parse_req_json(&body, "check plugin graph")?
    };
    let store_id = req.store.or(plugin_store_param(&q)?);
    let strict = req.strict.unwrap_or(true);
    run_plugin_graph_check(state, store_id, strict, req.toggles).await
}

async fn run_plugin_graph_check(
    state: AppState,
    store_id: Option<String>,
    strict: bool,
    toggles: Vec<crate::plugin_graph::GroupToggleSpec>,
) -> Result<Response, ApiErr> {
    let target = resolve_target_store(&state, store_id.as_deref())?;
    let cfg_path = state.cfg.config_path.clone();
    let roots = state.cfg.plugin_roots.clone();
    let builtin_roots = state.cfg.builtin_plugin_roots.clone();
    let statuses = state.plugin_host.statuses();
    let payload = blocking(move || {
        let records = crate::plugins::seed_and_list_plugins_with_builtins(
            &target.store,
            cfg_path.as_deref(),
            &roots,
            &builtin_roots,
        )?;
        crate::plugin_graph::evaluate_plugin_graph_check(
            Some(&target.store),
            &records,
            cfg_path.as_deref(),
            &statuses,
            strict,
            &toggles,
        )
        .map_err(ApiErr::bad)
    })
    .await?;
    Ok(json_ok(StatusCode::OK, payload))
}

/// Collects disabled Store `PluginRecord`s owning any group in `(scope, target_groups)` when
/// enabling groups via `POST /api/plugins/groups/toggle`, plus any untoggled non-pinned sibling
/// groups on multi-group manifests that were disabled solely because `!rec.enabled` (so flipping
/// the owning `PluginRecord` to `enabled = true` activates only the requested group(s)).
fn plan_disabled_owner_activation(
    records: &[impromptu_store::VersionedRow<impromptu_services::plugin_bridge::PluginRecord>],
    cp: &std::path::Path,
    prev_root: Option<&serde_json::Map<String, Value>>,
    scope: impromptu_core::contracts::EntityScope,
    target_groups: &[String],
) -> (
    Vec<String>,
    std::collections::BTreeMap<impromptu_core::contracts::EntityScope, Vec<String>>,
) {
    let mut owners_to_enable: Vec<String> = Vec::new();
    let mut siblings_to_keep_off: std::collections::BTreeMap<
        impromptu_core::contracts::EntityScope,
        Vec<String>,
    > = std::collections::BTreeMap::new();
    for rec in records {
        if rec.enabled || rec.removed {
            continue;
        }
        let Ok(spec) =
            crate::plugins::load_spec_for_entry(&rec.name, &rec.path, &rec.source, Some(cp))
        else {
            continue;
        };
        if spec.groups.is_empty() {
            let def_scope = impromptu_core::contracts::EntityScope::parse_lossy(spec.scope.as_deref());
            if def_scope == scope && target_groups.iter().any(|t| t == &spec.name) {
                owners_to_enable.push(rec.name.clone());
            }
            continue;
        }
        let owns_any = spec.groups.iter().any(|g| {
            let gs = impromptu_core::contracts::EntityScope::parse_lossy(Some(
                g.effective_scope(spec.scope.as_deref()),
            ));
            gs == scope && target_groups.iter().any(|t| t == &g.name)
        });
        if !owns_any {
            continue;
        }
        if rec.source != "builtin" {
            let resolved = impromptu_core::plugin::resolve_spec_group_configs(
                &spec,
                prev_root,
                None,
                None,
                &std::collections::BTreeMap::new(),
            )
            .unwrap_or_default();
            let eff_scope = spec.effective_scope();
            let any_eff_scope_group_en = spec.groups.iter().any(|g| {
                g.effective_scope(spec.scope.as_deref()) == eff_scope
                    && resolved
                        .get(&g.name)
                        .map_or_else(|| g.is_default_enabled(), |e| e.enabled)
            });
            for g in &spec.groups {
                if g.pinned {
                    continue;
                }
                let g_scope_str = g.effective_scope(spec.scope.as_deref());
                let g_scope = impromptu_core::contracts::EntityScope::parse_lossy(Some(g_scope_str));
                if g_scope == scope && target_groups.iter().any(|t| t == &g.name) {
                    continue;
                }
                let in_eff_scope = g_scope_str.eq_ignore_ascii_case(eff_scope);
                let prev_en = if in_eff_scope {
                    resolved
                        .get(&g.name)
                        .map_or_else(|| g.is_default_enabled(), |e| e.enabled)
                } else {
                    impromptu_core::plugin::resolve_named_plugin_group(
                        prev_root,
                        g_scope_str,
                        &g.name,
                        g.is_default_enabled(),
                        None,
                        None,
                    )
                    .map_or_else(|_| g.is_default_enabled(), |e| e.enabled)
                };
                let suppressed_only_by_record = if in_eff_scope {
                    prev_en
                } else {
                    any_eff_scope_group_en && prev_en
                };
                if suppressed_only_by_record {
                    let bucket = siblings_to_keep_off.entry(g_scope).or_default();
                    if !bucket.contains(&g.name) {
                        bucket.push(g.name.clone());
                    }
                }
            }
        }
        if rec.source != "builtin" || scope.as_str() == spec.effective_scope() {
            owners_to_enable.push(rec.name.clone());
        }
    }
    (owners_to_enable, siblings_to_keep_off)
}

pub(crate) async fn handle_post_plugin_group_toggle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(group): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    if !is_valid_group_ident(&group) {
        return Err(ApiErr::bad("invalid plugin group name"));
    }
    let req: PluginGroupToggleReq = if body.iter().all(|b| b.is_ascii_whitespace()) {
        PluginGroupToggleReq {
            enabled: true,
            scope: None,
            dry_run: false,
            force: false,
            co_toggle: false,
            store: None,
        }
    } else {
        parse_req_json(&body, "toggle plugin group")?
    };
    let store_id = req.store.or(plugin_store_param(&q)?);
    let scope_hint = req.scope.or_else(|| q.get("scope").cloned());
    let target = resolve_target_store(&state, store_id.as_deref())?;
    if !req.dry_run {
        require_ui_roster_admin(&state.cfg, &target.store, untrusted, &caller)?;
    }
    let is_active = target.store_id == state.active.borrow().store_id;
    let cfg_path = state.cfg.config_path.clone();
    let roots = state.cfg.plugin_roots.clone();
    let builtin_roots = state.cfg.builtin_plugin_roots.clone();
    let statuses = state.plugin_host.statuses();
    let group_q = group.clone();
    let enabled = req.enabled;
    let dry_run = req.dry_run;
    let force = req.force;
    let co_toggle = req.co_toggle;
    let target_store_after = target.store.clone();
    let cfg_after = cfg_path.clone();

    let res = blocking(
        move || -> Result<(StatusCode, Value, Vec<String>), ApiErr> {
        let records = crate::plugins::seed_and_list_plugins_with_builtins(
            &target.store,
            cfg_path.as_deref(),
            &roots,
            &builtin_roots,
        )?;
        let (scope, impact, is_inproc) = match crate::plugin_graph::preflight_group_toggle(
            Some(&target.store),
            &records,
            cfg_path.as_deref(),
            &statuses,
            &group_q,
            scope_hint.as_deref(),
            enabled,
        ) {
            Ok(ok) => ok,
            Err(impromptu_services::ToggleCheckError::Pinned { plugin, scope }) => {
                return Err(ApiErr(
                    StatusCode::FORBIDDEN,
                    format!("plugin group '{plugin}' ({scope}) is pinned and cannot be disabled"),
                ));
            }
            Err(impromptu_services::ToggleCheckError::NotFound { plugin, .. }) => {
                return Err(ApiErr::not_found(format!(
                    "plugin group '{plugin}' not found"
                )));
            }
        };

        let target_groups: Vec<String> = if co_toggle && !impact.connected_group.is_empty() {
            impact.connected_group.clone()
        } else {
            vec![group_q.clone()]
        };

        if dry_run {
            return Ok((
                StatusCode::OK,
                json!({
                    "ok": true,
                    "dry_run": true,
                    "applied": false,
                    "group": group_q,
                    "scope": scope.as_str(),
                    "enabled": enabled,
                    "toggled_groups": target_groups,
                    "connected_group": impact.connected_group,
                    "requires_confirmation": impact.requires_confirmation(),
                    "blocking": impact.has_blocking(),
                    "impact": impact,
                }),
                Vec::new(),
            ));
        }

        if !co_toggle && !force && impact.requires_confirmation() {
            let reason = impact
                .blocking_requires
                .first()
                .or_else(|| impact.unowned_tables.first())
                .or_else(|| impact.duplicate_owners.first())
                .or_else(|| impact.incomplete_state_pairs.first())
                .or_else(|| impact.dangling_on.first())
                .or_else(|| impact.orphan_emits.first())
                .map(|f| f.message.clone())
                .unwrap_or_else(|| {
                    format!("toggling group '{group_q}' leaves incomplete plugin contracts")
                });
            return Ok((
                StatusCode::CONFLICT,
                json!({
                    "ok": false,
                    "error": reason,
                    "blocking": impact.has_blocking(),
                    "requires_confirmation": true,
                    "connected_group": impact.connected_group,
                    "impact": impact,
                }),
                Vec::new(),
            ));
        }

        if co_toggle && !force {
            if let Some(rem) = crate::plugin_graph::check_cascade_toggle_errors(
                Some(&target.store),
                &records,
                cfg_path.as_deref(),
                &statuses,
                scope,
                &target_groups,
                enabled,
            ) {
                return Ok((
                    StatusCode::CONFLICT,
                    json!({
                        "ok": false,
                        "error": format!(
                            "connected-group toggle still leaves blocking contract error: {rem}"
                        ),
                        "blocking": true,
                        "requires_confirmation": true,
                        "connected_group": impact.connected_group,
                        "impact": impact,
                    }),
                    Vec::new(),
                ));
            }
        }

        if !is_inproc && cfg_path.is_none() {
            return Err(ApiErr::bad(
                "config_path is not configured; cannot persist OOP plugin group toggle",
            ));
        }

        let mut persisted = false;
        let mut activated_owners: Vec<String> = Vec::new();
        let mut store_siblings_off: Vec<String> = Vec::new();
        if let Some(ref cp) = cfg_path {
            let (owners_to_enable, siblings_to_keep_off) = if enabled {
                let prev_root = crate::plugins::load_plugin_config_root(Some(cp.as_path()))
                    .ok()
                    .flatten();
                plan_disabled_owner_activation(
                    &records,
                    cp.as_path(),
                    prev_root.as_ref(),
                    scope,
                    &target_groups,
                )
            } else {
                (Vec::new(), std::collections::BTreeMap::new())
            };
            let prev_cfg_bytes = (!siblings_to_keep_off.is_empty())
                .then(|| std::fs::read(cp).ok())
                .flatten();
            impromptu_services::plugin_config::set_plugin_groups_enabled(cp, scope, &target_groups, enabled)
                .map_err(ApiErr::bad)?;
            for (sib_scope, sibs) in &siblings_to_keep_off {
                if let Err(e) =
                    impromptu_services::plugin_config::set_plugin_groups_enabled(cp, *sib_scope, sibs, false)
                {
                    if let Some(ref bytes) = prev_cfg_bytes {
                        let _ = std::fs::write(cp, bytes);
                    }
                    return Err(ApiErr::bad(e));
                }
                if *sib_scope == impromptu_core::contracts::EntityScope::Store {
                    store_siblings_off.extend(sibs.iter().cloned());
                }
            }
            for owner in &owners_to_enable {
                set_plugin_enabled(&target.store, &caller, owner, Some(true))
                    .map_err(ApiErr::from)?;
                activated_owners.push(owner.clone());
            }
            persisted = true;
            if scope == impromptu_core::contracts::EntityScope::Agent || !activated_owners.is_empty() {
                if let Err(e) = crate::plugins::sync_plugin_skills_to_store(
                    &target.store,
                    Some(cp.as_path()),
                    &roots,
                    &builtin_roots,
                ) {
                    eprintln!("[ui] sync_plugin_skills_to_store (/api/plugins/groups/toggle): {e}");
                }
            } else if let Err(e) = crate::plugins::sync_plugin_channels_to_store(
                &target.store,
                Some(cp.as_path()),
                &roots,
                &builtin_roots,
            ) {
                eprintln!("[ui] sync_plugin_channels_to_store (/api/plugins/groups/toggle): {e}");
            }
        }

        if !store_siblings_off.is_empty() {
            if let Some(hooks) = target.store.hooks() {
                let installed_off: Vec<String> = {
                    let snap = hooks.context_snapshot();
                    let live = impromptu_services::ContractGraph::from_context(
                        &snap,
                        impromptu_core::contracts::EntityScope::Store,
                    );
                    store_siblings_off
                        .iter()
                        .filter(|g| live.group(impromptu_core::contracts::EntityScope::Store, g).is_some())
                        .cloned()
                        .collect()
                };
                if !installed_off.is_empty() {
                    let _ = target.store.set_plugin_groups_enabled(&installed_off, false);
                }
            }
        }

        let mut store_live_applied = false;
        if scope == impromptu_core::contracts::EntityScope::Store {
            if let Some(hooks) = target.store.hooks() {
                let installed: Vec<String> = {
                    let snap = hooks.context_snapshot();
                    let live = impromptu_services::ContractGraph::from_context(
                        &snap,
                        impromptu_core::contracts::EntityScope::Store,
                    );
                    target_groups
                        .iter()
                        .filter(|g| live.group(impromptu_core::contracts::EntityScope::Store, g).is_some())
                        .cloned()
                        .collect()
                };
                if !installed.is_empty() {
                    target
                        .store
                        .set_plugin_groups_enabled(&installed, enabled)
                        .map_err(ApiErr::bad)?;
                    store_live_applied = true;
                } else if !persisted {
                    return Err(ApiErr::bad(format!(
                        "plugin group '{group_q}' is not installed on this Store context"
                    )));
                }
            } else if !persisted {
                return Err(ApiErr::bad("store hooks are not attached"));
            }
        }

        let _ = target.store.emit_event(
            &caller,
            "plugin.group_toggled",
            "ui",
            Some(json!({
                "group": group_q,
                "scope": scope.as_str(),
                "enabled": enabled,
                "toggled_groups": target_groups,
                "persisted": persisted,
                "store_live_applied": store_live_applied,
            })),
        );

        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "group": group_q,
                "scope": scope.as_str(),
                "enabled": enabled,
                "toggled_groups": target_groups,
                "persisted": persisted,
                "store_live_applied": store_live_applied,
                "impact": impact,
            }),
            activated_owners,
        ))
    })
    .await?;

    let (status, payload, activated_owners) = res;
    if status == StatusCode::OK && !dry_run {
        if let (Some(hooks), Some(cp)) = (target_store_after.hooks(), cfg_after.as_deref()) {
            let _ = hooks.reload_oop_configs(cp).await;
        }
        if is_active {
            if let Some(cp) = cfg_after.as_deref() {
                refresh_transcribe_config(&state, Some(cp), false);
            }
        }
        state.plugin_bridge.invalidate_schemas(None);
        state.read_cache.invalidate_catalog();
        if is_active {
            if activated_owners.is_empty() {
                state.plugin_host.notify_reconcile();
            } else {
                for owner in &activated_owners {
                    poke_and_settle_plugin_host(&state, owner, true, false).await;
                }
            }
        }
    }
    Ok(json_ok(status, payload))
}

pub(crate) async fn handle_patch_plugin_group_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(group): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&headers)?;
    let untrusted = is_http_untrusted(&headers);
    if !is_valid_group_ident(&group) {
        return Err(ApiErr::bad("invalid plugin group name"));
    }
    let req: PluginGroupConfigReq = parse_req_json(&body, "update plugin group config")?;
    let patch = req
        .config
        .as_object()
        .cloned()
        .ok_or_else(|| ApiErr::bad("`config` must be a JSON object"))?;
    let cfg_path = state
        .cfg
        .config_path
        .clone()
        .ok_or_else(|| ApiErr::bad("config_path is not configured"))?;
    let store_id = req.store.or(plugin_store_param(&q)?);
    let scope_hint = req.scope.or_else(|| q.get("scope").cloned());
    let target = resolve_target_store(&state, store_id.as_deref())?;
    require_ui_roster_admin(&state.cfg, &target.store, untrusted, &caller)?;
    let is_active = target.store_id == state.active.borrow().store_id;
    let roots = state.cfg.plugin_roots.clone();
    let builtin_roots = state.cfg.builtin_plugin_roots.clone();
    let statuses = state.plugin_host.statuses();
    let group_q = group.clone();
    let target_store_after = target.store.clone();
    let cfg_after = cfg_path.clone();

    let (scope, effective) = blocking(move || -> Result<(impromptu_core::contracts::EntityScope, Value), ApiErr> {
        let records = crate::plugins::seed_and_list_plugins_with_builtins(
            &target.store,
            Some(cfg_path.as_path()),
            &roots,
            &builtin_roots,
        )?;
        let (scope, schema) = crate::plugin_graph::resolve_group_config_schema(
            Some(&target.store),
            &records,
            Some(cfg_path.as_path()),
            &statuses,
            &group_q,
            scope_hint.as_deref(),
        )
        .map_err(|e| {
            if e.ends_with("not found") {
                ApiErr::not_found(e)
            } else {
                ApiErr::bad(e)
            }
        })?;
        let effective = impromptu_services::plugin_config::set_plugin_group_config(
            &cfg_path,
            scope,
            &group_q,
            &patch,
            schema.as_ref(),
        )
        .map_err(ApiErr::bad)?;
        if let Err(e) = crate::plugins::sync_plugin_channels_to_store(
            &target.store,
            Some(cfg_path.as_path()),
            &roots,
            &builtin_roots,
        ) {
            eprintln!("[ui] sync_plugin_channels_to_store (/api/plugins/groups/config): {e}");
        }
        let _ = target.store.emit_event(
            &caller,
            "plugin.group_config_updated",
            "ui",
            Some(json!({
                "group": group_q,
                "scope": scope.as_str(),
                "keys": patch.keys().collect::<Vec<_>>(),
            })),
        );
        Ok((scope, effective))
    })
    .await?;

    if let Some(hooks) = target_store_after.hooks() {
        let _ = hooks.reload_oop_configs(&cfg_after).await;
    }
    if is_active {
        refresh_transcribe_config(&state, Some(&cfg_after), false);
    }
    state.plugin_bridge.invalidate_schemas(None);
    state.read_cache.invalidate_catalog();
    if is_active {
        state.plugin_host.notify_reconcile();
    }
    Ok(json_ok(
        StatusCode::OK,
        json!({
            "ok": true,
            "group": group,
            "scope": scope.as_str(),
            "config": effective,
        }),
    ))
}
