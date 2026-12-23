//! Thin HTTP handlers for Store-backed attachment blob upload (`POST /api/blobs`) and serving
//! (`GET`/`HEAD /api/blobs/{id}`). Non-HTTP blob policy, persistence, and recent-blob listing live
//! in [`crate::blobs`] over [`impromptu_services::blobs`].

use crate::api::run_json_for_store;
use crate::auth::resolve_http_caller;
use crate::blobs::{blob_meta_json, store_blob_bytes_as, BlobStoreError};
use crate::multistore::{extract_store_id_param, resolve_target_store};
use crate::server::{blocking, hdr, ApiErr, AppState};
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use impromptu_services::blobs::{
    get_blob_from_store, get_blob_meta_from_store, is_safe_inline_image, sanitize_filename,
    validate_blob_id as validate_blob_id_str, StoredBlobMeta,
};
use std::collections::HashMap;

pub(crate) use crate::blobs::MAX_BLOB_BYTES;

/// Outer Axum body limit for `POST /api/blobs` so slightly-oversize uploads receive a typed JSON 413.
pub(crate) const MAX_BLOB_BODY_LIMIT: usize = MAX_BLOB_BYTES + 2 * 1024 * 1024;
pub(crate) const MAX_RPC_ATTACHMENT_BODY_LIMIT: usize = 4 * 1024 * 1024;

impl From<BlobStoreError> for ApiErr {
    fn from(err: BlobStoreError) -> Self {
        match err {
            BlobStoreError::Invalid(msg) => ApiErr::bad(msg),
            BlobStoreError::Internal(msg) => ApiErr(StatusCode::INTERNAL_SERVER_ERROR, msg),
        }
    }
}

pub(crate) fn validate_blob_id(raw: &str) -> Result<String, ApiErr> {
    validate_blob_id_str(raw).map_err(ApiErr::bad)
}

fn build_blob_response(
    meta: &StoredBlobMeta,
    body: Body,
    content_len: i64,
) -> Result<Response, ApiErr> {
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "private, max-age=31536000, immutable")
        .header(header::CONTENT_LENGTH, content_len.max(0).to_string());
    if is_safe_inline_image(&meta.mime_type) {
        builder = builder.header(header::CONTENT_TYPE, meta.mime_type.as_str());
    } else {
        let disp = format!("attachment; filename=\"{}\"", sanitize_filename(Some(&meta.filename)));
        builder = builder
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_DISPOSITION, disp)
            .header(header::CONTENT_SECURITY_POLICY, "sandbox");
    }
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
    let sid = extract_store_id_param(&q, None)?;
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

async fn load_blob<T: Send + 'static>(
    s: &AppState,
    raw_id: &str,
    q: &HashMap<String, String>,
    fetch: fn(&impromptu_store::Store, &str) -> Result<Option<T>, String>,
) -> Result<T, ApiErr> {
    let id = validate_blob_id(raw_id)?;
    let sid = extract_store_id_param(q, None)?;
    let target = resolve_target_store(s, sid.as_deref())?;
    blocking(move || {
        fetch(&target.store, &id)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .ok_or_else(|| ApiErr::not_found(format!("blob '{id}' not found")))
    })
    .await
}

pub(crate) async fn handle_head_blob(
    State(s): State<AppState>,
    Path(raw_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let meta = load_blob(&s, &raw_id, &q, get_blob_meta_from_store).await?;
    build_blob_response(&meta, Body::empty(), meta.size_bytes)
}

pub(crate) async fn handle_get_blob(
    State(s): State<AppState>,
    Path(raw_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let blob = load_blob(&s, &raw_id, &q, get_blob_from_store).await?;
    let len = i64::try_from(blob.data.len()).unwrap_or(blob.meta.size_bytes);
    build_blob_response(&blob.meta, Body::from(blob.data), len)
}
