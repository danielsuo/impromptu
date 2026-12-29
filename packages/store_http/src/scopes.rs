//! Domain-free Scoped State (`ScopeToken`, `st1.*`) HTTP/SSE boundary helpers,
//! scope-bound read/query execution, and owner-only Scope control-plane
//! endpoints.

use crate::auth::{ct_eq, is_multi_user_store_meta, AuthContext, AuthScope, Principal};
use crate::config::ApiError;
use crate::device_auth::DeviceScope;
use crate::etag::stamp_sync_headers;
use crate::handlers::{extract_json, json_no_store};
use crate::scoped_tokens::{require_active_owner_or_admin, TokenAccessMode};
use crate::server::{run_blocking, AppState};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use axum::Json;
use impromptu_core::state::{
    validate_multi_user_principal, Caller, CommitError, EventQuery, IncomingSummary,
    IncomingTreeQuery, IncomingTreeResult, Node, StoreBackend, StoreEvent, StoreRead,
    StoreReadResult, TableSpec, TaggedPageQuery, TaggedPageResult, METHOD_STORE_EVENTS_PAGE,
};
use impromptu_store::backend::store_members_is_populated;
use impromptu_store::policy::owned_agent_namespace_owner;
use impromptu_store::{
    is_strict_child_scope, parse_scope_policy_node_id, validate_scope_id, verify_scope_token_live,
    ReadAuthContext, ReadAuthorizer, ScopeDescriptor, ScopeError, ScopePolicyNodeRef, ScopeToken,
    SessionReadPolicy, Store, MAX_EVENT_PAGE_SCAN_EVENTS, PERMISSION_DENIED_PREFIX,
    SCOPE_TOKEN_PREFIX,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use zeroize::Zeroizing;

/// Dedicated HTTP request header carrying a signed `st1.<b64url>.<hex_mac>`
/// [`ScopeToken`], accepted standalone or alongside a primary credential whose
/// authenticated principal matches `token.actor()`.
pub const SCOPE_TOKEN_HEADER: &str = "x-impromptu-scope-token";
/// Capability advertised in `HelloResponse` v2 for Scoped State HTTP/SSE
/// transport and control-plane endpoints.
pub const SCOPED_STATE_CAPABILITY: &str = "store.scoped_state_v1";
/// Maximum combined `read_scopes.len() + write_scopes.len()` accepted by the
/// HTTP `ScopeToken` mint and attenuation endpoints.
pub const MAX_SCOPE_TOKEN_SCOPES: usize = 64;
/// Maximum `ScopeToken` lifetime (`24 h`) accepted by the HTTP mint and
/// attenuation endpoints.
pub const MAX_SCOPE_TOKEN_TTL_MS: i64 = 24 * 60 * 60 * 1_000;
/// Maximum single `tokio::time::sleep` step while awaiting SSE `ScopeToken`
/// expiry (avoids `Instant` overflow and periodically re-checks backend clock).
pub(crate) const MAX_SCOPE_EXPIRY_SLEEP_MS: i64 = 3_600_000;
/// Replacement marker emitted when scrubbing signed `st1.*` tokens from errors
/// and `Debug` output.
pub(crate) const REDACTED_SCOPE_TOKEN: &str = "st1.[REDACTED]";

const SCOPED_EVENT_FILTER_PAGE: usize = 500;
const SCOPE_TOKEN_VIEWER_DOMAIN: &[u8] = b"imp-store-http-scope-token-v1\0";
const SCOPE_TOKEN_TYPE: &str = "Bearer";

fn is_scope_token_body_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'=' | b'%')
}

fn is_token_ident_prefix_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

/// Redacts signed `st1.<payload>` [`ScopeToken`] substrings from `raw` while
/// leaving bare `st1.` prefix mentions and words such as `host1.example` intact.
pub fn redact_scope_tokens_in_text(raw: &str) -> String {
    if !raw.contains(SCOPE_TOKEN_PREFIX) {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let pfx_len = SCOPE_TOKEN_PREFIX.len();
    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;
    while let Some(rel) = raw[cursor..].find(SCOPE_TOKEN_PREFIX) {
        let start = cursor + rel;
        let preceded_by_ident = start > 0 && is_token_ident_prefix_byte(bytes[start - 1]);
        let body_start = start + pfx_len;
        let mut body_end = body_start;
        while body_end < bytes.len() && is_scope_token_body_byte(bytes[body_end]) {
            body_end += 1;
        }
        if !preceded_by_ident && body_end > body_start {
            out.push_str(&raw[cursor..start]);
            out.push_str(REDACTED_SCOPE_TOKEN);
            cursor = body_end;
        } else {
            out.push_str(&raw[cursor..body_start]);
            cursor = body_start;
        }
    }
    out.push_str(&raw[cursor..]);
    out
}

/// Extracts an optional single-valued `x-impromptu-scope-token` header, failing
/// closed on duplicate, malformed, empty, or non-`st1.` values without echoing
/// the raw header content.
pub(crate) fn extract_scope_token_header(
    headers: &HeaderMap,
) -> Result<Option<Zeroizing<String>>, ApiError> {
    let mut vals = headers.get_all(SCOPE_TOKEN_HEADER).iter();
    let Some(first) = vals.next() else {
        return Ok(None);
    };
    if vals.next().is_some() {
        return Err(ApiError::unauthorized(
            "multiple x-impromptu-scope-token headers",
        ));
    }
    let raw = first
        .to_str()
        .map_err(|_| ApiError::unauthorized("malformed scope token"))?
        .trim();
    if raw.is_empty()
        || !raw.is_ascii()
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
        || !raw.starts_with(SCOPE_TOKEN_PREFIX)
    {
        return Err(ApiError::unauthorized("malformed scope token"));
    }
    Ok(Some(Zeroizing::new(raw.to_string())))
}

/// Computes a non-secret ETag viewer-tag suffix isolating cached responses by
/// the bound [`ScopeToken`]'s identity, scope sets, and pinned epochs.
pub(crate) fn scope_token_viewer_tag(token: &ScopeToken) -> String {
    let mut h = Sha256::new();
    h.update(SCOPE_TOKEN_VIEWER_DOMAIN);
    let push_str = |hasher: &mut Sha256, s: &str| {
        hasher.update((s.len() as u64).to_le_bytes());
        hasher.update(s.as_bytes());
    };
    push_str(&mut h, token.store_uid());
    push_str(&mut h, token.token_id());
    push_str(&mut h, token.actor());
    h.update((token.read_scopes().len() as u64).to_le_bytes());
    for s in token.read_scopes() {
        push_str(&mut h, s);
    }
    h.update((token.write_scopes().len() as u64).to_le_bytes());
    for s in token.write_scopes() {
        push_str(&mut h, s);
    }
    h.update((token.epochs().len() as u64).to_le_bytes());
    for (s, ep) in token.epochs() {
        push_str(&mut h, s);
        h.update(ep.to_le_bytes());
    }
    format!("st:{}", hex::encode(&h.finalize()[..12]))
}

/// Returns the maximum [`AuthScope`] permitted for a request bound to `token`.
/// Scope-bound requests are never granted operator [`AuthScope::Owner`].
pub(crate) fn scope_token_auth_ceiling(token: &ScopeToken) -> AuthScope {
    if token.write_scopes().is_empty() {
        AuthScope::ReadOnly
    } else {
        AuthScope::Peer
    }
}

/// Fail-closed route allowlist for requests carrying a bound [`ScopeToken`].
///
/// Blocks unscoped credential/session/invite/pairing minting, admin/audit
/// export, event pruning, `*scratch*`, unscoped blob `file_action`, raw
/// `op_dedupe` mutations, and non-scope-isolated side channels (push, relay,
/// traces). `path` is matched after `base_path` stripping inside `inner`.
pub(crate) fn is_scope_bound_route_allowed(method: &Method, path: &str) -> bool {
    match (method, path) {
        (&Method::GET, "/api/auth/status" | "/api/v1/events") => true,
        (
            &Method::POST,
            "/api/v1/read"
            | "/api/v1/query"
            | "/api/v1/commit"
            | "/api/v1/table_revs"
            | "/api/v1/tables/ensure"
            | "/api/v1/leases/acquire"
            | "/api/v1/leases/renew"
            | "/api/v1/leases/release"
            | "/api/v1/scope-tokens/attenuate",
        ) => true,
        (&Method::GET, p) => p
            .strip_prefix("/api/v1/ops/")
            .is_some_and(|rest| !rest.is_empty() && !rest.contains('/')),
        _ => false,
    }
}

fn bare_node_id(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed.strip_prefix("node:").unwrap_or(trimmed)
}

fn is_scope_descriptor_id(raw: &str) -> bool {
    matches!(
        parse_scope_policy_node_id(bare_node_id(raw)),
        Some(Ok(ScopePolicyNodeRef::Descriptor { .. }))
    )
}

/// Returns `true` when `ev` targets a `policy:scope:<scope_id>` descriptor node
/// (as opposed to an opaque `policy:scope:<scope_id>:<pkg>` package policy).
pub(crate) fn event_touches_scope_descriptor(ev: &StoreEvent) -> bool {
    is_scope_descriptor_id(&ev.target)
        || ev
            .payload
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(is_scope_descriptor_id)
}

/// Re-verifies expiry and live per-scope epochs for a scope-bound [`Store`].
pub(crate) fn check_scoped_store_live(scoped: &Store) -> Result<(), ApiError> {
    let Some(token) = scoped.scope_token() else {
        return Ok(());
    };
    verify_scope_token_live(scoped.backend().as_ref(), token)
        .map(|_| ())
        .map_err(ApiError::from_scope_token_auth_error)
}

/// Maps a string error from a scope-bound [`Store`] call, surfacing concurrent
/// expiry or epoch revocation as `401`/`403 E_EPOCH_REVOKED` instead of `400`.
pub(crate) fn map_scoped_store_err(scoped: &Store, err: String) -> ApiError {
    if let Err(live_err) = check_scoped_store_live(scoped) {
        return live_err;
    }
    if err.starts_with(PERMISSION_DENIED_PREFIX) {
        ApiError::forbidden()
    } else {
        ApiError::bad_request(err)
    }
}

/// Maps a [`CommitError`] from a scope-bound [`Store`] commit, surfacing
/// concurrent expiry or epoch revocation as `401`/`403 E_EPOCH_REVOKED`.
pub(crate) fn map_scoped_commit_err(scoped: &Store, err: CommitError) -> ApiError {
    if matches!(
        err,
        CommitError::PermissionDenied(_) | CommitError::PreconditionFailed(_)
    ) {
        if let Err(live_err) = check_scoped_store_live(scoped) {
            return live_err;
        }
    }
    ApiError::from_commit_error(err)
}

/// Filters `events` in place to the exact subset readable through `scoped`
/// (including `deleted_node_tags` resolution and live epoch/expiry checks).
pub(crate) fn retain_events_in_scope(
    scoped: &Store,
    events: &mut Vec<StoreEvent>,
) -> Result<(), ApiError> {
    check_scoped_store_live(scoped)?;
    let (Some(min_seq), Some(max_seq)) = (
        events.iter().map(|e| e.seq).min(),
        events.iter().map(|e| e.seq).max(),
    ) else {
        return Ok(());
    };
    let mut allowed = HashSet::with_capacity(events.len());
    let mut cur_since = min_seq.saturating_sub(1);
    while cur_since < max_seq {
        let page = scoped
            .events_query(EventQuery {
                since_seq: cur_since,
                max_seq: Some(max_seq),
                limit: Some(SCOPED_EVENT_FILTER_PAGE),
                // `Store::events_query` inspects full payloads before projecting;
                // drop bodies here since we only collect readable `seq` values.
                omit_payload_body: true,
                ..Default::default()
            })
            .map_err(|e| map_scoped_store_err(scoped, e))?;
        let page_len = page.len();
        let Some(last_seq) = page.last().map(|e| e.seq) else {
            break;
        };
        for ev in page {
            allowed.insert(ev.seq);
        }
        if page_len < SCOPED_EVENT_FILTER_PAGE || last_seq >= max_seq || last_seq <= cur_since {
            break;
        }
        cur_since = last_seq;
    }
    events.retain(|ev| allowed.contains(&ev.seq));
    check_scoped_store_live(scoped)
}

fn retain_event_payload_body(req: StoreRead) -> StoreRead {
    match req {
        StoreRead::EventsQuery { mut query } => {
            query.omit_payload_body = false;
            StoreRead::EventsQuery { query }
        }
        StoreRead::Snapshot { reads } => StoreRead::Snapshot {
            reads: reads.into_iter().map(retain_event_payload_body).collect(),
        },
        other => other,
    }
}

fn collect_inbox_targets<'a>(req: &'a StoreRead, out: &mut Vec<&'a str>) {
    let push_if_inbox = |raw: &'a str, dst: &mut Vec<&'a str>| {
        // Match `SessionReadPolicy`'s inbox classifier: bare `inbox:` is
        // malformed and `inbox:<ns>:<agent>` is an inbox target, while
        // single-segment `inbox:foo` is an ordinary node ID.
        if bare_node_id(raw)
            .strip_prefix("inbox:")
            .is_some_and(|rest| rest.is_empty() || rest.contains(':'))
        {
            dst.push(raw);
        }
    };
    match req {
        StoreRead::Node { id } | StoreRead::NodeTagEntries { id: Some(id), .. } => {
            push_if_inbox(id, out);
        }
        StoreRead::Edges { src, dst, .. } => {
            if let Some(s) = src.as_deref() {
                push_if_inbox(s, out);
            }
            if let Some(d) = dst.as_deref() {
                push_if_inbox(d, out);
            }
        }
        StoreRead::Snapshot { reads } => {
            for sub in reads {
                collect_inbox_targets(sub, out);
            }
        }
        _ => {}
    }
}

/// Executes reads and queries through a scope-bound [`Store`] while evaluating
/// existing server/identity [`SessionReadPolicy`] and [`ReadAuthorizer`] rules
/// against the raw backend so default-scope RBAC metadata (`policy:rbac`,
/// `store_members`) stays visible to policy checks without leaking to callers.
pub(crate) struct ScopedReadCtx<'a> {
    pub(crate) scoped: &'a Store,
    pub(crate) raw_backend: &'a dyn StoreBackend,
    pub(crate) policy: &'a SessionReadPolicy,
    pub(crate) authz: Option<&'a Arc<dyn ReadAuthorizer>>,
    pub(crate) auth_ctx: &'a ReadAuthContext,
}

impl ScopedReadCtx<'_> {
    fn check_base_target(&self, req: &StoreRead) -> Result<(), ApiError> {
        if !matches!(self.policy, SessionReadPolicy::AllowAll) {
            let mut inbox_ids = Vec::new();
            collect_inbox_targets(req, &mut inbox_ids);
            if !inbox_ids.is_empty() {
                // Probe via an authorizer-free, empty-window `NodeTagEntries`
                // read so `SessionReadPolicy` enforces its exact inbox-target
                // check (including `store_members` / revocation) without
                // turning an out-of-scope restricted node body into a 403
                // existence oracle or running `authz` on a synthetic request.
                let mut inbox_policy = self.policy.clone();
                if let SessionReadPolicy::Principal { authorizer, .. } = &mut inbox_policy {
                    *authorizer = None;
                }
                for id in inbox_ids {
                    inbox_policy
                        .execute_read(
                            self.raw_backend,
                            StoreRead::NodeTagEntries {
                                id: Some(id.to_string()),
                                tag: None,
                                before_ts: Some(i64::MIN),
                                before_id: None,
                                limit: Some(1),
                            },
                        )
                        .map_err(ApiError::from_rpc_error)?;
                }
            }
        }
        if let Some(authz) = self.authz {
            let allowed = authz
                .can_read_target(self.auth_ctx, req, &|r| self.raw_backend.read(r))
                .map_err(|_| ApiError::internal())?;
            if !allowed {
                return Err(ApiError::forbidden());
            }
        }
        Ok(())
    }

    fn check_tables_readable(&self, tables: &[String]) -> Result<(), ApiError> {
        for table in tables {
            let ok = self
                .policy
                .is_table_readable_for_backend(self.raw_backend, table)
                .map_err(ApiError::from_rpc_error)?;
            if !ok {
                return Err(ApiError::forbidden());
            }
        }
        Ok(())
    }

    fn execute_events_read(
        &self,
        orig_req: &StoreRead,
        query: &EventQuery,
        plain_since: bool,
    ) -> Result<StoreReadResult, ApiError> {
        query.validate().map_err(ApiError::bad_request)?;
        if query.is_empty_range() {
            return Ok(StoreReadResult::Events(Vec::new()));
        }
        let cap = query.clamped_limit();
        let mut cur_since = query.since_seq;
        let mut cur_max = query.max_seq;
        let mut batch_lim = cap;
        let mut scanned = 0usize;
        let mut has_more = false;
        let mut out = Vec::new();
        let mut cache = HashMap::new();
        while out.len() < cap && scanned < MAX_EVENT_PAGE_SCAN_EVENTS {
            let fetch_lim = batch_lim.min(MAX_EVENT_PAGE_SCAN_EVENTS - scanned);
            let batch_req = if plain_since {
                StoreRead::EventsSince {
                    since_seq: cur_since,
                    limit: Some(fetch_lim),
                }
            } else {
                let mut q = query.clone();
                q.since_seq = cur_since;
                q.max_seq = cur_max;
                q.omit_payload_body = false;
                q.limit = Some(fetch_lim);
                StoreRead::EventsQuery { query: q }
            };
            let raw = match self
                .scoped
                .read(batch_req)
                .map_err(|e| map_scoped_store_err(self.scoped, e))?
            {
                StoreReadResult::Events(evs) => evs,
                _ => return Err(ApiError::internal()),
            };
            let raw_len = raw.len();
            scanned = scanned.saturating_add(raw_len);
            let Some(last_raw_seq) = raw.last().map(|e| e.seq) else {
                break;
            };
            let exhausted_raw = raw_len < fetch_lim;
            let kept_events = match self
                .policy
                .filter_read_result(
                    self.raw_backend,
                    orig_req,
                    StoreReadResult::Events(raw),
                    &mut cache,
                )
                .map_err(ApiError::from_rpc_error)?
            {
                StoreReadResult::Events(evs) => evs,
                _ => return Err(ApiError::internal()),
            };
            let kept = kept_events.len();
            out.extend(kept_events.into_iter().take(cap - out.len()));
            if out.len() >= cap {
                break;
            }
            if query.descending {
                let Some(next_max) = last_raw_seq.checked_sub(1) else {
                    break;
                };
                if next_max <= cur_since || cur_max.is_some_and(|prev| next_max >= prev) {
                    break;
                }
                cur_max = Some(next_max);
            } else {
                if last_raw_seq <= cur_since || cur_max.is_some_and(|m| last_raw_seq >= m) {
                    break;
                }
                cur_since = last_raw_seq;
            }
            if exhausted_raw {
                break;
            }
            if scanned >= MAX_EVENT_PAGE_SCAN_EVENTS {
                has_more = true;
                break;
            }
            if kept == 0 {
                batch_lim = batch_lim.saturating_mul(2).min(5_000);
            }
        }
        check_scoped_store_live(self.scoped)?;
        if out.is_empty() && has_more {
            return Err(ApiError::bad_request(format!(
                "scoped event scan exceeded per-RPC budget ({MAX_EVENT_PAGE_SCAN_EVENTS} \
                 events) without visible matches; use {METHOD_STORE_EVENTS_PAGE} to advance cursor"
            )));
        }
        Ok(StoreReadResult::Events(out))
    }

    pub(crate) fn execute_read(
        &self,
        req: &StoreRead,
        tables: &[String],
    ) -> Result<StoreReadResult, ApiError> {
        check_scoped_store_live(self.scoped)?;
        self.policy
            .authorize_read_req_static(req)
            .map_err(ApiError::from_rpc_error)?;
        self.check_tables_readable(tables)?;
        self.check_base_target(req)?;
        if matches!(self.policy, SessionReadPolicy::Principal { .. }) {
            match req {
                StoreRead::EventsSince { since_seq, limit } => {
                    let query = EventQuery {
                        since_seq: *since_seq,
                        limit: *limit,
                        ..Default::default()
                    };
                    return self.execute_events_read(req, &query, true);
                }
                StoreRead::EventsQuery { query } => {
                    return self.execute_events_read(req, query, false);
                }
                _ => {}
            }
        }
        let backend_req = if matches!(self.policy, SessionReadPolicy::AllowAll) {
            req.clone()
        } else {
            retain_event_payload_body(req.clone())
        };
        let res = self
            .scoped
            .read(backend_req)
            .map_err(|e| map_scoped_store_err(self.scoped, e))?;
        let mut cache = HashMap::new();
        let filtered = self
            .policy
            .filter_read_result(self.raw_backend, req, res, &mut cache)
            .map_err(ApiError::from_rpc_error)?;
        check_scoped_store_live(self.scoped)?;
        Ok(filtered)
    }

    pub(crate) fn verify_nodes_visible(&self, node_ids: &[String]) -> Result<(), ApiError> {
        check_scoped_store_live(self.scoped)?;
        for id in node_ids {
            self.execute_read(&StoreRead::Node { id: id.clone() }, &[])?;
        }
        Ok(())
    }

    pub(crate) fn execute_try_read_table(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, ApiError> {
        check_scoped_store_live(self.scoped)?;
        let matches_spec = matches!(
            &req,
            StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. }
                if table == &spec.name
        );
        if !matches_spec {
            return Err(ApiError::bad_request(
                "try_read_table requires a table_get or table_query matching spec.name",
            ));
        }
        self.policy
            .authorize_read_req_static(&req)
            .map_err(ApiError::from_rpc_error)?;
        self.check_tables_readable(std::slice::from_ref(&spec.name))?;
        let res = self
            .scoped
            .try_read_table_spec(spec, req)
            .map_err(|e| map_scoped_store_err(self.scoped, e))?;
        check_scoped_store_live(self.scoped)?;
        Ok(res)
    }

    pub(crate) fn execute_active_nodes_page(
        &self,
        after_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Node>, ApiError> {
        check_scoped_store_live(self.scoped)?;
        if matches!(self.policy, SessionReadPolicy::DenyAll) {
            return Err(ApiError::forbidden());
        }
        let cap = limit.clamp(1, 5_000);
        let mut cursor = after_id.map(str::to_string);
        let mut out = Vec::new();
        while out.len() < cap {
            let batch = self
                .scoped
                .active_nodes_page(cursor.as_deref(), cap)
                .map_err(|e| map_scoped_store_err(self.scoped, e))?;
            if batch.is_empty() {
                break;
            }
            let done = batch.len() < cap;
            cursor = batch.last().map(|n| n.id.clone());
            for node in batch {
                let vis = self
                    .policy
                    .is_node_visible_for_backend(self.raw_backend, &node)
                    .map_err(ApiError::from_rpc_error)?;
                if vis {
                    out.push(node);
                    if out.len() >= cap {
                        break;
                    }
                }
            }
            if done {
                break;
            }
        }
        check_scoped_store_live(self.scoped)?;
        Ok(out)
    }

    pub(crate) fn execute_incoming_tree(
        &self,
        req: &IncomingTreeQuery,
    ) -> Result<IncomingTreeResult, ApiError> {
        check_scoped_store_live(self.scoped)?;
        if matches!(self.policy, SessionReadPolicy::DenyAll) {
            return Err(ApiError::forbidden());
        }
        let root_req = StoreRead::Node {
            id: req.root_id.clone(),
        };
        self.check_base_target(&root_req)?;
        if let Some(root) = self
            .scoped
            .node_get(&req.root_id)
            .map_err(|e| map_scoped_store_err(self.scoped, e))?
        {
            let vis = self
                .policy
                .is_node_visible_for_backend(self.raw_backend, &root)
                .map_err(ApiError::from_rpc_error)?;
            if !vis {
                return Err(ApiError::forbidden());
            }
        }
        let mut tree = self
            .scoped
            .query_incoming_tree(req)
            .map_err(|e| map_scoped_store_err(self.scoped, e))?;
        if !matches!(self.policy, SessionReadPolicy::AllowAll) {
            let mut visible_items = Vec::with_capacity(tree.items.len());
            for item in tree.items {
                let vis = self
                    .policy
                    .is_node_visible_for_backend(self.raw_backend, &item.node)
                    .map_err(ApiError::from_rpc_error)?;
                if vis {
                    visible_items.push(item);
                }
            }
            tree.items = visible_items;
            if !tree.tag_entries.is_empty() {
                let mut cache = HashMap::new();
                let tag_req = StoreRead::NodeTagEntries {
                    id: None,
                    tag: None,
                    before_ts: None,
                    before_id: None,
                    limit: None,
                };
                match self
                    .policy
                    .filter_read_result(
                        self.raw_backend,
                        &tag_req,
                        StoreReadResult::NodeTagEntries(tree.tag_entries),
                        &mut cache,
                    )
                    .map_err(ApiError::from_rpc_error)?
                {
                    StoreReadResult::NodeTagEntries(entries) => tree.tag_entries = entries,
                    _ => return Err(ApiError::internal()),
                }
            }
        }
        check_scoped_store_live(self.scoped)?;
        Ok(tree)
    }

    pub(crate) fn execute_tagged_page(
        &self,
        req: &TaggedPageQuery,
    ) -> Result<TaggedPageResult, ApiError> {
        check_scoped_store_live(self.scoped)?;
        if matches!(self.policy, SessionReadPolicy::DenyAll) {
            return Err(ApiError::forbidden());
        }
        let want = req.limit.unwrap_or(100).clamp(1, 500);
        let mut cur_ts = req.before_ts;
        let mut cur_id = req.before_id.clone();
        let mut visible = Vec::with_capacity(want + 1);
        let mut cache = HashMap::new();
        let mut backend_exhausted = false;
        let tag_req = StoreRead::NodeTagEntries {
            id: None,
            tag: None,
            before_ts: None,
            before_id: None,
            limit: None,
        };
        let edge_req = StoreRead::Edges {
            src: None,
            dst: None,
            kind: None,
        };

        while visible.len() <= want {
            let batch_lim = (want + 1 - visible.len()).clamp(32, 500);
            let batch_req = TaggedPageQuery {
                before_ts: cur_ts,
                before_id: cur_id.clone(),
                limit: Some(batch_lim),
                ..req.clone()
            };
            let raw_page = self
                .scoped
                .query_tagged_page(&batch_req)
                .map_err(|e| map_scoped_store_err(self.scoped, e))?;
            let raw_empty = raw_page.items.is_empty();
            let next_cursor = (
                raw_page
                    .next_before_ts
                    .or_else(|| raw_page.items.last().map(|it| it.created_at)),
                raw_page
                    .next_before_id
                    .clone()
                    .or_else(|| raw_page.items.last().map(|it| it.node.id.clone())),
            );

            for mut item in raw_page.items {
                if !matches!(self.policy, SessionReadPolicy::AllowAll) {
                    let vis = self
                        .policy
                        .is_node_visible_for_backend(self.raw_backend, &item.node)
                        .map_err(ApiError::from_rpc_error)?;
                    if !vis {
                        continue;
                    }
                    if !item.tag_entries.is_empty() {
                        match self
                            .policy
                            .filter_read_result(
                                self.raw_backend,
                                &tag_req,
                                StoreReadResult::NodeTagEntries(item.tag_entries),
                                &mut cache,
                            )
                            .map_err(ApiError::from_rpc_error)?
                        {
                            StoreReadResult::NodeTagEntries(entries) => item.tag_entries = entries,
                            _ => return Err(ApiError::internal()),
                        }
                    }
                    if !item.out_edges.is_empty() {
                        match self
                            .policy
                            .filter_read_result(
                                self.raw_backend,
                                &edge_req,
                                StoreReadResult::Edges(item.out_edges),
                                &mut cache,
                            )
                            .map_err(ApiError::from_rpc_error)?
                        {
                            StoreReadResult::Edges(edges) => item.out_edges = edges,
                            _ => return Err(ApiError::internal()),
                        }
                    }
                    if let Some(spec) = req
                        .incoming_summary
                        .as_ref()
                        .filter(|_| item.incoming_summary.is_some())
                    {
                        let tree = self.execute_incoming_tree(&IncomingTreeQuery {
                            root_id: item.node.id.clone(),
                            edge_kinds: spec.edge_kinds.clone(),
                            exclusion: spec.exclusion.clone(),
                            max_nodes: spec.max_descendants,
                            limit: Some(500),
                            ..Default::default()
                        })?;
                        item.incoming_summary = if tree.items.is_empty() {
                            None
                        } else {
                            let max_owners = spec.max_owners.min(16);
                            let mut owners = Vec::new();
                            for it in &tree.items {
                                if owners.len() >= max_owners {
                                    break;
                                }
                                if !owners.contains(&it.node.owner) {
                                    owners.push(it.node.owner.clone());
                                }
                            }
                            let last = tree.items.last();
                            Some(IncomingSummary {
                                count: tree.items.len(),
                                last_created_at: last.map(|it| it.edge.created_at),
                                last_id: last.map(|it| it.node.id.clone()),
                                owners,
                            })
                        };
                    }
                }
                visible.push(item);
                if visible.len() > want {
                    break;
                }
            }

            if raw_page.exhausted || raw_empty {
                backend_exhausted = true;
                break;
            }
            if visible.len() > want {
                break;
            }
            if next_cursor.0.is_none()
                || next_cursor.1.is_none()
                || (next_cursor.0 == cur_ts && next_cursor.1 == cur_id)
            {
                backend_exhausted = true;
                break;
            }
            cur_ts = next_cursor.0;
            cur_id = next_cursor.1;
        }

        let has_more = visible.len() > want;
        if has_more {
            visible.truncate(want);
        }
        let exhausted = !has_more && backend_exhausted;
        let (next_before_ts, next_before_id) = if exhausted {
            (None, None)
        } else {
            visible
                .last()
                .map(|it| (Some(it.created_at), Some(it.node.id.clone())))
                .unwrap_or((None, None))
        };
        check_scoped_store_live(self.scoped)?;
        Ok(TaggedPageResult {
            items: visible,
            exhausted,
            next_before_ts,
            next_before_id,
        })
    }
}

/// Request body for `POST /api/v1/scopes`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateScopeRequest {
    pub scope_id: String,
    /// Optional canonical `human:<id>` owner (defaults to the authenticated
    /// human owner principal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

/// Response body for `POST /api/v1/scopes`, `GET /api/v1/scopes/{scope_id}`,
/// and `POST /api/v1/scopes/{scope_id}/epoch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeDescriptorResponse {
    pub ok: bool,
    pub scope: ScopeDescriptor,
}

/// Request body for `POST /api/v1/scope-tokens` (owner-only root mint).
///
/// Epochs are intentionally omitted (`deny_unknown_fields`) and always read
/// from live Store descriptors via [`Store::mint_scope_token`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MintScopeTokenRequest {
    pub actor: String,
    #[serde(default)]
    pub read_scopes: BTreeSet<String>,
    #[serde(default)]
    pub write_scopes: BTreeSet<String>,
    pub expires_at_ms: i64,
}

/// Request body for `POST /api/v1/scope-tokens/attenuate`.
///
/// Epochs are intentionally omitted (`deny_unknown_fields`) so callers cannot
/// pre-mint future-epoch tokens; child minting always routes through
/// [`Store::mint_scope_token`] against live Store epochs.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttenuateScopeTokenRequest {
    /// Required for unscoped owner callers. Optional for scope-bound callers;
    /// when supplied, must match the request's bound `ScopeToken`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_token: Option<String>,
    pub actor: String,
    #[serde(default)]
    pub read_scopes: BTreeSet<String>,
    #[serde(default)]
    pub write_scopes: BTreeSet<String>,
    pub expires_at_ms: i64,
}

impl fmt::Debug for AttenuateScopeTokenRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AttenuateScopeTokenRequest")
            .field(
                "parent_token",
                &self.parent_token.as_ref().map(|_| REDACTED_SCOPE_TOKEN),
            )
            .field("actor", &self.actor)
            .field("read_scopes", &self.read_scopes)
            .field("write_scopes", &self.write_scopes)
            .field("expires_at_ms", &self.expires_at_ms)
            .finish()
    }
}

/// Response body for `POST /api/v1/scope-tokens` and
/// `POST /api/v1/scope-tokens/attenuate`. Never includes the signing secret.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeTokenResponse {
    pub ok: bool,
    pub token: String,
    pub token_type: String,
    pub store_uid: String,
    pub token_id: String,
    pub actor: String,
    pub read_scopes: BTreeSet<String>,
    pub write_scopes: BTreeSet<String>,
    pub epochs: BTreeMap<String, u64>,
    pub expires_at_ms: i64,
}

impl fmt::Debug for ScopeTokenResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopeTokenResponse")
            .field("ok", &self.ok)
            .field("token", &REDACTED_SCOPE_TOKEN)
            .field("token_type", &self.token_type)
            .field("store_uid", &self.store_uid)
            .field("token_id", &self.token_id)
            .field("actor", &self.actor)
            .field("read_scopes", &self.read_scopes)
            .field("write_scopes", &self.write_scopes)
            .field("epochs", &self.epochs)
            .field("expires_at_ms", &self.expires_at_ms)
            .finish()
    }
}

impl ScopeTokenResponse {
    fn from_token(token: &ScopeToken) -> Self {
        Self {
            ok: true,
            token: token.as_str().to_string(),
            token_type: SCOPE_TOKEN_TYPE.to_string(),
            store_uid: token.store_uid().to_string(),
            token_id: token.token_id().to_string(),
            actor: token.actor().to_string(),
            read_scopes: token.read_scopes().clone(),
            write_scopes: token.write_scopes().clone(),
            epochs: token.epochs().clone(),
            expires_at_ms: token.expires_at_ms(),
        }
    }
}

fn require_unscoped_owner_header(auth: &AuthContext) -> Result<String, ApiError> {
    auth.require_unscoped()?;
    auth.require_owner()?;
    if auth.identity.token_mode == Some(TokenAccessMode::Ro)
        || matches!(
            auth.identity.device_scope,
            Some(DeviceScope::ReadOnly | DeviceScope::Peer)
        )
    {
        return Err(ApiError::forbidden_reason(
            "read-only or peer-scoped credentials cannot manage scopes",
        ));
    }
    Ok(auth.identity.principal.as_str().to_string())
}

fn require_active_store_owner(
    backend: &dyn StoreBackend,
    caller_id: &str,
    caller_is_owner_scope: bool,
) -> Result<(), ApiError> {
    let (role, _) = require_active_owner_or_admin(
        backend,
        caller_id,
        caller_is_owner_scope,
        "owner role required",
        Some("owner scope required"),
    )?;
    if role != "owner" {
        return Err(ApiError::forbidden_reason("owner role required"));
    }
    Ok(())
}

fn nearest_scope_descriptor(
    store: &Store,
    scope_id: &str,
) -> Result<Option<ScopeDescriptor>, ApiError> {
    let mut cur = scope_id;
    loop {
        if let Some(desc) = store.get_scope(cur).map_err(ApiError::from_scope_error)? {
            return Ok(Some(desc));
        }
        let Some((parent, _)) = cur.rsplit_once('/') else {
            return Ok(None);
        };
        cur = parent;
    }
}

fn require_scope_owner_for_id(
    store: &Store,
    caller_id: &str,
    scope_id: &str,
) -> Result<(), ApiError> {
    if let Some(desc) = nearest_scope_descriptor(store, scope_id)? {
        if desc.owner != caller_id {
            return Err(ApiError::forbidden_reason("scope owner required"));
        }
    }
    Ok(())
}

/// Ensures a scope-bound (`!via_owner`) self-attenuation cannot narrow into a
/// strict `/`-child write scope whose nearest existing descriptor belongs to a
/// different owner than the covering parent write scope (or when the covering
/// parent write scope has no owning descriptor at all).
fn require_attenuated_write_scope_owner(
    store: &Store,
    parent_tok: &ScopeToken,
    write_scope: &str,
) -> Result<(), ApiError> {
    if parent_tok.write_scopes().contains(write_scope) {
        return Ok(());
    }
    let Some(covering) = parent_tok
        .write_scopes()
        .iter()
        .filter(|p| is_strict_child_scope(p, write_scope))
        .max_by_key(|p| p.len())
    else {
        return Err(ApiError::from_scope_error(
            ScopeError::AttenuationViolation(
                "child write_scope is not covered by parent write_scopes".to_string(),
            ),
        ));
    };
    let mut cur = write_scope;
    let mut child_desc = None;
    while is_strict_child_scope(covering, cur) {
        if let Some(desc) = store.get_scope(cur).map_err(ApiError::from_scope_error)? {
            child_desc = Some(desc);
            break;
        }
        let Some((parent, _)) = cur.rsplit_once('/') else {
            break;
        };
        cur = parent;
    }
    if let Some(child) = child_desc {
        let Some(parent_desc) = nearest_scope_descriptor(store, covering)? else {
            return Err(ApiError::forbidden_reason("scope owner required"));
        };
        if child.owner != parent_desc.owner {
            return Err(ApiError::forbidden_reason("scope owner required"));
        }
    }
    Ok(())
}

fn validate_mint_inputs(
    actor_raw: &str,
    read_scopes: &BTreeSet<String>,
    write_scopes: &BTreeSet<String>,
    expires_at_ms: i64,
    now_ms: i64,
    multi_user: bool,
) -> Result<Principal, ApiError> {
    let actor = Principal::parse(actor_raw).map_err(ApiError::bad_request)?;
    if multi_user {
        validate_multi_user_principal("actor", actor.as_str()).map_err(ApiError::bad_request)?;
    }
    if read_scopes.len().saturating_add(write_scopes.len()) > MAX_SCOPE_TOKEN_SCOPES {
        return Err(ApiError::bad_request(format!(
            "combined read_scopes and write_scopes exceed maximum {MAX_SCOPE_TOKEN_SCOPES}"
        )));
    }
    for scope in read_scopes.iter().chain(write_scopes.iter()) {
        validate_scope_id(scope).map_err(ApiError::from_scope_error)?;
    }
    if expires_at_ms <= now_ms {
        return Err(ApiError::bad_request("expires_at_ms must be in the future"));
    }
    if expires_at_ms.saturating_sub(now_ms) > MAX_SCOPE_TOKEN_TTL_MS {
        return Err(ApiError::bad_request(format!(
            "expires_at_ms exceeds maximum TTL of {MAX_SCOPE_TOKEN_TTL_MS} ms"
        )));
    }
    Ok(actor)
}

fn is_effective_multi_user(
    backend: &dyn StoreBackend,
    server_multi_user: bool,
) -> Result<bool, ApiError> {
    if server_multi_user {
        return Ok(true);
    }
    let has_members = store_members_is_populated(backend).map_err(|_| ApiError::internal())?;
    Ok(has_members || is_multi_user_store_meta(backend)?)
}

fn check_owner_agent_namespace(owner_id: &str, actor: &Principal) -> Result<(), ApiError> {
    if actor.is_agent()
        && owned_agent_namespace_owner(actor.as_str())
            .as_deref()
            .is_some_and(|ns| ns != owner_id)
    {
        return Err(ApiError::forbidden_reason(
            "cannot mint scope token for another owner's agent namespace",
        ));
    }
    Ok(())
}

/// `POST /api/v1/scopes` — owner-only creation of a `policy:scope:<scope_id>`
/// [`ScopeDescriptor`] starting at `epoch = 1`.
pub(crate) async fn handle_create_scope(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    payload: Result<Json<CreateScopeRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let caller_id = require_unscoped_owner_header(&auth)?;
    auth.require_write(state.config.read_only)?;
    let req = extract_json(payload)?;
    let scope_id = validate_scope_id(&req.scope_id)
        .map_err(ApiError::from_scope_error)?
        .to_string();
    let owner = match req.owner {
        Some(raw) => match Principal::parse(&raw).map_err(ApiError::bad_request)? {
            Principal::Human(h) => h,
            Principal::Agent(_) => {
                return Err(ApiError::bad_request(
                    "scope owner must be a canonical human:<id> principal",
                ));
            }
        },
        None => caller_id.clone(),
    };
    let store = state.store.clone();
    let is_owner_scope = auth.identity.scope.is_owner();
    let server_mu = state.server_auth.is_multi_user();
    let desc = run_blocking(move || {
        let backend = store.backend().as_ref();
        require_active_store_owner(backend, &caller_id, is_owner_scope)?;
        if is_effective_multi_user(backend, server_mu)? {
            validate_multi_user_principal("owner", &owner).map_err(ApiError::bad_request)?;
        }
        if store
            .get_scope(&scope_id)
            .map_err(ApiError::from_scope_error)?
            .is_some()
        {
            return Err(ApiError::conflict("scope already exists"));
        }
        require_scope_owner_for_id(&store, &caller_id, &scope_id)?;
        store
            .create_scope(&Caller::raw(caller_id), &scope_id, &owner)
            .map_err(ApiError::from_commit_error)
    })
    .await?;

    state.sse_hub.notify_scope_epoch_change();
    let meta = state
        .sse_hub
        .catchup(&state.store, state.server_auth.read_authorizer())
        .await?;
    let mut resp = json_no_store(
        StatusCode::CREATED,
        ScopeDescriptorResponse {
            ok: true,
            scope: desc,
        },
    );
    stamp_sync_headers(&mut resp, &meta);
    Ok(resp)
}

/// `GET /api/v1/scopes/{scope_id}` — owner-only read of a [`ScopeDescriptor`].
/// Hierarchical `/`-delimited scope IDs are passed percent-encoded (`%2F`).
pub(crate) async fn handle_get_scope(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(raw_scope_id): Path<String>,
) -> Result<Response, ApiError> {
    let caller_id = require_unscoped_owner_header(&auth)?;
    let scope_id = validate_scope_id(&raw_scope_id)
        .map_err(ApiError::from_scope_error)?
        .to_string();
    let store = state.store.clone();
    let is_owner_scope = auth.identity.scope.is_owner();
    let (desc, meta) = run_blocking(move || {
        require_active_store_owner(store.backend().as_ref(), &caller_id, is_owner_scope)?;
        let Some(desc) = store
            .get_scope(&scope_id)
            .map_err(ApiError::from_scope_error)?
        else {
            return Err(ApiError::not_found("scope not found"));
        };
        if desc.owner != caller_id {
            return Err(ApiError::forbidden_reason("scope owner required"));
        }
        let meta = store.sync_meta().map_err(|_| ApiError::internal())?;
        Ok((desc, meta))
    })
    .await?;
    let mut resp = json_no_store(
        StatusCode::OK,
        ScopeDescriptorResponse {
            ok: true,
            scope: desc,
        },
    );
    stamp_sync_headers(&mut resp, &meta);
    Ok(resp)
}

/// `POST /api/v1/scopes/{scope_id}/epoch` — owner-only monotonic `epoch` bump,
/// immediately revoking all prior-epoch [`ScopeToken`]s and waking open SSE
/// streams to tear down.
pub(crate) async fn handle_bump_scope_epoch(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(raw_scope_id): Path<String>,
) -> Result<Response, ApiError> {
    let caller_id = require_unscoped_owner_header(&auth)?;
    auth.require_write(state.config.read_only)?;
    let scope_id = validate_scope_id(&raw_scope_id)
        .map_err(ApiError::from_scope_error)?
        .to_string();
    let store = state.store.clone();
    let is_owner_scope = auth.identity.scope.is_owner();
    let desc = run_blocking(move || {
        require_active_store_owner(store.backend().as_ref(), &caller_id, is_owner_scope)?;
        let Some(cur) = store
            .get_scope(&scope_id)
            .map_err(ApiError::from_scope_error)?
        else {
            return Err(ApiError::not_found("scope not found"));
        };
        if cur.owner != caller_id {
            return Err(ApiError::forbidden_reason("scope owner required"));
        }
        store
            .bump_scope_epoch(&Caller::raw(caller_id), &scope_id)
            .map_err(ApiError::from_commit_error)
    })
    .await?;

    state.sse_hub.notify_scope_epoch_change();
    let meta = state
        .sse_hub
        .catchup(&state.store, state.server_auth.read_authorizer())
        .await?;
    let mut resp = json_no_store(
        StatusCode::OK,
        ScopeDescriptorResponse {
            ok: true,
            scope: desc,
        },
    );
    stamp_sync_headers(&mut resp, &meta);
    Ok(resp)
}

/// `POST /api/v1/scope-tokens` — owner-only mint of a root HMAC-signed
/// [`ScopeToken`] pinned to live per-scope epochs via
/// [`Store::mint_scope_token`].
pub(crate) async fn handle_mint_scope_token(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    payload: Result<Json<MintScopeTokenRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let caller_id = require_unscoped_owner_header(&auth)?;
    let req = extract_json(payload)?;
    let store = state.store.clone();
    let secret = Arc::clone(&state.scope_token_secret);
    let is_owner_scope = auth.identity.scope.is_owner();
    let server_mu = state.server_auth.is_multi_user();
    let token = run_blocking(move || {
        let backend = store.backend().as_ref();
        require_active_store_owner(backend, &caller_id, is_owner_scope)?;
        let mu = is_effective_multi_user(backend, server_mu)?;
        let actor = validate_mint_inputs(
            &req.actor,
            &req.read_scopes,
            &req.write_scopes,
            req.expires_at_ms,
            backend.now_ms(),
            mu,
        )?;
        if actor.is_human() && actor.as_str() != caller_id {
            return Err(ApiError::forbidden_reason(
                "cannot mint scope token for another human principal",
            ));
        }
        if mu {
            check_owner_agent_namespace(&caller_id, &actor)?;
        }
        for scope in req.read_scopes.iter().chain(req.write_scopes.iter()) {
            require_scope_owner_for_id(&store, &caller_id, scope)?;
        }
        store
            .mint_scope_token(
                &secret,
                actor.as_str(),
                req.read_scopes,
                req.write_scopes,
                req.expires_at_ms,
            )
            .map_err(ApiError::from_scope_error)
    })
    .await?;

    Ok(json_no_store(
        StatusCode::OK,
        ScopeTokenResponse::from_token(&token),
    ))
}

/// `POST /api/v1/scope-tokens/attenuate` — mints a strictly attenuated child
/// [`ScopeToken`] via [`Store::mint_scope_token`] on a parent-bound [`Store`],
/// capping all child epochs to live Store epochs.
///
/// Callable either by an unscoped active human owner supplying `parent_token`,
/// or by a scope-bound caller self-attenuating its own verified request token
/// (`actor == parent.actor`).
pub(crate) async fn handle_attenuate_scope_token(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    payload: Result<Json<AttenuateScopeTokenRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let bound_store = auth.scoped_store.clone();
    let caller_id = if bound_store.is_some() {
        auth.identity.principal.as_str().to_string()
    } else {
        require_unscoped_owner_header(&auth)?
    };
    let req = extract_json(payload)?;
    let parent_raw = req
        .parent_token
        .map(|s| Zeroizing::new(s.trim().to_string()));
    if let Some(ref raw) = parent_raw {
        if raw.is_empty() {
            return Err(ApiError::unauthorized("malformed scope token"));
        }
    }
    let store = state.store.clone();
    let secret = Arc::clone(&state.scope_token_secret);
    let is_owner_scope = auth.identity.scope.is_owner();
    let caller_can_write = auth.identity.scope.can_write()
        && auth.identity.token_mode != Some(TokenAccessMode::Ro)
        && auth.identity.device_scope != Some(DeviceScope::ReadOnly);
    let caller_expires_at_ms = auth.identity.expires_at_ms;
    let server_mu = state.server_auth.is_multi_user();

    let child = run_blocking(move || {
        let backend = store.backend().as_ref();
        let mu = is_effective_multi_user(backend, server_mu)?;
        let (parent_store, via_owner) = match bound_store {
            Some(scoped) => {
                let Some(bound_tok) = scoped.scope_token() else {
                    return Err(ApiError::internal());
                };
                if let Some(ref raw) = parent_raw {
                    if !ct_eq(raw.as_bytes(), bound_tok.as_str().as_bytes()) {
                        return Err(ApiError::forbidden_reason("conflicting parent scope token"));
                    }
                }
                check_scoped_store_live(&scoped)?;
                (scoped, false)
            }
            None => {
                require_active_store_owner(backend, &caller_id, is_owner_scope)?;
                let Some(raw) = parent_raw else {
                    return Err(ApiError::bad_request(
                        "parent_token is required for unscoped attenuation",
                    ));
                };
                let bound = store
                    .clone()
                    .with_signed_scope_token(&secret, raw.as_str())
                    .map_err(ApiError::from_scope_token_auth_error)?;
                (bound, true)
            }
        };

        let Some(parent_tok) = parent_store.scope_token().cloned() else {
            return Err(ApiError::internal());
        };
        if req.expires_at_ms > parent_tok.expires_at_ms() {
            return Err(ApiError::from_scope_error(
                ScopeError::AttenuationViolation("child expires_at_ms exceeds parent".to_string()),
            ));
        }
        let actor = validate_mint_inputs(
            &req.actor,
            &req.read_scopes,
            &req.write_scopes,
            req.expires_at_ms,
            backend.now_ms(),
            mu,
        )?;
        if via_owner {
            if actor.is_human() && actor.as_str() != caller_id {
                return Err(ApiError::forbidden_reason(
                    "cannot mint scope token for another human principal",
                ));
            }
            if mu {
                check_owner_agent_namespace(&caller_id, &actor)?;
            }
            for scope in req.read_scopes.iter().chain(req.write_scopes.iter()) {
                require_scope_owner_for_id(&store, &caller_id, scope)?;
            }
        } else {
            if actor.as_str() != parent_tok.actor() {
                return Err(ApiError::forbidden_reason(
                    "scope-bound callers may only attenuate tokens for their own actor",
                ));
            }
            if !caller_can_write && !req.write_scopes.is_empty() {
                return Err(ApiError::forbidden_reason(
                    "read-only credential cannot mint writable scope token",
                ));
            }
            if caller_expires_at_ms.is_some_and(|exp| req.expires_at_ms > exp) {
                return Err(ApiError::from_scope_error(
                    ScopeError::AttenuationViolation(
                        "child expires_at_ms exceeds caller credential expiry".to_string(),
                    ),
                ));
            }
            for scope in &req.write_scopes {
                require_attenuated_write_scope_owner(&store, &parent_tok, scope)?;
            }
        }

        let child = parent_store
            .mint_scope_token(
                &secret,
                actor.as_str(),
                req.read_scopes,
                req.write_scopes,
                req.expires_at_ms,
            )
            .map_err(ApiError::from_scope_error)?;

        // Close the TOCTOU window where a scope epoch advances between the
        // initial parent liveness check and reading live epochs for the child.
        verify_scope_token_live(backend, &parent_tok)
            .map_err(ApiError::from_scope_token_auth_error)?;
        for (scope, &parent_ep) in parent_tok.epochs() {
            if let Some(child_ep) = child.epoch_for(scope) {
                if child_ep != parent_ep {
                    return Err(ApiError::from_scope_error(ScopeError::EpochRevoked {
                        scope_id: scope.clone(),
                        token_epoch: parent_ep,
                        current_epoch: child_ep,
                    }));
                }
            }
        }
        if via_owner {
            for scope in child
                .read_scopes()
                .iter()
                .chain(child.write_scopes().iter())
            {
                require_scope_owner_for_id(&store, &caller_id, scope)?;
            }
        } else {
            for scope in child.write_scopes() {
                require_attenuated_write_scope_owner(&store, &parent_tok, scope)?;
            }
        }
        verify_scope_token_live(backend, &child).map_err(ApiError::from_scope_token_auth_error)?;
        Ok(child)
    })
    .await?;

    Ok(json_no_store(
        StatusCode::OK,
        ScopeTokenResponse::from_token(&child),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_scope_tokens_scrubs_tokens_without_mangling_words_or_bare_prefix() {
        assert_eq!(
            redact_scope_tokens_in_text("bad token st1.abc_DEF-123.deadbeef in request"),
            "bad token st1.[REDACTED] in request"
        );
        assert_eq!(
            redact_scope_tokens_in_text("expected 'st1.' prefix"),
            "expected 'st1.' prefix"
        );
        assert_eq!(
            redact_scope_tokens_in_text("host1.example.com and test1.rs and my-st1.txt"),
            "host1.example.com and test1.rs and my-st1.txt"
        );
        assert_eq!(
            redact_scope_tokens_in_text("already st1.[REDACTED]"),
            "already st1.[REDACTED]"
        );
        assert_eq!(
            redact_scope_tokens_in_text("st1.one.aa,st1.two.bb"),
            "st1.[REDACTED],st1.[REDACTED]"
        );
    }

    #[test]
    fn scope_bound_route_allowlist_fails_closed() {
        assert!(is_scope_bound_route_allowed(
            &Method::GET,
            "/api/auth/status"
        ));
        assert!(is_scope_bound_route_allowed(&Method::POST, "/api/v1/read"));
        assert!(is_scope_bound_route_allowed(&Method::POST, "/api/v1/query"));
        assert!(is_scope_bound_route_allowed(
            &Method::POST,
            "/api/v1/commit"
        ));
        assert!(is_scope_bound_route_allowed(
            &Method::POST,
            "/api/v1/table_revs"
        ));
        assert!(is_scope_bound_route_allowed(
            &Method::POST,
            "/api/v1/tables/ensure"
        ));
        assert!(is_scope_bound_route_allowed(&Method::GET, "/api/v1/events"));
        assert!(is_scope_bound_route_allowed(
            &Method::GET,
            "/api/v1/ops/op-123"
        ));
        assert!(is_scope_bound_route_allowed(
            &Method::POST,
            "/api/v1/scope-tokens/attenuate"
        ));

        for (method, path) in [
            (Method::POST, "/api/v1/scopes"),
            (Method::GET, "/api/v1/scopes/proj-a"),
            (Method::POST, "/api/v1/scopes/proj-a/epoch"),
            (Method::POST, "/api/v1/scope-tokens"),
            (Method::POST, "/api/v1/tokens"),
            (Method::POST, "/api/v1/tokens/child"),
            (Method::POST, "/api/v1/auth/exchange"),
            (Method::POST, "/api/auth/session"),
            (Method::POST, "/api/auth/pair/start"),
            (Method::POST, "/api/v1/invites"),
            (Method::POST, "/api/v1/admin/export"),
            (Method::GET, "/api/v1/audit/export"),
            (Method::POST, "/api/v1/admin/prune-events"),
            (Method::POST, "/api/v1/scratch"),
            (Method::POST, "/api/v1/blobs"),
            (Method::GET, "/api/v1/blobs/deadbeef"),
            (Method::POST, "/api/v1/ops/reserve"),
            (Method::GET, "/api/v1/ops/"),
            (Method::GET, "/api/v1/ops/a/b"),
            (Method::GET, "/api/v1/traces"),
            (Method::GET, "/api/v1/relay/clients"),
            (Method::GET, "/api/push/delta"),
        ] {
            assert!(
                !is_scope_bound_route_allowed(&method, path),
                "expected {method} {path} to be blocked for scope-bound requests"
            );
        }
    }

    #[test]
    fn token_dto_debug_redacts_raw_tokens() {
        let req = AttenuateScopeTokenRequest {
            parent_token: Some("st1.secretpayload.secretmac".into()),
            actor: "agent:sub".into(),
            read_scopes: BTreeSet::new(),
            write_scopes: BTreeSet::new(),
            expires_at_ms: 100,
        };
        let dbg = format!("{req:?}");
        assert!(!dbg.contains("secretpayload"));
        assert!(dbg.contains(REDACTED_SCOPE_TOKEN));

        let resp = ScopeTokenResponse {
            ok: true,
            token: "st1.childpayload.childmac".into(),
            token_type: SCOPE_TOKEN_TYPE.into(),
            store_uid: "uid".into(),
            token_id: "tid".into(),
            actor: "agent:sub".into(),
            read_scopes: BTreeSet::new(),
            write_scopes: BTreeSet::new(),
            epochs: BTreeMap::new(),
            expires_at_ms: 100,
        };
        let rdbg = format!("{resp:?}");
        assert!(!rdbg.contains("childpayload"));
        assert!(rdbg.contains(REDACTED_SCOPE_TOKEN));
    }

    #[test]
    fn require_unscoped_owner_header_rejects_restricted_credentials() {
        use crate::auth::{AuthTransport, AuthenticatedIdentity};
        use impromptu_store::{StoreServerAuth, StoreSessionAuth};

        let mk = |ds: Option<DeviceScope>, mode: Option<TokenAccessMode>| {
            let mut identity = AuthenticatedIdentity::new(
                Principal::parse("human:owner1").expect("principal"),
                AuthScope::Owner,
                AuthTransport::Bearer,
            );
            identity.device_scope = ds;
            identity.token_mode = mode;
            let session =
                StoreSessionAuth::for_principal(StoreServerAuth::default(), "human:owner1")
                    .expect("session");
            AuthContext {
                identity,
                session,
                scoped_store: None,
            }
        };

        for (ds, mode) in [
            (Some(DeviceScope::Peer), None),
            (Some(DeviceScope::ReadOnly), None),
            (None, Some(TokenAccessMode::Ro)),
        ] {
            let err = require_unscoped_owner_header(&mk(ds, mode)).expect_err("must reject");
            assert_eq!(err.status, StatusCode::FORBIDDEN, "ds={ds:?} mode={mode:?}");
        }
        for ds in [None, Some(DeviceScope::Full), Some(DeviceScope::Owner)] {
            assert_eq!(
                require_unscoped_owner_header(&mk(ds, None)).expect("allowed"),
                "human:owner1"
            );
        }
    }
}
