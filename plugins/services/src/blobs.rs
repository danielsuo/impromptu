//! Domain-owned content-addressed blob persistence (`<state_dir>/blobs/<sha256>`),
//! pointer `Node`s (`id = "blob:<sha256>"`, `tags = ["blob_ref"]`), strict path/MIME/size checks,
//! and idempotent migration from legacy `ui_blobs` / `ui_blobs_b64` inline SQLite tables.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use impromptu_store::{
    store_table, validate_store_relative_path, Caller, CommitError, CommitOp, Filter, Node,
    NodeQuery, OrderBy, Precondition, Store, TableQuery,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub const BLOB_DIR_PREFIX: &str = "blobs";
pub const BLOB_REF_TAG: &str = "blob_ref";
pub const BLOB_NODE_PREFIX: &str = "blob:";
pub const DEFAULT_MAX_BLOB_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_BLOB_LIST_LIMIT: usize = 100;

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
    Ok(StoredBlobMeta {
        id: expected_id.to_string(),
        path,
        mime_type,
        filename,
        size_bytes,
        created_ms,
    })
}

fn pointer_body(meta: &StoredBlobMeta) -> Value {
    json!({
        "id": meta.id,
        "path": meta.path,
        "mime_type": meta.mime_type,
        "filename": meta.filename,
        "size_bytes": meta.size_bytes,
        "created_ms": meta.created_ms,
    })
}

fn upsert_blob_pointer_node(
    store: &Store,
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
    store: &Store,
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
        let meta = pointer_meta_from_node(&existing, &id)?;
        if !store.file_exists(&rel_path)? {
            let _ = store.file_write(&rel_path, data, false)?;
        }
        return Ok((meta, false));
    }

    let _ = store.file_write(&rel_path, data, false)?;
    let meta = StoredBlobMeta {
        id,
        path: rel_path,
        mime_type,
        filename,
        size_bytes,
        created_ms: store.now_ms(),
    };
    upsert_blob_pointer_node(store, caller, &meta)
}

/// Reads a blob's metadata and verified bytes from `<state_dir>/blobs/<sha256>` via its
/// `blob:<sha256>` pointer node, falling back read-only (zero DDL) to legacy `ui_blobs_b64` /
/// `ui_blobs` rows on unmigrated stores.
pub fn get_blob_from_store(store: &Store, raw_id: &str) -> Result<Option<StoredBlob>, String> {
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
            },
            data: rec.data,
        }));
    }

    Ok(None)
}

/// Checks metadata and file backing without loading blob payload bytes into memory.
pub fn get_blob_meta_from_store(
    store: &Store,
    raw_id: &str,
) -> Result<Option<StoredBlobMeta>, String> {
    let id = validate_blob_id(raw_id)?;
    let node_id = blob_node_id(&id);
    if let Some(node) = store.node_get(&node_id)?.filter(|n| !n.deleted) {
        let meta = pointer_meta_from_node(&node, &id)?;
        if store.file_exists(&meta.path)? {
            return Ok(Some(meta));
        }
    }
    if let Some(rec) = store.try_table_get::<LegacyUiBlobB64>(id.as_str())? {
        return Ok(Some(StoredBlobMeta {
            id: rec.id,
            path: blob_rel_path(&id),
            mime_type: normalize_mime(Some(&rec.mime_type)),
            filename: sanitize_filename(Some(&rec.filename)),
            size_bytes: rec.size_bytes,
            created_ms: rec.created_ms,
        }));
    }
    if let Some(rec) = store.try_table_get::<LegacyUiBlob>(id.as_str())? {
        return Ok(Some(StoredBlobMeta {
            id: rec.id,
            path: blob_rel_path(&id),
            mime_type: normalize_mime(Some(&rec.mime_type)),
            filename: sanitize_filename(Some(&rec.filename)),
            size_bytes: rec.size_bytes,
            created_ms: rec.created_ms,
        }));
    }
    Ok(None)
}

pub fn blob_exists_in_store(store: &Store, raw_id: &str) -> Result<bool, String> {
    Ok(get_blob_meta_from_store(store, raw_id)?.is_some())
}

pub fn lookup_blob_mime_in_store(store: &Store, raw_id: &str) -> Result<Option<String>, String> {
    Ok(get_blob_meta_from_store(store, raw_id)?.map(|m| m.mime_type))
}

pub fn list_blob_ids_in_store(store: &Store, limit: usize) -> Result<Vec<String>, String> {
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

pub fn delete_blob_in_store(store: &Store, caller: &Caller, raw_id: &str) -> Result<bool, String> {
    let id = validate_blob_id(raw_id)?;
    let mut removed = false;
    let node_id = blob_node_id(&id);
    if store.node_get(&node_id)?.is_some_and(|n| !n.deleted) {
        let _ = store.node_delete(caller, &node_id, None)?;
        removed = true;
    }
    if store.file_delete(&blob_rel_path(&id))? {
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
    store: &Store,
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
        let meta = StoredBlobMeta {
            id,
            path: rel_path,
            mime_type: normalize_mime(Some(mime_raw)),
            filename: sanitize_filename(Some(filename_raw)),
            size_bytes: actual_len,
            created_ms,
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
}
