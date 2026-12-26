//! Multi-tenant RBAC, instruction provenance (`single_user` / `multi_user`), persisted channel
//! ACLs (`channel_acls`), and higher-layer scoped `Store` access policies (`ScopedStoreGuard`).
//!
//! Keeps `plugins/store/` strictly focused on generic coordination graph + ORM primitives while
//! enforcing per-turn and initiating-principal access control above the substrate.

mod elev_match;
mod protected_roots;

use crate::elevations::{
    batch_approves_elevation_row, check_admin_elevation_approval_async,
    check_rbac_batch_ownership_async, check_rbac_owner_scoped_tables_async,
    check_self_owned_agent_delete, check_self_owned_agent_tags, has_active_elevation,
    is_self_owned_agent_human, sql_int, sql_text, sql_val_to_json, AdminElevationApprovalCtx,
    ElevationApprovalPolicy, PowerGroup, REVOKED_PRINCIPAL_TAGS,
};
use elev_match::{elev_node_active_for, elevs_grant_group, elevs_grant_kind};
use impromptu_store::{store_table, Caller, Store, StoreRecord, TableQuery, VersionedRow};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub use protected_roots::PROTECTED_ROOT_APPROVALS_NODE_ID;

pub const CHANNEL_ACLS_TABLE: &str = "channel_acls";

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
                        (InstructionProvenance::Request, clamped)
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
                // Non-owner requests cap privilege below Owner regardless of acting_principal.
                let capped_actor = match self.acting_role {
                    PrincipalRole::Owner => PrincipalRole::Member,
                    PrincipalRole::Admin => PrincipalRole::Member,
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
    }

    /// True when an `Owner` initiated this turn as a `Directive` (including delegated agents).
    pub fn has_owner_provenance(&self) -> bool {
        self.provenance == InstructionProvenance::Directive
            && self.tenancy.is_owner(&self.initiating_principal)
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

    pub fn allows_write(&self, ctx: &TrustedContext) -> bool {
        if self.is_denied(ctx) {
            return false;
        }
        if ctx.provenance() == InstructionProvenance::UntrustedData {
            return false;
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
        let act = ctx.acting_principal().trim();
        let init = ctx.initiating_principal().trim();
        denied.iter().any(|p| p == act || p == init)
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
pub fn ensure_channel_acl_table(store: &Store) -> Result<(), String> {
    store.ensure_table(&ChannelAcl::SCHEMA)
}

/// Creates or updates a [`ChannelAcl`]. Only `Owner` directives (or an active `ChannelsAdmin`
/// elevation with owner provenance) may mutate channel ACLs.
pub fn upsert_channel_acl(
    store: &Store,
    ctx: &TrustedContext,
    mut acl: ChannelAcl,
    now_ms: i64,
) -> Result<VersionedRow<ChannelAcl>, String> {
    let can_manage = ctx.is_owner_directive()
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
    if acl.channel.trim().is_empty() {
        return Err("channel ACL requires a non-empty channel name".into());
    }
    ensure_channel_acl_table(store)?;
    acl.updated_by = ctx.acting_principal().to_string();
    let caller = Caller::new(ctx.acting_principal());
    store
        .table_put(&caller, &acl, None, false)
        .map_err(|e| e.to_string())
}

pub fn get_channel_acl(store: &Store, channel: &str) -> Result<Option<ChannelAcl>, String> {
    ensure_channel_acl_table(store)?;
    store
        .table_get::<ChannelAcl>(channel)
        .map_err(|e| e.to_string())
}

pub fn list_channel_acls(store: &Store) -> Result<Vec<ChannelAcl>, String> {
    ensure_channel_acl_table(store)?;
    store
        .table_query::<ChannelAcl>(TableQuery::new())
        .map_err(|e| e.to_string())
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

/// Higher-layer RBAC & elevation policy evaluator sitting above `plugins/store/`.
#[derive(Debug, Clone)]
pub struct ScopedStoreGuard<'a> {
    store: &'a Store,
}

impl<'a> ScopedStoreGuard<'a> {
    pub fn new(store: &'a Store) -> Self {
        Self { store }
    }

    /// Evaluates whether `ctx` is authorized to execute `op` at `now_ms`.
    pub fn check(&self, ctx: &TrustedContext, op: &StoreOperation, now_ms: i64) -> Result<AccessDecision, String> {
        if ctx.provenance() == InstructionProvenance::UntrustedData {
            return match op {
                StoreOperation::ReadNode { .. } => {
                    Ok(AccessDecision::Allow { via: "read_only_untrusted".into() })
                }
                StoreOperation::ReadChannel { channel } => {
                    self.check_channel_read(ctx, channel)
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
        if ctx.is_owner_directive() || ctx.has_owner_provenance() {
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
    now_ms: i64,
    caller_node: Option<&'a serde_json::Value>,
    meta: &'a serde_json::Value,
    ops: &'a [impromptu_store::CommitOp],
    active_elevs: &'a [serde_json::Value],
    state: &'a Option<impromptu_core::StateFn>,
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
        let root_val = impromptu_core::config::load_config_json(p)?;
        let root_obj = root_val.as_object();
        if let Some(obj) = root_obj {
            impromptu_core::config::reject_legacy_plugin_config_keys(obj, Some(p))?;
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

    /// Validates a `store.commit.before` batch using the authoritative system wall clock
    /// (never trusting `meta["now_ms"]` from caller/event JSON).
    pub async fn validate_commit(
        &self,
        caller: &str,
        ops: &[impromptu_store::CommitOp],
        meta: &serde_json::Value,
        state: &Option<impromptu_core::StateFn>,
    ) -> Result<(), String> {
        self.validate_commit_at(caller, ops, meta, state, rbac_now_ms())
            .await
    }

    /// Deterministic-clock entry point for [`Self::validate_commit`] (tests pass an explicit `now_ms`).
    pub async fn validate_commit_at(
        &self,
        caller: &str,
        ops: &[impromptu_store::CommitOp],
        meta: &serde_json::Value,
        state: &Option<impromptu_core::StateFn>,
        now_ms: i64,
    ) -> Result<(), String> {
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
        if caller == "system" || caller == impromptu_store::STORE_PRINCIPAL {
            if ops.iter().any(protected_roots::targets_approvals_node) {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cannot modify '{PROTECTED_ROOT_APPROVALS_NODE_ID}'"
                )));
            }
            return check_rbac_batch_ownership_async(
                &self.config.tenancy, caller, true, true, ops, meta, state,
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
            (Some(sf), Some(k)) => sf(k).await.ok().flatten(),
            _ => None,
        };
        if let Some(ref node) = caller_node {
            if json_node_has_any_tag(node, &["status:suspended", "role:revoked", "rbac:denied"]) {
                return Err(rbac_deny(&format!("caller '{caller}' is suspended or revoked")));
            }
        }

        let is_human = caller.starts_with("human:");
        let bare_caller = caller
            .strip_prefix("human:")
            .or_else(|| caller.strip_prefix("agent:"))
            .unwrap_or(caller);
        let is_owner =
            is_human && eval_human_owner(&self.config.tenancy, caller, caller_node.as_ref());

        // Enforce explicit tenancy write gate for human viewers/guests.
        if let Some(ref tenancy) = self.config.tenancy {
            if !is_owner && is_human {
                let role_a = tenancy.role_for(caller);
                let role_b = tenancy.role_for(bare_caller);
                let role = if role_a >= role_b { role_a } else { role_b };
                if matches!(role, PrincipalRole::Guest) {
                    return Err(rbac_deny(&format!(
                        "caller '{caller}' ({role:?}) is not permitted to write to store"
                    )));
                }
            }
        }

        protected_roots::validate_batch(
            protected_roots::ApprovalCaller {
                tenancy: &self.config.tenancy,
                caller,
                bare_caller,
                is_human,
                is_owner,
                caller_node: caller_node.as_ref(),
            },
            ops,
            state,
        )
        .await?;

        check_rbac_batch_ownership_async(
            &self.config.tenancy, caller, false, is_owner, ops, meta, state,
        )
        .await
        .map_err(|e| rbac_deny(&e))?;

        if is_owner {
            return check_rbac_owner_scoped_tables_async(
                &self.config.tenancy,
                &self.config.elevation_approval_policy,
                caller,
                ops,
                state,
            )
            .await
            .map_err(|e| rbac_deny(&e));
        }

        // Resolve active elevation grants (`node:elev:<id>` when `meta["elevation_id"]` is passed,
        // or active rows in `"elevations"` table) against trusted `now_ms`.
        let mut active_elevs: Vec<serde_json::Value> = Vec::new();
        if let Some(sf) = state.as_ref() {
            if let Some(raw_id) = meta
                .get("elevation_id")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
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
                    .filter(|n| elev_node_active_for(n, caller, bare_caller, now_ms, false))
                {
                    active_elevs.push(node);
                } else {
                    let clean_id = raw_id
                        .strip_prefix("node:elev:")
                        .or_else(|| raw_id.strip_prefix("elev:"))
                        .unwrap_or(raw_id);
                    if let Ok(Some(serde_json::Value::Array(rows))) =
                        sf("table:elevations".into()).await
                    {
                        for row in rows {
                            if row.get("id").and_then(serde_json::Value::as_str) == Some(clean_id)
                                && elev_node_active_for(&row, caller, bare_caller, now_ms, true)
                            {
                                active_elevs.push(row);
                            }
                        }
                    }
                }
            } else if let Ok(Some(serde_json::Value::Array(rows))) =
                sf("table:elevations".into()).await
            {
                for row in rows {
                    if elev_node_active_for(&row, caller, bare_caller, now_ms, true) {
                        active_elevs.push(row);
                    }
                }
            }
        }

        let ctx = CommitOpCtx {
            caller,
            bare_caller,
            is_human,
            now_ms,
            caller_node: caller_node.as_ref(),
            meta,
            ops,
            active_elevs: &active_elevs,
            state,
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
        op: &impromptu_store::CommitOp,
    ) -> Result<(), String> {
        use impromptu_store::CommitOp;
        let CommitOpCtx {
            caller,
            bare_caller: _,
            is_human,
            now_ms: _,
            caller_node: _,
            meta,
            ops: _,
            active_elevs,
            state,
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
                self.check_target_id_and_tags(NodeTargetCheck {
                    caller,
                    is_human,
                    id: id_str,
                    tags,
                    body: Some(body),
                    active_elevs,
                    is_existing: false,
                })?;
                let mut existing_channel: Option<String> = None;
                let existing = fetch_existing_node(state, id_str).await.filter(|n| {
                    n.get("deleted").and_then(serde_json::Value::as_bool) != Some(true)
                });
                let existing_tags = existing.as_ref().map(json_node_tags).unwrap_or_default();
                if !roster_elev
                    && (is_agent_node_target(id_str, tags)
                        || existing
                            .as_ref()
                            .is_some_and(|_| is_agent_node_target(id_str, &existing_tags)))
                {
                    if is_self_owned_agent_human(&self.config.tenancy, caller, id_str) {
                        check_self_owned_agent_tags(
                            &self.config.tenancy, caller, id_str, tags, &existing_tags,
                        )
                        .map_err(|e| rbac_deny(&e))?;
                    } else {
                        check_agent_node_put(
                            caller, id_str, tags, body, existing.as_ref(), &existing_tags,
                            host_delegated,
                        )?;
                    }
                }
                if let Some(ref existing) = existing {
                    self.check_target_id_and_tags(NodeTargetCheck {
                        caller,
                        is_human,
                        id: id_str,
                        tags: &existing_tags,
                        body: existing.get("body"),
                        active_elevs,
                        is_existing: true,
                    })?;
                    if self.config.enforce_channel_acls {
                        existing_channel = extract_op_channel(
                            &existing_tags,
                            existing.get("body").unwrap_or(&serde_json::Value::Null),
                        );
                    }
                }
                if self.config.enforce_channel_acls {
                    if let Some(ref old_ch) = existing_channel {
                        self.check_channel_acl_node(caller, old_ch, active_elevs, state)
                            .await?;
                    }
                    if let Some(ch) = extract_op_channel(tags, body) {
                        if existing_channel.as_deref() != Some(ch.as_str()) {
                            self.check_channel_acl_node(caller, &ch, active_elevs, state)
                                .await?;
                        }
                    }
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
                let existing = fetch_existing_node(state, id_str).await.filter(|n| {
                    n.get("deleted").and_then(serde_json::Value::as_bool) != Some(true)
                });
                let existing_tags = existing.as_ref().map(json_node_tags).unwrap_or_default();
                let mut merged_body = existing
                    .as_ref()
                    .and_then(|n| n.get("body"))
                    .filter(|v| v.is_object())
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}));
                impromptu_store::apply_json_merge_patch(&mut merged_body, patch)?;
                self.check_target_id_and_tags(NodeTargetCheck {
                    caller,
                    is_human,
                    id: id_str,
                    tags: &existing_tags,
                    body: Some(&merged_body),
                    active_elevs,
                    is_existing: existing.is_some(),
                })?;
                if !roster_elev
                    && !is_self_owned_agent_human(&self.config.tenancy, caller, id_str)
                    && is_agent_node_target(id_str, &existing_tags)
                {
                    check_agent_node_put(
                        caller,
                        id_str,
                        &existing_tags,
                        &merged_body,
                        existing.as_ref(),
                        &existing_tags,
                        host_delegated,
                    )?;
                }
                let mut existing_channel: Option<String> = None;
                if let Some(ref existing) = existing {
                    self.check_target_id_and_tags(NodeTargetCheck {
                        caller,
                        is_human,
                        id: id_str,
                        tags: &existing_tags,
                        body: existing.get("body"),
                        active_elevs,
                        is_existing: true,
                    })?;
                    if self.config.enforce_channel_acls {
                        existing_channel = extract_op_channel(
                            &existing_tags,
                            existing.get("body").unwrap_or(&serde_json::Value::Null),
                        );
                    }
                }
                if self.config.enforce_channel_acls {
                    if let Some(ref old_ch) = existing_channel {
                        self.check_channel_acl_node(caller, old_ch, active_elevs, state)
                            .await?;
                    }
                    if let Some(ch) = extract_op_channel(&existing_tags, &merged_body) {
                        if existing_channel.as_deref() != Some(ch.as_str()) {
                            self.check_channel_acl_node(caller, &ch, active_elevs, state)
                                .await?;
                        }
                    }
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
                self.check_target_id_and_tags(NodeTargetCheck {
                    caller,
                    is_human,
                    id: id_str,
                    tags: &[],
                    body: None,
                    active_elevs,
                    is_existing: true,
                })?;
                let existing = fetch_existing_node(state, id_str).await;
                let existing_tags = existing.as_ref().map(json_node_tags).unwrap_or_default();
                if (is_agent_node_target(id_str, &[])
                    || existing
                        .as_ref()
                        .is_some_and(|_| is_agent_node_target(id_str, &existing_tags)))
                    && !roster_elev
                {
                    if is_self_owned_agent_human(&self.config.tenancy, caller, id_str) {
                        check_self_owned_agent_delete(caller, id_str, &existing_tags)
                            .map_err(|e| rbac_deny(&e))?;
                    } else {
                        return Err(rbac_deny(&format!(
                            "caller '{caller}' cannot delete agent node '{id_str}' without Owner directive or roster_admin elevation"
                        )));
                    }
                }
                if let Some(node) = existing {
                    self.check_target_id_and_tags(NodeTargetCheck {
                        caller,
                        is_human,
                        id: id_str,
                        tags: &existing_tags,
                        body: node.get("body"),
                        active_elevs,
                        is_existing: true,
                    })?;
                    if self.config.enforce_channel_acls {
                        if let Some(ch) = extract_op_channel(
                            &existing_tags,
                            node.get("body").unwrap_or(&serde_json::Value::Null),
                        ) {
                            self.check_channel_acl_node(caller, &ch, active_elevs, state)
                                .await?;
                        }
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
                self.check_target_id_and_tags(NodeTargetCheck {
                    caller,
                    is_human,
                    id: id_str,
                    tags,
                    body: None,
                    active_elevs,
                    is_existing: true,
                })?;
                let existing = fetch_existing_node(state, id_str).await;
                let existing_tags = existing.as_ref().map(json_node_tags).unwrap_or_default();
                if (is_agent_node_target(id_str, tags)
                    || existing
                        .as_ref()
                        .is_some_and(|_| is_agent_node_target(id_str, &existing_tags)))
                    && !roster_elev
                {
                    if is_self_owned_agent_human(&self.config.tenancy, caller, id_str) {
                        let (next, prev) = if matches!(op, CommitOp::AddTags { .. }) {
                            (tags.as_slice(), &[][..])
                        } else {
                            (&[][..], tags.as_slice())
                        };
                        check_self_owned_agent_tags(&self.config.tenancy, caller, id_str, next, prev)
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
                if let Some(node) = existing {
                    self.check_target_id_and_tags(NodeTargetCheck {
                        caller,
                        is_human,
                        id: id_str,
                        tags: &existing_tags,
                        body: node.get("body"),
                        active_elevs,
                        is_existing: true,
                    })?;
                    if self.config.enforce_channel_acls {
                        if let Some(ch) = extract_op_channel(
                            &existing_tags,
                            node.get("body").unwrap_or(&serde_json::Value::Null),
                        ) {
                            self.check_channel_acl_node(caller, &ch, active_elevs, state)
                                .await?;
                        }
                    }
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
                            tenancy: &self.config.tenancy,
                            caller,
                            is_owner: false,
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
                    "channel_acls" => {
                        if elevs_grant_group(active_elevs, "channels_admin", None) {
                            Ok(())
                        } else {
                            Err(rbac_deny(&format!(
                                "caller '{caller}' cannot modify channel_acls without channels_admin elevation"
                            )))
                        }
                    }
                    "elevations" => {
                        check_elevation_table_put(&self.config, ctx, pk, values).await
                    }
                    "policy_audit" => Err(rbac_deny(&format!(
                        "caller '{caller}' cannot modify policy_audit table (system-only)"
                    ))),
                    _ => Ok(()),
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
                    "channel_acls" => {
                        if elevs_grant_group(active_elevs, "channels_admin", None) {
                            Ok(())
                        } else {
                            Err(rbac_deny(&format!(
                                "caller '{caller}' cannot modify channel_acls without channels_admin elevation"
                            )))
                        }
                    }
                    _ => Ok(()),
                }
            }
            CommitOp::PutEdge { .. } | CommitOp::DeleteEdge { .. } => Ok(()),
        }
    }

    fn check_target_id_and_tags(&self, chk: NodeTargetCheck<'_>) -> Result<(), String> {
        let NodeTargetCheck {
            caller,
            is_human,
            id,
            tags,
            body,
            active_elevs,
            is_existing,
        } = chk;
        let norm_tags: Vec<String> = tags
            .iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .collect();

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
        //    except `policy:swarm.task_dispatch.pause` (strictly `kind:policy` tag only) which
        //    Store `Admin` humans may also update.
        let is_dispatch_pause_policy = id == "policy:swarm.task_dispatch.pause"
            && norm_tags.iter().all(|t| t == "kind:policy");
        let is_human_admin = is_human
            && self.config.tenancy.as_ref().is_some_and(|t| {
                let bare = caller.strip_prefix("human:").unwrap_or(caller);
                t.role_for(caller) >= PrincipalRole::Admin
                    || t.role_for(bare) >= PrincipalRole::Admin
            });
        let is_policy_node = id.starts_with("policy:")
            || id.starts_with("rbac:")
            || norm_tags.iter().any(|t| {
                matches!(
                    t.as_str(),
                    "kind:policy" | "kind:rbac_policy" | "kind:plugin_policy"
                )
            });
        if is_policy_node && !(is_dispatch_pause_policy && is_human_admin) {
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
        if is_channel_acl && !elevs_grant_group(active_elevs, "channels_admin", None) {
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

    async fn check_channel_acl_node(
        &self,
        caller: &str,
        channel: &str,
        active_elevs: &[serde_json::Value],
        state: &Option<impromptu_core::StateFn>,
    ) -> Result<(), String> {
        let Some(ref sf) = state else {
            return Ok(());
        };
        let Ok(Some(node)) = sf(format!("node:channel_acl:{channel}")).await else {
            return Ok(());
        };
        let body = node.get("body").unwrap_or(&node);
        let bare = caller
            .strip_prefix("human:")
            .or_else(|| caller.strip_prefix("agent:"))
            .unwrap_or(caller);
        let list_has = |field: &str| -> bool {
            body.get(field)
                .and_then(serde_json::Value::as_array)
                .is_some_and(|arr| {
                    arr.iter().any(|v| {
                        v.as_str()
                            .map(str::trim)
                            .is_some_and(|s| s == "*" || s == caller || s == bare)
                    })
                })
        };
        if list_has("deny_principals") {
            return Err(rbac_deny(&format!(
                "channel ACL for '{channel}' explicitly denies '{caller}'"
            )));
        }
        let owner_only = body
            .get("owner_only_write")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if owner_only {
            return Err(rbac_deny(&format!(
                "channel '{channel}' is owner-only write (denied '{caller}')"
            )));
        }
        if list_has("write_principals") {
            return Ok(());
        }
        if elevs_grant_group(active_elevs, "channels_admin", Some(channel)) {
            return Ok(());
        }
        Err(rbac_deny(&format!(
            "channel ACL for '{channel}' denies write to '{caller}'"
        )))
    }
}

struct NodeTargetCheck<'a> {
    caller: &'a str,
    is_human: bool,
    id: &'a str,
    tags: &'a [String],
    body: Option<&'a serde_json::Value>,
    active_elevs: &'a [serde_json::Value],
    is_existing: bool,
}

fn is_model_selection_state_node(id: &str) -> bool {
    let Some((actor, key)) = impromptu_store::parse_actor_state_node_id(id.trim()) else {
        return false;
    };
    if !actor.starts_with("agent:") {
        return false;
    }
    key == "model_hint"
        || key == "models.active"
        || key == "models.branch"
        || key.starts_with("models.virtual.")
}

async fn state_has_live_message(sf: &impromptu_core::StateFn, msg_id: &str) -> bool {
    let clean = msg_id.trim();
    if clean.is_empty() {
        return false;
    }
    sf(format!("node:{clean}"))
        .await
        .ok()
        .flatten()
        .is_some_and(|n| {
            n.get("deleted").and_then(serde_json::Value::as_bool) != Some(true)
                && json_node_has_any_tag(&n, &["message"])
        })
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
    let mut node = sf(format!("node:human:{bare}")).await.ok().flatten();
    if node.is_none() && !p.starts_with("human:") {
        node = sf(format!("node:{bare}")).await.ok().flatten();
    }
    eval_human_owner(tenancy, p, node.as_ref())
}

fn batch_consumes_one_shot_row(ops: &[impromptu_store::CommitOp], target_id: &str) -> bool {
    let want = target_id.trim();
    !want.is_empty()
        && ops.iter().any(|op| match op {
            impromptu_store::CommitOp::TablePut { table, pk, values, .. }
                if table.trim().eq_ignore_ascii_case("elevations") =>
            {
                matches!(pk, impromptu_store::SqlVal::Text(s) if s.trim() == want)
                    && sql_text(values, "status") == Some("dropped")
                    && sql_int(values, "consumed_at").is_some()
                    && sql_text(values, "target_host").is_some_and(|s| !s.is_empty())
                    && sql_text(values, "one_shot_action").is_some_and(|s| !s.is_empty())
            }
            _ => false,
        })
}

async fn check_lead_active_elevation_insert(
    rbac_cfg: &RbacConfig,
    ctx: &CommitOpCtx<'_>,
    sf: &impromptu_core::StateFn,
    pk_str: &str,
    principal: &str,
    values: &BTreeMap<String, impromptu_store::SqlVal>,
) -> Result<(), String> {
    use crate::elevations::{
        canonicalize_agent_principal, normalize_role_name, ELEVATIONS_POLICY_NODE_ID,
        MAX_ELEVATION_TTL_MS, MAX_ONE_SHOT_ELEVATION_TTL_MS,
    };
    let caller = ctx.caller;
    let raw_policy = sf(format!("node:{ELEVATIONS_POLICY_NODE_ID}"))
        .await
        .ok()
        .flatten()
        .filter(|n| n.get("deleted").and_then(serde_json::Value::as_bool) != Some(true));
    if let Some(ref pnode) = raw_policy {
        let powner = pnode
            .get("owner")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if !state_is_human_owner(&rbac_cfg.tenancy, powner, sf).await {
            return Err(rbac_deny(&format!(
                "caller '{caller}' rejected: '{ELEVATIONS_POLICY_NODE_ID}' owned by non-owner '{powner}'"
            )));
        }
    }
    let policy_body = raw_policy.as_ref().and_then(|n| n.get("body"));
    let lead_role_tags: Vec<String> = match policy_body.and_then(|b| b.get("lead_roles")) {
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .filter_map(serde_json::Value::as_str)
            .filter_map(|r| normalize_role_name(r).ok())
            .map(|r| format!("role:{r}"))
            .collect(),
        Some(_) => {
            return Err(rbac_deny(&format!(
                "caller '{caller}' rejected: malformed lead_roles in '{ELEVATIONS_POLICY_NODE_ID}'"
            )));
        }
        None => rbac_cfg
            .elevation_lead_roles
            .iter()
            .filter_map(|r| normalize_role_name(r).ok())
            .map(|r| format!("role:{r}"))
            .collect(),
    };
    let lead_refs: Vec<&str> = lead_role_tags.iter().map(String::as_str).collect();
    let is_lead = caller.starts_with("agent:")
        && !lead_refs.is_empty()
        && ctx.caller_node.is_some_and(|n| {
            n.get("deleted").and_then(serde_json::Value::as_bool) != Some(true)
                && json_node_has_any_tag(n, &lead_refs)
                && !json_node_has_any_tag(n, REVOKED_PRINCIPAL_TAGS)
        });
    if !is_lead {
        return Err(rbac_deny(&format!(
            "caller '{caller}' can only insert 'pending' elevations, got 'active'"
        )));
    }
    let initiator = sql_text(values, "initiating_principal").unwrap_or("");
    if !state_is_human_owner(&rbac_cfg.tenancy, initiator, sf).await {
        return Err(rbac_deny(&format!(
            "caller '{caller}' active elevation '{pk_str}' requires human owner initiating_principal, got '{initiator}'"
        )));
    }
    for forbidden in ["dropped_by", "drop_reason", "dropped_at", "consumed_at"] {
        if values.get(forbidden).is_some_and(|v| !v.is_null()) {
            return Err(rbac_deny(&format!(
                "caller '{caller}' cannot set '{forbidden}' on active elevation '{pk_str}'"
            )));
        }
    }
    if sql_text(values, "requested_by") != Some(caller)
        || sql_text(values, "approved_by") != Some(caller)
    {
        return Err(rbac_deny(&format!(
            "caller '{caller}' must record itself as requested_by and approved_by on '{pk_str}'"
        )));
    }
    let (Some(ttl_ms), Some(approved_at), Some(expires_at)) = (
        sql_int(values, "ttl_ms"),
        sql_int(values, "approved_at"),
        sql_int(values, "expires_at"),
    ) else {
        return Err(rbac_deny(&format!(
            "caller '{caller}' active elevation '{pk_str}' missing ttl_ms/approved_at/expires_at"
        )));
    };
    let has_target_host = values.get("target_host").is_some_and(|v| !v.is_null());
    let has_one_shot_action = values.get("one_shot_action").is_some_and(|v| !v.is_null());
    let target_host = sql_text(values, "target_host");
    let one_shot_action = sql_text(values, "one_shot_action");
    let is_one_shot = has_target_host || has_one_shot_action;
    let max_ttl = if is_one_shot {
        MAX_ONE_SHOT_ELEVATION_TTL_MS
    } else {
        MAX_ELEVATION_TTL_MS
    };
    if ttl_ms <= 0
        || ttl_ms > max_ttl
        || approved_at.checked_add(ttl_ms) != Some(expires_at)
        || approved_at > ctx.now_ms
        || expires_at > ctx.now_ms.saturating_add(max_ttl)
    {
        return Err(rbac_deny(&format!(
            "caller '{caller}' active elevation '{pk_str}' has invalid TTL window"
        )));
    }

    if is_one_shot {
        let (Some(host), Some(action)) = (target_host, one_shot_action) else {
            return Err(rbac_deny(&format!(
                "caller '{caller}' one-shot elevation '{pk_str}' requires target_host and one_shot_action"
            )));
        };
        let valid_target = principal.starts_with("agent:")
            && canonicalize_agent_principal("principal", principal)
                .is_ok_and(|c| c == principal && c != caller);
        if host.is_empty()
            || action.is_empty()
            || host.contains('*')
            || action.contains('*')
            || !valid_target
        {
            return Err(rbac_deny(&format!(
                "caller '{caller}' invalid one-shot target/host/action on '{pk_str}'"
            )));
        }
        if let Some(tnode) = sf(format!("node:{principal}"))
            .await
            .ok()
            .flatten()
            .filter(|n| n.get("deleted").and_then(serde_json::Value::as_bool) != Some(true))
        {
            if json_node_has_any_tag(&tnode, REVOKED_PRINCIPAL_TAGS) {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cannot delegate one-shot elevation to suspended/revoked '{principal}'"
                )));
            }
        }
        let expected_scopes = serde_json::json!([action]);
        let actual_scopes = values.get("scopes").map(sql_val_to_json);
        if actual_scopes.as_ref() != Some(&expected_scopes) {
            return Err(rbac_deny(&format!(
                "caller '{caller}' one-shot elevation '{pk_str}' scopes must equal ['{action}']"
            )));
        }
        if values
            .get("request_message_id")
            .is_some_and(|v| !v.is_null())
        {
            let Some(msg_id) = sql_text(values, "request_message_id").filter(|s| !s.is_empty())
            else {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' one-shot request_message_id on '{pk_str}' must be non-empty text"
                )));
            };
            if !state_has_live_message(sf, msg_id).await {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cited request_message_id '{msg_id}' is not an active message"
                )));
            }
        }
        return Ok(());
    }

    if principal != caller && principal != ctx.bare_caller {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot self-serve elevation for principal '{principal}'"
        )));
    }
    let valid_scopes = values
        .get("scopes")
        .map(sql_val_to_json)
        .as_ref()
        .and_then(serde_json::Value::as_array)
        .is_some_and(|arr| {
            arr.iter().all(|v| {
                v.as_str()
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty() && !s.contains('*'))
            })
        });
    if !valid_scopes {
        return Err(rbac_deny(&format!(
            "caller '{caller}' self-serve elevation '{pk_str}' carries invalid or wildcard scopes"
        )));
    }
    let Some(msg_id) = sql_text(values, "request_message_id").filter(|s| !s.is_empty()) else {
        return Err(rbac_deny(&format!(
            "caller '{caller}' self-serve elevation '{pk_str}' requires request_message_id"
        )));
    };
    if !state_has_live_message(sf, msg_id).await {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cited request_message_id '{msg_id}' is not an active message"
        )));
    }
    let group_key = sql_text(values, "power_group").unwrap_or("");
    let allowed = match policy_body.and_then(|b| b.get("self_serve_groups")) {
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .filter_map(serde_json::Value::as_str)
            .filter_map(|g| PowerGroup::parse_key(g).ok())
            .any(|pg| pg.as_key() == group_key),
        Some(_) => false,
        None => rbac_cfg
            .elevation_self_serve_groups
            .iter()
            .filter_map(|g| PowerGroup::parse_key(g).ok())
            .any(|pg| pg.as_key() == group_key),
    };
    if !allowed {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot self-serve non-allowlisted group '{group_key}'"
        )));
    }
    Ok(())
}

async fn check_elevation_table_put(
    rbac_cfg: &RbacConfig,
    ctx: &CommitOpCtx<'_>,
    pk: &impromptu_store::SqlVal,
    values: &BTreeMap<String, impromptu_store::SqlVal>,
) -> Result<(), String> {
    let caller = ctx.caller;
    let bare_caller = ctx.bare_caller;
    let Some(sf) = ctx.state.as_ref() else {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot modify elevations table without state verification"
        )));
    };
    let pk_str = match pk {
        impromptu_store::SqlVal::Text(s) => s.trim(),
        _ => "",
    };
    let row_id = sql_text(values, "id").unwrap_or("");
    if pk_str.is_empty() || row_id != pk_str {
        return Err(rbac_deny(&format!(
            "caller '{caller}' elevation row id '{row_id}' must match primary key '{pk_str}'"
        )));
    }
    let principal = sql_text(values, "principal").unwrap_or("");
    let next_status = sql_text(values, "status").unwrap_or("");
    let existing = crate::elevations::fetch_table_row_state_strict(
        ctx.state,
        crate::elevations::ELEVATIONS_TABLE,
        pk_str,
    )
    .await
    .map_err(|e| rbac_deny(&format!("caller '{caller}' {e}")))?;
    match existing {
        None => {
            if next_status == "active" {
                return check_lead_active_elevation_insert(
                    rbac_cfg, ctx, sf, pk_str, principal, values,
                )
                .await;
            }
            if principal != caller && principal != bare_caller {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cannot modify elevation for principal '{principal}'"
                )));
            }
            if next_status != "pending" {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' can only insert 'pending' elevations, got '{next_status}'"
                )));
            }
            for forbidden in [
                "approved_by",
                "approved_at",
                "expires_at",
                "dropped_by",
                "drop_reason",
                "dropped_at",
                "consumed_at",
                "target_host",
                "one_shot_action",
            ] {
                if values.get(forbidden).is_some_and(|v| !v.is_null()) {
                    return Err(rbac_deny(&format!(
                        "caller '{caller}' cannot set '{forbidden}' on pending elevation '{pk_str}'"
                    )));
                }
            }
            Ok(())
        }
        Some(prev) => {
            if next_status == "active"
                && prev.get("status").and_then(serde_json::Value::as_str).map(str::trim)
                    == Some("pending")
                && ctx.is_human
            {
                return check_admin_elevation_approval_async(&AdminElevationApprovalCtx {
                    tenancy: &rbac_cfg.tenancy,
                    fallback: &rbac_cfg.elevation_approval_policy,
                    caller,
                    pk_str,
                    prev: &prev,
                    values,
                    ops: ctx.ops,
                    state: ctx.state,
                    now_ms: ctx.now_ms,
                })
                .await
                .map_err(|e| rbac_deny(&e));
            }
            use crate::elevations::same_agent_principal;
            let prev_principal = prev
                .get("principal")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let prev_is_one_shot = prev
                .get("target_host")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
                && prev
                    .get("one_shot_action")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty());
            let prev_consumed = prev.get("consumed_at").unwrap_or(&serde_json::Value::Null);
            let prev_req_by = prev
                .get("requested_by")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let prev_app_by = prev
                .get("approved_by")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let is_holder = prev_principal == caller
                || prev_principal == bare_caller
                || (prev_is_one_shot && same_agent_principal(prev_principal, caller));
            let is_one_shot_issuer = prev_is_one_shot
                && prev_consumed.is_null()
                && same_agent_principal(prev_req_by, caller)
                && same_agent_principal(prev_app_by, caller);
            if !is_holder && !is_one_shot_issuer {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cannot drop elevation '{pk_str}' belonging to '{prev_principal}'"
                )));
            }
            if principal != prev_principal {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cannot alter immutable field 'principal' while dropping elevation '{pk_str}'"
                )));
            }
            let prev_status = prev
                .get("status")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if next_status != "dropped" || !matches!(prev_status, "pending" | "active") {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' cannot transition elevation '{pk_str}' from '{prev_status}' to '{next_status}'"
                )));
            }
            for immutable in [
                "id",
                "principal",
                "initiating_principal",
                "power_group",
                "scopes",
                "ttl_ms",
                "reason",
                "request_message_id",
                "target_host",
                "one_shot_action",
                "requested_by",
                "created_at",
                "approved_by",
                "approved_at",
                "expires_at",
            ] {
                let prev_val = prev.get(immutable).unwrap_or(&serde_json::Value::Null);
                let next_val = values
                    .get(immutable)
                    .map(sql_val_to_json)
                    .unwrap_or(serde_json::Value::Null);
                if &next_val != prev_val {
                    return Err(rbac_deny(&format!(
                        "caller '{caller}' cannot alter immutable field '{immutable}' while dropping elevation '{pk_str}'"
                    )));
                }
            }
            let next_consumed = values
                .get("consumed_at")
                .map(sql_val_to_json)
                .unwrap_or(serde_json::Value::Null);
            if &next_consumed != prev_consumed {
                let valid_one_shot_consume = is_holder
                    && prev_status == "active"
                    && prev_consumed.is_null()
                    && prev_is_one_shot
                    && next_consumed.as_i64().is_some_and(|ts| {
                        prev.get("expires_at")
                            .and_then(serde_json::Value::as_i64)
                            .is_some_and(|exp| ts < exp)
                    });
                if !valid_one_shot_consume {
                    return Err(rbac_deny(&format!(
                        "caller '{caller}' cannot alter immutable field 'consumed_at' while dropping elevation '{pk_str}'"
                    )));
                }
            }
            let dropped_by = sql_text(values, "dropped_by").unwrap_or("");
            if (dropped_by != caller && dropped_by != bare_caller)
                || sql_int(values, "dropped_at").is_none()
            {
                return Err(rbac_deny(&format!(
                    "caller '{caller}' must record dropped_by/dropped_at when dropping '{pk_str}'"
                )));
            }
            Ok(())
        }
    }
}

fn rbac_deny(msg: &str) -> String {
    format!(
        "{}rbac: {msg}",
        impromptu_store::PERMISSION_DENIED_PREFIX
    )
}

pub fn is_agent_node_target(id: &str, tags: &[String]) -> bool {
    id.trim().starts_with("agent:")
        || tags.iter().any(|t| {
            matches!(t.trim().to_ascii_lowercase().as_str(), "agent" | "kind:agent")
        })
}

fn has_host_delegated_tags(meta: &serde_json::Value) -> bool {
    let Some(arr) = meta.get("delegated_tags").and_then(serde_json::Value::as_array) else {
        return false;
    };
    if arr.is_empty() {
        return false;
    }
    !arr.iter().filter_map(serde_json::Value::as_str).any(|t| {
        let clean = t.trim().to_ascii_lowercase();
        matches!(clean.as_str(), "role:owner" | "role:admin" | "role:editor")
    })
}

fn protected_agent_tags(tags: &[String]) -> BTreeSet<String> {
    tags.iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| {
            t == "agent"
                || t == "actor"
                || t.starts_with("model:")
                || t.starts_with("role:")
                || t.starts_with("kind:")
        })
        .collect()
}

fn json_obj_or_empty(v: Option<&serde_json::Value>) -> serde_json::Value {
    match v {
        None | Some(serde_json::Value::Null) => serde_json::json!({}),
        Some(other) => other.clone(),
    }
}

fn json_arr_or_empty(v: Option<&serde_json::Value>) -> serde_json::Value {
    match v {
        None | Some(serde_json::Value::Null) => serde_json::json!([]),
        Some(other) => other.clone(),
    }
}

fn meta_model_value(body: &serde_json::Value) -> Option<&serde_json::Value> {
    body.get("meta")
        .and_then(|m| m.get("model"))
        .filter(|v| !v.is_null())
}

fn check_agent_node_put(
    caller: &str,
    id: &str,
    tags: &[String],
    body: &serde_json::Value,
    existing: Option<&serde_json::Value>,
    existing_tags: &[String],
    host_delegated: bool,
) -> Result<(), String> {
    if id.is_empty() || id != caller {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot create or modify agent node '{id}' without Owner directive or roster_admin elevation"
        )));
    }
    let Some(ex) = existing else {
        if host_delegated {
            return Ok(());
        }
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot self-create agent node '{id}' without Owner directive or roster_admin elevation"
        )));
    };
    if host_delegated {
        return Ok(());
    }
    let ex_body = ex.get("body").unwrap_or(&serde_json::Value::Null);
    if json_obj_or_empty(ex_body.get("spec")) != json_obj_or_empty(body.get("spec")) {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot mutate agent spec/model on '{id}' without Owner directive or roster_admin elevation"
        )));
    }
    if meta_model_value(ex_body) != meta_model_value(body) {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot mutate meta.model on '{id}' without Owner directive or roster_admin elevation"
        )));
    }
    if json_arr_or_empty(ex_body.get("endpoints")) != json_arr_or_empty(body.get("endpoints")) {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot mutate endpoints on '{id}' without Owner directive or roster_admin elevation"
        )));
    }
    if protected_agent_tags(tags) != protected_agent_tags(existing_tags) {
        return Err(rbac_deny(&format!(
            "caller '{caller}' cannot mutate protected role/model tags on '{id}' without Owner directive or roster_admin elevation"
        )));
    }
    Ok(())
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
                v.as_str()
                    .is_some_and(|t| wanted.iter().any(|w| t.eq_ignore_ascii_case(w)))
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
            return Ok(());
        }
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
                        let ops: Vec<impromptu_store::CommitOp> = serde_json::from_value(
                            inp.event
                                .payload
                                .get("ops")
                                .cloned()
                                .unwrap_or_else(|| serde_json::json!([])),
                        )
                        .map_err(|e| format!("invalid commit ops: {e}"))?;
                        policy
                            .validate_commit(caller, &ops, &inp.event.meta, &state)
                            .await?;
                        Ok(impromptu_core::Output::default())
                    }
                },
            )
            .with_priority(RBAC_PRIORITY),
            "Enforce Store-scope multi-tenant RBAC, owner-only principal/policy/elevation gates, and channel ACLs",
            &[],
            &[RBAC_STATE_HUMAN_GLOB, RBAC_STATE_AGENT_GLOB, RBAC_STATE_ELEV_GLOB],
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
/// external store RPC daemons with zero domain coupling inside `plugins/store/`.
pub fn build_rbac_oop_plugin() -> impromptu_turn::plugin::PluginBuilder {
    use impromptu_core::plugin::{
        CallbackDecl,
        CallbackMode,
        ConfigReloadParams,
        ConfigReloadResult,
        EventParams,
        HelloParams,
        PluginPeerSlot,
        StateView,
    };
    use impromptu_turn::plugin::{EventHandleResult, PluginBuilder};
    use impromptu_core::rpc::{RpcError, RpcErrorCode};
    use std::sync::{Arc, RwLock};

    let cbs = vec![CallbackDecl {
        pattern: impromptu_store::EVENT_STORE_COMMIT_BEFORE.to_string(),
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
                if params.kind != impromptu_store::EVENT_STORE_COMMIT_BEFORE {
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
                let ops: Vec<impromptu_store::CommitOp> = serde_json::from_value(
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
                policy
                    .validate_commit(caller, &ops, meta, &Some(sf))
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
                Ok(EventHandleResult::default())
            }
        })
}
