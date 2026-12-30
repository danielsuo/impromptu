//! Core HTTP handlers: probes, discovery, auth status, bounded reads/queries,
//! `table_revs`, atomic CAS commits, 2-phase `op_dedupe`, `tables/ensure`,
//! `*scratch*`, and owner-only admin routes.

use crate::auth::{
    compose_read_authorizers, is_multi_user_store_meta, AuthContext, AuthScope, AuthTransport,
    Principal, PrincipalKind,
};
use crate::config::{
    ApiError, ErrorCode, HelloLimits, HelloPush, HelloResponse, BASE_DISCOVERY_CAPABILITIES,
    DISCOVERY_PROTOCOL_VERSION, HELLO_NONE_SENTINEL, MIN_CLIENT_SCHEMA_VERSION, PROBE_TIMEOUT,
    PROTOCOL_VERSION_HEADER, STORE_API_PREFIX, TABLE_REVS_CAPABILITY,
};
use crate::etag::{
    compute_qhash, compute_scoped_qhash, compute_viewer_tag, format_weak_etag,
    if_none_match_matches, json_bytes_response_maybe_gzip, not_modified_response,
    stamp_etag_headers, stamp_rev_epoch_header, stamp_sync_headers, PRIVATE_VARY,
};
use crate::query_sync::{
    handle_events_page, handle_incoming_trees, EventsPageQuery, IncomingTreesQuery,
};
use crate::rev_index::{collect_incoming_descendant_ids, RevScope, RevSource};
use crate::scoped_tokens::{
    require_active_owner_or_admin, single_header_str, sync_revoked_members_after_commit,
    TokenStoreCtx, DIRECTIVE_TOKEN_HEADER, EFFECTIVE_PROVENANCE_HEADER,
};
use crate::scopes::{
    check_scoped_store_live, event_touches_scope_descriptor, map_scoped_commit_err,
    map_scoped_store_err, ScopedReadCtx,
};
use crate::server::{run_blocking, AppState};
use async_trait::async_trait;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use impromptu_core::state::{
    is_builtin_store_table, sha256_hex_json, validate_boot_id, validate_client_op_id,
    validate_request_hash, validate_snapshot_reads, CommitError, CommitMeta, CommitOp,
    CommitPrivilege, CommitProvenance, CommitResult, IncomingTreeQuery, Node, OpCompletion,
    OpReserveResult, OpStatusKind, OpStatusRecord, Precondition, ScratchCommitRequest,
    StoreBackend, StoreExportRequest, StoreRead, StoreReadResult, StoreSyncMeta, TableSpec,
    TaggedPageQuery, MAX_NODE_PUT_INLINE_BODY_BYTES, MAX_SNAPSHOT_READS, STORE_MEMBERS_TABLE,
};
use impromptu_store::backend::store_members_is_populated;
use impromptu_store::{rpc_error_to_commit, simulate_scratch_commit, SessionReadPolicy};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const DEFAULT_READ_LIMIT: usize = 500;
const MAX_READ_LIMIT: usize = 5_000;
const DEFAULT_PAGE_LIMIT: usize = 100;
const MAX_PAGE_LIMIT: usize = 500;
pub(crate) const DEFAULT_TREE_MAX_NODES: usize = 2_000;
pub(crate) const MAX_TREE_MAX_NODES: usize = 10_000;
const MAX_ACTIVE_NODES_LIMIT: usize = 5_000;
const MAX_PROJECTION_FIELDS: usize = 64;
const MAX_ENSURE_TABLES: usize = 64;

pub(crate) fn extract_json<T>(res: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    match res {
        Ok(Json(v)) => Ok(v),
        Err(JsonRejection::BytesRejection(_)) => {
            Err(ApiError::payload_too_large("request body exceeds limit"))
        }
        Err(other) => Err(ApiError::bad_request(other.body_text())),
    }
}

pub(crate) fn json_no_store(status: StatusCode, body: impl Serialize) -> Response {
    let mut resp = (status, Json(body)).into_response();
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        HeaderName::from_static(PROTOCOL_VERSION_HEADER),
        HeaderValue::from(DISCOVERY_PROTOCOL_VERSION),
    );
    resp
}

pub(crate) async fn fetch_sync_meta(state: &AppState) -> Result<StoreSyncMeta, ApiError> {
    let store = state.store.clone();
    run_blocking(move || store.sync_meta().map_err(|_| ApiError::internal())).await
}

/// `GET /healthz` — unauthenticated `O(1)` process liveness probe.
pub(crate) async fn handle_healthz(State(state): State<AppState>) -> Response {
    let ok = !state.shutdown.is_cancelled();
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    json_no_store(status, json!({ "ok": ok, "store_ok": ok }))
}

/// `GET /readyz` — unauthenticated minimal readiness probe (`{ ok, store_ok }`).
pub(crate) async fn handle_readyz(State(state): State<AppState>) -> Response {
    if state.shutdown.is_cancelled() {
        return json_no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "ok": false, "store_ok": false }),
        );
    }
    let store = state.store.clone();
    let store_ok = tokio::time::timeout(
        PROBE_TIMEOUT,
        tokio::task::spawn_blocking(move || store.head_seq().is_ok()),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or(false);
    let status = if store_ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    json_no_store(status, json!({ "ok": store_ok, "store_ok": store_ok }))
}

/// `GET /.well-known/impromptu` and `GET /api/hello` — unauthenticated
/// `HelloResponse` v2 discovery handshake (zero `store_uid`, plugin inventory,
/// or `mutable_tag_prefixes`).
pub(crate) async fn handle_hello(State(state): State<AppState>) -> Result<Response, ApiError> {
    let store = state.store.clone();
    let (schema_version, has_table_revs) = tokio::time::timeout(
        PROBE_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            let schema_version = store.sync_meta()?.schema_version;
            let has_table_revs = store.backend().table_revs(&[]).ok().flatten().is_some();
            Ok::<_, String>((schema_version, has_table_revs))
        }),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .and_then(Result::ok)
    .ok_or_else(|| ApiError::unavailable("discovery metadata unavailable"))?;

    let mut capabilities: Vec<String> = BASE_DISCOVERY_CAPABILITIES
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    if has_table_revs {
        capabilities.push(TABLE_REVS_CAPABILITY.to_string());
    }
    for cap in state.auth_backend.capabilities() {
        if !capabilities.iter().any(|c| c == cap) {
            capabilities.push(cap.to_string());
        }
    }
    let (push, push_caps) = match state.push.as_ref() {
        Some(rt) => rt.discovery_metadata(),
        None => (HelloPush::default(), Vec::new()),
    };
    for cap in push_caps {
        if !capabilities.iter().any(|c| c == cap) {
            capabilities.push(cap.to_string());
        }
    }
    for cap in state.extra_capabilities.iter() {
        if !capabilities.iter().any(|c| c == cap) {
            capabilities.push(cap.clone());
        }
    }
    let mut auth_modes: Vec<String> = state
        .auth_backend
        .auth_modes()
        .into_iter()
        .map(str::to_string)
        .collect();
    if state.oidc.is_some() {
        if !auth_modes.iter().any(|m| m == "oidc") {
            auth_modes.push("oidc".to_string());
        }
        if !capabilities.iter().any(|c| c == "auth.oidc") {
            capabilities.push("auth.oidc".to_string());
        }
    }
    if state.config.auth.tailscale.identity_auth && !auth_modes.iter().any(|m| m == "tailscale") {
        auth_modes.push("tailscale".to_string());
    }
    if state.config.auth.proxy.enabled && !auth_modes.iter().any(|m| m == "proxy") {
        auth_modes.push("proxy".to_string());
    }

    Ok(json_no_store(
        StatusCode::OK,
        HelloResponse {
            service: "impromptu".to_string(),
            role: state.role.clone(),
            instance_id: state.auth_backend.instance_id().to_string(),
            display_name: state.display_name.clone(),
            protocol_version: DISCOVERY_PROTOCOL_VERSION,
            min_protocol_version: state.min_protocol_version,
            server_version: state.server_version.clone(),
            store_api_prefix: STORE_API_PREFIX.to_string(),
            ui_version: HELLO_NONE_SENTINEL.to_string(),
            asset_manifest_hash: HELLO_NONE_SENTINEL.to_string(),
            schema_version,
            min_client_schema: MIN_CLIENT_SCHEMA_VERSION,
            base_path: state.config.base_path.clone(),
            auth_modes,
            capabilities,
            limits: HelloLimits {
                max_blob_bytes: state.config.max_blob_bytes,
                sse_max_gap: state.config.sse_max_gap,
            },
            push,
            oidc: state.oidc.as_ref().map(|o| o.hello_metadata()),
        },
    ))
}

/// Response body for `GET /api/auth/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthStatusResponse {
    pub authenticated: bool,
    pub principal: Principal,
    pub kind: PrincipalKind,
    pub scope: AuthScope,
    pub transport: AuthTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    pub read_only: bool,
    #[serde(default)]
    pub mutable_tag_prefixes: Vec<String>,
}

/// `GET /api/auth/status` — authenticated identity and `mutable_tag_prefixes`.
pub(crate) async fn handle_auth_status(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> Response {
    let id = &auth.identity;
    json_no_store(
        StatusCode::OK,
        AuthStatusResponse {
            authenticated: true,
            principal: id.principal.clone(),
            kind: id.principal.kind(),
            scope: id.scope,
            transport: id.transport,
            device_id: id.device_id.clone(),
            expires_at_ms: id.expires_at_ms,
            read_only: state.config.read_only || !id.scope.can_write(),
            mutable_tag_prefixes: state.store.mutable_tag_prefixes(),
        },
    )
}

/// Optional JSON-pointer field projection and inline body-size cap applied to
/// returned `Node` payloads.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadProjectionOpts {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_body_bytes: Option<usize>,
}

impl ReadProjectionOpts {
    pub(crate) fn validate(&self) -> Result<(), ApiError> {
        if self.fields.len() > MAX_PROJECTION_FIELDS {
            return Err(ApiError::bad_request(format!(
                "fields exceeds maximum {MAX_PROJECTION_FIELDS} entries"
            )));
        }
        for ptr in &self.fields {
            if !ptr.is_empty() && !ptr.starts_with('/') {
                return Err(ApiError::bad_request(format!(
                    "invalid JSON pointer '{ptr}': must be empty or start with '/'"
                )));
            }
        }
        Ok(())
    }

    fn effective_max_body_bytes(&self) -> usize {
        self.max_body_bytes
            .unwrap_or(MAX_NODE_PUT_INLINE_BODY_BYTES)
    }
}

pub(crate) fn project_node_body(node: &mut Node, opts: &ReadProjectionOpts) -> bool {
    if !opts.fields.is_empty() {
        let mut projected = Map::new();
        for ptr in &opts.fields {
            if let Some(val) = node.body.pointer(ptr) {
                projected.insert(ptr.clone(), val.clone());
            }
        }
        node.body = Value::Object(projected);
    }
    let cap = opts.effective_max_body_bytes();
    let encoded_len = serde_json::to_vec(&node.body).map_or(usize::MAX, |b| b.len());
    if encoded_len > cap {
        node.body = json!({
            "body_truncated": true,
            "body_bytes": encoded_len,
        });
        return true;
    }
    false
}

fn apply_read_projection(res: &mut StoreReadResult, opts: &ReadProjectionOpts) -> bool {
    let mut truncated = false;
    match res {
        StoreReadResult::Node(Some(n)) => truncated |= project_node_body(n, opts),
        StoreReadResult::Nodes(nodes) => {
            for n in nodes {
                truncated |= project_node_body(n, opts);
            }
        }
        StoreReadResult::Snapshot(snap) => {
            for sub in &mut snap.results {
                truncated |= apply_read_projection(sub, opts);
            }
        }
        _ => {}
    }
    truncated
}

fn validate_and_clamp_read(req: &mut StoreRead) -> Result<(), ApiError> {
    req.validate_bounded_edges()
        .map_err(ApiError::bad_request)?;
    match req {
        StoreRead::Nodes { limit, .. }
        | StoreRead::NodeTagEntries { limit, .. }
        | StoreRead::EventsSince { limit, .. } => {
            *limit = Some(limit.unwrap_or(DEFAULT_READ_LIMIT).clamp(1, MAX_READ_LIMIT));
        }
        StoreRead::EventsQuery { query } => {
            query.limit = Some(
                query
                    .limit
                    .unwrap_or(DEFAULT_READ_LIMIT)
                    .clamp(1, MAX_READ_LIMIT),
            );
        }
        StoreRead::TableQuery { query, .. } => {
            query.limit = Some(
                query
                    .limit
                    .unwrap_or(DEFAULT_READ_LIMIT)
                    .clamp(1, MAX_READ_LIMIT),
            );
        }
        StoreRead::Snapshot { reads } => {
            validate_snapshot_reads(reads).map_err(ApiError::bad_request)?;
            for sub in reads {
                validate_and_clamp_read(sub)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn collect_read_targets(
    req: &StoreRead,
    tables: &mut BTreeSet<String>,
    nodes: &mut Vec<String>,
    has_after_cursor: &mut bool,
) {
    match req {
        StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } => {
            tables.insert(table.clone());
        }
        StoreRead::Node { id } => nodes.push(id.clone()),
        StoreRead::AfterCursor => *has_after_cursor = true,
        StoreRead::Snapshot { reads } => {
            for sub in reads {
                collect_read_targets(sub, tables, nodes, has_after_cursor);
            }
        }
        _ => {}
    }
}

fn encode_table_revs(revs: &BTreeMap<String, u64>) -> String {
    let mut out = String::new();
    for (k, v) in revs {
        out.push_str(k);
        out.push('=');
        out.push_str(&v.to_string());
        out.push(';');
    }
    out
}

fn verify_nodes_visible(
    policy: &SessionReadPolicy,
    backend: &dyn StoreBackend,
    node_ids: &[String],
) -> Result<(), ApiError> {
    for id in node_ids {
        policy
            .execute_read(backend, StoreRead::Node { id: id.clone() })
            .map_err(ApiError::from_rpc_error)?;
    }
    Ok(())
}

/// Request body for `POST /api/v1/read`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ReadRequest {
    Read {
        read: StoreRead,
        #[serde(flatten)]
        opts: ReadProjectionOpts,
    },
    TryReadTable {
        spec: TableSpec,
        read: StoreRead,
    },
    TableRevs {
        tables: Vec<String>,
    },
}

/// Request body for `POST /api/v1/table_revs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TableRevsRequest {
    pub tables: Vec<String>,
}

/// `POST /api/v1/table_revs` — `O(1)` ACL-gated table revisions preserving
/// `Some({})` vs `None` (`null`).
pub(crate) async fn handle_table_revs(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    payload: Result<Json<TableRevsRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let req = extract_json(payload)?;
    execute_table_revs_http(&state, &auth, &headers, req.tables).await
}

pub(crate) fn effective_read_authorizer(
    state: &AppState,
    auth: &AuthContext,
) -> Option<Arc<dyn impromptu_store::ReadAuthorizer>> {
    match (
        state.server_auth.read_authorizer().cloned(),
        auth.identity.read_authorizer.clone(),
    ) {
        (Some(base), Some(id)) => Some(compose_read_authorizers(Some(base), id)),
        (Some(base), None) => Some(base),
        (None, Some(id)) => Some(id),
        (None, None) => None,
    }
}

pub(crate) fn build_scoped_etag(
    domain: &str,
    rev_epoch: &str,
    meta: &StoreSyncMeta,
    viewer: &str,
    acl_epoch: u64,
    scope: RevScope,
    parts: &[(&str, &str)],
) -> String {
    let qhash = if scope.uses_events_floor {
        compute_qhash(rev_epoch, meta, parts)
    } else {
        compute_scoped_qhash(rev_epoch, meta, parts)
    };
    format_weak_etag(
        domain,
        &meta.store_uid,
        viewer,
        scope.domain_rev,
        acl_epoch,
        &qhash,
    )
}

pub(crate) fn not_modified_with_epoch(
    etag: &str,
    meta: &StoreSyncMeta,
    rev_epoch: &str,
) -> Response {
    let mut resp = not_modified_response(etag, meta);
    stamp_rev_epoch_header(&mut resp, rev_epoch);
    resp
}

async fn execute_table_revs_http(
    state: &AppState,
    auth: &AuthContext,
    headers: &HeaderMap,
    tables: Vec<String>,
) -> Result<Response, ApiError> {
    if tables.len() > MAX_SNAPSHOT_READS {
        return Err(ApiError::bad_request(format!(
            "table_revs count exceeds maximum {MAX_SNAPSHOT_READS}"
        )));
    }
    let authz = effective_read_authorizer(state, auth);
    let _ = state.sse_hub.catchup(&state.store, authz.as_ref()).await;
    let req_hash = sha256_hex_json(&json!({ "tables": &tables }));
    let policy = auth.session.read_policy();
    let store = state.store.clone();
    let scoped_store = auth.scoped_store.clone();
    let sse_hub = Arc::clone(&state.sse_hub);
    let (meta, revs, acl_epoch, caught_up) = run_blocking(move || {
        if let Some(ref scoped) = scoped_store {
            check_scoped_store_live(scoped)?;
        }
        let revs = policy
            .execute_table_revs(store.backend().as_ref(), &tables)
            .map_err(ApiError::from_rpc_error)?;
        let revs = match scoped_store {
            Some(ref scoped) => scoped
                .table_revs(&tables)
                .map_err(|e| map_scoped_store_err(scoped, e))?,
            None => revs,
        };
        let meta = store.sync_meta().map_err(|_| ApiError::internal())?;
        let (caught_up, acl_epoch) = sse_hub.is_rev_caught_up(&meta);
        Ok((meta, revs, acl_epoch, caught_up))
    })
    .await?;

    let viewer = compute_viewer_tag(&auth.identity);
    let (rev_tag, scope) = match &revs {
        Some(map) if caught_up => (
            format!("some:{}", encode_table_revs(map)),
            RevScope {
                domain_rev: map.values().copied().max().unwrap_or(0),
                source: RevSource::Table,
                uses_events_floor: false,
            },
        ),
        Some(map) => (
            format!("some:{}", encode_table_revs(map)),
            RevScope {
                domain_rev: meta.head_seq,
                source: RevSource::HeadFallback,
                uses_events_floor: true,
            },
        ),
        None => (
            "none".to_string(),
            RevScope {
                domain_rev: meta.head_seq,
                source: RevSource::HeadFallback,
                uses_events_floor: true,
            },
        ),
    };
    let etag = build_scoped_etag(
        "table_revs",
        &state.rev_epoch,
        &meta,
        &viewer,
        acl_epoch,
        scope,
        &[
            ("src", scope.source.as_str()),
            ("req", &req_hash),
            ("revs", &rev_tag),
        ],
    );
    if if_none_match_matches(headers, &etag) {
        return Ok(not_modified_with_epoch(&etag, &meta, &state.rev_epoch));
    }
    let raw = serde_json::to_vec(&json!({ "revs": revs })).map_err(|_| ApiError::internal())?;
    let mut resp = json_bytes_response_maybe_gzip(headers, StatusCode::OK, raw);
    stamp_etag_headers(&mut resp, &etag);
    stamp_sync_headers(&mut resp, &meta);
    stamp_rev_epoch_header(&mut resp, &state.rev_epoch);
    Ok(resp)
}

/// `POST /api/v1/read` — bounded `StoreRead`, `try_read_table`, or `table_revs`
/// with 6-part viewer-scoped weak `ETag` and `304 Not Modified`.
pub(crate) async fn handle_read(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    payload: Result<Json<ReadRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let req = extract_json(payload)?;
    match req {
        ReadRequest::TableRevs { tables } => {
            execute_table_revs_http(&state, &auth, &headers, tables).await
        }
        ReadRequest::TryReadTable { spec, mut read } => {
            validate_and_clamp_read(&mut read)?;
            let authz = effective_read_authorizer(&state, &auth);
            let _ = state.sse_hub.catchup(&state.store, authz.as_ref()).await;
            let req_hash = sha256_hex_json(
                &serde_json::to_value((&spec, &read)).map_err(|_| ApiError::internal())?,
            );
            let mut tables = BTreeSet::new();
            let mut nodes = Vec::new();
            let mut has_after_cursor = false;
            tables.insert(spec.name.clone());
            collect_read_targets(&read, &mut tables, &mut nodes, &mut has_after_cursor);
            let table_list: Vec<String> = tables.into_iter().collect();
            let policy = auth.session.read_policy();
            let store = state.store.clone();
            let scoped_store = auth.scoped_store.clone();
            let sse_hub = Arc::clone(&state.sse_hub);
            let viewer = compute_viewer_tag(&auth.identity);
            let rev_epoch = state.rev_epoch.clone();
            let inm_headers = headers.clone();
            let outcome = run_blocking(move || {
                let backend = store.backend().as_ref();
                let matches_spec = matches!(
                    &read,
                    StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. }
                        if table == &spec.name
                );
                if let Some(ref scoped) = scoped_store {
                    check_scoped_store_live(scoped)?;
                    if !matches_spec {
                        return Err(ApiError::bad_request(
                            "try_read_table requires a table_get or table_query matching spec.name",
                        ));
                    }
                }
                let revs = policy
                    .execute_table_revs(backend, &table_list)
                    .map_err(ApiError::from_rpc_error)?;
                let meta = store.sync_meta().map_err(|_| ApiError::internal())?;
                let (caught_up, acl_epoch) = sse_hub.is_rev_caught_up(&meta);
                let run_try_read = |req_read: StoreRead| match scoped_store.as_ref() {
                    Some(scoped) => ScopedReadCtx {
                        scoped,
                        raw_backend: backend,
                        policy: &policy,
                    }
                    .execute_try_read_table(&spec, req_read),
                    None => policy
                        .execute_try_read_table(backend, &spec, req_read)
                        .map_err(ApiError::from_rpc_error),
                };
                if let Some(map) = revs
                    .as_ref()
                    .filter(|_| !has_after_cursor && nodes.is_empty())
                {
                    let rev_tag = encode_table_revs(map);
                    let scope = if caught_up && scoped_store.is_none() {
                        RevScope {
                            domain_rev: map.values().copied().max().unwrap_or(0),
                            source: RevSource::Table,
                            uses_events_floor: false,
                        }
                    } else {
                        RevScope {
                            domain_rev: meta.head_seq,
                            source: RevSource::HeadFallback,
                            uses_events_floor: true,
                        }
                    };
                    let etag = build_scoped_etag(
                        "read",
                        &rev_epoch,
                        &meta,
                        &viewer,
                        acl_epoch,
                        scope,
                        &[
                            ("op", "try_read_table"),
                            ("src", scope.source.as_str()),
                            ("req", &req_hash),
                            ("revs", &rev_tag),
                        ],
                    );
                    if if_none_match_matches(&inm_headers, &etag) {
                        if let Some(ref scoped) = scoped_store {
                            check_scoped_store_live(scoped)?;
                        }
                        policy
                            .authorize_read_target_for_backend(backend, &read)
                            .map_err(ApiError::from_rpc_error)?;
                        if !matches_spec {
                            return Err(ApiError::bad_request(
                                "try_read_table requires a table_get or table_query matching spec.name",
                            ));
                        }
                        spec.validate().map_err(ApiError::bad_request)?;
                        return Ok((meta, Some(etag), None));
                    }
                    let res = run_try_read(read)?;
                    Ok((meta, Some(etag), Some(res)))
                } else {
                    let res = run_try_read(read)?;
                    Ok((meta, None, Some(res)))
                }
            })
            .await?;
            match outcome {
                (meta, Some(etag), None) => {
                    Ok(not_modified_with_epoch(&etag, &meta, &state.rev_epoch))
                }
                (meta, etag, Some(result)) => {
                    let raw = serde_json::to_vec(&json!({ "result": result }))
                        .map_err(|_| ApiError::internal())?;
                    let mut resp = json_bytes_response_maybe_gzip(&headers, StatusCode::OK, raw);
                    if let Some(tag) = etag {
                        stamp_etag_headers(&mut resp, &tag);
                    } else {
                        let h = resp.headers_mut();
                        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                        h.insert(header::VARY, HeaderValue::from_static(PRIVATE_VARY));
                    }
                    stamp_sync_headers(&mut resp, &meta);
                    stamp_rev_epoch_header(&mut resp, &state.rev_epoch);
                    Ok(resp)
                }
                (_, None, None) => Err(ApiError::internal()),
            }
        }
        ReadRequest::Read { mut read, opts } => {
            opts.validate()?;
            validate_and_clamp_read(&mut read)?;
            let authz = effective_read_authorizer(&state, &auth);
            let _ = state.sse_hub.catchup(&state.store, authz.as_ref()).await;
            let req_hash = sha256_hex_json(
                &serde_json::to_value((&read, &opts)).map_err(|_| ApiError::internal())?,
            );
            let mut tables = BTreeSet::new();
            let mut nodes = Vec::new();
            let mut has_after_cursor = false;
            collect_read_targets(&read, &mut tables, &mut nodes, &mut has_after_cursor);
            let table_list: Vec<String> = tables.into_iter().collect();
            let policy = auth.session.read_policy();
            let store = state.store.clone();
            let scoped_store = auth.scoped_store.clone();
            let sse_hub = Arc::clone(&state.sse_hub);
            let viewer = compute_viewer_tag(&auth.identity);
            let rev_epoch = state.rev_epoch.clone();
            let inm_headers = headers.clone();
            let outcome = run_blocking(move || {
                let backend = store.backend().as_ref();
                if let Some(ref scoped) = scoped_store {
                    check_scoped_store_live(scoped)?;
                }
                let table_revs_map = if table_list.is_empty() {
                    Some(BTreeMap::new())
                } else {
                    policy
                        .execute_table_revs(backend, &table_list)
                        .map_err(ApiError::from_rpc_error)?
                };
                let meta = store.sync_meta().map_err(|_| ApiError::internal())?;
                let etag = table_revs_map
                    .as_ref()
                    .filter(|_| !has_after_cursor)
                    .map(|map| {
                        let (scope, acl_epoch) = if scoped_store.is_some() {
                            // Avoid leaking per-node/per-tag domain revisions
                            // for out-of-scope targets in weak ETags.
                            (
                                RevScope {
                                    domain_rev: meta.head_seq,
                                    source: RevSource::HeadFallback,
                                    uses_events_floor: true,
                                },
                                sse_hub.acl_epoch(),
                            )
                        } else {
                            sse_hub.read_scope(&read, map, &meta)
                        };
                        let rev_tag = encode_table_revs(map);
                        build_scoped_etag(
                            "read",
                            &rev_epoch,
                            &meta,
                            &viewer,
                            acl_epoch,
                            scope,
                            &[
                                ("op", "read"),
                                ("src", scope.source.as_str()),
                                ("req", &req_hash),
                                ("revs", &rev_tag),
                            ],
                        )
                    });
                let scoped_ctx = scoped_store.as_ref().map(|scoped| ScopedReadCtx {
                    scoped,
                    raw_backend: backend,
                    policy: &policy,
                });
                if let Some(ref tag) = etag {
                    if if_none_match_matches(&inm_headers, tag) {
                        // Guard against forged ETags on restricted targets and
                        // nodes before returning 304; bare Node reads invoke
                        // target auth once inside verify_nodes_visible.
                        if !matches!(read, StoreRead::Node { .. }) {
                            if let Some(ref scoped) = scoped_store {
                                check_scoped_store_live(scoped)?;
                            }
                            policy
                                .authorize_read_target_for_backend(backend, &read)
                                .map_err(ApiError::from_rpc_error)?;
                        }
                        match scoped_ctx.as_ref() {
                            Some(ctx) => ctx.verify_nodes_visible(&nodes)?,
                            None => verify_nodes_visible(&policy, backend, &nodes)?,
                        }
                        return Ok((meta, Some(tag.clone()), None));
                    }
                }
                let mut res = match scoped_ctx.as_ref() {
                    Some(ctx) => ctx.execute_read(&read, &table_list)?,
                    None => policy
                        .execute_read(backend, read)
                        .map_err(ApiError::from_rpc_error)?,
                };
                let truncated = apply_read_projection(&mut res, &opts);
                Ok((meta, etag, Some((res, truncated))))
            })
            .await?;
            match outcome {
                (meta, Some(etag), None) => {
                    Ok(not_modified_with_epoch(&etag, &meta, &state.rev_epoch))
                }
                (meta, etag, Some((result, body_truncated))) => {
                    let mut body = json!({ "result": result });
                    if body_truncated {
                        body["body_truncated"] = Value::Bool(true);
                    }
                    let raw = serde_json::to_vec(&body).map_err(|_| ApiError::internal())?;
                    let mut resp = json_bytes_response_maybe_gzip(&headers, StatusCode::OK, raw);
                    if let Some(tag) = etag {
                        stamp_etag_headers(&mut resp, &tag);
                    } else {
                        let h = resp.headers_mut();
                        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                        h.insert(header::VARY, HeaderValue::from_static(PRIVATE_VARY));
                    }
                    stamp_sync_headers(&mut resp, &meta);
                    stamp_rev_epoch_header(&mut resp, &state.rev_epoch);
                    Ok(resp)
                }
                (_, None, None) => Err(ApiError::internal()),
            }
        }
    }
}

/// Request body for `POST /api/v1/query`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum QueryRequest {
    TaggedPage {
        query: TaggedPageQuery,
        #[serde(flatten)]
        opts: ReadProjectionOpts,
    },
    IncomingTree {
        query: IncomingTreeQuery,
        #[serde(flatten)]
        opts: ReadProjectionOpts,
    },
    ActiveNodesPage {
        #[serde(default)]
        after_id: Option<String>,
        #[serde(default)]
        limit: Option<usize>,
        #[serde(flatten)]
        opts: ReadProjectionOpts,
    },
    EventsPage {
        query: EventsPageQuery,
    },
    IncomingTrees {
        query: IncomingTreesQuery,
        #[serde(flatten)]
        opts: ReadProjectionOpts,
    },
}

/// `POST /api/v1/query` — bounded keyset cursor queries with weak `ETag`/`304`.
pub(crate) async fn handle_query(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    payload: Result<Json<QueryRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let mut req = extract_json(payload)?;
    match req {
        QueryRequest::EventsPage { query } => {
            return handle_events_page(&state, &auth, &headers, query).await;
        }
        QueryRequest::IncomingTrees { query, opts } => {
            return handle_incoming_trees(&state, &auth, &headers, query, opts).await;
        }
        _ => {}
    }
    match &mut req {
        QueryRequest::TaggedPage { query, opts } => {
            opts.validate()?;
            query.limit = Some(
                query
                    .limit
                    .unwrap_or(DEFAULT_PAGE_LIMIT)
                    .clamp(1, MAX_PAGE_LIMIT),
            );
        }
        QueryRequest::IncomingTree { query, opts } => {
            opts.validate()?;
            query.root_id = query.root_id.trim().to_string();
            query.limit = Some(
                query
                    .limit
                    .unwrap_or(DEFAULT_PAGE_LIMIT)
                    .clamp(1, MAX_PAGE_LIMIT),
            );
            query.max_nodes = Some(
                query
                    .max_nodes
                    .unwrap_or(DEFAULT_TREE_MAX_NODES)
                    .clamp(1, MAX_TREE_MAX_NODES),
            );
        }
        QueryRequest::ActiveNodesPage { limit, opts, .. } => {
            opts.validate()?;
            *limit = Some(
                limit
                    .unwrap_or(DEFAULT_READ_LIMIT)
                    .clamp(1, MAX_ACTIVE_NODES_LIMIT),
            );
        }
        QueryRequest::EventsPage { .. } | QueryRequest::IncomingTrees { .. } => {
            unreachable!("handled above")
        }
    }
    let authz = effective_read_authorizer(&state, &auth);
    let _ = state.sse_hub.catchup(&state.store, authz.as_ref()).await;
    let req_hash = sha256_hex_json(&serde_json::to_value(&req).map_err(|_| ApiError::internal())?);
    let policy = auth.session.read_policy();
    let store = state.store.clone();
    let scoped_store = auth.scoped_store.clone();
    let sse_hub = Arc::clone(&state.sse_hub);
    let viewer = compute_viewer_tag(&auth.identity);
    let rev_epoch = state.rev_epoch.clone();
    let inm_headers = headers.clone();

    let (meta, etag, body) = run_blocking(move || {
        let backend = store.backend().as_ref();
        if let Some(ref scoped) = scoped_store {
            check_scoped_store_live(scoped)?;
        }
        let meta = store.sync_meta().map_err(|_| ApiError::internal())?;
        let tree_key = if scoped_store.is_some() {
            None
        } else {
            match &req {
                QueryRequest::IncomingTree { .. } => Some(format!("it:{viewer}:{req_hash}")),
                QueryRequest::TaggedPage { query, .. } if query.incoming_summary.is_some() => {
                    Some(format!("tp:{viewer}:{req_hash}"))
                }
                _ => None,
            }
        };
        let (pre_scope, pre_acl_epoch) = if scoped_store.is_some() {
            (
                RevScope {
                    domain_rev: meta.head_seq,
                    source: RevSource::HeadFallback,
                    uses_events_floor: true,
                },
                sse_hub.acl_epoch(),
            )
        } else {
            sse_hub.query_scope(&req, tree_key.as_deref(), &meta)
        };
        let pre_etag = build_scoped_etag(
            "query",
            &rev_epoch,
            &meta,
            &viewer,
            pre_acl_epoch,
            pre_scope,
            &[
                ("op", "query"),
                ("src", pre_scope.source.as_str()),
                ("req", &req_hash),
            ],
        );
        let scoped_ctx = scoped_store.as_ref().map(|scoped| ScopedReadCtx {
            scoped,
            raw_backend: backend,
            policy: &policy,
        });
        if if_none_match_matches(&inm_headers, &pre_etag) {
            if let QueryRequest::IncomingTree { ref query, .. } = req {
                match scoped_ctx.as_ref() {
                    Some(ctx) => ctx.verify_nodes_visible(std::slice::from_ref(&query.root_id))?,
                    None => verify_nodes_visible(
                        &policy,
                        backend,
                        std::slice::from_ref(&query.root_id),
                    )?,
                }
            } else if let Some(ref scoped) = scoped_store {
                check_scoped_store_live(scoped)?;
            }
            return Ok((meta, pre_etag, None));
        }
        let mut truncated = false;
        let max_members = sse_hub.max_tree_members();
        let mut observed_tree: Option<(Vec<String>, bool)> = None;
        let result_val = match &req {
            QueryRequest::TaggedPage { query, opts } => {
                let mut page = match scoped_ctx.as_ref() {
                    Some(ctx) => ctx.execute_tagged_page(query)?,
                    None => policy
                        .execute_tagged_page(backend, query)
                        .map_err(ApiError::from_rpc_error)?,
                };
                if scoped_ctx.is_none() {
                    if let Some(ref spec) = query.incoming_summary {
                        let roots: Vec<String> =
                            page.items.iter().map(|it| it.node.id.clone()).collect();
                        observed_tree = collect_incoming_descendant_ids(
                            backend,
                            &roots,
                            &spec.edge_kinds,
                            max_members,
                        )
                        .ok();
                    }
                }
                for item in &mut page.items {
                    truncated |= project_node_body(&mut item.node, opts);
                }
                serde_json::to_value(page).map_err(|_| ApiError::internal())?
            }
            QueryRequest::IncomingTree { query, opts } => {
                let mut tree = match scoped_ctx.as_ref() {
                    Some(ctx) => ctx.execute_incoming_tree(query)?,
                    None => policy
                        .execute_incoming_tree(backend, query)
                        .map_err(ApiError::from_rpc_error)?,
                };
                if scoped_ctx.is_none() {
                    observed_tree = collect_incoming_descendant_ids(
                        backend,
                        std::slice::from_ref(&query.root_id),
                        &query.edge_kinds,
                        max_members,
                    )
                    .ok();
                }
                for item in &mut tree.items {
                    truncated |= project_node_body(&mut item.node, opts);
                }
                serde_json::to_value(tree).map_err(|_| ApiError::internal())?
            }
            QueryRequest::ActiveNodesPage {
                after_id,
                limit,
                opts,
            } => {
                let lim = limit.unwrap_or(DEFAULT_READ_LIMIT);
                let mut nodes = match scoped_ctx.as_ref() {
                    Some(ctx) => ctx.execute_active_nodes_page(after_id.as_deref(), lim)?,
                    None => policy
                        .execute_active_nodes_page(backend, after_id.as_deref(), lim)
                        .map_err(ApiError::from_rpc_error)?,
                };
                for n in &mut nodes {
                    truncated |= project_node_body(n, opts);
                }
                serde_json::to_value(nodes).map_err(|_| ApiError::internal())?
            }
            QueryRequest::EventsPage { .. } | QueryRequest::IncomingTrees { .. } => {
                unreachable!("handled above")
            }
        };

        let mut final_etag = pre_etag;
        if let Some(ref key) = tree_key {
            let post_meta = store.sync_meta().ok();
            let same_meta = post_meta.as_ref() == Some(&meta);
            if same_meta {
                match observed_tree {
                    Some((members, complete)) => {
                        sse_hub.record_tree_members(key, members, complete, &meta);
                    }
                    None => sse_hub.forget_tree_members(key),
                }
                let (post_scope, post_acl_epoch) =
                    sse_hub.query_scope(&req, Some(key.as_str()), &meta);
                if post_acl_epoch == pre_acl_epoch {
                    final_etag = build_scoped_etag(
                        "query",
                        &rev_epoch,
                        &meta,
                        &viewer,
                        post_acl_epoch,
                        post_scope,
                        &[
                            ("op", "query"),
                            ("src", post_scope.source.as_str()),
                            ("req", &req_hash),
                        ],
                    );
                }
            } else {
                sse_hub.forget_tree_members(key);
            }
        }

        let mut body = json!({ "result": result_val });
        if truncated {
            body["body_truncated"] = Value::Bool(true);
        }
        Ok((meta, final_etag, Some(body)))
    })
    .await?;

    match body {
        None => Ok(not_modified_with_epoch(&etag, &meta, &state.rev_epoch)),
        Some(val) => {
            let raw = serde_json::to_vec(&val).map_err(|_| ApiError::internal())?;
            let mut resp = json_bytes_response_maybe_gzip(&headers, StatusCode::OK, raw);
            stamp_etag_headers(&mut resp, &etag);
            stamp_sync_headers(&mut resp, &meta);
            stamp_rev_epoch_header(&mut resp, &state.rev_epoch);
            Ok(resp)
        }
    }
}

/// Request body for `POST /api/v1/commit`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CommitRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller: Option<String>,
    pub preconditions: Vec<Precondition>,
    pub ops: Vec<CommitOp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_op_id: Option<String>,
    /// Accepted for wire compatibility and unconditionally ignored for peers in
    /// favor of server-computed `compute_commit_request_hash`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_hash: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub delegated_tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initiating_principal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provenance: Option<CommitProvenance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wake_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directive_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller_privilege: Option<CommitPrivilege>,
}

fn provenance_header_value(prov: CommitProvenance) -> &'static str {
    match prov {
        CommitProvenance::Directive => "directive",
        CommitProvenance::Request => "request",
        CommitProvenance::UntrustedData => "untrusted_data",
    }
}

fn clamp_provenance_to_request(prov: Option<CommitProvenance>) -> CommitProvenance {
    prov.map_or(CommitProvenance::Request, |p| {
        p.min(CommitProvenance::Request)
    })
}

fn clamp_human_commit_meta(
    meta: &mut CommitMeta,
    clamp_human: bool,
    drop_admin_privilege: bool,
) {
    if !clamp_human {
        return;
    }
    meta.provenance = Some(clamp_provenance_to_request(meta.provenance));
    if drop_admin_privilege || meta.caller_privilege == Some(CommitPrivilege::Owner) {
        meta.caller_privilege = Some(CommitPrivilege::None);
    }
}

/// Executes an authorized commit through the Store's single-hook pipeline,
/// shared by `POST /api/v1/commit`, fenced leases, and blob pointer commits.
pub(crate) async fn execute_authorized_commit(
    state: &AppState,
    auth: &AuthContext,
    req: CommitRequest,
) -> Result<CommitResult, ApiError> {
    let (result, _) = execute_authorized_commit_with_directive(state, auth, req, None).await?;
    Ok(result)
}

async fn execute_authorized_commit_with_directive(
    state: &AppState,
    auth: &AuthContext,
    req: CommitRequest,
    header_directive_token: Option<String>,
) -> Result<(CommitResult, Option<CommitProvenance>), ApiError> {
    auth.require_write(state.config.read_only)?;
    let body_directive_token = req
        .directive_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let directive_token = match (header_directive_token, body_directive_token) {
        (Some(h), Some(b)) if h != b => {
            return Err(ApiError::forbidden_reason(
                "conflicting directive tokens in header and body",
            ));
        }
        (Some(h), _) => Some(h),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    if req.ops.iter().any(|op| {
        let target = match op {
            CommitOp::PutNode { id: Some(id), .. }
            | CommitOp::PatchNode { id, .. }
            | CommitOp::DeleteNode { id, .. }
            | CommitOp::AddTags { id, .. }
            | CommitOp::RemoveTags { id, .. } => Some(id.as_str()),
            _ => None,
        };
        target.is_some_and(|id| {
            id.trim()
                .eq_ignore_ascii_case(crate::tailscale::TAILSCALE_OWNER_PIN_NODE_ID)
        })
    }) {
        return Err(ApiError::forbidden_reason(
            "store:tailscale_owner_pin is immutable via client commit",
        ));
    }

    let (caller, allowed_roles) = auth
        .session
        .authorize_commit_for_store(
            Some(&state.store),
            req.caller.as_deref(),
            &req.ops,
            &req.delegated_tags,
        )
        .await
        .map_err(|e| ApiError::from_commit_error(rpc_error_to_commit(e)))?;

    let policy = auth.session.read_policy();
    SessionReadPolicy::validate_commit_emit_limits(&req.ops)
        .map_err(ApiError::from_commit_error)?;
    if !matches!(policy, SessionReadPolicy::AllowAll) {
        let backend = Arc::clone(state.store.backend());
        let pre = req.preconditions.clone();
        let ops = req.ops.clone();
        run_blocking(move || {
            policy
                .authorize_commit_tables_for_backend(backend.as_ref(), &pre, &ops)
                .map_err(ApiError::from_commit_error)?;
            policy
                .authorize_commit_nodes(backend.as_ref(), &pre, &ops)
                .map_err(ApiError::from_commit_error)
        })
        .await?;
    }

    let raw_wake_token = req.wake_token.clone();
    let requested_provenance = req.provenance;
    let is_human = matches!(auth.identity.principal, Principal::Human(_));
    let human_drop_admin =
        is_human && (auth.identity.has_peer_or_ro_ceiling() || auth.scoped_store.is_some());
    let clamp_human = is_human && (!auth.identity.scope.is_owner() || human_drop_admin);
    let (pre_provenance, pre_caller_privilege) = if clamp_human {
        (Some(clamp_provenance_to_request(req.provenance)), None)
    } else {
        (req.provenance, req.caller_privilege)
    };
    let mut meta = auth
        .session
        .stamp_commit_meta_for_store(
            &caller,
            &state.store,
            CommitMeta {
                client_op_id: req.client_op_id,
                // Always compute request_hash server-side for peer principals.
                request_hash: None,
                delegated_tags: allowed_roles,
                initiating_principal: req.initiating_principal,
                provenance: pre_provenance,
                wake_token: req.wake_token,
                caller_privilege: pre_caller_privilege,
                wake_verified: false,
            },
        )
        .await
        .map_err(|e| ApiError::from_commit_error(rpc_error_to_commit(e)))?;

    if let Some(ref dtok) = directive_token {
        if !matches!(auth.identity.principal, Principal::Agent(_)) {
            return Err(ApiError::forbidden_reason(
                "directive tokens are only valid for agent principals",
            ));
        }
        let scoped = state.scoped_tokens.clone();
        let store_clone = state.store.clone();
        let server_multi_user = state.server_auth.is_multi_user();
        let caller_principal = caller.principal.clone();
        let dtok_owned = dtok.clone();
        let (issuer_human, _) = run_blocking(move || {
            let live_uid = store_clone
                .sync_meta()
                .map_err(|_| ApiError::internal())?
                .store_uid;
            scoped.verify_and_consume_directive_token(
                TokenStoreCtx {
                    backend: store_clone.backend().as_ref(),
                    live_store_uid: &live_uid,
                    server_multi_user,
                },
                &caller_principal,
                &dtok_owned,
            )
        })
        .await?;
        let eff_prov = requested_provenance.map_or(CommitProvenance::Directive, |p| {
            p.min(CommitProvenance::Directive)
        });
        meta.initiating_principal = Some(issuer_human);
        meta.provenance = Some(eff_prov);
        meta.caller_privilege = Some(CommitPrivilege::None);
        meta.wake_verified = true;
    } else if meta.wake_verified {
        if let Some(ref wt) = raw_wake_token {
            let scoped = state.scoped_tokens.clone();
            let wt_owned = wt.clone();
            let exp_ms = impromptu_core::state::epoch_now_ms().saturating_add(3_600_000);
            run_blocking(move || scoped.consume_wt1_replay_guard(&wt_owned, exp_ms)).await?;
        }
    } else if matches!(auth.identity.principal, Principal::Agent(_)) {
        // Remote agent HTTP calls without a valid Directive/wake token are clamped <= Request.
        meta.provenance = Some(clamp_provenance_to_request(meta.provenance));
        meta.caller_privilege = Some(CommitPrivilege::None);
    }
    // Re-apply the human credential ceiling unconditionally so neither post-stamp
    // resolution nor `wake_verified` can widen a non-owner, restricted, or scoped human.
    clamp_human_commit_meta(&mut meta, clamp_human, human_drop_admin);

    // `wake_verified` is `#[serde(skip)]`; re-attach the verified token across
    // an authoritative remote RPC backend strictly when verification succeeded.
    if state.store.backend().is_remote_rpc() && meta.wake_verified {
        meta.wake_token = raw_wake_token;
    }
    let effective_provenance = meta.provenance;

    let target_store = auth.store(state).clone();
    let result = if target_store.hooks().is_some() {
        match target_store
            .commit_async_with_meta(&caller, &req.preconditions, &req.ops, meta)
            .await
        {
            Ok(res) => res,
            Err(err) if target_store.scope_token().is_some() => {
                return run_blocking(move || Err(map_scoped_commit_err(&target_store, err))).await;
            }
            Err(err) => return Err(ApiError::from_commit_error(err)),
        }
    } else {
        let pre = req.preconditions;
        let ops = req.ops;
        run_blocking(move || {
            target_store
                .commit_with_meta(&caller, &pre, &ops, meta)
                .map_err(|err| map_scoped_commit_err(&target_store, err))
        })
        .await?
    };

    if result.events.iter().any(event_touches_scope_descriptor) {
        state.sse_hub.notify_scope_epoch_change();
    }

    let st_for_rev = state.clone();
    let events_for_rev = result.events.clone();
    let _ = run_blocking(move || {
        sync_revoked_members_after_commit(&st_for_rev, &events_for_rev);
        Ok(())
    })
    .await;

    if let Some(authz) = state.server_auth.read_authorizer() {
        for ev in &result.events {
            if authz.on_event(ev) {
                state.sse_hub.record_acl_event(ev.seq);
            }
        }
    }
    if let Some(authz) = auth.identity.read_authorizer.as_ref() {
        for ev in &result.events {
            if authz.on_event(ev) {
                state.sse_hub.record_acl_event(ev.seq);
            }
        }
    }
    Ok((result, effective_provenance))
}

/// `POST /api/v1/commit` — atomic CAS multi-op commit with `client_op_id`
/// deduplication.
pub(crate) async fn handle_commit(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
    payload: Result<Json<CommitRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let req = extract_json(payload)?;
    let header_directive = single_header_str(&headers, DIRECTIVE_TOKEN_HEADER)?;
    let (result, effective_prov) =
        execute_authorized_commit_with_directive(&state, &auth, req, header_directive).await?;
    let meta = fetch_sync_meta(&state).await?;
    let mut resp = json_no_store(StatusCode::OK, result);
    stamp_sync_headers(&mut resp, &meta);
    if let Some(prov) = effective_prov {
        if let Ok(hv) = HeaderValue::from_str(provenance_header_value(prov)) {
            resp.headers_mut()
                .insert(HeaderName::from_static(EFFECTIVE_PROVENANCE_HEADER), hv);
        }
    }
    Ok(resp)
}

/// Optional adapter for `POST /api/v1/ops/renew` until `StoreBackend` exposes
/// leased `store/renew_op` natively.
#[async_trait]
pub trait OpRenewHandler: Send + Sync + 'static {
    async fn renew_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<OpStatusRecord, CommitError>;
}

#[derive(Debug, Deserialize)]
pub(crate) struct OpStatusQuery {
    #[serde(default)]
    boot_id: Option<String>,
    #[serde(default)]
    expected_request_hash: Option<String>,
}

fn op_record_response(record: OpStatusRecord) -> Response {
    match record.status {
        OpStatusKind::Pending => json_no_store(StatusCode::ACCEPTED, json!({ "record": record })),
        OpStatusKind::Unknown => json_no_store(
            StatusCode::CONFLICT,
            json!({ "ok": false, "code": ErrorCode::OpUnknown, "record": record }),
        ),
        OpStatusKind::Committed | OpStatusKind::Rejected => {
            json_no_store(StatusCode::OK, json!({ "record": record }))
        }
    }
}

/// `GET /api/v1/ops/{client_op_id}` — caller-scoped `OpStatusRecord` probe.
pub(crate) async fn handle_op_status(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(client_op_id): Path<String>,
    Query(query): Query<OpStatusQuery>,
) -> Result<Response, ApiError> {
    let op_id = validate_client_op_id(&client_op_id).map_err(ApiError::bad_request)?;
    let caller = auth.identity.principal.as_str().to_string();
    let backend = Arc::clone(state.store.backend());
    if let Some(raw_hash) = query.expected_request_hash {
        let req_hash = validate_request_hash(&raw_hash).map_err(ApiError::bad_request)?;
        let scoped_store = auth.scoped_store.clone();
        let commit = run_blocking(move || match scoped_store {
            Some(scoped) => StoreBackend::lookup_commit_dedupe(&scoped, &caller, &op_id, &req_hash)
                .map_err(|e| map_scoped_commit_err(&scoped, e)),
            None => backend
                .lookup_commit_dedupe(&caller, &op_id, &req_hash)
                .map_err(ApiError::from_commit_error),
        })
        .await?;
        return match commit {
            Some(c) => Ok(json_no_store(StatusCode::OK, json!({ "commit": c }))),
            None => Err(ApiError::not_found("operation not found")),
        };
    }
    auth.require_unscoped()?;
    let boot_id = match query.boot_id {
        Some(b) => validate_boot_id(&b).map_err(ApiError::bad_request)?,
        None => state.boot_id.clone(),
    };
    let record = run_blocking(move || {
        backend
            .op_status(&caller, &op_id, &boot_id)
            .map_err(ApiError::bad_request)
    })
    .await?;
    match record {
        Some(rec) => Ok(op_record_response(rec)),
        None => Err(ApiError::not_found("operation not found")),
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpReserveRequest {
    pub(crate) client_op_id: String,
    pub(crate) boot_id: String,
    pub(crate) request_hash: String,
}

pub(crate) async fn handle_op_reserve(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    payload: Result<Json<OpReserveRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    auth.require_write(state.config.read_only)?;
    let req = extract_json(payload)?;
    let op_id = validate_client_op_id(&req.client_op_id).map_err(ApiError::bad_request)?;
    let boot_id = validate_boot_id(&req.boot_id).map_err(ApiError::bad_request)?;
    let req_hash = validate_request_hash(&req.request_hash).map_err(ApiError::bad_request)?;
    let caller = auth.identity.principal.as_str().to_string();
    let backend = Arc::clone(state.store.backend());
    let res = run_blocking(move || {
        backend
            .reserve_op(&caller, &op_id, &boot_id, &req_hash)
            .map_err(ApiError::from_commit_error)
    })
    .await?;
    match res {
        OpReserveResult::Reserved => Ok(json_no_store(StatusCode::OK, res)),
        OpReserveResult::Existing { record } => Ok(op_record_response(record)),
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpBootRequest {
    pub(crate) client_op_id: String,
    pub(crate) boot_id: String,
}

pub(crate) async fn handle_op_renew(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    payload: Result<Json<OpBootRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    auth.require_write(state.config.read_only)?;
    let req = extract_json(payload)?;
    let op_id = validate_client_op_id(&req.client_op_id).map_err(ApiError::bad_request)?;
    let boot_id = validate_boot_id(&req.boot_id).map_err(ApiError::bad_request)?;
    let record = if let Some(handler) = state.op_renew_handler.as_ref() {
        handler
            .renew_op(auth.identity.principal.as_str(), &op_id, &boot_id)
            .await
            .map_err(ApiError::from_commit_error)?
    } else {
        let caller = auth.identity.principal.as_str().to_string();
        let backend = Arc::clone(state.store.backend());
        run_blocking(move || {
            backend
                .renew_op(&caller, &op_id, &boot_id)
                .map_err(ApiError::from_commit_error)
        })
        .await?
    };
    Ok(op_record_response(record))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpCompleteRequest {
    pub(crate) client_op_id: String,
    pub(crate) boot_id: String,
    pub(crate) completion: OpCompletion,
}

pub(crate) async fn handle_op_complete(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    payload: Result<Json<OpCompleteRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    auth.require_write(state.config.read_only)?;
    let req = extract_json(payload)?;
    let op_id = validate_client_op_id(&req.client_op_id).map_err(ApiError::bad_request)?;
    let boot_id = validate_boot_id(&req.boot_id).map_err(ApiError::bad_request)?;
    let caller = auth.identity.principal.as_str().to_string();
    let backend = Arc::clone(state.store.backend());
    let record = run_blocking(move || {
        backend
            .complete_op(&caller, &op_id, &boot_id, req.completion)
            .map_err(ApiError::from_commit_error)
    })
    .await?;
    Ok(op_record_response(record))
}

pub(crate) async fn handle_op_fail_unknown(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    payload: Result<Json<OpBootRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    auth.require_write(state.config.read_only)?;
    let req = extract_json(payload)?;
    let op_id = validate_client_op_id(&req.client_op_id).map_err(ApiError::bad_request)?;
    let boot_id = validate_boot_id(&req.boot_id).map_err(ApiError::bad_request)?;
    let caller = auth.identity.principal.as_str().to_string();
    let backend = Arc::clone(state.store.backend());
    let record = run_blocking(move || {
        backend
            .fail_op_unknown(&caller, &op_id, &boot_id)
            .map_err(ApiError::from_commit_error)
    })
    .await?;
    Ok(json_no_store(StatusCode::OK, json!({ "record": record })))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EnsureTablesRequest {
    pub(crate) tables: Vec<TableSpec>,
}

/// `POST /api/v1/tables/ensure` — idempotent `TableSpec` DDL rejecting core and
/// restricted tables.
pub(crate) async fn handle_tables_ensure(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    payload: Result<Json<EnsureTablesRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    auth.require_write(state.config.read_only)?;
    let req = extract_json(payload)?;
    if req.tables.is_empty() || req.tables.len() > MAX_ENSURE_TABLES {
        return Err(ApiError::bad_request(format!(
            "tables count must be in 1..={MAX_ENSURE_TABLES}"
        )));
    }
    let policy = auth.session.read_policy();
    let backend = Arc::clone(state.store.backend());
    let scoped_store = auth.scoped_store.clone();
    let identity = auth.identity.clone();
    let server_mu = state.server_auth.is_multi_user();
    let count = req.tables.len();
    run_blocking(move || {
        if let Some(ref scoped) = scoped_store {
            check_scoped_store_live(scoped)?;
        }
        let mut store_members_checked = false;
        for spec in &req.tables {
            let is_store_members = spec.name.trim().eq_ignore_ascii_case(STORE_MEMBERS_TABLE);
            if is_builtin_store_table(&spec.name) || (scoped_store.is_some() && is_store_members) {
                return Err(ApiError::forbidden());
            }
            if is_store_members && !store_members_checked {
                let effective_mu = server_mu
                    || store_members_is_populated(backend.as_ref())
                        .map_err(|_| ApiError::internal())?
                    || is_multi_user_store_meta(backend.as_ref())?;
                if effective_mu {
                    require_active_owner_or_admin(
                        backend.as_ref(),
                        true,
                        &identity,
                        "permission denied",
                        None,
                    )
                    .map_err(|e| {
                        if e.status == StatusCode::FORBIDDEN {
                            ApiError::forbidden()
                        } else {
                            e
                        }
                    })?;
                }
                store_members_checked = true;
            }
            policy
                .authorize_ensure_table_for_backend(backend.as_ref(), &spec.name)
                .map_err(ApiError::from_rpc_error)?;
        }
        for spec in &req.tables {
            match scoped_store.as_ref() {
                Some(scoped) => scoped
                    .ensure_table_spec(spec)
                    .map_err(|e| map_scoped_store_err(scoped, e))?,
                None => backend
                    .ensure_table_spec(spec)
                    .map_err(ApiError::bad_request)?,
            }
        }
        Ok(())
    })
    .await?;
    Ok(json_no_store(
        StatusCode::OK,
        json!({ "ok": true, "ensured": count }),
    ))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScratchRequest {
    pub(crate) req: ScratchCommitRequest,
    #[serde(default)]
    pub(crate) known_tables: Vec<TableSpec>,
    #[serde(default)]
    pub(crate) empty: bool,
}

/// `POST /api/v1/scratch` — side-effect-free `*scratch*` commit simulation over
/// the caller's scoped Store (or an empty unseeded Store when `empty` is true).
pub(crate) async fn handle_scratch(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    payload: Result<Json<ScratchRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    auth.require_unscoped()?;
    let body = extract_json(payload)?;
    let policy = auth.session.read_policy();
    let raw_backend = Arc::clone(state.store.backend());
    let scoped = auth.session.scoped_store(state.store.clone());
    let out = run_blocking(move || {
        policy
            .authorize_scratch_request_for_backend(raw_backend.as_ref(), &body.req)
            .map_err(ApiError::from_rpc_error)?;
        let seed = if body.empty { None } else { Some(&scoped) };
        simulate_scratch_commit(seed, &body.known_tables, &body.req).map_err(ApiError::bad_request)
    })
    .await?;
    Ok(json_no_store(StatusCode::OK, out))
}

/// `POST /api/v1/admin/export` — owner-only bounded Store export.
pub(crate) async fn handle_admin_export(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    payload: Result<Json<StoreExportRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    auth.require_owner()?;
    let req = extract_json(payload)?;
    let backend = Arc::clone(state.store.backend());
    let out = run_blocking(move || backend.export(req).map_err(|_| ApiError::internal())).await?;
    Ok(json_no_store(StatusCode::OK, out))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PruneEventsRequest {
    pub(crate) through_seq: u64,
}

/// `POST /api/v1/admin/prune-events` — owner-only event-log compaction.
pub(crate) async fn handle_admin_prune_events(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    payload: Result<Json<PruneEventsRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    auth.require_owner()?;
    auth.require_write(state.config.read_only)?;
    let req = extract_json(payload)?;
    let store = state.store.clone();
    let (deleted, meta) = run_blocking(move || {
        let deleted = store
            .backend()
            .prune_events_through(req.through_seq)
            .map_err(|_| ApiError::internal())?;
        let meta = store.sync_meta().map_err(|_| ApiError::internal())?;
        Ok((deleted, meta))
    })
    .await?;
    state.sse_hub.advance_floor(meta.events_floor_seq);
    let mut resp = json_no_store(
        StatusCode::OK,
        json!({ "deleted": deleted, "events_floor_seq": meta.events_floor_seq }),
    );
    stamp_sync_headers(&mut resp, &meta);
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthenticatedIdentity, DigestTokenAuthBackend};
    use crate::config::{ServerRole, StoreHttpConfig};
    use crate::device_auth::DeviceScope;
    use crate::invites::InviteStore;
    use crate::relay::RelayHub;
    use crate::scoped_tokens::{
        full_store_members_table_spec, ScopedTokenConfig, ScopedTokenStore, TokenAccessMode,
    };
    use crate::sse::SseHub;
    use crate::traces::TraceHub;
    use impromptu_core::state::{
        epoch_now_ms, ColSpec, ColType, Handle, SqlVal, StoreSubscription, TableSchema,
        OMITTED_ACTOR,
    };
    use impromptu_store::{
        mint_wake_token, MemoryBackend, Store, StoreServerAuth, StoreSessionAuth, WakeTokenClaims,
    };
    use std::sync::atomic::AtomicU16;
    use std::sync::Mutex;
    use tokio_util::sync::CancellationToken;
    use zeroize::Zeroizing;

    struct RecordingRemoteBackend {
        inner: MemoryBackend,
        metas: Mutex<Vec<CommitMeta>>,
        store_members_reads: Mutex<usize>,
        store_meta_reads: Mutex<usize>,
    }

    impl RecordingRemoteBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                inner: MemoryBackend::new(),
                metas: Mutex::new(Vec::new()),
                store_members_reads: Mutex::new(0),
                store_meta_reads: Mutex::new(0),
            })
        }

        fn take_last_meta(&self) -> CommitMeta {
            self.metas.lock().unwrap().pop().expect("recorded commit meta")
        }

        fn reset_read_counts(&self) {
            *self.store_members_reads.lock().unwrap() = 0;
            *self.store_meta_reads.lock().unwrap() = 0;
        }

        fn read_counts(&self) -> (usize, usize) {
            (
                *self.store_members_reads.lock().unwrap(),
                *self.store_meta_reads.lock().unwrap(),
            )
        }
    }

    impl StoreBackend for RecordingRemoteBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }

        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(spec)
        }

        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }

        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.metas.lock().unwrap().push(meta.clone());
            self.inner.commit_with_meta(caller, pre, ops, meta)
        }

        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if matches!(&req, StoreRead::Node { id } if id.trim() == "store:meta") {
                *self.store_meta_reads.lock().unwrap() += 1;
            }
            self.inner.read(req)
        }

        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            if spec.name.trim().eq_ignore_ascii_case(STORE_MEMBERS_TABLE) {
                *self.store_members_reads.lock().unwrap() += 1;
            }
            self.inner.try_read_table_spec(spec, req)
        }

        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }

        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }

        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }

        fn is_remote_rpc(&self) -> bool {
            true
        }
    }

    fn seed_member(backend: &MemoryBackend, principal: &str, role: &str) {
        backend
            .ensure_table_spec(&full_store_members_table_spec())
            .unwrap();
        let now = epoch_now_ms();
        let values = BTreeMap::from([
            ("principal".into(), SqlVal::Text(principal.into())),
            ("external_iss".into(), SqlVal::Null),
            ("external_sub".into(), SqlVal::Null),
            ("role".into(), SqlVal::Text(role.into())),
            ("status".into(), SqlVal::Text("active".into())),
            ("invited_by".into(), SqlVal::Null),
            ("joined_at_ms".into(), SqlVal::Int(now)),
            ("updated_at_ms".into(), SqlVal::Int(now)),
        ]);
        backend
            .commit(
                &[],
                &[CommitOp::TablePut {
                    table: STORE_MEMBERS_TABLE.into(),
                    pk: SqlVal::Text(principal.into()),
                    values,
                    actor: "store".into(),
                    silent: false,
                }],
            )
            .unwrap();
    }

    fn make_test_state(
        backend: Arc<RecordingRemoteBackend>,
        secret: [u8; 32],
        multi_user: bool,
    ) -> AppState {
        let store = Store::from_backend_unhooked(backend);
        let uid = store.sync_meta().unwrap().store_uid;
        let config = StoreHttpConfig::default();
        let scoped_tokens =
            ScopedTokenStore::in_memory("inst_handlers_ut", &uid, ScopedTokenConfig::default())
                .unwrap();
        let invites = InviteStore::in_memory(&uid).unwrap();
        AppState {
            store,
            server_auth: StoreServerAuth::with_secret(secret, None).with_multi_user(multi_user),
            auth_backend: Arc::new(DigestTokenAuthBackend::new("inst_handlers_ut")),
            device_auth: None,
            scoped_tokens,
            invites,
            tailscale_bin: None,
            bound_port: Arc::new(AtomicU16::new(0)),
            op_renew_handler: None,
            exchange_secret: [0x11u8; 32],
            scope_token_secret: Arc::new(Zeroizing::new([0x22u8; 32])),
            role: ServerRole::store(),
            display_name: None,
            server_version: "test".into(),
            min_protocol_version: 1,
            extra_capabilities: Arc::new(Vec::new()),
            boot_id: "boot_test".into(),
            rev_epoch: "rev_test".into(),
            rev_state_dir: None,
            sse_hub: Arc::new(SseHub::new(16, 16)),
            trace_hub: Arc::new(TraceHub::new(&config.traces)),
            relay_hub: Arc::new(RelayHub::new()),
            push: None,
            oidc: None,
            shutdown: CancellationToken::new(),
            config: Arc::new(config),
        }
    }

    fn note_commit_req(
        id: &str,
        provenance: Option<CommitProvenance>,
        caller_privilege: Option<CommitPrivilege>,
    ) -> CommitRequest {
        CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some(id.to_string()),
                tags: vec!["note".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "ok": true }),
            }],
            provenance,
            caller_privilege,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn direct_human_commit_clamps_owner_scope_with_peer_or_ro_ceiling_and_wake_verified() {
        let secret = [0x77u8; 32];
        let spy = RecordingRemoteBackend::new();
        seed_member(&spy.inner, "human:alice", "owner");
        seed_member(&spy.inner, "human:adm", "admin");
        let state = make_test_state(Arc::clone(&spy), secret, true);

        let cases = [
            ("owner-dev-peer", "human:alice", Some(DeviceScope::Peer), None, false),
            ("owner-dev-ro", "human:alice", Some(DeviceScope::ReadOnly), None, false),
            ("owner-tok-ro", "human:alice", None, Some(TokenAccessMode::Ro), false),
            ("owner-scoped", "human:alice", None, None, true),
            ("admin-dev-peer", "human:adm", Some(DeviceScope::Peer), None, false),
            ("admin-tok-ro", "human:adm", None, Some(TokenAccessMode::Ro), false),
            ("admin-scoped", "human:adm", None, None, true),
        ];
        for (label, principal, dev_scope, tok_mode, is_scoped) in cases {
            let mut identity = AuthenticatedIdentity::new(
                Principal::parse(principal).unwrap(),
                AuthScope::Owner,
                AuthTransport::Bearer,
            );
            identity.device_scope = dev_scope;
            identity.token_mode = tok_mode;
            let session =
                StoreSessionAuth::for_principal(state.server_auth.clone(), principal).unwrap();
            let auth = AuthContext {
                identity,
                session,
                scoped_store: is_scoped.then(|| state.store.clone()),
            };
            let (_, eff_prov) = execute_authorized_commit_with_directive(
                &state,
                &auth,
                note_commit_req(
                    &format!("note:{label}"),
                    Some(CommitProvenance::Directive),
                    Some(CommitPrivilege::Owner),
                ),
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("{label}: {e:?}"));
            let meta = spy.take_last_meta();
            assert_eq!(eff_prov, Some(CommitProvenance::Request), "{label}");
            assert_eq!(
                (meta.provenance, meta.caller_privilege),
                (Some(CommitProvenance::Request), Some(CommitPrivilege::None)),
                "{label}"
            );

            // Explicit UntrustedData is never widened to Request.
            let (_, untrusted_prov) = execute_authorized_commit_with_directive(
                &state,
                &auth,
                note_commit_req(
                    &format!("note:{label}-u"),
                    Some(CommitProvenance::UntrustedData),
                    Some(CommitPrivilege::Owner),
                ),
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("{label} untrusted: {e:?}"));
            let umeta = spy.take_last_meta();
            assert_eq!(untrusted_prov, Some(CommitProvenance::UntrustedData), "{label}");
            assert_eq!(
                (umeta.provenance, umeta.caller_privilege),
                (Some(CommitProvenance::UntrustedData), Some(CommitPrivilege::None)),
                "{label}"
            );
        }

        // Unscoped AuthScope::Owner without ceiling stays Directive/Owner; non-restricted
        // AuthScope::Peer admin keeps Request/Admin.
        for (label, principal, scope, dev_scope, want) in [
            (
                "owner-full",
                "human:alice",
                AuthScope::Owner,
                Some(DeviceScope::Full),
                (Some(CommitProvenance::Directive), Some(CommitPrivilege::Owner)),
            ),
            (
                "admin-peer-full",
                "human:adm",
                AuthScope::Peer,
                Some(DeviceScope::Full),
                (Some(CommitProvenance::Request), Some(CommitPrivilege::Admin)),
            ),
        ] {
            let mut identity = AuthenticatedIdentity::new(
                Principal::parse(principal).unwrap(),
                scope,
                AuthTransport::Bearer,
            );
            identity.device_scope = dev_scope;
            let session =
                StoreSessionAuth::for_principal(state.server_auth.clone(), principal).unwrap();
            let auth = AuthContext {
                identity,
                session,
                scoped_store: None,
            };
            let (_, eff_prov) = execute_authorized_commit_with_directive(
                &state,
                &auth,
                note_commit_req(&format!("note:{label}"), None, None),
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("{label}: {e:?}"));
            let meta = spy.take_last_meta();
            assert_eq!(eff_prov, want.0, "{label}");
            assert_eq!((meta.provenance, meta.caller_privilege), want, "{label}");
        }

        // Even if a session verifies a Directive wake_token (meta.wake_verified == true),
        // a restricted Principal::Human identity stays clamped to (Request, None).
        for (idx, (label, scope, dev_scope, tok_mode)) in [
            ("wake-peer", AuthScope::Peer, None, None),
            ("wake-owner-dev-peer", AuthScope::Owner, Some(DeviceScope::Peer), None),
            ("wake-owner-tok-ro", AuthScope::Owner, None, Some(TokenAccessMode::Ro)),
        ]
        .into_iter()
        .enumerate()
        {
            let mut identity = AuthenticatedIdentity::new(
                Principal::parse("human:alice").unwrap(),
                scope,
                AuthTransport::Bearer,
            );
            identity.device_scope = dev_scope;
            identity.token_mode = tok_mode;
            let session = StoreSessionAuth::new(state.server_auth.clone());
            session
                .verify_hello(Some(&hex::encode(secret)), None)
                .unwrap();
            let auth = AuthContext {
                identity,
                session,
                scoped_store: None,
            };
            let wt = mint_wake_token(
                &secret,
                None,
                &WakeTokenClaims {
                    agent_principal: "agent:alice--w1".into(),
                    initiating_principal: "human:alice".into(),
                    provenance: CommitProvenance::Directive,
                    event_seq: 100 + idx as u64,
                    expires_at_ms: spy.now_ms() + 60_000,
                },
            )
            .unwrap();
            let mut req = note_commit_req(
                &format!("note:{label}"),
                None,
                Some(CommitPrivilege::Owner),
            );
            req.caller = Some("agent:alice--w1".into());
            req.wake_token = Some(wt);
            let (_, eff_prov) =
                execute_authorized_commit_with_directive(&state, &auth, req, None)
                    .await
                    .unwrap_or_else(|e| panic!("{label}: {e:?}"));
            let meta = spy.take_last_meta();
            assert!(meta.wake_verified, "{label}: expected wake_verified branch");
            assert_eq!(eff_prov, Some(CommitProvenance::Request), "{label}");
            assert_eq!(
                (meta.provenance, meta.caller_privilege),
                (Some(CommitProvenance::Request), Some(CommitPrivilege::None)),
                "{label}"
            );
        }

        // Direct post-stamp helper check: even when a stamped meta arrives with
        // wake_verified=true and Directive/Owner, clamping drops it to Request/None
        // (and preserves Admin only when drop_admin_privilege is false).
        let mut synthetic = CommitMeta {
            provenance: Some(CommitProvenance::Directive),
            caller_privilege: Some(CommitPrivilege::Owner),
            wake_verified: true,
            ..Default::default()
        };
        clamp_human_commit_meta(&mut synthetic, true, false);
        assert_eq!(
            (synthetic.provenance, synthetic.caller_privilege),
            (Some(CommitProvenance::Request), Some(CommitPrivilege::None))
        );
        let mut synthetic_admin = CommitMeta {
            provenance: Some(CommitProvenance::Directive),
            caller_privilege: Some(CommitPrivilege::Admin),
            wake_verified: true,
            ..Default::default()
        };
        clamp_human_commit_meta(&mut synthetic_admin, true, false);
        assert_eq!(
            (synthetic_admin.provenance, synthetic_admin.caller_privilege),
            (Some(CommitProvenance::Request), Some(CommitPrivilege::Admin))
        );
        clamp_human_commit_meta(&mut synthetic_admin, true, true);
        assert_eq!(
            (synthetic_admin.provenance, synthetic_admin.caller_privilege),
            (Some(CommitProvenance::Request), Some(CommitPrivilege::None))
        );

        // Direct handle_tables_ensure for non-store_members incurs 0 store_members/store:meta reads.
        let su_spy = RecordingRemoteBackend::new();
        let su_state = make_test_state(Arc::clone(&su_spy), secret, false);
        let su_id = AuthenticatedIdentity::new(
            Principal::parse("human:owner").unwrap(),
            AuthScope::Owner,
            AuthTransport::Bearer,
        );
        let su_auth = AuthContext {
            identity: su_id,
            session: StoreSessionAuth::for_principal(su_state.server_auth.clone(), "human:owner")
                .unwrap(),
            scoped_store: None,
        };
        su_spy.reset_read_counts();
        let resp = handle_tables_ensure(
            State(su_state),
            Extension(su_auth),
            Ok(Json(EnsureTablesRequest {
                tables: vec![TableSpec {
                    name: "plain_notes".into(),
                    primary_key: "id".into(),
                    columns: vec![ColSpec::new("id", ColType::Text)],
                    indexes: Vec::new(),
                    versioned: true,
                }],
            })),
        )
        .await
        .expect("ensure plain_notes");
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(su_spy.read_counts(), (0, 0));
    }
}
