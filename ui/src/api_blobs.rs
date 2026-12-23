//! Store-backed attachment blob upload (`POST /api/blobs`) and serving (`GET /api/blobs/{id}`).
//! Delegates content-addressed disk persistence (`<state_dir>/blobs/<sha256>`) and `blob_ref`
//! pointer nodes to [`impromptu_services::blobs`].

use crate::api::run_json_for_store;
use crate::multistore::{extract_store_id_param, resolve_target_store};
use crate::server::{blocking, hdr, ApiErr, AppState};
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use impromptu_services::blobs::{
    get_blob_from_store, is_safe_inline_image, put_blob_in_store, sanitize_filename,
    validate_blob_id as validate_blob_id_str, StoredBlobMeta, DEFAULT_MAX_BLOB_BYTES,
};
use impromptu_store::{human_caller, Store};
use serde_json::{json, Value};
use std::collections::HashMap;

pub(crate) const MAX_BLOB_BYTES: usize = DEFAULT_MAX_BLOB_BYTES;
pub(crate) const MAX_BLOB_BODY_LIMIT: usize = 4 * 1024 * 1024;
const MAX_FEEDBACK_BLOB_BYTES: usize = impromptu_feedback::MAX_FEEDBACK_IMAGE_BYTES;

pub(crate) fn validate_blob_id(raw: &str) -> Result<String, ApiErr> {
    validate_blob_id_str(raw).map_err(ApiErr::bad)
}

fn blob_meta_json(store_id: &str, blob: &StoredBlobMeta, base_path: &str) -> Value {
    json!({
        "ok": true,
        "store_id": store_id,
        "id": blob.id,
        "url": format!("{base_path}/api/blobs/{}", blob.id),
        "filename": blob.filename,
        "mime_type": blob.mime_type,
        "size_bytes": blob.size_bytes,
        "is_image": is_safe_inline_image(&blob.mime_type),
    })
}

pub(crate) fn store_blob_bytes(
    store: &Store,
    raw_mime_type: Option<&str>,
    raw_filename: Option<&str>,
    data: Vec<u8>,
) -> Result<(StoredBlobMeta, bool), ApiErr> {
    if data.is_empty() {
        return Err(ApiErr::bad("attachment body must not be empty"));
    }
    put_blob_in_store(
        store,
        &human_caller(),
        raw_mime_type,
        raw_filename,
        &data,
        MAX_FEEDBACK_BLOB_BYTES,
    )
    .map_err(|e| {
        if e.contains("must not be empty") || e.contains("exceeds") || e.contains("too large") {
            ApiErr::bad(e)
        } else {
            ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e)
        }
    })
}

pub(crate) async fn handle_post_blob(
    State(s): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    hdrs: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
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
    let data = bytes.to_vec();
    let base_path = s.cfg.base_path.clone();

    run_json_for_store(&s, sid.as_deref(), move |_, target| {
        let (blob, created) =
            store_blob_bytes(&target.store, mime_type.as_deref(), filename.as_deref(), data)?;
        let status = if created { StatusCode::CREATED } else { StatusCode::OK };
        Ok((status, blob_meta_json(&target.store_id, &blob, &base_path)))
    })
    .await
}

pub(crate) async fn handle_get_blob(
    State(s): State<AppState>,
    Path(raw_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let id = validate_blob_id(&raw_id)?;
    let sid = extract_store_id_param(&q, None)?;
    let target = resolve_target_store(&s, sid.as_deref())?;
    let blob = blocking(move || {
        get_blob_from_store(&target.store, &id)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .ok_or_else(|| ApiErr::not_found(format!("blob '{id}' not found")))
    })
    .await?;

    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "private, max-age=31536000, immutable");
    if is_safe_inline_image(&blob.meta.mime_type) {
        builder = builder.header(header::CONTENT_TYPE, blob.meta.mime_type.as_str());
    } else {
        let disp = format!(
            "attachment; filename=\"{}\"",
            sanitize_filename(Some(&blob.meta.filename))
        );
        builder = builder
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_DISPOSITION, disp)
            .header(header::CONTENT_SECURITY_POLICY, "sandbox");
    }
    builder
        .body(Body::from(blob.data))
        .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}
