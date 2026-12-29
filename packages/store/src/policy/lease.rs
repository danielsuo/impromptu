//! Generic server-clock fenced `lease:<namespace>:<key>` schema, [`CommitNormalizer`], and
//! [`CommitValidator`] (`NodeKind = "lease"`).
//!
//! Enforces `holder_principal == caller` (with `lease:store:*` reserved for `STORE_PRINCIPAL`),
//! non-empty `holder_boot_id` on acquire/steal/re-acquire/renew, server-clock `ttl_ms` clamping
//! to `[5_000, 300_000]` with `acquired_at_ms`/`expires_at_ms`/`completed_at_ms` stamping,
//! strictly monotonic `fencing_token` across non-creator `PatchNode` and `OMITTED_ACTOR` `PutNode`
//! expiry steals, in-place release (`expires_at_ms = 0`, `holder_boot_id = ""`), peer `DeleteNode`
//! denial, and terminal non-reclaimable `status:completed` without adding an extra
//! `store.commit.before` hook.

use crate::backend::{
    apply_json_merge_patch, is_human_principal, is_store_principal, normalize_tag,
    validate_boot_id, CommitError, CommitPrivilege, CommitProvenance, CommitOp, Node,
    Precondition, LEASE_NODE_TAG, STORE_PRINCIPAL,
};
use crate::orm::{FieldType, NodeKind, NodeSchema, TypedNode};
use crate::pipeline::{
    CommitNormalizeContext, CommitNormalizer, CommitValidateContext, CommitValidator, PipelineFut,
};
use crate::policy::PERMISSION_DENIED_PREFIX;
use impromptu_core::{state_get_typed, StateFn};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

/// Canonical fenced lease node kind (`KIND = "lease"`).
pub const LEASE_NODE_KIND: &str = LEASE_NODE_TAG;
/// Canonical node-ID prefix for fenced leases (`lease:<namespace>:<key>`).
pub const LEASE_ID_PREFIX: &str = "lease:";
/// Terminal, non-reclaimable status tag applied on one-shot lease completion.
pub const LEASE_COMPLETED_TAG: &str = "status:completed";
/// Reserved lease namespace writable strictly by internal `STORE_PRINCIPAL`.
pub const LEASE_RESERVED_NAMESPACE: &str = STORE_PRINCIPAL;
/// Minimum clamped lease TTL in milliseconds (5 s).
pub const MIN_LEASE_TTL_MS: i64 = 5_000;
/// Maximum clamped lease TTL in milliseconds (5 min).
pub const MAX_LEASE_TTL_MS: i64 = 300_000;
/// Default lease TTL in milliseconds (60 s).
pub const DEFAULT_LEASE_TTL_MS: i64 = 60_000;

/// Stable [`CommitNormalizer`] registration name for [`LeaseNormalizer`].
pub const LEASE_NORMALIZER_NAME: &str = "store.lease";
/// Stable [`CommitValidator`] registration name for [`LeaseValidator`].
pub const LEASE_VALIDATOR_NAME: &str = "store.lease";

const STATUS_TAG_PREFIX: &str = "status:";

/// Returns the canonical [`NodeKind`] for fenced `lease:*` nodes.
pub fn lease_node_kind() -> NodeKind {
    match NodeKind::parse(LEASE_NODE_KIND) {
        Ok(k) => k,
        Err(e) => panic!("invalid static lease NodeKind: {e}"),
    }
}

/// Strongly typed `lease:<namespace>:<key>` node payload (`KIND = "lease"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LeaseGraphNode {
    pub holder_principal: String,
    pub holder_boot_id: String,
    pub fencing_token: u64,
    pub acquired_at_ms: i64,
    pub expires_at_ms: i64,
    pub ttl_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at_ms: Option<i64>,
}

impl TypedNode for LeaseGraphNode {
    const KIND: &'static str = LEASE_NODE_KIND;

    fn schema() -> NodeSchema {
        NodeSchema::new(lease_node_kind())
            .with_required_fields([
                "holder_principal",
                "holder_boot_id",
                "fencing_token",
                "acquired_at_ms",
                "expires_at_ms",
                "ttl_ms",
            ])
            .with_field_type("holder_principal", FieldType::String)
            .with_field_type("holder_boot_id", FieldType::String)
            .with_field_type("fencing_token", FieldType::Integer)
            .with_field_type("acquired_at_ms", FieldType::Integer)
            .with_field_type("expires_at_ms", FieldType::Integer)
            .with_field_type("ttl_ms", FieldType::Integer)
            .with_field_type("completed_at_ms", FieldType::Integer)
            .with_allowed_status_tags([LEASE_COMPLETED_TAG])
            .with_require_status_tag(false)
            .with_deny_unknown_fields(true)
    }
}

/// Clamps an optional requested lease TTL into `[MIN_LEASE_TTL_MS, MAX_LEASE_TTL_MS]`.
pub fn clamp_lease_ttl_ms(raw: Option<i64>) -> i64 {
    raw.unwrap_or(DEFAULT_LEASE_TTL_MS)
        .clamp(MIN_LEASE_TTL_MS, MAX_LEASE_TTL_MS)
}

/// Returns `true` when `id` (trimmed) falls in the `lease:` node-ID namespace.
pub fn is_lease_node_id(id: &str) -> bool {
    id.trim().starts_with(LEASE_ID_PREFIX)
}

pub use impromptu_core::state::parse_lease_node_id;

fn is_reserved_store_lease_id(id: &str) -> bool {
    id.trim()
        .strip_prefix(LEASE_ID_PREFIX)
        .is_some_and(|rest| rest == LEASE_RESERVED_NAMESPACE || rest.starts_with("store:"))
}

fn deny(msg: impl Into<String>) -> CommitError {
    CommitError::PermissionDenied(format!("{PERMISSION_DENIED_PREFIX}lease_policy: {}", msg.into()))
}

fn conflict(msg: impl Into<String>) -> CommitError {
    CommitError::PreconditionFailed(format!("lease_policy: {}", msg.into()))
}

fn invalid(msg: impl Into<String>) -> CommitError {
    CommitError::Validation(format!("lease_policy: {}", msg.into()))
}

fn normalize_tag_set(tags: &[String]) -> Result<BTreeSet<String>, CommitError> {
    let mut out = BTreeSet::new();
    for raw in tags {
        out.insert(normalize_tag(raw).map_err(CommitError::Validation)?);
    }
    Ok(out)
}

fn tags_mention_lease(tags: &[String]) -> bool {
    tags.iter()
        .any(|t| normalize_tag(t).is_ok_and(|n| n == LEASE_NODE_KIND))
}

fn parse_clamped_ttl(val: Option<&Value>, fallback: i64) -> Result<i64, CommitError> {
    match val {
        None | Some(Value::Null) => Ok(clamp_lease_ttl_ms(Some(fallback))),
        Some(v) => {
            if let Some(n) = v.as_i64() {
                Ok(clamp_lease_ttl_ms(Some(n)))
            } else if v.as_u64().is_some() {
                Ok(MAX_LEASE_TTL_MS)
            } else {
                Err(invalid("ttl_ms must be an integer"))
            }
        }
    }
}

fn parse_existing_lease(node: &Node) -> Result<LeaseGraphNode, CommitError> {
    serde_json::from_value(node.body.clone())
        .map_err(|e| conflict(format!("existing lease '{}' has invalid schema: {e}", node.id)))
}

async fn read_live_node(sf: &StateFn, id: &str) -> Result<Option<Node>, CommitError> {
    let opt = Some(Arc::clone(sf));
    let node: Option<Node> = state_get_typed(&opt, &format!("node:{id}"))
        .await
        .map_err(CommitError::Backend)?;
    Ok(node.filter(|n| !n.deleted))
}

/// Server-clock [`CommitNormalizer`] for `lease:<namespace>:<key>` `PutNode`/`PatchNode` ops.
#[derive(Debug, Clone, Copy, Default)]
pub struct LeaseNormalizer;

impl LeaseNormalizer {
    pub(crate) async fn normalize_async(
        &self,
        ctx: &CommitNormalizeContext,
        state: &StateFn,
        ops: &mut [CommitOp],
    ) -> Result<(), CommitError> {
        let mut lease_ids = BTreeSet::new();
        for op in ops.iter() {
            match op {
                CommitOp::PutNode { id, .. } => {
                    if let Some(nid) = id.as_deref().map(str::trim).filter(|s| is_lease_node_id(s))
                    {
                        lease_ids.insert(nid.to_string());
                    }
                }
                CommitOp::PatchNode { id, .. } => {
                    let nid = id.trim();
                    if is_lease_node_id(nid) {
                        lease_ids.insert(nid.to_string());
                    }
                }
                _ => {}
            }
        }
        if lease_ids.is_empty() {
            return Ok(());
        }

        let caller = ctx.caller.principal.trim();
        let is_store = is_store_principal(caller);
        for nid in &lease_ids {
            if is_reserved_store_lease_id(nid) && !is_store {
                return Err(deny(format!(
                    "caller '{caller}' cannot modify reserved store lease '{nid}'"
                )));
            }
        }

        let mut existing: BTreeMap<String, Option<Node>> = BTreeMap::new();
        let mut staged_tags: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut staged_live: BTreeMap<String, bool> = BTreeMap::new();
        for nid in &lease_ids {
            let node = read_live_node(state, nid).await?;
            let tags = node
                .as_ref()
                .map(|n| n.tags.iter().cloned().collect())
                .unwrap_or_default();
            staged_live.insert(nid.clone(), node.is_some());
            staged_tags.insert(nid.clone(), tags);
            existing.insert(nid.clone(), node);
        }

        for op in ops.iter() {
            match op {
                CommitOp::PutNode { id, tags, .. } => {
                    let Some(nid) = id.as_deref().map(str::trim) else {
                        continue;
                    };
                    if !lease_ids.contains(nid) {
                        continue;
                    }
                    let norm = normalize_tag_set(tags)?;
                    let live = staged_live.get(nid).copied().unwrap_or(false);
                    if !(norm.is_empty() && live) {
                        staged_tags.insert(nid.to_string(), norm);
                    }
                    staged_live.insert(nid.to_string(), true);
                }
                CommitOp::PatchNode { id, .. } => {
                    let nid = id.trim();
                    if !lease_ids.contains(nid) {
                        continue;
                    }
                    if !staged_live.get(nid).copied().unwrap_or(false) {
                        staged_tags.insert(nid.to_string(), BTreeSet::new());
                    }
                    staged_live.insert(nid.to_string(), true);
                }
                CommitOp::AddTags { id, tags, .. } => {
                    let nid = id.trim();
                    if let Some(set) = staged_tags.get_mut(nid) {
                        set.extend(normalize_tag_set(tags)?);
                    }
                }
                CommitOp::RemoveTags { id, tags, .. } => {
                    let nid = id.trim();
                    if let Some(set) = staged_tags.get_mut(nid) {
                        for t in normalize_tag_set(tags)? {
                            set.remove(&t);
                        }
                    }
                }
                CommitOp::DeleteNode { id, .. } => {
                    let nid = id.trim();
                    if lease_ids.contains(nid) {
                        staged_tags.insert(nid.to_string(), BTreeSet::new());
                        staged_live.insert(nid.to_string(), false);
                    }
                }
                _ => {}
            }
        }

        let now_ms = ctx.server_now_ms;
        let mut staged_bodies: BTreeMap<String, (bool, Value)> = BTreeMap::new();
        for (nid, node) in &existing {
            let entry = match node {
                Some(n) => (true, n.body.clone()),
                None => (false, json!({})),
            };
            staged_bodies.insert(nid.clone(), entry);
        }

        for op in ops.iter_mut() {
            match op {
                CommitOp::DeleteNode { id, .. } => {
                    let nid = id.trim();
                    if let Some(entry) = staged_bodies.get_mut(nid) {
                        *entry = (false, json!({}));
                    }
                }
                CommitOp::PutNode { id, body, .. } => {
                    let Some(nid) = id.as_deref().map(str::trim).map(str::to_string) else {
                        continue;
                    };
                    if !lease_ids.contains(&nid) {
                        continue;
                    }
                    let prev_node = existing.get(&nid).and_then(Option::as_ref);
                    if prev_node.is_some_and(|n| n.has_tag(LEASE_COMPLETED_TAG)) {
                        continue;
                    }
                    let prev_rec = prev_node.map(parse_existing_lease).transpose()?;
                    if !body.is_object() {
                        return Err(invalid(format!("lease '{nid}' body must be a JSON object")));
                    }
                    let ends_completed = staged_tags
                        .get(&nid)
                        .is_some_and(|t| t.contains(LEASE_COMPLETED_TAG));
                    let mut merged = body.clone();
                    stamp_lease_fields(
                        body,
                        &mut merged,
                        prev_rec.as_ref(),
                        None,
                        ends_completed,
                        now_ms,
                    )?;
                    staged_bodies.insert(nid, (true, merged));
                }
                CommitOp::PatchNode { id, patch, .. } => {
                    let nid = id.trim().to_string();
                    if !lease_ids.contains(&nid) {
                        continue;
                    }
                    let prev_node = existing.get(&nid).and_then(Option::as_ref);
                    if prev_node.is_some_and(|n| n.has_tag(LEASE_COMPLETED_TAG)) {
                        continue;
                    }
                    let prev_rec = prev_node.map(parse_existing_lease).transpose()?;
                    if !patch.is_object() {
                        return Err(invalid(format!("lease '{nid}' patch must be a JSON object")));
                    }
                    let mut merged = match staged_bodies.get(&nid) {
                        Some((true, cur)) => cur.clone(),
                        _ => json!({}),
                    };
                    apply_json_merge_patch(&mut merged, patch)
                        .map_err(|e| invalid(format!("PatchNode '{nid}': {e}")))?;
                    let ends_completed = staged_tags
                        .get(&nid)
                        .is_some_and(|t| t.contains(LEASE_COMPLETED_TAG));
                    let patch_ttl = patch.get("ttl_ms").cloned();
                    stamp_lease_fields(
                        patch,
                        &mut merged,
                        prev_rec.as_ref(),
                        Some(patch_ttl.as_ref()),
                        ends_completed,
                        now_ms,
                    )?;
                    staged_bodies.insert(nid, (true, merged));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn stamp_lease_fields(
    target_op_val: &mut Value,
    merged: &mut Value,
    prev: Option<&LeaseGraphNode>,
    patch_ttl: Option<Option<&Value>>,
    ends_completed: bool,
    now_ms: i64,
) -> Result<(), CommitError> {
    let Some(target) = target_op_val.as_object_mut() else {
        return Err(invalid("lease payload must be a JSON object"));
    };
    let Some(merged_obj) = merged.as_object_mut() else {
        return Err(invalid("lease payload must be a JSON object"));
    };
    let boot_id = merged_obj.get("holder_boot_id").and_then(Value::as_str);
    if boot_id == Some("") {
        let is_zero_expiry = merged_obj.get("expires_at_ms").and_then(Value::as_i64) == Some(0);
        let has_completed_field = merged_obj
            .get("completed_at_ms")
            .is_some_and(|v| !v.is_null());
        if prev.is_some() && is_zero_expiry && (ends_completed || has_completed_field) {
            target.insert("completed_at_ms".into(), json!(now_ms));
            merged_obj.insert("completed_at_ms".into(), json!(now_ms));
        }
        return Ok(());
    }
    let Some(boot) = boot_id else {
        return Ok(());
    };
    if boot.trim().is_empty() {
        return Ok(());
    }

    let next_token = merged_obj.get("fencing_token").and_then(Value::as_u64);
    let is_renew = prev.is_some_and(|p| next_token == Some(p.fencing_token));
    let ttl_ms = match patch_ttl {
        Some(Some(v)) => parse_clamped_ttl(
            Some(v),
            if is_renew {
                prev.map_or(DEFAULT_LEASE_TTL_MS, |p| p.ttl_ms)
            } else {
                DEFAULT_LEASE_TTL_MS
            },
        )?,
        Some(None) => {
            if is_renew {
                clamp_lease_ttl_ms(prev.map(|p| p.ttl_ms))
            } else {
                DEFAULT_LEASE_TTL_MS
            }
        }
        None => parse_clamped_ttl(target.get("ttl_ms"), DEFAULT_LEASE_TTL_MS)?,
    };
    let expires_at_ms = now_ms.saturating_add(ttl_ms);
    target.insert("ttl_ms".into(), json!(ttl_ms));
    merged_obj.insert("ttl_ms".into(), json!(ttl_ms));
    target.insert("expires_at_ms".into(), json!(expires_at_ms));
    merged_obj.insert("expires_at_ms".into(), json!(expires_at_ms));
    if !is_renew {
        target.insert("acquired_at_ms".into(), json!(now_ms));
        merged_obj.insert("acquired_at_ms".into(), json!(now_ms));
    }
    Ok(())
}

impl CommitNormalizer for LeaseNormalizer {
    fn name(&self) -> &str {
        LEASE_NORMALIZER_NAME
    }

    fn normalize<'a>(
        &'a self,
        ctx: &'a CommitNormalizeContext,
        state: &'a StateFn,
        ops: &'a mut [CommitOp],
    ) -> PipelineFut<'a, Result<(), CommitError>> {
        Box::pin(self.normalize_async(ctx, state, ops))
    }
}

#[derive(Debug, Clone)]
struct ProjectedLease {
    prior: Option<Node>,
    deleted: bool,
    ever_deleted: bool,
    ever_removed_completed: bool,
    body_touched: bool,
    tags_touched: bool,
    tags: BTreeSet<String>,
    body: Value,
}

impl ProjectedLease {
    fn from_node(prior: Option<Node>) -> Self {
        match prior {
            Some(n) => Self {
                tags: n.tags.iter().cloned().collect(),
                body: n.body.clone(),
                prior: Some(n),
                deleted: false,
                ever_deleted: false,
                ever_removed_completed: false,
                body_touched: false,
                tags_touched: false,
            },
            None => Self {
                prior: None,
                deleted: false,
                ever_deleted: false,
                ever_removed_completed: false,
                body_touched: false,
                tags_touched: false,
                tags: BTreeSet::new(),
                body: json!({}),
            },
        }
    }
}

/// Composable, idempotent [`CommitValidator`] enforcing fenced `lease:<namespace>:<key>` rules.
#[derive(Debug, Clone, Copy, Default)]
pub struct LeaseValidator;

impl LeaseValidator {
    pub(crate) async fn validate_async(
        &self,
        ctx: &CommitValidateContext,
        _preconditions: &[Precondition],
        ops: &[CommitOp],
        state: &Option<StateFn>,
    ) -> Result<(), CommitError> {
        let mut lease_ids = BTreeSet::new();
        for op in ops {
            match op {
                CommitOp::PutNode { id, tags, .. } => {
                    let clean = id.as_deref().map(str::trim).filter(|s| !s.is_empty());
                    if let Some(nid) = clean {
                        if is_lease_node_id(nid) {
                            lease_ids.insert(nid.to_string());
                        } else if tags_mention_lease(tags) {
                            return Err(invalid(format!(
                                "node '{nid}' with tag '{LEASE_NODE_KIND}' must use id 'lease:<namespace>:<key>'"
                            )));
                        }
                    } else if tags_mention_lease(tags) {
                        return Err(invalid(format!(
                            "anonymous node cannot carry tag '{LEASE_NODE_KIND}'"
                        )));
                    }
                }
                CommitOp::AddTags { id, tags, .. } => {
                    let nid = id.trim();
                    if is_lease_node_id(nid) {
                        lease_ids.insert(nid.to_string());
                    } else if tags_mention_lease(tags) {
                        return Err(invalid(format!(
                            "node '{nid}' with tag '{LEASE_NODE_KIND}' must use id 'lease:<namespace>:<key>'"
                        )));
                    }
                }
                CommitOp::RemoveTags { id, .. }
                | CommitOp::PatchNode { id, .. }
                | CommitOp::DeleteNode { id, .. } => {
                    let nid = id.trim();
                    if is_lease_node_id(nid) {
                        lease_ids.insert(nid.to_string());
                    }
                }
                _ => {}
            }
        }
        if lease_ids.is_empty() {
            return Ok(());
        }

        let caller = ctx.caller.principal.trim();
        let is_store = is_store_principal(caller);
        let clamped_prov = super::engine::clamp_provenance(ctx.auth.provenance, ctx.meta.provenance);
        if clamped_prov == Some(CommitProvenance::UntrustedData) {
            return Err(deny(format!(
                "untrusted provenance cannot modify lease nodes (caller '{caller}')"
            )));
        }

        for nid in &lease_ids {
            if is_reserved_store_lease_id(nid) && !is_store {
                return Err(deny(format!(
                    "caller '{caller}' cannot modify reserved store lease '{nid}'"
                )));
            }
            let (ns, _) = parse_lease_node_id(nid).map_err(invalid)?;
            if ns == LEASE_RESERVED_NAMESPACE && !is_store {
                return Err(deny(format!(
                    "caller '{caller}' cannot modify reserved store lease '{nid}'"
                )));
            }
        }

        let Some(sf) = state.as_ref() else {
            return Err(CommitError::Backend(
                "lease_policy: missing state reader for commit validation".into(),
            ));
        };
        let mut projected: BTreeMap<String, ProjectedLease> = BTreeMap::new();
        for nid in &lease_ids {
            let node = read_live_node(sf, nid).await?;
            projected.insert(nid.clone(), ProjectedLease::from_node(node));
        }

        for op in ops {
            match op {
                CommitOp::PutNode { id, tags, body, .. } => {
                    let Some(nid) = id.as_deref().map(str::trim) else {
                        continue;
                    };
                    let Some(entry) = projected.get_mut(nid) else {
                        continue;
                    };
                    let norm = normalize_tag_set(tags)?;
                    let live_before =
                        !entry.deleted && (entry.prior.is_some() || entry.body_touched);
                    if entry.deleted {
                        entry.tags.clear();
                    }
                    if !(norm.is_empty() && live_before) {
                        if entry.tags.contains(LEASE_COMPLETED_TAG)
                            && !norm.contains(LEASE_COMPLETED_TAG)
                        {
                            entry.ever_removed_completed = true;
                        }
                        if norm != entry.tags {
                            entry.tags_touched = true;
                        }
                        entry.tags = norm;
                    }
                    entry.body = body.clone();
                    entry.deleted = false;
                    entry.body_touched = true;
                }
                CommitOp::PatchNode { id, patch, .. } => {
                    let Some(entry) = projected.get_mut(id.trim()) else {
                        continue;
                    };
                    let mut next = if entry.deleted {
                        entry.tags.clear();
                        json!({})
                    } else if entry.prior.is_none() && !entry.body_touched {
                        json!({})
                    } else {
                        entry.body.clone()
                    };
                    apply_json_merge_patch(&mut next, patch)
                        .map_err(|e| invalid(format!("PatchNode '{}': {e}", id.trim())))?;
                    entry.body = next;
                    entry.deleted = false;
                    entry.body_touched = true;
                }
                CommitOp::AddTags { id, tags, .. } => {
                    let Some(entry) = projected.get_mut(id.trim()) else {
                        continue;
                    };
                    let add = normalize_tag_set(tags)?;
                    if !add.is_empty() {
                        entry.tags_touched = true;
                        entry.tags.extend(add);
                    }
                }
                CommitOp::RemoveTags { id, tags, .. } => {
                    let Some(entry) = projected.get_mut(id.trim()) else {
                        continue;
                    };
                    let rem = normalize_tag_set(tags)?;
                    if !rem.is_empty() {
                        entry.tags_touched = true;
                        if rem.contains(LEASE_COMPLETED_TAG)
                            && entry
                                .prior
                                .as_ref()
                                .is_some_and(|p| p.has_tag(LEASE_COMPLETED_TAG))
                        {
                            entry.ever_removed_completed = true;
                        }
                        for t in rem {
                            entry.tags.remove(&t);
                        }
                    }
                }
                CommitOp::DeleteNode { id, .. } => {
                    let Some(entry) = projected.get_mut(id.trim()) else {
                        continue;
                    };
                    if entry
                        .prior
                        .as_ref()
                        .is_some_and(|p| p.has_tag(LEASE_COMPLETED_TAG))
                    {
                        entry.ever_removed_completed = true;
                    }
                    entry.deleted = true;
                    entry.ever_deleted = true;
                    entry.tags.clear();
                    entry.body = json!({});
                }
                _ => {}
            }
        }

        let now_ms = ctx.server_now_ms;
        let mut is_admin_human_cache = None;
        for (nid, entry) in &projected {
            let is_admin_human = if entry.ever_deleted && !is_store {
                match is_admin_human_cache {
                    Some(v) => v,
                    None => {
                        let v = resolve_lease_admin_human(
                            caller,
                            ctx.auth.multi_user,
                            ctx.auth.privilege,
                            clamped_prov,
                            state,
                        )
                        .await?;
                        *is_admin_human_cache.insert(v)
                    }
                }
            } else {
                false
            };
            validate_lease_transition(nid, entry, caller, is_store, is_admin_human, now_ms)?;
        }
        Ok(())
    }
}

async fn resolve_lease_admin_human(
    caller: &str,
    ctx_multi_user: bool,
    auth_priv: CommitPrivilege,
    clamped_prov: Option<CommitProvenance>,
    state: &Option<StateFn>,
) -> Result<bool, CommitError> {
    if !is_human_principal(caller) || auth_priv < CommitPrivilege::Admin {
        return Ok(false);
    }
    let owner_req =
        auth_priv == CommitPrivilege::Owner && clamped_prov == Some(CommitProvenance::Request);
    let default_human = super::engine::is_default_human(caller);
    if !owner_req && !default_human {
        return Ok(true);
    }
    if ctx_multi_user {
        if owner_req {
            return Ok(false);
        }
        return super::engine::allows_legacy_default_human_owner(caller, auth_priv, state).await;
    }
    Ok(!super::is_effective_multi_user_state(state)
        .await
        .map_err(CommitError::Backend)?)
}

fn validate_lease_transition(
    nid: &str,
    entry: &ProjectedLease,
    caller: &str,
    is_store: bool,
    is_admin_human: bool,
    now_ms: i64,
) -> Result<(), CommitError> {
    let prev_completed = entry
        .prior
        .as_ref()
        .is_some_and(|p| p.has_tag(LEASE_COMPLETED_TAG));

    if entry.ever_deleted {
        if !is_store && !is_admin_human {
            return Err(deny(format!(
                "caller '{caller}' cannot delete lease '{nid}'; release in place instead"
            )));
        }
        if !entry.deleted {
            return Err(deny(format!(
                "cannot delete and recreate lease '{nid}' in the same commit"
            )));
        }
        if !prev_completed {
            return Err(deny(format!(
                "cannot delete non-completed lease '{nid}'; release in place instead"
            )));
        }
        return Ok(());
    }

    if prev_completed {
        if entry.ever_removed_completed || !entry.tags.contains(LEASE_COMPLETED_TAG) {
            return Err(conflict(format!(
                "cannot strip terminal '{LEASE_COMPLETED_TAG}' tag from lease '{nid}'"
            )));
        }
        if entry.body_touched || entry.tags_touched {
            return Err(conflict(format!(
                "lease '{nid}' is already completed and cannot be reclaimed or modified"
            )));
        }
        return Ok(());
    }

    if !entry.tags.contains(LEASE_NODE_KIND) {
        return Err(invalid(format!(
            "lease '{nid}' must carry the '{LEASE_NODE_KIND}' tag"
        )));
    }
    for tag in &entry.tags {
        if tag.starts_with(STATUS_TAG_PREFIX) && tag != LEASE_COMPLETED_TAG {
            return Err(invalid(format!(
                "lease '{nid}' does not allow status tag '{tag}'"
            )));
        }
    }

    let next_completed = entry.tags.contains(LEASE_COMPLETED_TAG);
    let next: LeaseGraphNode = serde_json::from_value(entry.body.clone())
        .map_err(|e| invalid(format!("invalid lease '{nid}' body: {e}")))?;

    if !entry.body_touched {
        let Some(prev_node) = entry.prior.as_ref() else {
            return Err(invalid(format!("lease '{nid}' does not exist")));
        };
        let prev = parse_existing_lease(prev_node)?;
        if prev.holder_principal != caller {
            return Err(deny(format!(
                "caller '{caller}' cannot modify tags on lease '{nid}' held by '{}'",
                prev.holder_principal
            )));
        }
        if next_completed {
            return Err(conflict(format!(
                "completing lease '{nid}' requires an in-place release with server-stamped completed_at_ms"
            )));
        }
        return Ok(());
    }

    if next.holder_principal != caller {
        return Err(deny(format!(
            "caller '{caller}' cannot set holder_principal='{}' on lease '{nid}'",
            next.holder_principal
        )));
    }

    let Some(prev_node) = entry.prior.as_ref() else {
        if next.fencing_token != 1 {
            return Err(conflict(format!(
                "initial acquire of lease '{nid}' requires fencing_token=1, got {}",
                next.fencing_token
            )));
        }
        validate_boot_id(&next.holder_boot_id)
            .map_err(|e| invalid(format!("lease '{nid}' holder_boot_id: {e}")))?;
        if next_completed || next.completed_at_ms.is_some() {
            return Err(conflict(format!(
                "initial acquire of lease '{nid}' cannot be marked completed"
            )));
        }
        check_active_timestamps(nid, &next, now_ms, now_ms)?;
        return Ok(());
    };

    let prev = parse_existing_lease(prev_node)?;
    if next.holder_boot_id.is_empty() {
        if prev.holder_principal != caller {
            return Err(deny(format!(
                "caller '{caller}' cannot release lease '{nid}' held by '{}'",
                prev.holder_principal
            )));
        }
        if prev.holder_boot_id.is_empty() {
            return Err(conflict(format!("lease '{nid}' is already released")));
        }
        if next.fencing_token != prev.fencing_token {
            return Err(conflict(format!(
                "releasing lease '{nid}' must preserve fencing_token={}, got {}",
                prev.fencing_token, next.fencing_token
            )));
        }
        if next.expires_at_ms != 0 {
            return Err(conflict(format!(
                "releasing lease '{nid}' requires expires_at_ms=0, got {}",
                next.expires_at_ms
            )));
        }
        if next.acquired_at_ms != prev.acquired_at_ms {
            return Err(conflict(format!(
                "releasing lease '{nid}' must preserve acquired_at_ms={}, got {}",
                prev.acquired_at_ms, next.acquired_at_ms
            )));
        }
        if next.ttl_ms != prev.ttl_ms {
            return Err(conflict(format!(
                "releasing lease '{nid}' must preserve ttl_ms={}, got {}",
                prev.ttl_ms, next.ttl_ms
            )));
        }
        if next_completed {
            if now_ms >= prev.expires_at_ms {
                return Err(conflict(format!(
                    "cannot complete expired lease '{nid}' (expires_at_ms={}, server_now_ms={now_ms})",
                    prev.expires_at_ms
                )));
            }
            if next.completed_at_ms != Some(now_ms) {
                return Err(conflict(format!(
                    "completing lease '{nid}' requires completed_at_ms={now_ms}, got {:?}",
                    next.completed_at_ms
                )));
            }
        } else if next.completed_at_ms.is_some() {
            return Err(conflict(format!(
                "lease '{nid}' cannot set completed_at_ms without '{LEASE_COMPLETED_TAG}' tag"
            )));
        }
        return Ok(());
    }

    validate_boot_id(&next.holder_boot_id)
        .map_err(|e| invalid(format!("lease '{nid}' holder_boot_id: {e}")))?;
    if next_completed || next.completed_at_ms.is_some() {
        return Err(conflict(format!(
            "lease '{nid}' can only be completed via in-place release (holder_boot_id=\"\", expires_at_ms=0)"
        )));
    }

    if next.fencing_token == prev.fencing_token {
        if prev.holder_principal != caller || prev.holder_boot_id != next.holder_boot_id {
            return Err(conflict(format!(
                "lease '{nid}' holder or fencing_token mismatch on renew"
            )));
        }
        if now_ms >= prev.expires_at_ms {
            return Err(conflict(format!(
                "lease '{nid}' has expired (expires_at_ms={}, server_now_ms={now_ms}); re-acquire with incremented fencing_token",
                prev.expires_at_ms
            )));
        }
        check_active_timestamps(nid, &next, prev.acquired_at_ms, now_ms)?;
        return Ok(());
    }

    let expected_next = prev
        .fencing_token
        .checked_add(1)
        .ok_or_else(|| conflict(format!("lease '{nid}' fencing_token overflow")))?;
    if next.fencing_token != expected_next {
        return Err(conflict(format!(
            "acquiring lease '{nid}' requires fencing_token={expected_next}, got {}",
            next.fencing_token
        )));
    }
    let same_holder = prev.holder_principal == caller
        && !prev.holder_boot_id.is_empty()
        && prev.holder_boot_id == next.holder_boot_id;
    if !same_holder && now_ms < prev.expires_at_ms {
        return Err(conflict(format!(
            "lease '{nid}' is currently held by '{}' until {} (server_now_ms={now_ms})",
            prev.holder_principal, prev.expires_at_ms
        )));
    }
    check_active_timestamps(nid, &next, now_ms, now_ms)
}

fn check_active_timestamps(
    nid: &str,
    next: &LeaseGraphNode,
    expected_acquired_at_ms: i64,
    now_ms: i64,
) -> Result<(), CommitError> {
    if !(MIN_LEASE_TTL_MS..=MAX_LEASE_TTL_MS).contains(&next.ttl_ms) {
        return Err(conflict(format!(
            "lease '{nid}' ttl_ms={} outside [{MIN_LEASE_TTL_MS}, {MAX_LEASE_TTL_MS}]",
            next.ttl_ms
        )));
    }
    if next.acquired_at_ms != expected_acquired_at_ms {
        return Err(conflict(format!(
            "lease '{nid}' acquired_at_ms={} does not match expected {expected_acquired_at_ms}",
            next.acquired_at_ms
        )));
    }
    let expected_expires = now_ms.saturating_add(next.ttl_ms);
    if next.expires_at_ms != expected_expires {
        return Err(conflict(format!(
            "lease '{nid}' expires_at_ms={} does not match server-stamped {expected_expires}",
            next.expires_at_ms
        )));
    }
    Ok(())
}

impl CommitValidator for LeaseValidator {
    fn name(&self) -> &str {
        LEASE_VALIDATOR_NAME
    }

    fn validate<'a>(
        &'a self,
        ctx: &'a CommitValidateContext,
        preconditions: &'a [Precondition],
        ops: &'a [CommitOp],
        state: &'a Option<StateFn>,
    ) -> PipelineFut<'a, Result<(), CommitError>> {
        Box::pin(self.validate_async(ctx, preconditions, ops, state))
    }
}

/// Returns a shared, idempotently registerable [`LeaseNormalizer`].
pub fn lease_commit_normalizer() -> Arc<dyn CommitNormalizer> {
    static NORMALIZER: OnceLock<Arc<LeaseNormalizer>> = OnceLock::new();
    NORMALIZER.get_or_init(|| Arc::new(LeaseNormalizer)).clone()
}

/// Returns a shared, idempotently registerable [`LeaseValidator`].
pub fn lease_commit_validator() -> Arc<dyn CommitValidator> {
    static VALIDATOR: OnceLock<Arc<LeaseValidator>> = OnceLock::new();
    VALIDATOR.get_or_init(|| Arc::new(LeaseValidator)).clone()
}

/// Idempotently registers [`LeaseNormalizer`] and [`LeaseValidator`] onto `store`.
pub fn register_lease_commit_pipeline(store: &crate::store::Store) -> Result<(), String> {
    if !store.hooks().is_some_and(|h| h.has_schema_registry()) {
        return Ok(());
    }
    let norm = lease_commit_normalizer();
    if !store.has_commit_normalizer(norm.name()) {
        store.register_commit_normalizer(norm)?;
    }
    let val = lease_commit_validator();
    if !store.has_commit_validator(val.name()) {
        store.register_commit_validator(val)?;
    }
    Ok(())
}
