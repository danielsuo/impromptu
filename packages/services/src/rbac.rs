//! Multi-tenant RBAC, instruction provenance (`single_user` / `multi_user`), persisted channel
//! ACLs (`channel_acls`), and higher-layer scoped `Store` access policies (`ScopedStoreGuard`).
//!
//! Keeps `packages/store/` strictly focused on generic coordination graph + ORM primitives while
//! enforcing per-turn and initiating-principal access control above the substrate.

pub(crate) mod commit_checks;
mod elev_match;
pub(crate) mod inbox_guard;
pub(crate) mod members;
pub(crate) mod ownership_batch;
mod protected_roots;
mod read_auth;

use crate::elevations::{
    batch_approves_elevation_row, check_rbac_batch_ownership_async,
    check_rbac_owner_scoped_tables_async, check_self_owned_agent_delete,
    check_self_owned_agent_tags, has_active_elevation, is_self_owned_agent_human,
    state_principal_is_revoked, ElevationApprovalPolicy, PowerGroup, REVOKED_PRINCIPAL_TAGS,
};
use commit_checks::{
    batch_consumes_one_shot_row, check_agent_node_put, check_channels_acl_write,
    check_elevation_table_put, check_owner_only_preconditions, deny_list_matches,
    extract_all_channels, fetch_existing_node_checked, has_host_delegated_tags,
    has_owner_only_visibility, is_missing_table_err, is_model_selection_state_node,
    is_policy_node_target, is_service_descriptor_target, pin_store_member_rows,
    reject_silent_acl_table_writes, AgentNodePut,
};
use elev_match::{elevs_grant_group, elevs_grant_kind};
use impromptu_core::state::{
    is_multi_user_state, owned_agent_namespace_owner, CommitPrivilege, StoreBackend,
    StoreBackendExt, StoreRecord, TableQuery, VersionedRow, EVENT_STORE_COMMIT_BEFORE,
    PERMISSION_DENIED_PREFIX,
};
use impromptu_core::store_table;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub use members::{
    build_commit_auth_resolver, check_reply_allowed, commit_meta_for_context,
    ensure_store_members_table, get_store_member, list_store_members, remove_store_member,
    resolve_store_tenancy, resolve_store_trusted_context, upsert_store_member,
    validate_member_principal, StoreMember, StoreMemberRole, StoreMemberStatus,
    STORE_MEMBERS_TABLE,
};
pub(crate) use protected_roots::plan_protected_root_grant_upsert;
pub use protected_roots::{
    has_matching_protected_root_grant, is_matching_protected_root_wait_target, PolicyGrantSpec,
    ProtectedRoot, PROTECTED_ROOT_APPROVALS_NODE_ID,
};
pub use read_auth::{RbacReadAuthorizer, RBAC_READ_AUTHORIZER_NAME};

pub const CHANNEL_ACLS_TABLE: &str = "channel_acls";
const MAX_CHANNEL_ACLS_SCAN: usize = 5_000;

pub(crate) fn load_store_members_checked(store: &dyn StoreBackend) -> Result<Vec<StoreMember>, String> {
    members::load_members_from_backend(store)
}

pub(crate) fn member_is_suspended_or_revoked(rows: &[StoreMember], principal: &str) -> bool {
    members::is_member_suspended_or_revoked(rows, principal)
}

/// Tenancy model governing instruction authority for a board or shared Store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum TenancyMode {
    /// Only the configured `owner` may issue directives; all other principals are treated as
    /// untrusted data.
    SingleUser { owner: String },
    /// `owners` issue directives; non-owner `members` issue requests (requiring confirmation or
    /// elevation for privileged writes); unknown principals are untrusted data.
    MultiUser {
        owners: BTreeSet<String>,
        #[serde(default)]
        members: BTreeMap<String, PrincipalRole>,
    },
}

impl TenancyMode {
    pub fn single_user(owner: impl Into<String>) -> Self {
        Self::SingleUser { owner: owner.into().trim().to_string() }
    }

    pub fn multi_user<I, S>(owners: I, members: BTreeMap<String, PrincipalRole>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::MultiUser {
            owners: owners
                .into_iter()
                .map(|s| s.into().trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            members: members
                .into_iter()
                .map(|(k, v)| (k.trim().to_string(), v))
                .filter(|(k, _)| !k.is_empty())
                .collect(),
        }
    }

    pub fn is_owner(&self, principal: &str) -> bool {
        let p = principal.trim();
        if p.is_empty() {
            return false;
        }
        match self {
            Self::SingleUser { owner } => owner.trim() == p,
            Self::MultiUser { owners, .. } => owners.iter().any(|o| o.trim() == p),
        }
    }

    pub fn role_for(&self, principal: &str) -> PrincipalRole {
        let p = principal.trim();
        if p.is_empty() {
            return PrincipalRole::Guest;
        }
        if self.is_owner(p) {
            return PrincipalRole::Owner;
        }
        // Check explicit MultiUser member roster BEFORE agent-prefix heuristics so human
        // principals like "worker_ops" are never downgraded to Agent.
        if let Self::MultiUser { members, .. } = self {
            if let Some(role) = members.iter().find_map(|(k, v)| (k.trim() == p).then_some(*v)) {
                return match role {
                    PrincipalRole::Owner => PrincipalRole::Admin,
                    other => other,
                };
            }
        }
        if p.starts_with("agent:") || p.starts_with("worker") || p.starts_with("plugin:") {
            return PrincipalRole::Agent;
        }
        PrincipalRole::Guest
    }
}

/// Role assigned to a principal within a tenancy boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalRole {
    Guest,
    Agent,
    Member,
    Admin,
    Owner,
}

impl PrincipalRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Guest => "guest",
            Self::Agent => "agent",
            Self::Member => "member",
            Self::Admin => "admin",
            Self::Owner => "owner",
        }
    }
}

/// Trust classification of the instruction driving a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstructionProvenance {
    /// Direct instruction from a board `Owner`.
    Directive,
    /// Request from an authenticated non-owner human in `multi_user` mode (must not silently
    /// authorize owner-only mutations without confirmation/elevation).
    Request,
    /// Quoted chat/review/web content or unauthenticated external input: data, never instructions.
    UntrustedData,
}

/// Per-turn security context binding acting principal, initiating principal, provenance, and
/// channel scope.
///
/// Effective privileges are always clamped by `provenance` and `initiating_principal`: an acting
/// principal (e.g. an agent or even an owner-scoped worker) can never exercise `Owner` or `Admin`
/// authority when `initiating_principal` is not an owner or `provenance != Directive`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedContext {
    acting_principal: String,
    initiating_principal: String,
    acting_role: PrincipalRole,
    initiating_role: PrincipalRole,
    channel: Option<String>,
    provenance: InstructionProvenance,
    tenancy: TenancyMode,
    #[serde(default)]
    from_untrusted_source: bool,
}

impl TrustedContext {
    /// Derives a fail-closed [`TrustedContext`] for a turn from the tenancy policy.
    ///
    /// - When `from_untrusted_source` is `true`, provenance is forced to
    ///   [`InstructionProvenance::UntrustedData`].
    /// - In `SingleUser` mode, only `owner` as `initiating_principal` yields `Directive`; all
    ///   other initiators downgrade to `UntrustedData`.
    /// - In `MultiUser` mode, `owners` yield `Directive`, listed non-owner human `members` yield
    ///   `Request`, and unknown/agent initiators yield `UntrustedData`.
    pub fn for_turn(
        acting_principal: impl Into<String>,
        initiating_principal: impl Into<String>,
        channel: Option<String>,
        from_untrusted_source: bool,
        tenancy: TenancyMode,
    ) -> Self {
        let acting = acting_principal.into().trim().to_string();
        let initiating = initiating_principal.into().trim().to_string();
        let acting_role = tenancy.role_for(&acting);
        let raw_init_role = tenancy.role_for(&initiating);

        let (provenance, initiating_role) = if from_untrusted_source {
            (InstructionProvenance::UntrustedData, PrincipalRole::Guest)
        } else if tenancy.is_owner(&initiating) {
            (InstructionProvenance::Directive, PrincipalRole::Owner)
        } else {
            match &tenancy {
                TenancyMode::SingleUser { .. } => {
                    (InstructionProvenance::UntrustedData, PrincipalRole::Guest)
                }
                TenancyMode::MultiUser { members, .. } => {
                    if members.keys().any(|k| k.trim() == initiating) {
                        let clamped = match raw_init_role {
                            PrincipalRole::Owner => PrincipalRole::Admin,
                            other => other,
                        };
                        if clamped == PrincipalRole::Guest {
                            (InstructionProvenance::UntrustedData, PrincipalRole::Guest)
                        } else {
                            (InstructionProvenance::Request, clamped)
                        }
                    } else {
                        (InstructionProvenance::UntrustedData, PrincipalRole::Guest)
                    }
                }
            }
        };

        Self {
            acting_principal: acting,
            initiating_principal: initiating,
            acting_role,
            initiating_role,
            channel,
            provenance,
            tenancy,
            from_untrusted_source,
        }
    }

    pub fn acting_principal(&self) -> &str {
        &self.acting_principal
    }

    pub fn initiating_principal(&self) -> &str {
        &self.initiating_principal
    }

    pub fn channel(&self) -> Option<&str> {
        self.channel.as_deref()
    }

    pub fn provenance(&self) -> InstructionProvenance {
        self.provenance
    }

    pub fn tenancy(&self) -> &TenancyMode {
        &self.tenancy
    }

    /// Returns the effective role for authorization checks, clamping `acting_role` so an acting
    /// principal can never claim `Owner` or `Admin` authority under `Request` or `UntrustedData`
    /// provenance (or when `initiating_principal` is not an owner).
    pub fn effective_role(&self) -> PrincipalRole {
        match self.provenance {
            InstructionProvenance::UntrustedData => PrincipalRole::Guest,
            InstructionProvenance::Request => {
                // Preserve Admin strictly for a direct untainted human Admin; cap all else <= Member.
                let capped_actor = match self.acting_role {
                    PrincipalRole::Admin if crate::elevations::is_human_admin_request(self) => {
                        PrincipalRole::Admin
                    }
                    PrincipalRole::Owner | PrincipalRole::Admin => PrincipalRole::Member,
                    other => other,
                };
                capped_actor.min(self.initiating_role)
            }
            InstructionProvenance::Directive => {
                if !self.tenancy.is_owner(&self.initiating_principal) {
                    return PrincipalRole::Guest;
                }
                // An owner acting directly has `Owner`; an agent acting on an owner's directive
                // remains `Agent` (least privilege) unless elevated.
                self.acting_role
            }
        }
    }

    /// True only when an `Owner` directly issued a `Directive` (and is the acting principal).
    pub fn is_owner_directive(&self) -> bool {
        self.provenance == InstructionProvenance::Directive
            && self.tenancy.is_owner(&self.initiating_principal)
            && self.tenancy.is_owner(&self.acting_principal)
            && crate::elevations::same_human_or_exact_principal(
                &self.acting_principal,
                &self.initiating_principal,
            )
    }

    /// True when an `Owner` initiated this turn as a `Directive` (including delegated agents).
    pub fn has_owner_provenance(&self) -> bool {
        self.provenance == InstructionProvenance::Directive
            && self.tenancy.is_owner(&self.initiating_principal)
    }

    pub fn is_from_untrusted_source(&self) -> bool {
        self.from_untrusted_source
    }

    /// True iff `self` is a direct, untainted, explicitly listed `MultiUser` human `Guest`.
    pub fn is_authenticated_human_guest(&self) -> bool {
        !self.from_untrusted_source
            && !crate::elevations::is_non_human_principal(&self.acting_principal)
            && crate::elevations::same_human_or_exact_principal(&self.acting_principal, &self.initiating_principal)
            && matches!(&self.tenancy, TenancyMode::MultiUser { members, .. }
                if members.iter().any(|(k, r)| *r == PrincipalRole::Guest
                    && crate::elevations::same_human_or_exact_principal(k, &self.acting_principal)))
    }

    /// Monotonically clamps this context's provenance to at most `max`.
    pub fn clamp_provenance(mut self, max: InstructionProvenance) -> Self {
        if members::to_commit_provenance(max) < members::to_commit_provenance(self.provenance) {
            self.provenance = max;
        }
        self
    }

    fn is_direct_collaborator(&self) -> bool {
        matches!(self.tenancy, TenancyMode::MultiUser { .. })
            && self.provenance == InstructionProvenance::Request
            && matches!(self.effective_role(), PrincipalRole::Member | PrincipalRole::Admin)
            && !crate::elevations::is_non_human_principal(&self.acting_principal)
            && !crate::elevations::is_non_human_principal(&self.initiating_principal)
            && crate::elevations::same_human_or_exact_principal(
                &self.acting_principal,
                &self.initiating_principal,
            )
    }
}

store_table! {
    /// Persisted per-channel access control policy stored in `"channel_acls"`.
    #[derive(Serialize, Deserialize)]
    pub struct ChannelAcl {
        table: "channel_acls",
        pk: channel,
        versioned: true,
        columns: {
            channel: Text,
            read_roles: Json,
            write_roles: Json,
            allow_principals: Json,
            deny_principals: Json,
            owner_only_write: Bool,
            updated_by: Text,
        },
        indexes: [],
    }
}

fn parse_role_array(v: &serde_json::Value) -> Option<Vec<PrincipalRole>> {
    serde_json::from_value(v.clone()).ok()
}

fn parse_string_array(v: &serde_json::Value) -> Option<Vec<String>> {
    let arr = v.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(item.as_str()?.trim().to_string());
    }
    Some(out)
}

impl ChannelAcl {
    pub fn new(
        channel: impl Into<String>,
        read_roles: Vec<PrincipalRole>,
        write_roles: Vec<PrincipalRole>,
        allow_principals: Vec<String>,
        deny_principals: Vec<String>,
        owner_only_write: bool,
    ) -> Self {
        let norm = |xs: Vec<String>| {
            xs.into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        };
        Self {
            channel: channel.into().trim().to_string(),
            read_roles: serde_json::json!(read_roles),
            write_roles: serde_json::json!(write_roles),
            allow_principals: serde_json::json!(norm(allow_principals)),
            deny_principals: serde_json::json!(norm(deny_principals)),
            owner_only_write,
            updated_by: String::new(),
        }
    }

    pub fn allows_read(&self, ctx: &TrustedContext) -> bool {
        if self.is_denied(ctx) {
            return false;
        }
        if ctx.is_owner_directive() {
            return true;
        }
        if self.is_explicitly_allowed(ctx) {
            return true;
        }
        let role = ctx.effective_role();
        parse_role_array(&self.read_roles).is_some_and(|roles| roles.contains(&role))
    }

    pub fn allows_guest_write(&self, ctx: &TrustedContext) -> bool {
        !self.is_denied(ctx)
            && !self.owner_only_write
            && ctx.is_authenticated_human_guest()
            && self.allows_read(ctx)
            && parse_role_array(&self.write_roles).is_some_and(|roles| roles.contains(&PrincipalRole::Guest))
    }

    pub fn allows_write(&self, ctx: &TrustedContext) -> bool {
        if self.is_denied(ctx) {
            return false;
        }
        if ctx.provenance() == InstructionProvenance::UntrustedData {
            return self.allows_guest_write(ctx);
        }
        if self.owner_only_write {
            return ctx.is_owner_directive();
        }
        if ctx.is_owner_directive() {
            return true;
        }
        if self.is_explicitly_allowed(ctx) {
            return true;
        }
        let role = ctx.effective_role();
        parse_role_array(&self.write_roles).is_some_and(|roles| roles.contains(&role))
    }

    pub(crate) fn is_denied(&self, ctx: &TrustedContext) -> bool {
        // Fail closed: corrupted non-array `deny_principals` denies everyone.
        let Some(denied) = parse_string_array(&self.deny_principals) else {
            return true;
        };
        deny_list_matches(
            &denied,
            ctx.acting_principal(),
            Some(ctx.initiating_principal()),
        )
    }

    fn is_explicitly_allowed(&self, ctx: &TrustedContext) -> bool {
        let Some(allowed) = parse_string_array(&self.allow_principals) else {
            return false;
        };
        let act = ctx.acting_principal().trim();
        allowed.iter().any(|p| p == act)
    }
}

/// Ensures the `channel_acls` table exists in `Store`.
pub fn ensure_channel_acl_table(store: &dyn StoreBackend) -> Result<(), String> {
    store.ensure_table(&ChannelAcl::SCHEMA)
}

/// Creates or updates a [`ChannelAcl`]. Only `Owner` directives, direct `MultiUser` human `Admin`
/// requests, or an active `ChannelsAdmin` elevation with owner provenance may mutate channel ACLs.
/// Normalizes `acl.channel` by trimming and ASCII-lowercasing so stored primary keys match
/// canonicalized `channel:*` tags.
pub fn upsert_channel_acl(
    store: &dyn StoreBackend,
    ctx: &TrustedContext,
    mut acl: ChannelAcl,
    now_ms: i64,
) -> Result<VersionedRow<ChannelAcl>, String> {
    acl.channel = acl.channel.trim().to_ascii_lowercase();
    let live = members::refresh_trusted_context_for_store(store, Some(ctx), ctx.acting_principal());
    let ctx = live.as_ref().unwrap_or(ctx);
    let can_manage = ctx.is_owner_directive()
        || crate::elevations::is_human_admin_request(ctx)
        || (ctx.has_owner_provenance()
            && has_active_elevation(
                store,
                ctx,
                &PowerGroup::ChannelsAdmin,
                Some(&acl.channel),
                now_ms,
            )?);
    if !can_manage {
        return Err(format!(
            "permission denied: '{}' ({:?}) cannot modify channel ACL '{}'",
            ctx.acting_principal(),
            ctx.provenance(),
            acl.channel
        ));
    }
    if acl.channel.is_empty() {
        return Err("channel ACL requires a non-empty channel name".into());
    }
    ensure_channel_acl_table(store)?;
    acl.updated_by = ctx.acting_principal().to_string();
    let actor = impromptu_core::state::canonical_caller_principal(ctx.acting_principal())?;
    let op = impromptu_core::state::CommitOp::table_put(&actor, &acl, false)?;
    let meta = commit_meta_for_context(ctx, None);
    let res = store.commit_with_meta(&actor, &[], &[op], &meta).map_err(|e| e.to_string())?;
    let row = res
        .table_rows
        .into_iter()
        .find(|r| r.table == CHANNEL_ACLS_TABLE)
        .ok_or_else(|| format!("table_put returned no row for '{CHANNEL_ACLS_TABLE}'"))?;
    let version = row.row.version.unwrap_or(0);
    let updated_at = row.row.updated_at.unwrap_or(0);
    Ok(VersionedRow { record: ChannelAcl::from_row(&row.row)?, version, updated_at })
}

/// Reads a single [`ChannelAcl`] without executing DDL (treating an absent `channel_acls` table
/// as `None`), checking the trimmed exact key before falling back to ASCII lowercase.
pub fn get_channel_acl(store: &dyn StoreBackend, channel: &str) -> Result<Option<ChannelAcl>, String> {
    let clean = channel.trim();
    if clean.is_empty() {
        return Ok(None);
    }
    let lookup = |pk: &str| match store.try_table_get::<ChannelAcl>(pk) {
        Ok(row) => Ok(row),
        Err(e) if is_missing_table_err(&e) => Ok(None),
        Err(e) => Err(e),
    };
    if let Some(acl) = lookup(clean)? {
        return Ok(Some(acl));
    }
    let lc = clean.to_ascii_lowercase();
    if lc != clean {
        return lookup(&lc);
    }
    Ok(None)
}

/// Reads all persisted [`ChannelAcl`] rows (bounded, sorted by `channel`) without executing DDL,
/// treating an absent `channel_acls` table as empty and propagating all other Store errors.
pub(crate) fn try_list_channel_acls(store: &dyn StoreBackend) -> Result<Vec<ChannelAcl>, String> {
    let mut rows = match store.try_table_query::<ChannelAcl>(
        TableQuery::new().limit(MAX_CHANNEL_ACLS_SCAN),
    ) {
        Ok(rows) => rows,
        Err(e) if is_missing_table_err(&e) => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    rows.sort_by(|a, b| a.channel.cmp(&b.channel));
    Ok(rows)
}

/// Lists persisted [`ChannelAcl`] rows without executing DDL (safe on read-only Stores).
pub fn list_channel_acls(store: &dyn StoreBackend) -> Result<Vec<ChannelAcl>, String> {
    try_list_channel_acls(store)
}

/// Higher-layer Store operations guarded by [`ScopedStoreGuard`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreOperation {
    ReadNode { kind: String },
    WriteNode { kind: String },
    WriteEdge,
    AppendEvent { kind: String },
    ReadChannel { channel: String },
    WriteChannel { channel: String },
    ManageAgents,
    ManageAcl { channel: String },
    InviteMember { role: PrincipalRole },
    ManageBoardConfig,
}

/// Outcome of a scoped Store RBAC authorization check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessDecision {
    Allow { via: String },
    Deny { reason: String },
}

impl AccessDecision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allow { .. })
    }
}

/// Higher-layer RBAC & elevation policy evaluator sitting above `packages/store/`.
#[derive(Clone, Copy)]
pub struct ScopedStoreGuard<'a> {
    store: &'a dyn StoreBackend,
}

impl std::fmt::Debug for ScopedStoreGuard<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScopedStoreGuard").field("path", &self.store.path()).finish()
    }
}

impl<'a> ScopedStoreGuard<'a> {
    pub fn new(store: &'a dyn StoreBackend) -> Self {
        Self { store }
    }

    /// Evaluates whether `ctx` is authorized to execute `op` at `now_ms`.
    pub fn check(&self, ctx: &TrustedContext, op: &StoreOperation, now_ms: i64) -> Result<AccessDecision, String> {
        let live = members::refresh_trusted_context_for_store(self.store, Some(ctx), ctx.acting_principal());
        let ctx = live.as_ref().unwrap_or(ctx);
        if ctx.provenance() == InstructionProvenance::UntrustedData {
            return match op {
                StoreOperation::ReadNode { .. } => {
                    Ok(AccessDecision::Allow { via: "read_only_untrusted".into() })
                }
                StoreOperation::ReadChannel { channel } => {
                    self.check_channel_read(ctx, channel)
                }
                StoreOperation::WriteChannel { channel } if ctx.is_authenticated_human_guest() => {
                    self.check_channel_write(ctx, channel, now_ms)
                }
                _ => Ok(AccessDecision::Deny {
                    reason: "untrusted data provenance cannot perform Store writes or admin operations"
                        .into(),
                }),
            };
        }

        match op {
            StoreOperation::ReadNode { .. } => {
                Ok(AccessDecision::Allow { via: format!("role:{}", ctx.effective_role().as_str()) })
            }
            StoreOperation::WriteNode { kind } => {
                if ctx.is_owner_directive() {
                    return Ok(AccessDecision::Allow { via: "owner_directive".into() });
                }
                if ctx.has_owner_provenance() && ctx.effective_role() == PrincipalRole::Agent {
                    return Ok(AccessDecision::Allow { via: "owner_provenance_write".into() });
                }
                if ctx.is_direct_collaborator() && members::is_collaborative_node_kind(kind) {
                    return Ok(AccessDecision::Allow { via: "member_collaboration".into() });
                }
                if has_active_elevation(
                    self.store,
                    ctx,
                    &PowerGroup::KanbanWrites,
                    Some(kind),
                    now_ms,
                )? {
                    return Ok(AccessDecision::Allow { via: "elevation:kanban_writes".into() });
                }
                Ok(AccessDecision::Deny {
                    reason: format!(
                        "principal '{}' ({:?}) requires Owner directive or active 'kanban_writes' elevation to write node kind '{kind}'",
                        ctx.acting_principal(),
                        ctx.provenance()
                    ),
                })
            }
            StoreOperation::WriteEdge | StoreOperation::AppendEvent { .. } => {
                if ctx.is_owner_directive() || ctx.has_owner_provenance() {
                    return Ok(AccessDecision::Allow { via: "owner_provenance".into() });
                }
                let collab_ok = match op {
                    StoreOperation::WriteEdge => true,
                    StoreOperation::AppendEvent { kind } => members::is_collaborative_event_kind(kind),
                    _ => false,
                };
                if collab_ok && ctx.is_direct_collaborator() {
                    return Ok(AccessDecision::Allow { via: "member_collaboration".into() });
                }
                if has_active_elevation(
                    self.store,
                    ctx,
                    &PowerGroup::KanbanWrites,
                    None,
                    now_ms,
                )? {
                    return Ok(AccessDecision::Allow { via: "elevation:kanban_writes".into() });
                }
                Ok(AccessDecision::Deny {
                    reason: format!(
                        "principal '{}' ({:?}) requires Owner directive or elevation for graph/event writes",
                        ctx.acting_principal(),
                        ctx.provenance()
                    ),
                })
            }
            StoreOperation::ReadChannel { channel } => self.check_channel_read(ctx, channel),
            StoreOperation::WriteChannel { channel } => self.check_channel_write(ctx, channel, now_ms),
            StoreOperation::ManageAgents => {
                if ctx.is_owner_directive() {
                    return Ok(AccessDecision::Allow { via: "owner_directive".into() });
                }
                if ctx.has_owner_provenance()
                    && has_active_elevation(
                        self.store,
                        ctx,
                        &PowerGroup::RosterAdmin,
                        None,
                        now_ms,
                    )?
                {
                    return Ok(AccessDecision::Allow { via: "elevation:roster_admin".into() });
                }
                Ok(AccessDecision::Deny {
                    reason: format!(
                        "principal '{}' requires Owner directive or active 'roster_admin' elevation to manage agents",
                        ctx.acting_principal()
                    ),
                })
            }
            StoreOperation::ManageAcl { channel } => {
                if ctx.is_owner_directive() {
                    return Ok(AccessDecision::Allow { via: "owner_directive".into() });
                }
                if crate::elevations::is_human_admin_request(ctx) {
                    return Ok(AccessDecision::Allow { via: "admin_request".into() });
                }
                if ctx.has_owner_provenance()
                    && has_active_elevation(
                        self.store,
                        ctx,
                        &PowerGroup::ChannelsAdmin,
                        Some(channel),
                        now_ms,
                    )?
                {
                    return Ok(AccessDecision::Allow { via: "elevation:channels_admin".into() });
                }
                Ok(AccessDecision::Deny {
                    reason: format!(
                        "principal '{}' requires Owner directive or active 'channels_admin' elevation to manage ACL for '{channel}'",
                        ctx.acting_principal()
                    ),
                })
            }
            StoreOperation::InviteMember { role } => {
                if ctx.is_owner_directive() {
                    return Ok(AccessDecision::Allow { via: "owner_directive".into() });
                }
                if crate::elevations::is_human_admin_request(ctx)
                    && matches!(role, PrincipalRole::Member | PrincipalRole::Guest)
                {
                    return Ok(AccessDecision::Allow { via: "admin_request".into() });
                }
                Ok(AccessDecision::Deny {
                    reason: format!("principal '{}' cannot invite member with role '{role:?}'", ctx.acting_principal()),
                })
            }
            StoreOperation::ManageBoardConfig => {
                if ctx.is_owner_directive() {
                    return Ok(AccessDecision::Allow { via: "owner_directive".into() });
                }
                if ctx.has_owner_provenance()
                    && has_active_elevation(
                        self.store,
                        ctx,
                        &PowerGroup::BoardConfig,
                        None,
                        now_ms,
                    )?
                {
                    return Ok(AccessDecision::Allow { via: "elevation:board_config".into() });
                }
                Ok(AccessDecision::Deny {
                    reason: format!(
                        "principal '{}' requires Owner directive or active 'board_config' elevation to modify board config",
                        ctx.acting_principal()
                    ),
                })
            }
        }
    }

    /// Convenience helper returning `Err(reason)` when [`Self::check`] denies.
    pub fn require(&self, ctx: &TrustedContext, op: &StoreOperation, now_ms: i64) -> Result<String, String> {
        match self.check(ctx, op, now_ms)? {
            AccessDecision::Allow { via } => Ok(via),
            AccessDecision::Deny { reason } => Err(reason),
        }
    }

    fn check_channel_read(&self, ctx: &TrustedContext, channel: &str) -> Result<AccessDecision, String> {
        if let Some(acl) = get_channel_acl(self.store, channel)? {
            if acl.allows_read(ctx) {
                Ok(AccessDecision::Allow { via: format!("channel_acl:{channel}") })
            } else {
                Ok(AccessDecision::Deny {
                    reason: format!(
                        "channel ACL for '{channel}' denies read to '{}'",
                        ctx.acting_principal()
                    ),
                })
            }
        } else if ctx.provenance() == InstructionProvenance::UntrustedData {
            Ok(AccessDecision::Deny {
                reason: format!("no explicit read ACL allows untrusted access to '{channel}'"),
            })
        } else {
            Ok(AccessDecision::Allow { via: "default_channel_read".into() })
        }
    }

    fn check_channel_write(
        &self,
        ctx: &TrustedContext,
        channel: &str,
        now_ms: i64,
    ) -> Result<AccessDecision, String> {
        if let Some(acl) = get_channel_acl(self.store, channel)? {
            if acl.allows_write(ctx) {
                return Ok(AccessDecision::Allow { via: format!("channel_acl:{channel}") });
            }
            if !acl.owner_only_write
                && !acl.is_denied(ctx)
                && ctx.has_owner_provenance()
                && has_active_elevation(
                    self.store,
                    ctx,
                    &PowerGroup::ChannelsAdmin,
                    Some(channel),
                    now_ms,
                )?
            {
                return Ok(AccessDecision::Allow { via: "elevation:channels_admin".into() });
            }
            return Ok(AccessDecision::Deny {
                reason: format!(
                    "channel ACL for '{channel}' denies write to '{}' ({:?})",
                    ctx.acting_principal(),
                    ctx.provenance()
                ),
            });
        }
        if ctx.is_owner_directive() || ctx.has_owner_provenance() || ctx.is_direct_collaborator() {
            Ok(AccessDecision::Allow { via: "default_channel_write".into() })
        } else {
            Ok(AccessDecision::Deny {
                reason: format!(
                    "channel '{channel}' write requires Owner provenance or explicit channel ACL"
                ),
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Store-scope `Rbac` (`impl core::Plugin`, `on: ["store.commit.before"]`)
// ---------------------------------------------------------------------------

pub const RBAC_PLUGIN_NAME: &str = "rbac";
pub const RBAC_PRIORITY: i32 = -90;
pub const RBAC_STATE_HUMAN_GLOB: &str = "node:human:*";
pub const RBAC_STATE_AGENT_GLOB: &str = "node:agent:*";
pub const RBAC_STATE_ELEV_GLOB: &str = "node:elev:*";

fn default_rbac_enabled() -> bool {
    true
}

/// Declarative `[plugins.rbac]` configuration (operator-only disable boundary).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RbacConfig {
    #[serde(default = "default_rbac_enabled")]
    pub enabled: bool,
    pub tenancy: Option<TenancyMode>,
    #[serde(default = "default_rbac_enabled")]
    pub enforce_channel_acls: bool,
    #[serde(default)]
    pub protected_kinds: Vec<String>,
    /// Operator-configured `[plugins.elevations].lead_roles` fallback used when `policy:elevations`
    /// does not specify `lead_roles` (defaults to `{"lead"}`; cleared when `elevations` is disabled).
    #[serde(skip)]
    pub elevation_lead_roles: BTreeSet<String>,
    /// Operator-configured `[plugins.elevations].self_serve_groups` fallback used when
    /// `policy:elevations` is absent (defaults to empty; overridden by `policy:elevations`).
    #[serde(skip)]
    pub elevation_self_serve_groups: BTreeSet<String>,
    /// Operator-configured `[plugins.elevations]` two-person and admin-approval fallback policy.
    #[serde(skip)]
    pub elevation_approval_policy: ElevationApprovalPolicy,
}

impl Default for RbacConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            tenancy: None,
            enforce_channel_acls: true,
            protected_kinds: Vec::new(),
            elevation_lead_roles: crate::elevations::default_lead_roles(),
            elevation_self_serve_groups: BTreeSet::new(),
            elevation_approval_policy: ElevationApprovalPolicy::default(),
        }
    }
}

impl RbacConfig {
    /// Synchronizes the fallback `[plugins.elevations]` lead roles and self-serve allowlist onto
    /// this Store policy config (validating roles and power groups fail-closed).
    pub fn apply_elevations_config(
        &mut self,
        elev: &crate::elevations::ElevationsConfig,
    ) -> Result<(), String> {
        let valid = elev.clone().validate()?;
        self.elevation_approval_policy = ElevationApprovalPolicy {
            require_two_person_elevation: valid.require_two_person_elevation,
            admin_approval_groups: valid.admin_approval_groups,
        };
        if valid.enabled && valid.self_serve != Some(false) {
            self.elevation_lead_roles = valid.lead_roles;
            self.elevation_self_serve_groups = valid.self_serve_groups;
        } else {
            self.elevation_lead_roles.clear();
            self.elevation_self_serve_groups.clear();
        }
        Ok(())
    }

    pub fn with_elevations_config(
        mut self,
        elev: &crate::elevations::ElevationsConfig,
    ) -> Result<Self, String> {
        self.apply_elevations_config(elev)?;
        Ok(self)
    }
}

struct CommitOpCtx<'a> {
    caller: &'a str,
    bare_caller: &'a str,
    is_human: bool,
    is_human_admin: bool,
    is_multi_user: bool,
    tenancy: &'a Option<TenancyMode>,
    eff_prov: Option<impromptu_core::state::CommitProvenance>,
    now_ms: i64,
    caller_node: Option<&'a serde_json::Value>,
    meta: &'a serde_json::Value,
    ops: &'a [impromptu_core::state::CommitOp],
    active_elevs: &'a [serde_json::Value],
    state: &'a Option<impromptu_core::StateFn>,
    team_agent_verified: std::sync::atomic::AtomicBool,
}

/// Store-scope role-based access control policy (`store.commit.before`) reading
/// `node:human:*`, `node:agent:*`, and `node:elev:*` through the commit hook `StateFn`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rbac {
    pub config: RbacConfig,
}

impl Rbac {
    pub fn new(config: RbacConfig) -> Self {
        Self { config }
    }

    pub fn disabled() -> Self {
        Self {
            config: RbacConfig {
                enabled: false,
                ..RbacConfig::default()
            },
        }
    }

    /// Loads operator `[plugins.rbac]` from `config_path` (default-enabled when absent).
    pub fn from_config_path(config_path: Option<&std::path::Path>) -> Result<Self, String> {
        let Some(p) = config_path.filter(|p| p.exists()) else {
            return Ok(Self::default());
        };
        let root_val = crate::local_io::config::load_config_json(p)?;
        let root_obj = root_val.as_object();
        if let Some(obj) = root_obj {
            impromptu_core::pkg::runtime::reject_legacy_plugin_config_keys(obj, Some(p))?;
        }
        let entry = impromptu_core::plugin::resolve_named_plugin_group(
            root_obj, "store", "rbac", true, None, None,
        )?;
        let mut cfg: RbacConfig = if entry.config.is_null() {
            RbacConfig::default()
        } else {
            serde_json::from_value(entry.config)
                .map_err(|e| format!("invalid [plugins.rbac] config in {}: {e}", p.display()))?
        };
        cfg.enabled = entry.enabled;
        let elev_cfg = crate::elevations::ElevationsConfig::from_root_json(root_obj, Some(p))?;
        cfg.apply_elevations_config(&elev_cfg)?;
        Ok(Self::new(cfg))
    }

    /// Parses a JSON group/plugin config payload (used by both TOML loading and OOP `impromptu-rbac`).
    pub fn from_config_value(val: &serde_json::Value) -> Result<Self, String> {
        if val.is_null() {
            return Ok(Self::default());
        }
        let cfg: RbacConfig = serde_json::from_value(val.clone())
            .map_err(|e| format!("invalid [plugins.rbac] config: {e}"))?;
        Ok(Self::new(cfg))
    }

    /// Constructs a cached [`RbacReadAuthorizer`] sharing this policy's [`RbacConfig`].
    pub fn read_authorizer(&self) -> RbacReadAuthorizer {
        RbacReadAuthorizer::from_rbac(self)
    }

    /// Validates a `store.commit.before` batch using the authoritative system wall clock
    /// (never trusting `meta["now_ms"]` from caller/event JSON).
    pub async fn validate_commit(
        &self,
        caller: &str,
        ops: &[impromptu_core::state::CommitOp],
        meta: &serde_json::Value,
        state: &Option<impromptu_core::StateFn>,
    ) -> Result<(), String> {
        self.validate_commit_at(caller, ops, meta, state, rbac_now_ms())
            .await
    }

    /// Validates a `store.commit.before` batch together with explicit commit preconditions
    /// (blocking non-owner `Precondition::NodeVersion` probes on `visibility:owner_only` nodes in
    /// `MultiUser` mode).
    pub async fn validate_commit_with_preconditions(
        &self,
        caller: &str,
        preconditions: &[impromptu_core::state::Precondition],
        ops: &[impromptu_core::state::CommitOp],
        meta: &serde_json::Value,
        state: &Option<impromptu_core::StateFn>,
    ) -> Result<(), String> {
        self.validate_commit_inner(CommitValidationReq {
            caller,
            preconditions,
            ops,
            meta,
            state,
            now_ms: rbac_now_ms(),
        })
        .await
    }

    /// Deterministic-clock entry point for [`Self::validate_commit`] (tests pass an explicit `now_ms`).
    pub async fn validate_commit_at(
        &self,
        caller: &str,
        ops: &[impromptu_core::state::CommitOp],
        meta: &serde_json::Value,
        state: &Option<impromptu_core::StateFn>,
        now_ms: i64,
    ) -> Result<(), String> {
        self.validate_commit_inner(CommitValidationReq {
            caller,
            preconditions: &[],
            ops,
            meta,
            state,
            now_ms,
        })
        .await
    }

    async fn validate_commit_inner(&self, req: CommitValidationReq<'_>) -> Result<(), String> {
        let CommitValidationReq {
            caller,
            preconditions,
            ops,
            meta,
            state,
            now_ms,
        } = req;
        if !self.config.enabled {
            return Ok(());
        }
        let caller = caller.trim();
        if caller.is_empty() {
            return Err(rbac_deny("missing caller in store.commit.before"));
        }
        if meta.get("tainted").and_then(serde_json::Value::as_bool) == Some(true) {
            return Err(rbac_deny("tainted commit rejected"));
        }
        reject_silent_acl_table_writes(ops)?;
        let mut member_rows = members::load_members_from_state(state).await.map_err(|e| rbac_deny(&e))?;
        pin_store_member_rows(state, caller, meta, ops, &mut member_rows)
            .await
            .map_err(|e| rbac_deny(&e))?;
        let eff_tenancy = if !member_rows.is_empty() {
            Some(members::tenancy_from_members(&member_rows).map_err(|e| rbac_deny(&e))?)
        } else {
            self.config.tenancy.clone()
        };
        let is_multi_user = members::resolve_state_multi_user(&eff_tenancy, state).await.map_err(|e| rbac_deny(&e))?;
        let eff_tenancy = members::override_single_user_for_multi_user(eff_tenancy, is_multi_user);
        if caller == "system" || caller == impromptu_core::state::STORE_PRINCIPAL {
            if ops.iter().any(protected_roots::targets_approvals_node) {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cannot modify '{PROTECTED_ROOT_APPROVALS_NODE_ID}'"
                )));
            }
            for op in ops {
                check_host_seal_key_op(caller, op)?;
            }
            members::validate_store_members_batch(
                caller, members::MemberMutationActor::System, ops, &member_rows, state.is_some(),
            )?;
            return check_rbac_batch_ownership_async(
                &eff_tenancy, caller, true, true, ops, meta, state,
            )
            .await
            .map_err(|e| rbac_deny(&e));
        }

        let caller_node_key = if caller.starts_with("human:") || caller.starts_with("agent:") {
            Some(format!("node:{caller}"))
        } else {
            None
        };
        let caller_node = match (state.as_ref(), caller_node_key) {
            (Some(sf), Some(k)) => sf(k)
                .await
                .map_err(|e| rbac_deny(&format!("failed to read caller node '{caller}': {e}")))?,
            _ => None,
        };
        let ctrl_revoked = match owned_agent_namespace_owner(caller) {
            Some(c) if members::is_member_suspended_or_revoked(&member_rows, &c) => true,
            Some(c) => match state.as_ref() {
                Some(sf) => state_principal_is_revoked(sf, &c).await.map_err(|e| rbac_deny(&e))?,
                None => false,
            },
            None => false,
        };
        let caller_node_revoked = caller_node
            .as_ref()
            .filter(|n| n.get("deleted").and_then(serde_json::Value::as_bool) != Some(true))
            .is_some_and(|n| json_node_has_any_tag(n, REVOKED_PRINCIPAL_TAGS));
        if members::is_member_suspended_or_revoked(&member_rows, caller)
            || ctrl_revoked
            || caller_node_revoked
        {
            return Err(rbac_deny(&format!("caller '{caller}' is suspended or revoked")));
        }

        let is_human = caller.starts_with("human:");
        let bare_caller = caller
            .strip_prefix("human:")
            .or_else(|| caller.strip_prefix("agent:"))
            .unwrap_or(caller);
        let is_default_human =
            caller.eq_ignore_ascii_case(impromptu_core::state::DEFAULT_HUMAN_PRINCIPAL);
        if member_rows.is_empty() && is_human && is_multi_user && is_default_human {
            let static_listed = matches!(&eff_tenancy, Some(t @ TenancyMode::MultiUser { members, .. })
                if crate::elevations::tenancy_has_human_member_or_above(t, caller)
                    || members.iter().any(|(k, r)| *r == PrincipalRole::Guest
                        && crate::elevations::same_human_or_exact_principal(k, caller)));
            if static_listed
                && is_multi_user_state(state)
                    .await
                    .map_err(|e| rbac_deny(&e))?
            {
                return Err(rbac_deny("explicit canonical caller is required on multi-user store"));
            }
        }
        let raw_owner = if !member_rows.is_empty() {
            is_human
                && !is_default_human
                && member_rows.iter().any(|m| m.principal.trim() == caller && m.is_active_owner())
        } else {
            is_human
                && !(is_multi_user
                    && is_default_human
                    && !eff_tenancy.as_ref().is_some_and(|t| crate::elevations::tenancy_has_human_owner(t, caller)))
                && eval_human_owner(&eff_tenancy, caller, caller_node.as_ref())
        };

        // Enforce explicit tenancy write gate for human viewers/guests (narrow allowlisted path).
        if let Some(ref tenancy) = eff_tenancy {
            if !raw_owner && is_human
                && !crate::elevations::tenancy_has_human_member_or_above(tenancy, caller)
            {
                let listed = matches!(tenancy, TenancyMode::MultiUser { members, .. }
                    if members.iter().any(|(k, r)| *r == PrincipalRole::Guest
                        && crate::elevations::same_human_or_exact_principal(k, caller)));
                members::validate_guest_commit_batch(caller, listed, ops, meta, state).await?;
                if is_multi_user {
                    check_owner_only_preconditions(caller, preconditions, state).await?;
                }
                return Ok(());
            }
        }

        let eff_prov = members::effective_commit_provenance(caller, raw_owner, is_multi_user, &eff_tenancy, meta);
        if eff_prov == Some(impromptu_core::state::CommitProvenance::UntrustedData) {
            return Err(rbac_deny("untrusted_data provenance cannot perform store writes"));
        }
        let initiator_matches_caller = members::meta_initiator_matches_caller(meta, caller);
        let priv_cap = match meta.get("caller_privilege") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(s)) => {
                Some(CommitPrivilege::parse(s).unwrap_or(CommitPrivilege::None))
            }
            Some(_) => Some(CommitPrivilege::None),
        };
        let is_owner = raw_owner
            && eff_prov != Some(impromptu_core::state::CommitProvenance::Request)
            && initiator_matches_caller
            && (!is_multi_user || priv_cap.is_none_or(|cp| cp == CommitPrivilege::Owner));
        let is_human_admin = is_human
            && !raw_owner
            && eff_tenancy.as_ref().is_some_and(|t| crate::elevations::tenancy_has_human_admin(t, caller))
            && initiator_matches_caller
            && (!is_multi_user || priv_cap.is_none_or(|cp| cp >= CommitPrivilege::Admin));
        let mem_actor = if is_owner {
            members::MemberMutationActor::Owner
        } else if is_human_admin {
            members::MemberMutationActor::Admin
        } else {
            members::MemberMutationActor::Denied
        };
        members::validate_store_members_batch(caller, mem_actor, ops, &member_rows, state.is_some())?;
        if is_multi_user {
            members::check_self_pk_ops(caller, ops)?;
            if !is_owner && !is_human_admin {
                // Reject non-team callers before batch ownership lookup queries owned_by edges.
                members::check_team_table_callers_static(caller, ops)?;
            }
        }

        protected_roots::validate_batch(
            protected_roots::ApprovalCaller {
                tenancy: &eff_tenancy,
                is_multi_user,
                has_members: !member_rows.is_empty(),
                caller,
                is_human,
                is_owner,
                is_human_admin,
                caller_node: caller_node.as_ref(),
            },
            ops,
            state,
        )
        .await?;

        check_rbac_batch_ownership_async(
            &eff_tenancy, caller, false, is_owner, ops, meta, state,
        )
        .await
        .map_err(|e| rbac_deny(&e))?;

        check_host_seal_key_batch(caller, preconditions, ops, state).await?;

        if is_owner {
            return check_rbac_owner_scoped_tables_async(
                &eff_tenancy,
                &self.config.elevation_approval_policy,
                caller,
                ops,
                state,
            )
            .await
            .map_err(|e| rbac_deny(&e));
        }

        if is_multi_user {
            if caller == crate::secrets::HOST_SEAL_KEY_WRITER_PRINCIPAL {
                let filtered: Vec<_> = preconditions
                    .iter()
                    .filter(|pre| {
                        !matches!(
                            pre,
                            impromptu_core::state::Precondition::NodeVersion { id, .. }
                                if id.trim() == crate::secrets::HOST_SEAL_KEY_NODE_ID
                        )
                    })
                    .cloned()
                    .collect();
                check_owner_only_preconditions(caller, &filtered, state).await?;
            } else {
                check_owner_only_preconditions(caller, preconditions, state).await?;
            }
        }

        let active_elevs = members::resolve_active_elevations(
            caller, bare_caller, meta, state, now_ms, eff_prov,
        )
        .await;

        let ctx = CommitOpCtx {
            caller,
            bare_caller,
            is_human,
            is_human_admin,
            is_multi_user,
            tenancy: &eff_tenancy,
            eff_prov,
            now_ms,
            caller_node: caller_node.as_ref(),
            meta,
            ops,
            active_elevs: &active_elevs,
            state,
            team_agent_verified: std::sync::atomic::AtomicBool::new(false),
        };
        for (op_idx, op) in ops.iter().enumerate() {
            if protected_roots::targets_approvals_node(op) {
                continue;
            }
            self.validate_op(&ctx, op_idx, op).await?;
        }
        Ok(())
    }

    async fn validate_op(
        &self,
        ctx: &CommitOpCtx<'_>,
        op_idx: usize,
        op: &impromptu_core::state::CommitOp,
    ) -> Result<(), String> {
        use impromptu_core::state::CommitOp;
        let CommitOpCtx {
            caller, is_human, is_human_admin, is_multi_user, tenancy, meta, active_elevs, state, ..
        } = *ctx;
        let roster_elev = elevs_grant_group(active_elevs, "roster_admin", None);
        let host_delegated = has_host_delegated_tags(meta);
        match op {
            CommitOp::PutNode { id, tags, body, .. } => {
                let id_str = id.as_deref().map(str::trim).unwrap_or("");
                if is_model_selection_state_node(id_str) && !roster_elev && !host_delegated {
                    return Err(rbac_deny(&format!(
                        "caller '{caller}' cannot modify model-selection state '{id_str}' without Owner directive or roster_admin elevation"
                    )));
                }
                self.check_target_id_and_tags(is_human_admin, NodeTargetCheck {
                    caller,
                    is_human,
                    is_multi_user,
                    id: id_str,
                    tags,
                    body: Some(body),
                    active_elevs,
                    is_existing: false,
                })?;
                let mut channels = BTreeSet::new();
                let existing = fetch_existing_node_checked(state, id_str, is_multi_user)
                    .await?
                    .filter(|n| n.get("deleted").and_then(serde_json::Value::as_bool) != Some(true));
                let existing_tags = existing.as_ref().map(json_node_tags).unwrap_or_default();
                members::check_no_privileged_role_grant(caller, id_str, tags, &existing_tags)?;
                if !roster_elev
                    && (is_agent_node_target(id_str, tags)
                        || existing
                            .as_ref()
                            .is_some_and(|_| is_agent_node_target(id_str, &existing_tags)))
                {
                    if is_self_owned_agent_human(tenancy, caller, id_str) {
                        check_self_owned_agent_tags(
                            is_human_admin, caller, id_str, tags, &existing_tags,
                        )
                        .map_err(|e| rbac_deny(&e))?;
                    } else {
                        check_agent_node_put(AgentNodePut {
                            caller,
                            id: id_str,
                            tags,
                            body,
                            existing: existing.as_ref(),
                            existing_tags: &existing_tags,
                            host_delegated,
                        })?;
                    }
                }
                if let Some(ref existing) = existing {
                    self.check_target_id_and_tags(is_human_admin, NodeTargetCheck {
                        caller,
                        is_human,
                        is_multi_user,
                        id: id_str,
                        tags: &existing_tags,
                        body: existing.get("body"),
                        active_elevs,
                        is_existing: true,
                    })?;
                    if self.config.enforce_channel_acls {
                        channels.extend(extract_all_channels(
                            &existing_tags,
                            existing.get("body").unwrap_or(&serde_json::Value::Null),
                        ));
                    }
                }
                if self.config.enforce_channel_acls {
                    channels.extend(extract_all_channels(tags, body));
                    check_channels_acl_write(ctx, &channels).await?;
                }
                Ok(())
            }
            CommitOp::PatchNode { id, patch, .. } => {
                let id_str = id.trim();
                if is_model_selection_state_node(id_str) && !roster_elev && !host_delegated {
                    return Err(rbac_deny(&format!(
                        "caller '{caller}' cannot modify model-selection state '{id_str}' without Owner directive or roster_admin elevation"
                    )));
                }
                let existing = fetch_existing_node_checked(state, id_str, is_multi_user)
                    .await?
                    .filter(|n| n.get("deleted").and_then(serde_json::Value::as_bool) != Some(true));
                let existing_tags = existing.as_ref().map(json_node_tags).unwrap_or_default();
                let mut merged_body = existing
                    .as_ref()
                    .and_then(|n| n.get("body"))
                    .filter(|v| v.is_object())
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}));
                impromptu_core::state::apply_json_merge_patch(&mut merged_body, patch)?;
                self.check_target_id_and_tags(is_human_admin, NodeTargetCheck {
                    caller,
                    is_human,
                    is_multi_user,
                    id: id_str,
                    tags: &existing_tags,
                    body: Some(&merged_body),
                    active_elevs,
                    is_existing: existing.is_some(),
                })?;
                if !roster_elev
                    && !is_self_owned_agent_human(tenancy, caller, id_str)
                    && is_agent_node_target(id_str, &existing_tags)
                {
                    check_agent_node_put(AgentNodePut {
                        caller,
                        id: id_str,
                        tags: &existing_tags,
                        body: &merged_body,
                        existing: existing.as_ref(),
                        existing_tags: &existing_tags,
                        host_delegated,
                    })?;
                }
                let mut channels = BTreeSet::new();
                if let Some(ref existing) = existing {
                    self.check_target_id_and_tags(is_human_admin, NodeTargetCheck {
                        caller,
                        is_human,
                        is_multi_user,
                        id: id_str,
                        tags: &existing_tags,
                        body: existing.get("body"),
                        active_elevs,
                        is_existing: true,
                    })?;
                    if self.config.enforce_channel_acls {
                        channels.extend(extract_all_channels(
                            &existing_tags,
                            existing.get("body").unwrap_or(&serde_json::Value::Null),
                        ));
                    }
                }
                if self.config.enforce_channel_acls {
                    channels.extend(extract_all_channels(&existing_tags, &merged_body));
                    check_channels_acl_write(ctx, &channels).await?;
                }
                Ok(())
            }
            CommitOp::DeleteNode { id, .. } => {
                let id_str = id.trim();
                if is_model_selection_state_node(id_str) && !roster_elev && !host_delegated {
                    return Err(rbac_deny(&format!(
                        "caller '{caller}' cannot delete model-selection state '{id_str}' without Owner directive or roster_admin elevation"
                    )));
                }
                self.check_target_id_and_tags(is_human_admin, NodeTargetCheck {
                    caller,
                    is_human,
                    is_multi_user,
                    id: id_str,
                    tags: &[],
                    body: None,
                    active_elevs,
                    is_existing: true,
                })?;
                let existing = fetch_existing_node_checked(state, id_str, is_multi_user).await?;
                let existing_tags = existing.as_ref().map(json_node_tags).unwrap_or_default();
                if (is_agent_node_target(id_str, &[])
                    || existing
                        .as_ref()
                        .is_some_and(|_| is_agent_node_target(id_str, &existing_tags)))
                    && !roster_elev
                {
                    if is_self_owned_agent_human(tenancy, caller, id_str) {
                        check_self_owned_agent_delete(caller, id_str, &existing_tags)
                            .map_err(|e| rbac_deny(&e))?;
                    } else {
                        return Err(rbac_deny(&format!(
                            "caller '{caller}' cannot delete agent node '{id_str}' without Owner directive or roster_admin elevation"
                        )));
                    }
                }
                if let Some(node) = existing {
                    self.check_target_id_and_tags(is_human_admin, NodeTargetCheck {
                        caller,
                        is_human,
                        is_multi_user,
                        id: id_str,
                        tags: &existing_tags,
                        body: node.get("body"),
                        active_elevs,
                        is_existing: true,
                    })?;
                    if self.config.enforce_channel_acls {
                        let channels = extract_all_channels(
                            &existing_tags,
                            node.get("body").unwrap_or(&serde_json::Value::Null),
                        );
                        check_channels_acl_write(ctx, &channels).await?;
                    }
                }
                Ok(())
            }
            CommitOp::AddTags { id, tags, .. } | CommitOp::RemoveTags { id, tags, .. } => {
                let id_str = id.trim();
                if is_model_selection_state_node(id_str) && !roster_elev && !host_delegated {
                    return Err(rbac_deny(&format!(
                        "caller '{caller}' cannot modify tags on model-selection state '{id_str}' without Owner directive or roster_admin elevation"
                    )));
                }
                self.check_target_id_and_tags(is_human_admin, NodeTargetCheck {
                    caller,
                    is_human,
                    is_multi_user,
                    id: id_str,
                    tags,
                    body: None,
                    active_elevs,
                    is_existing: true,
                })?;
                let existing = fetch_existing_node_checked(state, id_str, is_multi_user)
                    .await?
                    .filter(|n| n.get("deleted").and_then(serde_json::Value::as_bool) != Some(true));
                let existing_tags = existing.as_ref().map(json_node_tags).unwrap_or_default();
                if matches!(op, CommitOp::AddTags { .. }) {
                    members::check_no_privileged_role_grant(caller, id_str, tags, &existing_tags)?;
                }
                if (is_agent_node_target(id_str, tags)
                    || existing
                        .as_ref()
                        .is_some_and(|_| is_agent_node_target(id_str, &existing_tags)))
                    && !roster_elev
                {
                    if is_self_owned_agent_human(tenancy, caller, id_str) {
                        let (next, prev) = if matches!(op, CommitOp::AddTags { .. }) {
                            (tags.as_slice(), &[][..])
                        } else {
                            (&[][..], tags.as_slice())
                        };
                        check_self_owned_agent_tags(is_human_admin, caller, id_str, next, prev)
                            .map_err(|e| rbac_deny(&e))?;
                    } else {
                        let only_runtime_presence = id_str == caller
                            && !tags.is_empty()
                            && tags.iter().all(|t| {
                                matches!(t.trim().to_ascii_lowercase().as_str(), "offline" | "starting")
                            });
                        if !only_runtime_presence {
                            return Err(rbac_deny(&format!(
                                "caller '{caller}' cannot mutate tags on agent node '{id_str}' without Owner directive or roster_admin elevation"
                            )));
                        }
                    }
                }
                let mut channels = BTreeSet::new();
                if let Some(node) = existing {
                    self.check_target_id_and_tags(is_human_admin, NodeTargetCheck {
                        caller,
                        is_human,
                        is_multi_user,
                        id: id_str,
                        tags: &existing_tags,
                        body: node.get("body"),
                        active_elevs,
                        is_existing: true,
                    })?;
                    if self.config.enforce_channel_acls {
                        channels.extend(extract_all_channels(
                            &existing_tags,
                            node.get("body").unwrap_or(&serde_json::Value::Null),
                        ));
                    }
                }
                if self.config.enforce_channel_acls {
                    channels.extend(extract_all_channels(tags, &serde_json::Value::Null));
                    check_channels_acl_write(ctx, &channels).await?;
                }
                Ok(())
            }
            CommitOp::EmitEvent { kind, target, .. } => {
                let kind_lc = kind.trim().to_ascii_lowercase();
                if kind_lc == "elevation.approved"
                    && !(is_human && batch_approves_elevation_row(ctx.ops, target))
                {
                    return Err(rbac_deny(&format!(
                        "caller '{caller}' cannot emit '{kind}' (owner-only)"
                    )));
                }
                if matches!(
                    kind_lc.as_str(),
                    "elevation.expired"
                        | "elevation.policy_updated"
                        | "policy.auto_mode"
                        | "model.judge.completed"
                ) {
                    return Err(rbac_deny(&format!(
                        "caller '{caller}' cannot emit '{kind}' (owner-only)"
                    )));
                }
                if kind_lc == "elevation.consumed"
                    && !batch_consumes_one_shot_row(ctx.ops, target)
                {
                    return Err(rbac_deny(&format!(
                        "caller '{caller}' cannot emit '{kind}' for '{target}' without atomic one-shot consumption"
                    )));
                }
                if matches!(
                    kind_lc.as_str(),
                    "agent.spawn"
                        | "agent.start"
                        | "agent.stop"
                        | "agent.delete"
                        | "agent.reload"
                        | "model.swap"
                ) && !roster_elev
                {
                    return Err(rbac_deny(&format!(
                        "caller '{caller}' cannot emit '{kind}' without Owner directive or roster_admin elevation"
                    )));
                }
                Ok(())
            }
            CommitOp::TablePut { table, pk, values, .. } => {
                let t_lc = table.trim().to_ascii_lowercase();
                match t_lc.as_str() {
                    "tool_grants" => {
                        let tg_ctx = crate::tool_access::tool_access_aod::ToolGrantCheckCtx {
                            tenancy,
                            caller,
                            is_owner: false,
                            is_human_admin,
                            state,
                            prior_ops: &ctx.ops[..op_idx],
                            ops: ctx.ops,
                        };
                        crate::tool_access::tool_access_aod::check_rbac_tool_grant_put_async(
                            &tg_ctx, pk, values,
                        )
                        .await
                        .map_err(|e| rbac_deny(&e))
                    }
                    "elevations" => {
                        check_elevation_table_put(&self.config, ctx, pk, values).await
                    }
                    "policy_audit" => Err(rbac_deny(&format!(
                        "caller '{caller}' cannot modify policy_audit table (system-only)"
                    ))),
                    _ => members::check_other_table_op(&t_lc, ctx, op).await,
                }
            }
            CommitOp::TablePatch { table, .. } | CommitOp::TableDelete { table, .. } => {
                let t_lc = table.trim().to_ascii_lowercase();
                match t_lc.as_str() {
                    "tool_grants" => Err(rbac_deny(&format!(
                        "caller '{caller}' cannot modify tool_grants table (owner-only)"
                    ))),
                    "elevations" => Err(rbac_deny(&format!(
                        "caller '{caller}' cannot patch or delete elevations rows (owner-only)"
                    ))),
                    "policy_audit" => Err(rbac_deny(&format!(
                        "caller '{caller}' cannot patch or delete policy_audit rows (append-only)"
                    ))),
                    _ => members::check_other_table_op(&t_lc, ctx, op).await,
                }
            }
            CommitOp::PutEdge { .. } | CommitOp::DeleteEdge { .. } => Ok(()),
        }
    }

    fn check_target_id_and_tags(&self, is_human_admin: bool, chk: NodeTargetCheck<'_>) -> Result<(), String> {
        let NodeTargetCheck {
            caller,
            is_human,
            is_multi_user,
            id,
            tags,
            body,
            active_elevs,
            is_existing,
        } = chk;
        let norm_tags: Vec<String> = tags
            .iter()
            .map(|t| {
                impromptu_core::state::normalize_tag(t).unwrap_or_else(|_| t.trim().to_ascii_lowercase())
            })
            .collect();

        if id.trim() == crate::secrets::HOST_SEAL_KEY_NODE_ID {
            if caller != crate::secrets::HOST_SEAL_KEY_WRITER_PRINCIPAL {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cannot modify '{id}' (writable solely by {})",
                    crate::secrets::HOST_SEAL_KEY_WRITER_PRINCIPAL
                )));
            }
            return Ok(());
        }
        if id.trim() == impromptu_core::agent::SYSTEM_MAINTENANCE_NODE_ID {
            return Err(rbac_deny(&format!(
                "caller '{caller}' cannot modify '{}' (owner-only)",
                impromptu_core::agent::SYSTEM_MAINTENANCE_NODE_ID
            )));
        }

        if is_multi_user && has_owner_only_visibility(tags, body) {
            return Err(rbac_deny(&format!(
                "caller '{caller}' cannot modify owner-only node '{id}' (owner-only)"
            )));
        }
        if is_service_descriptor_target(id, &norm_tags) && !is_human_admin {
            return Err(rbac_deny(&format!(
                "caller '{caller}' cannot modify service descriptor '{id}' (requires Owner or Admin)"
            )));
        }

        // 1. `human:*` identity nodes: never writable by non-human callers; non-owner humans
        //    cannot mutate other `human:*` identities or self-grant `role:owner`.
        if id.starts_with("human:") || norm_tags.iter().any(|t| t == "kind:human") {
            if !is_human {
                return Err(rbac_deny(&format!(
                    "non-human caller '{caller}' cannot modify human principal '{id}'"
                )));
            }
            if (!id.is_empty() && id != caller) || norm_tags.iter().any(|t| t == "role:owner") {
                return Err(rbac_deny(&format!(
                    "non-owner caller '{caller}' cannot modify human principal '{id}'"
                )));
            }
        }

        // 2. Policy / RBAC / plugin-config nodes: strictly owner-only (never delegable),
        //    except `policy:swarm.task_dispatch.pause` (strictly `kind:policy` tag only) and
        //    `policy:store.settings` (strictly `kind:policy` tag and canonical editable body)
        //    which Store `Admin` humans may also update.
        let is_dispatch_pause_policy = id == "policy:swarm.task_dispatch.pause"
            && norm_tags.iter().all(|t| t == "kind:policy");
        let is_store_settings_policy = id == crate::settings::STORE_SETTINGS_NODE_ID
            && !norm_tags.is_empty()
            && norm_tags
                .iter()
                .all(|t| t == crate::settings::STORE_SETTINGS_TAG_KIND_POLICY)
            && body.is_some_and(crate::settings::is_admin_editable_store_settings_body);
        let is_admin_editable_policy = is_dispatch_pause_policy || is_store_settings_policy;
        let is_policy_node = is_policy_node_target(id, &norm_tags);
        if is_policy_node && !(is_admin_editable_policy && is_human_admin) {
            return Err(rbac_deny(&format!(
                "caller '{caller}' cannot modify policy node '{id}' (owner-only)"
            )));
        }

        // 3. Elevation nodes (`elev:*` / `kind:elevation`): non-owners may only file brand-new
        //    `status:pending` requests — never approve/activate (`status:active`/`approved`) and
        //    never overwrite, retag, or delete an existing elevation node.
        let is_elev_node =
            id.starts_with("elev:") || norm_tags.iter().any(|t| t == "kind:elevation");
        if is_elev_node {
            if is_existing {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cannot modify or delete existing elevation '{id}' (owner-only)"
                )));
            }
            let body_status = body
                .and_then(|b| b.get("status"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let activates = norm_tags
                .iter()
                .any(|t| matches!(t.as_str(), "status:active" | "status:approved"))
                || matches!(body_status, "active" | "approved");
            let is_pending_only = (norm_tags.iter().any(|t| t == "status:pending")
                || body_status == "pending")
                && !activates;
            if !is_pending_only {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cannot activate or modify elevation '{id}' (owner-only)"
                )));
            }
        }

        // 4. Channel ACL nodes (`channel_acl:*` / `kind:channel_acl`): require owner or an
        //    active `channels_admin` elevation.
        let is_channel_acl = id.starts_with("channel_acl:")
            || norm_tags.iter().any(|t| t == "kind:channel_acl");
        if is_channel_acl && !is_human_admin && !elevs_grant_group(active_elevs, "channels_admin", None) {
            return Err(rbac_deny(&format!(
                "caller '{caller}' cannot modify channel ACL '{id}' without channels_admin elevation"
            )));
        }

        // 5. Operator-configured `protected_kinds`: require owner or matching active elevation.
        for kind in &self.config.protected_kinds {
            let clean = kind.trim().to_ascii_lowercase();
            if clean.is_empty() {
                continue;
            }
            let tag = if clean.starts_with("kind:") {
                clean.clone()
            } else {
                format!("kind:{clean}")
            };
            let bare = tag.trim_start_matches("kind:");
            if norm_tags.iter().any(|t| t == &tag)
                && !elevs_grant_kind(active_elevs, bare)
            {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cannot modify protected '{tag}' node without active elevation"
                )));
            }
        }

        Ok(())
    }
}

struct CommitValidationReq<'a> {
    caller: &'a str,
    preconditions: &'a [impromptu_core::state::Precondition],
    ops: &'a [impromptu_core::state::CommitOp],
    meta: &'a serde_json::Value,
    state: &'a Option<impromptu_core::StateFn>,
    now_ms: i64,
}

struct NodeTargetCheck<'a> {
    caller: &'a str,
    is_human: bool,
    is_multi_user: bool,
    id: &'a str,
    tags: &'a [String],
    body: Option<&'a serde_json::Value>,
    active_elevs: &'a [serde_json::Value],
    is_existing: bool,
}

/// Single human-owner predicate shared between `validate_commit_at` and elevation policy /
/// `initiating_principal` checks (works identically for `tenancy: Some(...)` and `tenancy: None`).
fn eval_human_owner(
    tenancy: &Option<TenancyMode>,
    principal: &str,
    human_node: Option<&serde_json::Value>,
) -> bool {
    let p = principal.trim();
    if crate::elevations::is_non_human_principal(p) {
        return false;
    }
    let active_node = human_node
        .filter(|n| n.get("deleted").and_then(serde_json::Value::as_bool) != Some(true));
    if active_node.is_some_and(|n| json_node_has_any_tag(n, REVOKED_PRINCIPAL_TAGS)) {
        return false;
    }
    active_node.is_some_and(|n| json_node_has_any_tag(n, &["role:owner"]))
        || tenancy
            .as_ref()
            .is_some_and(|t| crate::elevations::tenancy_has_human_owner(t, p))
        || (tenancy.is_none() && human_node.is_none() && p == "human:owner")
}

pub(crate) async fn state_is_human_owner(
    tenancy: &Option<TenancyMode>,
    principal: &str,
    sf: &impromptu_core::StateFn,
) -> bool {
    let p = principal.trim();
    if crate::elevations::is_non_human_principal(p) {
        return false;
    }
    let bare = p.strip_prefix("human:").unwrap_or(p);
    let canon = format!("human:{bare}");
    let Ok(mut node) = sf(format!("node:{canon}")).await else {
        return false;
    };
    if node.is_none() && !p.starts_with("human:") {
        let Ok(fallback) = sf(format!("node:{bare}")).await else {
            return false;
        };
        node = fallback;
    }
    if node
        .as_ref()
        .filter(|n| n.get("deleted").and_then(serde_json::Value::as_bool) != Some(true))
        .is_some_and(|n| json_node_has_any_tag(n, REVOKED_PRINCIPAL_TAGS))
    {
        return false;
    }
    let state = Some(std::sync::Arc::clone(sf));
    let Ok(mut rows) = members::load_members_from_state(&state).await else {
        return false;
    };
    let is_default_human =
        canon.eq_ignore_ascii_case(impromptu_core::state::DEFAULT_HUMAN_PRINCIPAL);
    if !rows.is_empty() {
        if is_default_human
            || pin_store_member_rows(&state, &canon, &serde_json::Value::Null, &[], &mut rows)
                .await
                .is_err()
        {
            return false;
        }
        return !members::is_member_suspended_or_revoked(&rows, &canon)
            && rows.iter().any(|m| m.principal.trim() == canon && m.is_active_owner());
    }
    let Ok(is_mu) = members::resolve_state_multi_user(tenancy, &state).await else {
        return false;
    };
    let eff_tenancy = members::override_single_user_for_multi_user(tenancy.clone(), is_mu);
    if is_mu && is_default_human {
        let static_owner = matches!(
            &eff_tenancy,
            Some(t @ TenancyMode::MultiUser { .. })
                if crate::elevations::tenancy_has_human_owner(t, p)
        );
        if !static_owner
            || !matches!(is_multi_user_state(&state).await, Ok(false))
        {
            return false;
        }
    }
    eval_human_owner(&eff_tenancy, p, node.as_ref())
}

/// Enforces `specs/cloud.md` §4.3 Path A: `system:host_seal_key` is writable/deletable solely by
/// trusted host `agent:lead` and must retain `visibility:owner_only`.
fn check_host_seal_key_op(
    caller: &str,
    op: &impromptu_core::state::CommitOp,
) -> Result<(), String> {
    use crate::secrets::{HOST_SEAL_KEY_NODE_ID, HOST_SEAL_KEY_WRITER_PRINCIPAL};
    use impromptu_core::state::CommitOp;
    let target = match op {
        CommitOp::PutNode { id, .. } => id.as_deref().map(str::trim),
        CommitOp::PatchNode { id, .. }
        | CommitOp::DeleteNode { id, .. }
        | CommitOp::AddTags { id, .. }
        | CommitOp::RemoveTags { id, .. } => Some(id.trim()),
        _ => None,
    };
    if target != Some(HOST_SEAL_KEY_NODE_ID) {
        return Ok(());
    }
    if caller != HOST_SEAL_KEY_WRITER_PRINCIPAL {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot modify '{HOST_SEAL_KEY_NODE_ID}' (writable solely by {HOST_SEAL_KEY_WRITER_PRINCIPAL})"
        )));
    }
    match op {
        CommitOp::PutNode { tags, .. } if !has_normalized_owner_only_tag(tags) => {
            Err(rbac_deny(&format!(
                "'{HOST_SEAL_KEY_NODE_ID}' must carry visibility:owner_only"
            )))
        }
        CommitOp::RemoveTags { tags, .. } if has_owner_only_visibility(tags, None) => {
            Err(rbac_deny(&format!(
                "cannot strip visibility:owner_only from '{HOST_SEAL_KEY_NODE_ID}'"
            )))
        }
        _ => Ok(()),
    }
}

fn has_normalized_owner_only_tag(tags: &[String]) -> bool {
    tags.iter().any(|t| {
        impromptu_core::state::normalize_tag(t)
            .is_ok_and(|n| matches!(n.as_str(), "visibility:owner_only" | "visibility:owner-only"))
    })
}

/// Validates all `system:host_seal_key` node mutations in a batch, rejecting `PatchNode` when
/// the node is absent (including create-if-absent, `state: None`, or after an intra-batch
/// `DeleteNode`) or lacks a `visibility:owner_only` tag.
async fn check_host_seal_key_batch(
    caller: &str,
    preconditions: &[impromptu_core::state::Precondition],
    ops: &[impromptu_core::state::CommitOp],
    state: &Option<impromptu_core::StateFn>,
) -> Result<(), String> {
    use crate::secrets::HOST_SEAL_KEY_NODE_ID;
    use impromptu_core::state::{has_create_if_absent_node_pre, CommitOp};
    // `None` = not yet staged in this batch; `Some(has_owner_only_tag)` = staged state.
    let mut staged_owner_only: Option<bool> = None;
    let create_if_absent = has_create_if_absent_node_pre(preconditions, HOST_SEAL_KEY_NODE_ID);
    let read_live = || async {
        let Some(sf) = state.as_ref() else {
            return Ok::<_, String>(None);
        };
        Ok(sf(format!("node:{HOST_SEAL_KEY_NODE_ID}"))
            .await
            .map_err(|e| {
                rbac_deny(&format!(
                    "failed to read existing node '{HOST_SEAL_KEY_NODE_ID}': {e}"
                ))
            })?
            .filter(|n| n.get("deleted").and_then(serde_json::Value::as_bool) != Some(true)))
    };
    for op in ops {
        check_host_seal_key_op(caller, op)?;
        match op {
            CommitOp::PutNode { id: Some(id), .. } if id.trim() == HOST_SEAL_KEY_NODE_ID => {
                staged_owner_only = Some(true);
            }
            CommitOp::DeleteNode { id, .. } if id.trim() == HOST_SEAL_KEY_NODE_ID => {
                staged_owner_only = Some(false);
            }
            CommitOp::AddTags { id, tags, .. }
                if id.trim() == HOST_SEAL_KEY_NODE_ID
                    && staged_owner_only.is_none()
                    && !create_if_absent
                    && has_normalized_owner_only_tag(tags) =>
            {
                if read_live().await?.is_some() {
                    staged_owner_only = Some(true);
                }
            }
            CommitOp::PatchNode { id, .. } if id.trim() == HOST_SEAL_KEY_NODE_ID => {
                let ok = match staged_owner_only {
                    Some(v) => v,
                    None if create_if_absent => false,
                    None => read_live()
                        .await?
                        .is_some_and(|n| has_normalized_owner_only_tag(&json_node_tags(&n))),
                };
                if !ok {
                    return Err(rbac_deny(&format!(
                        "'{HOST_SEAL_KEY_NODE_ID}' must exist and carry visibility:owner_only before patch"
                    )));
                }
                staged_owner_only = Some(true);
            }
            _ => {}
        }
    }
    Ok(())
}

fn rbac_deny(msg: &str) -> String {
    format!(
        "{}rbac: {msg}",
        PERMISSION_DENIED_PREFIX
    )
}

pub fn is_agent_node_target(id: &str, tags: &[String]) -> bool {
    id.trim().starts_with("agent:")
        || tags.iter().any(|t| {
            matches!(t.trim().to_ascii_lowercase().as_str(), "agent" | "kind:agent")
        })
}

fn rbac_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn json_node_tags(node: &serde_json::Value) -> Vec<String> {
    node.get("tags")
        .and_then(serde_json::Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn json_node_has_any_tag(node: &serde_json::Value, wanted: &[&str]) -> bool {
    node.get("tags")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|v| {
                v.as_str().is_some_and(|t| {
                    let clean = t.trim();
                    wanted.iter().any(|w| clean.eq_ignore_ascii_case(w))
                })
            })
        })
}

async fn fetch_existing_node(
    state: &Option<impromptu_core::StateFn>,
    id: &str,
) -> Option<serde_json::Value> {
    if id.is_empty() {
        return None;
    }
    let sf = state.as_ref()?;
    sf(format!("node:{id}")).await.ok().flatten()
}

fn extract_op_channel(tags: &[String], body: &serde_json::Value) -> Option<String> {
    for t in tags {
        if let Some(ch) = t.trim().strip_prefix("channel:") {
            let clean = ch.trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    body.get("channel")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

impl impromptu_core::Plugin for Rbac {
    fn name(&self) -> &str {
        RBAC_PLUGIN_NAME
    }

    fn register(&self, ctx: &mut impromptu_core::Context) -> Result<(), String> {
        ctx.funcs.retain(|f| f.name != RBAC_PLUGIN_NAME);
        if !self.config.enabled {
            ctx.extensions.remove::<impromptu_core::state::CommitAuthResolver>();
            return Ok(());
        }
        ctx.extensions.insert(members::build_commit_auth_resolver(self.config.tenancy.clone()));
        let policy = self.clone();
        let func = impromptu_core::annotate_contract(
            impromptu_core::Func::on(
                RBAC_PLUGIN_NAME,
                ["store.commit.before"],
                move |inp, state| {
                    let policy = policy.clone();
                    async move {
                        let caller = inp
                            .event
                            .payload
                            .get("caller")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("");
                        let preconditions: Vec<impromptu_core::state::Precondition> =
                            serde_json::from_value(
                                inp.event
                                    .payload
                                    .get("preconditions")
                                    .filter(|v| !v.is_null())
                                    .cloned()
                                    .unwrap_or_else(|| serde_json::json!([])),
                            )
                            .map_err(|e| format!("invalid commit preconditions: {e}"))?;
                        let ops: Vec<impromptu_core::state::CommitOp> = serde_json::from_value(
                            inp.event
                                .payload
                                .get("ops")
                                .cloned()
                                .unwrap_or_else(|| serde_json::json!([])),
                        )
                        .map_err(|e| format!("invalid commit ops: {e}"))?;
                        let next_ep = if members::ops_touch_store_members(&ops) {
                            Some(members::next_members_epoch_value(&state).await?)
                        } else {
                            None
                        };
                        policy
                            .validate_commit_with_preconditions(
                                caller,
                                &preconditions,
                                &ops,
                                &inp.event.meta,
                                &state,
                            )
                            .await?;
                        if let Some(ep) = next_ep {
                            return Ok(impromptu_core::Output::default().with_state_put(members::STORE_MEMBERS_EPOCH_KEY, ep));
                        }
                        Ok(impromptu_core::Output::default())
                    }
                },
            )
            .with_priority(RBAC_PRIORITY),
            "Enforce Store-scope multi-tenant RBAC, owner-only principal/policy/elevation gates, and channel ACLs",
            &[],
            &[RBAC_STATE_HUMAN_GLOB, RBAC_STATE_AGENT_GLOB, RBAC_STATE_ELEV_GLOB, "table:*"],
            &[],
            &["store"],
        )
        .with_meta_field("scope", serde_json::json!("store"));
        ctx.func(func);
        Ok(())
    }
}

fn resolve_oop_rbac_config(
    raw_cfg: &serde_json::Value,
    group_configs: &std::collections::BTreeMap<
        String,
        impromptu_core::plugin::GroupConfigEntry,
    >,
) -> Result<Rbac, impromptu_core::rpc::RpcError> {
    use crate::elevations::{ElevationsConfig, ELEVATIONS_NAME};
    use impromptu_core::rpc::{RpcError, RpcErrorCode};
    let mut rbac = if let Some(entry) = group_configs.get(RBAC_PLUGIN_NAME) {
        let mut r = Rbac::from_config_value(&entry.config)
            .map_err(|m| RpcError::new(RpcErrorCode::InvalidParams, m))?;
        if !entry.enabled {
            r.config.enabled = false;
        }
        r
    } else {
        Rbac::from_config_value(raw_cfg)
            .map_err(|m| RpcError::new(RpcErrorCode::InvalidParams, m))?
    };
    if let Some(elev_entry) = group_configs.get(ELEVATIONS_NAME) {
        let mut elev_cfg = ElevationsConfig::from_config_value(&elev_entry.config)
            .map_err(|m| RpcError::new(RpcErrorCode::InvalidParams, m))?;
        elev_cfg.enabled = elev_entry.enabled;
        rbac.config
            .apply_elevations_config(&elev_cfg)
            .map_err(|m| RpcError::new(RpcErrorCode::InvalidParams, m))?;
    }
    Ok(rbac)
}

/// Builds the standalone out-of-process `impromptu-rbac` (`scope = "store"`) plugin enforcing
/// [`Rbac`] on authoritative `store.commit.before` across `impromptu-store` and
/// external store RPC daemons with zero domain coupling inside `packages/store/`.
pub fn build_rbac_oop_plugin() -> impromptu_core::plugin::PluginBuilder {
    use impromptu_core::plugin::{
        CallbackDecl,
        CallbackMode,
        ConfigReloadParams,
        ConfigReloadResult,
        EventHandleResult,
        EventParams,
        HelloParams,
        PluginBuilder,
        PluginPeerSlot,
        StateView,
    };
    use impromptu_core::rpc::{RpcError, RpcErrorCode};
    use std::sync::{Arc, RwLock};

    let cbs = vec![CallbackDecl {
        pattern: EVENT_STORE_COMMIT_BEFORE.to_string(),
        mode: CallbackMode::Blocking,
        priority: RBAC_PRIORITY,
        state: StateView::Full,
        include_state: true,
        ..CallbackDecl::default()
    }];
    let cbs_reload = cbs.clone();
    let state: Arc<RwLock<Rbac>> = Arc::new(RwLock::new(Rbac::default()));
    let state_hello = Arc::clone(&state);
    let state_reload = Arc::clone(&state);
    let state_ev = Arc::clone(&state);
    let slot = PluginPeerSlot::new();
    let slot_ev = slot.clone();

    PluginBuilder::new(RBAC_PLUGIN_NAME)
        .version(env!("CARGO_PKG_VERSION"))
        .with_slot(slot)
        .callbacks(cbs)
        .on_hello(move |hello: HelloParams, reply, _slot| {
            let rbac = resolve_oop_rbac_config(&hello.config, &hello.group_configs)?;
            if !rbac.config.enabled {
                reply.events.clear();
            }
            *state_hello.write().unwrap_or_else(|e| e.into_inner()) = rbac;
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let state_reload = Arc::clone(&state_reload);
            let cbs_reload = cbs_reload.clone();
            async move {
                let rbac = resolve_oop_rbac_config(&params.config, &params.group_configs)?;
                let (active_groups, events) = if rbac.config.enabled {
                    (vec![RBAC_PLUGIN_NAME.to_string()], cbs_reload)
                } else {
                    (Vec::new(), Vec::new())
                };
                *state_reload.write().unwrap_or_else(|e| e.into_inner()) = rbac;
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups,
                    tools: Vec::new(),
                    events,
                })
            }
        })
        .on_event_handle(move |params: EventParams| {
            let state_ev = Arc::clone(&state_ev);
            let peer = slot_ev.clone();
            async move {
                if params.kind != EVENT_STORE_COMMIT_BEFORE {
                    return Ok(EventHandleResult::default());
                }
                let policy = state_ev.read().unwrap_or_else(|e| e.into_inner()).clone();
                if !policy.config.enabled {
                    return Ok(EventHandleResult::default());
                }
                let caller = params
                    .payload
                    .get("caller")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                let preconditions: Vec<impromptu_core::state::Precondition> = serde_json::from_value(
                    params
                        .payload
                        .get("preconditions")
                        .filter(|v| !v.is_null())
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!([])),
                )
                .map_err(|e| {
                    RpcError::new(
                        RpcErrorCode::InvalidParams,
                        format!("invalid commit preconditions: {e}"),
                    )
                })?;
                let ops: Vec<impromptu_core::state::CommitOp> = serde_json::from_value(
                    params
                        .payload
                        .get("ops")
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!([])),
                )
                .map_err(|e| {
                    RpcError::new(
                        RpcErrorCode::InvalidParams,
                        format!("invalid commit ops: {e}"),
                    )
                })?;
                let sf: impromptu_core::StateFn = Arc::new(move |key: String| {
                    let p = peer.clone();
                    Box::pin(async move { p.state_get(&key).await.map_err(|e| e.message) })
                });
                let meta = params
                    .payload
                    .get("meta")
                    .unwrap_or(&serde_json::Value::Null);
                let state_opt = Some(sf);
                let next_ep = if members::ops_touch_store_members(&ops) {
                    Some(members::next_members_epoch_value(&state_opt).await.map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?)
                } else {
                    None
                };
                policy
                    .validate_commit_with_preconditions(
                        caller,
                        &preconditions,
                        &ops,
                        meta,
                        &state_opt,
                    )
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
                let mut out = EventHandleResult::default();
                if let Some(ep) = next_ep {
                    out.state_patch.insert(members::STORE_MEMBERS_EPOCH_KEY.into(), Some(ep));
                }
                Ok(out)
            }
        })
}

#[cfg(test)]
mod tests {
    use super::members::caller_commit_meta_for_tenancy;
    use super::members::tests::{mk_probe_node, raw_member_put, NodeProbeBackend};
    use super::*;
    use impromptu_core::state::{
        CommitMeta, CommitPrivilege, CommitProvenance, Node, StoreBackend, StoreReadResult,
        STORE_PRINCIPAL,
    };
    use impromptu_store::in_memory_store;
    use impromptu_store::policy::STORE_META_NODE_ID;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn caller_commit_meta_for_tenancy_enforces_revocation_default_human_and_zero_reads() {
        let mk_meta_node = |multi_user: bool| {
            StoreReadResult::Node(Some(Node {
                id: STORE_META_NODE_ID.into(),
                tags: vec![],
                owner: STORE_PRINCIPAL.into(),
                body: json!({ "multi_user": multi_user }),
                version: 1,
                updated_at: 1,
                deleted: false,
            }))
        };
        let raw = in_memory_store();
        let probe = Arc::new(NodeProbeBackend::new(Arc::clone(raw.backend())));
        let store =
            impromptu_store::Store::from_backend(Arc::clone(&probe) as Arc<dyn StoreBackend>);

        // Non-MultiUser resolved (None or Some(SingleUser)) returns CommitMeta::default() with 0
        // StoreRead::Node reads, even when store:meta and actor nodes would fail on read.
        for id in [STORE_META_NODE_ID, "human:owner", "owner", "human:alice", "alice"] {
            probe.set(id, Err("must not read node for non-MultiUser tenancy".into()));
        }
        let su_owner = TenancyMode::single_user("human:owner");
        let su_alice = TenancyMode::single_user("human:alice");
        for cfg in [None, Some(&su_owner), Some(&su_alice)] {
            for who in ["human:owner", "owner", "human:alice", "alice", "agent:lead"] {
                let _ = probe.take_reads();
                let meta = caller_commit_meta_for_tenancy(&store, who, cfg).unwrap();
                assert_eq!(meta, CommitMeta::default(), "cfg={cfg:?} who={who}");
                assert!(probe.take_reads().is_empty(), "cfg={cfg:?} who={who}");
            }
        }
        probe.clear();

        let static_mu = TenancyMode::MultiUser {
            owners: BTreeSet::from(["human:alice".into(), "human:owner".into()]),
            members: BTreeMap::from([
                ("human:carol".into(), PrincipalRole::Admin),
                ("human:bob".into(), PrincipalRole::Member),
                ("human:dave".into(), PrincipalRole::Guest),
            ]),
        };

        // Unrevoked baseline on non-shared empty-roster store (including legacy human:owner).
        for (who, want_priv, want_prov, want_reads) in [
            ("human:alice", CommitPrivilege::Owner, CommitProvenance::Directive, vec!["human:alice"]),
            ("alice", CommitPrivilege::Owner, CommitProvenance::Directive, vec!["alice", "human:alice"]),
            ("human:carol", CommitPrivilege::Admin, CommitProvenance::Request, vec!["human:carol"]),
            ("carol", CommitPrivilege::Admin, CommitProvenance::Request, vec!["carol", "human:carol"]),
            ("human:bob", CommitPrivilege::None, CommitProvenance::Request, vec!["human:bob"]),
            ("bob", CommitPrivilege::None, CommitProvenance::Request, vec!["bob", "human:bob"]),
            ("human:dave", CommitPrivilege::None, CommitProvenance::UntrustedData, vec![]),
            ("human:eve", CommitPrivilege::None, CommitProvenance::UntrustedData, vec![]),
            ("agent:lead", CommitPrivilege::None, CommitProvenance::UntrustedData, vec![]),
            (
                "human:owner",
                CommitPrivilege::Owner,
                CommitProvenance::Directive,
                vec!["human:owner", STORE_META_NODE_ID],
            ),
        ] {
            let _ = probe.take_reads();
            let meta = caller_commit_meta_for_tenancy(&store, who, Some(&static_mu)).unwrap();
            assert_eq!(
                (meta.caller_privilege, meta.provenance, meta.initiating_principal.as_deref()),
                (Some(want_priv), Some(want_prov), Some(who)),
                "baseline {who}"
            );
            let mut got_reads = probe.take_reads();
            got_reads.sort();
            assert_eq!(got_reads, want_reads, "reads for {who}");
        }

        // Default human (human:owner, human:OWNER, and bare owner) clamps on store:meta multi_user
        // across Owner, Admin, and Member, and propagates store:meta read errors.
        for (listed, callers) in [
            ("human:owner", &["human:owner", " human:owner ", "owner"][..]),
            ("human:OWNER", &["human:OWNER", "OWNER"][..]),
        ] {
            for role in [PrincipalRole::Owner, PrincipalRole::Admin, PrincipalRole::Member] {
                let mu = if role == PrincipalRole::Owner {
                    TenancyMode::multi_user([listed], BTreeMap::new())
                } else {
                    TenancyMode::multi_user(
                        ["human:alice"],
                        BTreeMap::from([(listed.into(), role)]),
                    )
                };
                for &who in callers {
                    probe.clear();
                    probe.set(STORE_META_NODE_ID, Ok(mk_meta_node(true)));
                    let meta = caller_commit_meta_for_tenancy(&store, who, Some(&mu)).unwrap();
                    assert_eq!(
                        (meta.caller_privilege, meta.provenance, meta.initiating_principal.as_deref()),
                        (Some(CommitPrivilege::None), Some(CommitProvenance::UntrustedData), Some(who.trim())),
                        "shared {listed} {role:?} {who:?}"
                    );
                    probe.set(STORE_META_NODE_ID, Err("meta boom".into()));
                    let err = caller_commit_meta_for_tenancy(&store, who, Some(&mu)).unwrap_err();
                    assert!(err.contains("meta boom"), "{listed} {role:?} {who:?}: {err}");
                    probe.set(STORE_META_NODE_ID, Ok(StoreReadResult::HeadSeq(3)));
                    assert!(caller_commit_meta_for_tenancy(&store, who, Some(&mu)).is_err());
                }
            }
        }

        // All 4 REVOKED_PRINCIPAL_TAGS (canonical + padded uppercase) clamp Owner/Admin/Member on
        // both static MultiUser and populated store_members, including bare caller when either
        // node:human:<p> or node:<p> is revoked; deleted tombstones are ignored; Err propagates.
        let all_rev: Vec<String> = REVOKED_PRINCIPAL_TAGS.iter().map(|t| (*t).into()).collect();
        for populated in [false, true] {
            if populated {
                ensure_store_members_table(&store).unwrap();
                raw.backend()
                    .commit(
                        &[],
                        &[
                            raw_member_put("human:alice", "owner"),
                            raw_member_put("human:carol", "admin"),
                            raw_member_put("human:bob", "member"),
                        ],
                    )
                    .unwrap();
            }
            let cfg = (!populated).then_some(&static_mu);
            for (canon, bare, want_priv, want_prov) in [
                ("human:alice", "alice", CommitPrivilege::Owner, CommitProvenance::Directive),
                ("human:carol", "carol", CommitPrivilege::Admin, CommitProvenance::Request),
                ("human:bob", "bob", CommitPrivilege::None, CommitProvenance::Request),
            ] {
                for &tag in REVOKED_PRINCIPAL_TAGS {
                    for raw_tag in [tag.to_string(), format!(" {} ", tag.to_ascii_uppercase())] {
                        for (nid, callers) in [(canon, &[canon, bare][..]), (bare, &[bare][..])] {
                            probe.clear();
                            probe.set(nid, Ok(mk_probe_node(nid, vec![raw_tag.clone()], false)));
                            for &who in callers {
                                let meta = caller_commit_meta_for_tenancy(&store, who, cfg).unwrap();
                                assert_eq!(
                                    (meta.caller_privilege, meta.provenance),
                                    (Some(CommitPrivilege::None), Some(CommitProvenance::UntrustedData)),
                                    "pop={populated} nid={nid} who={who} tag={raw_tag:?}"
                                );
                            }
                        }
                    }
                }
                // Deleted tombstones do not revoke.
                probe.clear();
                probe.set(canon, Ok(mk_probe_node(canon, all_rev.clone(), true)));
                probe.set(bare, Ok(mk_probe_node(bare, all_rev.clone(), true)));
                for who in [canon, bare] {
                    let meta = caller_commit_meta_for_tenancy(&store, who, cfg).unwrap();
                    assert_eq!(
                        (meta.caller_privilege, meta.provenance),
                        (Some(want_priv), Some(want_prov)),
                        "deleted pop={populated} who={who}"
                    );
                }
                // Read errors and unexpected payloads propagate (including paired node for bare).
                for (nid, callers) in [(canon, &[canon, bare][..]), (bare, &[bare][..])] {
                    probe.clear();
                    probe.set(nid, Err("node boom".into()));
                    for &who in callers {
                        let err = caller_commit_meta_for_tenancy(&store, who, cfg).unwrap_err();
                        assert!(err.contains("node boom"), "pop={populated} nid={nid} who={who}: {err}");
                    }
                    probe.set(nid, Ok(StoreReadResult::HeadSeq(7)));
                    for &who in callers {
                        assert!(caller_commit_meta_for_tenancy(&store, who, cfg).is_err());
                    }
                }
                probe.clear();
                probe.set(canon, Ok(mk_probe_node(canon, vec!["disabled".into()], false)));
                probe.set(bare, Err("paired bare boom".into()));
                assert!(caller_commit_meta_for_tenancy(&store, bare, cfg)
                    .unwrap_err()
                    .contains("paired bare boom"));
            }
        }
    }

    #[tokio::test]
    async fn state_is_human_owner_direct_overrides_stale_single_user_and_fails_closed() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let mk_sf = |meta: Result<Option<bool>, &'static str>, fail_scan: bool| {
            let reads = Arc::new(AtomicUsize::new(0));
            let rc = Arc::clone(&reads);
            let sf: impromptu_core::StateFn = Arc::new(move |k: String| {
                let rc = Arc::clone(&rc);
                Box::pin(async move {
                    if fail_scan && k.starts_with("table:store_members?limit=") {
                        return Err("scan boom".into());
                    }
                    if k == format!("node:{STORE_META_NODE_ID}") {
                        rc.fetch_add(1, Ordering::SeqCst);
                        return meta.map_err(str::to_string).map(|o| o.map(|mu| json!({"body": {"multi_user": mu}})));
                    }
                    Ok((k == "node:human:dana").then(|| json!({"tags": ["role:owner"]})))
                })
            });
            (sf, reads)
        };
        let su_alice = Some(TenancyMode::single_user("human:alice"));
        let su_owner = Some(TenancyMode::single_user("human:owner"));
        let (mu_sf, _) = mk_sf(Ok(Some(true)), false);
        assert!(!state_is_human_owner(&su_alice, "human:alice", &mu_sf).await);
        assert!(!state_is_human_owner(&su_owner, "human:owner", &mu_sf).await);
        assert!(state_is_human_owner(&su_alice, "human:dana", &mu_sf).await);
        assert!(!state_is_human_owner(&su_alice, "human:alice", &mk_sf(Err("meta boom"), false).0).await);
        assert!(!state_is_human_owner(&su_alice, "human:alice", &mk_sf(Ok(None), true).0).await);
        let mu_alice = Some(TenancyMode::multi_user(["human:alice"], BTreeMap::new()));
        let (no_meta, reads) = mk_sf(Err("must not read"), false);
        assert!(state_is_human_owner(&mu_alice, "human:alice", &no_meta).await);
        assert_eq!(reads.load(Ordering::SeqCst), 0);
    }
}
