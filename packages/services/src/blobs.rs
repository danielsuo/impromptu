//! Domain-owned content-addressed blob persistence (`<state_dir>/blobs/<sha256>`),
//! pointer `Node`s (`id = "blob:<sha256>"`, `tags = ["blob_ref"]`), strict path/MIME/size checks,
//! bounded raster image thumbnail generation with a store-scoped in-memory LRU cache,
//! and idempotent migration from legacy `ui_blobs` / `ui_blobs_b64` inline SQLite tables.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use image::codecs::gif::GifDecoder;
use image::codecs::jpeg::{JpegDecoder, JpegEncoder};
use image::codecs::png::PngDecoder;
use image::codecs::webp::{WebPDecoder, WebPEncoder};
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{DynamicImage, ExtendedColorType, ImageDecoder, ImageError, ImageFormat, Limits};
use impromptu_core::lock_or_recover;
use impromptu_core::state::{
    validate_store_relative_path, Caller, CommitError, CommitOp, Filter, Node, NodeQuery, OrderBy,
    Precondition, StoreBackend, StoreBackendExt, StoreRead, StoreReadResult, TableQuery,
    MAX_STORE_FILE_ACTION_BYTES,
};
use impromptu_core::store_table;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::{watch, Semaphore};

pub const BLOB_DIR_PREFIX: &str = "blobs";
pub const BLOB_REF_TAG: &str = "blob_ref";
pub const BLOB_NODE_PREFIX: &str = "blob:";
pub const DEFAULT_MAX_BLOB_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_BLOB_LIST_LIMIT: usize = 100;

/// Maximum allowed width or height (in pixels) for raster thumbnail decoding.
pub const MAX_THUMB_SOURCE_DIM: u32 = 8192;
/// Maximum allowed total pixel count (`width * height`) for raster thumbnail decoding.
pub const MAX_THUMB_SOURCE_PIXELS: u64 = 32_000_000;
/// Maximum decoded pixel-buffer allocation budget (128 MiB; fits 32 MP RGBA8, rejects 32 MP RGBA16).
pub const MAX_THUMB_DECODE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;
/// Separate cap for PNG line-buffer/ancillary chunks (`iCCP`/`zTXt`/`iTXt`) and WebP `EXIF` chunks.
const MAX_RASTER_AUX_ALLOC_BYTES: u64 = 8 * 1024 * 1024;
/// Default in-memory thumbnail cache byte budget (32 MiB).
pub const DEFAULT_THUMB_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;
/// Default in-memory thumbnail cache entry limit.
pub const DEFAULT_THUMB_CACHE_MAX_ENTRIES: usize = 512;
/// Default cap on concurrent blocking thumbnail decode/resize jobs.
pub const DEFAULT_THUMB_MAX_CONCURRENCY: usize = 4;
/// Default cap on distinct active/queued single-flight thumbnail jobs.
pub const DEFAULT_THUMB_MAX_IN_FLIGHT: usize = 64;
/// Canonical default thumbnail tier used by `?thumb=1` and `thumb_url` metadata.
pub const DEFAULT_THUMB_TIER: ThumbnailTier = ThumbnailTier::W640;
const THUMB_JPEG_QUALITY: u8 = 80;
const THUMB_ENTRY_OVERHEAD_BYTES: usize = 256;

store_table! {
    /// Legacy inline binary attachment table (`ui_blobs`), retained read-only for migration and
    /// unmigrated-store fallback (never written or auto-created).
    pub struct LegacyUiBlob {
        table: "ui_blobs",
        pk: id,
        versioned: false,
        columns: {
            id: Text,
            mime_type: Text,
            filename: Text,
            data: Blob,
            size_bytes: Int,
            created_ms: Int,
        },
    }
}

store_table! {
    /// Legacy inline base64 attachment table (`ui_blobs_b64`), retained read-only for migration
    /// and unmigrated-store fallback (never written or auto-created).
    pub struct LegacyUiBlobB64 {
        table: "ui_blobs_b64",
        pk: id,
        versioned: false,
        columns: {
            id: Text,
            mime_type: Text,
            filename: Text,
            data_b64: Text,
            size_bytes: Int,
            created_ms: Int,
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredBlobMeta {
    pub id: String,
    pub path: String,
    pub mime_type: String,
    pub filename: String,
    pub size_bytes: i64,
    pub created_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredBlob {
    pub meta: StoredBlobMeta,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobMigrationReport {
    pub migrated_b64: usize,
    pub migrated_bin: usize,
    pub skipped_existing: usize,
    pub skipped_corrupt: usize,
    pub deleted_legacy_rows: usize,
    pub bytes_exported: u64,
}

pub fn blob_node_id(sha256: &str) -> String {
    format!("{BLOB_NODE_PREFIX}{sha256}")
}

pub fn blob_rel_path(sha256: &str) -> String {
    format!("{BLOB_DIR_PREFIX}/{sha256}")
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn is_valid_64_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn validate_blob_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if is_valid_64_hex(trimmed) {
        Ok(trimmed.to_string())
    } else {
        Err(format!("invalid blob id '{raw}'"))
    }
}

/// Validates that a pointer `path` inside a `blob_ref` node resolves strictly to
/// `blobs/<sha256>` with zero traversal, symlink-like, or cross-directory escape.
pub fn validate_blob_rel_path(raw_path: &str, sha256: &str) -> Result<String, String> {
    let id = validate_blob_id(sha256)?;
    let rel = validate_store_relative_path(raw_path)?;
    let expected = blob_rel_path(&id);
    if rel != expected {
        return Err(format!(
            "blob pointer path mismatch for '{id}': expected '{expected}', got '{rel}'"
        ));
    }
    Ok(rel)
}

pub fn sanitize_filename(raw: Option<&str>) -> String {
    let base = raw
        .unwrap_or("")
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("");
    let clean: String = base
        .chars()
        .filter(|&c| !c.is_control() && c != '"' && c != ';' && c != '\'' && c != '/' && c != '\\')
        .take(120)
        .collect();
    if clean.is_empty() {
        "attachment".into()
    } else {
        clean
    }
}

pub fn normalize_mime(raw: Option<&str>) -> String {
    let base = raw
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let valid = base.split_once('/').is_some_and(|(t, s)| {
        !t.is_empty()
            && !s.is_empty()
            && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'+'))
    });
    if valid {
        base
    } else {
        "application/octet-stream".into()
    }
}

pub fn is_safe_inline_image(mime: &str) -> bool {
    matches!(mime, "image/png" | "image/jpeg" | "image/gif" | "image/webp")
}

fn pointer_meta_from_node(node: &Node, expected_id: &str) -> Result<StoredBlobMeta, String> {
    let b = &node.body;
    let id = b
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(expected_id);
    if id != expected_id {
        return Err(format!("blob_ref node '{}' has mismatched id '{id}'", node.id));
    }
    let raw_path = b
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("blob_ref node '{}' missing path", node.id))?;
    let path = validate_blob_rel_path(raw_path, expected_id)?;
    let mime_type = normalize_mime(b.get("mime_type").and_then(Value::as_str));
    let filename = sanitize_filename(b.get("filename").and_then(Value::as_str));
    let size_bytes = b
        .get("size_bytes")
        .and_then(Value::as_i64)
        .filter(|&n| n > 0)
        .ok_or_else(|| format!("blob_ref node '{}' has invalid size_bytes", node.id))?;
    let created_ms = b
        .get("created_ms")
        .and_then(Value::as_i64)
        .unwrap_or(node.updated_at);
    let (width, height) = if is_safe_inline_image(&mime_type) {
        let w = b.get("width").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok());
        let h = b.get("height").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok());
        match (w, h) {
            (Some(w), Some(h)) if validate_raster_dimensions(w, h).is_ok() => (Some(w), Some(h)),
            _ => (None, None),
        }
    } else {
        (None, None)
    };
    Ok(StoredBlobMeta {
        id: expected_id.to_string(),
        path,
        mime_type,
        filename,
        size_bytes,
        created_ms,
        width,
        height,
    })
}

fn pointer_body(meta: &StoredBlobMeta) -> Value {
    let mut body = json!({
        "id": meta.id,
        "path": meta.path,
        "mime_type": meta.mime_type,
        "filename": meta.filename,
        "size_bytes": meta.size_bytes,
        "created_ms": meta.created_ms,
    });
    if let (Some(w), Some(h)) = (meta.width, meta.height) {
        body["width"] = json!(w);
        body["height"] = json!(h);
    }
    body
}

fn upsert_blob_pointer_node(
    store: &dyn StoreBackend,
    caller: &Caller,
    meta: &StoredBlobMeta,
) -> Result<(StoredBlobMeta, bool), String> {
    let node_id = blob_node_id(&meta.id);
    let existing = store.node_get(&node_id)?;
    if let Some(ref cur) = existing {
        if !cur.deleted {
            let cur_meta = pointer_meta_from_node(cur, &meta.id)?;
            return Ok((cur_meta, false));
        }
    }
    let expected = existing.as_ref().map(|n| n.version).unwrap_or(0);
    let op = CommitOp::PutNode {
        id: Some(node_id.clone()),
        tags: vec![BLOB_REF_TAG.into()],
        owner: caller.principal.clone(),
        body: pointer_body(meta),
    };
    match store.commit_as(
        caller,
        &[Precondition::NodeVersion { id: node_id.clone(), expected }],
        &[op],
    ) {
        Ok(_) => Ok((meta.clone(), true)),
        Err(CommitError::PreconditionFailed(_)) => {
            if let Some(cur) = store.node_get(&node_id)?.filter(|n| !n.deleted) {
                let cur_meta = pointer_meta_from_node(&cur, &meta.id)?;
                return Ok((cur_meta, false));
            }
            Err(format!("CAS retry failed for blob pointer '{node_id}'"))
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Persists content-addressed bytes to `<state_dir>/blobs/<sha256>` via `store.file_write` and
/// records a lightweight `blob_ref` pointer `Node` (`blob:<sha256>`) in `Store` without creating
/// any `ui_blobs*` SQLite table.
pub fn put_blob_in_store(
    store: &dyn StoreBackend,
    caller: &Caller,
    raw_mime_type: Option<&str>,
    raw_filename: Option<&str>,
    data: &[u8],
    max_bytes: usize,
) -> Result<(StoredBlobMeta, bool), String> {
    if data.is_empty() {
        return Err("attachment body must not be empty".into());
    }
    if data.len() > max_bytes {
        return Err(format!("attachment exceeds {} bytes limit (got {})", max_bytes, data.len()));
    }
    let id = sha256_hex(data);
    let rel_path = blob_rel_path(&id);
    let node_id = blob_node_id(&id);
    let size_bytes = i64::try_from(data.len()).map_err(|_| "attachment too large".to_string())?;
    let mime_type = normalize_mime(raw_mime_type);
    let filename = sanitize_filename(raw_filename);

    if let Some(existing) = store.node_get(&node_id)?.filter(|n| !n.deleted) {
        let mut meta = pointer_meta_from_node(&existing, &id)?;
        if !store.file_exists(&rel_path)? {
            let _ = store.file_write(&rel_path, data, false)?;
        }
        if meta.width.is_none() || meta.height.is_none() {
            if let Some((w, h)) = probe_raster_dimensions(&meta.mime_type, data) {
                meta.width = Some(w);
                meta.height = Some(h);
            }
        }
        return Ok((meta, false));
    }

    let _ = store.file_write(&rel_path, data, false)?;
    let (width, height) = match probe_raster_dimensions(&mime_type, data) {
        Some((w, h)) => (Some(w), Some(h)),
        None => (None, None),
    };
    let meta = StoredBlobMeta {
        id,
        path: rel_path,
        mime_type,
        filename,
        size_bytes,
        created_ms: store.now_ms(),
        width,
        height,
    };
    upsert_blob_pointer_node(store, caller, &meta)
}

/// Reads a blob's metadata and verified bytes from `<state_dir>/blobs/<sha256>` via its
/// `blob:<sha256>` pointer node, falling back read-only (zero DDL) to legacy `ui_blobs_b64` /
/// `ui_blobs` rows on unmigrated stores.
pub fn get_blob_from_store(store: &dyn StoreBackend, raw_id: &str) -> Result<Option<StoredBlob>, String> {
    let id = validate_blob_id(raw_id)?;
    let node_id = blob_node_id(&id);
    if let Some(node) = store.node_get(&node_id)?.filter(|n| !n.deleted) {
        let meta = pointer_meta_from_node(&node, &id)?;
        if let Some(data) = store.file_read(&meta.path)? {
            let actual = sha256_hex(&data);
            if actual != id {
                return Err(format!("corrupt blob file '{}': sha256 mismatch (got {actual})", meta.path));
            }
            return Ok(Some(StoredBlob { meta, data }));
        }
    }

    if let Some(rec) = store.try_table_get::<LegacyUiBlobB64>(id.as_str())? {
        let data = B64
            .decode(rec.data_b64.trim().as_bytes())
            .map_err(|e| format!("invalid base64 in legacy ui_blobs_b64 '{id}': {e}"))?;
        let actual = sha256_hex(&data);
        if actual != id {
            return Err(format!("corrupt legacy ui_blobs_b64 '{id}': sha256 mismatch (got {actual})"));
        }
        return Ok(Some(StoredBlob {
            meta: StoredBlobMeta {
                id: rec.id,
                path: blob_rel_path(&id),
                mime_type: normalize_mime(Some(&rec.mime_type)),
                filename: sanitize_filename(Some(&rec.filename)),
                size_bytes: rec.size_bytes,
                created_ms: rec.created_ms,
                width: None,
                height: None,
            },
            data,
        }));
    }

    if let Some(rec) = store.try_table_get::<LegacyUiBlob>(id.as_str())? {
        let actual = sha256_hex(&rec.data);
        if actual != id {
            return Err(format!("corrupt legacy ui_blobs '{id}': sha256 mismatch (got {actual})"));
        }
        return Ok(Some(StoredBlob {
            meta: StoredBlobMeta {
                id: rec.id,
                path: blob_rel_path(&id),
                mime_type: normalize_mime(Some(&rec.mime_type)),
                filename: sanitize_filename(Some(&rec.filename)),
                size_bytes: rec.size_bytes,
                created_ms: rec.created_ms,
                width: None,
                height: None,
            },
            data: rec.data,
        }));
    }

    Ok(None)
}

fn get_legacy_blob_meta(store: &dyn StoreBackend, id: &str) -> Result<Option<StoredBlobMeta>, String> {
    if let Some(rec) = store.try_table_get::<LegacyUiBlobB64>(id)? {
        return Ok(Some(StoredBlobMeta {
            id: rec.id,
            path: blob_rel_path(id),
            mime_type: normalize_mime(Some(&rec.mime_type)),
            filename: sanitize_filename(Some(&rec.filename)),
            size_bytes: rec.size_bytes,
            created_ms: rec.created_ms,
            width: None,
            height: None,
        }));
    }
    if let Some(rec) = store.try_table_get::<LegacyUiBlob>(id)? {
        return Ok(Some(StoredBlobMeta {
            id: rec.id,
            path: blob_rel_path(id),
            mime_type: normalize_mime(Some(&rec.mime_type)),
            filename: sanitize_filename(Some(&rec.filename)),
            size_bytes: rec.size_bytes,
            created_ms: rec.created_ms,
            width: None,
            height: None,
        }));
    }
    Ok(None)
}

/// Validates an already-fetched canonical `blob:<sha256>` pointer node and verifies its backing
/// file without issuing a redundant `node_get` or loading blob payload bytes into memory.
pub fn get_blob_meta_from_node(
    store: &dyn StoreBackend,
    node: &Node,
) -> Result<Option<StoredBlobMeta>, String> {
    let raw_id = node
        .id
        .strip_prefix(BLOB_NODE_PREFIX)
        .ok_or_else(|| format!("non-canonical blob_ref node id '{}'", node.id))?;
    let id = validate_blob_id(raw_id)?;
    if raw_id != id {
        return Err(format!("non-canonical blob_ref node id '{}'", node.id));
    }
    if !node.deleted {
        let meta = pointer_meta_from_node(node, &id)?;
        if store.file_exists(&meta.path)? {
            return Ok(Some(meta));
        }
    }
    get_legacy_blob_meta(store, &id)
}

/// Checks metadata and file backing without loading blob payload bytes into memory.
pub fn get_blob_meta_from_store(
    store: &dyn StoreBackend,
    raw_id: &str,
) -> Result<Option<StoredBlobMeta>, String> {
    let id = validate_blob_id(raw_id)?;
    let node_id = blob_node_id(&id);
    if let Some(node) = store.node_get(&node_id)? {
        return get_blob_meta_from_node(store, &node);
    }
    get_legacy_blob_meta(store, &id)
}

/// Fetches the store's thumbnail isolation scope and `blob_ref` pointer node in a single
/// `StoreRead::Snapshot` round-trip, then verifies backing-file existence.
fn get_blob_meta_and_scope(
    store: &dyn StoreBackend,
    id: &str,
) -> Result<(String, Option<StoredBlobMeta>), String> {
    let snap = store.read_snapshot(vec![StoreRead::Node { id: blob_node_id(id) }])?;
    let scope = scope_from_uid_or_store(store, &snap.store_uid);
    let node = match snap.results.into_iter().next() {
        Some(StoreReadResult::Node(node)) => node,
        other => return Err(format!("unexpected snapshot result for blob '{id}': {other:?}")),
    };
    if let Some(node) = node.filter(|n| !n.deleted) {
        let meta = pointer_meta_from_node(&node, id)?;
        if store.file_exists(&meta.path)? {
            return Ok((scope, Some(meta)));
        }
    }
    Ok((scope, get_legacy_blob_meta(store, id)?))
}

pub fn blob_exists_in_store(store: &dyn StoreBackend, raw_id: &str) -> Result<bool, String> {
    Ok(get_blob_meta_from_store(store, raw_id)?.is_some())
}

pub fn lookup_blob_mime_in_store(store: &dyn StoreBackend, raw_id: &str) -> Result<Option<String>, String> {
    Ok(get_blob_meta_from_store(store, raw_id)?.map(|m| m.mime_type))
}

pub fn list_blob_ids_in_store(store: &dyn StoreBackend, limit: usize) -> Result<Vec<String>, String> {
    let lim = limit.clamp(1, MAX_BLOB_LIST_LIMIT);
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    let mut nodes = store.node_query(NodeQuery {
        tags: vec![BLOB_REF_TAG.into()],
        limit: Some(lim),
        ..Default::default()
    })?;
    nodes.sort_by(|a, b| {
        let ac = a.body.get("created_ms").and_then(Value::as_i64).unwrap_or(a.updated_at);
        let bc = b.body.get("created_ms").and_then(Value::as_i64).unwrap_or(b.updated_at);
        bc.cmp(&ac).then_with(|| a.id.cmp(&b.id))
    });
    for n in nodes {
        if n.deleted {
            continue;
        }
        let id = n
            .body
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| n.id.strip_prefix(BLOB_NODE_PREFIX))
            .unwrap_or("")
            .trim();
        if is_valid_64_hex(id) && seen.insert(id.to_string()) {
            ids.push(id.to_string());
            if ids.len() >= lim {
                return Ok(ids);
            }
        }
    }
    let rows_b64 = store.try_table_query::<LegacyUiBlobB64>(
        TableQuery::new().order_by(OrderBy::desc("created_ms")).limit(lim),
    )?;
    for r in rows_b64 {
        if is_valid_64_hex(&r.id) && seen.insert(r.id.clone()) {
            ids.push(r.id);
            if ids.len() >= lim {
                return Ok(ids);
            }
        }
    }
    let rows_bin = store.try_table_query::<LegacyUiBlob>(
        TableQuery::new().order_by(OrderBy::desc("created_ms")).limit(lim),
    )?;
    for r in rows_bin {
        if is_valid_64_hex(&r.id) && seen.insert(r.id.clone()) {
            ids.push(r.id);
            if ids.len() >= lim {
                break;
            }
        }
    }
    Ok(ids)
}

pub fn delete_blob_in_store(store: &dyn StoreBackend, caller: &Caller, raw_id: &str) -> Result<bool, String> {
    let id = validate_blob_id(raw_id)?;
    let mut removed = false;
    let node_id = blob_node_id(&id);
    if store.node_get(&node_id)?.is_some_and(|n| !n.deleted) {
        let _ = store.node_delete(caller, &node_id, None)?;
        removed = true;
    }
    let file_res = store.file_delete(&blob_rel_path(&id));
    let scope = store_thumbnail_scope(store);
    global_thumbnail_cache().purge_blob(&scope, &id);
    if file_res? {
        removed = true;
    }
    Ok(removed)
}

fn is_file_action_unsupported(err: &str) -> bool {
    err.contains("file_action is not supported") || err.contains("not supported by this backend")
}

/// Idempotently exports legacy `ui_blobs_b64` and `ui_blobs` rows to `<state_dir>/blobs/<sha256>`,
/// creates `blob:<sha256>` pointer nodes, and deletes the legacy inline rows only after verified
/// file + pointer persistence succeeds. Zero DDL is executed if legacy tables are absent.
/// Returns cleanly when `file_action` is unsupported (e.g. remote multi-writer stores) or when individual
/// legacy rows are corrupt (leaving corrupt rows untouched and advancing via an `id` cursor).
pub fn migrate_legacy_blobs_to_files(
    store: &dyn StoreBackend,
    caller: &Caller,
) -> Result<BlobMigrationReport, String> {
    let mut report = BlobMigrationReport::default();

    enum ExportRowResult {
        Exported(bool),
        Unsupported,
        Corrupt,
    }

    let export_row = |id_raw: &str,
                      mime_raw: &str,
                      filename_raw: &str,
                      bytes: Vec<u8>,
                      created_ms: i64|
     -> Result<ExportRowResult, String> {
        let Ok(id) = validate_blob_id(id_raw) else {
            return Ok(ExportRowResult::Corrupt);
        };
        if bytes.is_empty() {
            return Ok(ExportRowResult::Corrupt);
        }
        let actual = sha256_hex(&bytes);
        if actual != id {
            return Ok(ExportRowResult::Corrupt);
        }
        let rel_path = blob_rel_path(&id);
        match store.file_write(&rel_path, &bytes, false) {
            Ok(_) => {}
            Err(e) if is_file_action_unsupported(&e) => return Ok(ExportRowResult::Unsupported),
            Err(e) => return Err(e),
        }
        let actual_len = i64::try_from(bytes.len()).map_err(|_| "blob too large".to_string())?;
        let mime_type = normalize_mime(Some(mime_raw));
        let (width, height) = match probe_raster_dimensions(&mime_type, &bytes) {
            Some((w, h)) => (Some(w), Some(h)),
            None => (None, None),
        };
        let meta = StoredBlobMeta {
            id,
            path: rel_path,
            mime_type,
            filename: sanitize_filename(Some(filename_raw)),
            size_bytes: actual_len,
            created_ms,
            width,
            height,
        };
        let (_, created_ptr) = upsert_blob_pointer_node(store, caller, &meta)?;
        Ok(ExportRowResult::Exported(created_ptr))
    };

    // Migrate `ui_blobs_b64` in bounded cursor pages so corrupt rows never stall valid ones.
    let mut after_b64: Option<String> = None;
    loop {
        let mut q = TableQuery::new().order_by(OrderBy::asc("id")).limit(200);
        if let Some(ref cur) = after_b64 {
            q = q.filter(Filter::gt("id", cur.as_str()));
        }
        let rows = store.try_table_query::<LegacyUiBlobB64>(q)?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            after_b64 = Some(row.id.clone());
            let Ok(bytes) = B64.decode(row.data_b64.trim().as_bytes()) else {
                report.skipped_corrupt += 1;
                continue;
            };
            let byte_len = u64::try_from(bytes.len()).unwrap_or(0);
            match export_row(&row.id, &row.mime_type, &row.filename, bytes, row.created_ms)? {
                ExportRowResult::Unsupported => return Ok(report),
                ExportRowResult::Corrupt => {
                    report.skipped_corrupt += 1;
                }
                ExportRowResult::Exported(created_ptr) => {
                    if store.table_delete::<LegacyUiBlobB64>(caller, row.id.as_str(), None, true)? {
                        report.deleted_legacy_rows += 1;
                    }
                    if created_ptr {
                        report.migrated_b64 += 1;
                        report.bytes_exported += byte_len;
                    } else {
                        report.skipped_existing += 1;
                    }
                }
            }
        }
    }

    // Migrate `ui_blobs` in bounded cursor pages.
    let mut after_bin: Option<String> = None;
    loop {
        let mut q = TableQuery::new().order_by(OrderBy::asc("id")).limit(200);
        if let Some(ref cur) = after_bin {
            q = q.filter(Filter::gt("id", cur.as_str()));
        }
        let rows = store.try_table_query::<LegacyUiBlob>(q)?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            after_bin = Some(row.id.clone());
            let byte_len = u64::try_from(row.data.len()).unwrap_or(0);
            match export_row(&row.id, &row.mime_type, &row.filename, row.data, row.created_ms)? {
                ExportRowResult::Unsupported => return Ok(report),
                ExportRowResult::Corrupt => {
                    report.skipped_corrupt += 1;
                }
                ExportRowResult::Exported(created_ptr) => {
                    if store.table_delete::<LegacyUiBlob>(caller, row.id.as_str(), None, true)? {
                        report.deleted_legacy_rows += 1;
                    }
                    if created_ptr {
                        report.migrated_bin += 1;
                        report.bytes_exported += byte_len;
                    } else {
                        report.skipped_existing += 1;
                    }
                }
            }
        }
    }

    Ok(report)
}

/// Canonical fixed thumbnail width tiers (pixels) preventing `?w=` cache-amplification DoS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ThumbnailTier {
    W320,
    W640,
}

impl ThumbnailTier {
    pub const ALL: [Self; 2] = [Self::W320, Self::W640];

    pub const fn width(self) -> u32 {
        match self {
            Self::W320 => 320,
            Self::W640 => 640,
        }
    }

    pub const fn from_requested_width(px: u32) -> Self {
        if px <= 320 {
            Self::W320
        } else {
            Self::W640
        }
    }
}

/// Formats a strong HTTP content `ETag` (`"<sha256>"`) from a lowercase hex digest.
pub fn blob_etag(sha256: &str) -> String {
    format!("\"{sha256}\"")
}

/// Parses optional `?w=<px>` and `?thumb=1|0|true|false` parameters into a canonical
/// [`ThumbnailTier`], clamping any positive integer width into `{320, 640}`.
pub fn parse_thumbnail_request(
    raw_w: Option<&str>,
    raw_thumb: Option<&str>,
) -> Result<Option<ThumbnailTier>, String> {
    let thumb_flag = match raw_thumb {
        None => None,
        Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "true" => Some(true),
            "0" | "false" => Some(false),
            _ => return Err(format!("invalid thumb parameter '{raw}' (expected 0, 1, true, or false)")),
        },
    };
    let w_tier = match raw_w {
        None => None,
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!("invalid width parameter '{raw}' (expected positive integer)"));
            }
            let digits = trimmed.trim_start_matches('0');
            if digits.is_empty() {
                return Err(format!("invalid width parameter '{raw}' (expected positive integer)"));
            }
            let px = digits.parse::<u32>().unwrap_or(u32::MAX);
            Some(ThumbnailTier::from_requested_width(px))
        }
    };
    match (w_tier, thumb_flag) {
        (Some(_), Some(false)) => Err("conflicting w and thumb=0 query parameters".into()),
        (Some(tier), _) => Ok(Some(tier)),
        (None, Some(true)) => Ok(Some(DEFAULT_THUMB_TIER)),
        (None, Some(false) | None) => Ok(None),
    }
}

/// Typed failure returned by bounded raster thumbnail generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThumbnailError {
    UnsupportedMime(String),
    LimitExceeded(String),
    Corrupt(String),
}

impl fmt::Display for ThumbnailError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedMime(m) | Self::LimitExceeded(m) | Self::Corrupt(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for ThumbnailError {}

/// Encoded content-addressed raster thumbnail payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedThumbnail {
    pub mime_type: &'static str,
    pub width: u32,
    pub height: u32,
    pub etag: String,
    pub data: Arc<[u8]>,
}

/// Result of attempting to downscale a validated raster image to a [`ThumbnailTier`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThumbnailOutcome {
    /// Original bytes should be served unchanged (already `<= tier` or re-encoding did not shrink).
    Original,
    /// Downscaled raster payload strictly smaller than the original bytes.
    Resized(GeneratedThumbnail),
}

/// Zero-copy owned or shared byte buffer returned by [`fetch_blob_view`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlobBytes {
    Owned(Vec<u8>),
    Shared(Arc<[u8]>),
}

impl AsRef<[u8]> for BlobBytes {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Owned(v) => v.as_slice(),
            Self::Shared(s) => s,
        }
    }
}

impl std::ops::Deref for BlobBytes {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.as_ref()
    }
}

/// Resolved blob or thumbnail response metadata and optional body for `GET`/`HEAD` serving.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobView {
    pub mime_type: String,
    pub filename: String,
    pub etag: String,
    pub content_len: i64,
    pub not_modified: bool,
    pub data: Option<BlobBytes>,
}

/// Typed error returned by [`ThumbnailCache::fetch_blob_view`] and [`fetch_blob_view`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlobViewError {
    Invalid(String),
    NotFound(String),
    Unprocessable(String),
    Busy(String),
    Internal(String),
}

fn raster_format_for_mime(mime: &str) -> Option<ImageFormat> {
    match mime {
        "image/png" => Some(ImageFormat::Png),
        "image/jpeg" => Some(ImageFormat::Jpeg),
        "image/gif" => Some(ImageFormat::Gif),
        "image/webp" => Some(ImageFormat::WebP),
        _ => None,
    }
}

fn matches_raster_magic(format: ImageFormat, data: &[u8]) -> bool {
    match format {
        ImageFormat::Png => data.starts_with(b"\x89PNG\r\n\x1a\n"),
        ImageFormat::Jpeg => data.starts_with(&[0xFF, 0xD8, 0xFF]),
        ImageFormat::Gif => data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a"),
        ImageFormat::WebP => data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP",
        _ => false,
    }
}

fn validate_raster_dimensions(width: u32, height: u32) -> Result<(), ThumbnailError> {
    if width == 0 || height == 0 {
        return Err(ThumbnailError::Corrupt("image dimensions must be non-zero".into()));
    }
    if width > MAX_THUMB_SOURCE_DIM || height > MAX_THUMB_SOURCE_DIM {
        return Err(ThumbnailError::LimitExceeded(format!(
            "image dimensions {width}x{height} exceed max {MAX_THUMB_SOURCE_DIM}px per side"
        )));
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_THUMB_SOURCE_PIXELS {
        return Err(ThumbnailError::LimitExceeded(format!(
            "image pixel count {pixels} exceeds max {MAX_THUMB_SOURCE_PIXELS}"
        )));
    }
    Ok(())
}

fn map_image_error(err: ImageError) -> ThumbnailError {
    match err {
        ImageError::Limits(e) => ThumbnailError::LimitExceeded(format!("image limit exceeded: {e}")),
        other => ThumbnailError::Corrupt(format!("invalid raster image: {other}")),
    }
}

fn make_limits(max_alloc: u64) -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_THUMB_SOURCE_DIM);
    limits.max_image_height = Some(MAX_THUMB_SOURCE_DIM);
    limits.max_alloc = Some(max_alloc);
    limits
}

fn orientation_swaps_axes(orientation: Orientation) -> bool {
    matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

struct OpenedRaster<'a> {
    format: ImageFormat,
    decoder: Box<dyn ImageDecoder + 'a>,
    disp_w: u32,
    disp_h: u32,
    orientation: Orientation,
    total_bytes: u64,
}

fn validate_webp_frame_dimensions(
    width: u32,
    height: u32,
    expected: Option<(u32, u32)>,
) -> Result<(), ThumbnailError> {
    validate_raster_dimensions(width, height)?;
    if let Some((exp_w, exp_h)) = expected {
        if width != exp_w || height != exp_h {
            return Err(ThumbnailError::Corrupt(
                "WebP frame dimensions do not match container".into(),
            ));
        }
    }
    Ok(())
}

fn precheck_vp8_keyframe(
    payload: &[u8],
    expected: Option<(u32, u32)>,
) -> Result<(), ThumbnailError> {
    if payload.len() < 10 || (payload[0] & 1) != 0 || payload[3..6] != [0x9d, 0x01, 0x2a] {
        return Ok(());
    }
    let w = u32::from(u16::from_le_bytes([payload[6], payload[7]]) & 0x3FFF);
    let h = u32::from(u16::from_le_bytes([payload[8], payload[9]]) & 0x3FFF);
    validate_webp_frame_dimensions(w, h, expected)
}

fn precheck_vp8l_header(
    payload: &[u8],
    expected: Option<(u32, u32)>,
) -> Result<(), ThumbnailError> {
    if payload.len() < 5 || payload[0] != 0x2f {
        return Ok(());
    }
    let hdr = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
    let w = (hdr & 0x3FFF) + 1;
    let h = ((hdr >> 14) & 0x3FFF) + 1;
    validate_webp_frame_dimensions(w, h, expected)
}

fn next_riff_chunk<'a>(
    buf: &'a [u8],
    pos: usize,
    err_msg: &'static str,
) -> Result<([u8; 4], &'a [u8], usize), ThumbnailError> {
    let hdr = &buf[pos..pos + 8];
    let fourcc = [hdr[0], hdr[1], hdr[2], hdr[3]];
    let size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    let rounded = size.saturating_add(size & 1);
    let start = pos + 8;
    let end = usize::try_from(size)
        .ok()
        .and_then(|n| start.checked_add(n))
        .filter(|&end| end <= buf.len())
        .ok_or_else(|| ThumbnailError::Corrupt(err_msg.into()))?;
    let next = usize::try_from(rounded)
        .ok()
        .and_then(|n| start.checked_add(n))
        .unwrap_or(buf.len());
    Ok((fourcc, &buf[start..end], next))
}

fn precheck_webp_anmf(
    payload: &[u8],
    canvas_w: u32,
    canvas_h: u32,
) -> Result<(), ThumbnailError> {
    if payload.len() < 24 {
        return Err(ThumbnailError::Corrupt("truncated WebP ANMF chunk".into()));
    }
    let frame_w = u32::from_le_bytes([payload[6], payload[7], payload[8], 0]) + 1;
    let frame_h = u32::from_le_bytes([payload[9], payload[10], payload[11], 0]) + 1;
    validate_raster_dimensions(frame_w, frame_h)?;
    if frame_w > canvas_w || frame_h > canvas_h {
        return Err(ThumbnailError::Corrupt(
            "WebP ANMF frame exceeds canvas dimensions".into(),
        ));
    }
    let mut pos = 16usize;
    let mut saw_alpha = false;
    while pos.saturating_add(8) <= payload.len() {
        let (fourcc, sub, next) = next_riff_chunk(payload, pos, "truncated WebP ANMF subchunk")?;
        match &fourcc {
            b"ALPH" if !saw_alpha && pos == 16 => saw_alpha = true,
            b"VP8 " => precheck_vp8_keyframe(sub, Some((frame_w, frame_h)))?,
            b"VP8L" if !saw_alpha => precheck_vp8l_header(sub, Some((frame_w, frame_h)))?,
            _ => return Err(ThumbnailError::Corrupt("unexpected WebP ANMF subchunk".into())),
        }
        pos = next;
    }
    Ok(())
}

fn precheck_webp_vp8x(data: &[u8]) -> Result<Orientation, ThumbnailError> {
    if data.len() < 30 {
        return Err(ThumbnailError::Corrupt("truncated WebP VP8X header".into()));
    }
    let canvas_w = u32::from_le_bytes([data[24], data[25], data[26], 0]) + 1;
    let canvas_h = u32::from_le_bytes([data[27], data[28], data[29], 0]) + 1;
    validate_raster_dimensions(canvas_w, canvas_h)?;

    let (_, vp8x_payload, mut pos) = next_riff_chunk(data, 12, "invalid WebP VP8X chunk size")?;
    if vp8x_payload.len() < 10 {
        return Err(ThumbnailError::Corrupt("invalid WebP VP8X chunk size".into()));
    }

    // Match image-webp's VP8X scan bound so every recorded chunk is verified in-bounds and
    // embedded VP8 keyframes are dimension-checked before Vp8Decoder allocates YUV planes.
    let riff_size = u64::from(u32::from_le_bytes([data[4], data[5], data[6], data[7]]));
    let max_pos = (pos as u64).saturating_add(riff_size.saturating_sub(12));
    let mut exif_orientation = None;
    while (pos as u64) < max_pos && pos.saturating_add(8) <= data.len() {
        let (fourcc, payload, next) = next_riff_chunk(data, pos, "truncated WebP RIFF chunk")?;
        match &fourcc {
            b"EXIF" => {
                let len = payload.len() as u64;
                if len > MAX_RASTER_AUX_ALLOC_BYTES {
                    return Err(ThumbnailError::LimitExceeded(format!(
                        "WebP EXIF chunk {len} bytes exceeds max {MAX_RASTER_AUX_ALLOC_BYTES}"
                    )));
                }
                if exif_orientation.is_none() {
                    exif_orientation = Some(
                        Orientation::from_exif_chunk(payload).unwrap_or(Orientation::NoTransforms),
                    );
                }
            }
            b"VP8 " => precheck_vp8_keyframe(payload, Some((canvas_w, canvas_h)))?,
            b"VP8L" => precheck_vp8l_header(payload, Some((canvas_w, canvas_h)))?,
            b"ANMF" => precheck_webp_anmf(payload, canvas_w, canvas_h)?,
            _ => {}
        }
        pos = next;
    }
    Ok(exif_orientation.unwrap_or(Orientation::NoTransforms))
}

fn precheck_webp_header(data: &[u8]) -> Result<Orientation, ThumbnailError> {
    if data.len() < 20 {
        return Err(ThumbnailError::Corrupt("truncated WebP chunk header".into()));
    }
    match &data[12..16] {
        b"VP8 " => {
            precheck_vp8_keyframe(&data[20..], None)?;
            Ok(Orientation::NoTransforms)
        }
        b"VP8L" => {
            precheck_vp8l_header(&data[20..], None)?;
            Ok(Orientation::NoTransforms)
        }
        b"VP8X" => precheck_webp_vp8x(data),
        _ => Err(ThumbnailError::Corrupt("invalid WebP chunk header".into())),
    }
}

fn precheck_raster_header(format: ImageFormat, data: &[u8]) -> Result<Orientation, ThumbnailError> {
    match format {
        ImageFormat::Png if data.len() >= 24 && &data[12..16] == b"IHDR" => {
            let w = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
            let h = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
            validate_raster_dimensions(w, h)?;
            Ok(Orientation::NoTransforms)
        }
        ImageFormat::Gif if data.len() >= 10 => {
            let w = u32::from(u16::from_le_bytes([data[6], data[7]]));
            let h = u32::from(u16::from_le_bytes([data[8], data[9]]));
            validate_raster_dimensions(w, h)?;
            Ok(Orientation::NoTransforms)
        }
        ImageFormat::WebP => precheck_webp_header(data),
        _ => Ok(Orientation::NoTransforms),
    }
}

fn open_bounded_decoder<'a>(mime: &str, data: &'a [u8]) -> Result<OpenedRaster<'a>, ThumbnailError> {
    let norm = normalize_mime(Some(mime));
    let Some(format) = raster_format_for_mime(&norm) else {
        return Err(ThumbnailError::UnsupportedMime(format!(
            "unsupported thumbnail MIME type '{norm}'"
        )));
    };
    if data.is_empty() {
        return Err(ThumbnailError::Corrupt("image payload is empty".into()));
    }
    if data.len() > MAX_STORE_FILE_ACTION_BYTES {
        return Err(ThumbnailError::LimitExceeded(format!(
            "image payload {} bytes exceeds max {MAX_STORE_FILE_ACTION_BYTES}",
            data.len()
        )));
    }
    if !matches_raster_magic(format, data) {
        return Err(ThumbnailError::Corrupt(format!(
            "image header does not match declared MIME type '{norm}'"
        )));
    }
    // Reject oversized headers and truncated WebP chunks before reading ancillary metadata.
    let prechecked_orientation = precheck_raster_header(format, data)?;

    // Dispatch strictly to the four allowlisted decoders so extra compiled-in formats stay unused.
    let cursor = Cursor::new(data);
    let mut decoder: Box<dyn ImageDecoder + 'a> = match format {
        ImageFormat::Png => Box::new(
            PngDecoder::with_limits(cursor, make_limits(MAX_RASTER_AUX_ALLOC_BYTES))
                .map_err(map_image_error)?,
        ),
        ImageFormat::Jpeg => Box::new(JpegDecoder::new(cursor).map_err(map_image_error)?),
        ImageFormat::Gif => Box::new(GifDecoder::new(cursor).map_err(map_image_error)?),
        ImageFormat::WebP => Box::new(WebPDecoder::new(cursor).map_err(map_image_error)?),
        _ => {
            return Err(ThumbnailError::UnsupportedMime(format!(
                "unsupported thumbnail MIME type '{norm}'"
            )));
        }
    };

    let (raw_w, raw_h) = decoder.dimensions();
    validate_raster_dimensions(raw_w, raw_h)?;
    let total_bytes = decoder.total_bytes();
    if total_bytes > MAX_THUMB_DECODE_ALLOC_BYTES {
        return Err(ThumbnailError::LimitExceeded(format!(
            "decoded image buffer {total_bytes} bytes exceeds max {MAX_THUMB_DECODE_ALLOC_BYTES}"
        )));
    }

    // Read EXIF orientation only for JPEG/WebP; PNG's orientation path scans trailing chunks,
    // and WebP's EXIF slice is parsed zero-copy in precheck_webp_vp8x to bypass image-webp's
    // unbounded pre-read EXIF chunk allocation (including spoofed ANMF subchunk entries).
    let orientation = match format {
        ImageFormat::Jpeg => decoder.orientation().unwrap_or(Orientation::NoTransforms),
        ImageFormat::WebP => prechecked_orientation,
        _ => Orientation::NoTransforms,
    };
    let (disp_w, disp_h) =
        if orientation_swaps_axes(orientation) { (raw_h, raw_w) } else { (raw_w, raw_h) };
    Ok(OpenedRaster { format, decoder, disp_w, disp_h, orientation, total_bytes })
}

/// Probes display `(width, height)` from a safe inline raster header without decoding pixel data.
/// Returns `None` for non-raster MIME types, corrupt headers, or images exceeding thumbnail limits.
pub fn probe_raster_dimensions(mime: &str, data: &[u8]) -> Option<(u32, u32)> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        open_bounded_decoder(mime, data).ok().map(|o| (o.disp_w, o.disp_h))
    }))
    .ok()
    .flatten()
}

fn encode_thumbnail(
    format: ImageFormat,
    resized: &DynamicImage,
) -> Result<(&'static str, Vec<u8>), ThumbnailError> {
    let (w, h) = (resized.width(), resized.height());
    if resized.color().has_alpha() {
        let rgba = resized.to_rgba8();
        if rgba.pixels().any(|p| p.0[3] < 255) {
            let mut out = Vec::new();
            WebPEncoder::new_lossless(&mut out)
                .encode(rgba.as_raw(), w, h, ExtendedColorType::Rgba8)
                .map_err(map_image_error)?;
            return Ok(("image/webp", out));
        }
    }
    let rgb = resized.to_rgb8();
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, THUMB_JPEG_QUALITY)
        .encode(rgb.as_raw(), w, h, ExtendedColorType::Rgb8)
        .map_err(map_image_error)?;
    if format == ImageFormat::Jpeg {
        return Ok(("image/jpeg", jpeg));
    }
    let mut webp = Vec::new();
    WebPEncoder::new_lossless(&mut webp)
        .encode(rgb.as_raw(), w, h, ExtendedColorType::Rgb8)
        .map_err(map_image_error)?;
    if webp.len() <= jpeg.len() {
        Ok(("image/webp", webp))
    } else {
        Ok(("image/jpeg", jpeg))
    }
}

fn generate_thumbnail_inner(
    mime: &str,
    data: &[u8],
    tier: ThumbnailTier,
) -> Result<ThumbnailOutcome, ThumbnailError> {
    let mut opened = open_bounded_decoder(mime, data)?;
    let target_w = tier.width();
    if opened.disp_w <= target_w {
        return Ok(ThumbnailOutcome::Original);
    }

    let mut limits = make_limits(MAX_THUMB_DECODE_ALLOC_BYTES);
    limits.reserve(opened.total_bytes).map_err(map_image_error)?;
    opened.decoder.set_limits(limits).map_err(map_image_error)?;
    let decoded = DynamicImage::from_decoder(opened.decoder).map_err(map_image_error)?;

    let disp_w = u64::from(opened.disp_w);
    let disp_h = u64::from(opened.disp_h);
    let scaled_h = ((disp_h * u64::from(target_w) + disp_w / 2) / disp_w)
        .clamp(1, u64::from(MAX_THUMB_SOURCE_DIM));
    let target_h = u32::try_from(scaled_h).unwrap_or(MAX_THUMB_SOURCE_DIM);

    // Resize before applying EXIF rotation so we never rotate a full-resolution frame buffer.
    let (pre_w, pre_h) = if orientation_swaps_axes(opened.orientation) {
        (target_h, target_w)
    } else {
        (target_w, target_h)
    };
    let mut resized = decoded.resize_exact(pre_w, pre_h, FilterType::Triangle);
    drop(decoded);
    if opened.orientation != Orientation::NoTransforms {
        resized.apply_orientation(opened.orientation);
    }

    let (out_mime, encoded) = encode_thumbnail(opened.format, &resized)?;
    if encoded.len() >= data.len() {
        return Ok(ThumbnailOutcome::Original);
    }
    let etag = blob_etag(&sha256_hex(&encoded));
    Ok(ThumbnailOutcome::Resized(GeneratedThumbnail {
        mime_type: out_mime,
        width: resized.width(),
        height: resized.height(),
        etag,
        data: Arc::from(encoded),
    }))
}

/// Synchronously validates and downscales a safe inline raster blob (PNG/JPEG/GIF/WebP) to `tier`
/// preserving aspect ratio and never upscaling or growing byte size. Callers on an async runtime
/// should use [`fetch_blob_view`] or [`ThumbnailCache::fetch_blob_view`] for bounded blocking work.
pub fn generate_thumbnail(
    mime: &str,
    data: &[u8],
    tier: ThumbnailTier,
) -> Result<ThumbnailOutcome, ThumbnailError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        generate_thumbnail_inner(mime, data, tier)
    }))
    .unwrap_or_else(|_| Err(ThumbnailError::Corrupt("raster decoder panicked on input".into())))
}

fn scope_from_uid_or_store(store: &dyn StoreBackend, raw_uid: &str) -> String {
    let uid = raw_uid.trim();
    if !uid.is_empty() {
        return format!("uid:{uid}");
    }
    if let Some(path) = store.path() {
        return format!("path:{}", path.display());
    }
    format!("ptr:{:p}", (store as *const dyn StoreBackend).cast::<()>())
}

/// Derives a stable per-store isolation key for [`ThumbnailCache`] entries.
pub fn store_thumbnail_scope(store: &dyn StoreBackend) -> String {
    let uid = store.sync_meta().map(|m| m.store_uid).unwrap_or_default();
    scope_from_uid_or_store(store, &uid)
}

/// Capacity and concurrency bounds for [`ThumbnailCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThumbnailCacheConfig {
    pub max_bytes: usize,
    pub max_entries: usize,
    pub max_concurrency: usize,
    pub max_in_flight: usize,
}

impl Default for ThumbnailCacheConfig {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_THUMB_CACHE_MAX_BYTES,
            max_entries: DEFAULT_THUMB_CACHE_MAX_ENTRIES,
            max_concurrency: DEFAULT_THUMB_MAX_CONCURRENCY,
            max_in_flight: DEFAULT_THUMB_MAX_IN_FLIGHT,
        }
    }
}

/// Snapshot of [`ThumbnailCache`] occupancy and activity counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ThumbnailCacheStats {
    pub entries: usize,
    pub bytes: usize,
    pub in_flight: usize,
    pub hits: u64,
    pub generated: u64,
    pub evictions: u64,
    pub peak_active: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ThumbCacheKey {
    store_scope: String,
    blob_id: String,
    tier: ThumbnailTier,
}

#[derive(Clone)]
enum CachedOutcome {
    Original,
    Resized(GeneratedThumbnail),
    Rejected(String),
}

impl CachedOutcome {
    fn accounted_bytes(&self) -> usize {
        let payload = match self {
            Self::Original => 0,
            Self::Resized(t) => t.data.len(),
            Self::Rejected(msg) => msg.len(),
        };
        THUMB_ENTRY_OVERHEAD_BYTES.saturating_add(payload)
    }
}

#[derive(Clone)]
enum FlightOutcome {
    Original(Option<Arc<[u8]>>),
    Resized(GeneratedThumbnail),
    Rejected(String),
}

struct CacheEntry {
    outcome: CachedOutcome,
    bytes: usize,
    seq: u64,
}

struct InFlight {
    id: u64,
    purged: Arc<AtomicBool>,
    rx: watch::Receiver<Option<Result<FlightOutcome, BlobViewError>>>,
}

#[derive(Default)]
struct CacheState {
    entries: HashMap<ThumbCacheKey, CacheEntry>,
    lru: BTreeMap<u64, ThumbCacheKey>,
    in_flight: HashMap<ThumbCacheKey, InFlight>,
    total_bytes: usize,
    next_seq: u64,
    next_flight_id: u64,
    hits: u64,
    generated: u64,
    evictions: u64,
    active: usize,
    peak_active: usize,
}

impl CacheState {
    fn remove_entry(&mut self, key: &ThumbCacheKey) {
        if let Some(prev) = self.entries.remove(key) {
            self.lru.remove(&prev.seq);
            self.total_bytes = self.total_bytes.saturating_sub(prev.bytes);
        }
    }

    fn lookup(&mut self, key: &ThumbCacheKey) -> Option<CachedOutcome> {
        let entry = self.entries.get_mut(key)?;
        self.lru.remove(&entry.seq);
        self.next_seq = self.next_seq.wrapping_add(1);
        entry.seq = self.next_seq;
        self.lru.insert(entry.seq, key.clone());
        self.hits = self.hits.saturating_add(1);
        Some(entry.outcome.clone())
    }

    fn insert(&mut self, cfg: &ThumbnailCacheConfig, key: ThumbCacheKey, outcome: CachedOutcome) {
        let bytes = outcome.accounted_bytes();
        self.remove_entry(&key);
        if cfg.max_entries == 0 || bytes > cfg.max_bytes {
            return;
        }
        while self.entries.len() >= cfg.max_entries
            || self.total_bytes.saturating_add(bytes) > cfg.max_bytes
        {
            let Some((_, oldest_key)) = self.lru.pop_first() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest_key) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.bytes);
                self.evictions = self.evictions.saturating_add(1);
            }
        }
        self.next_seq = self.next_seq.wrapping_add(1);
        let seq = self.next_seq;
        self.lru.insert(seq, key.clone());
        self.entries.insert(key, CacheEntry { outcome, bytes, seq });
        self.total_bytes = self.total_bytes.saturating_add(bytes);
    }
}

struct ThumbnailCacheInner {
    cfg: ThumbnailCacheConfig,
    semaphore: Arc<Semaphore>,
    state: Mutex<CacheState>,
}

struct ActiveJobGuard<'a>(&'a ThumbnailCacheInner);

impl<'a> ActiveJobGuard<'a> {
    fn enter(inner: &'a ThumbnailCacheInner) -> Self {
        let mut st = lock_or_recover(&inner.state);
        st.active += 1;
        st.peak_active = st.peak_active.max(st.active);
        Self(inner)
    }
}

impl Drop for ActiveJobGuard<'_> {
    fn drop(&mut self) {
        let mut st = lock_or_recover(&self.0.state);
        st.active = st.active.saturating_sub(1);
    }
}

struct FlightCleanupGuard {
    inner: Arc<ThumbnailCacheInner>,
    key: ThumbCacheKey,
    flight_id: u64,
    armed: bool,
}

impl Drop for FlightCleanupGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut st = lock_or_recover(&self.inner.state);
        if st.in_flight.get(&self.key).is_some_and(|f| f.id == self.flight_id) {
            st.in_flight.remove(&self.key);
        }
    }
}

impl ThumbnailCacheInner {
    fn purge_blob(&self, store_scope: &str, blob_id: &str) {
        let mut st = lock_or_recover(&self.state);
        for tier in ThumbnailTier::ALL {
            let key = ThumbCacheKey {
                store_scope: store_scope.to_string(),
                blob_id: blob_id.to_string(),
                tier,
            };
            st.remove_entry(&key);
            if let Some(flight) = st.in_flight.remove(&key) {
                flight.purged.store(true, Ordering::Release);
            }
        }
    }

    fn compute_blocking(
        &self,
        store: &dyn StoreBackend,
        scope: &str,
        id: &str,
        tier: ThumbnailTier,
    ) -> Result<FlightOutcome, BlobViewError> {
        let _active = ActiveJobGuard::enter(self);
        let Some(blob) = get_blob_from_store(store, id).map_err(BlobViewError::Internal)? else {
            self.purge_blob(scope, id);
            return Err(blob_not_found(id));
        };
        if !is_safe_inline_image(&blob.meta.mime_type) {
            return Ok(FlightOutcome::Original(Some(Arc::from(blob.data))));
        }
        {
            let mut st = lock_or_recover(&self.state);
            st.generated = st.generated.saturating_add(1);
        }
        match generate_thumbnail(&blob.meta.mime_type, &blob.data, tier) {
            Ok(ThumbnailOutcome::Resized(thumb)) => Ok(FlightOutcome::Resized(thumb)),
            Ok(ThumbnailOutcome::Original) | Err(ThumbnailError::UnsupportedMime(_)) => {
                Ok(FlightOutcome::Original(Some(Arc::from(blob.data))))
            }
            Err(err @ (ThumbnailError::LimitExceeded(_) | ThumbnailError::Corrupt(_))) => {
                Ok(FlightOutcome::Rejected(err.to_string()))
            }
        }
    }

    fn finish_flight(
        &self,
        key: ThumbCacheKey,
        flight_id: u64,
        purged: &AtomicBool,
        result: Result<FlightOutcome, BlobViewError>,
    ) -> Result<FlightOutcome, BlobViewError> {
        let mut st = lock_or_recover(&self.state);
        let still_current = st.in_flight.get(&key).is_some_and(|f| f.id == flight_id);
        if still_current {
            st.in_flight.remove(&key);
        }
        if purged.load(Ordering::Acquire) {
            return Err(blob_not_found(&key.blob_id));
        }
        if still_current {
            if let Ok(ref outcome) = result {
                let cached = match outcome {
                    FlightOutcome::Original(_) => CachedOutcome::Original,
                    FlightOutcome::Resized(t) => CachedOutcome::Resized(t.clone()),
                    FlightOutcome::Rejected(msg) => CachedOutcome::Rejected(msg.clone()),
                };
                st.insert(&self.cfg, key, cached);
            }
        }
        result
    }

    async fn resolve_miss(
        self: &Arc<Self>,
        store: Arc<dyn StoreBackend>,
        key: ThumbCacheKey,
    ) -> Result<FlightOutcome, BlobViewError> {
        let mut rx = {
            let mut st = lock_or_recover(&self.state);
            if let Some(hit) = st.lookup(&key) {
                return Ok(match hit {
                    CachedOutcome::Original => FlightOutcome::Original(None),
                    CachedOutcome::Resized(t) => FlightOutcome::Resized(t),
                    CachedOutcome::Rejected(msg) => FlightOutcome::Rejected(msg),
                });
            }
            if let Some(existing) = st.in_flight.get(&key) {
                existing.rx.clone()
            } else {
                if st.in_flight.len() >= self.cfg.max_in_flight {
                    return Err(BlobViewError::Busy("thumbnail generation queue is full".into()));
                }
                st.next_flight_id = st.next_flight_id.wrapping_add(1);
                let flight_id = st.next_flight_id;
                let purged = Arc::new(AtomicBool::new(false));
                let (tx, rx) = watch::channel(None);
                st.in_flight.insert(
                    key.clone(),
                    InFlight { id: flight_id, purged: Arc::clone(&purged), rx: rx.clone() },
                );
                let inner = Arc::clone(self);
                let task_key = key.clone();
                tokio::spawn(async move {
                    let mut guard = FlightCleanupGuard {
                        inner: Arc::clone(&inner),
                        key: task_key.clone(),
                        flight_id,
                        armed: true,
                    };
                    let outcome = match Arc::clone(&inner.semaphore).acquire_owned().await {
                        Err(_) => Err(BlobViewError::Internal("thumbnail semaphore closed".into())),
                        Ok(_permit) if purged.load(Ordering::Acquire) => {
                            Err(blob_not_found(&task_key.blob_id))
                        }
                        Ok(_permit) => {
                            let work_inner = Arc::clone(&inner);
                            let scope = task_key.store_scope.clone();
                            let id = task_key.blob_id.clone();
                            let tier = task_key.tier;
                            tokio::task::spawn_blocking(move || {
                                work_inner.compute_blocking(store.as_ref(), &scope, &id, tier)
                            })
                            .await
                            .unwrap_or_else(|e| {
                                Err(BlobViewError::Internal(format!("thumbnail task failed: {e}")))
                            })
                        }
                    };
                    let final_res = inner.finish_flight(task_key, flight_id, &purged, outcome);
                    guard.armed = false;
                    let _ = tx.send(Some(final_res));
                });
                rx
            }
        };

        loop {
            if let Some(res) = rx.borrow_and_update().clone() {
                return res;
            }
            if rx.changed().await.is_err() {
                return rx
                    .borrow()
                    .clone()
                    .unwrap_or_else(|| Err(BlobViewError::Internal("thumbnail task cancelled".into())));
            }
        }
    }
}

fn blob_not_found(id: &str) -> BlobViewError {
    BlobViewError::NotFound(format!("blob '{id}' not found"))
}

fn view_from_thumb(
    filename: String,
    thumb: GeneratedThumbnail,
    include_body: bool,
    not_modified: bool,
) -> BlobView {
    let content_len = i64::try_from(thumb.data.len()).unwrap_or(0);
    let data = (include_body && !not_modified).then_some(BlobBytes::Shared(thumb.data));
    BlobView {
        mime_type: thumb.mime_type.to_string(),
        filename,
        etag: thumb.etag,
        content_len,
        not_modified,
        data,
    }
}

fn load_original_view(
    inner: &ThumbnailCacheInner,
    store: &dyn StoreBackend,
    meta: StoredBlobMeta,
    include_body: bool,
    not_modified: bool,
    scope_hint: Option<&str>,
) -> Result<BlobView, BlobViewError> {
    let etag = blob_etag(&meta.id);
    if not_modified || !include_body {
        return Ok(BlobView {
            mime_type: meta.mime_type,
            filename: meta.filename,
            etag,
            content_len: meta.size_bytes,
            not_modified,
            data: None,
        });
    }
    let Some(blob) = get_blob_from_store(store, &meta.id).map_err(BlobViewError::Internal)? else {
        let owned_scope;
        let scope = match scope_hint {
            Some(s) => s,
            None => {
                owned_scope = store_thumbnail_scope(store);
                &owned_scope
            }
        };
        inner.purge_blob(scope, &meta.id);
        return Err(blob_not_found(&meta.id));
    };
    let content_len = i64::try_from(blob.data.len()).unwrap_or(blob.meta.size_bytes);
    Ok(BlobView {
        mime_type: blob.meta.mime_type,
        filename: blob.meta.filename,
        etag,
        content_len,
        not_modified: false,
        data: Some(BlobBytes::Owned(blob.data)),
    })
}

/// Bounded, store-scoped in-memory LRU cache of raster thumbnails keyed by
/// `(store_scope, blob_sha256, tier)` with single-flight deduplication and semaphore-bounded
/// `spawn_blocking` decoding. Keeps `<state_dir>/blobs/` flat and never writes to read-only stores.
pub struct ThumbnailCache {
    inner: Arc<ThumbnailCacheInner>,
}

impl ThumbnailCache {
    pub fn new(cfg: ThumbnailCacheConfig) -> Self {
        let cfg = ThumbnailCacheConfig {
            max_concurrency: cfg.max_concurrency.max(1),
            max_in_flight: cfg.max_in_flight.max(1),
            ..cfg
        };
        Self {
            inner: Arc::new(ThumbnailCacheInner {
                semaphore: Arc::new(Semaphore::new(cfg.max_concurrency)),
                cfg,
                state: Mutex::new(CacheState::default()),
            }),
        }
    }

    pub fn stats(&self) -> ThumbnailCacheStats {
        let st = lock_or_recover(&self.inner.state);
        ThumbnailCacheStats {
            entries: st.entries.len(),
            bytes: st.total_bytes,
            in_flight: st.in_flight.len(),
            hits: st.hits,
            generated: st.generated,
            evictions: st.evictions,
            peak_active: st.peak_active,
        }
    }

    pub fn contains(&self, store_scope: &str, blob_id: &str, tier: ThumbnailTier) -> bool {
        let key = ThumbCacheKey {
            store_scope: store_scope.to_string(),
            blob_id: blob_id.to_string(),
            tier,
        };
        lock_or_recover(&self.inner.state).entries.contains_key(&key)
    }

    /// Removes all cached tiers and marks any in-flight jobs purged for `(store_scope, blob_id)`.
    pub fn purge_blob(&self, store_scope: &str, blob_id: &str) {
        self.inner.purge_blob(store_scope, blob_id);
    }

    /// Resolves a full blob or canonical thumbnail for `store`, always verifying blob presence in
    /// `store` first (purging stale entries when absent) and skipping body reads on `HEAD` or `304`.
    pub async fn fetch_blob_view<F>(
        &self,
        store: impl Into<Arc<dyn StoreBackend>>,
        raw_id: String,
        tier: Option<ThumbnailTier>,
        include_body: bool,
        matches_etag: F,
    ) -> Result<BlobView, BlobViewError>
    where
        F: Fn(&str) -> bool + Send + Sync + 'static,
    {
        let store: Arc<dyn StoreBackend> = store.into();
        let id = validate_blob_id(&raw_id).map_err(BlobViewError::Invalid)?;
        let matcher = Arc::new(matches_etag);
        let inner = Arc::clone(&self.inner);
        let lookup_store = Arc::clone(&store);
        let lookup_id = id.clone();
        let lookup_matcher = Arc::clone(&matcher);

        enum FirstPass {
            Ready(BlobView),
            Miss { scope: String, meta: StoredBlobMeta, tier: ThumbnailTier },
        }

        let first = tokio::task::spawn_blocking(move || -> Result<FirstPass, BlobViewError> {
            let orig_etag = blob_etag(&lookup_id);
            let Some(tier) = tier else {
                let not_modified = lookup_matcher(&orig_etag);
                if include_body && !not_modified {
                    let Some(blob) = get_blob_from_store(lookup_store.as_ref(), &lookup_id)
                        .map_err(BlobViewError::Internal)?
                    else {
                        let scope = store_thumbnail_scope(lookup_store.as_ref());
                        inner.purge_blob(&scope, &lookup_id);
                        return Err(blob_not_found(&lookup_id));
                    };
                    let content_len = i64::try_from(blob.data.len()).unwrap_or(blob.meta.size_bytes);
                    return Ok(FirstPass::Ready(BlobView {
                        mime_type: blob.meta.mime_type,
                        filename: blob.meta.filename,
                        etag: orig_etag,
                        content_len,
                        not_modified: false,
                        data: Some(BlobBytes::Owned(blob.data)),
                    }));
                }
                let Some(meta) = get_blob_meta_from_store(lookup_store.as_ref(), &lookup_id)
                    .map_err(BlobViewError::Internal)?
                else {
                    let scope = store_thumbnail_scope(lookup_store.as_ref());
                    inner.purge_blob(&scope, &lookup_id);
                    return Err(blob_not_found(&lookup_id));
                };
                return Ok(FirstPass::Ready(BlobView {
                    mime_type: meta.mime_type,
                    filename: meta.filename,
                    etag: orig_etag,
                    content_len: meta.size_bytes,
                    not_modified,
                    data: None,
                }));
            };

            let (scope, meta_opt) = get_blob_meta_and_scope(lookup_store.as_ref(), &lookup_id)
                .map_err(BlobViewError::Internal)?;
            let Some(meta) = meta_opt else {
                inner.purge_blob(&scope, &lookup_id);
                return Err(blob_not_found(&lookup_id));
            };
            if !is_safe_inline_image(&meta.mime_type) {
                let not_modified = lookup_matcher(&orig_etag);
                return load_original_view(
                    &inner,
                    lookup_store.as_ref(),
                    meta,
                    include_body,
                    not_modified,
                    Some(&scope),
                )
                .map(FirstPass::Ready);
            }

            let key = ThumbCacheKey {
                store_scope: scope.clone(),
                blob_id: lookup_id,
                tier,
            };
            let hit = lock_or_recover(&inner.state).lookup(&key);
            match hit {
                Some(CachedOutcome::Resized(thumb)) => {
                    let not_modified = lookup_matcher(&thumb.etag);
                    Ok(FirstPass::Ready(view_from_thumb(
                        meta.filename,
                        thumb,
                        include_body,
                        not_modified,
                    )))
                }
                Some(CachedOutcome::Original) => {
                    let not_modified = lookup_matcher(&orig_etag);
                    load_original_view(
                        &inner,
                        lookup_store.as_ref(),
                        meta,
                        include_body,
                        not_modified,
                        Some(&scope),
                    )
                    .map(FirstPass::Ready)
                }
                Some(CachedOutcome::Rejected(msg)) => Err(BlobViewError::Unprocessable(msg)),
                None => Ok(FirstPass::Miss { scope, meta, tier }),
            }
        })
        .await
        .map_err(|e| BlobViewError::Internal(format!("blob lookup task failed: {e}")))??;

        let (scope, meta, tier) = match first {
            FirstPass::Ready(view) => return Ok(view),
            FirstPass::Miss { scope, meta, tier } => (scope, meta, tier),
        };

        let key = ThumbCacheKey { store_scope: scope.clone(), blob_id: id, tier };
        match self.inner.resolve_miss(store.clone(), key).await? {
            FlightOutcome::Resized(thumb) => {
                let not_modified = matcher(&thumb.etag);
                Ok(view_from_thumb(meta.filename, thumb, include_body, not_modified))
            }
            FlightOutcome::Rejected(msg) => Err(BlobViewError::Unprocessable(msg)),
            FlightOutcome::Original(Some(bytes)) => {
                let etag = blob_etag(&meta.id);
                let not_modified = matcher(&etag);
                let content_len = i64::try_from(bytes.len()).unwrap_or(meta.size_bytes);
                let data = (include_body && !not_modified).then_some(BlobBytes::Shared(bytes));
                Ok(BlobView {
                    mime_type: meta.mime_type,
                    filename: meta.filename,
                    etag,
                    content_len,
                    not_modified,
                    data,
                })
            }
            FlightOutcome::Original(None) => {
                let not_modified = matcher(&blob_etag(&meta.id));
                let inner = Arc::clone(&self.inner);
                tokio::task::spawn_blocking(move || {
                    load_original_view(
                        &inner,
                        store.as_ref(),
                        meta,
                        include_body,
                        not_modified,
                        Some(&scope),
                    )
                })
                .await
                .map_err(|e| BlobViewError::Internal(format!("blob read task failed: {e}")))?
            }
        }
    }
}

/// Process-wide bounded [`ThumbnailCache`] shared by [`fetch_blob_view`] and
/// [`delete_blob_in_store`].
pub fn global_thumbnail_cache() -> &'static ThumbnailCache {
    static CACHE: OnceLock<ThumbnailCache> = OnceLock::new();
    CACHE.get_or_init(|| ThumbnailCache::new(ThumbnailCacheConfig::default()))
}

/// Resolves a full blob or canonical thumbnail through [`global_thumbnail_cache`].
pub async fn fetch_blob_view<F>(
    store: impl Into<Arc<dyn StoreBackend>>,
    raw_id: String,
    tier: Option<ThumbnailTier>,
    include_body: bool,
    matches_etag: F,
) -> Result<BlobView, BlobViewError>
where
    F: Fn(&str) -> bool + Send + Sync + 'static,
{
    global_thumbnail_cache()
        .fetch_blob_view(store, raw_id, tier, include_body, matches_etag)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_store::{human_caller, in_memory_store};

    #[test]
    fn sanitize_mime_and_path_checks() {
        assert_eq!(sanitize_filename(Some("../../dir/shot;\"1.png")), "shot1.png");
        assert_eq!(sanitize_filename(Some("   ")), "attachment");
        assert_eq!(normalize_mime(Some("IMAGE/PNG; charset=utf-8")), "image/png");
        assert_eq!(normalize_mime(Some("bad mime")), "application/octet-stream");
        assert!(is_safe_inline_image("image/png"));
        assert!(!is_safe_inline_image("image/svg+xml"));
        assert!(!is_safe_inline_image("text/html"));
        let valid_id = "a".repeat(64);
        assert!(validate_blob_id(&valid_id).is_ok());
        assert!(validate_blob_id("not-hex").is_err());
        assert!(validate_blob_rel_path(&format!("blobs/{valid_id}"), &valid_id).is_ok());
        assert!(validate_blob_rel_path("../etc/passwd", &valid_id).is_err());
        assert!(validate_blob_rel_path(&format!("other/{valid_id}"), &valid_id).is_err());
    }

    #[test]
    fn put_get_and_legacy_migration_roundtrip() {
        let store = in_memory_store();
        let caller = human_caller();
        let bytes = b"\x89PNG\r\n\x1a\npayload-bytes";
        let (meta, created) =
            put_blob_in_store(&store, &caller, Some("image/png"), Some("shot.png"), bytes, DEFAULT_MAX_BLOB_BYTES)
                .unwrap();
        assert!(created);
        assert_eq!(meta.path, format!("blobs/{}", meta.id));
        assert!(store.file_exists(&meta.path).unwrap());

        // Idempotent second write.
        let (_, created2) =
            put_blob_in_store(&store, &caller, Some("image/png"), Some("shot.png"), bytes, DEFAULT_MAX_BLOB_BYTES)
                .unwrap();
        assert!(!created2);

        // Zero legacy tables created.
        assert!(store.try_table_list::<LegacyUiBlobB64>().unwrap().is_empty());
        assert!(store.try_table_list::<LegacyUiBlob>().unwrap().is_empty());

        let loaded = get_blob_from_store(&store, &meta.id).unwrap().unwrap();
        assert_eq!(loaded.data, bytes);
        assert_eq!(loaded.meta.mime_type, "image/png");

        // Legacy inline row migration exports to file + pointer and clears table rows.
        let leg_bytes = b"legacy-inline-bytes";
        let leg_id = sha256_hex(leg_bytes);
        store
            .table_put(
                &caller,
                &LegacyUiBlobB64 {
                    id: leg_id.clone(),
                    mime_type: "text/plain".into(),
                    filename: "leg.txt".into(),
                    data_b64: B64.encode(leg_bytes),
                    size_bytes: leg_bytes.len() as i64,
                    created_ms: 1_700_000_000_000,
                },
                None,
                true,
            )
            .unwrap();
        let rep = migrate_legacy_blobs_to_files(&store, &caller).unwrap();
        assert_eq!(rep.migrated_b64, 1);
        assert_eq!(rep.deleted_legacy_rows, 1);
        assert!(store.file_exists(&blob_rel_path(&leg_id)).unwrap());
        assert!(store.try_table_list::<LegacyUiBlobB64>().unwrap().is_empty());
        let leg_loaded = get_blob_from_store(&store, &leg_id).unwrap().unwrap();
        assert_eq!(leg_loaded.data, leg_bytes);

        // Repeat migration is idempotent.
        let rep2 = migrate_legacy_blobs_to_files(&store, &caller).unwrap();
        assert_eq!(rep2, BlobMigrationReport::default());
    }

    #[test]
    fn corrupt_blob_and_pointer_traversal_fail_closed() {
        let store = in_memory_store();
        let caller = human_caller();
        let bytes = b"real-payload";
        let (meta, _) =
            put_blob_in_store(&store, &caller, Some("text/plain"), Some("a.txt"), bytes, DEFAULT_MAX_BLOB_BYTES)
                .unwrap();

        // Corrupt file content on disk -> sha256 mismatch error.
        let _ = store.file_write(&meta.path, b"tampered", true).unwrap();
        let err = get_blob_from_store(&store, &meta.id).unwrap_err();
        assert!(err.contains("sha256 mismatch"), "unexpected err: {err}");

        // Pointer node trying path traversal fails closed.
        let bad_bytes = b"traversal-check";
        let bad_id = sha256_hex(bad_bytes);
        let bad_node_id = blob_node_id(&bad_id);
        store
            .commit_as(
                &caller,
                &[],
                &[CommitOp::PutNode {
                    id: Some(bad_node_id),
                    tags: vec![BLOB_REF_TAG.into()],
                    owner: caller.principal.clone(),
                    body: json!({
                        "id": bad_id,
                        "path": "../outside/escape",
                        "mime_type": "text/plain",
                        "filename": "x.txt",
                        "size_bytes": bad_bytes.len() as i64,
                        "created_ms": 1,
                    }),
                }],
            )
            .unwrap();
        let path_err = get_blob_from_store(&store, &bad_id).unwrap_err();
        assert!(
            path_err.contains("..") || path_err.contains("relative"),
            "unexpected path err: {path_err}"
        );
    }

    #[test]
    fn migration_skips_corrupt_rows_and_migrates_subsequent_valid_rows() {
        let store = in_memory_store();
        let caller = human_caller();

        let corrupt_id = "0".repeat(64);
        let valid_bytes = b"valid-after-corrupt";
        let valid_id = sha256_hex(valid_bytes);

        store
            .table_put(
                &caller,
                &LegacyUiBlobB64 {
                    id: corrupt_id.clone(),
                    mime_type: "image/png".into(),
                    filename: "bad.png".into(),
                    data_b64: "not-valid-base64!!!".into(),
                    size_bytes: 999,
                    created_ms: 1,
                },
                None,
                true,
            )
            .unwrap();
        store
            .table_put(
                &caller,
                &LegacyUiBlobB64 {
                    id: valid_id.clone(),
                    mime_type: "text/plain".into(),
                    filename: "ok.txt".into(),
                    data_b64: B64.encode(valid_bytes),
                    size_bytes: 9999, // intentionally mismatched to confirm actual_len wins
                    created_ms: 2,
                },
                None,
                true,
            )
            .unwrap();

        let rep = migrate_legacy_blobs_to_files(&store, &caller).unwrap();
        assert_eq!(rep.skipped_corrupt, 1);
        assert_eq!(rep.migrated_b64, 1);
        assert_eq!(rep.deleted_legacy_rows, 1);

        // Corrupt row was left undeleted; valid row migrated with verified actual_len.
        assert!(store.try_table_get::<LegacyUiBlobB64>(corrupt_id.as_str()).unwrap().is_some());
        assert!(store.try_table_get::<LegacyUiBlobB64>(valid_id.as_str()).unwrap().is_none());
        let loaded = get_blob_from_store(&store, &valid_id).unwrap().unwrap();
        assert_eq!(loaded.data, valid_bytes);
        assert_eq!(loaded.meta.size_bytes, valid_bytes.len() as i64);
    }

    #[test]
    fn get_blob_meta_from_node_validates_canonical_id_and_backing_file() {
        let store = in_memory_store();
        let caller = human_caller();
        let (meta, created) = put_blob_in_store(
            &store,
            &caller,
            Some("text/plain"),
            Some("note.txt"),
            b"hello-node-meta",
            DEFAULT_MAX_BLOB_BYTES,
        )
        .unwrap();
        assert!(created);
        let node = store.node_get(&blob_node_id(&meta.id)).unwrap().unwrap();
        assert_eq!(get_blob_meta_from_node(&store, &node).unwrap().as_ref(), Some(&meta));

        let mut spoof = node.clone();
        spoof.id = "spoof-blob".into();
        assert!(get_blob_meta_from_node(&store, &spoof).is_err());

        let mut padded = node.clone();
        padded.id = format!("blob: {}", meta.id);
        assert!(get_blob_meta_from_node(&store, &padded).is_err());

        let mut deleted = node.clone();
        deleted.deleted = true;
        assert_eq!(get_blob_meta_from_node(&store, &deleted).unwrap(), None);

        store.file_delete(&meta.path).unwrap();
        assert_eq!(get_blob_meta_from_node(&store, &node).unwrap(), None);
    }
}
