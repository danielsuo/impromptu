//! `store_members` schema, deduplicated active `Owner`/`Admin` caller checks,
//! paginated member revocation with surviving-owner and owned-agent CAS, and
//! strict `table.*` post-commit revocation synchronization.

use super::{parse_member_role, require_multi_user_principal, RevokeMemberOutput};
use crate::auth::{
    is_multi_user_store_meta, lookup_store_member_row, AuthContext, AuthenticatedIdentity,
    Principal, NOT_ACTIVE_MEMBER_REASON,
};
use crate::config::ApiError;
use crate::handlers::json_no_store;
use crate::push::prune_push_on_member_revoked;
use crate::server::{run_blocking, AppState};
use axum::extract::{Extension, Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::Response;
use impromptu_core::lock_or_recover;
use impromptu_core::state::{
    epoch_now_ms, is_agent_principal, is_human_principal, validate_multi_user_principal, Caller,
    ColSpec, ColType, CommitError, CommitOp, Filter, Node, OrderBy, Precondition, RowData, SqlVal,
    StoreBackend, StoreEvent, StoreRead, StoreReadResult, TableQuery, TableSpec,
    DEFAULT_HUMAN_PRINCIPAL, MAX_SNAPSHOT_READS,
};
use impromptu_store::backend::store_members_is_populated;
use impromptu_store::policy::{owned_agent_namespace_owner, EDGE_KIND_OWNED_BY};
use impromptu_store::Store;
use std::collections::{BTreeSet, HashSet};
use std::ops::ControlFlow;

const STORE_MEMBERS_TABLE: &str = "store_members";
pub(crate) const STORE_MEMBERS_PAGE_SIZE: usize = 500;
const AGENT_TAG_PAGE_SIZE: usize = 500;
const MAX_REVOKE_CAS_ATTEMPTS: usize = 4;
const REVOCATION_TAGS: [&str; 4] = ["disabled", "status:suspended", "role:revoked", "rbac:denied"];
const REVOKED_ACTOR_TAGS: [&str; 2] = ["role:revoked", "offline"];

pub(crate) fn full_store_members_table_spec() -> TableSpec {
    let nullable_text = |name: &str| ColSpec {
        name: name.into(),
        ty: ColType::Text,
        nullable: true,
    };
    TableSpec {
        name: STORE_MEMBERS_TABLE.into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            nullable_text("external_iss"),
            nullable_text("external_sub"),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
            nullable_text("invited_by"),
            ColSpec::new("joined_at_ms", ColType::Int),
            ColSpec::new("updated_at_ms", ColType::Int),
        ],
        indexes: Vec::new(),
        versioned: true,
    }
}

/// Returns `true` when `node` is live and carries any canonical revocation tag
/// (matched after trimming whitespace and ignoring ASCII case).
pub(crate) fn node_has_revocation_tag(node: &Node) -> bool {
    !node.deleted
        && node.tags.iter().any(|raw| {
            let trimmed = raw.trim();
            REVOCATION_TAGS
                .iter()
                .any(|tag| trimmed.eq_ignore_ascii_case(tag))
        })
}

/// Reads a single node, treating deleted tombstones as absent and failing closed
/// with `500` on backend errors or unexpected result variants.
pub(crate) fn read_live_node(
    backend: &dyn StoreBackend,
    id: &str,
) -> Result<Option<Node>, ApiError> {
    match backend.read(StoreRead::Node { id: id.to_string() }) {
        Ok(StoreReadResult::Node(node)) => Ok(node.filter(|n| !n.deleted)),
        Ok(_) | Err(_) => Err(ApiError::internal()),
    }
}

/// Verifies that `identity` is an active, non-revoked human `Owner` or `Admin`
/// whose credential scope is not capped below its admin role (including checking
/// `node:<caller>` revocation tags and rejecting unseeded `MultiUser` external
/// SSO callers), returning `(role, has_members)`.
pub(crate) fn require_active_owner_or_admin(
    backend: &dyn StoreBackend,
    server_multi_user: bool,
    identity: &AuthenticatedIdentity,
    role_denied_reason: &'static str,
    scope_denied_reason: Option<&'static str>,
) -> Result<(String, bool), ApiError> {
    let Principal::Human(ref caller_id) = identity.principal else {
        return Err(ApiError::forbidden_reason(role_denied_reason));
    };
    if !identity.scope.can_write() || identity.has_peer_or_ro_ceiling() {
        return Err(ApiError::forbidden_reason(
            "read-only or peer-scoped credentials cannot perform admin actions",
        ));
    }
    let has_members = store_members_is_populated(backend).map_err(|_| ApiError::internal())?;
    let effective_mu = server_multi_user || has_members || is_multi_user_store_meta(backend)?;
    let rostered_default_row = if has_members && caller_id == DEFAULT_HUMAN_PRINCIPAL {
        lookup_store_member_row(backend, DEFAULT_HUMAN_PRINCIPAL)
            .map_err(|_| ApiError::internal())?
    } else {
        None
    };
    if effective_mu && rostered_default_row.is_none() {
        require_multi_user_principal("caller", caller_id)?;
    }
    let role = if has_members {
        let member_row = match rostered_default_row {
            Some(row) => Some(row),
            None => {
                lookup_store_member_row(backend, caller_id).map_err(|_| ApiError::internal())?
            }
        };
        let Some((r, status)) = member_row else {
            return Err(ApiError::forbidden());
        };
        if status != "active" || !matches!(r.as_str(), "owner" | "admin") {
            return Err(ApiError::forbidden_reason(role_denied_reason));
        }
        if r == "owner" && !identity.scope.is_owner() {
            return Err(ApiError::forbidden_reason(
                "owner-scoped credential required",
            ));
        }
        r
    } else if effective_mu && identity.is_external_sso {
        return Err(ApiError::forbidden_reason(NOT_ACTIVE_MEMBER_REASON));
    } else if identity.scope.is_owner() {
        "owner".to_string()
    } else {
        return Err(scope_denied_reason.map_or_else(ApiError::forbidden, ApiError::forbidden_reason));
    };
    if read_live_node(backend, caller_id)?.is_some_and(|n| node_has_revocation_tag(&n)) {
        return Err(ApiError::forbidden_reason("member_revoked"));
    }
    Ok((role, has_members))
}

pub(crate) fn parse_member_status(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "active" => Some("active"),
        "suspended" => Some("suspended"),
        "revoked" => Some("revoked"),
        _ => None,
    }
}

fn row_role_and_status(row: &RowData) -> Option<(&'static str, &'static str)> {
    let role = match row.columns.get("role") {
        Some(SqlVal::Text(s)) => parse_member_role(s)?,
        _ => return None,
    };
    let status = match row.columns.get("status") {
        Some(SqlVal::Text(s)) => parse_member_status(s)?,
        _ => return None,
    };
    Some((role, status))
}

fn read_member_row(
    backend: &dyn StoreBackend,
    spec: &TableSpec,
    principal: &str,
) -> Result<Option<RowData>, ApiError> {
    match backend.try_read_table_spec(
        spec,
        StoreRead::TableGet {
            table: STORE_MEMBERS_TABLE.into(),
            pk: SqlVal::Text(principal.to_string()),
        },
    ) {
        Ok(Some(StoreReadResult::TableRow(row))) => Ok(row),
        Ok(None) | Ok(Some(_)) | Err(_) => Err(ApiError::internal()),
    }
}

/// Keyset-paginates `store_members` by `principal ASC` with strict cursor progress.
/// Returns `Ok(false)` when the table is absent on the initial page.
pub(crate) fn visit_store_members_pages(
    backend: &dyn StoreBackend,
    page_size: usize,
    mut visit: impl FnMut(RowData) -> ControlFlow<()>,
) -> Result<bool, ApiError> {
    let lim = page_size.clamp(1, 5_000);
    let spec = full_store_members_table_spec();
    let mut after: Option<String> = None;
    loop {
        let mut query = TableQuery::new()
            .order_by(OrderBy::asc("principal"))
            .limit(lim);
        if let Some(ref cursor) = after {
            query = query.filter(Filter::gt("principal", SqlVal::Text(cursor.clone())));
        }
        let rows = match backend.try_read_table_spec(
            &spec,
            StoreRead::TableQuery {
                table: STORE_MEMBERS_TABLE.into(),
                query,
            },
        ) {
            Ok(None) if after.is_none() => return Ok(false),
            Ok(Some(StoreReadResult::TableRows(rows))) => rows,
            Ok(None) | Ok(Some(_)) | Err(_) => return Err(ApiError::internal()),
        };
        let count = rows.len();
        let Some(last) = rows.last() else {
            return Ok(true);
        };
        let last_pk = match last.columns.get("principal") {
            Some(SqlVal::Text(pk)) => Some(pk.clone()),
            _ => None,
        };
        for row in rows {
            if visit(row).is_break() {
                return Ok(true);
            }
        }
        if count < lim {
            return Ok(true);
        }
        let Some(pk) = last_pk else {
            return Err(ApiError::internal());
        };
        if pk.is_empty() || after.as_deref().is_some_and(|prev| pk.as_str() <= prev) {
            return Err(ApiError::internal());
        }
        after = Some(pk);
    }
}

pub(super) struct MemberRosterState {
    pub(super) active: HashSet<String>,
    pub(super) inactive: HashSet<String>,
}

/// Reads the full `store_members` roster across pages before returning, so
/// callers never revoke from a partial page on read or cursor error.
pub(super) fn classify_store_members(
    backend: &dyn StoreBackend,
    page_size: usize,
) -> Result<Option<MemberRosterState>, ApiError> {
    let mut active = HashSet::new();
    let mut inactive = HashSet::new();
    let present = visit_store_members_pages(backend, page_size, |row| {
        let Some(SqlVal::Text(raw_principal)) = row.columns.get("principal") else {
            return ControlFlow::Continue(());
        };
        let principal = raw_principal.trim();
        if !is_human_principal(principal) {
            return ControlFlow::Continue(());
        }
        if matches!(row_role_and_status(&row), Some((_, "active"))) {
            active.insert(principal.to_string());
        } else {
            inactive.insert(principal.to_string());
        }
        ControlFlow::Continue(())
    })?;
    if !present {
        return Ok(None);
    }
    for p in &inactive {
        active.remove(p);
    }
    Ok(Some(MemberRosterState { active, inactive }))
}

fn find_surviving_active_owner(
    backend: &dyn StoreBackend,
    target_id: &str,
    page_size: usize,
) -> Result<Option<(String, u64)>, ApiError> {
    let mut survivor: Option<(String, u64)> = None;
    let mut saw_unversioned_owner = false;
    let present = visit_store_members_pages(backend, page_size, |row| {
        let Some(SqlVal::Text(pk)) = row.columns.get("principal") else {
            return ControlFlow::Continue(());
        };
        let trimmed = pk.trim();
        if pk == target_id
            || trimmed == target_id
            || (trimmed.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
                && pk != DEFAULT_HUMAN_PRINCIPAL)
            || !is_human_principal(trimmed)
        {
            return ControlFlow::Continue(());
        }
        if row_role_and_status(&row) == Some(("owner", "active")) {
            if let Some(ver) = row.version.filter(|&v| v > 0) {
                survivor = Some((pk.clone(), ver));
                return ControlFlow::Break(());
            }
            saw_unversioned_owner = true;
        }
        ControlFlow::Continue(())
    })?;
    if !present {
        return Err(ApiError::internal());
    }
    if survivor.is_some() {
        return Ok(survivor);
    }
    if saw_unversioned_owner {
        return Err(ApiError::internal());
    }
    Ok(None)
}

fn collect_revocation_candidate_ids(
    backend: &dyn StoreBackend,
    target_id: &str,
    agent_prefix: &str,
    page_size: usize,
) -> Result<BTreeSet<String>, ApiError> {
    let lim = page_size.clamp(1, 5_000);
    let mut ids = BTreeSet::new();
    ids.insert(target_id.to_string());

    let mut before_ts: Option<i64> = None;
    let mut before_id: Option<String> = None;
    loop {
        let entries = match backend.read(StoreRead::NodeTagEntries {
            id: None,
            tag: Some("agent".into()),
            before_ts,
            before_id: before_id.clone(),
            limit: Some(lim),
        }) {
            Ok(StoreReadResult::NodeTagEntries(rows)) => rows,
            Ok(_) | Err(_) => return Err(ApiError::internal()),
        };
        let count = entries.len();
        let Some(last) = entries.last() else {
            break;
        };
        let next_ts = last.created_at;
        let next_id = last.node_id.clone();
        for entry in entries {
            if entry.node_id.starts_with(agent_prefix) {
                ids.insert(entry.node_id);
            }
        }
        if count < lim {
            break;
        }
        if let (Some(prev_ts), Some(prev_id)) = (before_ts, before_id.as_deref()) {
            let progressed =
                next_ts < prev_ts || (next_ts == prev_ts && next_id.as_str() < prev_id);
            if !progressed {
                return Err(ApiError::internal());
            }
        }
        before_ts = Some(next_ts);
        before_id = Some(next_id);
    }

    let edges = match backend.read(StoreRead::Edges {
        src: None,
        dst: Some(target_id.to_string()),
        kind: Some(EDGE_KIND_OWNED_BY.into()),
    }) {
        Ok(StoreReadResult::Edges(edges)) => edges,
        Ok(_) | Err(_) => return Err(ApiError::internal()),
    };
    for edge in edges {
        let src = edge.src.trim();
        if is_agent_principal(src) && src.starts_with(agent_prefix) {
            ids.insert(src.to_string());
        }
    }
    Ok(ids)
}

fn read_live_nodes(
    backend: &dyn StoreBackend,
    ids: &BTreeSet<String>,
) -> Result<Vec<Node>, ApiError> {
    let id_list: Vec<&String> = ids.iter().collect();
    let mut out = Vec::with_capacity(id_list.len());
    for chunk in id_list.chunks(MAX_SNAPSHOT_READS) {
        if chunk.len() == 1 {
            if let Some(node) = read_live_node(backend, chunk[0])? {
                out.push(node);
            }
            continue;
        }
        let reads: Vec<StoreRead> = chunk
            .iter()
            .map(|id| StoreRead::Node {
                id: (*id).clone(),
            })
            .collect();
        let results = match backend.read(StoreRead::Snapshot { reads }) {
            Ok(StoreReadResult::Snapshot(snap)) if snap.results.len() == chunk.len() => {
                snap.results
            }
            Ok(_) | Err(_) => return Err(ApiError::internal()),
        };
        for res in results {
            match res {
                StoreReadResult::Node(Some(node)) if !node.deleted => out.push(node),
                StoreReadResult::Node(_) => {}
                _ => return Err(ApiError::internal()),
            }
        }
    }
    Ok(out)
}

fn pinned_member_versions_hold(
    backend: &dyn StoreBackend,
    spec: &TableSpec,
    pinned: &[(String, u64)],
) -> Result<bool, ApiError> {
    for (pk, expected) in pinned {
        let Some(row) = read_member_row(backend, spec, pk)? else {
            return Ok(false);
        };
        if row.version != Some(*expected) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn commit_member_revocation(
    store: &Store,
    caller_id: &str,
    caller_role: &str,
    target_id: &str,
) -> Result<(), ApiError> {
    let backend = store.backend().as_ref();
    let spec = full_store_members_table_spec();
    let Some(tr) = read_member_row(backend, &spec, target_id)? else {
        return Err(ApiError::not_found("member not found"));
    };
    let (t_role, t_status) = row_role_and_status(&tr).ok_or_else(ApiError::internal)?;
    let t_version = tr.version.filter(|&v| v > 0).ok_or_else(ApiError::internal)?;
    if caller_role == "admin" && matches!(t_role, "owner" | "admin") {
        return Err(ApiError::forbidden_reason(
            "admin cannot revoke an owner or admin member",
        ));
    }

    let mut pinned_members = vec![(target_id.to_string(), t_version)];
    if t_role == "owner" && t_status == "active" {
        let Some((survivor_pk, survivor_ver)) =
            find_surviving_active_owner(backend, target_id, STORE_MEMBERS_PAGE_SIZE)?
        else {
            return Err(ApiError::conflict(
                "cannot revoke the final active Owner of the Store",
            ));
        };
        pinned_members.push((survivor_pk, survivor_ver));
    }

    let bare = target_id.strip_prefix("human:").unwrap_or(target_id);
    let agent_prefix = format!("agent:{bare}--");
    let mut last_conflict = None;

    for attempt in 0..MAX_REVOKE_CAS_ATTEMPTS {
        let now_ms = epoch_now_ms();
        let mut values = tr.columns.clone();
        values.insert("status".into(), SqlVal::Text("revoked".into()));
        values.insert("updated_at_ms".into(), SqlVal::Int(now_ms));

        let mut ops = vec![CommitOp::TablePut {
            table: STORE_MEMBERS_TABLE.into(),
            pk: SqlVal::Text(target_id.to_string()),
            values,
            actor: caller_id.to_string(),
            silent: false,
        }];
        let mut pre: Vec<Precondition> = pinned_members
            .iter()
            .map(|(pk, expected)| Precondition::TableVersion {
                table: STORE_MEMBERS_TABLE.into(),
                pk: SqlVal::Text(pk.clone()),
                expected: *expected,
            })
            .collect();

        let candidate_ids = collect_revocation_candidate_ids(
            backend,
            target_id,
            &agent_prefix,
            AGENT_TAG_PAGE_SIZE,
        )?;
        for node in read_live_nodes(backend, &candidate_ids)? {
            if node.id != target_id && !node.id.starts_with(&agent_prefix) {
                continue;
            }
            let missing_tags: Vec<String> = REVOKED_ACTOR_TAGS
                .iter()
                .filter(|&&tag| !node.has_tag(tag))
                .map(|&tag| tag.to_string())
                .collect();
            if missing_tags.is_empty() {
                continue;
            }
            pre.push(Precondition::NodeVersion {
                id: node.id.clone(),
                expected: node.version,
            });
            ops.push(CommitOp::AddTags {
                id: node.id,
                tags: missing_tags,
                actor: caller_id.to_string(),
            });
        }

        match store.commit_as(&Caller::store(), &pre, &ops) {
            Ok(_) => return Ok(()),
            Err(err @ CommitError::PreconditionFailed(_)) => {
                if attempt + 1 >= MAX_REVOKE_CAS_ATTEMPTS
                    || !pinned_member_versions_hold(backend, &spec, &pinned_members)?
                {
                    return Err(ApiError::from_commit_error(err));
                }
                last_conflict = Some(err);
            }
            Err(err) => return Err(ApiError::from_commit_error(err)),
        }
    }

    Err(last_conflict.map_or_else(ApiError::internal, ApiError::from_commit_error))
}

/// `POST /api/v1/members/{principal}/revoke` — Owner/Admin-gated member revocation
/// (preserving last-owner guard & admin ceiling), updating `store_members`,
/// tagging `node:human:<id>` + `node:agent:<id>--*`, revoking all tokens/families/
/// child tokens/devices, pruning push subscriptions, and terminating active SSE
/// streams immediately (`<= 2 s`).
pub(crate) async fn handle_revoke_member(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    AxumPath(raw_principal): AxumPath<String>,
) -> Result<Response, ApiError> {
    auth.require_unscoped()?;
    auth.require_write(state.config.read_only)?;
    let Principal::Human(ref caller_human) = auth.identity.principal else {
        return Err(ApiError::forbidden_reason(
            "only a human Owner or Admin can revoke members",
        ));
    };
    // Keep revocation on `validate_multi_user_principal` (plus exact `human:owner`
    // for migrated solo rows) so legacy reserved and rostered rows stay revocable.
    let target = if raw_principal.trim() == DEFAULT_HUMAN_PRINCIPAL {
        DEFAULT_HUMAN_PRINCIPAL.to_string()
    } else {
        validate_multi_user_principal("target principal", &raw_principal)
            .map_err(|e| ApiError::bad_request(e.to_string()))?
    };
    if !is_human_principal(&target) {
        return Err(ApiError::bad_request(
            "member revocation requires canonical 'human:<id>' principal",
        ));
    }

    let store = state.store.clone();
    let caller_id = caller_human.clone();
    let caller_identity = auth.identity.clone();
    let server_multi_user = state.server_auth.is_multi_user();
    let target_id = target.clone();
    let authorizer = state.server_auth.read_authorizer().cloned();
    let live_uid = run_blocking(move || {
        let backend = store.backend().as_ref();
        let meta = store.sync_meta().map_err(|_| ApiError::internal())?;
        let (caller_role, has_members) = require_active_owner_or_admin(
            backend,
            server_multi_user,
            &caller_identity,
            "member revocation requires active Owner or Admin role",
            None,
        )?;
        if has_members {
            commit_member_revocation(&store, &caller_id, &caller_role, &target_id)?;
            if let Some(authz) = authorizer.as_ref() {
                authz.invalidate_all();
            }
        }
        Ok(meta.store_uid)
    })
    .await?;

    let st_for_cleanup = state.clone();
    let target_for_cleanup = target.clone();
    let cleanup_res = run_blocking(move || {
        let tok_res = st_for_cleanup
            .scoped_tokens
            .revoke_member(&target_for_cleanup);
        let dev_res = match st_for_cleanup.device_auth.as_ref() {
            Some(dev_store) => dev_store
                .revoke_devices_for_principal(&target_for_cleanup)
                .map_err(|_| ApiError::internal()),
            None => Ok(0),
        };
        if let Some(ref oidc) = st_for_cleanup.oidc {
            oidc.revoke_for_principal(&target_for_cleanup);
        }
        prune_push_on_member_revoked(&st_for_cleanup, &target_for_cleanup);
        let (token_epoch, revoked_families, revoked_tokens) = tok_res?;
        let revoked_devices = dev_res?;
        Ok((token_epoch, revoked_families, revoked_tokens, revoked_devices))
    })
    .await;
    state.invalidate_and_bump_acl();
    let (token_epoch, revoked_families, revoked_tokens, revoked_devices) = cleanup_res?;

    Ok(json_no_store(
        StatusCode::OK,
        RevokeMemberOutput {
            ok: true,
            store_uid: live_uid,
            principal: target,
            revoked: true,
            token_epoch,
            revoked_families,
            revoked_tokens,
            revoked_devices,
        },
    ))
}

fn is_store_members_table_event(ev: &StoreEvent) -> bool {
    if !ev.kind.trim().to_ascii_lowercase().starts_with("table.") {
        return false;
    }
    let target = ev.target.trim();
    target == STORE_MEMBERS_TABLE
        || target.starts_with("store_members:")
        || target == "table:store_members"
        || target.starts_with("table:store_members:")
        || ev
            .payload
            .get("table")
            .and_then(|v| v.as_str())
            .is_some_and(|t| t.trim() == STORE_MEMBERS_TABLE)
}

fn extract_store_members_event_pks(ev: &StoreEvent, out: &mut HashSet<String>, active: &HashSet<String>) {
    let payload_pk = ev.payload.get("pk").and_then(|v| v.as_str());
    let target = ev.target.trim();
    let suffix_pk = target
        .strip_prefix("table:store_members:")
        .or_else(|| target.strip_prefix("store_members:"));
    for raw in [payload_pk, suffix_pk].into_iter().flatten() {
        let pk = raw.trim();
        if is_human_principal(pk) && !active.contains(pk) {
            out.insert(pk.to_string());
        }
    }
}

/// Synchronizes `store_members` revocation, suspension, and `TableDelete` updates
/// made via raw `/api/v1/commit` so active SSE streams, scoped/device tokens,
/// OIDC sessions and pending mobile handoff codes, and push subscriptions
/// terminate immediately.
pub(crate) fn sync_revoked_members_after_commit(state: &AppState, events: &[StoreEvent]) {
    let matching: Vec<&StoreEvent> = events
        .iter()
        .filter(|ev| is_store_members_table_event(ev))
        .collect();
    if matching.is_empty() {
        return;
    }
    state.invalidate_and_bump_acl();
    let Ok(Some(roster)) =
        classify_store_members(state.store.backend().as_ref(), STORE_MEMBERS_PAGE_SIZE)
    else {
        return;
    };
    let active_principals = roster.active;
    let mut to_revoke = roster.inactive;
    for ev in matching {
        extract_store_members_event_pks(ev, &mut to_revoke, &active_principals);
    }
    {
        let mut guard = lock_or_recover(&state.scoped_tokens.inner.state);
        let _flock = state.scoped_tokens.reload_locked(&mut guard);
        let store_uid = state.scoped_tokens.inner.store_uid.as_str();
        for fam in &guard.db.families {
            if fam.store_uid == store_uid
                && fam.revoked_at_ms.is_none()
                && !active_principals.contains(&fam.member_principal)
            {
                to_revoke.insert(fam.member_principal.clone());
            }
        }
        for tok in &guard.db.access_tokens {
            if tok.store_uid == store_uid && tok.revoked_at_ms.is_none() {
                let owner = tok.controller.as_deref().unwrap_or(&tok.principal);
                if is_human_principal(owner) && !active_principals.contains(owner) {
                    to_revoke.insert(owner.to_string());
                }
            }
        }
        for dt in &guard.db.directive_tokens {
            if dt.store_uid == store_uid && dt.revoked_at_ms.is_none() {
                let init = dt.initiating_principal.trim();
                if is_human_principal(init) && !active_principals.contains(init) {
                    to_revoke.insert(init.to_string());
                }
                if let Some(ctrl) = owned_agent_namespace_owner(&dt.agent_principal) {
                    if is_human_principal(&ctrl) && !active_principals.contains(&ctrl) {
                        to_revoke.insert(ctrl);
                    }
                }
            }
        }
    }
    if let Some(ref oidc) = state.oidc {
        for principal in oidc.active_principals() {
            if is_human_principal(&principal) && !active_principals.contains(&principal) {
                to_revoke.insert(principal);
            }
        }
    }
    for principal in to_revoke {
        let _ = state.scoped_tokens.revoke_member(&principal);
        if let Some(ref dev) = state.device_auth {
            let _ = dev.revoke_devices_for_principal(&principal);
        }
        if let Some(ref oidc) = state.oidc {
            oidc.revoke_for_principal(&principal);
        }
        prune_push_on_member_revoked(state, &principal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthBackend, AuthCredential, AuthError, AuthScope, AuthTransport};
    use crate::scoped_tokens::{
        auth_scope_for_token, role_mode_ceiling, AccessTokenRecord, ScopedTokenConfig,
        ScopedTokenKind, ScopedTokenStore, TokenAccessMode, TokenFamilyRecord, TokenStoreCtx,
    };
    use impromptu_core::state::{
        CommitResult, Handle, NodeTagEntry, StoreSubscription, TableSchema,
    };
    use impromptu_store::rpc_server::StoreSessionAuth;
    use impromptu_store::{MemoryBackend, StoreServerAuth};
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    struct ScriptedBackend {
        inner: MemoryBackend,
        member_pages: Mutex<Vec<Result<Option<StoreReadResult>, String>>>,
        tag_pages: Mutex<Vec<Result<StoreReadResult, String>>>,
    }

    impl ScriptedBackend {
        fn new(
            member_pages: Vec<Result<Option<StoreReadResult>, String>>,
            tag_pages: Vec<Result<StoreReadResult, String>>,
        ) -> Self {
            Self {
                inner: MemoryBackend::new(),
                member_pages: Mutex::new(member_pages),
                tag_pages: Mutex::new(tag_pages),
            }
        }
    }

    impl StoreBackend for ScriptedBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.inner.ensure_table(schema)
        }
        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.inner.commit(pre, ops)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if matches!(req, StoreRead::NodeTagEntries { .. }) {
                let mut pages = self.tag_pages.lock().unwrap();
                if !pages.is_empty() {
                    return pages.remove(0);
                }
            }
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            _spec: &TableSpec,
            _req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            let mut pages = self.member_pages.lock().unwrap();
            assert!(!pages.is_empty(), "unexpected extra store_members page read");
            pages.remove(0)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    fn mk_row(pk: Option<&str>, role: SqlVal, status: SqlVal, version: Option<u64>) -> RowData {
        let mut columns = BTreeMap::new();
        if let Some(p) = pk {
            columns.insert("principal".into(), SqlVal::Text(p.into()));
        }
        columns.insert("role".into(), role);
        columns.insert("status".into(), status);
        RowData {
            columns,
            version,
            updated_at: Some(0),
        }
    }

    fn mk_event(kind: &str, target: &str, payload: serde_json::Value) -> StoreEvent {
        StoreEvent {
            seq: 1,
            kind: kind.into(),
            actor: "human:founder".into(),
            target: target.into(),
            payload,
            created_at: 0,
            client_op_id: None,
        }
    }

    #[test]
    fn pagination_enforces_strict_cursor_progress_and_rejects_partial_reads() {
        let ok_rows = |rows| Ok(Some(StoreReadResult::TableRows(rows)));
        let active = |p| mk_row(Some(p), SqlVal::Text("member".into()), SqlVal::Text("active".into()), Some(1));

        // Multi-page success with page_size = 2 and malformed role/status classified inactive.
        let be = ScriptedBackend::new(
            vec![
                ok_rows(vec![active("human:a"), active("human:b")]),
                ok_rows(vec![
                    mk_row(Some("human:c"), SqlVal::Text("bogus".into()), SqlVal::Text("active".into()), Some(1)),
                    mk_row(Some("human:d"), SqlVal::Text("member".into()), SqlVal::Int(1), Some(1)),
                ]),
                ok_rows(vec![mk_row(
                    Some("human:e"),
                    SqlVal::Text(" Owner ".into()),
                    SqlVal::Text(" active ".into()),
                    Some(3),
                )]),
            ],
            Vec::new(),
        );
        let roster = classify_store_members(&be, 2).unwrap().unwrap();
        assert_eq!(roster.active, HashSet::from(["human:a".into(), "human:b".into(), "human:e".into()]));
        assert_eq!(roster.inactive, HashSet::from(["human:c".into(), "human:d".into()]));

        // Stalled, regressing, missing-PK, and page-2 error all fail closed.
        for bad_second in [
            ok_rows(vec![active("human:a"), active("human:b")]),
            ok_rows(vec![active("human:a"), active("human:a")]),
            ok_rows(vec![
                active("human:c"),
                mk_row(None, SqlVal::Text("member".into()), SqlVal::Text("active".into()), Some(1)),
            ]),
            Err("boom".into()),
            Ok(None),
        ] {
            let be = ScriptedBackend::new(
                vec![ok_rows(vec![active("human:a"), active("human:b")]), bad_second],
                Vec::new(),
            );
            assert!(classify_store_members(&be, 2).is_err());
        }

        // Only surviving owner lacking a version fails closed instead of returning None.
        let unversioned = ScriptedBackend::new(
            vec![ok_rows(vec![mk_row(
                Some("human:o2"),
                SqlVal::Text("owner".into()),
                SqlVal::Text("active".into()),
                None,
            )])],
            Vec::new(),
        );
        assert!(find_surviving_active_owner(&unversioned, "human:o1", 2).is_err());

        // Stalled NodeTagEntries cursor fails closed.
        let entry = |ts, id: &str| NodeTagEntry {
            tag: "agent".into(),
            node_id: id.into(),
            source: "store".into(),
            created_at: ts,
        };
        let stalled_tags = ScriptedBackend::new(
            Vec::new(),
            vec![
                Ok(StoreReadResult::NodeTagEntries(vec![entry(10, "agent:z"), entry(10, "agent:m")])),
                Ok(StoreReadResult::NodeTagEntries(vec![entry(10, "agent:z"), entry(10, "agent:m")])),
            ],
        );
        assert!(collect_revocation_candidate_ids(&stalled_tags, "human:bob", "agent:bob--", 2).is_err());
    }

    #[test]
    fn store_members_event_matching_and_pk_extraction_are_strict() {
        let matching = [
            mk_event("table.put", "store_members", json!({ "pk": "human:a" })),
            mk_event(" TABLE.DELETED ", "store_members:human:b", json!({})),
            mk_event("table.patch", "table:store_members", json!({ "pk": "human:c" })),
            mk_event("table.deleted", "table:store_members:human:d", json!({})),
            mk_event("table.put", "other", json!({ "table": "store_members", "pk": "human:e" })),
        ];
        let active = HashSet::from(["human:c".to_string()]);
        let mut out = HashSet::new();
        for ev in &matching {
            assert!(is_store_members_table_event(ev), "{ev:?}");
            extract_store_members_event_pks(ev, &mut out, &active);
        }
        assert_eq!(
            out,
            HashSet::from(["human:a".into(), "human:b".into(), "human:d".into(), "human:e".into()])
        );

        let ignored = [
            mk_event("note.posted", "store_members", json!({ "table": "store_members", "pk": "human:x" })),
            mk_event("node.put", "store_members:human:x", json!({})),
            mk_event("table.put", "table:store_members_other", json!({ "pk": "human:x" })),
            mk_event("table.put", "store_members_other:human:x", json!({})),
            mk_event("table.put", "other", json!({ "table": "store_members_other" })),
        ];
        for ev in &ignored {
            assert!(!is_store_members_table_event(ev), "{ev:?}");
        }
    }

    #[tokio::test]
    async fn role_helpers_fail_closed_and_colliding_ids_stay_scoped_by_store_uid() {
        assert_eq!(role_mode_ceiling("owner").unwrap(), TokenAccessMode::Rw);
        assert_eq!(role_mode_ceiling("guest").unwrap(), TokenAccessMode::Ro);
        assert!(role_mode_ceiling("unknown").is_err());
        assert!(role_mode_ceiling("").is_err());

        assert_eq!(
            auth_scope_for_token(ScopedTokenKind::HumanAccess, "guest", TokenAccessMode::Rw),
            Ok(AuthScope::ReadOnly)
        );
        assert_eq!(
            auth_scope_for_token(ScopedTokenKind::HumanAccess, "unknown", TokenAccessMode::Ro),
            Err(AuthError::Forbidden)
        );
        assert_eq!(
            auth_scope_for_token(ScopedTokenKind::ChildAgentAccess, "guest", TokenAccessMode::Ro),
            Err(AuthError::Forbidden)
        );

        let uid1 = "11111111111111111111111111111111";
        let uid2 = "22222222222222222222222222222222";
        let store = ScopedTokenStore::in_memory("inst_test", uid1, ScopedTokenConfig::default()).unwrap();
        let pair = store
            .issue_member_tokens("human:alice", "member", TokenAccessMode::Rw, None)
            .unwrap();

        // Corrupt family role fails closed during authenticate.
        {
            let mut g = lock_or_recover(&store.inner.state);
            g.db.families[0].role = "unknown".into();
        }
        assert_eq!(
            store
                .authenticate(&AuthCredential::Bearer(pair.access_token.clone().into()))
                .await
                .unwrap_err(),
            AuthError::Forbidden
        );

        // Colliding family_id, token_id, and parent_token_id under uid2 survive uid1 revocations.
        let now = epoch_now_ms();
        {
            let mut g = lock_or_recover(&store.inner.state);
            g.db.families[0].role = "member".into();
            g.db.families.push(TokenFamilyRecord {
                family_id: pair.family_id.clone(),
                store_uid: uid2.into(),
                member_principal: "human:alice".into(),
                role: "member".into(),
                mode: TokenAccessMode::Rw,
                token_epoch: 1,
                refresh_token_hash: "other-rh".into(),
                retired_refresh_hashes: Vec::new(),
                refresh_expires_at_ms: now + 60_000,
                created_at_ms: now,
                revoked_at_ms: None,
                revoke_reason: None,
            });
            g.db.access_tokens.push(AccessTokenRecord {
                token_id: pair.token_id.clone(),
                family_id: pair.family_id.clone(),
                parent_token_id: None,
                store_uid: uid2.into(),
                kind: ScopedTokenKind::HumanAccess,
                principal: "human:alice".into(),
                controller: None,
                mode: TokenAccessMode::Rw,
                token_epoch: 1,
                token_hash: "other-th".into(),
                created_at_ms: now,
                expires_at_ms: now + 60_000,
                revoked_at_ms: None,
            });
            g.db.access_tokens.push(AccessTokenRecord {
                token_id: "stk_cross_child".into(),
                family_id: pair.family_id.clone(),
                parent_token_id: Some(pair.token_id.clone()),
                store_uid: uid2.into(),
                kind: ScopedTokenKind::ChildAgentAccess,
                principal: "agent:alice--w1".into(),
                controller: Some("human:alice".into()),
                mode: TokenAccessMode::Rw,
                token_epoch: 1,
                token_hash: "other-ch".into(),
                created_at_ms: now,
                expires_at_ms: now + 60_000,
                revoked_at_ms: None,
            });
        }

        let actor = AuthContext {
            identity: AuthenticatedIdentity::new(
                Principal::parse("human:founder").unwrap(),
                AuthScope::Owner,
                AuthTransport::Bearer,
            ),
            session: StoreSessionAuth::for_principal(StoreServerAuth::default(), "human:founder")
                .unwrap(),
            scoped_store: None,
        };
        assert_eq!(store.revoke_token_and_children(&pair.token_id, &actor).unwrap(), 1);
        {
            let mut g = lock_or_recover(&store.inner.state);
            assert_eq!(store.revoke_family_locked(&mut g, &pair.family_id, now, "test"), (1, 0));
            assert!(g
                .db
                .families
                .iter()
                .filter(|f| f.store_uid == uid2)
                .all(|f| f.revoked_at_ms.is_none()));
            assert!(g
                .db
                .access_tokens
                .iter()
                .filter(|t| t.store_uid == uid2)
                .all(|t| t.revoked_at_ms.is_none()));
        }
    }

    #[test]
    fn node_has_revocation_tag_normalizes_raw_tags_and_ignores_deleted_nodes() {
        let mk = |tags: &[&str], deleted: bool| Node {
            id: "human:alice".into(),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            owner: "store".into(),
            body: json!({}),
            version: 1,
            updated_at: 1,
            deleted,
        };
        let variants = [
            "disabled",
            " DISABLED ",
            "\tDiSaBlEd\n",
            "role:revoked",
            "Role:Revoked",
            "  ROLE:REVOKED ",
            "status:suspended",
            "STATUS:SUSPENDED",
            " Status:Suspended\t",
            "rbac:denied",
            " rbac:denied ",
            "  RbAc:DeNiEd  ",
        ];
        for raw in variants {
            assert!(
                node_has_revocation_tag(&mk(&["actor", raw], false)),
                "expected live match for {raw:?}"
            );
            assert!(
                !node_has_revocation_tag(&mk(&["actor", raw], true)),
                "expected deleted node ignored for {raw:?}"
            );
        }
        assert!(!node_has_revocation_tag(&mk(&variants, true)));
        assert!(!node_has_revocation_tag(&mk(
            &[
                "",
                "   ",
                "actor",
                "role:guest",
                "role: revoked",
                "disabled:false",
                "not-disabled",
                "status:active",
                "rbac:allowed",
            ],
            false,
        )));
        assert_eq!(parse_member_status(" ACTIVE "), Some("active"));
        assert_eq!(parse_member_status("Suspended"), Some("suspended"));
        assert_eq!(parse_member_status("\tREVOKED "), Some("revoked"));
        assert_eq!(parse_member_status("paused"), None);
        assert_eq!(parse_member_status(""), None);
    }

    #[test]
    fn refresh_member_tokens_checks_agent_family_principal_and_rejects_malformed() {
        let uid = "33333333333333333333333333333333";
        let store = ScopedTokenStore::in_memory("inst_test", uid, ScopedTokenConfig::default()).unwrap();

        // Malformed family member_principal fails 403 without rotating or revoking.
        let bad = store
            .issue_member_tokens("human:alice", "member", TokenAccessMode::Rw, None)
            .unwrap();
        let orig_rh = {
            let mut g = lock_or_recover(&store.inner.state);
            let fam = g.db.families.iter_mut().find(|f| f.family_id == bad.family_id).unwrap();
            fam.member_principal = "role:invalid".into();
            fam.refresh_token_hash.clone()
        };
        let empty_backend = MemoryBackend::new();
        let err = store
            .refresh_member_tokens(&empty_backend, uid, &bad.refresh_token, None, None)
            .unwrap_err();
        assert_eq!(err.status, StatusCode::FORBIDDEN);
        {
            let g = lock_or_recover(&store.inner.state);
            let fam = g.db.families.iter().find(|f| f.family_id == bad.family_id).unwrap();
            assert_eq!(fam.refresh_token_hash, orig_rh);
            assert!(fam.retired_refresh_hashes.is_empty());
            assert!(fam.revoked_at_ms.is_none());
            assert_eq!(g.db.access_tokens.len(), 1);
        }

        // Owned-agent family principal revokes when either the agent node or its controller is tagged.
        for (target, tag) in [
            ("agent:alice--w1", "disabled"),
            ("human:alice", "rbac:denied"),
        ] {
            let backend = MemoryBackend::new();
            backend
                .commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(target.into()),
                        tags: vec![tag.into()],
                        owner: "store".into(),
                        body: json!({}),
                    }],
                )
                .unwrap();
            let pair = store
                .issue_member_tokens("human:alice", "member", TokenAccessMode::Rw, None)
                .unwrap();
            let (rh_before, toks_before) = {
                let mut g = lock_or_recover(&store.inner.state);
                let fam = g.db.families.iter_mut().find(|f| f.family_id == pair.family_id).unwrap();
                fam.member_principal = "agent:alice--w1".into();
                (fam.refresh_token_hash.clone(), g.db.access_tokens.len())
            };
            let err = store
                .refresh_member_tokens(&backend, uid, &pair.refresh_token, None, None)
                .unwrap_err();
            assert_eq!(err.status, StatusCode::FORBIDDEN, "{target} {tag}");
            assert_eq!(err.message, "member_revoked", "{target} {tag}");
            let g = lock_or_recover(&store.inner.state);
            let fam = g.db.families.iter().find(|f| f.family_id == pair.family_id).unwrap();
            assert_eq!(fam.refresh_token_hash, rh_before);
            assert!(fam.retired_refresh_hashes.is_empty());
            assert!(fam.revoked_at_ms.is_some());
            assert_eq!(fam.revoke_reason.as_deref(), Some("member_revoked"));
            assert_eq!(g.db.access_tokens.len(), toks_before);
        }
    }

    struct NodeOverlayBackend {
        inner: MemoryBackend,
        node_overrides: Mutex<BTreeMap<String, Result<StoreReadResult, String>>>,
        read_count: std::sync::atomic::AtomicUsize,
    }

    impl NodeOverlayBackend {
        fn new() -> Self {
            Self {
                inner: MemoryBackend::new(),
                node_overrides: Mutex::new(BTreeMap::new()),
                read_count: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn set_node(&self, id: &str, res: Result<StoreReadResult, String>) {
            self.node_overrides.lock().unwrap().insert(id.into(), res);
        }

        fn clear_nodes(&self) {
            self.node_overrides.lock().unwrap().clear();
        }

        fn reset_reads(&self) {
            self.read_count.store(0, std::sync::atomic::Ordering::SeqCst);
        }

        fn reads(&self) -> usize {
            self.read_count.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl StoreBackend for NodeOverlayBackend {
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
            self.read_count
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let StoreRead::Node { ref id } = req {
                if let Some(res) = self.node_overrides.lock().unwrap().get(id) {
                    return res.clone();
                }
            }
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.read_count
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    fn mk_node(id: &str, tags: &[&str], body: serde_json::Value, deleted: bool) -> Node {
        Node {
            id: id.into(),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            owner: "store".into(),
            body,
            version: 1,
            updated_at: 1,
            deleted,
        }
    }

    fn seed_member(backend: &dyn StoreBackend, principal: &str, role: &str, status: &str) {
        backend
            .ensure_table_spec(&full_store_members_table_spec())
            .unwrap();
        let mut values = BTreeMap::new();
        values.insert("principal".into(), SqlVal::Text(principal.into()));
        values.insert("external_iss".into(), SqlVal::Null);
        values.insert("external_sub".into(), SqlVal::Null);
        values.insert("role".into(), SqlVal::Text(role.into()));
        values.insert("status".into(), SqlVal::Text(status.into()));
        values.insert("invited_by".into(), SqlVal::Null);
        values.insert("joined_at_ms".into(), SqlVal::Int(1));
        values.insert("updated_at_ms".into(), SqlVal::Int(1));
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

    fn human_identity(raw: &str, scope: AuthScope) -> AuthenticatedIdentity {
        AuthenticatedIdentity::new(Principal::Human(raw.into()), scope, AuthTransport::Bearer)
    }

    #[test]
    fn m3_2e_require_active_owner_or_admin_enforces_multi_user_principal() {
        let be = NodeOverlayBackend::new();
        let check = |caller: &str| {
            let id = human_identity(caller, AuthScope::Owner);
            require_active_owner_or_admin(&be, false, &id, "role denied", None)
        };

        // SingleUser (absent table, empty table, and deleted store:meta tombstone).
        assert_eq!(check("human:owner").unwrap(), ("owner".to_string(), false));
        be.ensure_table_spec(&full_store_members_table_spec()).unwrap();
        assert_eq!(check("human:owner").unwrap(), ("owner".to_string(), false));
        be.set_node(
            "store:meta",
            Ok(StoreReadResult::Node(Some(mk_node(
                "store:meta",
                &["mode:multi-user"],
                json!({ "profile": "shared" }),
                true,
            )))),
        );
        assert_eq!(check("human:owner").unwrap(), ("owner".to_string(), false));

        // `store:meta` read error fails closed with sanitized 500 when `!has_members`.
        be.set_node("store:meta", Err("secret-meta-err".into()));
        let meta_err = check("human:owner").unwrap_err();
        assert_eq!(meta_err.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(meta_err.message, "internal server error");

        // `store:meta`-only MultiUser rejects `human:owner`, `human:OWNER`, and bare `human`.
        for (tags, body) in [
            (&[][..], json!({ "profile": "shared" })),
            (&[][..], json!({ "profile": "SHARED" })),
            (&[][..], json!({ "tenancy": "multi_user" })),
            (&["mode:multi-user"][..], json!({})),
        ] {
            be.set_node(
                "store:meta",
                Ok(StoreReadResult::Node(Some(mk_node("store:meta", tags, body, false)))),
            );
            for bad in ["human:owner", "human:OWNER", "human"] {
                let err = check(bad).unwrap_err();
                assert_eq!(err.status, StatusCode::FORBIDDEN, "meta {bad}");
                assert_eq!(
                    err.message, "principal is not permitted in MultiUser mode",
                    "meta {bad}"
                );
            }
            assert_eq!(check("human:founder").unwrap(), ("owner".to_string(), false));
        }
        be.clear_nodes();

        // Populated `store_members` rejects unlisted `human:owner` and rejects
        // `human:OWNER` / bare `human` even when raw-seeded; an explicitly
        // rostered exact `human:owner` row is treated as an ordinary active owner.
        seed_member(&be, "human:founder", "owner", "active");
        for bad in ["human:owner", "human:OWNER", "human"] {
            let err = check(bad).unwrap_err();
            assert_eq!(err.status, StatusCode::FORBIDDEN, "unlisted {bad}");
            assert_eq!(
                err.message, "principal is not permitted in MultiUser mode",
                "unlisted {bad}"
            );
            seed_member(&be, bad, "owner", "active");
            if bad == "human:owner" {
                assert_eq!(check(bad).unwrap(), ("owner".to_string(), true));
            } else {
                let err = check(bad).unwrap_err();
                assert_eq!(err.status, StatusCode::FORBIDDEN, "seeded {bad}");
                assert_eq!(
                    err.message, "principal is not permitted in MultiUser mode",
                    "seeded {bad}"
                );
            }
        }
        assert_eq!(check("human:founder").unwrap(), ("owner".to_string(), true));
    }

    #[test]
    fn m3_2e_direct_verify_and_consume_directive_token_guards() {
        let uid = "44444444444444444444444444444444";
        let store =
            ScopedTokenStore::in_memory("inst_test", uid, ScopedTokenConfig::default()).unwrap();
        let be = NodeOverlayBackend::new();
        let ctx = |server_multi_user: bool| TokenStoreCtx {
            backend: &be,
            live_store_uid: uid,
            server_multi_user,
        };
        let is_consumed = |did: &str| {
            let g = lock_or_recover(&store.inner.state);
            g.db.directive_tokens
                .iter()
                .find(|d| d.directive_id == did)
                .unwrap()
                .consumed_at_ms
                .is_some()
        };
        let set_rec = |did: &str, init: &str, agent: &str| {
            let mut g = lock_or_recover(&store.inner.state);
            let rec = g
                .db
                .directive_tokens
                .iter_mut()
                .find(|d| d.directive_id == did)
                .unwrap();
            rec.initiating_principal = init.into();
            rec.agent_principal = agent.into();
        };

        let minted = store
            .mint_directive_token(
                ctx(false),
                &human_identity("human:owner", AuthScope::Owner),
                "agent:team",
                None,
                None,
            )
            .unwrap();
        let did = minted.directive_id.as_str();
        let dtok = minted.directive_token.as_str();

        // Raw `rec_init` checks with `server_multi_user = true` (empty roster, no `store:meta`).
        for (raw_init, expect_mu_msg) in [
            ("human:owner", true),
            ("human:OWNER", true),
            ("HUMAN:owner", false),
            ("human", false),
            ("agent:bot", false),
            ("store", false),
            ("role:owner", false),
            (" human:founder ", false),
        ] {
            set_rec(did, raw_init, "agent:team");
            let err = store
                .verify_and_consume_directive_token(ctx(true), "agent:team", dtok)
                .unwrap_err();
            assert_eq!(err.status, StatusCode::FORBIDDEN, "mu rec_init={raw_init:?}");
            if expect_mu_msg {
                assert_eq!(
                    err.message, "principal is not permitted in MultiUser mode",
                    "mu rec_init={raw_init:?}"
                );
            }
            assert!(!is_consumed(did), "mu rec_init={raw_init:?}");
        }

        // Non-human / non-canonical `rec_init` and non-agent `rec_agent` fail in SingleUser too.
        for raw_init in ["human", "agent:bot", "store", "role:owner", " human:founder "] {
            set_rec(did, raw_init, "agent:team");
            let err = store
                .verify_and_consume_directive_token(ctx(false), "agent:team", dtok)
                .unwrap_err();
            assert_eq!(err.status, StatusCode::FORBIDDEN, "su rec_init={raw_init:?}");
            assert!(!is_consumed(did), "su rec_init={raw_init:?}");
        }
        for raw_agent in ["human:alice", "human:owner", "human", "team", "store"] {
            set_rec(did, "human:founder", raw_agent);
            let err = store
                .verify_and_consume_directive_token(ctx(true), raw_agent, dtok)
                .unwrap_err();
            assert_eq!(err.status, StatusCode::FORBIDDEN, "rec_agent={raw_agent:?}");
            assert!(!is_consumed(did), "rec_agent={raw_agent:?}");
        }

        // Node revocation, deleted agent tombstone, and transient read errors (including `store:meta`).
        set_rec(did, "human:owner", "agent:team");
        be.set_node(
            "agent:team",
            Ok(StoreReadResult::Node(Some(mk_node("agent:team", &[], json!({}), true)))),
        );
        let err = store
            .verify_and_consume_directive_token(ctx(false), "agent:team", dtok)
            .unwrap_err();
        assert_eq!(err.status, StatusCode::FORBIDDEN);
        assert!(!is_consumed(did));

        for fault_id in ["store:meta", "human:owner", "agent:team"] {
            be.clear_nodes();
            be.set_node(fault_id, Err("secret-backend-err".into()));
            let err = store
                .verify_and_consume_directive_token(ctx(false), "agent:team", dtok)
                .unwrap_err();
            assert_eq!(err.status, StatusCode::INTERNAL_SERVER_ERROR, "fault {fault_id}");
            assert_eq!(err.message, "internal server error", "fault {fault_id}");
            assert!(!is_consumed(did), "fault {fault_id}");
        }
        be.clear_nodes();
        be.set_node(
            "human:owner",
            Ok(StoreReadResult::Node(Some(mk_node(
                "human:owner",
                &["role:revoked"],
                json!({}),
                true,
            )))),
        );
        assert_eq!(
            store
                .verify_and_consume_directive_token(ctx(false), "agent:team", dtok)
                .unwrap(),
            ("human:owner".to_string(), None)
        );
        assert!(is_consumed(did));
        be.clear_nodes();

        // Populated `store_members`: direct owned-agent controller & `agent:owner--bot` checks.
        seed_member(&be, "human:founder", "owner", "active");
        seed_member(&be, "human:bob", "member", "active");
        seed_member(&be, "human:OWNER", "owner", "active");
        let bob_dir = store
            .mint_directive_token(
                ctx(true),
                &human_identity("human:founder", AuthScope::Owner),
                "agent:bob--bot",
                None,
                None,
            )
            .unwrap();
        let bdid = bob_dir.directive_id.as_str();
        let btok = bob_dir.directive_token.as_str();

        set_rec(bdid, "human:founder", "agent:owner--bot");
        let owner_ctrl_err = store
            .verify_and_consume_directive_token(ctx(false), "agent:owner--bot", btok)
            .unwrap_err();
        assert_eq!(owner_ctrl_err.status, StatusCode::FORBIDDEN);
        assert_eq!(
            owner_ctrl_err.message,
            "principal is not permitted in MultiUser mode"
        );
        assert!(!is_consumed(bdid));

        set_rec(bdid, "human:founder", "agent:bob--bot");
        for (role, status) in [
            ("guest", "active"),
            ("member", "suspended"),
            ("member", "revoked"),
            ("wizard", "active"),
        ] {
            seed_member(&be, "human:bob", role, status);
            let err = store
                .verify_and_consume_directive_token(ctx(true), "agent:bob--bot", btok)
                .unwrap_err();
            assert_eq!(err.status, StatusCode::FORBIDDEN, "ctrl {role}/{status}");
            assert!(!is_consumed(bdid), "ctrl {role}/{status}");
        }
        be.commit(
            &[],
            &[CommitOp::TableDelete {
                table: STORE_MEMBERS_TABLE.into(),
                pk: SqlVal::Text("human:bob".into()),
                actor: "store".into(),
                silent: false,
            }],
        )
        .unwrap();
        let removed_err = store
            .verify_and_consume_directive_token(ctx(true), "agent:bob--bot", btok)
            .unwrap_err();
        assert_eq!(removed_err.status, StatusCode::FORBIDDEN);
        assert!(!is_consumed(bdid));

        seed_member(&be, "human:bob", "member", "active");
        be.set_node(
            "human:bob",
            Ok(StoreReadResult::Node(Some(mk_node(
                "human:bob",
                &[" STATUS:SUSPENDED "],
                json!({}),
                false,
            )))),
        );
        let rev_err = store
            .verify_and_consume_directive_token(ctx(true), "agent:bob--bot", btok)
            .unwrap_err();
        assert_eq!(rev_err.status, StatusCode::FORBIDDEN);
        assert!(!is_consumed(bdid));

        be.set_node("human:bob", Ok(StoreReadResult::Nodes(Vec::new())));
        let unexp_err = store
            .verify_and_consume_directive_token(ctx(true), "agent:bob--bot", btok)
            .unwrap_err();
        assert_eq!(unexp_err.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(unexp_err.message, "internal server error");
        assert!(!is_consumed(bdid));

        be.clear_nodes();
        assert_eq!(
            store
                .verify_and_consume_directive_token(ctx(true), "agent:bob--bot", btok)
                .unwrap(),
            ("human:founder".to_string(), None)
        );
        assert!(is_consumed(bdid));
    }

    #[test]
    fn m3_2e_direct_mint_directive_and_child_guards() {
        let uid = "55555555555555555555555555555555";
        let store =
            ScopedTokenStore::in_memory("inst_test", uid, ScopedTokenConfig::default()).unwrap();
        let be = NodeOverlayBackend::new();
        let ctx = |server_multi_user: bool| TokenStoreCtx {
            backend: &be,
            live_store_uid: uid,
            server_multi_user,
        };
        let assert_empty = || {
            let g = lock_or_recover(&store.inner.state);
            assert!(g.db.families.is_empty());
            assert!(g.db.access_tokens.is_empty());
            assert!(g.db.directive_tokens.is_empty());
        };

        // `server_multi_user = true` and `store:meta`-only MultiUser reject default/bare humans.
        for (label, server_mu, meta_mu) in [("server_mu", true, false), ("meta_mu", false, true)] {
            be.clear_nodes();
            if meta_mu {
                be.set_node(
                    "store:meta",
                    Ok(StoreReadResult::Node(Some(mk_node(
                        "store:meta",
                        &[],
                        json!({ "tenancy": "multi_user" }),
                        false,
                    )))),
                );
            }
            for bad in ["human:owner", "human:OWNER", "human"] {
                let id = human_identity(bad, AuthScope::Owner);
                let derr = store
                    .mint_directive_token(ctx(server_mu), &id, "agent:team", None, None)
                    .unwrap_err();
                assert_eq!(derr.status, StatusCode::FORBIDDEN, "{label} dir {bad}");
                assert_eq!(derr.message, "principal is not permitted in MultiUser mode");
                let cerr = store
                    .mint_child_agent_token(ctx(server_mu), &id, "agent:owner--bot", None, None)
                    .unwrap_err();
                assert_eq!(cerr.status, StatusCode::FORBIDDEN, "{label} child {bad}");
                assert_eq!(cerr.message, "principal is not permitted in MultiUser mode");
                assert_empty();
            }
        }

        // Revoked issuer/parent and node read errors fail closed in both modes.
        for server_mu in [false, true] {
            be.clear_nodes();
            be.set_node(
                "human:founder",
                Ok(StoreReadResult::Node(Some(mk_node(
                    "human:founder",
                    &[" DISABLED "],
                    json!({}),
                    false,
                )))),
            );
            be.set_node(
                "human:alice",
                Ok(StoreReadResult::Node(Some(mk_node(
                    "human:alice",
                    &["Role:Revoked"],
                    json!({}),
                    false,
                )))),
            );
            let derr = store
                .mint_directive_token(
                    ctx(server_mu),
                    &human_identity("human:founder", AuthScope::Owner),
                    "agent:team",
                    None,
                    None,
                )
                .unwrap_err();
            assert_eq!(derr.status, StatusCode::FORBIDDEN, "mu={server_mu} revoked issuer");
            let cerr = store
                .mint_child_agent_token(
                    ctx(server_mu),
                    &human_identity("human:alice", AuthScope::Peer),
                    "agent:alice--w1",
                    None,
                    None,
                )
                .unwrap_err();
            assert_eq!(cerr.status, StatusCode::FORBIDDEN, "mu={server_mu} revoked parent");
            assert_empty();

            be.set_node("human:founder", Err("secret-issuer-err".into()));
            be.set_node("human:alice", Err("secret-parent-err".into()));
            let derr = store
                .mint_directive_token(
                    ctx(server_mu),
                    &human_identity("human:founder", AuthScope::Owner),
                    "agent:team",
                    None,
                    None,
                )
                .unwrap_err();
            assert_eq!(derr.status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(derr.message, "internal server error");
            let cerr = store
                .mint_child_agent_token(
                    ctx(server_mu),
                    &human_identity("human:alice", AuthScope::Peer),
                    "agent:alice--w1",
                    None,
                    None,
                )
                .unwrap_err();
            assert_eq!(cerr.status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(cerr.message, "internal server error");
            assert_empty();
        }

        // Populated `store_members` rejects unlisted `human:owner` and raw-seeded
        // `human:OWNER` / bare `human` issuer/parent and `agent:owner--bot` target
        // controller; once exact `human:owner` is explicitly rostered, minting succeeds.
        be.clear_nodes();
        seed_member(&be, "human:founder", "owner", "active");
        for bad in ["human:owner", "human:OWNER", "human"] {
            if bad != "human:owner" {
                seed_member(&be, bad, "owner", "active");
            }
            let id = human_identity(bad, AuthScope::Owner);
            let derr = store
                .mint_directive_token(ctx(false), &id, "agent:team", None, None)
                .unwrap_err();
            assert_eq!(derr.status, StatusCode::FORBIDDEN, "populated dir {bad}");
            assert_eq!(derr.message, "principal is not permitted in MultiUser mode");
            let cerr = store
                .mint_child_agent_token(ctx(false), &id, "agent:owner--bot", None, None)
                .unwrap_err();
            assert_eq!(cerr.status, StatusCode::FORBIDDEN, "populated child {bad}");
            assert_eq!(cerr.message, "principal is not permitted in MultiUser mode");
        }
        let ctrl_err = store
            .mint_directive_token(
                ctx(false),
                &human_identity("human:founder", AuthScope::Owner),
                "agent:owner--bot",
                None,
                None,
            )
            .unwrap_err();
        assert_eq!(ctrl_err.status, StatusCode::FORBIDDEN);
        assert_eq!(ctrl_err.message, "principal is not permitted in MultiUser mode");
        assert_empty();
        seed_member(&be, "human:owner", "owner", "active");
        let owner_id = human_identity("human:owner", AuthScope::Owner);
        assert!(store
            .mint_directive_token(ctx(false), &owner_id, "agent:team", None, None)
            .is_ok());
    }

    #[test]
    fn require_active_owner_or_admin_enforces_credential_ceiling_and_unseeded_sso() {
        use crate::device_auth::DeviceScope;

        let be = NodeOverlayBackend::new();
        let mk_human = |raw: &str,
                        scope: AuthScope,
                        ds: Option<DeviceScope>,
                        mode: Option<TokenAccessMode>,
                        sso: bool| {
            let mut id = human_identity(raw, scope);
            id.device_scope = ds;
            id.token_mode = mode;
            id.is_external_sso = sso;
            id
        };

        // Pre-read rejections: Principal::Agent, ReadOnly scope, token_mode Ro, and
        // device_scope ReadOnly/Peer (even when paired with AuthScope::Owner) -> 403, 0 reads.
        let mut pre_read_denied = vec![
            (
                "agent-owner",
                AuthenticatedIdentity::new(
                    Principal::Agent("agent:bot".into()),
                    AuthScope::Owner,
                    AuthTransport::Bearer,
                ),
            ),
            (
                "agent-peer",
                AuthenticatedIdentity::new(
                    Principal::Agent("agent:alice--w1".into()),
                    AuthScope::Peer,
                    AuthTransport::Bearer,
                ),
            ),
            (
                "scope-ro",
                mk_human("human:alice", AuthScope::ReadOnly, None, None, false),
            ),
            (
                "owner-token-ro",
                mk_human(
                    "human:alice",
                    AuthScope::Owner,
                    None,
                    Some(TokenAccessMode::Ro),
                    false,
                ),
            ),
            (
                "owner-dev-ro",
                mk_human(
                    "human:alice",
                    AuthScope::Owner,
                    Some(DeviceScope::ReadOnly),
                    None,
                    false,
                ),
            ),
            (
                "owner-dev-peer",
                mk_human(
                    "human:alice",
                    AuthScope::Owner,
                    Some(DeviceScope::Peer),
                    None,
                    false,
                ),
            ),
            (
                "peer-dev-peer",
                mk_human(
                    "human:adm",
                    AuthScope::Peer,
                    Some(DeviceScope::Peer),
                    None,
                    false,
                ),
            ),
            (
                "peer-token-ro",
                mk_human(
                    "human:adm",
                    AuthScope::Peer,
                    Some(DeviceScope::Full),
                    Some(TokenAccessMode::Ro),
                    false,
                ),
            ),
        ];
        be.set_node("store:meta", Err("must-not-be-read".into()));
        for (label, id) in pre_read_denied.drain(..) {
            for server_mu in [false, true] {
                be.reset_reads();
                let err = require_active_owner_or_admin(
                    &be,
                    server_mu,
                    &id,
                    "role denied",
                    Some("scope denied"),
                )
                .unwrap_err();
                assert_eq!(err.status, StatusCode::FORBIDDEN, "{label} mu={server_mu}");
                assert_eq!(be.reads(), 0, "{label} mu={server_mu} must do 0 backend reads");
            }
        }
        be.clear_nodes();

        // SingleUser (`!has_members && !effective_mu`): `human:owner` (including SSO) passes,
        // and non-owner scope preserves `scope_denied_reason` fallback.
        for sso in [false, true] {
            let id = mk_human("human:owner", AuthScope::Owner, Some(DeviceScope::Owner), None, sso);
            assert_eq!(
                require_active_owner_or_admin(&be, false, &id, "role denied", None).unwrap(),
                ("owner".to_string(), false),
                "SingleUser sso={sso}"
            );
        }
        let su_peer = mk_human("human:alice", AuthScope::Peer, None, None, false);
        let e_none =
            require_active_owner_or_admin(&be, false, &su_peer, "role denied", None).unwrap_err();
        assert_eq!((e_none.status, e_none.message.as_str()), (StatusCode::FORBIDDEN, "permission denied"));
        let e_some = require_active_owner_or_admin(
            &be,
            false,
            &su_peer,
            "role denied",
            Some("custom scope denied"),
        )
        .unwrap_err();
        assert_eq!(
            (e_some.status, e_some.message.as_str()),
            (StatusCode::FORBIDDEN, "custom scope denied")
        );

        // `server_multi_user = true` rejects `human:owner` even with absent `store:meta`
        // (and short-circuits past a faulting `store:meta`), while `!server_multi_user`
        // returns sanitized 500 on `store:meta` read error.
        for bad in ["human:owner", "human:OWNER", "human"] {
            let id = human_identity(bad, AuthScope::Owner);
            let err =
                require_active_owner_or_admin(&be, true, &id, "role denied", None).unwrap_err();
            assert_eq!(err.status, StatusCode::FORBIDDEN, "server_mu {bad}");
            assert_eq!(err.message, "principal is not permitted in MultiUser mode");
        }
        be.set_node("store:meta", Err("secret-meta-fault".into()));
        let fault_err = require_active_owner_or_admin(
            &be,
            false,
            &human_identity("human:founder", AuthScope::Owner),
            "role denied",
            None,
        )
        .unwrap_err();
        assert_eq!(fault_err.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(fault_err.message, "internal server error");
        assert_eq!(
            require_active_owner_or_admin(
                &be,
                true,
                &human_identity("human:founder", AuthScope::Owner),
                "role denied",
                None,
            )
            .unwrap(),
            ("owner".to_string(), false)
        );

        // Unseeded `MultiUser` rejects external SSO (both Owner and Peer scope) with
        // `NOT_ACTIVE_MEMBER_REASON` before checking `scope.is_owner()`, while keeping
        // non-SSO `human:founder` Owner bootstrap and non-SSO Peer `scope_denied_reason`.
        for (label, server_mu, meta_mu) in [("server_mu", true, false), ("meta_mu", false, true)] {
            be.clear_nodes();
            if meta_mu {
                be.set_node(
                    "store:meta",
                    Ok(StoreReadResult::Node(Some(mk_node(
                        "store:meta",
                        &[],
                        json!({ "tenancy": "multi_user" }),
                        false,
                    )))),
                );
            }
            for scope in [AuthScope::Owner, AuthScope::Peer] {
                let sso_id = mk_human("human:founder", scope, Some(DeviceScope::Full), None, true);
                let err = require_active_owner_or_admin(
                    &be,
                    server_mu,
                    &sso_id,
                    "role denied",
                    Some("custom scope denied"),
                )
                .unwrap_err();
                assert_eq!(err.status, StatusCode::FORBIDDEN, "{label} {scope:?}");
                assert_eq!(err.message, NOT_ACTIVE_MEMBER_REASON, "{label} {scope:?}");
            }
            let founder = mk_human("human:founder", AuthScope::Owner, None, None, false);
            assert_eq!(
                require_active_owner_or_admin(&be, server_mu, &founder, "role denied", None)
                    .unwrap(),
                ("owner".to_string(), false),
                "{label} founder"
            );
            let peer_err = require_active_owner_or_admin(
                &be,
                server_mu,
                &su_peer,
                "role denied",
                Some("custom scope denied"),
            )
            .unwrap_err();
            assert_eq!(
                (peer_err.status, peer_err.message.as_str()),
                (StatusCode::FORBIDDEN, "custom scope denied"),
                "{label} non-sso peer"
            );
        }

        // Populated `store_members`: active `owner` needs `AuthScope::Owner`; active `admin`
        // passes on non-restricted `Peer` (and `Owner`) credentials; restricted ceilings stay 403.
        be.clear_nodes();
        seed_member(&be, "human:alice", "owner", "active");
        seed_member(&be, "human:adm", "admin", "active");
        for ds in [None, Some(DeviceScope::Full), Some(DeviceScope::Owner)] {
            for mode in [None, Some(TokenAccessMode::Rw)] {
                let owner_ok = mk_human("human:alice", AuthScope::Owner, ds, mode, true);
                assert!(!owner_ok.has_peer_or_ro_ceiling());
                assert_eq!(
                    require_active_owner_or_admin(&be, true, &owner_ok, "role denied", None)
                        .unwrap(),
                    ("owner".to_string(), true),
                    "owner ok ds={ds:?} mode={mode:?}"
                );
                let owner_peer = mk_human("human:alice", AuthScope::Peer, ds, mode, false);
                let err =
                    require_active_owner_or_admin(&be, true, &owner_peer, "role denied", None)
                        .unwrap_err();
                assert_eq!(err.status, StatusCode::FORBIDDEN, "owner peer ds={ds:?} mode={mode:?}");
                assert_eq!(err.message, "owner-scoped credential required");

                let adm_ok = mk_human("human:adm", AuthScope::Peer, ds, mode, true);
                assert_eq!(
                    require_active_owner_or_admin(&be, true, &adm_ok, "role denied", None).unwrap(),
                    ("admin".to_string(), true),
                    "admin ok ds={ds:?} mode={mode:?}"
                );
            }
        }
    }

    #[test]
    fn mint_directive_and_child_reject_unseeded_sso_and_directive_ceiling() {
        use crate::device_auth::DeviceScope;

        let uid = "66666666666666666666666666666666";
        let store =
            ScopedTokenStore::in_memory("inst_test", uid, ScopedTokenConfig::default()).unwrap();
        let be = NodeOverlayBackend::new();
        let ctx = |server_multi_user: bool| TokenStoreCtx {
            backend: &be,
            live_store_uid: uid,
            server_multi_user,
        };

        // `mint_directive_token` rejects `has_peer_or_ro_ceiling()` even with `AuthScope::Owner`.
        for (ds, mode) in [
            (Some(DeviceScope::Peer), None),
            (Some(DeviceScope::ReadOnly), None),
            (None, Some(TokenAccessMode::Ro)),
            (Some(DeviceScope::Full), Some(TokenAccessMode::Ro)),
        ] {
            let mut issuer = human_identity("human:founder", AuthScope::Owner);
            issuer.device_scope = ds;
            issuer.token_mode = mode;
            assert!(issuer.has_peer_or_ro_ceiling());
            be.reset_reads();
            let err = store
                .mint_directive_token(ctx(false), &issuer, "agent:team", None, None)
                .unwrap_err();
            assert_eq!(err.status, StatusCode::FORBIDDEN, "ds={ds:?} mode={mode:?}");
            assert_eq!(be.reads(), 0, "ds={ds:?} mode={mode:?}");
        }

        // Unseeded `MultiUser` rejects external SSO in both `mint_directive_token` and
        // `mint_child_agent_token`, while non-SSO `human:founder` succeeds.
        for (label, server_mu, meta_mu) in [("server_mu", true, false), ("meta_mu", false, true)] {
            be.clear_nodes();
            if meta_mu {
                be.set_node(
                    "store:meta",
                    Ok(StoreReadResult::Node(Some(mk_node(
                        "store:meta",
                        &[],
                        json!({ "profile": "shared" }),
                        false,
                    )))),
                );
            }
            let mut sso_owner = human_identity("human:founder", AuthScope::Owner);
            sso_owner.is_external_sso = true;
            let derr = store
                .mint_directive_token(ctx(server_mu), &sso_owner, "agent:team", None, None)
                .unwrap_err();
            assert_eq!(derr.status, StatusCode::FORBIDDEN, "{label} dir");
            assert_eq!(derr.message, NOT_ACTIVE_MEMBER_REASON, "{label} dir");

            for scope in [AuthScope::Owner, AuthScope::Peer, AuthScope::ReadOnly] {
                let mut sso_parent = human_identity("human:alice", scope);
                sso_parent.is_external_sso = true;
                let cerr = store
                    .mint_child_agent_token(
                        ctx(server_mu),
                        &sso_parent,
                        "agent:alice--w1",
                        None,
                        None,
                    )
                    .unwrap_err();
                assert_eq!(cerr.status, StatusCode::FORBIDDEN, "{label} child {scope:?}");
                assert_eq!(cerr.message, NOT_ACTIVE_MEMBER_REASON, "{label} child {scope:?}");
            }

            let founder = human_identity("human:founder", AuthScope::Owner);
            assert!(store
                .mint_directive_token(ctx(server_mu), &founder, "agent:team", None, None)
                .is_ok());
            assert!(store
                .mint_child_agent_token(ctx(server_mu), &founder, "agent:founder--w1", None, None)
                .is_ok());
        }

        // SingleUser external SSO stays allowed, and populated `Peer` / `Ro` child minting stays intact.
        be.clear_nodes();
        let mut su_sso = human_identity("human:owner", AuthScope::Owner);
        su_sso.is_external_sso = true;
        assert!(store
            .mint_directive_token(ctx(false), &su_sso, "agent:team", None, None)
            .is_ok());
        let mut su_sso_alice = human_identity("human:alice", AuthScope::Peer);
        su_sso_alice.is_external_sso = true;
        assert!(store
            .mint_child_agent_token(ctx(false), &su_sso_alice, "agent:alice--w1", None, None)
            .is_ok());

        seed_member(&be, "human:alice", "owner", "active");
        let mut peer_parent = human_identity("human:alice", AuthScope::Peer);
        peer_parent.device_scope = Some(DeviceScope::Peer);
        peer_parent.is_external_sso = true;
        let peer_child = store
            .mint_child_agent_token(
                ctx(true),
                &peer_parent,
                "agent:alice--peer",
                Some(TokenAccessMode::Rw),
                None,
            )
            .unwrap();
        assert_eq!(peer_child.mode, TokenAccessMode::Rw);

        let mut ro_parent = human_identity("human:alice", AuthScope::ReadOnly);
        ro_parent.token_mode = Some(TokenAccessMode::Ro);
        ro_parent.device_scope = Some(DeviceScope::ReadOnly);
        let ro_child = store
            .mint_child_agent_token(
                ctx(true),
                &ro_parent,
                "agent:alice--ro",
                Some(TokenAccessMode::Ro),
                None,
            )
            .unwrap();
        assert_eq!(ro_child.mode, TokenAccessMode::Ro);
    }

    fn make_test_app_state(
        store: Store,
        scoped_tokens: ScopedTokenStore,
        invites: crate::invites::InviteStore,
    ) -> AppState {
        use crate::config::{ServerRole, StoreHttpConfig};
        use std::sync::{atomic::AtomicU16, Arc};
        let config = StoreHttpConfig::default();
        AppState {
            store,
            server_auth: StoreServerAuth::default().with_multi_user(true),
            auth_backend: Arc::new(crate::auth::DigestTokenAuthBackend::new("inst_unscoped")),
            device_auth: None,
            scoped_tokens,
            invites,
            tailscale_bin: None,
            bound_port: Arc::new(AtomicU16::new(0)),
            op_renew_handler: None,
            exchange_secret: [0x11u8; 32],
            scope_token_secret: Arc::new(zeroize::Zeroizing::new([0x22u8; 32])),
            role: ServerRole::store(),
            display_name: None,
            server_version: "test".into(),
            min_protocol_version: 1,
            extra_capabilities: Arc::new(Vec::new()),
            boot_id: "boot_test".into(),
            rev_epoch: "rev_test".into(),
            rev_state_dir: None,
            sse_hub: Arc::new(crate::sse::SseHub::new(16, 16)),
            trace_hub: Arc::new(crate::traces::TraceHub::new(&config.traces)),
            relay_hub: Arc::new(crate::relay::RelayHub::new()),
            push: None,
            oidc: None,
            loopback_auto_bearer: false,
            shutdown: tokio_util::sync::CancellationToken::new(),
            config: Arc::new(config),
        }
    }

    #[tokio::test]
    async fn token_invite_and_revoke_handlers_reject_scoped_store_directly() {
        use crate::invites::{
            handle_create_invite, handle_list_invites, handle_revoke_invite, CreateInviteInput,
            CreateInviteReq, InviteStore,
        };
        use crate::scoped_tokens::{
            handle_list_tokens, handle_mint_child_token, handle_mint_directive_token,
            handle_mint_token, handle_revoke_scoped_token, MintChildTokenReq,
            MintDirectiveTokenReq, MintTokenReq,
        };
        use axum::{http::HeaderMap, Json};
        use std::sync::Arc;

        const UNSCOPED_MSG: &str = "route is unavailable with a scope token";

        let backend = Arc::new(MemoryBackend::new());
        seed_member(backend.as_ref(), "human:alice", "owner", "active");
        seed_member(backend.as_ref(), "human:bob", "member", "active");
        let store = Store::from_backend(backend.clone());
        let uid = store.sync_meta().unwrap().store_uid;
        let scoped_tokens =
            ScopedTokenStore::in_memory("inst_unscoped", &uid, ScopedTokenConfig::default())
                .unwrap();
        let existing_tok = scoped_tokens
            .issue_member_tokens("human:bob", "member", TokenAccessMode::Rw, None)
            .unwrap();
        let invites = InviteStore::in_memory(&uid).unwrap();
        let existing_inv = invites
            .create_invite(CreateInviteInput {
                role: "member".into(),
                ttl_secs: 3600,
                max_uses: 1,
                allowed_domain: None,
                bound_principal: None,
                label: None,
                base_url: None,
                created_by: "human:alice".into(),
            })
            .unwrap();
        let state = make_test_app_state(store.clone(), scoped_tokens.clone(), invites.clone());
        let session =
            StoreSessionAuth::for_principal(state.server_auth.clone(), "human:alice").unwrap();
        let auth = AuthContext {
            identity: human_identity("human:alice", AuthScope::Owner),
            session,
            scoped_store: Some(store),
        };
        let assert_unscoped = |label: &str, res: Result<Response, ApiError>| {
            let err = res.expect_err(label);
            assert_eq!(err.status, StatusCode::FORBIDDEN, "{label}");
            assert_eq!(err.message, UNSCOPED_MSG, "{label}");
        };

        let mint_req: MintTokenReq =
            serde_json::from_value(json!({ "principal": "human:alice", "mode": "rw" })).unwrap();
        assert_unscoped(
            "handle_mint_token",
            handle_mint_token(
                State(state.clone()),
                Extension(auth.clone()),
                HeaderMap::new(),
                Ok(Json(mint_req)),
            )
            .await,
        );
        assert_unscoped(
            "handle_list_tokens",
            handle_list_tokens(State(state.clone()), Extension(auth.clone())).await,
        );
        let child_req: MintChildTokenReq =
            serde_json::from_value(json!({ "agent_principal": "agent:alice--w1" })).unwrap();
        assert_unscoped(
            "handle_mint_child_token",
            handle_mint_child_token(
                State(state.clone()),
                Extension(auth.clone()),
                HeaderMap::new(),
                Ok(Json(child_req)),
            )
            .await,
        );
        let dir_req: MintDirectiveTokenReq =
            serde_json::from_value(json!({ "agent_principal": "agent:team" })).unwrap();
        assert_unscoped(
            "handle_mint_directive_token",
            handle_mint_directive_token(
                State(state.clone()),
                Extension(auth.clone()),
                HeaderMap::new(),
                Ok(Json(dir_req)),
            )
            .await,
        );
        assert_unscoped(
            "handle_revoke_scoped_token",
            handle_revoke_scoped_token(
                State(state.clone()),
                Extension(auth.clone()),
                AxumPath(existing_tok.token_id.clone()),
            )
            .await,
        );
        assert_unscoped(
            "handle_revoke_member",
            handle_revoke_member(
                State(state.clone()),
                Extension(auth.clone()),
                AxumPath("human:bob".into()),
            )
            .await,
        );
        let inv_req: CreateInviteReq =
            serde_json::from_value(json!({ "role": "member" })).unwrap();
        assert_unscoped(
            "handle_create_invite",
            handle_create_invite(
                State(state.clone()),
                Extension(auth.clone()),
                None,
                HeaderMap::new(),
                Ok(Json(inv_req)),
            )
            .await,
        );
        assert_unscoped(
            "handle_list_invites",
            handle_list_invites(State(state.clone()), Extension(auth.clone())).await,
        );
        assert_unscoped(
            "handle_revoke_invite",
            handle_revoke_invite(
                State(state),
                Extension(auth),
                AxumPath(existing_inv.invite_id.clone()),
            )
            .await,
        );

        let toks = scoped_tokens.list_token_summaries(None).unwrap();
        assert_eq!(toks.len(), 1);
        assert!(toks[0].revoked_at_ms.is_none());
        assert!(lock_or_recover(&scoped_tokens.inner.state)
            .db
            .directive_tokens
            .is_empty());
        let invs = invites.list_invites().unwrap();
        assert_eq!(invs.len(), 1);
        assert!(invs[0].revoked_at_ms.is_none());
        assert_eq!(
            lookup_store_member_row(backend.as_ref(), "human:bob").unwrap(),
            Some(("member".into(), "active".into()))
        );
    }

    #[tokio::test]
    async fn scoped_token_device_scope_ratchet_and_direct_ceiling_guards() {
        use crate::device_auth::DeviceScope;
        use crate::scoped_tokens::handle_list_tokens;
        use std::sync::{atomic::{AtomicI64, Ordering}, Arc};
        use TokenAccessMode::{Ro, Rw};

        let now = Arc::new(AtomicI64::new(1_700_000_000_000));
        let clock_ref = Arc::clone(&now);
        let be = Arc::new(MemoryBackend::new());
        seed_member(be.as_ref(), "human:alice", "owner", "active");
        seed_member(be.as_ref(), "human:bob", "member", "active");
        let store = Store::from_backend(be.clone());
        let uid = store.sync_meta().unwrap().store_uid;
        let st = ScopedTokenStore::in_memory_with_clock(
            "inst_ceil",
            &uid,
            ScopedTokenConfig::default(),
            Arc::new(move || clock_ref.load(Ordering::SeqCst)),
        )
        .unwrap();
        let auth_tok = |tok: &str| {
            let (st, cred) = (st.clone(), AuthCredential::Bearer(tok.to_string().into()));
            async move { st.authenticate(&cred).await }
        };
        let ctx = |mu: bool| TokenStoreCtx {
            backend: be.as_ref(),
            live_store_uid: &uid,
            server_multi_user: mu,
        };

        // HumanAccess (incl. mixed-case stored role) and ChildAgentAccess device_scope mapping.
        for (role, mode, exp_scope, exp_ds, exp_ceil) in [
            ("owner", Rw, AuthScope::Owner, DeviceScope::Owner, false),
            ("owner", Ro, AuthScope::ReadOnly, DeviceScope::ReadOnly, true),
            ("admin", Rw, AuthScope::Peer, DeviceScope::Full, false),
            ("admin", Ro, AuthScope::ReadOnly, DeviceScope::ReadOnly, true),
            ("member", Rw, AuthScope::Peer, DeviceScope::Peer, true),
            ("member", Ro, AuthScope::ReadOnly, DeviceScope::ReadOnly, true),
            ("guest", Rw, AuthScope::ReadOnly, DeviceScope::ReadOnly, true),
        ] {
            let p = st.issue_member_tokens("human:alice", role, mode, None).unwrap();
            if role == "admin" && mode == Rw {
                let mut g = lock_or_recover(&st.inner.state);
                g.db.families.iter_mut().find(|f| f.family_id == p.family_id).unwrap().role =
                    " ADMIN ".into();
            }
            let id = auth_tok(&p.access_token).await.unwrap();
            assert_eq!((id.scope, id.device_scope), (exp_scope, Some(exp_ds)), "{role}/{mode:?}");
            assert_eq!(id.has_peer_or_ro_ceiling(), exp_ceil, "{role}/{mode:?}");
            assert!(!id.from_device_auth && id.is_scoped_token, "{role}/{mode:?}");
        }
        let own_p = st.issue_member_tokens("human:alice", "owner", Rw, None).unwrap();
        let own_id = auth_tok(&own_p.access_token).await.unwrap();
        for (mode, exp_scope, exp_ds) in [
            (Rw, AuthScope::Peer, DeviceScope::Peer),
            (Ro, AuthScope::ReadOnly, DeviceScope::ReadOnly),
        ] {
            let ch = st.mint_child_agent_token(ctx(true), &own_id, "w1", Some(mode), None).unwrap();
            let cid = auth_tok(&ch.access_token).await.unwrap();
            assert_eq!((cid.scope, cid.device_scope, cid.from_device_auth), (exp_scope, Some(exp_ds), false));
        }

        // Demotion ratchet (owner -> admin -> owner, owner/member -> guest) and invalid fam.role.
        seed_member(be.as_ref(), "human:alice", "admin", "active");
        let r1 = st.refresh_member_tokens(be.as_ref(), &uid, &own_p.refresh_token, None, None).unwrap();
        assert_eq!((r1.role.as_str(), r1.mode), ("admin", Rw));
        for tok in [&own_p.access_token, &r1.access_token] {
            let id = auth_tok(tok).await.unwrap();
            assert_eq!((id.scope, id.device_scope), (AuthScope::Peer, Some(DeviceScope::Full)));
        }
        seed_member(be.as_ref(), "human:alice", "owner", "active");
        let r2 = st.refresh_member_tokens(be.as_ref(), &uid, &r1.refresh_token, None, None).unwrap();
        assert_eq!(r2.role, "admin");
        for start in ["owner", "member"] {
            seed_member(be.as_ref(), "human:alice", start, "active");
            let p = st.issue_member_tokens("human:alice", start, Rw, None).unwrap();
            let pid = auth_tok(&p.access_token).await.unwrap();
            let ch = st.mint_child_agent_token(ctx(true), &pid, "wg", Some(Rw), None).unwrap();
            seed_member(be.as_ref(), "human:alice", "guest", "active");
            let rg = st.refresh_member_tokens(be.as_ref(), &uid, &p.refresh_token, None, None).unwrap();
            assert_eq!((rg.role.as_str(), rg.mode), ("guest", Ro), "{start}");
            let old_id = auth_tok(&p.access_token).await.unwrap();
            assert_eq!((old_id.scope, old_id.device_scope), (AuthScope::ReadOnly, Some(DeviceScope::ReadOnly)));
            assert_eq!(auth_tok(&ch.access_token).await.unwrap_err(), AuthError::Forbidden);
            seed_member(be.as_ref(), "human:alice", "owner", "active");
            let rp = st.refresh_member_tokens(be.as_ref(), &uid, &rg.refresh_token, None, None).unwrap();
            assert_eq!((rp.role.as_str(), rp.mode), ("guest", Ro), "{start} repromo");
        }
        let set_role = |fid: &str, role: &str| {
            let mut g = lock_or_recover(&st.inner.state);
            g.db.families.iter_mut().find(|f| f.family_id == fid).unwrap().role = role.into();
        };
        let bad = st.issue_member_tokens("human:alice", "member", Rw, None).unwrap();
        set_role(&bad.family_id, "wizard");
        let err = st.refresh_member_tokens(be.as_ref(), &uid, &bad.refresh_token, None, None).unwrap_err();
        assert_eq!((err.status, err.message.as_str()), (StatusCode::FORBIDDEN, "invalid store_members role"));
        let reason = |fid: &str| {
            lock_or_recover(&st.inner.state).db.families.iter()
                .find(|f| f.family_id == fid).unwrap().revoke_reason.clone()
        };
        assert_eq!(reason(&bad.family_id).as_deref(), Some("invalid_member_role"));
        // node_revoked runs before invalid stored fam.role; SingleUser !has_members preserves role.
        let rev_be = MemoryBackend::new();
        rev_be.commit(&[], &[CommitOp::PutNode {
            id: Some("human:alice".into()), tags: vec!["disabled".into()],
            owner: "store".into(), body: json!({}),
        }]).unwrap();
        let bad_rev = st.issue_member_tokens("human:alice", "member", Rw, None).unwrap();
        set_role(&bad_rev.family_id, "wizard");
        let err = st.refresh_member_tokens(&rev_be, &uid, &bad_rev.refresh_token, None, None).unwrap_err();
        assert_eq!((err.status, err.message.as_str()), (StatusCode::FORBIDDEN, "member_revoked"));
        assert_eq!(reason(&bad_rev.family_id).as_deref(), Some("member_revoked"));
        let su_p = st.issue_member_tokens("human:alice", "owner", Rw, None).unwrap();
        let su_r = st.refresh_member_tokens(&MemoryBackend::new(), &uid, &su_p.refresh_token, None, None).unwrap();
        assert_eq!((su_r.role.as_str(), su_r.mode), ("owner", Rw));

        // mint_child_agent_token: Ro ceilings on Owner scope and strict scoped-parent checks.
        for (ds, mode) in [(None, Some(Ro)), (Some(DeviceScope::ReadOnly), None)] {
            let mut p = human_identity("human:alice", AuthScope::Owner);
            p.device_scope = ds;
            p.token_mode = mode;
            assert_eq!(st.mint_child_agent_token(ctx(true), &p, "wr", Some(Rw), None).unwrap_err().status, StatusCode::FORBIDDEN);
            assert_eq!(st.mint_child_agent_token(ctx(true), &p, "wd", None, None).unwrap().mode, Ro);
        }
        let bob_p = st.issue_member_tokens("human:bob", "member", Rw, None).unwrap();
        let alice_ro = st.issue_member_tokens("human:alice", "owner", Ro, None).unwrap();
        let alice_guest = st.issue_member_tokens("human:alice", "guest", Ro, None).unwrap();
        let alice_exp = st.issue_member_tokens("human:alice", "owner", Rw, None).unwrap();
        let alice_fexp = st.issue_member_tokens("human:alice", "owner", Rw, None).unwrap();
        let alice_frev = st.issue_member_tokens("human:alice", "owner", Rw, None).unwrap();
        let alice_rw = st.issue_member_tokens("human:alice", "owner", Rw, None).unwrap();
        let alice_ch = st.mint_child_agent_token(ctx(true), &auth_tok(&alice_rw.access_token).await.unwrap(), "wc", Some(Rw), None).unwrap();
        {
            let mut g = lock_or_recover(&st.inner.state);
            let t = now.load(Ordering::SeqCst);
            g.db.access_tokens.iter_mut().find(|r| r.token_id == alice_exp.token_id).unwrap().expires_at_ms = t;
            g.db.families.iter_mut().find(|f| f.family_id == alice_fexp.family_id).unwrap().refresh_expires_at_ms = t;
            g.db.families.iter_mut().find(|f| f.family_id == alice_frev.family_id).unwrap().revoked_at_ms = Some(t);
        }
        let counts = || {
            let g = lock_or_recover(&st.inner.state);
            (g.db.families.len(), g.db.access_tokens.len())
        };
        let before = counts();
        for (label, sid, mode, exp_status) in [
            ("no-sid", None, Some(Ro), StatusCode::FORBIDDEN),
            ("other-principal", Some(bob_p.token_id.as_str()), Some(Ro), StatusCode::FORBIDDEN),
            ("child-parent", Some(alice_ch.token_id.as_str()), Some(Ro), StatusCode::FORBIDDEN),
            ("expired-parent", Some(alice_exp.token_id.as_str()), Some(Ro), StatusCode::UNAUTHORIZED),
            ("expired-fam", Some(alice_fexp.token_id.as_str()), Some(Ro), StatusCode::FORBIDDEN),
            ("revoked-fam", Some(alice_frev.token_id.as_str()), Some(Ro), StatusCode::FORBIDDEN),
            ("guest-fam", Some(alice_guest.token_id.as_str()), Some(Ro), StatusCode::FORBIDDEN),
            ("ro-parent-rw", Some(alice_ro.token_id.as_str()), Some(Rw), StatusCode::FORBIDDEN),
            ("ro-parent-default", Some(alice_ro.token_id.as_str()), None, StatusCode::FORBIDDEN),
        ] {
            let mut p = human_identity("human:alice", AuthScope::Owner);
            p.is_scoped_token = true;
            p.session_id = sid.map(str::to_string);
            let err = st.mint_child_agent_token(ctx(true), &p, "wx", mode, None).unwrap_err();
            assert_eq!(err.status, exp_status, "{label}: {}", err.message);
            assert_eq!(counts(), before, "{label}: must not insert family or token");
        }

        // handle_list_tokens and revoke_token_and_children restrict Owner with peer/ro ceiling or agent.
        let state = make_test_app_state(store, st.clone(), crate::invites::InviteStore::in_memory(&uid).unwrap());
        let mk_ctx = |who: &str, ds: Option<DeviceScope>, mode: Option<TokenAccessMode>| {
            let mut identity = AuthenticatedIdentity::new(Principal::parse(who).unwrap(), AuthScope::Owner, AuthTransport::Bearer);
            identity.device_scope = ds;
            identity.token_mode = mode;
            AuthContext {
                identity,
                session: StoreSessionAuth::for_principal(state.server_auth.clone(), who).unwrap(),
                scoped_store: None,
            }
        };
        for (who, ds, mode) in [
            ("human:alice", Some(DeviceScope::Peer), None),
            ("human:alice", Some(DeviceScope::ReadOnly), None),
            ("human:alice", None, Some(Ro)),
            ("agent:w1", None, None),
        ] {
            let actor = mk_ctx(who, ds, mode);
            let resp = handle_list_tokens(State(state.clone()), Extension(actor.clone())).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap()).unwrap();
            let items = body["tokens"].as_array().unwrap();
            assert!(items.iter().all(|t| t["principal"] == who || t["controller"] == who), "{who}/{ds:?}/{mode:?}");
            assert!(!items.iter().any(|t| t["token_id"] == bob_p.token_id), "{who}/{ds:?}/{mode:?}");
            assert_eq!(st.revoke_token_and_children(&bob_p.token_id, &actor).unwrap_err().status, StatusCode::FORBIDDEN);
        }
        assert_eq!(st.revoke_token_and_children(&alice_rw.token_id, &mk_ctx("human:alice", Some(DeviceScope::Peer), None)).unwrap(), 2);
        let full = mk_ctx("human:alice", Some(DeviceScope::Owner), Some(Rw));
        assert_eq!(st.revoke_token_and_children(&bob_p.token_id, &full).unwrap(), 1);
    }
}
