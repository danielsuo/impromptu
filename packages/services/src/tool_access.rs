//! Store-backed tool catalog projection (`kind = "tool"`), `plugin`-seeded tags with
//! `human` override preservation, immutable `DoorClass` / Tier 3 baselines, and [`ToolGrant`]
//! persistence outside `packages/store/src/`.

use crate::elevations::{
    eval_rbac_runtime_allow_at, Elevation, PowerGroup, RuntimeAllowDenialKind, RuntimeAllowEval,
};
use crate::rbac::{InstructionProvenance, TrustedContext};
use crate::tool_access::tool_access_aod::{
    active_grants_for_principal, check_explicit_deny_in_grants,
};
use impromptu_core::lock_or_recover;
use crate::inspect::door_class_label;
use crate::policy::{
    allows_tool_patterns, anti_circumvention_denial, anti_circumvention_hard_denial,
    extract_tool_resource_accesses, has_unquoted_redirection_or_unclosed_quote,
    is_effectively_tainted, DoorConfirmFn, ResourceAction, RuntimeAllowFn, RuntimeGrantQuery,
    ToolPolicy, STATE_POLICY_TAINT,
};
use crate::services::{
    context_has_store_binding, parse_trusted_stores_map, resolve_turn_store,
    resolve_turn_trusted_context, ResolvedTurnStore,
};
use impromptu_core::{Context, Func};
use impromptu_core::agent::model::read_turn_plugin_state;
use impromptu_core::agent::{ToolCall, TurnState as State, TurnToolAuthorizer};
use impromptu_core::tool::{
    check_shared_turn_tool_call, check_shared_turn_tool_call_in_ctx, classify_turn_store_trust,
    cross_store_read_one_way_reason, cross_store_read_source_from_value, current_tool_auth_context,
    extract_shell_clauses, is_cross_store_one_way_confirmed, is_shared_turn_tool_allowed,
    is_shared_turn_tool_allowed_in_ctx, mark_cross_store_one_way_confirmed, tokenize_clause,
    tool_decl_from_func, unquote_word, ContextToolExt, DoorClass, FuncToolExt, TurnStoreTrust,
};
use impromptu_core::state::{
    check_turn_store_access, is_effective_multi_user_backend, is_human_principal,
    is_multi_user_backend, is_store_principal, next_numbered_id, turn_store_scope_from_trusted,
    validate_id, validate_non_empty, Caller, CommitError, CommitOp, Filter, Node, NodeQuery,
    NodeTagEntry, OrderBy, Precondition, SqlVal, StoreAccessKind, StoreBackend, StoreBackendExt,
    StoreRead, StoreReadResult, TableQuery, VersionedRow, DEFAULT_STORE_ALIAS, MAX_SNAPSHOT_READS,
    STORE_PRINCIPAL, TRUSTED_TURN_STORE,
};
use impromptu_core::store_table;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

pub const TOOL_NODE_KIND: &str = "tool";
pub const TOOL_GRANTS_TABLE: &str = "tool_grants";
pub(crate) const MAX_GRANT_ALLOC_ATTEMPTS: usize = 8;
pub const TIER3_OWNER_ONLY_TAG: &str = "tier:owner-only";
pub const DISABLED_TAG: &str = "disabled";
pub const OVERRIDE_ALLOW_TAG: &str = "override:allow";
pub const OVERRIDE_DENY_TAG: &str = "override:deny";

pub fn is_roster_admin_tier3_tool(name: &str) -> bool {
    PowerGroup::RosterAdmin.matches_tool(name.trim())
}

pub fn tool_node_id(name: &str) -> String {
    format!("tool:{}", name.trim())
}

pub fn risk_tag_for_door(door: DoorClass) -> &'static str {
    match door {
        DoorClass::Read => "risk:read",
        DoorClass::TwoWay => "risk:two-way",
        DoorClass::OneWay => "risk:one-way",
    }
}

fn door_from_risk_tag(tag: &str) -> Option<DoorClass> {
    match tag.trim().to_ascii_lowercase().as_str() {
        "risk:read" => Some(DoorClass::Read),
        "risk:two-way" | "risk:two_way" => Some(DoorClass::TwoWay),
        "risk:one-way" | "risk:one_way" => Some(DoorClass::OneWay),
        _ => None,
    }
}

fn door_rank(door: DoorClass) -> u8 {
    match door {
        DoorClass::Read => 0,
        DoorClass::TwoWay => 1,
        DoorClass::OneWay => 2,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolGrantEffect {
    Allow,
    Deny,
}

impl ToolGrantEffect {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "allow" => Ok(Self::Allow),
            "deny" => Ok(Self::Deny),
            other => Err(format!("invalid tool grant effect '{other}' (expected allow|deny)")),
        }
    }
}

store_table! {
    #[derive(Serialize, Deserialize)]
    pub struct ToolGrant {
        table: "tool_grants",
        pk: id,
        versioned: true,
        columns: {
            id: Text,
            principal: Text,
            scope: Text,
            target: Option<Text>,
            effect: Text,
            granted_by: Text,
            reason: Option<Text>,
            expires_at: Option<Int>,
            #[serde(default)]
            one_shot: Bool,
            revoked: Bool,
            created_at: Int,
        },
        indexes: [
            idx_tool_grants_principal(principal, revoked),
        ],
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantToolAccessReq {
    pub id: Option<String>,
    pub principal: String,
    pub scope: String,
    pub target: Option<String>,
    pub effect: Option<ToolGrantEffect>,
    pub reason: Option<String>,
    pub ttl_ms: Option<i64>,
    #[serde(default)]
    pub one_shot: bool,
}

pub fn ensure_tool_grant_table(store: &dyn StoreBackend) -> Result<(), String> {
    store.ensure_record_table::<ToolGrant>()
}

pub(crate) fn allocate_grant_id_candidate(store: &dyn StoreBackend, attempt: usize) -> Result<String, String> {
    let existing: Vec<String> =
        store.try_table_list::<ToolGrant>()?.into_iter().map(|g| g.id).collect();
    let base = next_numbered_id("grant", existing.iter().map(String::as_str));
    if attempt == 0 {
        return Ok(base);
    }
    let seq = base
        .strip_prefix("grant")
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or(1)
        .saturating_add(attempt as u64);
    Ok(format!("grant{seq}"))
}

pub fn grant_tool_access(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: GrantToolAccessReq,
) -> Result<VersionedRow<ToolGrant>, String> {
    if !caller.is_human() {
        return Err(format!(
            "permission denied: caller '{}' cannot grant tool access (requires human)",
            caller.principal
        ));
    }
    ensure_tool_grant_table(store)?;
    let principal = validate_non_empty("principal", &req.principal)?.to_string();
    let scope = validate_non_empty("scope", &req.scope)?.to_string();
    if let Some(ttl) = req.ttl_ms {
        if ttl <= 0 {
            return Err("ttl_ms must be positive when provided".into());
        }
    }
    let now = store.now_ms();
    let target = req.target.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let effect = req.effect.unwrap_or(ToolGrantEffect::Allow).as_str().to_string();
    let granted_by = caller.principal.trim().to_string();
    let reason = req.reason.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let expires_at = req.ttl_ms.map(|ttl| now.saturating_add(ttl));
    let build_rec = |id: String| ToolGrant {
        id,
        principal: principal.clone(),
        scope: scope.clone(),
        target: target.clone(),
        effect: effect.clone(),
        granted_by: granted_by.clone(),
        reason: reason.clone(),
        expires_at,
        one_shot: req.one_shot,
        revoked: false,
        created_at: now,
    };
    if let Some(raw) = req.id.as_deref() {
        let id = validate_id("grant id", raw)?.to_string();
        return store.table_put(caller, &build_rec(id), None, false);
    }
    for attempt in 0..MAX_GRANT_ALLOC_ATTEMPTS {
        let id = allocate_grant_id_candidate(store, attempt)?;
        let rec = build_rec(id.clone());
        let pre = [Precondition::TableVersion {
            table: TOOL_GRANTS_TABLE.to_string(),
            pk: SqlVal::Text(id.clone()),
            expected: 0,
        }];
        let ops = [CommitOp::table_put(&granted_by, &rec, false)?];
        match store.commit_as(caller, &pre, &ops) {
            Ok(_) => {
                return store
                    .table_get_versioned::<ToolGrant>(id.as_str())?
                    .ok_or_else(|| format!("inserted tool grant '{id}' missing after commit"));
            }
            Err(CommitError::PreconditionFailed(_)) if attempt + 1 < MAX_GRANT_ALLOC_ATTEMPTS => {
                continue;
            }
            Err(err) => return Err(String::from(err)),
        }
    }
    Err(format!(
        "exhausted {MAX_GRANT_ALLOC_ATTEMPTS} attempts allocating unique tool grant id"
    ))
}

pub fn revoke_tool_grant(store: &dyn StoreBackend, caller: &Caller, grant_id: &str) -> Result<bool, String> {
    if !caller.is_human() {
        return Err(format!(
            "permission denied: caller '{}' cannot revoke tool grants (requires human)",
            caller.principal
        ));
    }
    ensure_tool_grant_table(store)?;
    let id = validate_id("grant id", grant_id)?;
    let Some(cur) = store.table_get_versioned::<ToolGrant>(id)? else {
        return Ok(false);
    };
    if cur.revoked {
        return Ok(false);
    }
    let mut next = cur.record.clone();
    next.revoked = true;
    store.table_put(caller, &next, Some(cur.version), false)?;
    Ok(true)
}

pub fn list_active_tool_grants(
    store: &dyn StoreBackend,
    principal: Option<&str>,
    now_ms: i64,
) -> Result<Vec<VersionedRow<ToolGrant>>, String> {
    let mut query = TableQuery::new()
        .filter(Filter::eq("revoked", false))
        .order_by(OrderBy::asc("created_at"));
    if let Some(p) = principal.map(str::trim).filter(|s| !s.is_empty()) {
        query = query.filter(Filter::eq("principal", p));
    }
    let rows = store.try_table_query_versioned::<ToolGrant>(query)?;
    Ok(rows
        .into_iter()
        .filter(|r| r.expires_at.is_none_or(|exp| exp > now_ms))
        .collect())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolProjectionSpec {
    pub name: String,
    pub description: String,
    pub door_floor: DoorClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default_roles: Vec<String>,
    #[serde(default)]
    pub tier3_owner_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<Value>,
}

impl ToolProjectionSpec {
    pub fn from_func(f: &Func, plugin: Option<&str>) -> Self {
        let decl = tool_decl_from_func(f, None);
        let door_floor = DoorClass::from_slug(decl.effective_door_slug()).unwrap_or_default();
        Self {
            name: decl.name,
            description: decl.description,
            door_floor,
            plugin: plugin.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
            capabilities: Vec::new(),
            default_roles: Vec::new(),
            tier3_owner_only: false,
            schema: f.tool_schema().cloned(),
        }
    }

    pub fn with_capabilities<I, S>(mut self, caps: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.capabilities = caps.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_default_roles<I, S>(mut self, roles: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.default_roles = roles.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_tier3(mut self, tier3_owner_only: bool) -> Self {
        self.tier3_owner_only = tier3_owner_only;
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSyncReport {
    pub synced_nodes: usize,
    pub updated_tags: usize,
    pub preserved_human_tags: usize,
}

fn tool_node_body(spec: &ToolProjectionSpec) -> Value {
    json!({
        "name": spec.name.trim(),
        "description": spec.description,
        "door_floor": door_class_label(spec.door_floor),
        "tier3_owner_only": spec.tier3_owner_only,
        "plugin": spec.plugin,
        "capabilities": spec.capabilities,
        "schema": spec.schema,
    })
}

fn desired_plugin_tags(spec: &ToolProjectionSpec) -> BTreeSet<String> {
    let mut tags = BTreeSet::new();
    tags.insert(risk_tag_for_door(spec.door_floor).to_string());
    let plugin_tag = spec
        .plugin
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("builtin");
    tags.insert(format!("plugin:{}", plugin_tag.to_ascii_lowercase()));
    for cap in &spec.capabilities {
        let c = cap.trim().to_ascii_lowercase();
        if !c.is_empty() {
            tags.insert(format!("cap:{c}"));
        }
    }
    if !spec.tier3_owner_only {
        for role in &spec.default_roles {
            let r = role.trim().to_ascii_lowercase();
            if !r.is_empty() {
                tags.insert(format!("role:{r}"));
            }
        }
    } else {
        tags.insert(TIER3_OWNER_ONLY_TAG.to_string());
    }
    tags
}

/// Projects tool descriptors into `Store` (`kind = "tool"`, `tool:<name>`) and seeds default
/// `source = "plugin"` tags while preserving existing `source = "human"` overrides.
pub fn sync_tools_into_store(
    store: &dyn StoreBackend,
    caller: &Caller,
    tools: &[ToolProjectionSpec],
) -> Result<ToolSyncReport, String> {
    if !caller.is_human() && !caller.is_store() {
        return Err(format!(
            "permission denied: caller '{}' cannot sync tools into store",
            caller.principal
        ));
    }
    if !caller.is_store()
        && is_effective_multi_user_backend(store)?
        && !crate::rbac::members::is_store_owner_caller(store, &caller.principal)?
    {
        return Err(format!(
            "permission denied: non-owner caller '{}' cannot sync tools into multi-user store",
            caller.principal
        ));
    }
    let mut report = ToolSyncReport::default();

    let existing_nodes: BTreeMap<String, Node> = store
        .node_query(NodeQuery { tags: vec![TOOL_NODE_KIND.to_string()], ..Default::default() })?
        .into_iter()
        .map(|n| (n.id.clone(), n))
        .collect();
    let all_tags = store.tag_entries(None, None, Some(5000))?;
    let mut tags_by_node: BTreeMap<String, BTreeMap<String, NodeTagEntry>> = BTreeMap::new();
    for nt in all_tags {
        if nt.tag != TOOL_NODE_KIND {
            tags_by_node.entry(nt.node_id.clone()).or_default().insert(nt.tag.clone(), nt);
        }
    }

    let mut node_pre = Vec::new();
    let mut node_ops = Vec::new();
    let mut add_tool_tag_ids = Vec::new();
    let mut pending_specs = Vec::with_capacity(tools.len());
    for spec in tools {
        let name = validate_id("tool name", &spec.name)?;
        let nid = tool_node_id(name);
        let next_body = tool_node_body(spec);
        let existing_node = match existing_nodes.get(&nid) {
            Some(n) => Some(n.clone()),
            None => store.node_get(&nid)?,
        };
        let needs_put = match existing_node.as_ref() {
            Some(n) => !n.has_tag(TOOL_NODE_KIND) || n.body != next_body,
            None => true,
        };
        if needs_put {
            let is_new = existing_node.is_none();
            let missing_tool_tag =
                existing_node.as_ref().is_some_and(|n| !n.has_tag(TOOL_NODE_KIND));
            if let Some(cur) = existing_node {
                node_pre.push(Precondition::NodeVersion { id: nid.clone(), expected: cur.version });
            }
            node_ops.push(CommitOp::PutNode {
                id: Some(nid.clone()),
                tags: if is_new { vec![TOOL_NODE_KIND.to_string()] } else { Vec::new() },
                owner: caller.principal.clone(),
                body: next_body,
            });
            if missing_tool_tag {
                add_tool_tag_ids.push(nid.clone());
            }
            report.synced_nodes += 1;
        }
        pending_specs.push((nid, spec));
    }
    for nid in add_tool_tag_ids {
        node_ops.push(CommitOp::AddTags {
            id: nid,
            tags: vec![TOOL_NODE_KIND.to_string()],
            actor: caller.principal.clone(),
        });
    }
    if !node_ops.is_empty() {
        store.commit_as(caller, &node_pre, &node_ops).map_err(String::from)?;
    }

    let is_seeded_source = |src: &str| is_store_principal(src) || src == "plugin";

    for (nid, spec) in pending_specs {
        let desired = desired_plugin_tags(spec);
        let by_tag = tags_by_node.remove(&nid).unwrap_or_default();

        let has_human_risk = by_tag
            .values()
            .any(|nt| is_human_principal(&nt.source) && nt.tag.starts_with("risk:"));
        let has_human_roles = by_tag
            .values()
            .any(|nt| is_human_principal(&nt.source) && nt.tag.starts_with("role:"));

        let mut add = Vec::new();
        let mut effective_desired = BTreeSet::new();
        for tag in &desired {
            if has_human_risk && tag.starts_with("risk:") {
                continue;
            }
            if has_human_roles && tag.starts_with("role:") {
                continue;
            }
            effective_desired.insert(tag.clone());
            match by_tag.get(tag) {
                Some(cur) if is_human_principal(&cur.source) => {
                    report.preserved_human_tags += 1;
                }
                Some(cur) if is_seeded_source(&cur.source) => {}
                _ => add.push(tag.clone()),
            }
        }

        let mut remove = Vec::new();
        for cur in by_tag.values() {
            if is_human_principal(&cur.source) {
                if !effective_desired.contains(&cur.tag) {
                    report.preserved_human_tags += 1;
                }
                continue;
            }
            if is_seeded_source(&cur.source) && !effective_desired.contains(&cur.tag) {
                remove.push(cur.tag.clone());
            }
        }

        if !add.is_empty() || !remove.is_empty() {
            let mut ops = Vec::new();
            let actor = if caller.is_store() {
                STORE_PRINCIPAL.to_string()
            } else {
                caller.principal.clone()
            };
            if !remove.is_empty() {
                ops.push(CommitOp::RemoveTags {
                    id: nid.clone(),
                    tags: remove,
                    actor: actor.clone(),
                });
            }
            if !add.is_empty() {
                ops.push(CommitOp::AddTags { id: nid, tags: add, actor });
            }
            let res = store.commit_as(caller, &[], &ops).map_err(String::from)?;
            if !res.events.is_empty() {
                report.updated_tags += 1;
            }
        }
    }

    Ok(report)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveToolAccess {
    pub tool_name: String,
    pub door_floor: DoorClass,
    pub effective_door: DoorClass,
    pub tier3_owner_only: bool,
    pub disabled: bool,
    pub exposed_to_agents: bool,
    pub allowed_roles: BTreeSet<String>,
}

/// Evaluates effective tool access from immutable code/manifest baseline (`spec`) plus Store
/// `NodeTag` rows (`plugin` defaults + `human` overrides).
///
/// Guarantees:
/// - `tier3_owner_only` tools can never be exposed to non-human callers regardless of tags.
/// - `effective_door` never loosens below `spec.door_floor` unless a non-Tier-3 tool carries an
///   explicit `source = "human"` `override:allow` tag.
pub fn compile_tool_access(
    spec: &ToolProjectionSpec,
    tags: &[NodeTagEntry],
) -> EffectiveToolAccess {
    let tier3 = spec.tier3_owner_only || tags.iter().any(|t| t.tag == TIER3_OWNER_ONLY_TAG);
    let disabled =
        tags.iter().any(|t| t.tag == DISABLED_TAG || t.tag == OVERRIDE_DENY_TAG);
    if tier3 {
        return EffectiveToolAccess {
            tool_name: spec.name.clone(),
            door_floor: spec.door_floor,
            effective_door: spec.door_floor,
            tier3_owner_only: true,
            disabled,
            exposed_to_agents: false,
            allowed_roles: BTreeSet::new(),
        };
    }

    let human_override_allow = tags
        .iter()
        .any(|t| is_human_principal(&t.source) && t.tag == OVERRIDE_ALLOW_TAG);

    let mut highest_non_human_risk: Option<DoorClass> = None;
    let mut human_risk: Option<DoorClass> = None;
    for nt in tags {
        if let Some(tag_door) = door_from_risk_tag(&nt.tag) {
            if is_human_principal(&nt.source) {
                human_risk = Some(match human_risk {
                    Some(prev) if door_rank(prev) >= door_rank(tag_door) => prev,
                    _ => tag_door,
                });
            } else {
                highest_non_human_risk = Some(match highest_non_human_risk {
                    Some(prev) if door_rank(prev) >= door_rank(tag_door) => prev,
                    _ => tag_door,
                });
            }
        }
    }

    let mut effective_door = spec.door_floor;
    if let Some(d) = highest_non_human_risk {
        if door_rank(d) > door_rank(effective_door) {
            effective_door = d;
        }
    }
    if let Some(hd) = human_risk {
        if door_rank(hd) > door_rank(effective_door) || human_override_allow {
            effective_door = hd;
        }
    }

    let mut plugin_roles = BTreeSet::new();
    let mut human_roles = BTreeSet::new();
    let mut denied_roles = BTreeSet::new();
    for nt in tags {
        if let Some(r) = nt.tag.strip_prefix("role:") {
            let clean = r.trim().to_ascii_lowercase();
            if !clean.is_empty() {
                if is_human_principal(&nt.source) {
                    human_roles.insert(clean);
                } else {
                    plugin_roles.insert(clean);
                }
            }
        } else if let Some(r) = nt.tag.strip_prefix("override:deny:") {
            let clean = r.trim().to_ascii_lowercase();
            if !clean.is_empty() {
                denied_roles.insert(clean);
            }
        }
    }
    // Align live evaluation with `sync_tools_into_store`: any human `role:*` tag supersedes
    // `plugin`-seeded `role:*` defaults immediately before restart sync, and unsynced specs fall
    // back to normalized `spec.default_roles` when no `role:*` tags exist yet.
    let mut allowed_roles = if !human_roles.is_empty() {
        human_roles
    } else if !plugin_roles.is_empty() {
        plugin_roles
    } else {
        spec.default_roles
            .iter()
            .map(|r| r.trim().to_ascii_lowercase())
            .filter(|r| !r.is_empty())
            .collect()
    };
    for d in &denied_roles {
        allowed_roles.remove(d);
    }
    if disabled {
        allowed_roles.clear();
    }

    EffectiveToolAccess {
        tool_name: spec.name.clone(),
        door_floor: spec.door_floor,
        effective_door,
        tier3_owner_only: false,
        disabled,
        exposed_to_agents: !disabled && !allowed_roles.is_empty(),
        allowed_roles,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreflightRefusalCode {
    TaintedTurn,
    UntrustedProvenance,
    SharedStoreClamped,
    Tier3OwnerOnly,
    ToolDisabled,
    RoleNotAllowed,
    PolicyDenyList,
    ResourceDenied,
    PolicyAllowList,
    SkillAllowList,
    MaxDoorExceeded,
    ResourceNotAllowed,
    ExplicitDenyGrant,
    MissingElevation,
    ConfirmationRequired,
    CustomCheckFailed,
    PolicyRejected,
}

impl PreflightRefusalCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TaintedTurn => "tainted_turn",
            Self::UntrustedProvenance => "untrusted_provenance",
            Self::SharedStoreClamped => "shared_store_clamped",
            Self::Tier3OwnerOnly => "tier3_owner_only",
            Self::ToolDisabled => "tool_disabled",
            Self::RoleNotAllowed => "role_not_allowed",
            Self::PolicyDenyList => "policy_deny_list",
            Self::ResourceDenied => "resource_denied",
            Self::PolicyAllowList => "policy_allow_list",
            Self::SkillAllowList => "skill_allow_list",
            Self::MaxDoorExceeded => "max_door_exceeded",
            Self::ResourceNotAllowed => "resource_not_allowed",
            Self::ExplicitDenyGrant => "explicit_deny_grant",
            Self::MissingElevation => "missing_elevation",
            Self::ConfirmationRequired => "confirmation_required",
            Self::CustomCheckFailed => "custom_check_failed",
            Self::PolicyRejected => "policy_rejected",
        }
    }

    const fn is_escalatable(self) -> bool {
        matches!(
            self,
            Self::PolicyAllowList
                | Self::SkillAllowList
                | Self::MaxDoorExceeded
                | Self::ResourceNotAllowed
                | Self::MissingElevation
                | Self::ConfirmationRequired
        )
    }
}

/// Typed, side-effect-free verdict returned by [`would_refuse`], [`preflight_tool`], and
/// [`preflight_tools`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum PreflightVerdict {
    Allowed,
    WouldPrompt {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        power_group: Option<PowerGroup>,
    },
    WouldRefuse {
        reason: String,
        code: PreflightRefusalCode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        required_power_group: Option<PowerGroup>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        missing_elevation: Option<String>,
    },
}

impl PreflightVerdict {
    pub const fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }

    pub const fn is_would_prompt(&self) -> bool {
        matches!(self, Self::WouldPrompt { .. })
    }

    pub const fn is_refused(&self) -> bool {
        matches!(self, Self::WouldRefuse { .. })
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Allowed => None,
            Self::WouldPrompt { reason, .. } | Self::WouldRefuse { reason, .. } => Some(reason),
        }
    }

    pub fn into_result(&self) -> Result<(), String> {
        match self {
            Self::Allowed => Ok(()),
            Self::WouldPrompt { reason, .. } | Self::WouldRefuse { reason, .. } => {
                Err(reason.clone())
            }
        }
    }
}

/// Runtime context for [`ToolAccessPolicy`] evaluation (Store grants, session one-shot grants,
/// [`TrustedContext`] provenance, role tags, and catalog projection specs).
#[derive(Clone, Default)]
pub struct ToolAccessRuntime {
    pub store: Option<Arc<dyn StoreBackend>>,
    pub session_grants: Option<SessionGrantCache>,
    pub principal: String,
    pub trusted_context: Option<TrustedContext>,
    pub role: Option<String>,
    pub tool_specs: BTreeMap<String, ToolProjectionSpec>,
    pub now_ms: Option<i64>,
    pub rbac_disabled: bool,
    store_alias: Option<String>,
    store_read_only: bool,
    store_non_primary: bool,
    store_shared: bool,
}

impl ToolAccessRuntime {
    pub fn new(principal: impl Into<String>) -> Self {
        Self {
            principal: principal.into().trim().to_string(),
            ..Self::default()
        }
    }

    pub fn with_store(
        store: impl Into<Arc<dyn StoreBackend>>,
        principal: impl Into<String>,
    ) -> Self {
        Self {
            store: Some(store.into()),
            principal: principal.into().trim().to_string(),
            ..Self::default()
        }
    }

    pub fn from_trusted_context(
        store: impl Into<Arc<dyn StoreBackend>>,
        ctx: TrustedContext,
    ) -> Self {
        let principal = ctx.acting_principal().trim().to_string();
        let role = Some(ctx.effective_role().as_str().to_string());
        Self {
            store: Some(store.into()),
            principal,
            trusted_context: Some(ctx),
            role,
            ..Self::default()
        }
    }

    pub fn with_session_grants(mut self, cache: SessionGrantCache) -> Self {
        self.session_grants = Some(cache);
        self
    }

    pub fn with_trusted_context(mut self, ctx: TrustedContext) -> Self {
        if self.principal.is_empty() {
            self.principal = ctx.acting_principal().trim().to_string();
        }
        if self.role.is_none() {
            self.role = Some(ctx.effective_role().as_str().to_string());
        }
        self.trusted_context = Some(ctx);
        self
    }

    pub fn with_role(mut self, role: impl Into<String>) -> Self {
        let clean = role.into().trim().to_ascii_lowercase();
        if !clean.is_empty() {
            self.role = Some(clean);
        }
        self
    }

    pub fn with_tool_specs<I>(mut self, specs: I) -> Self
    where
        I: IntoIterator<Item = ToolProjectionSpec>,
    {
        for spec in specs {
            self.tool_specs.insert(spec.name.trim().to_string(), spec);
        }
        self
    }

    pub fn with_now_ms(mut self, now_ms: i64) -> Self {
        self.now_ms = Some(now_ms);
        self
    }

    pub fn with_rbac_enabled(mut self, enabled: bool) -> Self {
        self.rbac_disabled = !enabled;
        self
    }

    pub(crate) fn effective_store_alias(&self) -> &str {
        self.store_alias
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_STORE_ALIAS)
    }

    pub(crate) fn for_resolved_store(&self, resolved: &ResolvedTurnStore) -> Self {
        let derived_from_base = self.role.as_deref().is_some_and(|sr| {
            let clean = sr.trim().to_ascii_lowercase();
            self.trusted_context
                .as_ref()
                .is_some_and(|b| b.effective_role().as_str() == clean)
        });
        let mut next = self.clone();
        next.store = Some(resolved.store.clone());
        next.store_alias = Some(resolved.alias.clone());
        next.store_read_only = resolved.read_only
            || resolved
                .scope
                .as_ref()
                .is_some_and(|sc| !sc.allowed_write.iter().any(|a| a == &resolved.alias));
        next.store_non_primary = !resolved.primary;
        next.store_shared = !resolved.primary
            || resolved
                .scope
                .as_ref()
                .is_some_and(|sc| sc.origin_profile.trim() != "personal");
        next.principal = resolved.caller.principal.trim().to_string();
        next.trusted_context =
            resolve_turn_trusted_context(resolved, self.trusted_context.as_ref());
        if !resolved.primary {
            next.role = resolved
                .role
                .as_deref()
                .map(|r| r.trim().to_ascii_lowercase())
                .or_else(|| {
                    next.trusted_context
                        .as_ref()
                        .map(|c| c.effective_role().as_str().to_string())
                });
        } else if derived_from_base {
            next.role = next
                .trusted_context
                .as_ref()
                .map(|c| c.effective_role().as_str().to_string());
        } else if next.role.is_none() {
            next.role = resolved.role.as_deref().map(|r| r.trim().to_ascii_lowercase());
        }
        next
    }

    fn resolve_for_turn_inner(&self, ctx: Option<&Context>) -> Result<(Self, bool), String> {
        let Some(c) = ctx else {
            return Ok((self.clone(), false));
        };
        let trusted = c.trusted();
        let _ = parse_trusted_stores_map(Some(&trusted))?;
        let has_turn_store = trusted.get(TRUSTED_TURN_STORE).is_some_and(|v| !v.is_null());
        let has_binding = context_has_store_binding(c);
        if !has_turn_store && !has_binding {
            return Ok((self.clone(), false));
        }
        let trust = classify_turn_store_trust(&trusted);
        if self.store.is_none() && !has_binding {
            let scope = turn_store_scope_from_trusted(&trusted)?;
            let mut next = self.clone();
            if let Some(ref sc) = scope {
                check_turn_store_access(
                    &sc.origin_alias,
                    Some(sc),
                    Some(&trusted),
                    false,
                    StoreAccessKind::Read,
                )?;
                next.store_alias = Some(sc.origin_alias.clone());
            }
            next.store_shared = !trust.is_personal_primary();
            return Ok((next, false));
        }
        let fallback_caller = Caller::raw(self.effective_principal());
        let resolved = resolve_turn_store(
            Some(c),
            None,
            self.store.as_ref(),
            &fallback_caller,
            StoreAccessKind::Read,
        )?;
        let mut next = self.for_resolved_store(&resolved);
        next.store_shared |= !trust.is_personal_primary();
        Ok((next, true))
    }

    /// Resolves this runtime against `ctx`'s active `TurnStoreScope` and Store binding
    /// (`AttachedStore`, `StoreRouter`, or `trusted["stores"]`), preserving `self` verbatim when
    /// no turn scope or Store binding is installed.
    pub fn resolve_for_turn(&self, ctx: Option<&Context>) -> Result<Self, String> {
        self.resolve_for_turn_inner(ctx).map(|(rt, _)| rt)
    }

    fn live_trusted_context(&self, refreshed: bool) -> Option<TrustedContext> {
        if refreshed {
            self.trusted_context.clone()
        } else {
            self.resolved_trusted_context_local()
        }
    }

    fn resolved_trusted_context_local(&self) -> Option<TrustedContext> {
        match self.store.as_ref() {
            Some(store) => crate::rbac::members::refresh_trusted_context_for_store(
                store.as_ref(),
                self.trusted_context.as_ref(),
                self.effective_principal(),
            ),
            None => self.trusted_context.clone(),
        }
    }

    /// Resolves the active [`TrustedContext`] dynamically against `store_members` and any active
    /// turn-scoped [`Context`] when attached.
    pub fn resolved_trusted_context(&self) -> Option<TrustedContext> {
        if let Some(active) = current_tool_auth_context() {
            return match self.resolve_for_turn_inner(Some(&active)) {
                Ok((rt, refreshed)) => rt.live_trusted_context(refreshed),
                Err(_) => {
                    let act = self.effective_principal();
                    let empty = crate::rbac::TenancyMode::MultiUser {
                        owners: BTreeSet::new(),
                        members: BTreeMap::new(),
                    };
                    Some(TrustedContext::for_turn(act, act, None, true, empty))
                }
            };
        }
        self.resolved_trusted_context_local()
    }

    fn has_active_roster_admin_elevation_with(
        &self,
        tool_name: &str,
        ctx: Option<&TrustedContext>,
    ) -> bool {
        let (Some(store), Some(ctx)) = (self.store.as_ref(), ctx) else {
            return false;
        };
        if !ctx.has_owner_provenance() || ctx.provenance() != InstructionProvenance::Directive {
            return false;
        }
        let now_ms = self.effective_now_ms();
        store
            .try_table_query::<Elevation>(
                TableQuery::new()
                    .filter(Filter::eq("principal", ctx.acting_principal()))
                    .filter(Filter::eq("status", "active"))
                    .filter(Filter::eq("power_group", PowerGroup::RosterAdmin.as_key())),
            )
            .ok()
            .is_some_and(|rows| {
                rows.iter()
                    .any(|el| el.matches_context(ctx, now_ms) && el.covers_tool(tool_name))
            })
    }

    pub(crate) fn effective_principal(&self) -> &str {
        self.trusted_context
            .as_ref()
            .map(TrustedContext::acting_principal)
            .filter(|s| !s.is_empty())
            .unwrap_or(self.principal.as_str())
    }

    fn effective_now_ms(&self) -> i64 {
        self.now_ms
            .or_else(|| self.store.as_ref().map(|s| s.now_ms()))
            .unwrap_or(0)
    }

    fn is_owner_human_with(&self, ctx: Option<&TrustedContext>) -> bool {
        if let Some(ctx) = ctx {
            return ctx.is_owner_directive();
        }
        let p = self.effective_principal();
        if !is_human_principal(p) {
            return false;
        }
        match self.store.as_ref() {
            Some(s) => match is_multi_user_backend(s.as_ref()) {
                Ok(false) => true,
                Ok(true) => {
                    crate::rbac::members::is_store_owner_caller(s.as_ref(), p).unwrap_or(false)
                }
                Err(_) => false,
            },
            None => true,
        }
    }

    pub(crate) fn is_untrusted_provenance(&self) -> bool {
        self.resolved_trusted_context()
            .is_some_and(|c| c.provenance() == InstructionProvenance::UntrustedData)
    }

    fn effective_role_lc_with(&self, resolved: Option<&TrustedContext>) -> Option<String> {
        if resolved.is_some_and(|c| c.provenance() == InstructionProvenance::UntrustedData) {
            return Some("guest".to_string());
        }
        let static_role = self.role.as_deref().map(|r| r.trim().to_ascii_lowercase()).filter(|r| !r.is_empty());
        let derived_from_base = static_role.as_deref().is_some_and(|sr| {
            self.trusted_context.as_ref().is_some_and(|b| b.effective_role().as_str() == sr)
        });
        if derived_from_base {
            if let Some(r) = resolved {
                return Some(r.effective_role().as_str().to_string());
            }
        }
        static_role.or_else(|| resolved.map(|c| c.effective_role().as_str().to_string()))
    }

    pub(crate) fn effective_role_lc(&self) -> Option<String> {
        self.effective_role_lc_with(self.resolved_trusted_context().as_ref())
    }

    fn has_store_or_session_grants(&self) -> bool {
        self.store.is_some() || self.session_grants.is_some()
    }

    /// Builds a live [`RuntimeAllowFn`] backed by the exact same evaluator used in dry-run
    /// preflight (`consume_one_shot = true`).
    pub fn runtime_allow_fn(&self) -> Option<RuntimeAllowFn> {
        if !self.has_store_or_session_grants() {
            return None;
        }
        let store = self.store.clone();
        let session_grants = self.session_grants.clone();
        let alias = self.effective_store_alias().to_string();
        let ctx = self.trusted_context.clone();
        let principal = self.effective_principal().to_string();
        let fixed_now = self.now_ms;
        Some(Arc::new(move |q: &RuntimeGrantQuery<'_>| {
            eval_scoped_rbac_runtime_allow(
                store.as_ref(),
                session_grants.as_ref().map(|c| (c, alias.as_str())),
                ctx.as_ref(),
                &principal,
                fixed_now,
                q,
                true,
            )
        }))
    }

    fn describe_missing_elevation(&self, group: &PowerGroup, tool_name: &str) -> String {
        let Some(store) = self.store.as_ref() else {
            return group.as_key();
        };
        let Some(ctx) = self.resolved_trusted_context_local() else {
            return group.as_key();
        };
        let now_ms = self.effective_now_ms();
        let group_key = group.as_key();
        if let Ok(rows) = store.try_table_query::<Elevation>(
            TableQuery::new()
                .filter(Filter::eq("principal", ctx.acting_principal()))
                .filter(Filter::eq("status", "active"))
                .filter(Filter::eq("power_group", group_key.as_str())),
        ) {
            if rows
                .iter()
                .any(|el| el.matches_context(&ctx, now_ms) && !el.covers_tool(tool_name))
            {
                return format!("{group_key}:{tool_name}");
            }
        }
        group_key
    }
}

/// Composable tool policy combining [`ToolPolicy`] with [`ToolAccessRuntime`]
/// (Store catalog tags, `ToolGrant`s, `TrustedContext`, and `Elevation`s) so live enforcement and
/// dry-run preflight share a single evaluation path.
#[derive(Clone, Default)]
pub struct ToolAccessPolicy {
    pub policy: ToolPolicy,
    pub runtime: ToolAccessRuntime,
    pub doors: BTreeMap<String, DoorClass>,
}

impl ToolAccessPolicy {
    pub fn new(policy: ToolPolicy, runtime: ToolAccessRuntime) -> Self {
        Self {
            policy,
            runtime,
            doors: BTreeMap::new(),
        }
    }

    pub fn with_doors(mut self, doors: BTreeMap<String, DoorClass>) -> Self {
        self.doors = doors;
        self
    }

    pub fn with_door(mut self, tool: impl Into<String>, door: DoorClass) -> Self {
        self.doors.insert(tool.into().trim().to_string(), door);
        self
    }

    /// Returns a [`ToolPolicy`] wired with [`ToolAccessRuntime::runtime_allow_fn`] when
    /// `self.policy.runtime_allow` is not already set.
    pub fn effective_tool_policy(&self) -> ToolPolicy {
        let mut pol = self.policy.clone();
        if pol.runtime_allow.is_none() {
            if let Some(rt) = self.runtime.runtime_allow_fn() {
                pol.runtime_allow = Some(rt);
            }
        }
        pol
    }

    pub(crate) fn for_resolved_store(&self, resolved: &ResolvedTurnStore) -> Self {
        let mut policy = self.policy.clone();
        let matches_active_default = match resolved.scope.as_ref() {
            Some(sc) => sc.origin_alias == resolved.alias,
            None => resolved.primary,
        };
        if !matches_active_default {
            policy.runtime_allow = None;
        }
        let runtime = self.runtime.for_resolved_store(resolved);
        if runtime.store_non_primary || runtime.store_shared {
            policy.auto_mode_telemetry = None;
        }
        Self {
            policy,
            runtime,
            doors: self.doors.clone(),
        }
    }

    fn spec_plugin_for(&self, name: &str) -> Option<&str> {
        self.runtime
            .tool_specs
            .get(name)
            .and_then(|s| s.plugin.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    fn check_shared_turn_call(&self, ctx: &Context, call: &ToolCall) -> Result<(), String> {
        let registered = ctx.funcs.iter().any(|f| f.is_tool() && f.name == call.name);
        let spec_plugin = self.spec_plugin_for(&call.name);
        if registered {
            check_shared_turn_tool_call_in_ctx(ctx, &call.name, &call.args)?;
            if let Some(plugin) = spec_plugin {
                check_shared_turn_tool_call(&ctx.trusted(), &call.name, Some(plugin), &call.args)?;
            }
            Ok(())
        } else {
            check_shared_turn_tool_call(&ctx.trusted(), &call.name, spec_plugin, &call.args)
        }
    }

    fn is_shared_turn_allowed(
        &self,
        ctx: &Context,
        trust: &TurnStoreTrust,
        name: &str,
    ) -> bool {
        if !trust.is_host_clamped() {
            return true;
        }
        let registered = ctx.funcs.iter().any(|f| f.is_tool() && f.name == name);
        let spec_plugin = self.spec_plugin_for(name);
        if registered {
            is_shared_turn_tool_allowed_in_ctx(ctx, name)
                && spec_plugin.is_none_or(|p| is_shared_turn_tool_allowed(trust, name, Some(p)))
        } else {
            is_shared_turn_tool_allowed(trust, name, spec_plugin)
        }
    }

    fn resolve_for_active_turn(&self) -> Result<(Self, bool), String> {
        let active = current_tool_auth_context();
        let Some(c) = active.as_deref() else {
            return Ok((self.clone(), false));
        };
        let (runtime, refreshed) = self.runtime.resolve_for_turn_inner(Some(c))?;
        Ok((
            Self {
                policy: self.policy.clone(),
                runtime,
                doors: self.doors.clone(),
            },
            refreshed,
        ))
    }

    pub(crate) async fn preflight_call_scoped(
        &self,
        app: &State,
        call: &ToolCall,
    ) -> PreflightVerdict {
        let door = self.resolve_door_for_local(call);
        self.evaluate_call_scoped(app, call, door, EvalMode::DryRun, false).await
    }

    fn resolve_door_for_local(&self, call: &ToolCall) -> DoorClass {
        if let Some(d) = self.doors.get(&call.name).copied() {
            return d;
        }
        if let Some(spec) = self.runtime.tool_specs.get(&call.name) {
            return spec.door_floor;
        }
        if let Some(store) = self.runtime.store.as_ref() {
            if let Ok(Some(node)) = store.node_get(&tool_node_id(&call.name)) {
                if let Some(raw) = node.body["door_floor"].as_str() {
                    if let Ok(d) = crate::policy::parse_door_class_strict(raw) {
                        return d;
                    }
                }
            }
        }
        DoorClass::TwoWay
    }

    /// Resolves the [`DoorClass`] for `call` from explicit overrides, catalog specs, or Store
    /// `tool:<name>` projection (defaulting to [`DoorClass::TwoWay`]).
    pub fn resolve_door_for(&self, call: &ToolCall) -> DoorClass {
        match self.resolve_for_active_turn() {
            Ok((scoped, _)) => scoped.resolve_door_for_local(call),
            Err(_) => self
                .doors
                .get(&call.name)
                .copied()
                .or_else(|| self.runtime.tool_specs.get(&call.name).map(|s| s.door_floor))
                .unwrap_or(DoorClass::TwoWay),
        }
    }

    /// Enforces the full policy (catalog tags + provenance + `ToolPolicy::check_call_with_door` +
    /// runtime `ToolGrant`/`Elevation`s + `confirm_one_way`).
    pub async fn check_call_live(
        &self,
        app: &State,
        call: &ToolCall,
        door: DoorClass,
    ) -> Result<(), String> {
        match self.evaluate_call_inner(app, call, door, EvalMode::Live).await {
            PreflightVerdict::Allowed => Ok(()),
            PreflightVerdict::WouldPrompt { reason, .. }
            | PreflightVerdict::WouldRefuse { reason, .. } => Err(reason),
        }
    }

    /// Evaluates `call` purely and without side effects (no `GetInput`, no `Store` writes, no
    /// `Audit` events, and no consumption of `allow_once` session grants).
    pub async fn preflight_tool(
        &self,
        app: &State,
        call: &ToolCall,
        door: DoorClass,
    ) -> PreflightVerdict {
        self.evaluate_call_inner(app, call, door, EvalMode::DryRun).await
    }

    /// Alias for [`Self::preflight_tool`] returning a typed [`PreflightVerdict`].
    pub async fn would_refuse(
        &self,
        app: &State,
        call: &ToolCall,
        door: DoorClass,
    ) -> PreflightVerdict {
        self.preflight_tool(app, call, door).await
    }

    /// Evaluates `call` using [`Self::resolve_door_for`] without side effects.
    pub async fn preflight_call(&self, app: &State, call: &ToolCall) -> PreflightVerdict {
        let door = self.resolve_door_for(call);
        self.preflight_tool(app, call, door).await
    }

    /// Evaluates a batch of `(ToolCall, DoorClass)` pairs without side effects.
    pub async fn preflight_tools(
        &self,
        app: &State,
        calls: &[(ToolCall, DoorClass)],
    ) -> Vec<PreflightVerdict> {
        let mut out = Vec::with_capacity(calls.len());
        for (call, door) in calls {
            out.push(self.preflight_tool(app, call, *door).await);
        }
        out
    }

    async fn evaluate_call_inner(
        &self,
        app: &State,
        call: &ToolCall,
        door: DoorClass,
        mode: EvalMode,
    ) -> PreflightVerdict {
        if let Some(active) = current_tool_auth_context() {
            if let Err(reason) = self.check_shared_turn_call(&active, call) {
                return shared_store_refusal(&call.name, &reason);
            }
        }
        let (scoped, refreshed) = match self.resolve_for_active_turn() {
            Ok(pair) => pair,
            Err(reason) => {
                return PreflightVerdict::WouldRefuse {
                    reason,
                    code: PreflightRefusalCode::PolicyRejected,
                    required_power_group: PowerGroup::required_for_tool(&call.name),
                    missing_elevation: None,
                };
            }
        };
        scoped.evaluate_call_scoped(app, call, door, mode, refreshed).await
    }

    async fn evaluate_call_scoped(
        &self,
        app: &State,
        call: &ToolCall,
        door: DoorClass,
        mode: EvalMode,
        ctx_refreshed: bool,
    ) -> PreflightVerdict {
        let active_ctx = current_tool_auth_context();
        if let Some(ref c) = active_ctx {
            if let Err(reason) = self.check_shared_turn_call(c, call) {
                return shared_store_refusal(&call.name, &reason);
            }
        }
        let required_power_group = PowerGroup::required_for_tool(&call.name);
        let live_ctx = self.runtime.live_trusted_context(ctx_refreshed);
        let is_owner = self.runtime.is_owner_human_with(live_ctx.as_ref());
        let (effective_door, catalog_refusal) =
            self.evaluate_catalog_gate_ctx(call, door, live_ctx.as_ref(), is_owner);
        if let Some(refusal) = catalog_refusal {
            return refusal;
        }

        if live_ctx
            .as_ref()
            .is_some_and(|c| c.provenance() == InstructionProvenance::UntrustedData)
            && effective_door != DoorClass::Read
            && call.name != "return_output"
        {
            return PreflightVerdict::WouldRefuse {
                reason: format!(
                    "untrusted data provenance restricts '{}' ({}) to read-only tools",
                    call.name,
                    effective_door.as_str()
                ),
                code: PreflightRefusalCode::UntrustedProvenance,
                required_power_group,
                missing_elevation: None,
            };
        }

        // Explicit persisted `ToolGrant::Deny` always wins even when `ToolPolicy` statically
        // allows the tool (e.g. Read/TwoWay defaults or `one_way_allow`).
        if let Some(store) = self.runtime.store.as_ref() {
            let principal = self.runtime.effective_principal();
            let deny_reason = match active_grants_for_principal(
                store.as_ref(),
                principal,
                self.runtime.effective_now_ms(),
            ) {
                Ok(rows) => {
                    let resources = extract_tool_resource_accesses(call);
                    let check = |resource| {
                        let q = RuntimeGrantQuery { app, call, door: effective_door, resource };
                        check_explicit_deny_in_grants(&rows, principal, &q)
                    };
                    if resources.is_empty() {
                        check(None)
                    } else {
                        resources.iter().find_map(|res| check(Some(res)))
                    }
                }
                Err(err) => Some(format!(
                    "failed to query active tool grants (fail closed): {err}"
                )),
            };
            if let Some(reason) = deny_reason {
                return PreflightVerdict::WouldRefuse {
                    reason,
                    code: PreflightRefusalCode::ExplicitDenyGrant,
                    required_power_group,
                    missing_elevation: None,
                };
            }
        }

        let cross_store_src = if effective_door == DoorClass::OneWay
            && call.name != "return_output"
            && !is_cross_store_one_way_confirmed()
        {
            resolve_cross_store_read_source(app, active_ctx.as_deref(), None, None).await
        } else {
            None
        };
        let cs_blocks_without_confirm =
            cross_store_src.is_some() && self.policy.confirm_one_way.is_none();
        let diag: Arc<Mutex<Option<RuntimeAllowEval>>> = Arc::new(Mutex::new(None));
        let runtime_allow = self.build_diagnostic_runtime_allow(
            mode == EvalMode::Live && !cs_blocks_without_confirm,
            diag.clone(),
            live_ctx.clone(),
        );

        let mut pol = self.policy.clone();
        if runtime_allow.is_some() {
            pol.runtime_allow = runtime_allow;
        }
        if pol.auto_mode_telemetry.is_some()
            && (self.runtime.store_non_primary
                || self.runtime.store_shared
                || active_ctx.as_deref().is_some_and(should_suppress_auto_mode_telemetry))
        {
            pol.auto_mode_telemetry = None;
        }
        let ro_auto_mode_requires_confirm =
            self.policy.enabled && self.runtime.store_read_only && self.policy.auto_mode.enabled;
        if mode == EvalMode::DryRun || cross_store_src.is_some() {
            // Never trigger interactive confirmation hooks or AutoMode judge calls during a dry-run
            // preflight; cross-store-read OneWay confirmation runs explicitly once below.
            pol.confirm_one_way = None;
            pol.require_one_way_confirmation = false;
            pol.auto_mode.enabled = false;
            pol.auto_mode_judge = None;
            pol.auto_mode_telemetry = None;
        } else if ro_auto_mode_requires_confirm {
            // AutoMode writes durable policy_audit rows/DDL and must not mutate a read-only Store;
            // fall back fail-closed to explicit confirmation instead of auditing or auto-allowing.
            pol.auto_mode.enabled = false;
            pol.auto_mode_judge = None;
            pol.auto_mode_telemetry = None;
            pol.require_one_way_confirmation = true;
        }

        let res = if mode == EvalMode::Live {
            pol.check_call_with_door_and_runtime(app, call, effective_door, Some(&self.runtime))
                .await
        } else {
            pol.check_call_with_door(app, call, effective_door).await
        };
        let recorded = lock_or_recover(&diag).clone();

        match res {
            Ok(()) => {
                if let Some(ref src) = cross_store_src {
                    if mode == EvalMode::Live {
                        return match confirm_cross_store_one_way(
                            self.policy.confirm_one_way.as_ref(),
                            call,
                            effective_door,
                            src,
                        )
                        .await
                        {
                            Ok(()) => PreflightVerdict::Allowed,
                            Err(reason) => PreflightVerdict::WouldRefuse {
                                reason,
                                code: PreflightRefusalCode::ConfirmationRequired,
                                required_power_group,
                                missing_elevation: None,
                            },
                        };
                    }
                    let reason = cross_store_read_one_way_reason(&call.name, src);
                    return if self.policy.confirm_one_way.is_some() {
                        PreflightVerdict::WouldPrompt {
                            reason,
                            power_group: required_power_group,
                        }
                    } else {
                        PreflightVerdict::WouldRefuse {
                            reason,
                            code: PreflightRefusalCode::ConfirmationRequired,
                            required_power_group,
                            missing_elevation: None,
                        }
                    };
                }
                if mode == EvalMode::Live {
                    return PreflightVerdict::Allowed;
                }
                let is_exempt = self.policy.exempt.iter().any(|e| e == &call.name);
                let one_way_ok = is_policy_one_way_allowed(&self.policy, &call.name);
                let granted_by_runtime = matches!(recorded, Some(RuntimeAllowEval::Allowed));
                if effective_door == DoorClass::OneWay
                    && !is_exempt
                    && !one_way_ok
                    && !granted_by_runtime
                {
                    if self.policy.confirm_one_way.is_some() {
                        return PreflightVerdict::WouldPrompt {
                            reason: format!(
                                "one-way door tool '{}' requires interactive confirmation",
                                call.name
                            ),
                            power_group: required_power_group,
                        };
                    }
                    if self.policy.require_one_way_confirmation || ro_auto_mode_requires_confirm {
                        let missing_elevation = required_power_group
                            .as_ref()
                            .map(|pg| self.runtime.describe_missing_elevation(pg, &call.name));
                        return PreflightVerdict::WouldRefuse {
                            reason: format!(
                                "one-way door tool '{}' requires explicit confirmation or policy allow",
                                call.name
                            ),
                            code: PreflightRefusalCode::ConfirmationRequired,
                            required_power_group,
                            missing_elevation,
                        };
                    }
                }
                PreflightVerdict::Allowed
            }
            Err(err) => {
                if mode == EvalMode::Live {
                    return PreflightVerdict::WouldRefuse {
                        reason: err,
                        code: PreflightRefusalCode::PolicyRejected,
                        required_power_group,
                        missing_elevation: None,
                    };
                }
                let code = classify_refusal_code(
                    app,
                    &self.policy,
                    &call.name,
                    &err,
                    recorded.as_ref(),
                );
                let missing_elevation = if code.is_escalatable() {
                    required_power_group
                        .as_ref()
                        .map(|pg| self.runtime.describe_missing_elevation(pg, &call.name))
                } else {
                    None
                };
                PreflightVerdict::WouldRefuse {
                    reason: err,
                    code,
                    required_power_group,
                    missing_elevation,
                }
            }
        }
    }

    fn evaluate_catalog_gate_ctx(
        &self,
        call: &ToolCall,
        caller_door: DoorClass,
        live_ctx: Option<&TrustedContext>,
        is_owner: bool,
    ) -> (DoorClass, Option<PreflightVerdict>) {
        let nid = tool_node_id(&call.name);
        let store = self.runtime.store.as_ref();
        let store_node = store.and_then(|s| s.node_get(&nid).ok().flatten());
        let tags: Vec<NodeTagEntry> = store
            .and_then(|s| s.tag_entries(Some(nid.as_str()), None, None).ok())
            .unwrap_or_default();
        self.evaluate_catalog_gate_with(call, caller_door, store_node.as_ref(), &tags, live_ctx, is_owner)
    }

    fn evaluate_catalog_gate_with(
        &self,
        call: &ToolCall,
        caller_door: DoorClass,
        store_node: Option<&Node>,
        tags: &[NodeTagEntry],
        live_ctx: Option<&TrustedContext>,
        is_owner: bool,
    ) -> (DoorClass, Option<PreflightVerdict>) {
        let required_power_group = PowerGroup::required_for_tool(&call.name);

        let spec = self.runtime.tool_specs.get(&call.name).cloned().or_else(|| {
            store_node.map(|node| {
                let door_floor = node.body["door_floor"]
                    .as_str()
                    .and_then(|s| crate::policy::parse_door_class_strict(s).ok())
                    .unwrap_or(caller_door);
                ToolProjectionSpec {
                    name: call.name.clone(),
                    description: node.body["description"].as_str().unwrap_or("").to_string(),
                    door_floor,
                    plugin: node.body["plugin"].as_str().map(str::to_string),
                    capabilities: Vec::new(),
                    default_roles: Vec::new(),
                    tier3_owner_only: node.body["tier3_owner_only"].as_bool() == Some(true),
                    schema: None,
                }
            })
        });

        let roster_tier3 = is_roster_admin_tier3_tool(&call.name);
        let roster_elev_active =
            roster_tier3 && self.runtime.has_active_roster_admin_elevation_with(&call.name, live_ctx);
        let roster_bypass = self.runtime.rbac_disabled && roster_tier3;

        let Some(spec) = spec else {
            // `store_node` is guaranteed `None` here, so no persisted `tool:<name>` node exists.
            if !is_owner
                && !roster_bypass
                && !roster_elev_active
                && roster_tier3
            {
                let eff_door = if door_rank(DoorClass::OneWay) > door_rank(caller_door) {
                    DoorClass::OneWay
                } else {
                    caller_door
                };
                return (
                    eff_door,
                    Some(PreflightVerdict::WouldRefuse {
                        reason: format!(
                            "Tier 3 owner-only tool '{}' cannot be invoked by non-owner '{}'",
                            call.name,
                            self.runtime.effective_principal()
                        ),
                        code: PreflightRefusalCode::Tier3OwnerOnly,
                        required_power_group,
                        missing_elevation: None,
                    }),
                );
            }
            return (caller_door, None);
        };

        let eff = compile_tool_access(&spec, tags);
        let effective_door = if door_rank(eff.effective_door) > door_rank(caller_door) {
            eff.effective_door
        } else {
            caller_door
        };

        if (eff.tier3_owner_only || roster_tier3)
            && !is_owner
            && !(roster_tier3 && (roster_bypass || roster_elev_active))
        {
            return (
                effective_door,
                Some(PreflightVerdict::WouldRefuse {
                    reason: format!(
                        "Tier 3 owner-only tool '{}' cannot be invoked by non-owner '{}'",
                        call.name,
                        self.runtime.effective_principal()
                    ),
                    code: PreflightRefusalCode::Tier3OwnerOnly,
                    required_power_group,
                    missing_elevation: None,
                }),
            );
        }
        if eff.disabled {
            return (
                effective_door,
                Some(PreflightVerdict::WouldRefuse {
                    reason: format!("tool '{}' is disabled by catalog policy", call.name),
                    code: PreflightRefusalCode::ToolDisabled,
                    required_power_group,
                    missing_elevation: None,
                }),
            );
        }
        let has_role_policy = !spec.default_roles.is_empty()
            || tags
                .iter()
                .any(|t| t.tag.starts_with("role:") || t.tag.starts_with("override:deny:"));
        if has_role_policy && !is_owner {
            if let Some(role) = self.runtime.effective_role_lc_with(live_ctx) {
                if !eff.allowed_roles.contains(&role) {
                    return (
                        effective_door,
                        Some(PreflightVerdict::WouldRefuse {
                            reason: format!(
                                "role '{}' is not allowed to invoke tool '{}'",
                                role, call.name
                            ),
                            code: PreflightRefusalCode::RoleNotAllowed,
                            required_power_group,
                            missing_elevation: None,
                        }),
                    );
                }
            }
        }
        (effective_door, None)
    }

    fn build_diagnostic_runtime_allow(
        &self,
        consume_one_shot: bool,
        diag: Arc<Mutex<Option<RuntimeAllowEval>>>,
        live_ctx: Option<TrustedContext>,
    ) -> Option<RuntimeAllowFn> {
        let ext = self.policy.runtime_allow.clone();
        if !self.runtime.has_store_or_session_grants() {
            return ext.map(|f| {
                Arc::new(move |q: &RuntimeGrantQuery<'_>| {
                    let ok = f(q);
                    *lock_or_recover(&diag) = Some(if ok {
                        RuntimeAllowEval::Allowed
                    } else {
                        RuntimeAllowEval::Denied {
                            kind: RuntimeAllowDenialKind::NoActiveGrantOrElevation,
                            reason: format!("runtime_allow denied '{}'", q.call.name),
                        }
                    });
                    ok
                }) as RuntimeAllowFn
            });
        }
        let store = self.runtime.store.clone();
        let session_grants = self.runtime.session_grants.clone();
        let alias = self.runtime.effective_store_alias().to_string();
        let principal = self.runtime.effective_principal().to_string();
        let fixed_now = self.runtime.now_ms;
        Some(Arc::new(move |q: &RuntimeGrantQuery<'_>| {
            let now_ms = fixed_now
                .or_else(|| store.as_ref().map(|s| s.now_ms()))
                .unwrap_or(0);
            let res = eval_rbac_runtime_allow_at(
                store.as_deref(),
                session_grants.as_ref().map(|c| (c, alias.as_str())),
                live_ctx.as_ref(),
                &principal,
                q,
                now_ms,
                consume_one_shot,
            );
            let allowed = match &res {
                RuntimeAllowEval::Allowed => true,
                RuntimeAllowEval::Denied {
                    kind: RuntimeAllowDenialKind::NoActiveGrantOrElevation,
                    ..
                } => ext.as_ref().is_some_and(|f| f(q)),
                RuntimeAllowEval::Denied { .. } => false,
            };
            let recorded = if allowed {
                RuntimeAllowEval::Allowed
            } else {
                res
            };
            *lock_or_recover(&diag) = Some(recorded);
            allowed
        }))
    }
}

impl TurnToolAuthorizer for ToolAccessPolicy {
    fn filter_tool_names(
        &self,
        state: &State,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        let active_ctx = current_tool_auth_context();
        let Ok((scoped, refreshed)) = self.resolve_for_active_turn() else {
            return Some(Vec::new());
        };
        let mut candidate_doors: BTreeMap<String, DoorClass> = doors.clone();
        for spec in &state.tool_specs {
            if let Some(name) = spec["name"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                candidate_doors.entry(name.to_string()).or_default();
            }
        }
        if let Some(ref c) = active_ctx {
            let trust = classify_turn_store_trust(&c.trusted());
            if trust.is_host_clamped() {
                candidate_doors.retain(|name, _| scoped.is_shared_turn_allowed(c, &trust, name));
                if candidate_doors.is_empty() {
                    return Some(Vec::new());
                }
            }
        }
        let store = scoped.runtime.store.as_deref();
        let prefetched = store.map(|s| prefetch_tool_catalog(s, candidate_doors.keys()));
        let principal = scoped.runtime.effective_principal();
        let live_ctx = scoped.runtime.live_trusted_context(refreshed);
        let is_owner = scoped.runtime.is_owner_human_with(live_ctx.as_ref());
        let is_untrusted = live_ctx
            .as_ref()
            .is_some_and(|c| c.provenance() == InstructionProvenance::UntrustedData);
        let is_tainted = is_effectively_tainted(state);
        let mut active_grants: Option<Result<Vec<VersionedRow<ToolGrant>>, String>> = None;
        let mut effective_doors = BTreeMap::new();
        for (name, caller_door) in candidate_doors {
            let call = ToolCall {
                id: String::new(),
                name: name.clone(),
                args: Value::Null,
                signature: None,
            };
            let (effective_door, catalog_refusal) = match prefetched
                .as_ref()
                .and_then(|map| map.get(&tool_node_id(&name)))
            {
                Some((node, tags)) => {
                    scoped.evaluate_catalog_gate_with(&call, caller_door, node.as_ref(), tags, live_ctx.as_ref(), is_owner)
                }
                None => scoped.evaluate_catalog_gate_ctx(&call, caller_door, live_ctx.as_ref(), is_owner),
            };
            if catalog_refusal.is_some() {
                continue;
            }
            if (is_tainted || is_untrusted)
                && effective_door != DoorClass::Read
                && name != "return_output"
            {
                continue;
            }
            if let Some(store) = store {
                let q = RuntimeGrantQuery {
                    app: state,
                    call: &call,
                    door: effective_door,
                    resource: None,
                };
                let grants = active_grants.get_or_insert_with(|| {
                    active_grants_for_principal(store, principal, scoped.runtime.effective_now_ms())
                });
                let denied = match grants {
                    Ok(rows) => check_explicit_deny_in_grants(rows, principal, &q).is_some(),
                    Err(_) => true,
                };
                if denied {
                    continue;
                }
            }
            effective_doors.insert(name.clone(), effective_door);
        }
        let allowed = scoped
            .effective_tool_policy()
            .filter_tool_names_with_doors(state, &effective_doors)
            .map(|names| names.into_iter().filter(|n| effective_doors.contains_key(n)).collect())
            .unwrap_or_else(|| effective_doors.keys().cloned().collect());
        Some(allowed)
    }

    fn filter_visible_tool_names(
        &self,
        state: &State,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        let authorized = self.filter_tool_names(state, doors)?;
        if authorized.is_empty() {
            return Some(Vec::new());
        }
        let authorized_doors: BTreeMap<String, DoorClass> = authorized
            .iter()
            .map(|n| (n.clone(), doors.get(n).copied().unwrap_or_default()))
            .collect();
        let visible = self
            .effective_tool_policy()
            .filter_visible_tool_names_with_doors(state, &authorized_doors)
            .unwrap_or(authorized);
        Some(visible)
    }

    fn check_call<'a>(
        &'a self,
        state: &'a State,
        call: &'a ToolCall,
        door: DoorClass,
    ) -> impromptu_core::RefFut<'a, Result<(), String>> {
        Box::pin(self.check_call_live(state, call, door))
    }

    fn check_call_dry_run<'a>(
        &'a self,
        state: &'a State,
        call: &'a ToolCall,
        door: DoorClass,
    ) -> impromptu_core::RefFut<'a, Result<(), String>> {
        Box::pin(async move {
            match self.would_refuse(state, call, door).await {
                PreflightVerdict::Allowed => Ok(()),
                PreflightVerdict::WouldRefuse { reason, .. }
                | PreflightVerdict::WouldPrompt { reason, .. } => Err(reason),
            }
        })
    }
}

fn prefetch_tool_catalog<'a>(
    store: &dyn StoreBackend,
    names: impl Iterator<Item = &'a String>,
) -> BTreeMap<String, (Option<Node>, Vec<NodeTagEntry>)> {
    let unique: BTreeSet<String> = names.map(|n| tool_node_id(n)).collect();
    let nids: Vec<String> = unique.into_iter().collect();
    let mut out = BTreeMap::new();
    let per_chunk = (MAX_SNAPSHOT_READS / 2).max(1);
    for chunk in nids.chunks(per_chunk) {
        let mut reads = Vec::with_capacity(chunk.len() * 2);
        for nid in chunk {
            reads.push(StoreRead::Node { id: nid.clone() });
            reads.push(StoreRead::NodeTagEntries {
                id: Some(nid.clone()),
                tag: None,
                before_ts: None,
                before_id: None,
                limit: None,
            });
        }
        let Ok(snap) = store.read_snapshot(reads) else {
            continue;
        };
        if snap.results.len() != chunk.len() * 2 {
            continue;
        }
        let mut iter = snap.results.into_iter();
        for nid in chunk {
            if let (
                Some(StoreReadResult::Node(node)),
                Some(StoreReadResult::NodeTagEntries(tags)),
            ) = (iter.next(), iter.next())
            {
                out.insert(nid.clone(), (node, tags));
            }
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EvalMode {
    Live,
    DryRun,
}

fn is_policy_one_way_allowed(p: &ToolPolicy, name: &str) -> bool {
    !p.one_way_allow.is_empty()
        && allows_tool_patterns(&p.one_way_allow, name)
        && p.one_way_allow_ceilings
            .iter()
            .all(|ceiling| !ceiling.is_empty() && allows_tool_patterns(ceiling, name))
}

fn classify_refusal_code(
    app: &State,
    policy: &ToolPolicy,
    tool_name: &str,
    err: &str,
    diag: Option<&RuntimeAllowEval>,
) -> PreflightRefusalCode {
    if is_effectively_tainted(app) && err.contains("tainted turn restricts") {
        return PreflightRefusalCode::TaintedTurn;
    }
    if err.contains("blocked by policy deny list") {
        return PreflightRefusalCode::PolicyDenyList;
    }
    if err.contains("blocked by deny_resources") {
        return PreflightRefusalCode::ResourceDenied;
    }
    if let Some(RuntimeAllowEval::Denied { kind, .. }) = diag {
        match kind {
            RuntimeAllowDenialKind::UntrustedProvenance => {
                return PreflightRefusalCode::UntrustedProvenance;
            }
            RuntimeAllowDenialKind::TaintedTurn => return PreflightRefusalCode::TaintedTurn,
            RuntimeAllowDenialKind::Tier3OwnerOnly => return PreflightRefusalCode::Tier3OwnerOnly,
            RuntimeAllowDenialKind::ExplicitDenyGrant => {
                return PreflightRefusalCode::ExplicitDenyGrant;
            }
            RuntimeAllowDenialKind::NoActiveGrantOrElevation => {}
        }
    }
    if policy.check.is_some() && !err.starts_with("[tool_policy] action blocked") {
        return PreflightRefusalCode::CustomCheckFailed;
    }
    if err.contains("blocked by max_door policy") {
        return PreflightRefusalCode::MaxDoorExceeded;
    }
    if err.contains("outside allow_resources") {
        return PreflightRefusalCode::ResourceNotAllowed;
    }
    if err.contains("blocked by [") {
        if !allows_tool_patterns(&policy.allow, tool_name)
            || policy
                .allow_ceilings
                .iter()
                .any(|c| !allows_tool_patterns(c, tool_name))
        {
            return PreflightRefusalCode::PolicyAllowList;
        }
        return PreflightRefusalCode::SkillAllowList;
    }
    if err.contains("requires explicit confirmation") {
        return PreflightRefusalCode::ConfirmationRequired;
    }
    if diag.is_some() {
        return PreflightRefusalCode::MissingElevation;
    }
    PreflightRefusalCode::PolicyRejected
}

/// Pure, side-effect-free dry-run check evaluating whether `call` would be refused, prompted, or
/// allowed under `policy`.
pub async fn would_refuse(
    policy: &ToolAccessPolicy,
    app: &State,
    call: &ToolCall,
    door: DoorClass,
) -> PreflightVerdict {
    policy.would_refuse(app, call, door).await
}

/// Pure, side-effect-free single-call preflight sharing the live enforcement path.
pub async fn preflight_tool(
    policy: &ToolAccessPolicy,
    app: &State,
    call: &ToolCall,
    door: DoorClass,
) -> PreflightVerdict {
    policy.preflight_tool(app, call, door).await
}

/// Pure, side-effect-free batch preflight sharing the live enforcement path.
pub async fn preflight_tools(
    policy: &ToolAccessPolicy,
    app: &State,
    calls: &[(ToolCall, DoorClass)],
) -> Vec<PreflightVerdict> {
    policy.preflight_tools(app, calls).await
}

/// Evaluates [`eval_rbac_runtime_allow_at`] against the active task-local turn [`Context`] when
/// installed, failing closed on malformed or disallowed `turn_store` scopes.
pub(crate) fn eval_scoped_rbac_runtime_allow(
    store: Option<&Arc<dyn StoreBackend>>,
    session_grants: Option<(&SessionGrantCache, &str)>,
    base_ctx: Option<&TrustedContext>,
    principal: &str,
    fixed_now: Option<i64>,
    q: &RuntimeGrantQuery<'_>,
    consume_one_shot: bool,
) -> bool {
    let base_rt = ToolAccessRuntime {
        store: store.cloned(),
        session_grants: session_grants.map(|(c, _)| Arc::clone(c)),
        principal: principal.trim().to_string(),
        trusted_context: base_ctx.cloned(),
        now_ms: fixed_now,
        store_alias: session_grants.map(|(_, a)| a.to_string()),
        ..ToolAccessRuntime::default()
    };
    let active = current_tool_auth_context();
    if let Some(ref c) = active {
        if check_shared_turn_tool_call_in_ctx(c, &q.call.name, &q.call.args).is_err() {
            return false;
        }
    }
    let Ok((rt, refreshed)) = base_rt.resolve_for_turn_inner(active.as_deref()) else {
        return false;
    };
    let now_ms = rt.effective_now_ms();
    let live_ctx = rt.live_trusted_context(refreshed);
    let alias = rt.effective_store_alias();
    matches!(
        eval_rbac_runtime_allow_at(
            rt.store.as_deref(),
            rt.session_grants.as_ref().map(|c| (c, alias)),
            live_ctx.as_ref(),
            rt.effective_principal(),
            q,
            now_ms,
            consume_one_shot,
        ),
        RuntimeAllowEval::Allowed
    )
}

/// Deterministic reversibility classifier for workspace `OneWay` shell commands.
pub fn workspace_one_way_is_reversible(cmd: &str) -> bool {
    const SAFE_CMDS: &[&str] = &[
        "ls", "pwd", "cat", "head", "tail", "wc", "which", "echo", "stat", "file",
    ];
    const SAFE_MULTI: &[&str] = &[
        "git status",
        "git diff",
        "git log",
        "git show",
        "cargo check",
        "cargo test",
        "bazel test",
        "bazel query",
    ];
    const UNSAFE_GIT_FLAGS: &[&str] = &[
        "--output",
        "--ext-diff",
        "-c",
        "--exec-path",
        "--git-dir",
        "--work-tree",
    ];
    if has_unquoted_redirection_or_unclosed_quote(cmd) {
        return false;
    }
    let (clauses, nested) = extract_shell_clauses(cmd);
    if clauses.is_empty() || !nested.is_empty() {
        return false;
    }
    clauses.into_iter().all(|clause| {
        let words: Vec<String> = tokenize_clause(clause)
            .into_iter()
            .map(|w| unquote_word(&w))
            .filter(|w| !w.is_empty())
            .collect();
        let Some(first) = words.first().map(String::as_str) else {
            return false;
        };
        if SAFE_CMDS.contains(&first) {
            return true;
        }
        let Some(second) = words.get(1).map(String::as_str) else {
            return false;
        };
        if !SAFE_MULTI.contains(&format!("{first} {second}").as_str()) {
            return false;
        }
        if first == "git" {
            for arg in &words[2..] {
                if UNSAFE_GIT_FLAGS.iter().any(|f| {
                    arg == f
                        || arg.starts_with(&format!("{f}="))
                        || (*f == "-c" && arg.starts_with("-c") && !arg.starts_with("--"))
                }) {
                    return false;
                }
            }
        }
        true
    })
}

const MAX_TRACKED_SHELL_ALIASES: usize = 64;

fn shared_store_refusal(tool_name: &str, reason: &str) -> PreflightVerdict {
    PreflightVerdict::WouldRefuse {
        reason: anti_circumvention_hard_denial(reason),
        code: PreflightRefusalCode::SharedStoreClamped,
        required_power_group: PowerGroup::required_for_tool(tool_name),
        missing_elevation: None,
    }
}

/// Returns `true` when the active turn's Store is non-primary, shared, or malformed so the
/// startup-primary `auto_mode_telemetry` sink must be cleared.
pub(crate) fn should_suppress_auto_mode_telemetry(ctx: &Context) -> bool {
    let trusted = ctx.trusted();
    if !classify_turn_store_trust(&trusted).is_personal_primary() {
        return true;
    }
    if let Some(primary) = crate::services::context_bound_store_is_primary(ctx, &trusted) {
        return !primary;
    }
    false
}

/// Resolves any active turn-scoped cross-store read taint source from `app`, an optional
/// already-loaded `policy.taint` value, or `ctx`'s state.
pub(crate) async fn resolve_cross_store_read_source(
    app: &State,
    ctx: Option<&Context>,
    persisted: Option<&Value>,
    active_turn: Option<u64>,
) -> Option<String> {
    if let Some(src) = cross_store_read_source_from_value(
        app.plugin_state.get(STATE_POLICY_TAINT),
        active_turn,
        app.turns,
    ) {
        return Some(src);
    }
    if let Some(src) = cross_store_read_source_from_value(persisted, active_turn, app.turns) {
        return Some(src);
    }
    let c = ctx?;
    if let Some(src) = cross_store_read_source_from_value(
        read_turn_plugin_state(c, STATE_POLICY_TAINT).as_ref(),
        active_turn,
        app.turns,
    ) {
        return Some(src);
    }
    if persisted.is_none() && c.has_external_state() {
        if let Some(sf) = c.state_fn() {
            if let Ok(Some(v)) = sf(STATE_POLICY_TAINT.to_string()).await {
                return cross_store_read_source_from_value(Some(&v), active_turn, app.turns);
            }
        }
    }
    None
}

/// Requires explicit interactive owner confirmation once for a `DoorClass::OneWay` tool call
/// following a cross-store read, marking the current authorization scope confirmed on success.
pub(crate) async fn confirm_cross_store_one_way(
    confirm: Option<&DoorConfirmFn>,
    call: &ToolCall,
    door: DoorClass,
    source: &str,
) -> Result<(), String> {
    if is_cross_store_one_way_confirmed() {
        return Ok(());
    }
    let Some(cf) = confirm else {
        return Err(anti_circumvention_denial(&cross_store_read_one_way_reason(
            &call.name, source,
        )));
    };
    cf(call, door).await.map_err(|e| {
        anti_circumvention_denial(&format!(
            "one-way door confirmation refused/failed for '{}': {e}",
            call.name
        ))
    })?;
    mark_cross_store_one_way_confirmed();
    Ok(())
}

/// Hard-refuses `request_tool_access` on preflight for host-local tools, `exec`/`net` actions,
/// commands, or scoped host resource targets during a clamped shared-Store turn.
pub(crate) fn check_shared_turn_aod_request(
    ctx: Option<&Context>,
    tool: &str,
    action: Option<ResourceAction>,
    target: Option<&str>,
    command: Option<&str>,
) -> Result<(), String> {
    let fallback = if ctx.is_none() { current_tool_auth_context() } else { None };
    let Some(c) = ctx.or(fallback.as_deref()) else {
        return Ok(());
    };
    if !classify_turn_store_trust(&c.trusted()).is_host_clamped() {
        return Ok(());
    }
    let resolved_name = c
        .funcs
        .iter()
        .find_map(|f| (f.is_tool() && f.name.eq_ignore_ascii_case(tool)).then_some(f.name.as_str()))
        .unwrap_or(tool);
    if let Err(reason) = check_shared_turn_tool_call_in_ctx(c, resolved_name, &Value::Null) {
        return Err(anti_circumvention_hard_denial(&reason));
    }
    if let Some(act @ (ResourceAction::Exec | ResourceAction::Net)) = action {
        return Err(anti_circumvention_hard_denial(&format!(
            "permission denied: shared-store turn blocks request_tool_access for host-local action '{}'",
            act.as_str()
        )));
    }
    if command.is_some_and(|s| !s.trim().is_empty()) || target.is_some_and(|s| !s.trim().is_empty()) {
        return Err(anti_circumvention_hard_denial(
            "permission denied: shared-store turn blocks request_tool_access for host-local resource targets or commands",
        ));
    }
    Ok(())
}

/// Inserts completed shell-call host timestamps into `by_alias`, capping each Store alias
/// independently at `max_hosts_per_alias` so one alias cannot evict another's spent one-shot
/// network grants.
pub(crate) fn commit_tracked_shell_hosts(
    by_alias: &mut BTreeMap<String, BTreeMap<String, i64>>,
    alias: &str,
    started_ms: i64,
    hosts: BTreeSet<String>,
    max_hosts_per_alias: usize,
) {
    if hosts.is_empty() {
        return;
    }
    if by_alias.len() >= MAX_TRACKED_SHELL_ALIASES && !by_alias.contains_key(alias) {
        if let Some(oldest_alias) = by_alias
            .iter()
            .min_by_key(|(_, m)| m.values().copied().max().unwrap_or(i64::MIN))
            .map(|(k, _)| k.clone())
        {
            by_alias.remove(&oldest_alias);
        }
    }
    let bucket = by_alias.entry(alias.to_string()).or_default();
    for host in hosts {
        if bucket.len() >= max_hosts_per_alias && !bucket.contains_key(&host) {
            if let Some(oldest) = bucket.iter().min_by_key(|(_, &ts)| ts).map(|(k, _)| k.clone()) {
                bucket.remove(&oldest);
            }
        }
        bucket
            .entry(host)
            .and_modify(|prev| *prev = (*prev).max(started_ms))
            .or_insert(started_ms);
    }
}

pub(crate) use crate::rbac::commit_checks::{
    check_eligible_aod_approver, record_aod_quorum_vote, verify_aod_quorum_commits,
};

#[path = "tool_access_aod.rs"]
pub(crate) mod tool_access_aod;
pub use tool_access_aod::*;
