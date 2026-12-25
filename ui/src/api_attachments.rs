//! Thin HTTP handlers for `/api/attachments/*` (owner-scoped recent blobs and plugin-declared
//! omnibox attachment sources). Manifest discovery, `attachments/*` RPC dispatch, and payload
//! validation live in [`crate::attachments`].

use crate::api::run_json_for_store;
use crate::attachments::{
    discover_attachment_sources, is_valid_source_ident, list_source_items, read_source_attachment,
    upload_source_attachment, validate_upload_bytes, AttachmentError, AttachmentErrorCode,
    DecodedAttachment, MAX_LIST_LIMIT,
};
use crate::auth::{is_http_untrusted, resolve_http_caller};
use crate::blobs::{
    extract_blob_store_id, list_recent_blobs_for_owner, recent_blob_item_json,
    store_blob_bytes_as, stored_attachment_json, DEFAULT_RECENT_BLOBS_LIMIT,
    MAX_RECENT_BLOBS_LIMIT,
};
use crate::multistore::extract_store_id_param;
use crate::server::{blocking, hdr, json_ok, ApiErr, AppState};
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use impromptu_core::plugin::is_valid_plugin_ident;
use impromptu_store::Caller;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

pub(crate) use crate::attachments::AttachmentSourceDescriptor;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachRequestBody {
    #[serde(alias = "itemId")]
    item_id: String,
    #[serde(default, alias = "storeId")]
    store_id: Option<String>,
}

fn status_for_code(code: AttachmentErrorCode) -> StatusCode {
    match code {
        AttachmentErrorCode::InvalidRequest => StatusCode::BAD_REQUEST,
        AttachmentErrorCode::Forbidden => StatusCode::FORBIDDEN,
        AttachmentErrorCode::NotFound | AttachmentErrorCode::Disabled => StatusCode::NOT_FOUND,
        AttachmentErrorCode::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        AttachmentErrorCode::UnsupportedMediaType => StatusCode::UNSUPPORTED_MEDIA_TYPE,
        AttachmentErrorCode::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn error_response(code: AttachmentErrorCode, reason: Option<&str>, message: &str) -> Response {
    let mut body = json!({ "ok": false, "code": code, "error": message });
    if let Some(r) = reason.filter(|r| !r.trim().is_empty()) {
        body["reason"] = Value::String(r.trim().to_string());
    }
    json_ok(status_for_code(code), body)
}

fn attachment_error_response(err: AttachmentError) -> Response {
    error_response(err.code, err.reason.as_deref(), &err.message)
}

fn parse_limit_param(raw: Option<&str>, max: usize) -> Result<Option<usize>, AttachmentError> {
    let Some(raw) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    match raw.parse::<usize>() {
        Ok(n) if n >= 1 => Ok(Some(n.min(max))),
        _ => Err(AttachmentError::new(
            AttachmentErrorCode::InvalidRequest,
            "invalid_limit",
            "Query parameter 'limit' must be a positive integer.",
        )),
    }
}

async fn load_enabled_sources(s: &AppState) -> Result<Vec<AttachmentSourceDescriptor>, ApiErr> {
    let active = s.active.borrow().clone();
    let cfg_path = s.cfg.config_path.clone();
    let plugin_roots = s.cfg.plugin_roots.clone();
    let builtin_roots = s.cfg.builtin_plugin_roots.clone();
    let embedded_packs = s.cfg.embedded_plugin_assets.clone();
    blocking(move || {
        discover_attachment_sources(
            &active.store,
            cfg_path.as_deref(),
            &plugin_roots,
            &builtin_roots,
            &embedded_packs,
        )
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))
    })
    .await
}

async fn resolve_enabled_source(
    s: &AppState,
    plugin: &str,
    source_id: &str,
) -> Result<AttachmentSourceDescriptor, Box<Response>> {
    if !is_valid_plugin_ident(plugin) || !is_valid_source_ident(source_id) {
        return Err(Box::new(error_response(
            AttachmentErrorCode::InvalidRequest,
            Some("invalid_source"),
            "Invalid attachment source identifier.",
        )));
    }
    let sources = load_enabled_sources(s).await.map_err(|e| {
        Box::new(error_response(AttachmentErrorCode::Unavailable, Some("discovery_failed"), &e.1))
    })?;
    sources.into_iter().find(|src| src.plugin == plugin && src.id == source_id).ok_or_else(|| {
        Box::new(error_response(
            AttachmentErrorCode::NotFound,
            Some("source_unavailable"),
            &format!("Attachment source '{plugin}:{source_id}' is not enabled or does not exist."),
        ))
    })
}

async fn persist_attachment_response(
    s: &AppState,
    store_id: Option<&str>,
    caller: Caller,
    source_key: &str,
    att: DecodedAttachment,
) -> Result<Response, ApiErr> {
    let source_key = source_key.to_string();
    let base_path = s.cfg.base_path.clone();
    run_json_for_store(s, store_id, move |_, target| {
        let (blob, created) = store_blob_bytes_as(
            &target.store,
            &caller,
            Some(&att.mime_type),
            Some(&att.filename),
            &att.data,
        )?;
        let status = if created { StatusCode::CREATED } else { StatusCode::OK };
        let out =
            stored_attachment_json(&target.store_id, &blob, &base_path, &source_key, att.path);
        Ok((status, out))
    })
    .await
}

/// `GET`/`HEAD /api/attachments/recent` — lists the authenticated caller's newest disk-backed,
/// non-sensitive attachment blobs in the target store with a viewer/store-scoped weak `ETag`
/// (`Cache-Control: private, no-cache`, `If-None-Match` -> `304`).
pub(crate) async fn handle_get_recent_attachments(
    State(s): State<AppState>,
    method: axum::http::Method,
    auth: Option<axum::Extension<crate::auth::AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
    hdrs: HeaderMap,
) -> Result<Response, ApiErr> {
    if is_http_untrusted(&hdrs) {
        return Ok(error_response(
            AttachmentErrorCode::Forbidden,
            Some("untrusted_provenance"),
            "Untrusted provenance cannot list recent attachments.",
        ));
    }
    let caller = resolve_http_caller(&hdrs)?;
    let limit = match parse_limit_param(q.get("limit").map(String::as_str), MAX_RECENT_BLOBS_LIMIT)
    {
        Ok(n) => n.unwrap_or(DEFAULT_RECENT_BLOBS_LIMIT),
        Err(err) => return Ok(attachment_error_response(err)),
    };
    let sid = extract_blob_store_id(&q)?;
    let owner = caller.principal;
    let own_s = owner.clone();
    crate::rev_table::serve_attachments_cached(
        &s, (&method, &hdrs, auth.as_ref().map(|e| &e.0)), (sid.as_deref(), limit, &own_s), move |cfg, target| {
            let blobs = list_recent_blobs_for_owner(&target.store, &owner, limit)
                .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            let items: Vec<_> =
                blobs.iter().map(|b| recent_blob_item_json(b, &cfg.base_path)).collect();
            Ok((StatusCode::OK, json!({ "ok": true, "store_id": target.store_id, "items": items })))
        },
    )
    .await
}

/// `GET /api/attachments/sources` — lists all currently enabled plugin attachment sources.
pub(crate) async fn handle_get_attachment_sources(
    State(s): State<AppState>,
) -> Result<Response, ApiErr> {
    let sources = load_enabled_sources(&s).await?;
    Ok(json_ok(StatusCode::OK, json!({ "ok": true, "sources": sources })))
}

/// `GET /api/attachments/sources/{plugin}/{id}/items` — browses or searches a registered source.
pub(crate) async fn handle_get_attachment_source_items(
    State(s): State<AppState>,
    AxumPath((plugin, source_id)): AxumPath<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let source = match resolve_enabled_source(&s, &plugin, &source_id).await {
        Ok(src) => src,
        Err(resp) => return Ok(*resp),
    };
    if !source.browse {
        return Ok(error_response(
            AttachmentErrorCode::InvalidRequest,
            Some("browse_unsupported"),
            &format!("Attachment source '{}' does not support browsing.", source.key),
        ));
    }
    let limit = match parse_limit_param(q.get("limit").map(String::as_str), MAX_LIST_LIMIT) {
        Ok(n) => n,
        Err(err) => return Ok(attachment_error_response(err)),
    };
    let path = q.get("path").cloned();
    let query = q.get("q").or_else(|| q.get("query")).cloned();
    match list_source_items(&s.plugin_host, &source, path, query, limit).await {
        Ok(body) => Ok(json_ok(StatusCode::OK, body)),
        Err(err) => Ok(attachment_error_response(err)),
    }
}

/// `POST /api/attachments/sources/{plugin}/{id}/attach` — reads an item via `attachments/read` and
/// stores the validated bytes as a content-addressed Store blob.
pub(crate) async fn handle_post_attachment_source_attach(
    State(s): State<AppState>,
    AxumPath((plugin, source_id)): AxumPath<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
    hdrs: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&hdrs)?;
    let source = match resolve_enabled_source(&s, &plugin, &source_id).await {
        Ok(src) => src,
        Err(resp) => return Ok(*resp),
    };
    if !source.browse {
        return Ok(error_response(
            AttachmentErrorCode::InvalidRequest,
            Some("browse_unsupported"),
            &format!("Attachment source '{}' does not support attaching items by ID.", source.key),
        ));
    }
    let body: AttachRequestBody = match serde_json::from_slice(&bytes) {
        Ok(b) => b,
        Err(err) => {
            return Ok(error_response(
                AttachmentErrorCode::InvalidRequest,
                Some("invalid_body"),
                &format!("Invalid attach request JSON: {err}"),
            ));
        }
    };
    if body.item_id.trim().is_empty() {
        return Ok(error_response(
            AttachmentErrorCode::InvalidRequest,
            Some("invalid_item_id"),
            "Field 'item_id' must not be empty.",
        ));
    }
    let body_store = body.store_id.as_deref().map(|v| json!({ "store_id": v }));
    let sid = extract_store_id_param(&q, body_store.as_ref())?;
    let att = match read_source_attachment(&s.plugin_host, &source, body.item_id).await {
        Ok(a) => a,
        Err(err) => return Ok(attachment_error_response(err)),
    };
    persist_attachment_response(&s, sid.as_deref(), caller, &source.key, att).await
}

/// `POST /api/attachments/sources/{plugin}/{id}/upload?filename=...` — validates a local device
/// upload through the plugin's `attachments/upload` RPC and stores it as a Store blob.
pub(crate) async fn handle_post_attachment_source_upload(
    State(s): State<AppState>,
    AxumPath((plugin, source_id)): AxumPath<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
    hdrs: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&hdrs)?;
    let source = match resolve_enabled_source(&s, &plugin, &source_id).await {
        Ok(src) => src,
        Err(resp) => return Ok(*resp),
    };
    if !source.upload {
        return Ok(error_response(
            AttachmentErrorCode::InvalidRequest,
            Some("upload_unsupported"),
            &format!("Attachment source '{}' does not support file uploads.", source.key),
        ));
    }
    let Some(filename) = q.get("filename").map(|v| v.trim()).filter(|v| !v.is_empty()) else {
        return Ok(error_response(
            AttachmentErrorCode::InvalidRequest,
            Some("missing_filename"),
            "Query parameter 'filename' is required.",
        ));
    };
    let cap = match validate_upload_bytes(&source, filename, &bytes) {
        Ok(c) => c,
        Err(err) => return Ok(attachment_error_response(err)),
    };
    let sid = extract_store_id_param(&q, None)?;
    let mime_type = hdr(&hdrs, "content-type").map(str::to_string);
    let uploaded =
        upload_source_attachment(&s.plugin_host, &source, filename, mime_type, &bytes, cap).await;
    let att = match uploaded {
        Ok(a) => a,
        Err(err) => return Ok(attachment_error_response(err)),
    };
    persist_attachment_response(&s, sid.as_deref(), caller, &source.key, att).await
}
