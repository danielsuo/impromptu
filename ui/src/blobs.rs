//! Non-HTTP blob size caps, preview-MIME and sensitive-filename policy, metadata JSON formatting,
//! and owner-scoped recent-blob listing. Delegates content-addressed disk persistence
//! (`<state_dir>/blobs/<sha256>`) and `blob_ref` pointer nodes to [`impromptu_services::blobs`].

use impromptu_core::redact::is_sensitive_key_name;
use impromptu_services::blobs::{
    get_blob_meta_from_store, is_safe_inline_image, is_valid_64_hex, put_blob_in_store,
    StoredBlobMeta, BLOB_NODE_PREFIX, BLOB_REF_TAG, DEFAULT_MAX_BLOB_BYTES, MAX_BLOB_LIST_LIMIT,
};
use impromptu_store::{Caller, Node, NodeQuery, Store};
use serde_json::{json, Map, Value};
use std::collections::HashSet;

/// Direct binary upload cap for `POST /api/blobs` (`8 MiB`), aligned with
/// `impromptu_feedback::MAX_FEEDBACK_IMAGE_BYTES` and the client offline blob-cache entry cap so
/// typical phone photos and short video clips upload without artificial `2 MiB` rejections.
pub(crate) const MAX_BLOB_BYTES: usize = impromptu_feedback::MAX_FEEDBACK_IMAGE_BYTES;
/// Base64 plugin-RPC attachment cap (`2 MiB`, keeping JSON-RPC round-trips tightly bounded).
pub(crate) const MAX_RPC_ATTACHMENT_BYTES: usize = DEFAULT_MAX_BLOB_BYTES;
pub(crate) const DEFAULT_RECENT_BLOBS_LIMIT: usize = 16;
pub(crate) const MAX_RECENT_BLOBS_LIMIT: usize = 40;

const SENSITIVE_RECENT_FILES: &[&str] = &[
    ".env",
    ".envrc",
    ".netrc",
    "_netrc",
    ".git-credentials",
    ".git_credentials",
    ".npmrc",
    ".pypirc",
    ".dockercfg",
    ".htpasswd",
    ".pgpass",
    "auth.json",
    "application_default_credentials.json",
];
const SENSITIVE_RECENT_STEMS: &[&str] = &[
    "token",
    "tokens",
    "secrets",
    "credential",
    "credentials",
    "service_account",
    "service-account",
];
const SENSITIVE_RECENT_STEM_SUFFIXES: &[&str] = &[
    "_token",
    "-token",
    "_tokens",
    "-tokens",
    "_secret",
    "-secret",
    "_secrets",
    "-secrets",
    "_credentials",
    "-credentials",
    "_private_key",
    "-private-key",
];
const SENSITIVE_RECENT_EXTS: &[&str] = &[
    "pem", "key", "p12", "pfx", "jks", "keystore", "kdbx", "ppk", "token", "tokens", "secret",
    "secrets",
];
const SSH_KEY_PREFIXES: &[&str] = &["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa", "id_xmss"];

/// Domain error returned when persisting blob bytes via [`store_blob_bytes_as`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BlobStoreError {
    Invalid(String),
    Internal(String),
}

/// Returns `true` for container MIME types eligible for client-side `blob:` `<video>` thumbnails.
/// `GET /api/blobs/{id}` still serves non-images as sandboxed `application/octet-stream` downloads.
pub(crate) fn is_safe_preview_video(mime: &str) -> bool {
    matches!(mime, "video/mp4" | "video/webm" | "video/quicktime" | "video/ogg")
}

fn is_sensitive_recent_stem(stem: &str) -> bool {
    !stem.is_empty()
        && (SENSITIVE_RECENT_STEMS.contains(&stem)
            || SENSITIVE_RECENT_STEM_SUFFIXES
                .iter()
                .any(|sfx| stem.ends_with(sfx) && stem.len() > sfx.len())
            || is_sensitive_key_name(stem))
}

/// Returns `true` when a filename looks like an auth, key, or secret artifact that must never be
/// surfaced in the recent-attachments tray.
pub(crate) fn is_sensitive_recent_filename(raw: &str) -> bool {
    let base = raw.trim().rsplit(['/', '\\']).next().unwrap_or("").to_ascii_lowercase();
    if base.is_empty() {
        return false;
    }
    if base.starts_with(".env.")
        || base.starts_with(".env_")
        || base.starts_with(".env-")
        || SENSITIVE_RECENT_FILES.contains(&base.as_str())
        || (base.starts_with("client_secret_") && base.ends_with(".json"))
    {
        return true;
    }
    if SSH_KEY_PREFIXES.iter().any(|p| {
        base == *p || base.strip_prefix(p).is_some_and(|rest| rest.starts_with(['.', '_', '-']))
    }) {
        return true;
    }
    if let Some((stem, ext)) = base.rsplit_once('.') {
        if !stem.is_empty() && SENSITIVE_RECENT_EXTS.contains(&ext) {
            return true;
        }
        if is_sensitive_recent_stem(stem.trim_start_matches('.')) {
            return true;
        }
    }
    is_sensitive_recent_stem(base.trim_start_matches('.'))
}

fn build_blob_json(
    blob: &StoredBlobMeta,
    base_path: &str,
    store_id: Option<&str>,
    include_blob_id: bool,
) -> Value {
    let mut map = Map::with_capacity(13);
    if let Some(sid) = store_id {
        map.insert("ok".into(), Value::Bool(true));
        map.insert("store_id".into(), Value::String(sid.to_string()));
    }
    map.insert("id".into(), Value::String(blob.id.clone()));
    if include_blob_id {
        map.insert("blobId".into(), Value::String(blob.id.clone()));
    }
    map.insert("url".into(), Value::String(format!("{base_path}/api/blobs/{}", blob.id)));
    map.insert("filename".into(), Value::String(blob.filename.clone()));
    map.insert("mime_type".into(), Value::String(blob.mime_type.clone()));
    map.insert("size_bytes".into(), json!(blob.size_bytes));
    map.insert("created_ms".into(), json!(blob.created_ms));
    map.insert("is_image".into(), Value::Bool(is_safe_inline_image(&blob.mime_type)));
    map.insert("is_video".into(), Value::Bool(is_safe_preview_video(&blob.mime_type)));
    Value::Object(map)
}

pub(crate) fn blob_meta_json(store_id: &str, blob: &StoredBlobMeta, base_path: &str) -> Value {
    build_blob_json(blob, base_path, Some(store_id), false)
}

pub(crate) fn recent_blob_item_json(blob: &StoredBlobMeta, base_path: &str) -> Value {
    build_blob_json(blob, base_path, None, true)
}

pub(crate) fn stored_attachment_json(
    store_id: &str,
    blob: &StoredBlobMeta,
    base_path: &str,
    source_key: &str,
    rel_path: Option<String>,
) -> Value {
    let mut out = build_blob_json(blob, base_path, Some(store_id), true);
    out["source"] = Value::String(source_key.to_string());
    if let Some(p) = rel_path.filter(|p| !p.is_empty()) {
        out["path"] = Value::String(p);
    }
    out
}

pub(crate) fn store_blob_bytes_as(
    store: &Store,
    caller: &Caller,
    raw_mime_type: Option<&str>,
    raw_filename: Option<&str>,
    data: &[u8],
) -> Result<(StoredBlobMeta, bool), BlobStoreError> {
    put_blob_in_store(store, caller, raw_mime_type, raw_filename, data, MAX_BLOB_BYTES).map_err(
        |e| {
            if e.contains("must not be empty") || e.contains("exceeds") || e.contains("too large") {
                BlobStoreError::Invalid(e)
            } else {
                BlobStoreError::Internal(e)
            }
        },
    )
}

fn node_created_ms(node: &Node) -> i64 {
    node.body.get("created_ms").and_then(Value::as_i64).unwrap_or(node.updated_at)
}

fn has_restricted_blob_tag(node: &Node) -> bool {
    node.tags.iter().any(|t| matches!(t.as_str(), "secret" | "auth" | "sensitive" | "private"))
}

fn collect_recent_owned_blobs(
    store: &Store,
    owner: &str,
    mut nodes: Vec<Node>,
    limit: usize,
    seen: &mut HashSet<String>,
    out: &mut Vec<StoredBlobMeta>,
) {
    nodes.sort_by(|a, b| {
        node_created_ms(b).cmp(&node_created_ms(a)).then_with(|| a.id.cmp(&b.id))
    });
    let max_bytes = MAX_BLOB_BYTES as i64;
    for node in nodes {
        if out.len() >= limit {
            break;
        }
        if node.deleted || node.owner != owner || has_restricted_blob_tag(&node) {
            continue;
        }
        // Require the canonical `blob:<sha256>` node ID so another principal cannot spoof a
        // `blob_ref` node pointing at someone else's blob hash.
        let Some(id) = node.id.strip_prefix(BLOB_NODE_PREFIX) else {
            continue;
        };
        if !is_valid_64_hex(id) || !seen.insert(id.to_string()) {
            continue;
        }
        let raw_name = node.body.get("filename").and_then(Value::as_str).unwrap_or("");
        if is_sensitive_recent_filename(raw_name) {
            continue;
        }
        let Some(meta) = get_blob_meta_from_store(store, id).ok().flatten() else {
            continue;
        };
        if meta.size_bytes <= 0
            || meta.size_bytes > max_bytes
            || is_sensitive_recent_filename(&meta.filename)
        {
            continue;
        }
        out.push(meta);
    }
}

/// Lists the newest disk-backed, non-sensitive `blob_ref` attachments strictly owned by `owner`.
/// Drives from the sparse `blob_ref` tag index first, falling back to the owner-filtered index
/// only when the initial window is saturated by other principals' blobs.
pub(crate) fn list_recent_blobs_for_owner(
    store: &Store,
    owner: &str,
    limit: usize,
) -> Result<Vec<StoredBlobMeta>, String> {
    let lim = limit.clamp(1, MAX_RECENT_BLOBS_LIMIT);
    let scan_limit = MAX_BLOB_LIST_LIMIT;
    let first = store.node_query(NodeQuery {
        tags: vec![BLOB_REF_TAG.into()],
        limit: Some(scan_limit),
        ..Default::default()
    })?;
    let saturated = first.len() >= scan_limit;
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(lim);
    collect_recent_owned_blobs(store, owner, first, lim, &mut seen, &mut out);
    if saturated && out.len() < lim {
        let owned = store.node_query(NodeQuery {
            owner: Some(owner.to_string()),
            tags: vec![BLOB_REF_TAG.into()],
            limit: Some(scan_limit),
            ..Default::default()
        })?;
        collect_recent_owned_blobs(store, owner, owned, lim, &mut seen, &mut out);
    }
    out.sort_by(|a, b| b.created_ms.cmp(&a.created_ms).then_with(|| a.id.cmp(&b.id)));
    out.truncate(lim);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_recent_filename_filters_credentials_and_allows_normal_files() {
        for blocked in [
            ".env",
            ".env.local",
            ".env_prod",
            ".env-dev",
            ".envrc",
            ".netrc",
            ".npmrc",
            ".git-credentials",
            "auth.json",
            "id_rsa",
            "id_ed25519.pub",
            "id_ecdsa_work",
            "server.pem",
            "tls.key",
            "bundle.p12",
            "vault.kdbx",
            "credentials",
            "credentials.json",
            "client_secret_123.json",
            "service_account.json",
            "service-account.json",
            "application_default_credentials.json",
            "token",
            ".token",
            "tokens",
            ".tokens",
            "secret",
            ".secret",
            "secrets",
            "api_token.txt",
            "api_key.txt",
            "github_token.txt",
            "secrets.yaml",
            "dir/sub/.env",
            "C:\\Users\\x\\id_rsa",
        ] {
            assert!(
                is_sensitive_recent_filename(blocked),
                "expected '{blocked}' to be filtered"
            );
        }
        for allowed in [
            "README.md",
            "photo.jpg",
            "clip.mp4",
            "screen.png",
            "auth.rs",
            "keyboard.ts",
            "monkey.webp",
            "tokenizer.py",
            "notes.txt",
            "report.pdf",
            "IMG_0421.HEIC",
        ] {
            assert!(
                !is_sensitive_recent_filename(allowed),
                "expected '{allowed}' to be allowed"
            );
        }
    }

    #[test]
    fn safe_preview_video_allowlist_is_strict() {
        assert!(is_safe_preview_video("video/mp4"));
        assert!(is_safe_preview_video("video/webm"));
        assert!(is_safe_preview_video("video/quicktime"));
        assert!(is_safe_preview_video("video/ogg"));
        assert!(!is_safe_preview_video("text/html"));
        assert!(!is_safe_preview_video("image/svg+xml"));
        assert!(!is_safe_preview_video("video/x-msvideo"));
        assert!(!is_safe_preview_video("application/octet-stream"));
    }

    #[test]
    fn blob_json_builders_preserve_exact_wire_shapes() {
        let meta = StoredBlobMeta {
            id: "a".repeat(64),
            path: format!("blobs/{}", "a".repeat(64)),
            mime_type: "video/mp4".into(),
            filename: "clip.mp4".into(),
            size_bytes: 42,
            created_ms: 1_700_000_000_000,
        };
        let url = format!("/imp/api/blobs/{}", meta.id);
        assert_eq!(
            blob_meta_json("primary", &meta, "/imp").to_string(),
            json!({
                "ok": true,
                "store_id": "primary",
                "id": meta.id,
                "url": url,
                "filename": "clip.mp4",
                "mime_type": "video/mp4",
                "size_bytes": 42,
                "created_ms": 1_700_000_000_000_i64,
                "is_image": false,
                "is_video": true,
            })
            .to_string()
        );
        assert_eq!(
            recent_blob_item_json(&meta, "/imp").to_string(),
            json!({
                "id": meta.id,
                "blobId": meta.id,
                "url": url,
                "filename": "clip.mp4",
                "mime_type": "video/mp4",
                "size_bytes": 42,
                "created_ms": 1_700_000_000_000_i64,
                "is_image": false,
                "is_video": true,
            })
            .to_string()
        );
        let with_path = stored_attachment_json(
            "primary",
            &meta,
            "/imp",
            "fs:files",
            Some("src/clip.mp4".into()),
        );
        assert_eq!(
            with_path.to_string(),
            json!({
                "ok": true,
                "store_id": "primary",
                "id": meta.id,
                "blobId": meta.id,
                "url": url,
                "filename": "clip.mp4",
                "mime_type": "video/mp4",
                "size_bytes": 42,
                "created_ms": 1_700_000_000_000_i64,
                "is_image": false,
                "is_video": true,
                "source": "fs:files",
                "path": "src/clip.mp4",
            })
            .to_string()
        );
        let empty_path =
            stored_attachment_json("primary", &meta, "/imp", "fs:files", Some(String::new()));
        assert!(empty_path.get("path").is_none());
    }
}
