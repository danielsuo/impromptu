//! Thin HTTP handlers for Store-backed attachment blob upload (`POST /api/blobs`) and serving
//! (`GET`/`HEAD /api/blobs/{id}`). Non-HTTP blob policy, persistence, thumbnails, and recent-blob
//! listing live in [`crate::blobs`] over [`impromptu_services::blobs`].

use crate::api::run_json_for_store;
use crate::asset_pack::IMMUTABLE_PRIVATE_CC;
use crate::auth::resolve_http_caller;
use crate::blobs::{
    blob_meta_json, extract_blob_store_id, parse_blob_thumb_tier, store_blob_bytes_as,
    BlobStoreError,
};
use crate::multistore::resolve_target_store;
use crate::server::{hdr, if_none_match_weak, ApiErr, AppState};
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use impromptu_services::blobs::{
    fetch_blob_view, is_safe_inline_image, sanitize_filename,
    validate_blob_id as validate_blob_id_str, BlobView,
};
use std::collections::HashMap;

pub(crate) use crate::blobs::MAX_BLOB_BYTES;

/// Outer Axum body limit for `POST /api/blobs` so slightly-oversize uploads receive a typed JSON 413.
pub(crate) const MAX_BLOB_BODY_LIMIT: usize = MAX_BLOB_BYTES + 2 * 1024 * 1024;
pub(crate) const MAX_RPC_ATTACHMENT_BODY_LIMIT: usize = 4 * 1024 * 1024;

pub(crate) fn validate_blob_id(raw: &str) -> Result<String, ApiErr> {
    validate_blob_id_str(raw).map_err(ApiErr::bad)
}

fn build_blob_response(view: BlobView) -> Result<Response, ApiErr> {
    let status = if view.not_modified { StatusCode::NOT_MODIFIED } else { StatusCode::OK };
    let mut builder = Response::builder()
        .status(status)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, IMMUTABLE_PRIVATE_CC)
        .header(header::ETAG, view.etag.as_str());
    let inline = is_safe_inline_image(&view.mime_type);
    if !view.not_modified {
        let ct = if inline { view.mime_type.as_str() } else { "application/octet-stream" };
        builder = builder
            .header(header::CONTENT_LENGTH, view.content_len.max(0).to_string())
            .header(header::CONTENT_TYPE, ct);
    }
    if !inline {
        let disp = format!("attachment; filename=\"{}\"", sanitize_filename(Some(&view.filename)));
        builder = builder
            .header(header::CONTENT_DISPOSITION, disp)
            .header(header::CONTENT_SECURITY_POLICY, "sandbox");
    }
    let body = view.data.map_or_else(Body::empty, |b| Body::from(Bytes::from_owner(b)));
    builder.body(body).map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

pub(crate) async fn handle_post_blob(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    hdrs: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    let caller = resolve_http_caller(&hdrs)?;
    if bytes.is_empty() {
        return Err(ApiErr::bad("attachment body must not be empty"));
    }
    if bytes.len() > MAX_BLOB_BYTES {
        return Err(ApiErr(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("attachment exceeds {} MiB limit", MAX_BLOB_BYTES / (1024 * 1024)),
        ));
    }
    let sid = extract_blob_store_id(&q)?;
    let mime_type = hdr(&hdrs, "content-type").map(str::to_string);
    let filename = q.get("filename").cloned();
    let base_path = s.cfg.base_path.clone();

    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let (blob, created) = store_blob_bytes_as(
            &target.store,
            &caller,
            mime_type.as_deref(),
            filename.as_deref(),
            &bytes,
        )?;
        let status = if created { StatusCode::CREATED } else { StatusCode::OK };
        Ok((status, blob_meta_json(&target.store_id, &blob, &base_path)))
    })
    .await
}

async fn serve_blob(
    s: &AppState,
    raw_id: &str,
    q: &HashMap<String, String>,
    hdrs: HeaderMap,
    include_body: bool,
) -> Result<Response, ApiErr> {
    let id = validate_blob_id(raw_id)?;
    let tier = parse_blob_thumb_tier(q)?;
    let sid = extract_blob_store_id(q)?;
    let target = resolve_target_store(s, sid.as_deref())?;
    let view = fetch_blob_view(target.store, id, tier, include_body, move |etag| {
        if_none_match_weak(&hdrs, etag)
    })
    .await
    .map_err(BlobStoreError::from)?;
    build_blob_response(view)
}

pub(crate) async fn handle_head_blob(
    State(s): State<AppState>,
    Path(raw_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    hdrs: HeaderMap,
) -> Result<Response, ApiErr> {
    serve_blob(&s, &raw_id, &q, hdrs, false).await
}

pub(crate) async fn handle_get_blob(
    State(s): State<AppState>,
    Path(raw_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    hdrs: HeaderMap,
) -> Result<Response, ApiErr> {
    serve_blob(&s, &raw_id, &q, hdrs, true).await
}
