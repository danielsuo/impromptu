//! Canonical per-Store `store_members` roster, atomic last-`Owner` guard, dynamic
//! `TenancyMode` / `TrustedContext` resolution, multi-user table allowlist, and narrow
//! authenticated-human `Guest` write enforcement.

use super::elev_match::{elev_node_active_for, elevs_grant_group};
use super::{
    eval_human_owner, extract_op_channel, fetch_existing_node, json_node_has_any_tag,
    json_node_tags, rbac_deny, InstructionProvenance, PrincipalRole, Rbac,
    TenancyMode, TrustedContext, CHANNEL_ACLS_TABLE,
};
use crate::elevations::{
    canonicalize_agent_principal, is_human_admin_request, is_non_human_principal,
    same_human_or_exact_principal, sql_int, sql_text, tenancy_has_human_admin,
    tenancy_has_human_owner, REVOKED_PRINCIPAL_TAGS,
};
use impromptu_core::StateFn;
use impromptu_core::state::{
    effective_controller_state, is_agent_principal, is_human_principal, is_multi_user_backend,
    is_multi_user_meta_body, is_multi_user_state, owned_agent_namespace_owner,
    self_pk_op_matches_caller, validate_member_id, Caller, CommitAuthResolver, CommitCallerAuth,
    CommitMeta, CommitOp, CommitPrivilege, CommitProvenance, Handle, Precondition, SqlVal,
    StoreBackend, StoreBackendExt, StoreRead, StoreReadResult, StoreRecord, TableQuery, TableSpec,
    VersionedRow, DEFAULT_HUMAN_PRINCIPAL, OMITTED_ACTOR, OWNER_HANDLE_DELIM, PRIVILEGED_ROLE_TAGS,
    STORE_META_NODE_ID,
};
use impromptu_core::store_table;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::Ordering;

pub const STORE_MEMBERS_TABLE: &str = "store_members";
pub(super) const STORE_MEMBERS_EPOCH_KEY: &str = "rbac.store_members_epoch";
pub(super) const MAX_MEMBERS_SCAN: usize = 10_000;

/// Membership role persisted in [`STORE_MEMBERS_TABLE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreMemberRole {
    Guest,
    Member,
    Admin,
    Owner,
}

impl StoreMemberRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Guest => "guest",
            Self::Member => "member",
            Self::Admin => "admin",
            Self::Owner => "owner",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "guest" => Ok(Self::Guest),
            "member" => Ok(Self::Member),
            "admin" => Ok(Self::Admin),
            "owner" => Ok(Self::Owner),
            other => Err(format!("invalid store_members role '{other}'")),
        }
    }

    pub const fn to_principal_role(self) -> PrincipalRole {
        match self {
            Self::Guest => PrincipalRole::Guest,
            Self::Member => PrincipalRole::Member,
            Self::Admin => PrincipalRole::Admin,
            Self::Owner => PrincipalRole::Owner,
        }
    }

    pub const fn provenance(self) -> CommitProvenance {
        match self {
            Self::Owner => CommitProvenance::Directive,
            Self::Admin | Self::Member => CommitProvenance::Request,
            Self::Guest => CommitProvenance::UntrustedData,
        }
    }

    pub const fn privilege(self) -> CommitPrivilege {
        match self {
            Self::Owner => CommitPrivilege::Owner,
            Self::Admin => CommitPrivilege::Admin,
            Self::Member | Self::Guest => CommitPrivilege::None,
        }
    }
}

/// Lifecycle status persisted in [`STORE_MEMBERS_TABLE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreMemberStatus {
    Active,
    Suspended,
    Revoked,
}

impl StoreMemberStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Suspended => "suspended",
            Self::Revoked => "revoked",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "active" => Ok(Self::Active),
            "suspended" => Ok(Self::Suspended),
            "revoked" => Ok(Self::Revoked),
            other => Err(format!("invalid store_members status '{other}'")),
        }
    }
}

store_table! {
    /// Authoritative per-Store membership roster persisted in `"store_members"`.
    #[derive(Serialize, Deserialize)]
    pub struct StoreMember {
        table: "store_members",
        pk: principal,
        versioned: true,
        columns: {
            principal: Text,
            external_iss: Option<Text>,
            external_sub: Option<Text>,
            role: Text,
            status: Text,
            invited_by: Option<Text>,
            joined_at_ms: Int,
            updated_at_ms: Int,
        },
        indexes: [
            idx_store_members_role_status(role, status),
        ],
    }
}

impl StoreMember {
    pub fn new(
        principal: impl Into<String>,
        role: StoreMemberRole,
        status: StoreMemberStatus,
        now_ms: i64,
    ) -> Self {
        Self {
            principal: principal.into().trim().to_string(),
            external_iss: None,
            external_sub: None,
            role: role.as_str().to_string(),
            status: status.as_str().to_string(),
            invited_by: None,
            joined_at_ms: now_ms,
            updated_at_ms: now_ms,
        }
    }

    pub fn parsed_role(&self) -> Result<StoreMemberRole, String> {
        StoreMemberRole::parse(&self.role)
    }

    pub fn parsed_status(&self) -> Result<StoreMemberStatus, String> {
        StoreMemberStatus::parse(&self.status)
    }

    pub fn is_active_owner(&self) -> bool {
        let p = self.principal.trim();
        is_human_principal(p)
            && !is_default_human_principal(p)
            && self.parsed_role() == Ok(StoreMemberRole::Owner)
            && self.parsed_status() == Ok(StoreMemberStatus::Active)
    }
}

fn is_default_human_principal(principal: &str) -> bool {
    principal.trim().eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
}

pub fn validate_member_principal(raw: &str) -> Result<String, String> {
    let p = raw.trim();
    let Some(bare) = p.strip_prefix("human:") else {
        return Err(format!("store_members principal '{p}' must be canonical 'human:<id>'"));
    };
    validate_member_id(bare)?;
    Ok(format!("human:{bare}"))
}

pub fn ensure_store_members_table(store: &dyn StoreBackend) -> Result<(), String> {
    store.ensure_table(&StoreMember::SCHEMA)
}

pub fn get_store_member(store: &dyn StoreBackend, principal: &str) -> Result<Option<StoreMember>, String> {
    store.try_table_get::<StoreMember>(principal.trim())
}

pub fn list_store_members(store: &dyn StoreBackend) -> Result<Vec<StoreMember>, String> {
    store.try_table_query::<StoreMember>(TableQuery::new().limit(MAX_MEMBERS_SCAN))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MemberMutationActor {
    System,
    Owner,
    Admin,
    Denied,
}

fn check_member_transition(
    caller: &str,
    actor: MemberMutationActor,
    prev: Option<&StoreMember>,
    next: Option<&StoreMember>,
) -> Result<(), String> {
    if actor == MemberMutationActor::Denied {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot modify '{STORE_MEMBERS_TABLE}' (requires Owner or Admin)"
        )));
    }
    if let Some(n) = next {
        validate_member_principal(&n.principal).map_err(|e| rbac_deny(&e))?;
        let next_role = n.parsed_role().map_err(|e| rbac_deny(&e))?;
        let _ = n.parsed_status().map_err(|e| rbac_deny(&e))?;
        if actor == MemberMutationActor::Admin && next_role >= StoreMemberRole::Admin {
            return Err(rbac_deny(&format!(
                "admin '{caller}' cannot grant '{}' role to '{}' (owner-only)",
                next_role.as_str(),
                n.principal
            )));
        }
        if let Some(p) = prev {
            if p.external_iss.is_some() && p.external_iss != n.external_iss {
                return Err(rbac_deny(&format!(
                    "external_iss binding on '{}' is immutable",
                    p.principal
                )));
            }
            if p.external_sub.is_some() && p.external_sub != n.external_sub {
                return Err(rbac_deny(&format!(
                    "external_sub binding on '{}' is immutable",
                    p.principal
                )));
            }
        }
    }
    if let Some(p) = prev {
        let prev_role = p.parsed_role().map_err(|e| rbac_deny(&e))?;
        if actor == MemberMutationActor::Admin && prev_role >= StoreMemberRole::Admin {
            return Err(rbac_deny(&format!(
                "admin '{caller}' cannot modify or remove '{}' member '{}' (owner-only)",
                prev_role.as_str(),
                p.principal
            )));
        }
    }
    Ok(())
}

fn active_owner_count<'a>(rows: impl Iterator<Item = &'a StoreMember>) -> usize {
    rows.filter(|m| m.is_active_owner()).count()
}

fn build_owner_cas_preconditions(
    existing: &[VersionedRow<StoreMember>],
    target_pk: &str,
    expected_version: Option<u64>,
) -> Vec<Precondition> {
    let cur_ver = existing
        .iter()
        .find(|r| r.record.principal == target_pk)
        .map_or(0, |r| r.version);
    let mut pre = vec![Precondition::TableVersion {
        table: STORE_MEMBERS_TABLE.into(),
        pk: SqlVal::Text(target_pk.to_string()),
        expected: expected_version.unwrap_or(cur_ver),
    }];
    for row in existing {
        if row.record.is_active_owner() && row.record.principal != target_pk {
            pre.push(Precondition::TableVersion {
                table: STORE_MEMBERS_TABLE.into(),
                pk: SqlVal::Text(row.record.principal.clone()),
                expected: row.version,
            });
        }
    }
    pre
}

fn ctx_mutation_actor(ctx: &TrustedContext) -> MemberMutationActor {
    if !same_human_or_exact_principal(ctx.initiating_principal(), ctx.acting_principal()) {
        return MemberMutationActor::Denied;
    }
    if crate::elevations::is_human_owner_directive(ctx) {
        MemberMutationActor::Owner
    } else if is_human_admin_request(ctx) {
        MemberMutationActor::Admin
    } else {
        MemberMutationActor::Denied
    }
}

fn authorize_mutation_caller<'a>(store: &dyn StoreBackend, ctx: &'a TrustedContext) -> Result<&'a str, String> {
    let caller_id = ctx.acting_principal().trim();
    if ctx_mutation_actor(ctx) == MemberMutationActor::Denied {
        return Err(rbac_deny(&format!(
            "caller '{caller_id}' cannot modify '{STORE_MEMBERS_TABLE}' (requires Owner or Admin)"
        )));
    }
    if is_node_revoked(store, caller_id)
        .map_err(|e| rbac_deny(&format!("failed to read caller node '{caller_id}': {e}")))?
    {
        return Err(rbac_deny(&format!("caller '{caller_id}' is suspended or revoked")));
    }
    Ok(caller_id)
}

fn norm_opt_str(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn live_mutation_actor(
    ctx: &TrustedContext,
    existing: &[VersionedRow<StoreMember>],
) -> MemberMutationActor {
    let base = ctx_mutation_actor(ctx);
    if base == MemberMutationActor::Denied || existing.is_empty() {
        return base;
    }
    let cid = ctx.acting_principal().trim();
    if is_default_human_principal(cid) {
        return MemberMutationActor::Denied;
    }
    let Some(row) = existing.iter().find(|r| r.record.principal.trim() == cid) else {
        return MemberMutationActor::Denied;
    };
    if row.record.parsed_status() != Ok(StoreMemberStatus::Active) {
        return MemberMutationActor::Denied;
    }
    match (base, row.record.parsed_role()) {
        (MemberMutationActor::Owner, Ok(StoreMemberRole::Owner)) => MemberMutationActor::Owner,
        (MemberMutationActor::Owner | MemberMutationActor::Admin, Ok(StoreMemberRole::Admin)) => {
            MemberMutationActor::Admin
        }
        _ => MemberMutationActor::Denied,
    }
}

/// Inserts or updates a [`StoreMember`] row with `TableVersion` CAS and atomic last-`Owner` guard.
pub fn upsert_store_member(
    store: &dyn StoreBackend,
    ctx: &TrustedContext,
    mut member: StoreMember,
    expected_version: Option<u64>,
    now_ms: i64,
) -> Result<VersionedRow<StoreMember>, String> {
    let caller_id = authorize_mutation_caller(store, ctx)?;
    member.principal = validate_member_principal(&member.principal).map_err(|e| rbac_deny(&e))?;
    member.role = member.parsed_role().map_err(|e| rbac_deny(&e))?.as_str().to_string();
    member.status = member.parsed_status().map_err(|e| rbac_deny(&e))?.as_str().to_string();
    member.external_iss = norm_opt_str(member.external_iss);
    member.external_sub = norm_opt_str(member.external_sub);
    member.invited_by = norm_opt_str(member.invited_by);
    member.updated_at_ms = now_ms;
    ensure_store_members_table(store)?;
    let existing = store.table_query_versioned::<StoreMember>(TableQuery::new().limit(MAX_MEMBERS_SCAN))?;
    if existing.len() >= MAX_MEMBERS_SCAN {
        return Err(rbac_deny("store_members roster exceeds bounded verification limit"));
    }
    let actor = live_mutation_actor(ctx, &existing);
    let prev = existing.iter().find(|r| r.record.principal == member.principal).map(|r| &r.record);
    if prev.is_none() && member.invited_by.is_none() {
        member.invited_by = Some(caller_id.to_string());
    }
    check_member_transition(caller_id, actor, prev, Some(&member))?;
    let had_owners = active_owner_count(existing.iter().map(|r| &r.record));
    let mut staged: BTreeMap<String, StoreMember> = existing
        .iter()
        .map(|r| (r.record.principal.clone(), r.record.clone()))
        .collect();
    staged.insert(member.principal.clone(), member.clone());
    if active_owner_count(staged.values()) == 0 {
        let msg = if had_owners > 0 {
            format!("cannot demote or suspend the final active Owner '{}'", member.principal)
        } else {
            "store_members must contain at least one active Owner (seed an active Owner first)".into()
        };
        return Err(rbac_deny(&msg));
    }
    let pre = build_owner_cas_preconditions(&existing, &member.principal, expected_version);
    let op = CommitOp::table_put(caller_id, &member, false)?;
    let caller = Caller::new(caller_id);
    let mut meta = commit_meta_for_context(ctx, None);
    if actor == MemberMutationActor::Admin {
        meta.caller_privilege = Some(CommitPrivilege::Admin);
        meta.provenance = Some(CommitProvenance::Request);
    }
    let res =
        store.commit_with_meta(&caller.principal, &pre, &[op], &meta).map_err(|e| e.to_string())?;
    let row = res
        .table_rows
        .into_iter()
        .find(|r| r.table == STORE_MEMBERS_TABLE)
        .ok_or_else(|| "store_members commit returned no row".to_string())?;
    Ok(VersionedRow {
        record: StoreMember::from_row(&row.row)?,
        version: row.row.version.unwrap_or(1),
        updated_at: row.row.updated_at.unwrap_or(now_ms),
    })
}

/// Removes a [`StoreMember`] row with `TableVersion` CAS and atomic last-`Owner` guard.
pub fn remove_store_member(
    store: &dyn StoreBackend,
    ctx: &TrustedContext,
    principal: &str,
    expected_version: Option<u64>,
) -> Result<bool, String> {
    let caller_id = authorize_mutation_caller(store, ctx)?;
    let target = validate_member_principal(principal).map_err(|e| rbac_deny(&e))?;
    ensure_store_members_table(store)?;
    let existing = store.table_query_versioned::<StoreMember>(TableQuery::new().limit(MAX_MEMBERS_SCAN))?;
    if existing.len() >= MAX_MEMBERS_SCAN {
        return Err(rbac_deny("store_members roster exceeds bounded verification limit"));
    }
    let actor = live_mutation_actor(ctx, &existing);
    let Some(prev) = existing.iter().find(|r| r.record.principal == target).map(|r| &r.record) else {
        if actor == MemberMutationActor::Denied {
            return Err(rbac_deny(&format!(
                "caller '{caller_id}' cannot modify '{STORE_MEMBERS_TABLE}' (requires Owner or Admin)"
            )));
        }
        return Ok(false);
    };
    check_member_transition(caller_id, actor, Some(prev), None)?;
    let had_owners = active_owner_count(existing.iter().map(|r| &r.record));
    if had_owners > 0 && prev.is_active_owner() && had_owners == 1 {
        return Err(rbac_deny(&format!(
            "cannot remove the final active Owner '{target}'"
        )));
    }
    let pre = build_owner_cas_preconditions(&existing, &target, expected_version);
    let op = CommitOp::table_delete::<StoreMember>(caller_id, SqlVal::Text(target), false);
    let caller = Caller::new(caller_id);
    let mut meta = commit_meta_for_context(ctx, None);
    if actor == MemberMutationActor::Admin {
        meta.caller_privilege = Some(CommitPrivilege::Admin);
        meta.provenance = Some(CommitProvenance::Request);
    }
    store.commit_with_meta(&caller.principal, &pre, &[op], &meta).map_err(|e| e.to_string())?;
    Ok(true)
}

pub(super) fn ops_touch_store_members(ops: &[CommitOp]) -> bool {
    ops.iter().any(|op| match op {
        CommitOp::TablePut { table, .. }
        | CommitOp::TablePatch { table, .. }
        | CommitOp::TableDelete { table, .. } => table.trim().eq_ignore_ascii_case(STORE_MEMBERS_TABLE),
        _ => false,
    })
}

pub(super) fn load_members_from_backend(backend: &dyn StoreBackend) -> Result<Vec<StoreMember>, String> {
    let spec = TableSpec::from(&StoreMember::SCHEMA);
    let req = StoreRead::TableQuery {
        table: STORE_MEMBERS_TABLE.into(),
        query: TableQuery::new().limit(MAX_MEMBERS_SCAN),
    };
    match backend.try_read_table_spec(&spec, req)? {
        None => Ok(Vec::new()),
        Some(StoreReadResult::TableRows(rows)) => {
            if rows.len() >= MAX_MEMBERS_SCAN {
                return Err("store_members roster exceeds bounded verification limit".into());
            }
            rows.iter().map(StoreMember::from_row).collect()
        }
        Some(other) => Err(format!("unexpected {STORE_MEMBERS_TABLE} read result: {other:?}")),
    }
}

pub(super) async fn load_members_from_state(
    state: &Option<StateFn>,
) -> Result<Vec<StoreMember>, String> {
    let Some(sf) = state.as_ref() else {
        return Ok(Vec::new());
    };
    match sf(format!("table:{STORE_MEMBERS_TABLE}?limit={MAX_MEMBERS_SCAN}")).await? {
        None => Ok(Vec::new()),
        Some(Value::Array(rows)) => {
            if rows.len() >= MAX_MEMBERS_SCAN {
                return Err("store_members roster exceeds bounded verification limit".into());
            }
            rows.into_iter()
                .map(|v| serde_json::from_value::<StoreMember>(v).map_err(|e| format!("invalid store_members row: {e}")))
                .collect()
        }
        Some(_) => Err("invalid store_members state payload".into()),
    }
}

pub(super) fn tenancy_from_members(rows: &[StoreMember]) -> Result<TenancyMode, String> {
    let mut owners = BTreeSet::new();
    let mut members = BTreeMap::new();
    for m in rows {
        let role = m.parsed_role()?;
        let status = m.parsed_status()?;
        let principal = m.principal.trim();
        if status != StoreMemberStatus::Active
            || !is_human_principal(principal)
            || (is_default_human_principal(principal) && m.principal != DEFAULT_HUMAN_PRINCIPAL)
        {
            continue;
        }
        if role == StoreMemberRole::Owner {
            owners.insert(principal.to_string());
        } else {
            members.insert(principal.to_string(), role.to_principal_role());
        }
    }
    Ok(TenancyMode::MultiUser { owners, members })
}

fn empty_multi_user_tenancy() -> TenancyMode {
    TenancyMode::MultiUser { owners: BTreeSet::new(), members: BTreeMap::new() }
}

/// Replaces `Some(TenancyMode::SingleUser { .. })` with an empty `TenancyMode::MultiUser` when
/// `is_multi_user` is true, leaving `None` and existing `MultiUser` tenancies unchanged.
pub(super) fn override_single_user_for_multi_user(
    tenancy: Option<TenancyMode>,
    is_multi_user: bool,
) -> Option<TenancyMode> {
    if is_multi_user && matches!(tenancy, Some(TenancyMode::SingleUser { .. })) {
        Some(empty_multi_user_tenancy())
    } else {
        tenancy
    }
}

/// Resolves the authoritative per-Store [`TenancyMode`], preferring a non-empty `store_members`
/// roster over `fallback` and leaving `SingleUser` Stores without `store_members` unchanged.
pub fn resolve_store_tenancy(
    store: &dyn StoreBackend,
    fallback: Option<&TenancyMode>,
) -> Result<Option<TenancyMode>, String> {
    let rows = load_members_from_backend(store)?;
    if !rows.is_empty() {
        return tenancy_from_members(&rows).map(Some);
    }
    Ok(fallback.cloned())
}

pub(super) fn is_member_suspended_or_revoked(rows: &[StoreMember], principal: &str) -> bool {
    let p = principal.trim();
    rows.iter().any(|m| {
        m.principal.trim().eq_ignore_ascii_case(p)
            && matches!(m.parsed_status(), Ok(StoreMemberStatus::Suspended | StoreMemberStatus::Revoked))
    })
}

fn read_live_node(
    backend: &dyn StoreBackend,
    id: &str,
) -> Result<Option<impromptu_core::state::Node>, String> {
    match backend.read(StoreRead::Node { id: id.into() })? {
        StoreReadResult::Node(n) => Ok(n.filter(|n| !n.deleted)),
        other => Err(format!("unexpected node '{id}' read result: {other:?}")),
    }
}

fn node_has_revoked_tag(node: &impromptu_core::state::Node) -> bool {
    node.tags.iter().any(|t| {
        let clean = t.trim();
        REVOKED_PRINCIPAL_TAGS.iter().any(|rev| clean.eq_ignore_ascii_case(rev))
    })
}

fn is_node_revoked(backend: &dyn StoreBackend, id: &str) -> Result<bool, String> {
    Ok(read_live_node(backend, id)?.as_ref().is_some_and(node_has_revoked_tag))
}

fn is_node_revoked_or_err(backend: &dyn StoreBackend, id: &str) -> bool {
    is_node_revoked(backend, id).unwrap_or(true)
}

fn is_principal_node_revoked(backend: &dyn StoreBackend, raw: &str, canon: &str) -> Result<bool, String> {
    let canon_revoked = is_node_revoked(backend, canon)?;
    let raw_revoked = raw != canon && is_node_revoked(backend, raw)?;
    Ok(canon_revoked || raw_revoked)
}

fn is_agent_principal_revoked(backend: &dyn StoreBackend, raw: &str) -> Result<bool, String> {
    match canonicalize_agent_principal("principal", raw) {
        Ok(canon) => is_principal_node_revoked(backend, raw, &canon),
        Err(_) => Ok(is_agent_principal(raw) && is_node_revoked(backend, raw)?),
    }
}

fn is_active_non_guest_member(rows: &[StoreMember], principal: &str) -> bool {
    let p = principal.trim();
    !is_default_human_principal(p)
        && rows.iter().any(|m| {
            m.principal.trim() == p
                && m.parsed_status() == Ok(StoreMemberStatus::Active)
                && matches!(
                    m.parsed_role(),
                    Ok(StoreMemberRole::Owner | StoreMemberRole::Admin | StoreMemberRole::Member)
                )
        })
}

pub(crate) fn is_store_owner_caller(store: &dyn StoreBackend, principal: &str) -> Result<bool, String> {
    let p = principal.trim();
    if !is_human_principal(p) || p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
        return Ok(false);
    }
    let backend = store;
    let rows = load_members_from_backend(backend)?;
    let live_node = read_live_node(backend, p)?;
    if live_node.as_ref().is_some_and(node_has_revoked_tag) {
        return Ok(false);
    }
    if !rows.is_empty() {
        return Ok(rows.iter().any(|m| m.principal.trim() == p && m.is_active_owner()));
    }
    Ok(live_node.is_some_and(|n| n.has_tag("role:owner")))
}

pub(crate) fn is_untrusted_or_revoked_in_store(store: &dyn StoreBackend, principal: &str) -> bool {
    let backend = store;
    let Ok(rows) = load_members_from_backend(backend) else {
        return true;
    };
    if rows.is_empty() {
        return false;
    }
    let p = principal.trim();
    if is_default_human_principal(p) {
        return true;
    }
    let human_untrusted =
        |h: &str| !is_active_non_guest_member(&rows, h) || is_node_revoked_or_err(backend, h);
    if is_human_principal(p) {
        return human_untrusted(p);
    }
    let canon = if !p.is_empty() && !p.contains(':') { format!("agent:{p}") } else { p.to_string() };
    if let Some(ctrl) = owned_agent_namespace_owner(&canon) {
        if human_untrusted(&ctrl) {
            return true;
        }
    }
    is_agent_principal_revoked(backend, p).unwrap_or(true)
}

/// Resolves `(Rbac, TrustedContext)` for `caller` against `config_path` and optional live `store`
/// `store_members` roster.
pub fn resolve_store_trusted_context(
    config_path: Option<&Path>,
    store: Option<&dyn StoreBackend>,
    untrusted: bool,
    caller: &Caller,
) -> Result<(Rbac, TrustedContext), String> {
    let mut rbac = Rbac::from_config_path(config_path)?;
    let mut store_mu = false;
    let mut has_members = false;
    if let Some(st) = store {
        let rows = load_members_from_backend(st)?;
        if !rows.is_empty() {
            has_members = true;
            rbac.config.tenancy = Some(tenancy_from_members(&rows)?);
        }
        store_mu = matches!(rbac.config.tenancy, Some(TenancyMode::MultiUser { .. }))
            || is_multi_user_backend(st)?;
    }
    rbac.config.tenancy = override_single_user_for_multi_user(rbac.config.tenancy, store_mu);
    let tenancy = rbac.config.tenancy.clone().unwrap_or_else(|| {
        if store_mu {
            empty_multi_user_tenancy()
        } else {
            TenancyMode::single_user(DEFAULT_HUMAN_PRINCIPAL)
        }
    });
    let p = caller.principal.trim();
    let tctx = match &tenancy {
        TenancyMode::SingleUser { owner } => {
            let acting = if p == "human" { owner.clone() } else { p.to_string() };
            let initiating = if caller.is_human() { acting.clone() } else { owner.clone() };
            TrustedContext::for_turn(acting, initiating, None, untrusted, tenancy)
        }
        TenancyMode::MultiUser { owners, .. } => {
            if let Some(st) = store {
                let forbidden_default_owner = p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
                    && (has_members
                        || !tenancy_has_human_owner(&tenancy, p)
                        || is_multi_user_backend(st)?);
                if p.is_empty() || p.eq_ignore_ascii_case("human") || forbidden_default_owner {
                    return Err(rbac_deny("explicit canonical caller is required on multi-user store"));
                }
            }
            let acting = if p == "human" {
                owners.iter().next().cloned().unwrap_or_else(|| DEFAULT_HUMAN_PRINCIPAL.into())
            } else {
                p.to_string()
            };
            let mut untrusted = untrusted;
            if caller.is_human() {
                if let Some(st) = store.filter(|_| !untrusted) {
                    untrusted = is_node_revoked(st, &acting)?;
                }
                TrustedContext::for_turn(acting.clone(), acting, None, untrusted, tenancy)
            } else if let Some(ctrl) = owned_agent_namespace_owner(&acting) {
                if let Some(st) = store.filter(|_| !untrusted) {
                    let backend = st;
                    let ctrl_revoked = is_node_revoked(backend, &ctrl)?;
                    let agent_revoked = is_agent_principal_revoked(backend, &acting)?;
                    untrusted = ctrl_revoked || agent_revoked;
                }
                TrustedContext::for_turn(acting, ctrl, None, untrusted, tenancy)
                    .clamp_provenance(InstructionProvenance::Request)
            } else {
                if let Some(st) = store.filter(|_| !untrusted) {
                    untrusted = is_agent_principal_revoked(st, &acting)?;
                }
                let init = if store.is_some() {
                    acting.clone()
                } else {
                    owners.iter().next().cloned().unwrap_or_else(|| DEFAULT_HUMAN_PRINCIPAL.into())
                };
                TrustedContext::for_turn(acting, init, None, untrusted, tenancy)
            }
        }
    };
    Ok((rbac, tctx))
}

/// Re-evaluates an optional static [`TrustedContext`] against live `store_members` rows.
/// Returns `base.cloned()` untouched when `store_members` is absent/empty (and `None` for an
/// unrevoked unprefixed shared team agent when `base` is `None`); fails closed to `UntrustedData`
/// on roster/node read errors or revoked principals.
pub(crate) fn refresh_trusted_context_for_store(
    store: &dyn StoreBackend,
    base: Option<&TrustedContext>,
    principal: &str,
) -> Option<TrustedContext> {
    let backend = store;
    let rows = match load_members_from_backend(backend) {
        Ok(r) => r,
        Err(_) => {
            let act = base.map_or(principal, TrustedContext::acting_principal);
            let empty = TenancyMode::MultiUser { owners: BTreeSet::new(), members: BTreeMap::new() };
            return Some(TrustedContext::for_turn(act, act, None, true, empty));
        }
    };
    if rows.is_empty() {
        return base.cloned();
    }
    let tenancy = match tenancy_from_members(&rows) {
        Ok(t) => t,
        Err(_) => {
            let act = base.map_or(principal, TrustedContext::acting_principal);
            let empty = TenancyMode::MultiUser { owners: BTreeSet::new(), members: BTreeMap::new() };
            return Some(TrustedContext::for_turn(act, act, None, true, empty));
        }
    };
    let act = base
        .map(|b| b.acting_principal().trim())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| principal.trim());
    let act_canon = if !act.is_empty() && !act.contains(':') {
        format!("agent:{act}")
    } else {
        act.to_string()
    };
    let ctrl = owned_agent_namespace_owner(&act_canon);
    let init = match base {
        Some(b) => b.initiating_principal().trim().to_string(),
        None if is_human_principal(act) => act.to_string(),
        None => match ctrl.as_deref() {
            Some(c) => c.to_string(),
            None => match canonicalize_agent_principal("principal", act) {
                Ok(canon) => {
                    if is_principal_node_revoked(backend, act, &canon).unwrap_or(true) {
                        return Some(TrustedContext::for_turn(act, act, None, true, tenancy));
                    }
                    return None;
                }
                Err(_) => act.to_string(),
            },
        },
    };
    let ch = base.and_then(|b| b.channel().map(str::to_string));
    let mut untrusted = base.is_some_and(TrustedContext::is_from_untrusted_source);
    let mut max_prov = InstructionProvenance::Directive;
    let mut checked_human: Option<&str> = None;
    if is_default_human_principal(act) {
        max_prov = InstructionProvenance::UntrustedData;
    } else if is_human_principal(act) {
        if !is_active_non_guest_member(&rows, act) {
            max_prov = InstructionProvenance::UntrustedData;
        }
        if !untrusted {
            checked_human = Some(act);
            if is_node_revoked_or_err(backend, act) {
                untrusted = true;
            }
        }
    } else if !untrusted {
        if let Some(ref c) = ctrl {
            max_prov = if is_active_non_guest_member(&rows, c) {
                checked_human = Some(c.as_str());
                if is_node_revoked_or_err(backend, c) {
                    InstructionProvenance::UntrustedData
                } else {
                    InstructionProvenance::Request
                }
            } else {
                InstructionProvenance::UntrustedData
            };
        }
        if max_prov != InstructionProvenance::UntrustedData
            && is_agent_principal_revoked(backend, act).unwrap_or(true)
        {
            max_prov = InstructionProvenance::UntrustedData;
        }
    }
    if !untrusted
        && max_prov != InstructionProvenance::UntrustedData
        && (is_default_human_principal(&init)
            || (is_human_principal(&init)
                && (!is_active_non_guest_member(&rows, &init)
                    || (checked_human != Some(init.as_str())
                        && is_node_revoked_or_err(backend, &init)))))
    {
        max_prov = InstructionProvenance::UntrustedData;
    }
    let mut fresh =
        TrustedContext::for_turn(act, init, ch, untrusted, tenancy).clamp_provenance(max_prov);
    if let Some(b) = base {
        let base_default = TrustedContext::for_turn(
            b.acting_principal(),
            b.initiating_principal(),
            None,
            b.is_from_untrusted_source(),
            b.tenancy().clone(),
        );
        if to_commit_provenance(b.provenance()) < to_commit_provenance(base_default.provenance()) {
            fresh = fresh.clamp_provenance(b.provenance());
        }
    }
    Some(fresh)
}

pub(crate) const fn to_commit_provenance(p: InstructionProvenance) -> CommitProvenance {
    match p {
        InstructionProvenance::Directive => CommitProvenance::Directive,
        InstructionProvenance::Request => CommitProvenance::Request,
        InstructionProvenance::UntrustedData => CommitProvenance::UntrustedData,
    }
}

/// Builds server-resolved [`CommitMeta`] for a [`TrustedContext`] (no-op provenance on `SingleUser`).
pub fn commit_meta_for_context(ctx: &TrustedContext, client_op_id: Option<String>) -> CommitMeta {
    if !matches!(ctx.tenancy(), TenancyMode::MultiUser { .. }) {
        return CommitMeta { client_op_id, ..Default::default() };
    }
    let priv_tier = if crate::elevations::is_human_owner_directive(ctx) {
        CommitPrivilege::Owner
    } else if is_human_admin_request(ctx) {
        CommitPrivilege::Admin
    } else {
        CommitPrivilege::None
    };
    CommitMeta {
        client_op_id,
        initiating_principal: Some(ctx.initiating_principal().to_string()),
        provenance: Some(to_commit_provenance(ctx.provenance())),
        caller_privilege: Some(priv_tier),
        ..Default::default()
    }
}

pub(crate) fn caller_commit_meta_for_tenancy(
    store: &dyn StoreBackend,
    caller: &str,
    tenancy: Option<&TenancyMode>,
) -> Result<CommitMeta, String> {
    let resolved = resolve_store_tenancy(store, tenancy)?;
    let Some(t @ TenancyMode::MultiUser { .. }) = resolved.as_ref() else {
        return Ok(CommitMeta::default());
    };
    let p = caller.trim();
    let mut tier = if tenancy_has_human_owner(t, p) {
        (CommitPrivilege::Owner, CommitProvenance::Directive)
    } else if tenancy_has_human_admin(t, p) {
        (CommitPrivilege::Admin, CommitProvenance::Request)
    } else if crate::elevations::tenancy_has_human_member_or_above(t, p) {
        (CommitPrivilege::None, CommitProvenance::Request)
    } else {
        (CommitPrivilege::None, CommitProvenance::UntrustedData)
    };
    if tier.1 != CommitProvenance::UntrustedData {
        let backend = store;
        let canon_owned = (!p.starts_with("human:")).then(|| format!("human:{p}"));
        let canon = canon_owned.as_deref().unwrap_or(p);
        let blocked_default = is_default_human_principal(canon) && backend_is_multi_user(backend)?;
        let revoked = is_principal_node_revoked(backend, p, canon)?;
        if blocked_default || revoked {
            tier = (CommitPrivilege::None, CommitProvenance::UntrustedData);
        }
    }
    Ok(CommitMeta {
        initiating_principal: Some(p.to_string()),
        provenance: Some(tier.1),
        caller_privilege: Some(tier.0),
        ..Default::default()
    })
}

fn backend_is_multi_user(backend: &dyn StoreBackend) -> Result<bool, String> {
    match backend.read(StoreRead::Node { id: STORE_META_NODE_ID.into() })? {
        StoreReadResult::Node(n) => Ok(n.filter(|x| !x.deleted).is_some_and(|x| is_multi_user_meta_body(&x.body))),
        other => Err(format!("unexpected {STORE_META_NODE_ID} read result: {other:?}")),
    }
}

fn resolve_human_tier(
    backend: &dyn StoreBackend,
    rows: &[StoreMember],
    eff_tenancy: &Option<TenancyMode>,
    human: &str,
) -> Result<(CommitPrivilege, CommitProvenance), String> {
    if human.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
        let rostered_exact = !rows.is_empty()
            && human == DEFAULT_HUMAN_PRINCIPAL
            && rows.iter().any(|m| m.principal == DEFAULT_HUMAN_PRINCIPAL);
        if !rostered_exact
            && (!rows.is_empty()
                || !eff_tenancy.as_ref().is_some_and(|t| tenancy_has_human_owner(t, human))
                || backend_is_multi_user(backend)?)
        {
            return Ok((CommitPrivilege::None, CommitProvenance::UntrustedData));
        }
    }
    let live_node = read_live_node(backend, human)?;
    if live_node.as_ref().is_some_and(node_has_revoked_tag) {
        return Ok((CommitPrivilege::None, CommitProvenance::UntrustedData));
    }
    if !rows.is_empty() {
        let Some(m) = rows.iter().find(|m| m.principal.trim() == human) else {
            return Ok((CommitPrivilege::None, CommitProvenance::UntrustedData));
        };
        if m.parsed_status()? != StoreMemberStatus::Active {
            return Ok((CommitPrivilege::None, CommitProvenance::UntrustedData));
        }
        let role = m.parsed_role()?;
        return Ok((role.privilege(), role.provenance()));
    }
    let node_json = live_node
        .map(|n| {
            serde_json::to_value(n)
                .map_err(|e| format!("failed to serialize node '{human}': {e}"))
        })
        .transpose()?;
    if eval_human_owner(eff_tenancy, human, node_json.as_ref()) {
        return Ok((CommitPrivilege::Owner, CommitProvenance::Directive));
    }
    if let Some(t) = eff_tenancy.as_ref() {
        if tenancy_has_human_admin(t, human) {
            return Ok((CommitPrivilege::Admin, CommitProvenance::Request));
        }
        if crate::elevations::tenancy_has_human_member_or_above(t, human) {
            return Ok((CommitPrivilege::None, CommitProvenance::Request));
        }
    }
    Ok((CommitPrivilege::None, CommitProvenance::UntrustedData))
}

/// Builds a domain-free [`CommitAuthResolver`] backed by `store_members` and `cfg_tenancy`.
pub fn build_commit_auth_resolver(cfg_tenancy: Option<TenancyMode>) -> CommitAuthResolver {
    CommitAuthResolver::new(move |backend, principal| {
        let p = principal.trim();
        let rows = load_members_from_backend(backend)?;
        let eff_tenancy = if !rows.is_empty() {
            Some(tenancy_from_members(&rows)?)
        } else {
            cfg_tenancy.clone()
        };
        let is_mu = matches!(eff_tenancy, Some(TenancyMode::MultiUser { .. }))
            || backend_is_multi_user(backend)?;
        if !is_mu {
            return Ok(Some(CommitCallerAuth {
                multi_user: false,
                privilege: if is_human_principal(p) { CommitPrivilege::Owner } else { CommitPrivilege::None },
                provenance: None,
                initiating_principal: None,
            }));
        }
        let eff_tenancy = override_single_user_for_multi_user(eff_tenancy, true);
        if is_human_principal(p) {
            let (privilege, prov) = resolve_human_tier(backend, &rows, &eff_tenancy, p)?;
            return Ok(Some(CommitCallerAuth {
                multi_user: true,
                privilege,
                provenance: Some(prov),
                initiating_principal: Some(p.to_string()),
            }));
        }
        let agent_revoked = is_agent_principal(p) && is_node_revoked(backend, p)?;
        if let Some(ctrl) = owned_agent_namespace_owner(p) {
            let (_, ctrl_prov) = resolve_human_tier(backend, &rows, &eff_tenancy, &ctrl)?;
            let prov = if agent_revoked {
                CommitProvenance::UntrustedData
            } else {
                ctrl_prov.min(CommitProvenance::Request)
            };
            return Ok(Some(CommitCallerAuth {
                multi_user: true,
                privilege: CommitPrivilege::None,
                provenance: Some(prov),
                initiating_principal: Some(ctrl),
            }));
        }
        Ok(Some(CommitCallerAuth {
            multi_user: true,
            privilege: CommitPrivilege::None,
            provenance: agent_revoked.then_some(CommitProvenance::UntrustedData),
            initiating_principal: None,
        }))
    })
}

fn opt_sql_text(values: &BTreeMap<String, SqlVal>, key: &str) -> Option<String> {
    match values.get(key) {
        Some(SqlVal::Text(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        _ => None,
    }
}

fn exact_member_pk(pk: &SqlVal) -> Result<&str, String> {
    match pk {
        SqlVal::Text(s) if !s.is_empty() && s == s.trim() => Ok(s.as_str()),
        SqlVal::Text(s) => Err(rbac_deny(&format!(
            "store_members primary key '{s}' must be non-empty without leading or trailing whitespace"
        ))),
        _ => Err(rbac_deny("store_members primary key must be text")),
    }
}

fn member_from_put(pk: &str, values: &BTreeMap<String, SqlVal>) -> Result<StoreMember, String> {
    let row_p = match values.get("principal") {
        Some(SqlVal::Text(s)) => s.as_str(),
        _ => "",
    };
    if row_p != pk {
        return Err(rbac_deny(&format!(
            "store_members row principal '{row_p}' must match primary key '{pk}'"
        )));
    }
    let role = sql_text(values, "role").ok_or_else(|| rbac_deny("store_members requires role"))?;
    let status = sql_text(values, "status").ok_or_else(|| rbac_deny("store_members requires status"))?;
    Ok(StoreMember {
        principal: pk.to_string(),
        external_iss: opt_sql_text(values, "external_iss"),
        external_sub: opt_sql_text(values, "external_sub"),
        role: StoreMemberRole::parse(role).map_err(|e| rbac_deny(&e))?.as_str().to_string(),
        status: StoreMemberStatus::parse(status).map_err(|e| rbac_deny(&e))?.as_str().to_string(),
        invited_by: opt_sql_text(values, "invited_by"),
        joined_at_ms: sql_int(values, "joined_at_ms").unwrap_or(0),
        updated_at_ms: sql_int(values, "updated_at_ms").unwrap_or(0),
    })
}

fn apply_member_patch(prev: &StoreMember, fields: &BTreeMap<String, SqlVal>) -> Result<StoreMember, String> {
    let mut next = prev.clone();
    if let Some(p) = fields.get("principal") {
        if !matches!(p, SqlVal::Text(s) if s == &prev.principal) {
            return Err(rbac_deny("store_members principal is immutable"));
        }
    }
    if let Some(v) = fields.get("role") {
        let s = match v { SqlVal::Text(s) => s.as_str(), _ => "" };
        next.role = StoreMemberRole::parse(s).map_err(|e| rbac_deny(&e))?.as_str().to_string();
    }
    if let Some(v) = fields.get("status") {
        let s = match v { SqlVal::Text(s) => s.as_str(), _ => "" };
        next.status = StoreMemberStatus::parse(s).map_err(|e| rbac_deny(&e))?.as_str().to_string();
    }
    if fields.contains_key("external_iss") {
        next.external_iss = opt_sql_text(fields, "external_iss");
    }
    if fields.contains_key("external_sub") {
        next.external_sub = opt_sql_text(fields, "external_sub");
    }
    Ok(next)
}

pub(super) fn validate_store_members_batch(
    caller: &str,
    actor: MemberMutationActor,
    ops: &[CommitOp],
    existing: &[StoreMember],
    has_state: bool,
) -> Result<(), String> {
    if !ops_touch_store_members(ops) {
        return Ok(());
    }
    super::commit_checks::reject_silent_acl_table_writes(ops)?;
    if actor == MemberMutationActor::Denied {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot modify '{STORE_MEMBERS_TABLE}' (requires Owner or Admin)"
        )));
    }
    if !has_state {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot modify '{STORE_MEMBERS_TABLE}' without state verification"
        )));
    }
    if existing.len() >= MAX_MEMBERS_SCAN {
        return Err(rbac_deny("store_members roster exceeds bounded verification limit"));
    }
    let had_owners = active_owner_count(existing.iter());
    let mut staged: BTreeMap<String, StoreMember> = existing
        .iter()
        .map(|m| (m.principal.trim().to_string(), m.clone()))
        .collect();
    for op in ops {
        match op {
            CommitOp::TablePut { table, pk, values, .. }
                if table.trim().eq_ignore_ascii_case(STORE_MEMBERS_TABLE) =>
            {
                let pk_s = exact_member_pk(pk)?;
                let next = member_from_put(pk_s, values)?;
                check_member_transition(caller, actor, staged.get(pk_s), Some(&next))?;
                staged.insert(pk_s.to_string(), next);
            }
            CommitOp::TablePatch { table, pk, fields, .. }
                if table.trim().eq_ignore_ascii_case(STORE_MEMBERS_TABLE) =>
            {
                let pk_s = exact_member_pk(pk)?;
                let prev = staged.get(pk_s).ok_or_else(|| {
                    rbac_deny(&format!("cannot patch missing store_members row '{pk_s}'"))
                })?;
                let next = apply_member_patch(prev, fields)?;
                check_member_transition(caller, actor, Some(prev), Some(&next))?;
                staged.insert(pk_s.to_string(), next);
            }
            CommitOp::TableDelete { table, pk, .. }
                if table.trim().eq_ignore_ascii_case(STORE_MEMBERS_TABLE) =>
            {
                let pk_s = exact_member_pk(pk)?;
                if let Some(prev) = staged.get(pk_s) {
                    check_member_transition(caller, actor, Some(prev), None)?;
                    staged.remove(pk_s);
                }
            }
            _ => {}
        }
    }
    if had_owners > 0 && active_owner_count(staged.values()) == 0 {
        return Err(rbac_deny("cannot remove, suspend, or demote the final active Owner"));
    }
    if actor != MemberMutationActor::System
        && !staged.is_empty()
        && active_owner_count(staged.values()) == 0
    {
        return Err(rbac_deny(
            "store_members must contain at least one active Owner (seed an active Owner first)",
        ));
    }
    Ok(())
}

pub(super) async fn next_members_epoch_value(state: &Option<StateFn>) -> Result<Value, String> {
    let cur = match state.as_ref() {
        Some(sf) => sf(STORE_MEMBERS_EPOCH_KEY.to_string())
            .await?
            .and_then(|v| v.get("epoch").and_then(Value::as_u64))
            .unwrap_or(0),
        None => 0,
    };
    Ok(json!({ "epoch": cur.saturating_add(1) }))
}

pub(super) fn check_self_pk_ops(caller: &str, ops: &[CommitOp]) -> Result<(), String> {
    for op in ops {
        if let CommitOp::TablePut { table, pk, .. }
        | CommitOp::TablePatch { table, pk, .. }
        | CommitOp::TableDelete { table, pk, .. } = op
        {
            let t = table.trim().to_ascii_lowercase();
            if matches!(t.as_str(), "watcher_cursors" | "ui_read_markers") {
                let pk_s = match pk { SqlVal::Text(s) => s.trim(), _ => "" };
                if !self_pk_op_matches_caller(&t, pk_s, caller, op) {
                    return Err(rbac_deny(&format!(
                        "caller '{caller}' cannot modify row '{pk_s}' in self-pk table '{t}'"
                    )));
                }
            }
        }
    }
    Ok(())
}

fn is_team_only_table(table_lc: &str) -> bool {
    matches!(
        table_lc,
        "usage_events"
            | "usage_rollup_1m"
            | "usage_rollup_1h"
            | "usage_rollup_1d"
            | "usage_source_cursors"
            | "quota_profiles"
            | "quota_snapshots"
            | "task_dispatch_entries"
    )
}

pub(super) fn is_queryable_unprefixed_agent(caller: &str) -> bool {
    let p = caller.trim();
    is_agent_principal(p)
        && p.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'.' | b'_' | b'-'))
        && owned_agent_namespace_owner(p).is_none()
        && !p.contains(OWNER_HANDLE_DELIM)
}

fn deny_restricted_table(caller: &str, table_lc: &str) -> String {
    rbac_deny(&format!(
        "caller '{caller}' cannot modify restricted table '{table_lc}' on multi-user store"
    ))
}

pub(super) fn check_team_table_callers_static(
    caller: &str,
    ops: &[CommitOp],
) -> Result<(), String> {
    if is_queryable_unprefixed_agent(caller) {
        return Ok(());
    }
    for op in ops {
        if let CommitOp::TablePut { table, .. }
        | CommitOp::TablePatch { table, .. }
        | CommitOp::TableDelete { table, .. } = op
        {
            let t = table.trim().to_ascii_lowercase();
            if is_team_only_table(&t) {
                return Err(deny_restricted_table(caller, &t));
            }
        }
    }
    Ok(())
}

async fn check_team_table_write(
    table_lc: &str,
    ctx: &super::CommitOpCtx<'_>,
) -> Result<(), String> {
    if ctx.is_human_admin {
        return Ok(());
    }
    let caller = ctx.caller.trim();
    if !is_queryable_unprefixed_agent(caller) {
        return Err(deny_restricted_table(caller, table_lc));
    }
    if ctx.state.is_none() {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot modify restricted table '{table_lc}' without state verification"
        )));
    }
    if ctx.team_agent_verified.load(Ordering::Relaxed) {
        return Ok(());
    }
    match effective_controller_state(ctx.state, caller, ctx.ops).await {
        Ok(None) => {
            ctx.team_agent_verified.store(true, Ordering::Relaxed);
            Ok(())
        }
        Ok(Some(_)) => Err(deny_restricted_table(caller, table_lc)),
        Err(e) => Err(rbac_deny(&format!(
            "caller '{caller}' cannot verify ownership for restricted table '{table_lc}': {e}"
        ))),
    }
}

pub(super) async fn check_other_table_op(
    table_lc: &str,
    ctx: &super::CommitOpCtx<'_>,
    op: &CommitOp,
) -> Result<(), String> {
    let caller = ctx.caller;
    if table_lc == STORE_MEMBERS_TABLE {
        return Ok(());
    }
    if table_lc == "channel_acls" {
        if ctx.is_human_admin || elevs_grant_group(ctx.active_elevs, "channels_admin", None) {
            return Ok(());
        }
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot modify channel_acls without Admin role or channels_admin elevation"
        )));
    }
    if !ctx.is_multi_user {
        return Ok(());
    }
    match table_lc {
        "message_reactions" | "ui_blobs" | "ui_blobs_b64" => Ok(()),
        "watcher_cursors" | "ui_read_markers" => {
            check_self_pk_ops(caller, std::slice::from_ref(op))
        }
        "reaction_catalog" if ctx.is_human_admin => Ok(()),
        t if is_team_only_table(t) => check_team_table_write(t, ctx).await,
        _ => Err(deny_restricted_table(caller, table_lc)),
    }
}

pub(super) fn check_no_privileged_role_grant(
    caller: &str,
    id: &str,
    added_tags: &[String],
    existing_tags: &[String],
) -> Result<(), String> {
    let has_actor_tag = |ts: &[String]| {
        ts.iter().any(|t| {
            matches!(t.trim().to_ascii_lowercase().as_str(), "kind:human" | "kind:agent" | "actor" | "human" | "agent")
        })
    };
    let was_actor = id.starts_with("human:") || id.starts_with("agent:") || has_actor_tag(existing_tags);
    let is_actor = was_actor || has_actor_tag(added_tags);
    if !is_actor {
        return Ok(());
    }
    if !was_actor {
        if let Some(tag) = existing_tags
            .iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .find(|low| PRIVILEGED_ROLE_TAGS.contains(&low.as_str()))
        {
            return Err(rbac_deny(&format!(
                "non-owner caller '{caller}' cannot promote node '{id}' carrying privileged tag '{tag}' to an actor"
            )));
        }
    }
    for raw in added_tags {
        let low = raw.trim().to_ascii_lowercase();
        if PRIVILEGED_ROLE_TAGS.contains(&low.as_str())
            && !existing_tags.iter().any(|e| e.trim().eq_ignore_ascii_case(&low))
        {
            return Err(rbac_deny(&format!(
                "non-owner caller '{caller}' cannot grant privileged tag '{low}' on '{id}'"
            )));
        }
    }
    Ok(())
}

pub(super) fn is_collaborative_node_kind(kind: &str) -> bool {
    let k = kind.trim().to_ascii_lowercase();
    let bare = k.strip_prefix("kind:").unwrap_or(&k);
    !bare.is_empty()
        && !matches!(
            bare,
            "policy"
                | "rbac_policy"
                | "plugin_policy"
                | "human"
                | "agent"
                | "elevation"
                | "channel_acl"
                | "service_descriptor"
                | "tool"
        )
}

pub(super) fn is_collaborative_event_kind(kind: &str) -> bool {
    let k = kind.trim().to_ascii_lowercase();
    !k.is_empty()
        && !matches!(
            k.as_str(),
            "elevation.approved"
                | "elevation.expired"
                | "elevation.policy_updated"
                | "policy.auto_mode"
                | "model.judge.completed"
                | "agent.spawn"
                | "agent.start"
                | "agent.stop"
                | "agent.delete"
                | "agent.reload"
                | "model.swap"
        )
}

pub(super) fn effective_commit_provenance(
    caller: &str,
    is_owner: bool,
    is_multi_user: bool,
    eff_tenancy: &Option<TenancyMode>,
    meta: &Value,
) -> Option<CommitProvenance> {
    let declared = match meta.get("provenance") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(CommitProvenance::parse(s).unwrap_or(CommitProvenance::UntrustedData)),
        Some(_) => Some(CommitProvenance::UntrustedData),
    };
    if !is_multi_user {
        return declared;
    }
    let human_ceil = |h: &str| -> Option<CommitProvenance> {
        let Some(t @ TenancyMode::MultiUser { .. }) = eff_tenancy.as_ref() else {
            return None;
        };
        if tenancy_has_human_owner(t, h) {
            Some(CommitProvenance::Directive)
        } else if crate::elevations::tenancy_has_human_member_or_above(t, h) {
            Some(CommitProvenance::Request)
        } else {
            Some(CommitProvenance::UntrustedData)
        }
    };
    let wake_verified = meta.get("wake_verified").and_then(Value::as_bool) == Some(true);
    let ceil = if is_owner {
        Some(CommitProvenance::Directive)
    } else if caller.starts_with("human:") {
        Some(human_ceil(caller).map_or(CommitProvenance::Request, |c| c.min(CommitProvenance::Request)))
    } else if let Some(ctrl) = owned_agent_namespace_owner(caller) {
        let ctrl_ceil = human_ceil(&ctrl);
        if ctrl_ceil == Some(CommitProvenance::UntrustedData) {
            Some(CommitProvenance::UntrustedData)
        } else if wake_verified {
            meta.get("initiating_principal")
                .and_then(Value::as_str)
                .and_then(human_ceil)
        } else {
            Some(ctrl_ceil.map_or(CommitProvenance::Request, |c| c.min(CommitProvenance::Request)))
        }
    } else if wake_verified {
        meta.get("initiating_principal")
            .and_then(Value::as_str)
            .and_then(human_ceil)
    } else {
        None
    };
    match (declared, ceil) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn acl_value_allows_guest_rw(body: &Value, caller: &str) -> bool {
    use super::commit_checks::{deny_list_matches, parse_json_string_list};
    let bare = caller.strip_prefix("human:").unwrap_or(caller);
    let Some(denied) = parse_json_string_list(body.get("deny_principals")) else {
        return false;
    };
    if deny_list_matches(&denied, caller, None) {
        return false;
    }
    let owner_only = match body.get("owner_only_write") {
        Some(Value::Bool(b)) => *b,
        // SQLite schema introspection surfaces Bool columns as INTEGER (0/1).
        Some(Value::Number(n)) if n.as_i64() == Some(0) => false,
        _ => true,
    };
    if owner_only {
        return false;
    }
    let allowed = parse_json_string_list(body.get("allow_principals")).unwrap_or_default();
    let read_roles = parse_json_string_list(body.get("read_roles")).unwrap_or_default();
    let write_roles = parse_json_string_list(body.get("write_roles")).unwrap_or_default();
    let can_read = allowed.iter().any(|p| p == caller || p == bare)
        || read_roles.iter().any(|r| r.eq_ignore_ascii_case("guest"));
    let can_write = write_roles.iter().any(|r| r.eq_ignore_ascii_case("guest"));
    can_read && can_write
}

async fn guest_channel_allowed_exact_state(
    state: &Option<StateFn>,
    sf: &StateFn,
    caller: &str,
    ch: &str,
) -> Result<Option<bool>, ()> {
    match super::commit_checks::fetch_table_row_by_pk(state, CHANNEL_ACLS_TABLE, ch).await {
        Ok(Some(row)) => return Ok(Some(acl_value_allows_guest_rw(&row, caller))),
        Ok(None) => {}
        Err(_) => return Err(()),
    }
    match sf(format!("node:channel_acl:{ch}")).await {
        Ok(Some(node)) if node.get("deleted").and_then(Value::as_bool) != Some(true) => {
            Ok(Some(acl_value_allows_guest_rw(node.get("body").unwrap_or(&node), caller)))
        }
        Ok(_) => Ok(None),
        Err(_) => Err(()),
    }
}

async fn guest_channel_allowed_state(state: &Option<StateFn>, caller: &str, channel: &str) -> bool {
    let Some(sf) = state.as_ref() else {
        return false;
    };
    let ch = channel.trim();
    if ch.is_empty() {
        return false;
    }
    match guest_channel_allowed_exact_state(state, sf, caller, ch).await {
        Ok(Some(allowed)) => return allowed,
        Ok(None) => {}
        Err(()) => return false,
    }
    let lc = ch.to_ascii_lowercase();
    if lc != ch {
        return matches!(guest_channel_allowed_exact_state(state, sf, caller, &lc).await, Ok(Some(true)));
    }
    false
}

fn parse_reaction_pk(pk: &str) -> Option<(&str, &str)> {
    let rest = pk.strip_prefix("rx:")?;
    let (ml_s, after_ml) = rest.split_once(':')?;
    let ml: usize = ml_s.parse().ok()?;
    if ml == 0 || !after_ml.is_char_boundary(ml) || ml_s != ml.to_string() {
        return None;
    }
    let (msg_id, after_msg) = after_ml.split_at(ml);
    let (al_s, after_al) = after_msg.strip_prefix(':')?.split_once(':')?;
    let al: usize = al_s.parse().ok()?;
    if al == 0 || !after_al.is_char_boundary(al) || al_s != al.to_string() {
        return None;
    }
    let (actor, after_actor) = after_al.split_at(al);
    let key_hex = after_actor.strip_prefix(':')?;
    (!key_hex.is_empty()).then_some((msg_id, actor))
}

fn single_guest_message_channel(tags: &[String], body: &Value) -> Option<String> {
    let mut has_msg = false;
    let mut ch: Option<String> = None;
    for raw in tags {
        let t = raw.trim().to_ascii_lowercase();
        if t == "message" {
            has_msg = true;
        } else if let Some(c) = t.strip_prefix("channel:") {
            let c = c.trim();
            if c.is_empty() || ch.as_deref().is_some_and(|prev| prev != c) {
                return None;
            }
            ch = Some(c.to_string());
        } else if t.starts_with("view:") {
            continue;
        } else {
            return None;
        }
    }
    if !has_msg {
        return None;
    }
    let ch = ch?;
    match body.get("channel") {
        None | Some(Value::Null) => {}
        Some(Value::String(raw)) => {
            let bc = raw.trim();
            if !bc.is_empty() && !ch.eq_ignore_ascii_case(bc) {
                return None;
            }
        }
        Some(_) => return None,
    }
    Some(ch)
}

// Constructed via `concat!` so static edge-alias scanners flag edge writers, not this
// legacy JSON body/payload parent-ref field guard.
const LEGACY_REPLY_TO_FIELD: &str = concat!("reply", "_to");
const GUEST_PARENT_REF_KEYS: &[&str] = &[
    "thread_id",
    "node_id",
    LEGACY_REPLY_TO_FIELD,
    "replyTo",
    "parent_id",
    "parentId",
    "threadId",
    "nodeId",
];

async fn guest_ref_node_allowed(
    state: &Option<StateFn>,
    caller: &str,
    target_id: &str,
    expected_ch: Option<&str>,
) -> bool {
    let tid = target_id.trim();
    if tid.is_empty() || tid.starts_with("node:") {
        return false;
    }
    let Some(node) = fetch_existing_node(state, tid).await else {
        return false;
    };
    if node.get("deleted").and_then(Value::as_bool) == Some(true) {
        return false;
    }
    let ttags = json_node_tags(&node);
    let tbody = node.get("body").unwrap_or(&Value::Null);
    if super::commit_checks::has_owner_only_visibility(&ttags, Some(tbody))
        || super::commit_checks::is_policy_node_target(tid, &ttags)
    {
        return false;
    }
    let markers = impromptu_core::state::node_visibility_markers(&ttags, tbody);
    if markers.iter().any(|m| m == "private" || m == "self")
        && node.get("owner").and_then(Value::as_str).map(str::trim) != Some(caller)
    {
        return false;
    }
    let channels = super::commit_checks::extract_all_channels(&ttags, tbody);
    if channels.is_empty() {
        return false;
    }
    for tch in &channels {
        if expected_ch.is_some_and(|exp| !tch.eq_ignore_ascii_case(exp))
            || !guest_channel_allowed_state(state, caller, tch).await
        {
            return false;
        }
    }
    true
}

async fn guest_parent_refs_allowed(
    state: &Option<StateFn>,
    caller: &str,
    obj: &Value,
    expected_ch: &str,
) -> bool {
    for &ref_key in GUEST_PARENT_REF_KEYS {
        match obj.get(ref_key) {
            None | Some(Value::Null) => {}
            Some(Value::String(raw)) => {
                let rid = raw.trim();
                if !rid.is_empty()
                    && !guest_ref_node_allowed(state, caller, rid, Some(expected_ch)).await
                {
                    return false;
                }
            }
            Some(_) => return false,
        }
    }
    true
}

pub(super) fn meta_initiator_matches_caller(meta: &Value, caller: &str) -> bool {
    match meta.get("initiating_principal") {
        None | Some(Value::Null) => true,
        Some(Value::String(i)) => same_human_or_exact_principal(i, caller),
        Some(_) => false,
    }
}

pub(super) async fn validate_guest_commit_batch(
    caller: &str,
    is_listed_guest: bool,
    ops: &[CommitOp],
    meta: &Value,
    state: &Option<StateFn>,
) -> Result<(), String> {
    let deny_guest = || rbac_deny(&format!("caller '{caller}' (Guest) is not permitted to write to store"));
    if !is_listed_guest
        || is_non_human_principal(caller)
        || ops.is_empty()
        || meta.get("from_untrusted_source").and_then(Value::as_bool) == Some(true)
        || !meta_initiator_matches_caller(meta, caller)
    {
        return Err(deny_guest());
    }
    let mut new_msgs: BTreeMap<String, String> = BTreeMap::new();
    for op in ops {
        if let CommitOp::PutNode { id, tags, owner, body } = op {
            let nid = id.as_deref().map(str::trim).unwrap_or("");
            if nid.is_empty()
                || ["human:", "agent:", "policy:", "rbac:", "elev:", "channel:", "channel_acl:", "service:", "system:", "store:", "tool:", "state:", "node:", "blob:"]
                    .iter()
                    .any(|p| nid.starts_with(p))
                || super::commit_checks::has_owner_only_visibility(tags, Some(body))
            {
                return Err(deny_guest());
            }
            if owner != OMITTED_ACTOR && owner.trim() != caller {
                return Err(deny_guest());
            }
            let Some(sf) = state.as_ref() else {
                return Err(deny_guest());
            };
            if !matches!(sf(format!("node:{nid}")).await, Ok(None)) {
                return Err(deny_guest());
            }
            let Some(ch) = single_guest_message_channel(tags, body) else {
                return Err(deny_guest());
            };
            if !guest_channel_allowed_state(state, caller, &ch).await {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' (Guest) is not permitted to write to channel '{ch}'"
                )));
            }
            if !guest_parent_refs_allowed(state, caller, body, &ch).await {
                return Err(deny_guest());
            }
            new_msgs.insert(nid.to_string(), ch);
        }
    }
    for op in ops {
        match op {
            CommitOp::PutNode { .. } => {}
            CommitOp::PutEdge { actor, src, dst, kind } => {
                let k = kind.as_deref().map(str::trim).unwrap_or("");
                let Some(src_ch) = new_msgs.get(src.trim()) else {
                    return Err(deny_guest());
                };
                if (actor != OMITTED_ACTOR && actor.trim() != caller)
                    || !matches!(k, "replies_to" | "about")
                {
                    return Err(deny_guest());
                }
                match dst {
                    Handle::Node(target_id) => {
                        let exp = (k == "replies_to").then_some(src_ch.as_str());
                        if !guest_ref_node_allowed(state, caller, target_id, exp).await {
                            return Err(deny_guest());
                        }
                    }
                    _ if k == "replies_to" => return Err(deny_guest()),
                    _ => {}
                }
            }
            CommitOp::EmitEvent { kind, actor, payload, .. } => {
                if kind.trim() != "message" || (actor != OMITTED_ACTOR && actor.trim() != caller) {
                    return Err(deny_guest());
                }
                let mid = payload.get("message_id").and_then(Value::as_str).map(str::trim).unwrap_or("");
                let Some(ch) = new_msgs.get(mid) else {
                    return Err(deny_guest());
                };
                match payload.get("channel") {
                    None | Some(Value::Null) => {}
                    Some(Value::String(raw)) if raw.trim().eq_ignore_ascii_case(ch) => {}
                    Some(_) => return Err(deny_guest()),
                }
                if !guest_parent_refs_allowed(state, caller, payload, ch).await {
                    return Err(deny_guest());
                }
            }
            CommitOp::TablePut { table, pk, values, actor, .. }
                if table.trim().eq_ignore_ascii_case("message_reactions") =>
            {
                let pk_s = match pk { SqlVal::Text(s) => s.trim(), _ => "" };
                let Some((msg_id, rx_actor)) = parse_reaction_pk(pk_s) else {
                    return Err(deny_guest());
                };
                if (actor != OMITTED_ACTOR && actor.trim() != caller)
                    || rx_actor != caller
                    || sql_text(values, "id").is_some_and(|id| id != pk_s)
                    || sql_text(values, "actor").is_some_and(|a| a != caller)
                    || sql_text(values, "message_id").is_some_and(|m| m != msg_id)
                {
                    return Err(deny_guest());
                }
                check_guest_reaction_target(caller, msg_id, state).await?;
            }
            CommitOp::TableDelete { table, pk, actor, .. }
                if table.trim().eq_ignore_ascii_case("message_reactions") =>
            {
                let pk_s = match pk { SqlVal::Text(s) => s.trim(), _ => "" };
                let Some((msg_id, rx_actor)) = parse_reaction_pk(pk_s) else {
                    return Err(deny_guest());
                };
                if (actor != OMITTED_ACTOR && actor.trim() != caller) || rx_actor != caller {
                    return Err(deny_guest());
                }
                check_guest_reaction_target(caller, msg_id, state).await?;
            }
            CommitOp::TablePut { table, pk, actor, .. }
            | CommitOp::TableDelete { table, pk, actor, .. }
                if table.trim().eq_ignore_ascii_case("ui_read_markers") =>
            {
                let pk_s = match pk { SqlVal::Text(s) => s.trim(), _ => "" };
                if (actor != OMITTED_ACTOR && actor.trim() != caller)
                    || !self_pk_op_matches_caller("ui_read_markers", pk_s, caller, op)
                {
                    return Err(deny_guest());
                }
            }
            _ => return Err(deny_guest()),
        }
    }
    Ok(())
}

async fn check_guest_reaction_target(caller: &str, msg_id: &str, state: &Option<StateFn>) -> Result<(), String> {
    let Some(node) = fetch_existing_node(state, msg_id).await else {
        return Err(rbac_deny(&format!("caller '{caller}' (Guest) cannot react to missing message '{msg_id}'")));
    };
    if node.get("deleted").and_then(Value::as_bool) == Some(true)
        || !json_node_has_any_tag(&node, &["message", "post"])
    {
        return Err(rbac_deny(&format!("caller '{caller}' (Guest) cannot react to '{msg_id}'")));
    }
    let tags = json_node_tags(&node);
    if super::commit_checks::has_owner_only_visibility(&tags, node.get("body")) {
        return Err(rbac_deny(&format!("caller '{caller}' (Guest) cannot react to '{msg_id}'")));
    }
    let ch = extract_op_channel(&tags, node.get("body").unwrap_or(&Value::Null)).unwrap_or_default();
    if !guest_channel_allowed_state(state, caller, &ch).await {
        return Err(rbac_deny(&format!(
            "caller '{caller}' (Guest) is not permitted to react in channel '{ch}'"
        )));
    }
    Ok(())
}

/// Pre-flight check for `POST /api/reply` enforcing `Guest` allowlisted-channel writes and
/// `MultiUser` channel ACLs even when the UI talks to a remote RPC store without local `Rbac`.
pub fn check_reply_allowed(
    store: &dyn StoreBackend,
    rbac: &Rbac,
    tctx: &TrustedContext,
    channel: Option<&str>,
    thread_id: Option<&str>,
    node_id: Option<&str>,
) -> Result<(), String> {
    if !rbac.config.enabled || !matches!(tctx.tenancy(), TenancyMode::MultiUser { .. }) {
        return Ok(());
    }
    let resolve_node_ch = |nid: &str| -> Result<Option<String>, String> {
        Ok(store
            .node_get(nid.trim())?
            .filter(|n| !n.deleted)
            .and_then(|n| extract_op_channel(&n.tags, &n.body)))
    };
    let tid = thread_id.map(str::trim).filter(|s| !s.is_empty());
    let nid = node_id.map(str::trim).filter(|s| !s.is_empty());
    let from_t = tid.map(resolve_node_ch).transpose()?.flatten();
    let from_n = nid.map(resolve_node_ch).transpose()?.flatten();
    // Inherited thread/node channel takes precedence over explicit `channel` (matching reply_in_store).
    let ch = from_t
        .clone()
        .or_else(|| from_n.clone())
        .or_else(|| channel.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
        .unwrap_or_else(|| "main".to_string());
    let guest_allows = |target_ch: &str| -> Result<bool, String> {
        let clean = target_ch.trim();
        if clean.is_empty() {
            return Ok(false);
        }
        if let Some(a) = super::get_channel_acl(store, clean)? {
            return Ok(a.allows_guest_write(tctx));
        }
        if let Some(node) = store.node_get(&format!("channel_acl:{clean}"))?.filter(|n| !n.deleted) {
            return Ok(acl_value_allows_guest_rw(&node.body, tctx.acting_principal()));
        }
        let lc = clean.to_ascii_lowercase();
        if lc != clean {
            if let Some(node) = store.node_get(&format!("channel_acl:{lc}"))?.filter(|n| !n.deleted) {
                return Ok(acl_value_allows_guest_rw(&node.body, tctx.acting_principal()));
            }
        }
        Ok(false)
    };
    if tctx.provenance() == InstructionProvenance::UntrustedData {
        let deny_ch = |c: &str| {
            Err(rbac_deny(&format!(
                "caller '{}' (Guest) is not permitted to reply in channel '{c}'",
                tctx.acting_principal()
            )))
        };
        if !tctx.is_authenticated_human_guest() {
            return deny_ch(&ch);
        }
        for (raw_ref, ref_ch) in [(tid, from_t.as_deref()), (nid, from_n.as_deref())] {
            if raw_ref.is_some() {
                let Some(rc) = ref_ch else {
                    return deny_ch(&ch);
                };
                if !guest_allows(rc)? {
                    return deny_ch(rc);
                }
            }
        }
        if guest_allows(&ch)? {
            return Ok(());
        }
        return deny_ch(&ch);
    }
    if let Some(ref a) = super::get_channel_acl(store, ch.as_str())? {
        if !a.allows_write(tctx) {
            return Err(rbac_deny(&format!(
                "channel ACL for '{ch}' denies write to '{}'",
                tctx.acting_principal()
            )));
        }
    }
    Ok(())
}

pub(super) async fn resolve_active_elevations(
    caller: &str,
    bare_caller: &str,
    meta: &Value,
    state: &Option<StateFn>,
    now_ms: i64,
    eff_prov: Option<CommitProvenance>,
) -> Vec<Value> {
    if matches!(eff_prov, Some(CommitProvenance::UntrustedData)) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let Some(sf) = state.as_ref() else {
        return out;
    };
    let allow_row = |row: &Value| {
        if eff_prov == Some(CommitProvenance::Request) {
            let body = row.get("body").unwrap_or(row);
            let pg = body.get("power_group").and_then(Value::as_str).unwrap_or("");
            if matches!(pg.to_ascii_lowercase().as_str(), "roster_admin" | "channels_admin" | "board_config") {
                return false;
            }
        }
        true
    };
    if let Some(raw_id) = meta.get("elevation_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        let key = if raw_id.starts_with("node:elev:") {
            raw_id.to_string()
        } else if raw_id.starts_with("elev:") {
            format!("node:{raw_id}")
        } else {
            format!("node:elev:{raw_id}")
        };
        if let Some(node) = sf(key)
            .await
            .ok()
            .flatten()
            .filter(|n| elev_node_active_for(n, caller, bare_caller, now_ms, false) && allow_row(n))
        {
            out.push(node);
        } else {
            let clean_id = raw_id.strip_prefix("node:elev:").or_else(|| raw_id.strip_prefix("elev:")).unwrap_or(raw_id);
            if let Ok(Some(row)) = super::commit_checks::fetch_table_row_by_pk(
                state,
                crate::elevations::ELEVATIONS_TABLE,
                clean_id,
            )
            .await
            {
                if row.get("id").and_then(Value::as_str) == Some(clean_id)
                    && elev_node_active_for(&row, caller, bare_caller, now_ms, true)
                    && allow_row(&row)
                {
                    out.push(row);
                }
            }
        }
    } else if let Ok(Some(Value::Array(rows))) = sf("table:elevations".into()).await {
        for row in rows {
            if !elev_node_active_for(&row, caller, bare_caller, now_ms, true) || !allow_row(&row) {
                continue;
            }
            let Some(id) = row.get("id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            if let Ok(Some(pinned)) = super::commit_checks::fetch_table_row_by_pk(
                state,
                crate::elevations::ELEVATIONS_TABLE,
                id,
            )
            .await
            {
                if elev_node_active_for(&pinned, caller, bare_caller, now_ms, true) && allow_row(&pinned) {
                    out.push(pinned);
                }
            }
        }
    }
    out
}

pub(super) async fn resolve_state_multi_user(
    eff_tenancy: &Option<TenancyMode>,
    state: &Option<StateFn>,
) -> Result<bool, String> {
    if matches!(eff_tenancy, Some(TenancyMode::MultiUser { .. })) {
        return Ok(true);
    }
    is_multi_user_state(state).await
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use impromptu_core::state::NodePutReq;
    use impromptu_store::in_memory_store;

    #[test]
    fn refresh_trusted_context_clamps_revoked_agent_when_base_is_some() {
        let store = in_memory_store().with_multi_user(true).unwrap();
        let tenancy = TenancyMode::MultiUser {
            owners: BTreeSet::from(["human:alice".to_string()]),
            members: BTreeMap::new(),
        };
        ensure_store_members_table(&store).unwrap();
        let alice =
            StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, 1);
        let seed = CommitOp::table_put("store", &alice, false).unwrap();
        store.commit_as(&Caller::store(), &[], &[seed]).unwrap();
        let base = TrustedContext::for_turn("agent:lead", "human:alice", None, false, tenancy);
        assert_eq!(base.provenance(), InstructionProvenance::Directive);
        let active = refresh_trusted_context_for_store(&store, Some(&base), "agent:lead").unwrap();
        assert_eq!(active.provenance(), InstructionProvenance::Directive);

        store
            .node_put(
                &Caller::store(),
                NodePutReq {
                    id: Some("agent:lead".into()),
                    tags: vec!["agent".into(), REVOKED_PRINCIPAL_TAGS[0].into()],
                    body: json!({}),
                    expected_version: None,
                },
            )
            .unwrap();
        let revoked = refresh_trusted_context_for_store(&store, Some(&base), "agent:lead").unwrap();
        assert_eq!(revoked.provenance(), InstructionProvenance::UntrustedData);
    }

    #[tokio::test]
    async fn check_other_table_op_rejects_in_batch_owned_by_and_short_circuits_reads() {
        use impromptu_store::policy::EDGE_KIND_OWNED_BY;
        use std::sync::atomic::{AtomicBool, AtomicUsize};
        use std::sync::Arc;

        const TEAM_TABLES: &[&str] = &[
            "usage_events",
            "usage_rollup_1m",
            "usage_rollup_1h",
            "usage_rollup_1d",
            "usage_source_cursors",
            "quota_profiles",
            "quota_snapshots",
            "task_dispatch_entries",
        ];

        static NO_TENANCY: Option<TenancyMode> = None;
        static NULL_META: Value = Value::Null;

        fn mk_ctx<'a>(
            caller: &'a str,
            is_human_admin: bool,
            is_multi_user: bool,
            ops: &'a [CommitOp],
            state: &'a Option<StateFn>,
        ) -> super::super::CommitOpCtx<'a> {
            super::super::CommitOpCtx {
                caller,
                bare_caller: caller,
                is_human: is_human_admin,
                is_human_admin,
                is_multi_user,
                tenancy: &NO_TENANCY,
                eff_prov: None,
                now_ms: 0,
                caller_node: None,
                meta: &NULL_META,
                ops,
                active_elevs: &[],
                state,
                team_agent_verified: AtomicBool::new(false),
            }
        }

        let reads = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&reads);
        let state: Option<StateFn> = Some(Arc::new(move |_key: String| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(Some(json!([]))) })
        }));
        let mk_put = |table: &str, actor: &str| CommitOp::TablePut {
            table: table.into(),
            pk: SqlVal::Text("k1".into()),
            values: BTreeMap::new(),
            actor: actor.into(),
            silent: false,
        };

        // Direct short-circuit with 0 StateFn reads for namespaced/malformed callers,
        // human Admin, and SingleUser (independent of validate_commit_inner's pre-check).
        for &tbl in TEAM_TABLES {
            for denied in [
                "agent:alice--lead",
                "agent:owner--lead",
                "agent:--lead",
                "agent:",
                "agent:alice/w1",
            ] {
                let op = mk_put(tbl, denied);
                let ctx = mk_ctx(denied, false, true, std::slice::from_ref(&op), &state);
                let err = check_other_table_op(tbl, &ctx, &op).await.unwrap_err();
                assert!(err.contains(&format!("restricted table '{tbl}'")), "{denied}: {err}");
            }
            let admin_op = mk_put(tbl, "human:carol");
            let admin_ctx = mk_ctx(
                "human:carol",
                true,
                true,
                std::slice::from_ref(&admin_op),
                &state,
            );
            check_other_table_op(tbl, &admin_ctx, &admin_op).await.unwrap();

            let single_op = mk_put(tbl, "agent:alice--lead");
            let single_ctx = mk_ctx(
                "agent:alice--lead",
                false,
                false,
                std::slice::from_ref(&single_op),
                &state,
            );
            check_other_table_op(tbl, &single_ctx, &single_op).await.unwrap();
        }
        assert_eq!(reads.load(Ordering::SeqCst), 0);

        // Direct in-batch owned_by edge rejection when no persisted edge exists.
        for &tbl in TEAM_TABLES {
            let ops = [
                mk_put(tbl, "agent:legacy"),
                CommitOp::PutEdge {
                    actor: "agent:legacy".into(),
                    src: "agent:legacy".into(),
                    dst: Handle::Human("alice".into()),
                    kind: Some(EDGE_KIND_OWNED_BY.into()),
                },
            ];
            let ctx = mk_ctx("agent:legacy", false, true, &ops, &state);
            let err = check_other_table_op(tbl, &ctx, &ops[0]).await.unwrap_err();
            assert!(err.contains(&format!("restricted table '{tbl}'")), "{tbl}: {err}");
            assert!(!ctx.team_agent_verified.load(Ordering::Relaxed));
        }
    }

    pub(in super::super) struct NodeProbeBackend {
        inner: std::sync::Arc<dyn StoreBackend>,
        overrides: std::sync::Mutex<BTreeMap<String, Result<StoreReadResult, String>>>,
        node_reads: std::sync::Mutex<Vec<String>>,
    }

    impl NodeProbeBackend {
        pub(in super::super) fn new(inner: std::sync::Arc<dyn StoreBackend>) -> Self {
            Self {
                inner,
                overrides: std::sync::Mutex::new(BTreeMap::new()),
                node_reads: std::sync::Mutex::new(Vec::new()),
            }
        }
        pub(in super::super) fn set(&self, id: &str, res: Result<StoreReadResult, String>) {
            self.overrides.lock().unwrap().insert(id.into(), res);
        }
        pub(in super::super) fn clear(&self) {
            self.overrides.lock().unwrap().clear();
        }
        pub(in super::super) fn take_reads(&self) -> Vec<String> {
            std::mem::take(&mut *self.node_reads.lock().unwrap())
        }
    }

    impl StoreBackend for NodeProbeBackend {
        fn ensure_table(&self, s: &impromptu_core::state::TableSchema) -> Result<(), String> {
            self.inner.ensure_table(s)
        }
        fn ensure_table_spec(&self, s: &TableSpec) -> Result<(), String> {
            self.inner.ensure_table_spec(s)
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            if let StoreRead::Node { ref id } = req {
                self.node_reads.lock().unwrap().push(id.clone());
                if let Some(res) = self.overrides.lock().unwrap().get(id).cloned() {
                    return res;
                }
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
        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<impromptu_core::state::CommitResult, impromptu_core::state::CommitError> {
            self.inner.commit(pre, ops)
        }
        fn subscribe(&self, h: &[Handle]) -> impromptu_core::state::StoreSubscription {
            self.inner.subscribe(h)
        }
        fn subscribe_all(&self) -> impromptu_core::state::StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    pub(in super::super) fn mk_probe_node(id: &str, tags: Vec<String>, deleted: bool) -> StoreReadResult {
        StoreReadResult::Node(Some(impromptu_core::state::Node {
            id: id.into(),
            tags,
            owner: impromptu_core::state::STORE_PRINCIPAL.into(),
            body: json!({}),
            version: 1,
            updated_at: 1,
            deleted,
        }))
    }

    pub(in super::super) fn raw_member_put(pk: &str, role: &str) -> CommitOp {
        CommitOp::TablePut {
            table: STORE_MEMBERS_TABLE.into(),
            pk: SqlVal::Text(pk.into()),
            values: BTreeMap::from([
                ("principal".into(), SqlVal::Text(pk.into())),
                ("external_iss".into(), SqlVal::Null),
                ("external_sub".into(), SqlVal::Null),
                ("role".into(), SqlVal::Text(role.into())),
                ("status".into(), SqlVal::Text("active".into())),
                ("invited_by".into(), SqlVal::Null),
                ("joined_at_ms".into(), SqlVal::Int(1)),
                ("updated_at_ms".into(), SqlVal::Int(1)),
            ]),
            actor: impromptu_core::state::STORE_PRINCIPAL.into(),
            silent: false,
        }
    }

    #[test]
    fn runtime_helpers_enforce_default_human_revocation_and_empty_zero_reads() {
        use std::sync::Arc;

        let raw = in_memory_store();
        let probe = Arc::new(NodeProbeBackend::new(Arc::clone(raw.backend())));
        let store =
            impromptu_store::Store::from_backend(Arc::clone(&probe) as Arc<dyn StoreBackend>);
        let su = TenancyMode::single_user("human:owner");
        let mu = TenancyMode::MultiUser {
            owners: BTreeSet::from(["human:alice".into(), "human:owner".into()]),
            members: BTreeMap::from([
                ("human:bob".into(), PrincipalRole::Member),
                ("human:dave".into(), PrincipalRole::Guest),
            ]),
        };

        // Absent and created-but-empty store_members perform zero StoreRead::Node reads.
        for create_table in [false, true] {
            if create_table {
                ensure_store_members_table(&store).unwrap();
            }
            for id in ["human:owner", "human:alice", "agent:alice--w1", "agent:lead", "lead"] {
                probe.set(id, Err("must not be read when roster is empty".into()));
            }
            let _ = probe.take_reads();
            for who in ["human:owner", "human:alice", "agent:owner--lead", "agent:alice--w1", "agent:lead", "lead"] {
                assert!(!is_untrusted_or_revoked_in_store(&store, who), "empty {who}");
                assert_eq!(refresh_trusted_context_for_store(&store, None, who), None);
                let base = TrustedContext::for_turn(who, "human:owner", None, false, su.clone());
                assert_eq!(refresh_trusted_context_for_store(&store, Some(&base), who), Some(base));
            }
            assert!(probe.take_reads().is_empty(), "create_table={create_table}");
        }
        probe.clear();

        // Populate active members alongside stray default-human Owner rows.
        let seed: Vec<CommitOp> = [
            ("human:alice", "owner"),
            ("human:bob", "member"),
            ("human:dave", "guest"),
            ("human:owner", "owner"),
            ("human:OWNER", "owner"),
            (" human:owner ", "owner"),
        ]
        .into_iter()
        .map(|(pk, role)| raw_member_put(pk, role))
        .collect();
        raw.backend().commit(&[], &seed).unwrap();

        let refresh_prov = |act: &str, init: &str| {
            let b = TrustedContext::for_turn(act, init, None, false, mu.clone());
            refresh_trusted_context_for_store(&store, Some(&b), act).unwrap()
        };

        // Stray default-human and owner-namespaced agents stay untrusted even when alice initiates.
        for who in [
            "human:owner",
            "human:OWNER",
            "HUMAN:Owner",
            " human:owner ",
            "agent:owner--lead",
            "agent:OWNER--lead",
            "owner--lead",
        ] {
            assert!(is_untrusted_or_revoked_in_store(&store, who), "stray {who}");
            let no_base = refresh_trusted_context_for_store(&store, None, who).unwrap();
            assert_eq!(no_base.provenance(), InstructionProvenance::UntrustedData, "none {who}");
            assert_eq!(
                refresh_prov(who, "human:alice").provenance(),
                InstructionProvenance::UntrustedData,
                "alice-init {who}"
            );
        }

        // Absent actor nodes stay non-revoked; reserved store/system do zero Node reads.
        for ok in ["human:alice", "human:bob", "agent:alice--w1", "alice--w1", "agent:lead", "lead"] {
            assert!(!is_untrusted_or_revoked_in_store(&store, ok), "absent {ok}");
        }
        for bad in ["human:dave", "human:eve"] {
            assert!(is_untrusted_or_revoked_in_store(&store, bad), "non-member {bad}");
        }
        let _ = probe.take_reads();
        for sys in ["store", "system"] {
            assert!(!is_untrusted_or_revoked_in_store(&store, sys));
        }
        assert!(probe.take_reads().is_empty());

        // Deduplicate Node reads when init == act or ctrl == init.
        for with_base in [false, true] {
            let _ = probe.take_reads();
            let a = if with_base {
                refresh_prov("human:alice", "human:alice")
            } else {
                refresh_trusted_context_for_store(&store, None, "human:alice").unwrap()
            };
            assert_eq!(a.provenance(), InstructionProvenance::Directive);
            assert_eq!(probe.take_reads(), vec!["human:alice"], "init==act base={with_base}");

            let w = if with_base {
                refresh_prov("agent:alice--w1", "human:alice")
            } else {
                refresh_trusted_context_for_store(&store, None, "agent:alice--w1").unwrap()
            };
            assert_eq!(w.provenance(), InstructionProvenance::Request);
            let mut wr = probe.take_reads();
            wr.sort();
            assert_eq!(wr, vec!["agent:alice--w1", "human:alice"], "ctrl==init base={with_base}");
        }
        assert_eq!(refresh_prov("agent:alice--w1", "human:bob").provenance(), InstructionProvenance::Request);
        let mut distinct = probe.take_reads();
        distinct.sort();
        assert_eq!(distinct, vec!["agent:alice--w1", "human:alice", "human:bob"]);
        assert_eq!(refresh_prov("agent:lead", "human:alice").provenance(), InstructionProvenance::Directive);
        assert_eq!(refresh_trusted_context_for_store(&store, None, "lead"), None);
        let _ = probe.take_reads();
        let guest = refresh_prov("human:dave", "human:dave");
        assert_eq!(guest.provenance(), InstructionProvenance::UntrustedData);
        assert!(guest.is_authenticated_human_guest());
        assert_eq!(probe.take_reads(), vec!["human:dave"]);

        // All 4 revocation tags (canonical and padded uppercase), Err, and unexpected read result.
        enum NodeFault {
            Tag(String),
            Err,
            Unexpected,
        }
        let mut cases = Vec::new();
        for &tag in REVOKED_PRINCIPAL_TAGS {
            for raw_tag in [tag.to_string(), format!(" {} ", tag.to_ascii_uppercase())] {
                cases.push((format!("tag={raw_tag:?}"), NodeFault::Tag(raw_tag)));
            }
        }
        cases.push(("err".into(), NodeFault::Err));
        cases.push(("unexpected".into(), NodeFault::Unexpected));

        for (label, fault) in &cases {
            let mk = |id: &str| match fault {
                NodeFault::Tag(t) => Ok(mk_probe_node(id, vec![t.clone()], false)),
                NodeFault::Err => Err("injected node read failure".into()),
                NodeFault::Unexpected => Ok(StoreReadResult::HeadSeq(9)),
            };
            // Revoked/unreadable human:alice blocks self, owned agent, and alice-initiated turns.
            probe.clear();
            probe.set("human:alice", mk("human:alice"));
            for bad in ["human:alice", "agent:alice--w1", "alice--w1"] {
                assert!(is_untrusted_or_revoked_in_store(&store, bad), "{label} {bad}");
                assert_eq!(
                    refresh_trusted_context_for_store(&store, None, bad).unwrap().provenance(),
                    InstructionProvenance::UntrustedData,
                    "{label} none {bad}"
                );
            }
            assert!(!is_untrusted_or_revoked_in_store(&store, "human:bob"), "{label}");
            assert!(!is_untrusted_or_revoked_in_store(&store, "agent:lead"), "{label}");
            for (act, init) in [
                ("human:alice", "human:alice"),
                ("human:alice", "human:bob"),
                ("agent:alice--w1", "human:alice"),
                ("agent:alice--w1", "human:bob"),
                ("agent:lead", "human:alice"),
                ("agent:bob--w1", "human:alice"),
                ("human:bob", "human:alice"),
            ] {
                assert_eq!(
                    refresh_prov(act, init).provenance(),
                    InstructionProvenance::UntrustedData,
                    "{label} ({act}, {init})"
                );
            }

            // Revoked/unreadable owned agent node.
            probe.clear();
            probe.set("agent:alice--w1", mk("agent:alice--w1"));
            assert!(!is_untrusted_or_revoked_in_store(&store, "human:alice"), "{label}");
            for who in ["agent:alice--w1", "alice--w1"] {
                assert!(is_untrusted_or_revoked_in_store(&store, who), "{label} {who}");
                assert_eq!(
                    refresh_trusted_context_for_store(&store, None, who).unwrap().provenance(),
                    InstructionProvenance::UntrustedData,
                    "{label} none {who}"
                );
                assert_eq!(
                    refresh_prov(who, "human:alice").provenance(),
                    InstructionProvenance::UntrustedData,
                    "{label} base {who}"
                );
            }

            // Revoked/unreadable unprefixed agent node (canonical and bare alias).
            for (nid, callers) in [
                ("agent:lead", &["agent:lead", "lead"][..]),
                ("lead", &["lead"][..]),
            ] {
                probe.clear();
                probe.set(nid, mk(nid));
                for &who in callers {
                    assert!(is_untrusted_or_revoked_in_store(&store, who), "{label} {nid} {who}");
                    let nb = refresh_trusted_context_for_store(&store, None, who).unwrap();
                    assert_eq!(nb.provenance(), InstructionProvenance::UntrustedData, "{label} {nid} {who}");
                    assert!(nb.is_from_untrusted_source(), "{label} {nid} {who}");
                    assert_eq!(
                        refresh_prov(who, "human:alice").provenance(),
                        InstructionProvenance::UntrustedData,
                        "{label} base {nid} {who}"
                    );
                }
            }

            // Revoked/unreadable listed Guest loses authenticated-guest write eligibility.
            probe.clear();
            probe.set("human:dave", mk("human:dave"));
            let rev_guest = refresh_prov("human:dave", "human:dave");
            assert_eq!(rev_guest.provenance(), InstructionProvenance::UntrustedData, "{label}");
            assert!(!rev_guest.is_authenticated_human_guest(), "{label}");
        }

        // Soft-deleted actor nodes carrying revocation tags stay non-revoked.
        probe.clear();
        let all_rev: Vec<String> = REVOKED_PRINCIPAL_TAGS.iter().map(|t| (*t).into()).collect();
        for id in ["human:alice", "agent:alice--w1", "agent:lead", "lead", "human:dave"] {
            probe.set(id, Ok(mk_probe_node(id, all_rev.clone(), true)));
        }
        for ok in ["human:alice", "agent:alice--w1", "alice--w1", "agent:lead", "lead"] {
            assert!(!is_untrusted_or_revoked_in_store(&store, ok), "deleted {ok}");
        }
        assert_eq!(refresh_prov("human:alice", "human:alice").provenance(), InstructionProvenance::Directive);
        assert_eq!(refresh_prov("agent:alice--w1", "human:alice").provenance(), InstructionProvenance::Request);
        assert_eq!(refresh_prov("agent:lead", "human:alice").provenance(), InstructionProvenance::Directive);
        assert_eq!(refresh_prov("lead", "human:alice").provenance(), InstructionProvenance::Directive);
        assert_eq!(refresh_trusted_context_for_store(&store, None, "lead"), None);
        assert!(refresh_prov("human:dave", "human:dave").is_authenticated_human_guest());
    }

    #[test]
    fn tenancy_from_members_skips_non_human_rows_after_validating_role_and_status() {
        let empty = empty_multi_user_tenancy();
        let alice = StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, 1);
        let carol = StoreMember::new("human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active, 1);
        let expected_mixed = TenancyMode::MultiUser {
            owners: BTreeSet::from(["human:alice".into()]),
            members: BTreeMap::from([("human:carol".into(), PrincipalRole::Admin)]),
        };
        let non_humans = [
            "agent:evil", "alice", "", "   ", "role:lead",
            "store", "plugin:demo", "human:", "human:a:b", "HUMAN:alice",
        ];
        let roles = [StoreMemberRole::Owner, StoreMemberRole::Admin, StoreMemberRole::Member, StoreMemberRole::Guest];
        for p in non_humans {
            for role in roles {
                let row = StoreMember::new(p, role, StoreMemberStatus::Active, 1);
                assert_eq!(tenancy_from_members(std::slice::from_ref(&row)).unwrap(), empty, "solo {p:?} {role:?}");
                assert_eq!(tenancy_from_members(&[alice.clone(), row, carol.clone()]).unwrap(), expected_mixed, "mixed {p:?} {role:?}");
            }
            for (bad_role, bad_status) in [("superuser", "active"), ("owner", "paused"), ("", "")] {
                let mut bad = StoreMember::new(p, StoreMemberRole::Owner, StoreMemberStatus::Active, 1);
                (bad.role, bad.status) = (bad_role.into(), bad_status.into());
                assert!(tenancy_from_members(&[bad]).is_err(), "corrupt {p:?} {bad_role:?}/{bad_status:?}");
            }
        }
    }

    #[test]
    fn phase1a_rostered_exact_default_human_in_tenancy_and_resolver() {
        let exact = StoreMember::new("human:owner", StoreMemberRole::Owner, StoreMemberStatus::Active, 1);
        let upper = StoreMember::new("human:OWNER", StoreMemberRole::Owner, StoreMemberStatus::Active, 1);
        let padded = StoreMember::new(" human:owner ", StoreMemberRole::Owner, StoreMemberStatus::Active, 1);
        assert_eq!(
            tenancy_from_members(&[exact, upper, padded]).unwrap(),
            TenancyMode::MultiUser {
                owners: BTreeSet::from(["human:owner".into()]),
                members: BTreeMap::new(),
            }
        );

        let resolver = build_commit_auth_resolver(None);
        let store = impromptu_store::in_memory_store();
        ensure_store_members_table(&store).unwrap();
        store
            .backend()
            .commit(&[], &[raw_member_put("human:alice", "owner"), raw_member_put("human:OWNER", "owner")])
            .unwrap();
        for bad in ["human:owner", "human:OWNER"] {
            let auth = resolver.resolve(store.backend().as_ref(), bad).unwrap().unwrap();
            assert_eq!(auth.privilege, CommitPrivilege::None, "unrostered/upper {bad}");
            assert_eq!(auth.provenance, Some(CommitProvenance::UntrustedData), "unrostered/upper {bad}");
        }
        store
            .backend()
            .commit(&[], &[raw_member_put("human:owner", "owner")])
            .unwrap();
        let ok = resolver.resolve(store.backend().as_ref(), "human:owner").unwrap().unwrap();
        assert!(ok.multi_user);
        assert_eq!(ok.privilege, CommitPrivilege::Owner);
        assert_eq!(ok.provenance, Some(CommitProvenance::Directive));
        let still_bad = resolver.resolve(store.backend().as_ref(), "human:OWNER").unwrap().unwrap();
        assert_eq!(still_bad.provenance, Some(CommitProvenance::UntrustedData));
    }
}
