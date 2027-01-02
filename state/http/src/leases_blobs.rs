//! Generic fenced `lease:<namespace>:<key>` CAS endpoints (§4.1) and
//! content-addressed small-blob endpoints backed by `StoreBackend::file_action`
//! with `blob:<sha256>` `blob_ref` ACL enforcement.

use crate::auth::AuthContext;
use crate::client::HttpStoreError;
use crate::config::{ApiError, ErrorCode, DISCOVERY_PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER};
use crate::etag::{if_none_match_matches, stamp_sync_headers, PRIVATE_CACHE_CONTROL, PRIVATE_VARY};
use crate::handlers::{
    execute_authorized_commit, extract_json, fetch_sync_meta, json_no_store, CommitRequest,
};
use crate::server::{run_blocking, AppState};
use axum::body::{Body, Bytes};
use axum::extract::rejection::{BytesRejection, JsonRejection};
use axum::extract::{Extension, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use axum::Json;
use image::codecs::gif::GifDecoder;
use image::codecs::jpeg::{JpegDecoder, JpegEncoder};
use image::codecs::png::{PngDecoder, PngEncoder};
use image::codecs::webp::{WebPDecoder, WebPEncoder};
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{
    DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder as _, ImageError, ImageFormat,
    Limits,
};
use impromptu_core::state::{
    validate_boot_id, validate_id, CommitOp, Node, NodeKind, NodeSchema, Precondition,
    StoreFileAction, StoreFileResult, StoreRead, StoreReadResult, MAX_STORE_FILE_ACTION_BYTES,
    OMITTED_ACTOR,
};
use impromptu_store::{
    Caller, CommitAuthResolver, CommitError, CommitMeta, CommitResult, GraphSchemaRegistry, SessionReadPolicy, Store,
    StoreBackend,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::Cursor;
use std::sync::Arc;

/// Minimum clamped lease TTL in milliseconds (5 s).
pub const MIN_LEASE_TTL_MS: i64 = 5_000;
/// Maximum clamped lease TTL in milliseconds (5 min).
pub const MAX_LEASE_TTL_MS: i64 = 300_000;
/// Default lease TTL in milliseconds (60 s).
pub const DEFAULT_LEASE_TTL_MS: i64 = 60_000;

/// Commit hooks add the nodes they read to the preconditions, so an unrelated write can fail a
/// lease commit. It is retried up to this many attempts while the lease node is unchanged.
const MAX_LEASE_COMMIT_ATTEMPTS: u32 = 5;
const LEASE_TAG: &str = "lease";
const LEASE_COMPLETED_TAG: &str = "status:completed";
const RESERVED_LEASE_NAMESPACE: &str = "store";
const BLOB_DIR_PREFIX: &str = "blobs";
const BLOB_NODE_PREFIX: &str = "blob:";
const BLOB_REF_TAG: &str = "blob_ref";
const MAX_MIME_BYTES: usize = 128;
const MAX_THUMB_SOURCE_DIM: u32 = 8_192;
const MAX_THUMB_SOURCE_PIXELS: u64 = 32_000_000;
const MAX_THUMB_DECODE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;
const MAX_RASTER_AUX_ALLOC_BYTES: u64 = 8 * 1024 * 1024;
const THUMB_JPEG_QUALITY: u8 = 80;

/// Registers the neutral `lease` and `blob_ref` node kinds written by
/// `/api/v1/leases/*` and `/api/v1/blobs/*` when absent, preserving any
/// stricter schema already registered by a dialect pack.
pub fn register_store_http_graph_schemas(reg: &mut GraphSchemaRegistry) -> Result<(), String> {
    for kind in [LEASE_TAG, BLOB_REF_TAG] {
        if reg.node_schema(kind).is_none() {
            reg.register_node(NodeSchema::new(NodeKind::new(kind)?))?;
        }
    }
    Ok(())
}

/// Stored body of a `lease:<namespace>:<key>` node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseRecord {
    pub holder_principal: String,
    pub holder_boot_id: String,
    pub fencing_token: u64,
    pub acquired_at_ms: i64,
    pub expires_at_ms: i64,
    pub ttl_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at_ms: Option<i64>,
}

/// Response returned by `/api/v1/leases/{acquire,renew,release}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseResponse {
    pub id: String,
    pub version: u64,
    pub completed: bool,
    pub lease: LeaseRecord,
}

/// Request body for `POST /api/v1/leases/acquire`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseAcquireRequest {
    pub namespace: String,
    pub key: String,
    pub holder_boot_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<i64>,
}

/// Request body for `POST /api/v1/leases/renew`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseRenewRequest {
    pub namespace: String,
    pub key: String,
    pub holder_boot_id: String,
    pub fencing_token: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<i64>,
}

/// Request body for `POST /api/v1/leases/release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseReleaseRequest {
    pub namespace: String,
    pub key: String,
    pub holder_boot_id: String,
    pub fencing_token: u64,
    #[serde(default)]
    pub complete: bool,
}

/// Metadata returned by `POST /api/v1/blobs` and `PUT /api/v1/blobs/{sha256}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobMetadata {
    pub id: String,
    pub sha256: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub created: bool,
}

fn build_lease_id(namespace: &str, key: &str) -> Result<String, ApiError> {
    let ns = namespace.trim();
    let k = key.trim();
    if ns.is_empty()
        || ns.contains(':')
        || !ns
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    {
        return Err(ApiError::bad_request(
            "lease namespace must match [a-z0-9_-]+",
        ));
    }
    if ns == RESERVED_LEASE_NAMESPACE {
        return Err(ApiError::forbidden());
    }
    if k.is_empty() || k.chars().any(char::is_control) {
        return Err(ApiError::bad_request("lease key must be non-empty"));
    }
    let id = format!("lease:{ns}:{k}");
    validate_id("lease id", &id).map_err(ApiError::bad_request)?;
    Ok(id)
}

fn clamp_lease_ttl(raw: Option<i64>) -> i64 {
    raw.unwrap_or(DEFAULT_LEASE_TTL_MS)
        .clamp(MIN_LEASE_TTL_MS, MAX_LEASE_TTL_MS)
}

fn filter_visible_node(
    policy: &SessionReadPolicy,
    backend: &dyn StoreBackend,
    read_res: StoreReadResult,
) -> Result<Option<Node>, ApiError> {
    match read_res {
        StoreReadResult::Node(Some(node)) if !node.deleted => {
            let visible = policy
                .is_node_visible_for_backend(backend, &node)
                .map_err(ApiError::from_rpc_error)?;
            if !visible {
                return Err(ApiError::forbidden());
            }
            Ok(Some(node))
        }
        StoreReadResult::Node(_) => Ok(None),
        _ => Err(ApiError::internal()),
    }
}

async fn read_visible_node(
    state: &AppState,
    auth: &AuthContext,
    id: String,
) -> Result<Option<Node>, ApiError> {
    let policy = auth.session.read_policy();
    let backend = Arc::clone(state.store.backend());
    let scoped_store = auth.scoped_store.clone();
    run_blocking(move || {
        let read_res = match scoped_store.as_ref() {
            Some(scoped) => scoped
                .read(StoreRead::Node { id })
                .map_err(|e| crate::scopes::map_scoped_store_err(scoped, e))?,
            None => backend
                .read(StoreRead::Node { id })
                .map_err(ApiError::bad_request)?,
        };
        filter_visible_node(&policy, backend.as_ref(), read_res)
    })
    .await
}

#[derive(Clone, Copy)]
enum BlobFileAccess {
    Read,
    WriteNoClobber,
}

fn resolve_blob_auth_resolver(state: &AppState, auth: &AuthContext) -> Option<CommitAuthResolver> {
    auth.session
        .server()
        .auth_resolver()
        .cloned()
        .or_else(|| {
            state.store.hooks_context_snapshot().and_then(|ctx| {
                ctx.extensions
                    .get::<CommitAuthResolver>()
                    .map(|r| (*r).clone())
            })
        })
}

async fn read_authorized_blob_node(
    state: &AppState,
    auth: &AuthContext,
    node_id: String,
    rel_path: String,
    access: BlobFileAccess,
) -> Result<Option<Node>, ApiError> {
    auth.require_unscoped()?;
    let policy = auth.session.read_policy();
    let resolver = resolve_blob_auth_resolver(state, auth);
    let backend = Arc::clone(state.store.backend());
    run_blocking(move || {
        match access {
            BlobFileAccess::Read => {
                policy.authorize_file_read_for_backend(backend.as_ref(), &rel_path, resolver.as_ref())
            }
            BlobFileAccess::WriteNoClobber => policy.authorize_file_write_noclobber_for_backend(
                backend.as_ref(),
                &rel_path,
                resolver.as_ref(),
            ),
        }
        .map_err(ApiError::from_rpc_error)?;
        let read_res = backend
            .read(StoreRead::Node { id: node_id })
            .map_err(|_| ApiError::internal())?;
        filter_visible_node(&policy, backend.as_ref(), read_res)
    })
    .await
}

fn parse_lease_node(node: &Node) -> Result<LeaseRecord, ApiError> {
    serde_json::from_value(node.body.clone())
        .map_err(|_| ApiError::conflict("existing lease node has invalid schema"))
}

fn lease_response_from_node(node: &Node) -> Result<LeaseResponse, ApiError> {
    Ok(LeaseResponse {
        id: node.id.clone(),
        version: node.version,
        completed: node.has_tag(LEASE_COMPLETED_TAG),
        lease: parse_lease_node(node)?,
    })
}

fn plan_lease_acquire(
    id: &str,
    caller: String,
    boot_id: String,
    ttl_ms: i64,
    existing: Option<&Node>,
    now_ms: i64,
) -> Result<(u64, Vec<CommitOp>), ApiError> {
    let expires_at_ms = now_ms.saturating_add(ttl_ms);
    match existing {
        None => {
            let record = LeaseRecord {
                holder_principal: caller,
                holder_boot_id: boot_id,
                fencing_token: 1,
                acquired_at_ms: now_ms,
                expires_at_ms,
                ttl_ms,
                completed_at_ms: None,
            };
            Ok((
                0,
                vec![CommitOp::PutNode {
                    id: Some(id.to_string()),
                    tags: vec![LEASE_TAG.to_string()],
                    owner: OMITTED_ACTOR.to_string(),
                    body: serde_json::to_value(record).map_err(|_| ApiError::internal())?,
                }],
            ))
        }
        Some(node) => {
            if node.has_tag(LEASE_COMPLETED_TAG) {
                return Err(ApiError::conflict("lease is already completed"));
            }
            let prev = parse_lease_node(node)?;
            let same_holder = prev.holder_principal == caller && prev.holder_boot_id == boot_id;
            if !same_holder && now_ms < prev.expires_at_ms {
                return Err(ApiError::conflict("lease is currently held"));
            }
            let next_token = prev
                .fencing_token
                .checked_add(1)
                .ok_or_else(|| ApiError::conflict("lease fencing_token overflow"))?;
            let record = LeaseRecord {
                holder_principal: caller,
                holder_boot_id: boot_id,
                fencing_token: next_token,
                acquired_at_ms: now_ms,
                expires_at_ms,
                ttl_ms,
                completed_at_ms: None,
            };
            Ok((
                node.version,
                vec![CommitOp::PatchNode {
                    id: id.to_string(),
                    patch: serde_json::to_value(record).map_err(|_| ApiError::internal())?,
                    actor: OMITTED_ACTOR.to_string(),
                }],
            ))
        }
    }
}

fn plan_lease_renew(
    id: &str,
    caller: &str,
    boot_id: &str,
    req: &LeaseRenewRequest,
    node: &Node,
    now_ms: i64,
) -> Result<(u64, Vec<CommitOp>), ApiError> {
    if node.has_tag(LEASE_COMPLETED_TAG) {
        return Err(ApiError::conflict("lease is already completed"));
    }
    let prev = parse_lease_node(node)?;
    if prev.holder_principal != caller
        || prev.holder_boot_id != boot_id
        || prev.fencing_token != req.fencing_token
    {
        return Err(ApiError::conflict("lease holder or fencing_token mismatch"));
    }
    if now_ms >= prev.expires_at_ms {
        return Err(ApiError::conflict("lease has expired"));
    }
    let ttl_ms = clamp_lease_ttl(req.ttl_ms.or(Some(prev.ttl_ms)));
    let patch = json!({
        "holder_principal": prev.holder_principal,
        "holder_boot_id": prev.holder_boot_id,
        "fencing_token": prev.fencing_token,
        "acquired_at_ms": prev.acquired_at_ms,
        "expires_at_ms": now_ms.saturating_add(ttl_ms),
        "ttl_ms": ttl_ms,
    });
    Ok((
        node.version,
        vec![CommitOp::PatchNode {
            id: id.to_string(),
            patch,
            actor: OMITTED_ACTOR.to_string(),
        }],
    ))
}

fn plan_lease_release(
    id: &str,
    caller: &str,
    boot_id: &str,
    req: &LeaseReleaseRequest,
    node: &Node,
    now_ms: i64,
) -> Result<(u64, Vec<CommitOp>), ApiError> {
    if node.has_tag(LEASE_COMPLETED_TAG) {
        return Err(ApiError::conflict("lease is already completed"));
    }
    let prev = parse_lease_node(node)?;
    if prev.holder_principal != caller
        || prev.holder_boot_id != boot_id
        || prev.fencing_token != req.fencing_token
    {
        return Err(ApiError::conflict("lease holder or fencing_token mismatch"));
    }
    if req.complete && now_ms >= prev.expires_at_ms {
        return Err(ApiError::conflict("cannot complete an expired lease"));
    }
    let mut patch = json!({
        "holder_boot_id": "",
        "expires_at_ms": 0,
        "fencing_token": prev.fencing_token,
    });
    if req.complete {
        patch["completed_at_ms"] = json!(now_ms);
    }
    let mut ops = vec![CommitOp::PatchNode {
        id: id.to_string(),
        patch,
        actor: OMITTED_ACTOR.to_string(),
    }];
    if req.complete {
        ops.push(CommitOp::AddTags {
            id: id.to_string(),
            tags: vec![LEASE_COMPLETED_TAG.to_string()],
            actor: OMITTED_ACTOR.to_string(),
        });
    }
    Ok((node.version, ops))
}

fn api_error_to_http_store_error(err: ApiError) -> HttpStoreError {
    match err.code {
        ErrorCode::Unauthorized | ErrorCode::EpochRevoked => HttpStoreError::Unauthorized(err.message),
        ErrorCode::PermissionDenied => HttpStoreError::Forbidden(err.message),
        ErrorCode::Vetoed => HttpStoreError::Vetoed {
            func: err.veto_func.unwrap_or_else(|| "unknown".to_string()),
            reason: err.message,
        },
        ErrorCode::PreconditionFailed => HttpStoreError::PreconditionFailed(err.message),
        ErrorCode::IdempotencyMismatch => HttpStoreError::IdempotencyConflict(err.message),
        ErrorCode::OpUnknown => HttpStoreError::OpUnknown(err.message),
        ErrorCode::Validation => HttpStoreError::Validation(err.message),
        ErrorCode::NotFound => HttpStoreError::NotFound(err.message),
        ErrorCode::PayloadTooLarge => HttpStoreError::PayloadTooLarge(err.message),
        ErrorCode::Unavailable => HttpStoreError::Unavailable(err.message),
        _ => HttpStoreError::Server {
            status: err.status.as_u16(),
            message: err.message,
        },
    }
}

fn read_active_lease_node(store: &Store, id: &str) -> Result<Option<Node>, ApiError> {
    match store
        .read(StoreRead::Node { id: id.to_string() })
        .map_err(|msg| {
            if msg.contains("postgres connection closed")
                || msg.contains("E_UNAVAILABLE")
                || msg.contains("store_http transport error")
            {
                ApiError::unavailable("store backend temporarily unavailable")
            } else {
                ApiError::internal()
            }
        })?
    {
        StoreReadResult::Node(Some(node)) if !node.deleted => Ok(Some(node)),
        StoreReadResult::Node(_) => Ok(None),
        _ => Err(ApiError::internal()),
    }
}

fn commit_lease_on_store(
    store: &Store,
    caller_principal: &str,
    id: &str,
    expected: u64,
    ops: &[CommitOp],
) -> Result<LeaseResponse, ApiError> {
    let caller = Caller::new(caller_principal);
    let pre = [Precondition::NodeVersion {
        id: id.to_string(),
        expected,
    }];
    let mut attempt = 1;
    let res = loop {
        match store.commit_with_meta(&caller, &pre, ops, CommitMeta::default()) {
            Err(CommitError::PreconditionFailed(_))
                if attempt < MAX_LEASE_COMMIT_ATTEMPTS
                    && read_active_lease_node(store, id)?.map_or(0, |n| n.version) == expected =>
            {
                attempt += 1;
            }
            res => break res.map_err(ApiError::from_commit_error)?,
        }
    };
    let updated = res
        .nodes
        .iter()
        .rev()
        .find(|n| n.id == id)
        .ok_or_else(ApiError::internal)?;
    lease_response_from_node(updated)
}

/// Acquires (or steals an expired) fenced `lease:<namespace>:<key>` directly on any hooked
/// [`Store`] (SQLite, PostgreSQL, memory, or OOP), sharing the exact CAS contract as
/// `POST /api/v1/leases/acquire`.
pub fn acquire_lease_on_store(
    store: &Store,
    caller_principal: &str,
    req: &LeaseAcquireRequest,
) -> Result<LeaseResponse, HttpStoreError> {
    (|| {
        let id = build_lease_id(&req.namespace, &req.key)?;
        let boot_id = validate_boot_id(&req.holder_boot_id).map_err(ApiError::bad_request)?;
        let ttl_ms = clamp_lease_ttl(req.ttl_ms);
        let existing = read_active_lease_node(store, &id)?;
        let now_ms = store.backend().now_ms();
        let (expected, ops) = plan_lease_acquire(
            &id,
            caller_principal.to_string(),
            boot_id,
            ttl_ms,
            existing.as_ref(),
            now_ms,
        )?;
        commit_lease_on_store(store, caller_principal, &id, expected, &ops)
    })()
    .map_err(api_error_to_http_store_error)
}

/// Renews an active fenced `lease:<namespace>:<key>` directly on any hooked [`Store`], sharing the
/// exact CAS contract as `POST /api/v1/leases/renew`.
pub fn renew_lease_on_store(
    store: &Store,
    caller_principal: &str,
    req: &LeaseRenewRequest,
) -> Result<LeaseResponse, HttpStoreError> {
    (|| {
        let id = build_lease_id(&req.namespace, &req.key)?;
        let boot_id = validate_boot_id(&req.holder_boot_id).map_err(ApiError::bad_request)?;
        let node = read_active_lease_node(store, &id)?
            .ok_or_else(|| ApiError::not_found("lease not found"))?;
        let now_ms = store.backend().now_ms();
        let (expected, ops) = plan_lease_renew(&id, caller_principal, &boot_id, req, &node, now_ms)?;
        commit_lease_on_store(store, caller_principal, &id, expected, &ops)
    })()
    .map_err(api_error_to_http_store_error)
}

/// Releases (or completes) a fenced `lease:<namespace>:<key>` directly on any hooked [`Store`],
/// sharing the exact CAS contract as `POST /api/v1/leases/release`.
pub fn release_lease_on_store(
    store: &Store,
    caller_principal: &str,
    req: &LeaseReleaseRequest,
) -> Result<LeaseResponse, HttpStoreError> {
    (|| {
        let id = build_lease_id(&req.namespace, &req.key)?;
        let boot_id = validate_boot_id(&req.holder_boot_id).map_err(ApiError::bad_request)?;
        let node = read_active_lease_node(store, &id)?
            .ok_or_else(|| ApiError::not_found("lease not found"))?;
        let now_ms = store.backend().now_ms();
        let (expected, ops) =
            plan_lease_release(&id, caller_principal, &boot_id, req, &node, now_ms)?;
        commit_lease_on_store(store, caller_principal, &id, expected, &ops)
    })()
    .map_err(api_error_to_http_store_error)
}

/// Commits a planned lease change for an authorized request; see [`MAX_LEASE_COMMIT_ATTEMPTS`].
async fn commit_lease(
    state: &AppState,
    auth: &AuthContext,
    id: &str,
    expected: u64,
    ops: &[CommitOp],
) -> Result<CommitResult, ApiError> {
    let mut attempt = 1;
    loop {
        let req = CommitRequest {
            preconditions: vec![Precondition::NodeVersion {
                id: id.to_string(),
                expected,
            }],
            ops: ops.to_vec(),
            ..Default::default()
        };
        match execute_authorized_commit(state, auth, req).await {
            Err(err)
                if err.code == ErrorCode::PreconditionFailed
                    && attempt < MAX_LEASE_COMMIT_ATTEMPTS =>
            {
                let current = read_visible_node(state, auth, id.to_string()).await?;
                if current.map_or(0, |n| n.version) != expected {
                    return Err(err);
                }
                attempt += 1;
            }
            res => return res,
        }
    }
}

/// `POST /api/v1/leases/acquire` — acquires a new lease or steals an expired
/// lease via CAS with a strictly monotonic `fencing_token`.
pub(crate) async fn handle_lease_acquire(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    payload: Result<Json<LeaseAcquireRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    auth.require_write(state.config.read_only)?;
    let req = extract_json(payload)?;
    let id = build_lease_id(&req.namespace, &req.key)?;
    let boot_id = validate_boot_id(&req.holder_boot_id).map_err(ApiError::bad_request)?;
    let ttl_ms = clamp_lease_ttl(req.ttl_ms);
    let caller = auth.identity.principal.as_str().to_string();
    let existing = read_visible_node(&state, &auth, id.clone()).await?;
    let now_ms = state.store.backend().now_ms();
    let (expected, ops) =
        plan_lease_acquire(&id, caller, boot_id, ttl_ms, existing.as_ref(), now_ms)?;

    let res = commit_lease(&state, &auth, &id, expected, &ops).await?;
    let node = res
        .nodes
        .iter()
        .find(|n| n.id == id)
        .ok_or_else(ApiError::internal)?;
    let meta = fetch_sync_meta(&state).await?;
    let mut resp = json_no_store(StatusCode::OK, lease_response_from_node(node)?);
    stamp_sync_headers(&mut resp, &meta);
    Ok(resp)
}

/// `POST /api/v1/leases/renew` — extends an active lease held by the caller
/// while keeping `fencing_token` and `acquired_at_ms` unchanged.
pub(crate) async fn handle_lease_renew(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    payload: Result<Json<LeaseRenewRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    auth.require_write(state.config.read_only)?;
    let req = extract_json(payload)?;
    let id = build_lease_id(&req.namespace, &req.key)?;
    let boot_id = validate_boot_id(&req.holder_boot_id).map_err(ApiError::bad_request)?;
    let caller = auth.identity.principal.as_str();
    let node = read_visible_node(&state, &auth, id.clone())
        .await?
        .ok_or_else(|| ApiError::not_found("lease not found"))?;
    let now_ms = state.store.backend().now_ms();
    let (expected, ops) = plan_lease_renew(&id, caller, &boot_id, &req, &node, now_ms)?;
    let res = commit_lease(&state, &auth, &id, expected, &ops).await?;
    let updated = res
        .nodes
        .iter()
        .find(|n| n.id == id)
        .ok_or_else(ApiError::internal)?;
    let meta = fetch_sync_meta(&state).await?;
    let mut resp = json_no_store(StatusCode::OK, lease_response_from_node(updated)?);
    stamp_sync_headers(&mut resp, &meta);
    Ok(resp)
}

/// `POST /api/v1/leases/release` — expires a lease in place (never deleting the
/// node, preserving monotonic `fencing_token`) and optionally marks it terminal
/// with `status:completed`.
pub(crate) async fn handle_lease_release(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    payload: Result<Json<LeaseReleaseRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    auth.require_write(state.config.read_only)?;
    let req = extract_json(payload)?;
    let id = build_lease_id(&req.namespace, &req.key)?;
    let boot_id = validate_boot_id(&req.holder_boot_id).map_err(ApiError::bad_request)?;
    let caller = auth.identity.principal.as_str();
    let node = read_visible_node(&state, &auth, id.clone())
        .await?
        .ok_or_else(|| ApiError::not_found("lease not found"))?;
    let now_ms = state.store.backend().now_ms();
    let (expected, ops) = plan_lease_release(&id, caller, &boot_id, &req, &node, now_ms)?;
    let res = commit_lease(&state, &auth, &id, expected, &ops).await?;
    let updated = res
        .nodes
        .iter()
        .rev()
        .find(|n| n.id == id)
        .ok_or_else(ApiError::internal)?;
    let meta = fetch_sync_meta(&state).await?;
    let mut resp = json_no_store(StatusCode::OK, lease_response_from_node(updated)?);
    stamp_sync_headers(&mut resp, &meta);
    Ok(resp)
}

pub(crate) fn validate_sha256_hex(raw: &str) -> Result<String, ApiError> {
    if raw.len() != 64
        || !raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(ApiError::bad_request(
            "blob id must be a 64-character lowercase hex SHA-256 digest",
        ));
    }
    Ok(raw.to_string())
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex::encode(h.finalize())
}

fn sanitize_mime(headers: &HeaderMap) -> String {
    let Some(raw) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    else {
        return "application/octet-stream".to_string();
    };
    let essence = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let Some((ty, sub)) = essence.split_once('/') else {
        return "application/octet-stream".to_string();
    };
    let valid_token = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'+' | b'.' | b'_'))
    };
    if essence.len() <= MAX_MIME_BYTES && valid_token(ty) && valid_token(sub) {
        essence
    } else {
        "application/octet-stream".to_string()
    }
}

fn blob_meta_json(id: &str, node: &Node, created: bool) -> BlobMetadata {
    let mime = node
        .body
        .get("mime_type")
        .and_then(|v| v.as_str())
        .unwrap_or("application/octet-stream");
    let size_bytes = node
        .body
        .get("size_bytes")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    BlobMetadata {
        id: id.to_string(),
        sha256: id.to_string(),
        mime_type: mime.to_string(),
        size_bytes,
        created,
    }
}

async fn store_blob(
    state: &AppState,
    auth: &AuthContext,
    headers: &HeaderMap,
    expected_sha: Option<&str>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    auth.require_unscoped()?;
    auth.require_write(state.config.read_only)?;
    let expected = expected_sha.map(validate_sha256_hex).transpose()?;
    let bytes = body.map_err(|_| ApiError::payload_too_large("blob exceeds maximum size"))?;
    if bytes.is_empty() {
        return Err(ApiError::bad_request("blob body must not be empty"));
    }
    if bytes.len() > state.config.max_blob_bytes {
        return Err(ApiError::payload_too_large(format!(
            "blob exceeds maximum {} bytes",
            state.config.max_blob_bytes
        )));
    }
    let digest = sha256_hex(&bytes);
    if let Some(ref want) = expected {
        if want != &digest {
            return Err(ApiError::bad_request(
                "blob SHA-256 digest does not match path parameter",
            ));
        }
    }

    let node_id = format!("{BLOB_NODE_PREFIX}{digest}");
    let rel_path = format!("{BLOB_DIR_PREFIX}/{digest}");
    // Authorize the no-clobber file write and check existing pointer node
    // visibility before returning 409/metadata or touching backend storage.
    if let Some(existing) = read_authorized_blob_node(
        state,
        auth,
        node_id.clone(),
        rel_path.clone(),
        BlobFileAccess::WriteNoClobber,
    )
    .await?
    {
        if !existing.has_tag(BLOB_REF_TAG) {
            return Err(ApiError::conflict("existing node is not a blob_ref"));
        }
        let backend = Arc::clone(state.store.backend());
        let data = bytes.to_vec();
        let path = rel_path.clone();
        run_blocking(move || {
            backend
                .file_action(
                    &path,
                    StoreFileAction::Write {
                        data,
                        overwrite: false,
                    },
                )
                .map_err(|_| ApiError::internal())
        })
        .await?;
        return Ok(json_no_store(
            StatusCode::OK,
            blob_meta_json(&digest, &existing, false),
        ));
    }

    let size_bytes =
        i64::try_from(bytes.len()).map_err(|_| ApiError::payload_too_large("blob too large"))?;
    let mime_type = sanitize_mime(headers);
    let backend = Arc::clone(state.store.backend());
    let data = bytes.to_vec();
    let path = rel_path.clone();
    run_blocking(move || {
        backend
            .file_action(
                &path,
                StoreFileAction::Write {
                    data,
                    overwrite: false,
                },
            )
            .map_err(|_| ApiError::internal())
    })
    .await?;

    let now_ms = state.store.backend().now_ms();
    let pointer_body = json!({
        "id": digest,
        "path": rel_path,
        "mime_type": mime_type,
        "filename": digest,
        "size_bytes": size_bytes,
        "created_ms": now_ms,
    });
    let commit_res = execute_authorized_commit(
        state,
        auth,
        CommitRequest {
            preconditions: vec![Precondition::NodeVersion {
                id: node_id.clone(),
                expected: 0,
            }],
            ops: vec![CommitOp::PutNode {
                id: Some(node_id.clone()),
                tags: vec![BLOB_REF_TAG.to_string()],
                owner: OMITTED_ACTOR.to_string(),
                body: pointer_body,
            }],
            ..Default::default()
        },
    )
    .await;

    match commit_res {
        Ok(res) => {
            let node = res
                .nodes
                .iter()
                .find(|n| n.id == node_id)
                .ok_or_else(ApiError::internal)?;
            Ok(json_no_store(
                StatusCode::CREATED,
                blob_meta_json(&digest, node, true),
            ))
        }
        Err(err) if err.status == StatusCode::CONFLICT => {
            let existing = read_authorized_blob_node(
                state,
                auth,
                node_id,
                rel_path,
                BlobFileAccess::WriteNoClobber,
            )
            .await?
            .ok_or(err)?;
            if !existing.has_tag(BLOB_REF_TAG) {
                return Err(ApiError::conflict("existing node is not a blob_ref"));
            }
            Ok(json_no_store(
                StatusCode::OK,
                blob_meta_json(&digest, &existing, false),
            ))
        }
        Err(err) => Err(err),
    }
}

/// `POST /api/v1/blobs` — uploads a content-addressed blob and computes its
/// SHA-256 digest.
pub(crate) async fn handle_blob_post(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    store_blob(&state, &auth, &headers, None, body).await
}

/// `PUT /api/v1/blobs/{sha256}` — uploads a content-addressed blob, verifying
/// that its SHA-256 matches `{sha256}`.
pub(crate) async fn handle_blob_put(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(sha256): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    store_blob(&state, &auth, &headers, Some(&sha256), body).await
}

fn parse_blob_width_query(pairs: &[(String, String)]) -> Result<Option<u32>, ApiError> {
    let mut found: Option<u32> = None;
    for (k, v) in pairs {
        if k == "w" {
            if found.is_some() {
                return Err(ApiError::bad_request("duplicate 'w' query parameter"));
            }
            let w = match v.trim() {
                "320" => 320,
                "640" => 640,
                _ => {
                    return Err(ApiError::bad_request(
                        "blob width 'w' must be 320 or 640",
                    ))
                }
            };
            found = Some(w);
        }
    }
    Ok(found)
}

fn raster_format_for_mime(mime: &str) -> Option<ImageFormat> {
    let essence = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match essence.as_str() {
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

fn validate_raster_dimensions(width: u32, height: u32) -> Result<(), ApiError> {
    if width == 0 || height == 0 {
        return Err(ApiError::unprocessable("image dimensions must be non-zero"));
    }
    if width > MAX_THUMB_SOURCE_DIM || height > MAX_THUMB_SOURCE_DIM {
        return Err(ApiError::payload_too_large(format!(
            "image dimensions {width}x{height} exceed max {MAX_THUMB_SOURCE_DIM}px per side"
        )));
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_THUMB_SOURCE_PIXELS {
        return Err(ApiError::payload_too_large(format!(
            "image pixel count {pixels} exceeds max {MAX_THUMB_SOURCE_PIXELS}"
        )));
    }
    Ok(())
}

fn make_image_limits(max_alloc: u64) -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_THUMB_SOURCE_DIM);
    limits.max_image_height = Some(MAX_THUMB_SOURCE_DIM);
    limits.max_alloc = Some(max_alloc);
    limits
}

fn map_image_err(err: ImageError) -> ApiError {
    match err {
        ImageError::Limits(e) => ApiError::payload_too_large(format!("image limit exceeded: {e}")),
        other => ApiError::unprocessable(format!("invalid raster image: {other}")),
    }
}

fn precheck_webp_orientation_and_dims(data: &[u8]) -> Result<Orientation, ApiError> {
    if data.len() < 20 {
        return Err(ApiError::unprocessable("truncated WebP chunk header"));
    }
    if &data[12..16] != b"VP8X" {
        return Ok(Orientation::NoTransforms);
    }
    if data.len() < 30 {
        return Err(ApiError::unprocessable("truncated WebP VP8X header"));
    }
    let w = u32::from_le_bytes([data[24], data[25], data[26], 0]) + 1;
    let h = u32::from_le_bytes([data[27], data[28], data[29], 0]) + 1;
    validate_raster_dimensions(w, h)?;
    let riff_size = u64::from(u32::from_le_bytes([data[4], data[5], data[6], data[7]]));
    let mut pos = 12usize;
    let hdr = &data[pos..pos + 8];
    let first_sz = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    pos = pos + 8 + usize::try_from(first_sz.saturating_add(first_sz & 1)).unwrap_or(data.len());
    let max_pos = 12u64.saturating_add(riff_size.saturating_sub(4));
    let mut exif_orientation = None;
    while (pos as u64) < max_pos && pos.saturating_add(8) <= data.len() {
        let ch = &data[pos..pos + 8];
        let fourcc = [ch[0], ch[1], ch[2], ch[3]];
        let size = u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]);
        let rounded = size.saturating_add(size & 1);
        let start = pos + 8;
        let end = usize::try_from(size)
            .ok()
            .and_then(|n| start.checked_add(n))
            .filter(|&e| e <= data.len())
            .ok_or_else(|| ApiError::unprocessable("truncated WebP RIFF chunk"))?;
        if &fourcc == b"EXIF" {
            let len = (end - start) as u64;
            if len > MAX_RASTER_AUX_ALLOC_BYTES {
                return Err(ApiError::payload_too_large(format!(
                    "WebP EXIF chunk {len} bytes exceeds max {MAX_RASTER_AUX_ALLOC_BYTES}"
                )));
            }
            if exif_orientation.is_none() {
                exif_orientation = Some(
                    Orientation::from_exif_chunk(&data[start..end])
                        .unwrap_or(Orientation::NoTransforms),
                );
            }
        }
        pos = usize::try_from(rounded)
            .ok()
            .and_then(|n| start.checked_add(n))
            .unwrap_or(data.len());
    }
    Ok(exif_orientation.unwrap_or(Orientation::NoTransforms))
}

fn precheck_raster_dimensions(format: ImageFormat, data: &[u8]) -> Result<Orientation, ApiError> {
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
        ImageFormat::WebP => precheck_webp_orientation_and_dims(data),
        _ => Ok(Orientation::NoTransforms),
    }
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

fn resize_blob_thumbnail_inner(
    mime: &str,
    data: Vec<u8>,
    target_w: u32,
) -> Result<(String, Vec<u8>), ApiError> {
    let Some(format) = raster_format_for_mime(mime) else {
        return Err(ApiError::unprocessable(format!(
            "unsupported thumbnail MIME type '{mime}'"
        )));
    };
    if data.is_empty() {
        return Err(ApiError::unprocessable("image payload is empty"));
    }
    if data.len() > MAX_STORE_FILE_ACTION_BYTES {
        return Err(ApiError::payload_too_large(format!(
            "image payload {} bytes exceeds max {MAX_STORE_FILE_ACTION_BYTES}",
            data.len()
        )));
    }
    if !matches_raster_magic(format, &data) {
        return Err(ApiError::unprocessable(
            "image header does not match declared MIME type",
        ));
    }
    let prechecked_orientation = precheck_raster_dimensions(format, &data)?;

    let cursor = Cursor::new(data.as_slice());
    let mut decoder: Box<dyn ImageDecoder + '_> = match format {
        ImageFormat::Png => Box::new(
            PngDecoder::with_limits(cursor, make_image_limits(MAX_RASTER_AUX_ALLOC_BYTES))
                .map_err(map_image_err)?,
        ),
        ImageFormat::Jpeg => Box::new(JpegDecoder::new(cursor).map_err(map_image_err)?),
        ImageFormat::Gif => Box::new(GifDecoder::new(cursor).map_err(map_image_err)?),
        ImageFormat::WebP => Box::new(WebPDecoder::new(cursor).map_err(map_image_err)?),
        _ => {
            return Err(ApiError::unprocessable(format!(
                "unsupported thumbnail MIME type '{mime}'"
            )));
        }
    };

    let (raw_w, raw_h) = decoder.dimensions();
    validate_raster_dimensions(raw_w, raw_h)?;
    let total_bytes = decoder.total_bytes();
    if total_bytes > MAX_THUMB_DECODE_ALLOC_BYTES {
        return Err(ApiError::payload_too_large(format!(
            "decoded image buffer {total_bytes} bytes exceeds max {MAX_THUMB_DECODE_ALLOC_BYTES}"
        )));
    }
    let orientation = match format {
        ImageFormat::Jpeg => decoder.orientation().unwrap_or(Orientation::NoTransforms),
        ImageFormat::WebP => prechecked_orientation,
        _ => Orientation::NoTransforms,
    };
    let (disp_w, disp_h) = if orientation_swaps_axes(orientation) {
        (raw_h, raw_w)
    } else {
        (raw_w, raw_h)
    };
    if disp_w <= target_w {
        drop(decoder);
        let canonical_mime = match format {
            ImageFormat::Png => "image/png",
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::Gif => "image/gif",
            ImageFormat::WebP => "image/webp",
            _ => mime,
        };
        return Ok((canonical_mime.to_string(), data));
    }

    let mut limits = make_image_limits(MAX_THUMB_DECODE_ALLOC_BYTES);
    limits.reserve(total_bytes).map_err(map_image_err)?;
    decoder.set_limits(limits).map_err(map_image_err)?;
    let decoded = DynamicImage::from_decoder(decoder).map_err(map_image_err)?;

    let dw = u64::from(disp_w);
    let dh = u64::from(disp_h);
    let scaled_h = ((dh * u64::from(target_w) + dw / 2) / dw)
        .clamp(1, u64::from(MAX_THUMB_SOURCE_DIM));
    let target_h = u32::try_from(scaled_h).unwrap_or(MAX_THUMB_SOURCE_DIM);
    let (pre_w, pre_h) = if orientation_swaps_axes(orientation) {
        (target_h, target_w)
    } else {
        (target_w, target_h)
    };
    let mut resized = decoded.resize_exact(pre_w, pre_h, FilterType::Triangle);
    drop(decoded);
    if orientation != Orientation::NoTransforms {
        resized.apply_orientation(orientation);
    }

    let (rw, rh) = (resized.width(), resized.height());
    let mut out = Vec::new();
    let out_mime = match format {
        ImageFormat::Jpeg => {
            let rgb = resized.to_rgb8();
            JpegEncoder::new_with_quality(&mut out, THUMB_JPEG_QUALITY)
                .encode(rgb.as_raw(), rw, rh, ExtendedColorType::Rgb8)
                .map_err(map_image_err)?;
            "image/jpeg"
        }
        ImageFormat::WebP => {
            if resized.color().has_alpha() {
                let rgba = resized.to_rgba8();
                WebPEncoder::new_lossless(&mut out)
                    .encode(rgba.as_raw(), rw, rh, ExtendedColorType::Rgba8)
                    .map_err(map_image_err)?;
            } else {
                let rgb = resized.to_rgb8();
                WebPEncoder::new_lossless(&mut out)
                    .encode(rgb.as_raw(), rw, rh, ExtendedColorType::Rgb8)
                    .map_err(map_image_err)?;
            }
            "image/webp"
        }
        _ => {
            if resized.color().has_alpha() {
                let rgba = resized.to_rgba8();
                PngEncoder::new(&mut out)
                    .write_image(rgba.as_raw(), rw, rh, ExtendedColorType::Rgba8)
                    .map_err(map_image_err)?;
            } else {
                let rgb = resized.to_rgb8();
                PngEncoder::new(&mut out)
                    .write_image(rgb.as_raw(), rw, rh, ExtendedColorType::Rgb8)
                    .map_err(map_image_err)?;
            }
            "image/png"
        }
    };
    Ok((out_mime.to_string(), out))
}

fn resize_blob_thumbnail(
    mime: &str,
    data: Vec<u8>,
    target_w: u32,
) -> Result<(String, Vec<u8>), ApiError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        resize_blob_thumbnail_inner(mime, data, target_w)
    }))
    .unwrap_or_else(|_| Err(ApiError::unprocessable("raster decoder panicked on input")))
}

async fn serve_blob(
    state: &AppState,
    auth: &AuthContext,
    raw_sha: &str,
    target_w: Option<u32>,
    headers: &HeaderMap,
    head_only: bool,
) -> Result<Response, ApiError> {
    auth.require_unscoped()?;
    let digest = validate_sha256_hex(raw_sha)?;
    let node_id = format!("{BLOB_NODE_PREFIX}{digest}");
    let rel_path = format!("{BLOB_DIR_PREFIX}/{digest}");
    // Fail closed: enforce SessionReadPolicy file-read authorization and
    // require a visible `blob_ref` node before 404/422/304 or file_action.
    let node = read_authorized_blob_node(
        state,
        auth,
        node_id,
        rel_path.clone(),
        BlobFileAccess::Read,
    )
    .await?
    .ok_or_else(|| ApiError::not_found("blob not found"))?;
    if !node.has_tag(BLOB_REF_TAG) {
        return Err(ApiError::not_found("blob not found"));
    }

    let etag = match target_w {
        Some(w) => format!("\"{digest}-w{w}\""),
        None => format!("\"{digest}\""),
    };
    let mime = node
        .body
        .get("mime_type")
        .and_then(|v| v.as_str())
        .filter(|s| HeaderValue::from_str(s).is_ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    if target_w.is_some() && raster_format_for_mime(&mime).is_none() {
        return Err(ApiError::unprocessable(format!(
            "unsupported thumbnail MIME type '{mime}'"
        )));
    }

    if if_none_match_matches(headers, &etag) {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::NOT_MODIFIED;
        stamp_blob_headers(&mut resp, &etag, &mime, None);
        return Ok(resp);
    }

    let backend = Arc::clone(state.store.backend());
    if head_only && target_w.is_none() {
        let exists = run_blocking(move || {
            match backend
                .file_action(&rel_path, StoreFileAction::Exists)
                .map_err(|_| ApiError::internal())?
            {
                StoreFileResult::Exists { exists } => Ok(exists),
                _ => Err(ApiError::internal()),
            }
        })
        .await?;
        if !exists {
            return Err(ApiError::not_found("blob not found"));
        }
        let size = node.body.get("size_bytes").and_then(|v| v.as_u64());
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::OK;
        stamp_blob_headers(&mut resp, &etag, &mime, size);
        return Ok(resp);
    }

    let data = run_blocking(move || {
        match backend
            .file_action(&rel_path, StoreFileAction::Read)
            .map_err(|_| ApiError::internal())?
        {
            StoreFileResult::Bytes { data } => Ok(data),
            _ => Err(ApiError::internal()),
        }
    })
    .await?
    .ok_or_else(|| ApiError::not_found("blob not found"))?;

    let (final_mime, final_data) = if let Some(w) = target_w {
        let m = mime.clone();
        run_blocking(move || resize_blob_thumbnail(&m, data, w)).await?
    } else {
        (mime, data)
    };

    let len = final_data.len() as u64;
    let body = if head_only {
        Body::empty()
    } else {
        Body::from(final_data)
    };
    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::OK;
    stamp_blob_headers(&mut resp, &etag, &final_mime, Some(len));
    Ok(resp)
}

fn stamp_blob_headers(resp: &mut Response, etag: &str, mime: &str, content_len: Option<u64>) {
    let h = resp.headers_mut();
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(PRIVATE_CACHE_CONTROL),
    );
    h.insert(header::VARY, HeaderValue::from_static(PRIVATE_VARY));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox"),
    );
    h.insert(
        HeaderName::from_static(PROTOCOL_VERSION_HEADER),
        HeaderValue::from(DISCOVERY_PROTOCOL_VERSION),
    );
    if let Ok(v) = HeaderValue::from_str(etag) {
        h.insert(header::ETAG, v);
    }
    if let Ok(v) = HeaderValue::from_str(mime) {
        h.insert(header::CONTENT_TYPE, v);
    }
    if let Some(len) = content_len {
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    }
}

/// `GET /api/v1/blobs/{sha256}` — downloads an ACL-checked blob (optionally
/// resized to `?w=320` or `?w=640` for safe raster image types).
pub(crate) async fn handle_blob_get(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(sha256): Path<String>,
    Query(pairs): Query<Vec<(String, String)>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    auth.require_unscoped()?;
    let target_w = parse_blob_width_query(&pairs)?;
    serve_blob(&state, &auth, &sha256, target_w, &headers, false).await
}

/// `HEAD /api/v1/blobs/{sha256}` — probes an ACL-checked blob's metadata.
pub(crate) async fn handle_blob_head(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(sha256): Path<String>,
    Query(pairs): Query<Vec<(String, String)>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    auth.require_unscoped()?;
    let target_w = parse_blob_width_query(&pairs)?;
    serve_blob(&state, &auth, &sha256, target_w, &headers, true).await
}
