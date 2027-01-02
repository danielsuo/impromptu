//! Core Store wire types, tag-native [`Node`], typed [`Handle`]s, CAS commit protocol,
//! and [`StoreBackend`] trait (canonically re-exported from [`impromptu_core::state`]),
//! plus Store-local wake-token HMAC signing, CSPRNG UID generation, and `store_members` auth.

pub use crate::orm::{
    validate_non_empty_edge_kind, validate_sql_ident, ColSpec, DeletedRowRef, EdgeKind, IndexSpec,
    NodeKind, RowData, SqlVal, StoreRecord, TableQuery, TableRowResult, TableSchema, TableSpec,
    TypedEdge, TypedNode,
};
pub use crate::pubsub::{StoreNotification, StoreSubscription};
pub use impromptu_core::pkg::runtime::opt_trimmed;
pub(crate) use impromptu_core::state::backend::events_page_result_from_raw;
pub(crate) use impromptu_core::state::extend_unique;
#[cfg(feature = "sqlite")]
pub(crate) use impromptu_core::state::wire::normalize_edge_kinds;
#[cfg(feature = "sqlite")]
pub(crate) use impromptu_core::state::{is_before_page_cursor, validate_page_cursor};
pub use impromptu_core::state::{
    advance_events_page_cursor, apply_json_merge_patch, build_event, build_event_with_op_id,
    build_node, canonical_agent_principal, canonical_caller_principal, canonical_human_principal,
    cas_conflict, compute_commit_request_hash, decode_commit_outcome, decode_scope_segment,
    default_active_nodes_page, default_query_events_page, default_query_incoming_tree,
    default_query_tagged_page, edge_event_payload,
    encode_bounded_commit_outcome, encode_bounded_op_outcome, encode_scope_segment, epoch_now_ms,
    has_create_if_absent_node_pre, id_event_payload, is_actor_principal, is_agent_principal,
    is_human_principal, is_store_principal, is_valid_store_uid, mutated_tables_from_result,
    next_node_id, node_deleted_payload, node_put_event_payload, node_tags_delta_payload,
    normalize_filter_tags, normalize_fingerprint, normalize_tag, normalize_tags,
    op_lease_expires_at, opt_trimmed_str, parse_self_read_marker_pk, parse_table_rev_meta,
    resolve_op_status, resolve_put_node_owner, self_pk_op_matches_caller, sha256_hex_json,
    stamp_ops_for_caller, table_event_payload, table_event_target, table_rev_meta_key,
    tags_match_query, validate_boot_id, validate_caller_principal, validate_canonical_principal,
    validate_client_op_id,
    validate_commit_inputs, validate_droppable_table, validate_edge_kind, validate_id,
    validate_commit_actors, validate_lease_fence_args,
    validate_non_empty, validate_noncore_table, validate_put_edge_kind, validate_request_hash,
    validate_sibling_filename, validate_snapshot_reads, validate_store_relative_path,
    validate_table_revs_request, verify_lease_fence, BlobLocator, BlobRef, Caller,
    CommitAuthResolveFn, CommitAuthResolver, CommitCallerAuth, CommitError, CommitMeta, CommitOp,
    CommitPrivilege, CommitProvenance, CommitResult, Edge, EventFilter, EventQuery,
    EventsPageQuery, EventsPageResult, Handle, IncomingSummary, IncomingSummarySpec,
    IncomingTreeItem, IncomingTreeQuery, IncomingTreeResult, Lease, Node, NodeOrderBy, NodePutReq,
    NodeQuery, NodeTagEntry, OpCompletion, OpDedupeLimits, OpReserveResult, OpStatusKind,
    OpStatusRecord, OutEdgeTargetFilter, Precondition, StoreBackend, StoreEvent, StoreEventKind,
    StoreFileAction, StoreFileResult, StoreRead, StoreReadResult, StoreSnapshot, StoreSyncMeta,
    TagCount, TagExclusion, TaggedPageItem, TaggedPageQuery, TaggedPageResult, WakeTokenClaims,
    AFTER_LOOP_LEASE_KEY, DEFAULT_AGENT_PRINCIPAL, DEFAULT_HUMAN_ID, DEFAULT_HUMAN_PRINCIPAL,
    DEFAULT_STORE_POLL_MS, LEASE_NODE_TAG, MAX_CLIENT_OP_ID_LEN, MAX_EVENT_QUERY_CLAUSES,
    MAX_EVENT_QUERY_KINDS, MAX_EVENT_QUERY_TARGETS, MAX_NODE_PUT_INLINE_BODY_BYTES,
    MAX_SIBLING_STORES, MAX_SNAPSHOT_READS, MAX_STORE_FILE_ACTION_BYTES, MAX_TAG_LEN,
    MAX_WAKE_TOKEN_TTL_MS, OMITTED_ACTOR, OP_DEDUPE_LEASE_TTL_MS, OP_DEDUPE_MAX_OUTCOME_BYTES,
    OP_DEDUPE_MAX_ROWS, OP_DEDUPE_PRUNE_BATCH, OP_DEDUPE_TTL_MS, STORE_LEASE_PREFIX,
    STORE_META_TABLE_REV_PREFIX, STORE_PRINCIPAL,
};
#[cfg(test)]
use serde_json::json;
use serde_json::Value;

pub use impromptu_core::state::ClockFn;

const WAKE_TOKEN_DOMAIN: &[u8] = b"wake-token-v1:";

/// Mints a server-signed HMAC-SHA256 wake token binding `agent_principal` to an initiating
/// human principal, provenance tier, trigger `event_seq`, and expiry timestamp.
pub fn mint_wake_token(
    secret: &[u8; 32],
    scope: Option<&str>,
    claims: &WakeTokenClaims,
) -> Result<String, String> {
    use base64::Engine;
    let pfx = crate::policy::PERMISSION_DENIED_PREFIX;
    let ap = claims.agent_principal.trim();
    let ip = claims.initiating_principal.trim();
    if !is_agent_principal(ap) {
        return Err(format!("{pfx}wake token requires canonical agent principal, got '{ap}'"));
    }
    if !is_human_principal(ip) {
        return Err(format!("{pfx}wake token requires canonical human initiator, got '{ip}'"));
    }
    if claims.expires_at_ms <= 0 {
        return Err(format!("{pfx}wake token requires positive expires_at_ms"));
    }
    let norm = WakeTokenClaims {
        agent_principal: ap.to_string(),
        initiating_principal: ip.to_string(),
        provenance: claims.provenance,
        event_seq: claims.event_seq,
        expires_at_ms: claims.expires_at_ms,
    };
    let raw = serde_json::to_vec(&norm).map_err(|e| format!("encode wake token: {e}"))?;
    let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
    let sc = crate::policy::normalize_auth_scope(scope);
    let mac = crate::policy::hmac_sha256(secret, &[WAKE_TOKEN_DOMAIN, sc.as_bytes(), &[0u8], body.as_bytes()]);
    Ok(format!("wt1.{body}.{}", hex::encode(mac)))
}

/// Verifies a server-minted wake token in constant time for `agent_principal` at `now_ms`.
pub fn verify_wake_token(
    secret: &[u8; 32],
    scope: Option<&str>,
    agent_principal: &str,
    token: &str,
    now_ms: i64,
) -> Result<WakeTokenClaims, String> {
    use base64::Engine;
    let pfx = crate::policy::PERMISSION_DENIED_PREFIX;
    let ap = agent_principal.trim();
    let Some(rest) = token.trim().strip_prefix("wt1.") else {
        return Err(format!("{pfx}malformed wake token"));
    };
    let Some((body, hex_mac)) = rest.split_once('.') else {
        return Err(format!("{pfx}malformed wake token"));
    };
    let Some(got) = crate::policy::decode_hex_32(hex_mac) else {
        return Err(format!("{pfx}malformed wake token MAC"));
    };
    let sc = crate::policy::normalize_auth_scope(scope);
    let expected = crate::policy::hmac_sha256(secret, &[WAKE_TOKEN_DOMAIN, sc.as_bytes(), &[0u8], body.as_bytes()]);
    if !crate::policy::ct_eq_32(&got, &expected) {
        return Err(format!("{pfx}invalid wake token signature"));
    }
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(body)
        .map_err(|_| format!("{pfx}malformed wake token payload"))?;
    let claims: WakeTokenClaims =
        serde_json::from_slice(&raw).map_err(|_| format!("{pfx}invalid wake token claims"))?;
    if !is_agent_principal(&claims.agent_principal) || claims.agent_principal != ap {
        return Err(format!("{pfx}wake token principal mismatch for '{ap}'"));
    }
    if !is_human_principal(&claims.initiating_principal) {
        return Err(format!("{pfx}wake token initiator must be canonical human principal"));
    }
    if claims.expires_at_ms <= now_ms {
        return Err(format!("{pfx}wake token expired"));
    }
    if claims.expires_at_ms.saturating_sub(now_ms) > MAX_WAKE_TOKEN_TTL_MS {
        return Err(format!("{pfx}wake token TTL exceeds {MAX_WAKE_TOKEN_TTL_MS}ms"));
    }
    Ok(claims)
}

/// Returns `true` when `role` is a valid non-privileged `store_members` role (`member` or `guest`),
/// evaluated independently of row status so suspended/revoked `owner` and `admin` roles stay
/// privileged and unknown roles fail closed.
pub(crate) fn is_non_privileged_member_role(role: &str) -> bool {
    matches!(member_tier_from_role_status(role, "active"), Ok((CommitPrivilege::None, _)))
}

/// Returns `true` when `table:store_members?limit=1` reports at least one row, returning
/// `Ok(false)` when absent/empty and failing closed on read errors or non-array payloads.
pub(crate) async fn store_members_is_populated_state(
    sf: &impromptu_core::StateFn,
) -> Result<bool, String> {
    match sf(format!("table:{STORE_MEMBERS_TABLE}?limit=1")).await? {
        None => Ok(false),
        Some(Value::Array(rows)) => Ok(!rows.is_empty()),
        Some(_) => Err("invalid store_members state payload".into()),
    }
}

/// Returns `true` when a non-owner human on a `MultiUser` Store may pass `ProtectedWrites`
/// for a narrow `human_only_table` write (Admin curation of `reaction_catalog`, non-privileged
/// Admin `store_members` writes, or scoped create-only `tool_grants` writes, further enforced
/// by `ProtectedWrites` state checks and RBAC).
pub(crate) fn allows_scoped_human_only_table(
    table: &str,
    caller: &str,
    is_admin: bool,
    preconditions: &[Precondition],
    op: &CommitOp,
) -> bool {
    if !is_human_principal(caller) {
        return false;
    }
    let low = table.trim().to_ascii_lowercase();
    if low == "reaction_catalog" {
        return is_admin;
    }
    if low == STORE_MEMBERS_TABLE {
        let is_non_priv =
            |v: &SqlVal| matches!(v, SqlVal::Text(r) if is_non_privileged_member_role(r));
        let non_priv_role = match op {
            CommitOp::TablePut { values, .. } => values.get("role").is_some_and(is_non_priv),
            CommitOp::TablePatch { fields, .. } => fields.get("role").is_none_or(is_non_priv),
            CommitOp::TableDelete { .. } => true,
            _ => false,
        };
        return is_admin && non_priv_role;
    }
    if low == "tool_grants" {
        if let CommitOp::TablePut { pk, values, .. } = op {
            let create_only = preconditions.iter().any(|p| {
                matches!(p, Precondition::TableVersion { table: t, pk: ppk, expected: 0 }
                    if t.trim().eq_ignore_ascii_case("tool_grants") && ppk == pk)
            });
            let granted_ok = matches!(values.get("granted_by"), Some(SqlVal::Text(g)) if g.trim().eq_ignore_ascii_case(caller));
            let Some(SqlVal::Text(raw_p)) = values.get("principal") else {
                return false;
            };
            let p = raw_p.trim();
            if !create_only || !granted_ok || p.is_empty() {
                return false;
            }
            if let Some(owner) = crate::policy::owned_agent_namespace_owner(p) {
                return owner.eq_ignore_ascii_case(caller);
            }
            return is_admin && is_agent_principal(p);
        }
    }
    false
}

/// Canonical baseline revocation tags that disable an active principal node.
pub(crate) const REVOKED_NODE_TAGS: [&str; 4] =
    ["disabled", "status:suspended", "role:revoked", "rbac:denied"];

/// Returns `true` when `node` carries `tag` (trimmed, ASCII case-insensitive).
pub(crate) fn node_has_tag_ci(node: &Node, tag: &str) -> bool {
    let want = tag.trim();
    !want.is_empty() && node.tags.iter().any(|t| t.trim().eq_ignore_ascii_case(want))
}

/// Returns `true` when `node` is non-deleted and carries any baseline revocation tag.
pub(crate) fn node_is_revoked(node: &Node) -> bool {
    !node.deleted && REVOKED_NODE_TAGS.iter().any(|t| node_has_tag_ci(node, t))
}

/// Reads a live (non-deleted) node directly from `backend`, failing closed on read errors and
/// unexpected [`StoreReadResult`] variants.
pub(crate) fn read_active_backend_node(
    backend: &dyn StoreBackend,
    id: &str,
) -> Result<Option<Node>, String> {
    let clean = id.trim();
    match backend.read(StoreRead::Node { id: clean.to_string() })? {
        StoreReadResult::Node(n) => Ok(n.filter(|n| !n.deleted)),
        other => Err(format!("unexpected node '{clean}' read result: {other:?}")),
    }
}

/// Returns `true` when `id` resolves to a live node carrying any baseline revocation tag,
/// failing closed on read errors and unexpected [`StoreReadResult`] variants.
pub(crate) fn backend_node_is_revoked(
    backend: &dyn StoreBackend,
    id: &str,
) -> Result<bool, String> {
    Ok(read_active_backend_node(backend, id)?.as_ref().is_some_and(node_is_revoked))
}

/// Returns `true` when `node` is an active, non-revoked human node tagged `role:owner`.
pub(crate) fn node_is_active_owner(node: &Node) -> bool {
    !node.deleted && node.has_tag("role:owner") && !node_is_revoked(node)
}

/// Returns `true` when `caller` may target actor node `nid` in `ProtectedWrites` without
/// `Owner`/`store` privilege (own actor node, or `human:<me>` targeting `agent:<me>--*`).
pub(crate) fn is_self_or_owned_actor_node(caller: &str, nid: &str) -> bool {
    nid == caller
        || (is_human_principal(caller)
            && crate::policy::owned_agent_namespace_owner(nid)
                .is_some_and(|o| o.eq_ignore_ascii_case(caller)))
}

pub(crate) use impromptu_core::state::{
    member_status_is_active, member_tier_from_role_status, STORE_MEMBERS_TABLE,
};
pub use impromptu_core::state::{
    canonical_store_members_table_spec, has_legacy_shared_store_meta, inspect_sovereign_roster,
    merge_legacy_store_wide_state, resolve_store_members_caller_auth, store_members_is_populated,
    strip_legacy_store_meta_tenancy, LegacyStateKeyMerge, LegacyStoreWideStateKey,
    SovereignRosterSummary, LEGACY_MULTI_USER_META_TAG, LEGACY_STORE_META_TENANCY_KEYS,
    LEGACY_STORE_WIDE_STATE_KEYS, STORE_WIDE_STATE_MIGRATION_VERSION_KEY,
    STORE_WIDE_STATE_MIGRATION_VERSION_V1, TENANCY_MIGRATION_VERSION_KEY,
    TENANCY_MIGRATION_VERSION_V1,
};

/// Resolves [`CommitCallerAuth`] from `store_members` via [`resolve_store_members_caller_auth`]
/// and clamps active results to `CommitPrivilege::None` / `CommitProvenance::UntrustedData` when
/// the caller's (or an owned agent's controller's) actor node is revoked.
///
/// Returns `Ok(None)` with zero `StoreRead::Node` reads when `store_members` is absent or empty,
/// and skips `StoreRead::Node` reads when the table tier is already `UntrustedData` (or
/// `principal` is neither a human nor an agent). Never reads `store:meta`.
pub(crate) fn resolve_store_members_caller_auth_with_revocation(
    backend: &dyn StoreBackend,
    principal: &str,
) -> Result<Option<CommitCallerAuth>, String> {
    let p = principal.trim();
    let Some(mut auth) = resolve_store_members_caller_auth(backend, p)? else {
        return Ok(None);
    };
    if auth.provenance == Some(CommitProvenance::UntrustedData) {
        return Ok(Some(auth));
    }
    let revoked = if is_human_principal(p) {
        backend_node_is_revoked(backend, p)?
    } else if let Some(ctrl) = crate::policy::owned_agent_namespace_owner(p) {
        backend_node_is_revoked(backend, &ctrl)? || backend_node_is_revoked(backend, p)?
    } else if is_agent_principal(p) {
        backend_node_is_revoked(backend, p)?
    } else {
        false
    };
    if revoked {
        auth.privilege = CommitPrivilege::None;
        auth.provenance = Some(CommitProvenance::UntrustedData);
    }
    Ok(Some(auth))
}

/// Default fallback resolving [`CommitPrivilege`] for a human caller from `store_members`
/// (when non-empty, clamping revoked privileged actor nodes to `None`), otherwise `node:<caller>`
/// (failing closed to `None` on empty-roster Stores with no active `role:owner` node and for
/// unrostered `human:owner`), when no explicit [`CommitCallerAuth`] was supplied.
pub(crate) async fn resolve_human_auth_from_state(
    caller: &str,
    state: &Option<impromptu_core::StateFn>,
) -> Result<CommitPrivilege, CommitError> {
    let c = caller.trim();
    let non_canonical_default =
        c.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) && c != DEFAULT_HUMAN_PRINCIPAL;
    let ineligible_for_roster = non_canonical_default || !is_human_principal(c);
    let ineligible = c.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) || !is_human_principal(c);
    if let Some(sf) = state.as_ref() {
        if store_members_is_populated_state(sf).await.map_err(CommitError::Backend)? {
            if ineligible_for_roster {
                return Ok(CommitPrivilege::None);
            }
            let pk_key = format!(
                "table:{STORE_MEMBERS_TABLE}?pk={}",
                crate::policy::engine::percent_encode(c)
            );
            let row = match sf(pk_key).await.map_err(CommitError::Backend)? {
                None => return Ok(CommitPrivilege::None),
                Some(Value::Object(row)) => row,
                Some(_) => {
                    return Err(CommitError::Backend(
                        "invalid store_members row state payload".into(),
                    ));
                }
            };
            let role = row.get("role").and_then(Value::as_str).unwrap_or("");
            let status = row.get("status").and_then(Value::as_str).unwrap_or("");
            let (priv_tier, _) =
                member_tier_from_role_status(role, status).map_err(CommitError::Backend)?;
            if priv_tier == CommitPrivilege::None {
                return Ok(CommitPrivilege::None);
            }
            let node: Option<Node> =
                impromptu_core::state_get_typed(state, &format!("node:{c}"))
                    .await
                    .map_err(CommitError::Backend)?;
            let eff = if node.as_ref().is_some_and(node_is_revoked) {
                CommitPrivilege::None
            } else {
                priv_tier
            };
            return Ok(eff);
        }
    }
    if ineligible {
        return Ok(CommitPrivilege::None);
    }
    let key = format!("node:{c}");
    let node: Option<Node> = impromptu_core::state_get_typed(state, &key)
        .await
        .map_err(CommitError::Backend)?;
    Ok(if node.as_ref().is_some_and(node_is_active_owner) {
        CommitPrivilege::Owner
    } else {
        CommitPrivilege::None
    })
}

/// Generates an immutable 128-bit lowercase hex `store_uid` (`32` hex chars) from OS CSPRNG.
pub fn generate_store_uid() -> Result<String, String> {
    let bytes = crate::policy::generate_store_secret()?;
    Ok(hex::encode(&bytes[..16]))
}

/// Ensures the canonical `store_members` table exists and silently upserts `principal`
/// as an active `owner` row as [`STORE_PRINCIPAL`] (ADR 0001 §4.1 explicit `S = 1`
/// bootstrap; rejects non-human principals, non-canonical `human:owner` casing, and
/// remote RPC backends).
pub fn seed_store_owner(backend: &dyn StoreBackend, principal: &str) -> Result<(), String> {
    if backend.is_remote_rpc() {
        return Err("cannot seed store_members owner directly over a remote RPC backend".into());
    }
    let canon = validate_caller_principal("owner", principal).map_err(String::from)?;
    if !is_human_principal(&canon) {
        return Err(format!("store owner must be a canonical 'human:<id>' principal, got '{canon}'"));
    }
    if canon.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) && canon != DEFAULT_HUMAN_PRINCIPAL {
        return Err(format!(
            "store owner '{canon}' must use exact canonical casing '{DEFAULT_HUMAN_PRINCIPAL}'"
        ));
    }
    backend.ensure_table_spec(&canonical_store_members_table_spec())?;
    let now_ms = backend.now_ms();
    let values = std::collections::BTreeMap::from([
        ("principal".to_string(), SqlVal::Text(canon.clone())),
        ("external_iss".to_string(), SqlVal::Null),
        ("external_sub".to_string(), SqlVal::Null),
        ("role".to_string(), SqlVal::Text("owner".to_string())),
        ("status".to_string(), SqlVal::Text("active".to_string())),
        ("invited_by".to_string(), SqlVal::Text(STORE_PRINCIPAL.to_string())),
        ("joined_at_ms".to_string(), SqlVal::Int(now_ms)),
        ("updated_at_ms".to_string(), SqlVal::Int(now_ms)),
    ]);
    backend
        .commit_with_meta(
            STORE_PRINCIPAL,
            &[],
            &[CommitOp::TablePut {
                table: STORE_MEMBERS_TABLE.to_string(),
                pk: SqlVal::Text(canon),
                values,
                actor: STORE_PRINCIPAL.to_string(),
                silent: true,
            }],
            &CommitMeta::default(),
        )
        .map(|_| ())
        .map_err(String::from)
}

/// Resolves the effective commit caller and stamps `ops`, validating canonical
/// callers and op actors unconditionally for all `N` with zero `store:meta` reads.
pub(crate) fn prepare_commit_caller_and_ops(
    _backend: &dyn StoreBackend,
    caller: &Caller,
    ops: &[CommitOp],
    _has_client_op_id: bool,
) -> Result<(String, Vec<CommitOp>), CommitError> {
    let caller_canon = validate_caller_principal("caller", &caller.principal)?;
    let stamped = stamp_ops_for_caller(&caller_canon, ops);
    validate_commit_actors(Some(&caller_canon), &stamped)?;
    Ok((caller_canon, stamped))
}

/// Returns `true` for an unregistered-table error that is not an authorization denial.
pub(crate) use impromptu_core::state::is_unregistered_table_err;

#[cfg(test)]
mod node_put_inline_tests {
    use super::*;

    fn body_of_exact_json_len(target: usize) -> Value {
        let overhead = serde_json::to_vec(&json!({"d": ""})).unwrap().len();
        assert!(target >= overhead);
        let val = json!({"d": "x".repeat(target - overhead)});
        assert_eq!(serde_json::to_vec(&val).unwrap().len(), target);
        val
    }

    #[test]
    fn node_put_event_payload_inlines_up_to_exact_16_kib_and_omits_above() {
        let tags = vec!["task".to_string(), "status:in_progress".to_string()];

        let small = json!({"title": "  Ship S1b  ", "n": 7});
        let p_small = node_put_event_payload("n1", &tags, "human:owner", 3, &small);
        assert_eq!(p_small["id"], "n1");
        assert_eq!(p_small["tags"], json!(tags));
        assert_eq!(p_small["owner"], "human:owner");
        assert_eq!(p_small["version"], 3);
        assert_eq!(p_small["title"], "Ship S1b");
        assert_eq!(p_small["status"], "in_progress");
        assert_eq!(p_small["body"], small);
        assert!(p_small.get("body_omitted").is_none());

        let exact = body_of_exact_json_len(MAX_NODE_PUT_INLINE_BODY_BYTES);
        let p_exact = node_put_event_payload("n-exact", &tags, "human:owner", 4, &exact);
        assert_eq!(p_exact["body"], exact);
        assert!(p_exact.get("body_omitted").is_none());

        let over = body_of_exact_json_len(MAX_NODE_PUT_INLINE_BODY_BYTES + 1);
        let p_over = node_put_event_payload("n-over", &tags, "human:owner", 5, &over);
        assert!(p_over.get("body").is_none());
        assert_eq!(p_over["body_omitted"], json!(true));
        assert_eq!(p_over["id"], "n-over");
        assert_eq!(p_over["tags"], json!(tags));
        assert_eq!(p_over["owner"], "human:owner");
        assert_eq!(p_over["version"], 5);
    }

    #[test]
    fn node_put_event_payload_measures_utf8_and_escaped_json_bytes() {
        // Each 'é' is 2 UTF-8 bytes; each '\n' serializes to 2 JSON bytes (`\n`).
        let overhead = serde_json::to_vec(&json!({"u": ""})).unwrap().len();
        let rem = MAX_NODE_PUT_INLINE_BODY_BYTES - overhead;
        assert_eq!(rem % 2, 0);

        let utf8_exact = json!({"u": "é".repeat(rem / 2)});
        assert_eq!(serde_json::to_vec(&utf8_exact).unwrap().len(), MAX_NODE_PUT_INLINE_BODY_BYTES);
        let p_ok = node_put_event_payload("u1", &[], "agent:w", 1, &utf8_exact);
        assert_eq!(p_ok["body"], utf8_exact);
        assert!(p_ok.get("body_omitted").is_none());

        let esc_over = json!({"u": format!("{}a", "\n".repeat(rem / 2))});
        assert_eq!(
            serde_json::to_vec(&esc_over).unwrap().len(),
            MAX_NODE_PUT_INLINE_BODY_BYTES + 1
        );
        let p_omit = node_put_event_payload("u2", &[], "agent:w", 2, &esc_over);
        assert!(p_omit.get("body").is_none());
        assert_eq!(p_omit["body_omitted"], json!(true));
    }
}
