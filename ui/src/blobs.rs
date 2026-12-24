//! Non-HTTP blob size caps, preview-MIME and sensitive-filename policy, metadata JSON formatting,
//! and owner-scoped recent-blob listing. Delegates content-addressed disk persistence
//! (`<state_dir>/blobs/<sha256>`) and `blob_ref` pointer nodes to [`impromptu_services::blobs`].

use crate::multistore::extract_store_id_param;
use crate::server::ApiErr;
use axum::http::StatusCode;
use impromptu_core::redact::is_sensitive_key_name;
use impromptu_services::blobs::{
    get_blob_meta_from_node, is_safe_inline_image, is_valid_64_hex, parse_thumbnail_request,
    put_blob_in_store, BlobViewError, StoredBlobMeta, ThumbnailTier, BLOB_NODE_PREFIX,
    BLOB_REF_TAG, DEFAULT_MAX_BLOB_BYTES, DEFAULT_THUMB_TIER, MAX_BLOB_LIST_LIMIT,
};
use impromptu_store::{opt_trimmed, Caller, Node, NodeQuery, Store};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

/// Direct binary upload cap for `POST /api/blobs` (`8 MiB`), aligned with
/// `impromptu_feedback::MAX_FEEDBACK_IMAGE_BYTES` and the client offline blob-cache entry cap so
/// typical phone photos and short video clips upload without artificial `2 MiB` rejections.
pub(crate) const MAX_BLOB_BYTES: usize = impromptu_feedback::MAX_FEEDBACK_IMAGE_BYTES;
/// Base64 plugin-RPC attachment cap (`2 MiB`, keeping JSON-RPC round-trips tightly bounded).
pub(crate) const MAX_RPC_ATTACHMENT_BYTES: usize = DEFAULT_MAX_BLOB_BYTES;
pub(crate) const DEFAULT_RECENT_BLOBS_LIMIT: usize = 16;
pub(crate) const MAX_RECENT_BLOBS_LIMIT: usize = 40;
/// Canonical compact thumbnail tier advertised for 56x56 recent-attachment tray previews.
pub(crate) const RECENT_THUMB_TIER: ThumbnailTier = ThumbnailTier::W320;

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

/// Domain error returned when persisting or reading blobs via [`crate::blobs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BlobStoreError {
    Invalid(String),
    NotFound(String),
    Unprocessable(String),
    Busy(String),
    Internal(String),
}

impl From<BlobViewError> for BlobStoreError {
    fn from(err: BlobViewError) -> Self {
        match err {
            BlobViewError::Invalid(msg) => Self::Invalid(msg),
            BlobViewError::NotFound(msg) => Self::NotFound(msg),
            BlobViewError::Unprocessable(msg) => Self::Unprocessable(msg),
            BlobViewError::Busy(msg) => Self::Busy(msg),
            BlobViewError::Internal(msg) => Self::Internal(msg),
        }
    }
}

impl From<BlobStoreError> for ApiErr {
    fn from(err: BlobStoreError) -> Self {
        match err {
            BlobStoreError::Invalid(msg) => ApiErr::bad(msg),
            BlobStoreError::NotFound(msg) => ApiErr::not_found(msg),
            BlobStoreError::Unprocessable(msg) => ApiErr(StatusCode::UNPROCESSABLE_ENTITY, msg),
            BlobStoreError::Busy(msg) => ApiErr(StatusCode::SERVICE_UNAVAILABLE, msg),
            BlobStoreError::Internal(msg) => ApiErr(StatusCode::INTERNAL_SERVER_ERROR, msg),
        }
    }
}

/// Extracts the target mounted store from `store_id` or its `store` query alias, rejecting
/// conflicting values so callers passing `?store=other` never silently read the active store.
pub(crate) fn extract_blob_store_id(q: &HashMap<String, String>) -> Result<Option<String>, ApiErr> {
    let sid = extract_store_id_param(q, None)?;
    let alias = opt_trimmed(q.get("store").map(String::as_str));
    if let (Some(a), Some(b)) = (&sid, &alias) {
        if a != b {
            return Err(ApiErr::bad("conflicting store_id and store in query"));
        }
    }
    Ok(sid.or(alias))
}

/// Parses optional `?w=<px>` / `?thumb=1` query parameters into a canonical [`ThumbnailTier`].
pub(crate) fn parse_blob_thumb_tier(
    q: &HashMap<String, String>,
) -> Result<Option<ThumbnailTier>, ApiErr> {
    parse_thumbnail_request(q.get("w").map(String::as_str), q.get("thumb").map(String::as_str))
        .map_err(ApiErr::bad)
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
    thumb_tier: ThumbnailTier,
) -> Value {
    let mut map = Map::with_capacity(16);
    if let Some(sid) = store_id {
        map.insert("ok".into(), Value::Bool(true));
        map.insert("store_id".into(), Value::String(sid.to_string()));
    }
    map.insert("id".into(), Value::String(blob.id.clone()));
    if include_blob_id {
        map.insert("blobId".into(), Value::String(blob.id.clone()));
    }
    let url = format!("{base_path}/api/blobs/{}", blob.id);
    let is_image = is_safe_inline_image(&blob.mime_type);
    map.insert("url".into(), Value::String(url.clone()));
    if is_image {
        if let (Some(w), Some(h)) = (blob.width, blob.height) {
            if w > thumb_tier.width() {
                map.insert(
                    "thumb_url".into(),
                    Value::String(format!("{url}?w={}", thumb_tier.width())),
                );
            }
            map.insert("width".into(), json!(w));
            map.insert("height".into(), json!(h));
        }
    }
    map.insert("filename".into(), Value::String(blob.filename.clone()));
    map.insert("mime_type".into(), Value::String(blob.mime_type.clone()));
    map.insert("size_bytes".into(), json!(blob.size_bytes));
    map.insert("created_ms".into(), json!(blob.created_ms));
    map.insert("is_image".into(), Value::Bool(is_image));
    map.insert("is_video".into(), Value::Bool(is_safe_preview_video(&blob.mime_type)));
    Value::Object(map)
}

pub(crate) fn blob_meta_json(store_id: &str, blob: &StoredBlobMeta, base_path: &str) -> Value {
    build_blob_json(blob, base_path, Some(store_id), false, DEFAULT_THUMB_TIER)
}

pub(crate) fn recent_blob_item_json(blob: &StoredBlobMeta, base_path: &str) -> Value {
    build_blob_json(blob, base_path, None, true, RECENT_THUMB_TIER)
}

pub(crate) fn stored_attachment_json(
    store_id: &str,
    blob: &StoredBlobMeta,
    base_path: &str,
    source_key: &str,
    rel_path: Option<String>,
) -> Value {
    let mut out = build_blob_json(blob, base_path, Some(store_id), true, DEFAULT_THUMB_TIER);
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
        let Some(meta) = get_blob_meta_from_node(store, &node).ok().flatten() else {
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
            width: None,
            height: None,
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

        let wide_img = StoredBlobMeta {
            id: "b".repeat(64),
            path: format!("blobs/{}", "b".repeat(64)),
            mime_type: "image/png".into(),
            filename: "shot.png".into(),
            size_bytes: 500_000,
            created_ms: 1_700_000_000_000,
            width: Some(1440),
            height: Some(900),
        };
        let wide_json = blob_meta_json("primary", &wide_img, "/imp");
        assert_eq!(wide_json["width"], 1440);
        assert_eq!(wide_json["height"], 900);
        assert_eq!(wide_json["thumb_url"], format!("/imp/api/blobs/{}?w=640", wide_img.id));
        let wide_recent = recent_blob_item_json(&wide_img, "/imp");
        assert_eq!(wide_recent["thumb_url"], format!("/imp/api/blobs/{}?w=320", wide_img.id));
        assert_eq!(wide_recent["url"], format!("/imp/api/blobs/{}", wide_img.id));

        let threshold_img = StoredBlobMeta { width: Some(640), height: Some(400), ..wide_img.clone() };
        let threshold_json = blob_meta_json("primary", &threshold_img, "/imp");
        assert_eq!(threshold_json["width"], 640);
        assert_eq!(threshold_json["height"], 400);
        assert!(threshold_json.get("thumb_url").is_none());
        let threshold_recent = recent_blob_item_json(&threshold_img, "/imp");
        assert_eq!(threshold_recent["thumb_url"], format!("/imp/api/blobs/{}?w=320", wide_img.id));

        let small_recent_img = StoredBlobMeta { width: Some(320), height: Some(200), ..wide_img.clone() };
        let small_recent = recent_blob_item_json(&small_recent_img, "/imp");
        assert_eq!(small_recent["width"], 320);
        assert!(small_recent.get("thumb_url").is_none());

        let svg_meta = StoredBlobMeta { mime_type: "image/svg+xml".into(), ..wide_img };
        let svg_json = blob_meta_json("primary", &svg_meta, "/imp");
        assert!(svg_json.get("width").is_none());
        assert!(svg_json.get("thumb_url").is_none());
        assert!(recent_blob_item_json(&svg_meta, "/imp").get("thumb_url").is_none());
    }

    #[test]
    fn blob_store_id_query_accepts_alias_and_rejects_conflicts() {
        let q = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
            pairs.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
        };
        assert_eq!(extract_blob_store_id(&q(&[])).ok(), Some(None));
        assert_eq!(
            extract_blob_store_id(&q(&[("store_id", "other")])).ok(),
            Some(Some("other".to_string()))
        );
        assert_eq!(
            extract_blob_store_id(&q(&[("store", "other")])).ok(),
            Some(Some("other".to_string()))
        );
        assert_eq!(
            extract_blob_store_id(&q(&[("store_id", "other"), ("store", "other")])).ok(),
            Some(Some("other".to_string()))
        );
        assert!(extract_blob_store_id(&q(&[("store_id", "default"), ("store", "other")])).is_err());
    }

    #[test]
    fn list_recent_blobs_avoids_per_blob_node_get_reads() {
        use impromptu_store::{
            in_memory_store, CommitError, CommitOp, CommitResult, Handle, Precondition,
            StoreBackend, StoreFileAction, StoreFileResult, StoreRead, StoreReadResult,
            StoreSubscription, TableSchema, TableSpec,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        struct CountingBackend {
            inner: Arc<dyn StoreBackend>,
            node_gets: AtomicUsize,
            node_queries: AtomicUsize,
        }

        impl StoreBackend for CountingBackend {
            fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
                self.inner.ensure_table(schema)
            }
            fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
                self.inner.ensure_table_spec(spec)
            }
            fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
                self.inner.commit(pre, ops)
            }
            fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
                match &req {
                    StoreRead::Node { .. } => {
                        self.node_gets.fetch_add(1, Ordering::Relaxed);
                    }
                    StoreRead::Nodes { .. } => {
                        self.node_queries.fetch_add(1, Ordering::Relaxed);
                    }
                    _ => {}
                }
                self.inner.read(req)
            }
            fn try_read_table_spec(
                &self,
                spec: &TableSpec,
                req: StoreRead,
            ) -> Result<Option<StoreReadResult>, String> {
                self.inner.try_read_table_spec(spec, req)
            }
            fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
                self.inner.subscribe(handles)
            }
            fn subscribe_all(&self) -> StoreSubscription {
                self.inner.subscribe_all()
            }
            fn file_action(&self, path: &str, action: StoreFileAction) -> Result<StoreFileResult, String> {
                self.inner.file_action(path, action)
            }
        }

        let base = in_memory_store();
        let alice = Caller::human("alice").unwrap();
        for i in 0..8 {
            let name = format!("item-{i}.txt");
            let data = format!("payload-{i}");
            store_blob_bytes_as(&base, &alice, Some("text/plain"), Some(&name), data.as_bytes())
                .unwrap();
        }
        let counter = Arc::new(CountingBackend {
            inner: Arc::clone(base.backend()),
            node_gets: AtomicUsize::new(0),
            node_queries: AtomicUsize::new(0),
        });
        let wrapped = Store::from_backend_unhooked(counter.clone());
        let listed = list_recent_blobs_for_owner(&wrapped, "human:alice", 16).unwrap();
        assert_eq!(listed.len(), 8);
        assert_eq!(counter.node_queries.load(Ordering::Relaxed), 1);
        assert_eq!(counter.node_gets.load(Ordering::Relaxed), 0, "expected 0 redundant node_get reads");
    }
}
