//! Cached, `split_store_sqlite`-bridgeable [`ReadAuthorizer`] backed by [`RbacConfig`],
//! `store:meta`, `store_members`, `table:channel_acls` (with legacy `node:channel_acl:*`
//! fallback), and `node:{human,agent}:*` revocation/role state.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, RwLock};

use crate::plugin_bridge::{row_to_json, RowFormat};
use impromptu_core::state::{
    canonical_caller_principal, evaluate_scope_chain, is_agent_principal, is_human_principal,
    is_multi_user_meta_body, node_visibility_markers, owned_agent_namespace_owner,
    parse_actor_state_node_id, validate_id, Node, PolicyRole, ReadAuthContext, ReadAuthorizer,
    ScopeOpKind, ScopeSubject, SqlVal, StoreEvent, StoreRead, StoreReadFn, StoreReadResult,
    TableQuery, DEFAULT_HUMAN_PRINCIPAL, EDGE_KIND_OWNED_BY, MAX_SCOPE_INHERITANCE_HOPS,
    STORE_META_NODE_ID,
};
use serde_json::Value;

use crate::blobs::{blob_node_id, validate_blob_id, BLOB_NODE_PREFIX, BLOB_REF_TAG};
use crate::elevations::{
    same_human_or_exact_principal, tenancy_has_human_admin, tenancy_has_human_member_or_above,
    tenancy_has_human_owner, REVOKED_PRINCIPAL_TAGS,
};
use crate::inbox::{InboxItemKind, INBOX_KIND_TOOL_ACCESS_REQUEST};
use crate::policy::auto_mode::AUTO_MODE_AUDIT_TABLE;

use super::commit_checks::{
    extend_body_channel_lists, extract_all_channels, has_owner_only_visibility,
    is_acl_auth_table_name, is_missing_table_err, is_policy_kind_tag, is_policy_node_target,
    to_policy_role, ParsedChannelAcl,
};
use super::inbox_guard::has_inbox_tag;
use super::members::{
    is_member_suspended_or_revoked, tenancy_from_members, StoreMember, StoreMemberRole,
    StoreMemberStatus, MAX_MEMBERS_SCAN, STORE_MEMBERS_TABLE,
};
use super::{json_node_tags, PrincipalRole, Rbac, RbacConfig, TenancyMode, CHANNEL_ACLS_TABLE};

/// Stable diagnostic identifier returned by [`RbacReadAuthorizer::name`].
pub const RBAC_READ_AUTHORIZER_NAME: &str = "rbac";

const MAX_CACHE_ENTRIES: usize = 4_096;

#[derive(Debug, Clone)]
struct CachedMembers {
    rows: Vec<StoreMember>,
    tenancy: Option<TenancyMode>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CachedPrincipalNode {
    revoked: bool,
    is_owner_tag: bool,
    is_admin_tag: bool,
}

impl CachedPrincipalNode {
    fn from_tags<'a>(tags: impl IntoIterator<Item = &'a str>) -> Self {
        let mut out = Self::default();
        for raw in tags {
            let t = raw.trim();
            if t.eq_ignore_ascii_case("role:owner") {
                out.is_owner_tag = true;
            } else if t.eq_ignore_ascii_case("role:admin") {
                out.is_admin_tag = true;
            } else if REVOKED_PRINCIPAL_TAGS
                .iter()
                .any(|rev| t.eq_ignore_ascii_case(rev))
            {
                out.revoked = true;
            }
        }
        out
    }
}

fn is_auth_relevant_tag(raw: &str) -> bool {
    let t = raw.trim();
    t.eq_ignore_ascii_case("role:owner")
        || t.eq_ignore_ascii_case("role:admin")
        || REVOKED_PRINCIPAL_TAGS
            .iter()
            .any(|rev| t.eq_ignore_ascii_case(rev))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ObservedPrincipal {
    version: u64,
    /// `None` after `node.deleted` or a malformed/conflicting event so the next event fails closed.
    auth: Option<CachedPrincipalNode>,
    /// Monotonic version watermark of the latest event that invalidated (or seeded) this entry.
    /// Any event with `version <= last_change_version` fails closed and returns `true`, keeping
    /// duplicate deliveries of an invalidating event idempotent and rejecting stale replays.
    last_change_version: u64,
    /// Sequence number of the latest accepted event at `version` (`0` when seeded from a read).
    last_seq: u64,
}

#[derive(Debug, Default)]
struct ReadAuthCache {
    meta_epoch: u64,
    members_epoch: u64,
    acls_epoch: u64,
    principals_epoch: u64,
    store_meta_multi_user: Option<bool>,
    members: Option<Arc<CachedMembers>>,
    channel_acls: BTreeMap<String, Option<ParsedChannelAcl>>,
    principals: BTreeMap<String, CachedPrincipalNode>,
    observed_principals: BTreeMap<String, ObservedPrincipal>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SubjectTier {
    Owner,
    Admin,
    Member,
    Agent { controller: Option<String> },
    Guest,
    Unlisted,
    Revoked,
}

impl SubjectTier {
    fn role(&self) -> PrincipalRole {
        match self {
            Self::Owner => PrincipalRole::Owner,
            Self::Admin => PrincipalRole::Admin,
            Self::Member => PrincipalRole::Member,
            Self::Agent { .. } => PrincipalRole::Agent,
            Self::Guest | Self::Unlisted | Self::Revoked => PrincipalRole::Guest,
        }
    }

    fn is_authorized_non_guest(&self) -> bool {
        matches!(
            self,
            Self::Owner | Self::Admin | Self::Member | Self::Agent { .. }
        )
    }

    fn controller(&self) -> Option<&str> {
        match self {
            Self::Agent { controller } => controller.as_deref(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct ResolvedSubject {
    principal: String,
    is_human: bool,
    multi_user: bool,
    tier: SubjectTier,
}

/// Monotonic [`ReadAuthorizer`] enforcing `TenancyMode`, `store_members`, `table:channel_acls`,
/// `MultiUser` `Owner`-only `visibility:owner_only`, host-local `tool_access_request` controller
/// scoping, and `blob:<sha256>` `blob_ref` visibility.
///
/// Cache entries are invalidated idempotently on `table:{channel_acls,elevations,store_members}`
/// (with or without `table:` prefix, plus `payload["table"]`), `node.*` events for
/// `{store:meta,channel_acl:*,elev:*,human:*,agent:*}` (with or without `node:` prefix, skipping
/// `human:*`/`agent:*` heartbeats whose auth-relevant tags are provably unchanged), and `edge.*`
/// `owned_by` events. Reads never hold the cache lock; per-bucket epochs suppress stale cache
/// writes without discarding concurrent fills in unrelated buckets.
pub struct RbacReadAuthorizer {
    config: RbacConfig,
    cache: RwLock<ReadAuthCache>,
}

impl fmt::Debug for RbacReadAuthorizer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RbacReadAuthorizer")
            .field("enabled", &self.config.enabled)
            .field("enforce_channel_acls", &self.config.enforce_channel_acls)
            .finish()
    }
}

impl RbacReadAuthorizer {
    pub fn new(config: RbacConfig) -> Self {
        Self {
            config,
            cache: RwLock::new(ReadAuthCache::default()),
        }
    }

    pub fn from_rbac(rbac: &Rbac) -> Self {
        Self::new(rbac.config.clone())
    }

    pub fn config(&self) -> &RbacConfig {
        &self.config
    }

    /// Authorizes reading a content-addressed blob by checking its canonical `blob:<sha256>`
    /// `blob_ref` pointer node (accepts either raw 64-hex or `blob:<64-hex>`).
    ///
    /// Returns `Ok(false)` for invalid IDs, missing/deleted nodes, or nodes lacking `blob_ref`.
    pub fn can_read_blob(
        &self,
        ctx: &ReadAuthContext,
        blob_id: &str,
        read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        let trimmed = blob_id.trim();
        let raw_sha = trimmed.strip_prefix(BLOB_NODE_PREFIX).unwrap_or(trimmed);
        let Ok(sha) = validate_blob_id(raw_sha) else {
            return Ok(false);
        };
        let node_id = blob_node_id(&sha);
        let node = match read(StoreRead::Node { id: node_id.clone() })? {
            StoreReadResult::Node(Some(n)) if !n.deleted => n,
            StoreReadResult::Node(_) => return Ok(false),
            other => return Err(format!("unexpected {node_id} read result: {other:?}")),
        };
        if !has_blob_ref_tag(&node) {
            return Ok(false);
        }
        if !self.config.enabled {
            return Ok(basic_node_visibility_allows(ctx, &node));
        }
        self.can_read_node(ctx, &node, Some(read))
    }

    fn load_store_meta_multi_user(&self, read: Option<&StoreReadFn<'_>>) -> Result<bool, String> {
        let epoch = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = guard.store_meta_multi_user {
                return Ok(cached);
            }
            guard.meta_epoch
        };
        let Some(read_fn) = read else {
            return Err("rbac read authorizer: uncached store:meta requires store reader".into());
        };
        let is_mu = match read_fn(StoreRead::Node {
            id: STORE_META_NODE_ID.to_string(),
        })? {
            StoreReadResult::Node(Some(n)) if !n.deleted => is_multi_user_meta_body(&n.body),
            StoreReadResult::Node(_) => false,
            other => return Err(format!("unexpected {STORE_META_NODE_ID} read result: {other:?}")),
        };
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if guard.meta_epoch == epoch {
            guard.store_meta_multi_user = Some(is_mu);
        }
        Ok(is_mu)
    }

    fn load_members(&self, read: Option<&StoreReadFn<'_>>) -> Result<Arc<CachedMembers>, String> {
        let epoch = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(ref cached) = guard.members {
                return Ok(Arc::clone(cached));
            }
            guard.members_epoch
        };
        let Some(read_fn) = read else {
            return Err("rbac read authorizer: uncached store_members requires store reader".into());
        };
        let req = StoreRead::TableQuery {
            table: STORE_MEMBERS_TABLE.to_string(),
            query: TableQuery::new().limit(MAX_MEMBERS_SCAN),
        };
        let rows = match read_fn(req) {
            Ok(StoreReadResult::TableRows(raw_rows)) => {
                if raw_rows.len() >= MAX_MEMBERS_SCAN {
                    return Err("store_members roster exceeds bounded verification limit".into());
                }
                raw_rows
                    .iter()
                    .map(|r| {
                        serde_json::from_value::<StoreMember>(row_to_json(r, RowFormat::Flat))
                            .map_err(|e| format!("invalid store_members row: {e}"))
                    })
                    .collect::<Result<Vec<_>, _>>()?
            }
            Ok(other) => {
                return Err(format!(
                    "unexpected {STORE_MEMBERS_TABLE} read result: {other:?}"
                ));
            }
            Err(e) if is_missing_table_err(&e) => Vec::new(),
            Err(e) => return Err(e),
        };
        let tenancy = if rows.is_empty() {
            None
        } else {
            Some(tenancy_from_members(&rows)?)
        };
        let loaded = Arc::new(CachedMembers { rows, tenancy });
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if guard.members_epoch == epoch {
            guard.members = Some(Arc::clone(&loaded));
        }
        Ok(loaded)
    }

    fn load_principal_node(
        &self,
        principal: &str,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<CachedPrincipalNode, String> {
        let key = principal.trim();
        if !key.starts_with("human:") && !key.starts_with("agent:") {
            return Ok(CachedPrincipalNode::default());
        }
        let epoch = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(&cached) = guard.principals.get(key) {
                return Ok(cached);
            }
            guard.principals_epoch
        };
        let Some(read_fn) = read else {
            return Err(format!(
                "rbac read authorizer: uncached principal '{key}' requires store reader"
            ));
        };
        let (info, version) = match read_fn(StoreRead::Node {
            id: key.to_string(),
        })? {
            StoreReadResult::Node(Some(n)) if !n.deleted => (
                CachedPrincipalNode::from_tags(n.tags.iter().map(String::as_str)),
                (n.version > 0).then_some(n.version),
            ),
            StoreReadResult::Node(_) => (CachedPrincipalNode::default(), None),
            other => return Err(format!("unexpected node '{key}' read result: {other:?}")),
        };
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if guard.principals_epoch == epoch {
            let obs_key = key.to_ascii_lowercase();
            let newer_conflict = guard.observed_principals.get(&obs_key).is_some_and(|obs| {
                match version {
                    Some(v) => v < obs.version && obs.auth != Some(info),
                    None => obs.version > 0 && obs.auth.is_some_and(|a| a != info),
                }
            });
            if !newer_conflict {
                if guard.principals.len() >= MAX_CACHE_ENTRIES
                    && !guard.principals.contains_key(key)
                {
                    guard.principals.clear();
                }
                guard.principals.insert(key.to_string(), info);
                if let Some(ver) = version {
                    match guard.observed_principals.get(&obs_key).copied() {
                        None => insert_observed_principal(
                            &mut guard.observed_principals,
                            obs_key,
                            ObservedPrincipal {
                                version: ver,
                                auth: Some(info),
                                last_change_version: ver,
                                last_seq: 0,
                            },
                        ),
                        Some(prev) if ver > prev.version => {
                            let last_change_version = if prev.auth == Some(info) {
                                prev.last_change_version
                            } else {
                                ver
                            };
                            insert_observed_principal(
                                &mut guard.observed_principals,
                                obs_key,
                                ObservedPrincipal {
                                    version: ver,
                                    auth: Some(info),
                                    last_change_version,
                                    last_seq: 0,
                                },
                            );
                        }
                        Some(_) => {}
                    }
                }
            }
        }
        Ok(info)
    }

    fn load_channel_acl(
        &self,
        channel: &str,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<Option<ParsedChannelAcl>, String> {
        let ch = channel.trim();
        if let Some(acl) = self.load_channel_acl_exact(ch, read)? {
            return Ok(Some(acl));
        }
        let lc = ch.to_ascii_lowercase();
        if lc != ch {
            return self.load_channel_acl_exact(&lc, read);
        }
        Ok(None)
    }

    fn load_channel_acl_exact(
        &self,
        ch: &str,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<Option<ParsedChannelAcl>, String> {
        let epoch = {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = guard.channel_acls.get(ch) {
                return Ok(cached.clone());
            }
            guard.acls_epoch
        };
        let Some(read_fn) = read else {
            return Err(format!(
                "rbac read authorizer: uncached channel ACL '{ch}' requires store reader"
            ));
        };
        let table_res = read_fn(StoreRead::TableGet {
            table: CHANNEL_ACLS_TABLE.to_string(),
            pk: SqlVal::Text(ch.to_string()),
        });
        let acl = match table_res {
            Ok(StoreReadResult::TableRow(Some(row))) => Some(ParsedChannelAcl::from_table_row(
                &row_to_json(&row, RowFormat::Flat),
            )),
            Ok(StoreReadResult::TableRow(None)) => load_legacy_channel_acl_node(read_fn, ch)?,
            Ok(other) => {
                return Err(format!(
                    "unexpected {CHANNEL_ACLS_TABLE} read result for '{ch}': {other:?}"
                ));
            }
            Err(e) if is_missing_table_err(&e) => load_legacy_channel_acl_node(read_fn, ch)?,
            Err(e) => return Err(e),
        };
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if guard.acls_epoch == epoch {
            if guard.channel_acls.len() >= MAX_CACHE_ENTRIES {
                guard.channel_acls.clear();
            }
            guard.channel_acls.insert(ch.to_string(), acl.clone());
        }
        Ok(acl)
    }

    fn resolve_multi_user_human_tier(
        &self,
        human: &str,
        members: &CachedMembers,
        eff_tenancy: Option<&TenancyMode>,
        meta_mu: bool,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<SubjectTier, String> {
        if is_member_suspended_or_revoked(&members.rows, human) {
            return Ok(SubjectTier::Revoked);
        }
        let pnode = self.load_principal_node(human, read)?;
        if pnode.revoked {
            return Ok(SubjectTier::Revoked);
        }
        if human.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
            && (!members.rows.is_empty()
                || meta_mu
                || !matches!(
                    eff_tenancy,
                    Some(t @ TenancyMode::MultiUser { .. }) if tenancy_has_human_owner(t, human)
                ))
        {
            return Ok(SubjectTier::Unlisted);
        }
        if !members.rows.is_empty() {
            let Some(m) = members.rows.iter().find(|m| m.principal.trim() == human) else {
                return Ok(SubjectTier::Unlisted);
            };
            if m.parsed_status()? != StoreMemberStatus::Active {
                return Ok(SubjectTier::Revoked);
            }
            return Ok(match m.parsed_role()? {
                StoreMemberRole::Owner => SubjectTier::Owner,
                StoreMemberRole::Admin => SubjectTier::Admin,
                StoreMemberRole::Member => SubjectTier::Member,
                StoreMemberRole::Guest => SubjectTier::Guest,
            });
        }
        if let Some(t @ TenancyMode::MultiUser { members: roster, .. }) = eff_tenancy {
            if tenancy_has_human_owner(t, human) {
                return Ok(SubjectTier::Owner);
            }
            if tenancy_has_human_admin(t, human) {
                return Ok(SubjectTier::Admin);
            }
            if tenancy_has_human_member_or_above(t, human) {
                return Ok(SubjectTier::Member);
            }
            if roster.iter().any(|(k, r)| {
                *r == PrincipalRole::Guest && same_human_or_exact_principal(k, human)
            }) {
                return Ok(SubjectTier::Guest);
            }
            return Ok(SubjectTier::Unlisted);
        }
        if pnode.is_owner_tag {
            return Ok(SubjectTier::Owner);
        }
        if pnode.is_admin_tag {
            return Ok(SubjectTier::Admin);
        }
        Ok(SubjectTier::Unlisted)
    }

    fn resolve_subject(
        &self,
        ctx: &ReadAuthContext,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<ResolvedSubject, String> {
        let p = ctx.principal.trim();
        let is_human = ctx.is_human && is_human_principal(p);
        let members = self.load_members(read)?;
        let eff_tenancy = members.tenancy.as_ref().or(self.config.tenancy.as_ref());
        let static_mu = ctx.multi_user || matches!(eff_tenancy, Some(TenancyMode::MultiUser { .. }));
        let ctrl_opt = (!is_human)
            .then(|| owned_agent_namespace_owner(p))
            .flatten();
        let needs_meta_for_default = p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
            || ctrl_opt
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL));
        let meta_mu = if static_mu && !needs_meta_for_default {
            false
        } else {
            self.load_store_meta_multi_user(read)?
        };
        let multi_user = static_mu || meta_mu;

        let tier = if !multi_user {
            let pnode = self.load_principal_node(p, read)?;
            if pnode.revoked {
                SubjectTier::Revoked
            } else if is_human {
                match eff_tenancy {
                    Some(t @ TenancyMode::SingleUser { .. }) => {
                        if tenancy_has_human_owner(t, p) || pnode.is_owner_tag {
                            SubjectTier::Owner
                        } else {
                            SubjectTier::Unlisted
                        }
                    }
                    _ => SubjectTier::Owner,
                }
            } else if is_agent_principal(p) || p.starts_with("worker") || p.starts_with("plugin:") {
                if let Some(ref ctrl) = ctrl_opt {
                    if self.load_principal_node(ctrl, read)?.revoked {
                        SubjectTier::Revoked
                    } else {
                        SubjectTier::Agent {
                            controller: Some(ctrl.clone()),
                        }
                    }
                } else {
                    SubjectTier::Agent { controller: None }
                }
            } else {
                SubjectTier::Unlisted
            }
        } else if is_human {
            self.resolve_multi_user_human_tier(p, &members, eff_tenancy, meta_mu, read)?
        } else if is_agent_principal(p) {
            let pnode = self.load_principal_node(p, read)?;
            if pnode.revoked {
                SubjectTier::Revoked
            } else if let Some(ctrl) = ctrl_opt {
                match self.resolve_multi_user_human_tier(
                    &ctrl,
                    &members,
                    eff_tenancy,
                    meta_mu,
                    read,
                )? {
                    SubjectTier::Revoked => SubjectTier::Revoked,
                    SubjectTier::Owner | SubjectTier::Admin | SubjectTier::Member => {
                        SubjectTier::Agent {
                            controller: Some(ctrl),
                        }
                    }
                    _ => SubjectTier::Unlisted,
                }
            } else {
                SubjectTier::Agent { controller: None }
            }
        } else {
            SubjectTier::Unlisted
        };

        Ok(ResolvedSubject {
            principal: p.to_string(),
            is_human,
            multi_user,
            tier,
        })
    }

    fn can_read_channel(
        &self,
        subj: &ResolvedSubject,
        channel: &str,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        if matches!(subj.tier, SubjectTier::Revoked | SubjectTier::Unlisted) {
            return Ok(false);
        }
        if !self.config.enforce_channel_acls {
            return Ok(subj.tier.is_authorized_non_guest());
        }
        let Some(acl) = self.load_channel_acl(channel, read)? else {
            return Ok(subj.tier.is_authorized_non_guest());
        };
        if acl.uses_hierarchical_scope() {
            let mut chain = vec![Some(acl.scope_entry.clone())];
            let mut cur_parent = acl.scope_entry.parent_scope_id.clone();
            let mut visited = BTreeSet::from([channel.trim().to_ascii_lowercase()]);
            for _ in 0..MAX_SCOPE_INHERITANCE_HOPS {
                let Some(p) = cur_parent.take() else { break };
                let key = p.trim().to_ascii_lowercase();
                if key.is_empty() || !visited.insert(key) {
                    break;
                }
                if let Some(p_acl) = self.load_channel_acl(&p, read)? {
                    cur_parent = p_acl.scope_entry.parent_scope_id.clone();
                    chain.push(Some(p_acl.scope_entry));
                } else {
                    chain.push(None);
                }
            }
            let eval = evaluate_scope_chain(
                ScopeSubject {
                    principal: &subj.principal,
                    controller: subj.tier.controller(),
                    is_human: subj.is_human,
                    role: to_policy_role(subj.tier.role()),
                },
                ScopeOpKind::Read,
                PolicyRole::Admin,
                None,
                &chain,
            );
            return Ok(eval.allowed);
        }
        Ok(acl.allows_read(
            &subj.principal,
            subj.tier.controller(),
            subj.is_human,
            subj.tier.role(),
            subj.tier.is_authorized_non_guest(),
        ))
    }

    fn check_targeted_node_id(
        &self,
        ctx: &ReadAuthContext,
        subj: &ResolvedSubject,
        id: &str,
        read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        let bare = strip_node_prefix(id);
        if bare.is_empty() || validate_id("node id", bare).is_err() {
            return Ok(false);
        }
        let node = match read(StoreRead::Node { id: bare.to_string() })? {
            StoreReadResult::Node(n) => n,
            other => {
                return Err(format!(
                    "rbac read authorizer: unexpected node read result for '{bare}': {other:?}"
                ))
            }
        };
        if let Some(ref n) = node.filter(|n| !n.deleted) {
            return self.can_read_node(ctx, n, Some(read));
        }
        if subj.tier == SubjectTier::Guest
            && (is_policy_node_target(bare, &[])
                || is_guest_restricted_owner_fallback_id(bare, &subj.principal))
        {
            return Ok(false);
        }
        if let Some(ch) = bare
            .strip_prefix("channel:")
            .or_else(|| bare.strip_prefix("channel_acl:"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return self.can_read_channel(subj, ch, Some(read));
        }
        Ok(true)
    }

    fn check_targeted_read(
        &self,
        ctx: &ReadAuthContext,
        subj: &ResolvedSubject,
        req: &StoreRead,
        read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        if matches!(subj.tier, SubjectTier::Revoked | SubjectTier::Unlisted) {
            return Ok(false);
        }
        match req {
            StoreRead::Node { id } => self.check_targeted_node_id(ctx, subj, id, read),
            StoreRead::NodeTagEntries { id: Some(id), .. } if !id.trim().is_empty() => {
                self.check_targeted_node_id(ctx, subj, id, read)
            }
            StoreRead::Edges { src, dst, .. } => {
                for id in [src.as_deref(), dst.as_deref()].into_iter().flatten() {
                    if !self.check_targeted_node_id(ctx, subj, id, read)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } => {
                Ok(Self::table_allowed_for_subject(subj, table))
            }
            StoreRead::Snapshot { reads } => {
                for sub in reads {
                    if !self.check_targeted_read(ctx, subj, sub, read)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            _ => Ok(true),
        }
    }

    fn table_allowed_for_subject(subj: &ResolvedSubject, table: &str) -> bool {
        let t_lc = table.trim().to_ascii_lowercase();
        if t_lc.is_empty() || matches!(subj.tier, SubjectTier::Revoked | SubjectTier::Unlisted) {
            return false;
        }
        if !subj.multi_user {
            return subj.tier.is_authorized_non_guest();
        }
        match subj.tier {
            SubjectTier::Owner => true,
            SubjectTier::Admin | SubjectTier::Member | SubjectTier::Agent { .. } => {
                t_lc != AUTO_MODE_AUDIT_TABLE
            }
            SubjectTier::Guest => {
                matches!(
                    t_lc.as_str(),
                    "message_reactions" | "reaction_catalog" | "ui_read_markers"
                )
            }
            SubjectTier::Unlisted | SubjectTier::Revoked => false,
        }
    }
}

impl ReadAuthorizer for RbacReadAuthorizer {
    fn name(&self) -> &str {
        RBAC_READ_AUTHORIZER_NAME
    }

    fn enforces_rbac(&self, _read: Option<&StoreReadFn<'_>>) -> Result<bool, String> {
        Ok(self.config.enabled)
    }

    fn allows_owner_only(
        &self,
        ctx: &ReadAuthContext,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        if !self.config.enabled {
            return Ok(true);
        }
        let p = ctx.principal.trim();
        if !ctx.is_human || !is_human_principal(p) {
            return Ok(false);
        }
        let subj = self.resolve_subject(ctx, read)?;
        Ok(subj.tier == SubjectTier::Owner)
    }

    fn can_read_table(
        &self,
        ctx: &ReadAuthContext,
        table: &str,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        if !self.config.enabled {
            return Ok(true);
        }
        if ctx.principal.trim().is_empty() || table.trim().is_empty() {
            return Ok(false);
        }
        let subj = self.resolve_subject(ctx, read)?;
        Ok(Self::table_allowed_for_subject(&subj, table))
    }

    fn can_read_node(
        &self,
        ctx: &ReadAuthContext,
        node: &Node,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        if !self.config.enabled {
            return Ok(true);
        }
        let p = ctx.principal.trim();
        if p.is_empty() {
            return Ok(false);
        }
        let markers = node_visibility_markers(&node.tags, &node.body);
        let is_owner_only = has_owner_only_visibility(&node.tags, Some(&node.body));
        let is_private = markers.iter().any(|m| m == "private" || m == "self");
        if is_private && node.owner.trim() != p {
            return Ok(false);
        }
        let nid = node.id.trim();
        if nid == STORE_META_NODE_ID && !is_owner_only && !is_private {
            return Ok(true);
        }
        let subj = self.resolve_subject(ctx, read)?;
        if matches!(subj.tier, SubjectTier::Revoked | SubjectTier::Unlisted) {
            return Ok(false);
        }
        if is_owner_only
            && subj.tier != SubjectTier::Owner
            && !is_host_seal_key_self_access(p, nid, &node.owner)
        {
            return Ok(false);
        }
        if subj.tier == SubjectTier::Guest && is_policy_node_target(nid, &node.tags) {
            return Ok(false);
        }
        let is_blob = nid.starts_with(BLOB_NODE_PREFIX) || has_blob_ref_tag(node);
        if is_blob {
            let Some(raw_sha) = nid.strip_prefix(BLOB_NODE_PREFIX) else {
                return Ok(false);
            };
            let id_mismatch = node
                .body
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| id.trim() != raw_sha);
            if node.deleted
                || !has_blob_ref_tag(node)
                || validate_blob_id(raw_sha).is_err()
                || raw_sha != raw_sha.trim()
                || id_mismatch
            {
                return Ok(false);
            }
        }
        if subj.multi_user
            && is_tool_access_inbox_node(node)
            && !can_subject_view_tool_access(&subj, node, read)?
        {
            return Ok(false);
        }
        let mut channels = extract_all_channels(&node.tags, &node.body);
        if is_blob || nid.starts_with("service:") {
            extend_body_channel_lists(&node.body, &mut channels);
        }
        if let Some(ch) = nid.strip_prefix("channel:").map(str::trim).filter(|s| !s.is_empty()) {
            channels.insert(ch.to_string());
        }
        for ch in &channels {
            if !self.can_read_channel(&subj, ch, read)? {
                return Ok(false);
            }
        }
        if channels.is_empty() && subj.tier == SubjectTier::Guest {
            if nid == subj.principal
                || (node.owner.trim() == subj.principal
                    && !is_guest_restricted_owner_fallback_id(nid, &subj.principal))
            {
                return Ok(true);
            }
            return Ok(false);
        }
        Ok(true)
    }

    fn can_read_event(
        &self,
        ctx: &ReadAuthContext,
        event: &StoreEvent,
        read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        if !self.config.enabled {
            return Ok(true);
        }
        let p = ctx.principal.trim();
        if p.is_empty() {
            return Ok(false);
        }
        let payload_tags = json_node_tags(&event.payload);
        let mut markers = node_visibility_markers(&payload_tags, &event.payload);
        if let Some(body) = event.payload.get("body") {
            markers.extend(node_visibility_markers(&[], body));
        }
        let is_owner_only = has_owner_only_visibility(&payload_tags, Some(&event.payload))
            || event
                .payload
                .get("body")
                .is_some_and(|b| has_owner_only_visibility(&[], Some(b)));
        let is_private = markers.iter().any(|m| m == "private" || m == "self");
        let ev_owner = event
            .payload
            .get("owner")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| event.actor.trim());
        if is_private && ev_owner != p {
            return Ok(false);
        }
        let target = event.target.trim();
        let bare_target = strip_node_prefix(target);
        if event.kind.starts_with("node.")
            && bare_target == STORE_META_NODE_ID
            && !is_owner_only
            && !is_private
        {
            return Ok(true);
        }
        let subj = self.resolve_subject(ctx, Some(read))?;
        if matches!(subj.tier, SubjectTier::Revoked | SubjectTier::Unlisted) {
            return Ok(false);
        }
        if is_owner_only && subj.tier != SubjectTier::Owner {
            return Ok(false);
        }
        let mut saw_table = false;
        if let Some(tbl) = event
            .payload
            .get("table")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            saw_table = true;
            let clean = tbl.strip_prefix("table:").unwrap_or(tbl);
            if !Self::table_allowed_for_subject(&subj, clean) {
                return Ok(false);
            }
        }
        if let Some(rest) = target.strip_prefix("table:") {
            let tbl = rest.split(':').next().unwrap_or("").trim();
            if !tbl.is_empty() {
                saw_table = true;
                if !Self::table_allowed_for_subject(&subj, tbl) {
                    return Ok(false);
                }
            }
        } else if event.kind.starts_with("table.") && !target.starts_with("node:") {
            let tbl = target.split(':').next().unwrap_or("").trim();
            if !tbl.is_empty() {
                saw_table = true;
                if !Self::table_allowed_for_subject(&subj, tbl) {
                    return Ok(false);
                }
            }
        }
        let is_table_event = saw_table && event.kind.starts_with("table.");
        let target_node_id =
            (!is_table_event && !target.starts_with("table:") && !bare_target.is_empty())
                .then_some(bare_target);
        let payload_id = (!is_table_event)
            .then(|| event.payload.get("id").and_then(Value::as_str))
            .flatten()
            .map(strip_node_prefix)
            .filter(|s| !s.is_empty());
        if subj.tier == SubjectTier::Guest
            && (is_policy_node_target(target_node_id.unwrap_or(""), &payload_tags)
                || payload_id.is_some_and(|id| is_policy_node_target(id, &[]))
                || event_has_policy_delta_tag(&event.payload))
        {
            return Ok(false);
        }
        let mut channels = extract_all_channels(&payload_tags, &event.payload);
        if let Some(body) = event.payload.get("body") {
            channels.extend(extract_all_channels(&[], body));
        }
        if let Some(ch) = bare_target
            .strip_prefix("channel:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            channels.insert(ch.to_string());
        }
        for ch in &channels {
            if !self.can_read_channel(&subj, ch, Some(read))? {
                return Ok(false);
            }
        }
        if subj.tier == SubjectTier::Guest {
            let has_inline_tags = event
                .payload
                .get("tags")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().all(Value::is_string));
            let mut loaded_target: Option<Option<Node>> = None;
            if !has_inline_tags && !is_table_event {
                for id in [target_node_id, payload_id.filter(|&id| Some(id) != target_node_id)]
                    .into_iter()
                    .flatten()
                {
                    if id == STORE_META_NODE_ID || validate_id("node id", id).is_err() {
                        continue;
                    }
                    if let StoreReadResult::Node(found) =
                        read(StoreRead::Node { id: id.to_string() })?
                    {
                        if found
                            .as_ref()
                            .is_some_and(|n| is_policy_node_target(&n.id, &n.tags))
                        {
                            return Ok(false);
                        }
                        if Some(id) == target_node_id {
                            loaded_target = Some(found);
                        }
                    }
                }
            }
            if channels.is_empty() {
                if is_table_event {
                    return Ok(true);
                }
                let target_restricted = target_node_id
                    .is_some_and(|id| is_guest_restricted_owner_fallback_id(id, &subj.principal));
                let payload_restricted = payload_id
                    .is_some_and(|id| is_guest_restricted_owner_fallback_id(id, &subj.principal));
                if !target_restricted
                    && !payload_restricted
                    && (bare_target == subj.principal || ev_owner == subj.principal)
                {
                    return Ok(true);
                }
                if payload_restricted && payload_id != target_node_id {
                    return Ok(false);
                }
                if let Some(id) = target_node_id {
                    let found = match loaded_target {
                        Some(node) => node,
                        None if validate_id("node id", id).is_ok() => {
                            match read(StoreRead::Node { id: id.to_string() })? {
                                StoreReadResult::Node(node) => node,
                                _ => None,
                            }
                        }
                        None => None,
                    };
                    if let Some(node) = found.filter(|n| !n.deleted) {
                        return self.can_read_node(ctx, &node, Some(read));
                    }
                }
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn can_read_target(
        &self,
        ctx: &ReadAuthContext,
        req: &StoreRead,
        read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        if !self.config.enabled {
            return Ok(true);
        }
        if ctx.principal.trim().is_empty() {
            return Ok(false);
        }
        let subj = self.resolve_subject(ctx, Some(read))?;
        self.check_targeted_read(ctx, &subj, req, read)
    }

    fn on_event(&self, event: &StoreEvent) -> bool {
        let mut drop_meta = false;
        let mut drop_members = false;
        let mut drop_acls = false;
        let mut principal_ids: Vec<String> = Vec::new();
        let mut matched = false;

        let mut note_table = |raw: &str| {
            let clean = raw.trim();
            let bare = clean.strip_prefix("table:").unwrap_or(clean);
            let tbl = bare.split(':').next().unwrap_or("").trim();
            if !is_acl_auth_table_name(tbl) {
                return;
            }
            matched = true;
            if tbl.eq_ignore_ascii_case(CHANNEL_ACLS_TABLE) {
                drop_acls = true;
            } else if tbl.eq_ignore_ascii_case(STORE_MEMBERS_TABLE) {
                drop_members = true;
            }
        };

        if let Some(tbl) = event.payload.get("table").and_then(Value::as_str) {
            note_table(tbl);
        }
        let target = event.target.trim();
        if !target.is_empty() && !target.starts_with("node:") {
            note_table(target);
        }

        if event.kind.starts_with("node.") {
            let mut note_node = |raw: &str| {
                let clean = raw.trim();
                let bare = clean.strip_prefix("node:").unwrap_or(clean).trim();
                if bare == STORE_META_NODE_ID {
                    drop_meta = true;
                    matched = true;
                } else if bare.starts_with("channel_acl:") {
                    drop_acls = true;
                    matched = true;
                } else if bare.starts_with("elev:") {
                    matched = true;
                } else if bare.starts_with("human:") || bare.starts_with("agent:") {
                    let lc = bare.to_ascii_lowercase();
                    if !principal_ids.contains(&lc) {
                        principal_ids.push(lc);
                    }
                }
            };
            if !target.is_empty() {
                note_node(target);
            }
            for key in ["id", "node_id"] {
                if let Some(id) = event.payload.get(key).and_then(Value::as_str) {
                    note_node(id);
                }
            }
        }
        if event.kind.starts_with("edge.")
            && event
                .payload
                .get("kind")
                .and_then(Value::as_str)
                .is_some_and(|k| k.trim() == EDGE_KIND_OWNED_BY)
        {
            matched = true;
        }

        if !matched && principal_ids.is_empty() {
            return false;
        }
        let snapshot = if principal_ids.len() == 1 {
            parse_principal_event_snapshot(event)
        } else {
            None
        };
        let raw_version = event.payload.get("version").and_then(Value::as_u64).unwrap_or(0);
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if drop_meta {
            guard.meta_epoch = guard.meta_epoch.wrapping_add(1);
            guard.store_meta_multi_user = None;
        }
        if drop_members {
            guard.members_epoch = guard.members_epoch.wrapping_add(1);
            guard.members = None;
        }
        if drop_acls {
            guard.acls_epoch = guard.acls_epoch.wrapping_add(1);
            guard.channel_acls.clear();
        }
        let mut dropped_principal = false;
        for p in principal_ids {
            if p.ends_with('*') {
                guard.principals.clear();
                guard.observed_principals.clear();
                dropped_principal = true;
                matched = true;
                break;
            }
            if apply_principal_node_event(&mut guard, &p, event.seq, raw_version, snapshot) {
                dropped_principal = true;
                matched = true;
            }
        }
        if dropped_principal {
            guard.principals_epoch = guard.principals_epoch.wrapping_add(1);
        }
        matched
    }

    fn invalidate_all(&self) {
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        guard.meta_epoch = guard.meta_epoch.wrapping_add(1);
        guard.members_epoch = guard.members_epoch.wrapping_add(1);
        guard.acls_epoch = guard.acls_epoch.wrapping_add(1);
        guard.principals_epoch = guard.principals_epoch.wrapping_add(1);
        guard.store_meta_multi_user = None;
        guard.members = None;
        guard.channel_acls.clear();
        guard.principals.clear();
        guard.observed_principals.clear();
    }
}

#[derive(Debug, Clone, Copy)]
struct PrincipalEventSnapshot {
    version: u64,
    auth: CachedPrincipalNode,
    delta_touches_auth: bool,
}

fn parse_strict_tag_array(val: Option<&Value>) -> Option<Vec<&str>> {
    val?.as_array()?.iter().map(Value::as_str).collect()
}

fn parse_principal_event_snapshot(event: &StoreEvent) -> Option<PrincipalEventSnapshot> {
    let is_delta = match event.kind.as_str() {
        "node.put" => false,
        "node.tags_added" | "node.tags_removed" => true,
        _ => return None,
    };
    let version = event
        .payload
        .get("version")
        .and_then(Value::as_u64)
        .filter(|&v| v > 0)?;
    let tags = parse_strict_tag_array(event.payload.get("tags"))?;
    let delta_touches_auth = if is_delta {
        let delta = parse_strict_tag_array(event.payload.get("delta"))?;
        delta.into_iter().any(is_auth_relevant_tag)
    } else {
        false
    };
    Some(PrincipalEventSnapshot {
        version,
        auth: CachedPrincipalNode::from_tags(tags),
        delta_touches_auth,
    })
}

fn insert_observed_principal(
    map: &mut BTreeMap<String, ObservedPrincipal>,
    key: String,
    entry: ObservedPrincipal,
) {
    if map.len() >= MAX_CACHE_ENTRIES && !map.contains_key(&key) {
        map.pop_first();
    }
    map.insert(key, entry);
}

/// Applies a single `human:*`/`agent:*` `node.*` event to `guard`, returning `true` when the
/// principal's cached entry was evicted and callers must treat visibility as potentially changed.
fn apply_principal_node_event(
    guard: &mut ReadAuthCache,
    obs_key: &str,
    seq: u64,
    raw_version: u64,
    snapshot: Option<PrincipalEventSnapshot>,
) -> bool {
    let prev = guard.observed_principals.get(obs_key).copied();
    let Some(snap) = snapshot else {
        guard.principals.retain(|k, _| !k.eq_ignore_ascii_case(obs_key));
        let max_ver = prev.map_or(0, |p| p.version).max(raw_version);
        let max_seq = prev.map_or(0, |p| p.last_seq).max(seq);
        insert_observed_principal(
            &mut guard.observed_principals,
            obs_key.to_string(),
            ObservedPrincipal {
                version: max_ver,
                auth: None,
                last_change_version: max_ver,
                last_seq: max_seq,
            },
        );
        return true;
    };

    let cached_mismatch = guard
        .principals
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case(obs_key) && *v != snap.auth);

    match prev {
        None => {
            guard.principals.retain(|k, _| !k.eq_ignore_ascii_case(obs_key));
            insert_observed_principal(
                &mut guard.observed_principals,
                obs_key.to_string(),
                ObservedPrincipal {
                    version: snap.version,
                    auth: Some(snap.auth),
                    last_change_version: snap.version,
                    last_seq: seq,
                },
            );
            true
        }
        Some(p) if snap.version > p.version => {
            let seq_regressed = seq > 0 && p.last_seq > 0 && seq < p.last_seq;
            if p.auth == Some(snap.auth)
                && !snap.delta_touches_auth
                && !cached_mismatch
                && !seq_regressed
            {
                insert_observed_principal(
                    &mut guard.observed_principals,
                    obs_key.to_string(),
                    ObservedPrincipal {
                        version: snap.version,
                        auth: Some(snap.auth),
                        last_change_version: p.last_change_version,
                        last_seq: p.last_seq.max(seq),
                    },
                );
                return false;
            }
            guard.principals.retain(|k, _| !k.eq_ignore_ascii_case(obs_key));
            insert_observed_principal(
                &mut guard.observed_principals,
                obs_key.to_string(),
                ObservedPrincipal {
                    version: snap.version,
                    auth: (!seq_regressed).then_some(snap.auth),
                    last_change_version: snap.version,
                    last_seq: p.last_seq.max(seq),
                },
            );
            true
        }
        Some(p) if snap.version == p.version => {
            let same_or_unseen_seq = p.last_seq == seq || p.last_seq == 0;
            if snap.version > p.last_change_version
                && p.auth == Some(snap.auth)
                && !snap.delta_touches_auth
                && !cached_mismatch
                && same_or_unseen_seq
            {
                if p.last_seq == 0 && seq > 0 {
                    insert_observed_principal(
                        &mut guard.observed_principals,
                        obs_key.to_string(),
                        ObservedPrincipal { last_seq: seq, ..p },
                    );
                }
                return false;
            }
            guard.principals.retain(|k, _| !k.eq_ignore_ascii_case(obs_key));
            let auth = if p.auth == Some(snap.auth) && same_or_unseen_seq {
                p.auth
            } else {
                None
            };
            insert_observed_principal(
                &mut guard.observed_principals,
                obs_key.to_string(),
                ObservedPrincipal {
                    version: p.version,
                    auth,
                    last_change_version: p.version,
                    last_seq: p.last_seq.max(seq),
                },
            );
            true
        }
        Some(p) => {
            // Older version: never downgrade the observed watermark or overwrite newer auth tags.
            if snap.version > p.last_change_version
                && p.auth == Some(snap.auth)
                && !snap.delta_touches_auth
                && !cached_mismatch
                && seq > 0
                && seq < p.last_seq
            {
                return false;
            }
            guard.principals.retain(|k, _| !k.eq_ignore_ascii_case(obs_key));
            if (p.auth != Some(snap.auth) && snap.version > p.last_change_version)
                || (p.last_seq > 0 && seq > p.last_seq)
            {
                insert_observed_principal(
                    &mut guard.observed_principals,
                    obs_key.to_string(),
                    ObservedPrincipal {
                        version: p.version,
                        auth: None,
                        last_change_version: p.version,
                        last_seq: p.last_seq.max(seq),
                    },
                );
            }
            true
        }
    }
}

fn has_blob_ref_tag(node: &Node) -> bool {
    node.tags
        .iter()
        .any(|t| t.trim().eq_ignore_ascii_case(BLOB_REF_TAG))
}

fn is_host_seal_key_self_access(principal: &str, node_id: &str, node_owner: &str) -> bool {
    principal.trim() == crate::secrets::HOST_SEAL_KEY_WRITER_PRINCIPAL
        && node_id.trim() == crate::secrets::HOST_SEAL_KEY_NODE_ID
        && node_owner.trim() == crate::secrets::HOST_SEAL_KEY_WRITER_PRINCIPAL
}

fn basic_node_visibility_allows(ctx: &ReadAuthContext, node: &Node) -> bool {
    let p = ctx.principal.trim();
    if p.is_empty() {
        return false;
    }
    let markers = node_visibility_markers(&node.tags, &node.body);
    if markers.iter().any(|m| m == "owner_only")
        && !ctx.is_human
        && !is_host_seal_key_self_access(p, &node.id, &node.owner)
    {
        return false;
    }
    if markers.iter().any(|m| m == "private" || m == "self") && node.owner.trim() != p {
        return false;
    }
    true
}

fn load_legacy_channel_acl_node(
    read_fn: &StoreReadFn<'_>,
    channel: &str,
) -> Result<Option<ParsedChannelAcl>, String> {
    let id = format!("channel_acl:{channel}");
    if validate_id("node id", &id).is_err() {
        return Ok(None);
    }
    match read_fn(StoreRead::Node { id: id.clone() })? {
        StoreReadResult::Node(Some(n)) if !n.deleted => {
            Ok(Some(ParsedChannelAcl::from_legacy_node(&n.body)))
        }
        StoreReadResult::Node(_) => Ok(None),
        other => Err(format!("unexpected node '{id}' read result: {other:?}")),
    }
}

fn strip_node_prefix(raw: &str) -> &str {
    let clean = raw.trim();
    clean.strip_prefix("node:").unwrap_or(clean).trim()
}

fn event_has_policy_delta_tag(payload: &Value) -> bool {
    payload
        .get("delta")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().filter_map(Value::as_str).any(is_policy_kind_tag))
}

/// Returns `true` when `id` is in a privileged or foreign namespace that a `Guest` may not read
/// via the channel-less `owner == principal` fallback (preserving self identity and own
/// `state:<principal>:<key>` nodes).
fn is_guest_restricted_owner_fallback_id(id: &str, principal: &str) -> bool {
    let clean = id.trim();
    if clean.is_empty() || clean == principal {
        return false;
    }
    if [
        "policy:",
        "rbac:",
        "elev:",
        "channel:",
        "channel_acl:",
        "service:",
        "system:",
        "tool:",
        "agent:",
        "human:",
    ]
    .iter()
    .any(|pfx| clean.starts_with(pfx))
    {
        return true;
    }
    if clean.starts_with("store:") && clean != STORE_META_NODE_ID {
        return true;
    }
    if clean.starts_with("state:") {
        return !parse_actor_state_node_id(clean)
            .is_some_and(|(actor, key)| !key.is_empty() && actor == principal);
    }
    false
}

fn is_tool_access_inbox_node(node: &Node) -> bool {
    if !has_inbox_tag(&node.tags) {
        return false;
    }
    let kind = node
        .body
        .get("inbox_kind")
        .filter(|v| !v.is_null())
        .or_else(|| node.body.get("kind").filter(|v| !v.is_null()))
        .and_then(Value::as_str)
        .and_then(|k| InboxItemKind::parse(k).ok());
    match kind {
        Some(InboxItemKind::ToolAccessRequest) => true,
        Some(InboxItemKind::DecisionRequest) => node
            .body
            .get("blocked_kind")
            .and_then(Value::as_str)
            .is_some_and(|bk| bk.trim().eq_ignore_ascii_case(INBOX_KIND_TOOL_ACCESS_REQUEST)),
        _ => false,
    }
}

fn effective_controller_via_read(
    read_fn: &StoreReadFn<'_>,
    principal: &str,
) -> Result<Option<String>, String> {
    let clean = principal.trim();
    if is_human_principal(clean) {
        return Ok(Some(clean.to_ascii_lowercase()));
    }
    if !is_agent_principal(clean) {
        return Ok(None);
    }
    match read_fn(StoreRead::Edges {
        src: Some(clean.to_string()),
        dst: None,
        kind: Some(EDGE_KIND_OWNED_BY.to_string()),
    })? {
        StoreReadResult::Edges(edges) => {
            if let Some(owner) = edges.iter().find_map(|e| {
                let d = e.dst.trim();
                (e.kind.trim() == EDGE_KIND_OWNED_BY && is_human_principal(d))
                    .then(|| d.to_ascii_lowercase())
            }) {
                return Ok(Some(owner));
            }
        }
        other => return Err(format!("unexpected owned_by edges result: {other:?}")),
    }
    Ok(owned_agent_namespace_owner(clean))
}

fn can_subject_view_tool_access(
    subj: &ResolvedSubject,
    node: &Node,
    read: Option<&StoreReadFn<'_>>,
) -> Result<bool, String> {
    if !matches!(
        subj.tier,
        SubjectTier::Owner
            | SubjectTier::Admin
            | SubjectTier::Member
            | SubjectTier::Agent { .. }
    ) {
        return Ok(false);
    }
    let Some(read_fn) = read else {
        return Err(
            "rbac read authorizer: tool_access_request controller check requires store reader"
                .into(),
        );
    };
    let raw_p = node
        .body
        .get("principal")
        .filter(|v| !v.is_null())
        .or_else(|| node.body.get("agent"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let owner = node.owner.trim();
    let owner_ctrl = if is_agent_principal(owner) {
        effective_controller_via_read(read_fn, owner)?
    } else {
        None
    };
    let body_ctrl = match raw_p.and_then(|p| canonical_caller_principal(p).ok()) {
        Some(canon) => effective_controller_via_read(read_fn, &canon)?,
        None => None,
    };
    let ctrl = if is_agent_principal(owner) && raw_p.is_some() {
        let same = match (&owner_ctrl, &body_ctrl) {
            (Some(oc), Some(bc)) => oc.eq_ignore_ascii_case(bc),
            (None, None) => true,
            _ => false,
        };
        if !same {
            return Ok(false);
        }
        owner_ctrl
    } else {
        if let (Some(oc), Some(bc)) = (&owner_ctrl, &body_ctrl) {
            if !oc.eq_ignore_ascii_case(bc) {
                return Ok(false);
            }
        }
        if let Some(c) = owner_ctrl.or(body_ctrl) {
            Some(c)
        } else if raw_p.is_none() {
            effective_controller_via_read(read_fn, owner)?
        } else {
            None
        }
    };
    if let SubjectTier::Agent { controller } = &subj.tier {
        let subj_ctrl = match controller {
            Some(c) => Some(c.clone()),
            None => effective_controller_via_read(read_fn, &subj.principal)?,
        };
        return Ok(match (subj_ctrl, ctrl) {
            (Some(sc), Some(rc)) => sc.eq_ignore_ascii_case(&rc),
            (None, None) => true,
            _ => false,
        });
    }
    if let Some(ctrl) = ctrl {
        return Ok(subj.principal.eq_ignore_ascii_case(&ctrl));
    }
    Ok(matches!(subj.tier, SubjectTier::Owner | SubjectTier::Admin))
}
