//! Generic, domain-free declarative policy evaluation engine over `policy:*` Store documents.
//!
//! Executes inside the Store commit pipeline (`CommitNormalizer` + `CommitValidator` +
//! `ProtectedWrites`) and exposes a monotonic [`ReadAuthorizer`] for HTTP/SSE/RPC reads, with
//! an in-memory compiled-policy cache invalidated automatically on any `policy:*` mutation.

use super::lease::{is_lease_node_id, lease_commit_normalizer, lease_commit_validator};
use super::model::{
    guest_can_read_own_node, is_declarative_policy_node_id, is_host_seal_key_self_access,
    is_policy_node_id, is_store_members_table_name, CompiledPolicyBundle,
    PolicyProtectedWritesDoc, PolicyProvenance, PolicyRbacDoc, PolicyRole, StoreRoster,
    TablePolicyRule, ALL_POLICY_NODE_IDS,
};
use super::{
    is_multi_user_meta_node, node_visibility_markers, owned_agent_namespace_owner,
    PERMISSION_DENIED_PREFIX, STORE_META_NODE_ID,
};
use crate::backend::{
    apply_json_merge_patch, is_agent_principal, is_human_principal, is_store_principal,
    member_status_is_active, member_tier_from_role_status, node_has_tag_ci, node_is_active_owner,
    node_is_revoked, normalize_tag, validate_edge_kind, validate_put_edge_kind, CommitError,
    CommitOp, CommitPrivilege, CommitProvenance, Edge, Handle, Node, Precondition, SqlVal,
    StoreBackend, StoreEvent, StoreRead, StoreReadResult, DEFAULT_HUMAN_PRINCIPAL, OMITTED_ACTOR,
    REVOKED_NODE_TAGS, STORE_MEMBERS_TABLE,
};
use crate::pipeline::{
    CommitNormalizeContext, CommitNormalizer, CommitValidateContext, CommitValidator, PipelineFut,
    PrincipalAuthTagTracker, ReadAuthContext, ReadAuthorizer, StoreReadFn,
};
use impromptu_core::StateFn;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

pub const DECLARATIVE_POLICY_NORMALIZER_NAME: &str = "store.declarative_policy";
pub const DECLARATIVE_POLICY_VALIDATOR_NAME: &str = "store.declarative_policy";
pub const DECLARATIVE_POLICY_READ_AUTHORIZER_NAME: &str = "store.declarative_policy";

const MAX_SCAN_ROWS: usize = 10_000;

pub(super) fn deny(msg: impl Into<String>) -> CommitError {
    CommitError::PermissionDenied(format!("{PERMISSION_DENIED_PREFIX}policy_engine: {}", msg.into()))
}

pub(super) fn invalid(msg: impl Into<String>) -> CommitError {
    CommitError::Validation(format!("policy_engine: {}", msg.into()))
}

pub(super) fn conflict(msg: impl Into<String>) -> CommitError {
    CommitError::PreconditionFailed(format!("policy_engine: {}", msg.into()))
}

pub(crate) fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn ops_touch_declarative_policy(ops: &[CommitOp]) -> bool {
    ops.iter().any(|op| match op {
        CommitOp::PutNode { id: Some(id), .. }
        | CommitOp::PatchNode { id, .. }
        | CommitOp::DeleteNode { id, .. }
        | CommitOp::AddTags { id, .. }
        | CommitOp::RemoveTags { id, .. } => is_declarative_policy_node_id(id),
        _ => false,
    })
}

#[derive(Debug, Default)]
struct CachedPolicyState {
    loaded: bool,
    raw_docs: BTreeMap<String, Value>,
    bundle: Arc<CompiledPolicyBundle>,
}

/// Shared, thread-safe declarative policy cache and evaluator attached to `StoreHooks`.
#[derive(Debug, Default)]
pub struct DeclarativePolicyEngine {
    dirty: AtomicBool,
    cache: RwLock<CachedPolicyState>,
    principal_tags: PrincipalAuthTagTracker,
}

impl DeclarativePolicyEngine {
    pub fn new() -> Self {
        Self {
            dirty: AtomicBool::new(true),
            cache: RwLock::new(CachedPolicyState::default()),
            principal_tags: PrincipalAuthTagTracker::default(),
        }
    }

    pub fn invalidate(&self) {
        self.dirty.store(true, Ordering::Release);
        let mut g = self.cache.write().unwrap_or_else(|e| e.into_inner());
        g.loaded = false;
        self.principal_tags.clear();
    }

    pub fn invalidate_if_ops_touch_policy(&self, ops: &[CommitOp]) {
        if ops_touch_declarative_policy(ops) {
            self.invalidate();
        }
    }

    pub fn cached_bundle(&self) -> Option<Arc<CompiledPolicyBundle>> {
        if self.dirty.load(Ordering::Acquire) {
            return None;
        }
        self.cache
            .read()
            .ok()
            .filter(|g| g.loaded)
            .map(|g| Arc::clone(&g.bundle))
    }

    pub fn cached_protected_writes(&self) -> Option<PolicyProtectedWritesDoc> {
        self.cached_bundle()
            .and_then(|b| b.protected_writes.clone())
    }

    pub fn needs_normalization(
        &self,
        backend: &dyn StoreBackend,
        ops: &[CommitOp],
    ) -> Result<bool, CommitError> {
        let bundle = self
            .load_bundle_from_backend(backend)
            .map_err(CommitError::Validation)?;
        let enforce_leases = bundle
            .protected_writes
            .as_ref()
            .is_some_and(|pw| pw.enforce_leases)
            && ops.iter().any(|op| match op {
                CommitOp::PutNode { id: Some(id), .. } => is_lease_node_id(id),
                CommitOp::PatchNode { id, .. } => is_lease_node_id(id),
                _ => false,
            });
        let has_table_ops = !bundle.table_rules.tables.is_empty()
            && ops.iter().any(|op| {
                matches!(
                    op,
                    CommitOp::TablePut { .. } | CommitOp::TablePatch { .. }
                )
            });
        Ok(enforce_leases || has_table_ops)
    }

    pub fn isolated_edge_kinds(&self, backend: &dyn StoreBackend) -> Vec<String> {
        let Ok(bundle) = self.load_bundle_from_backend(backend) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if let Some(ref pw) = bundle.protected_writes {
            out.extend(pw.isolated_edge_kinds.iter().cloned());
        }
        if let Some(ref gs) = bundle.graph_schema_doc {
            out.extend(gs.isolated_edge_kinds.iter().cloned());
        }
        out
    }

    async fn load_raw_docs_from_state(&self, sf: &StateFn) -> Result<BTreeMap<String, Value>, CommitError> {
        let mut docs = BTreeMap::new();
        for pid in ALL_POLICY_NODE_IDS {
            let opt = Some(Arc::clone(sf));
            let node: Option<Node> = impromptu_core::state_get_typed(&opt, &format!("node:{pid}"))
                .await
                .map_err(CommitError::Backend)?;
            if let Some(n) = node.filter(|n| !n.deleted) {
                docs.insert(pid.to_string(), n.body);
            }
        }
        Ok(docs)
    }

    fn load_raw_docs_from_read(
        &self,
        read: &StoreReadFn<'_>,
    ) -> Result<BTreeMap<String, Value>, String> {
        let mut docs = BTreeMap::new();
        for pid in ALL_POLICY_NODE_IDS {
            match read(StoreRead::Node {
                id: pid.to_string(),
            })? {
                StoreReadResult::Node(Some(n)) if !n.deleted => {
                    docs.insert(pid.to_string(), n.body);
                }
                StoreReadResult::Node(_) => {}
                other => return Err(format!("unexpected Node read for '{pid}': {other:?}")),
            }
        }
        Ok(docs)
    }

    pub(crate) fn load_bundle_from_backend(
        &self,
        backend: &dyn StoreBackend,
    ) -> Result<Arc<CompiledPolicyBundle>, String> {
        if let Some(cached) = self.cached_bundle() {
            return Ok(cached);
        }
        let read_fn = |req: StoreRead| backend.read(req);
        self.load_bundle_with_read(&read_fn)
    }

    pub(crate) fn load_bundle_with_read(
        &self,
        read: &StoreReadFn<'_>,
    ) -> Result<Arc<CompiledPolicyBundle>, String> {
        if let Some(cached) = self.cached_bundle() {
            return Ok(cached);
        }
        let docs = self.load_raw_docs_from_read(read)?;
        let bundle = Arc::new(CompiledPolicyBundle::from_raw_docs(&docs)?);
        self.store_cache(docs, Arc::clone(&bundle));
        Ok(bundle)
    }

    pub(crate) async fn load_bundle_with_state(
        &self,
        state: &Option<StateFn>,
    ) -> Result<(BTreeMap<String, Value>, Arc<CompiledPolicyBundle>), CommitError> {
        if !self.dirty.load(Ordering::Acquire) {
            if let Ok(g) = self.cache.read() {
                if g.loaded {
                    return Ok((g.raw_docs.clone(), Arc::clone(&g.bundle)));
                }
            }
        }
        let Some(sf) = state.as_ref() else {
            return Ok((BTreeMap::new(), Arc::new(CompiledPolicyBundle::default())));
        };
        let docs = self.load_raw_docs_from_state(sf).await?;
        let bundle = Arc::new(
            CompiledPolicyBundle::from_raw_docs(&docs).map_err(CommitError::Validation)?,
        );
        self.store_cache(docs.clone(), Arc::clone(&bundle));
        Ok((docs, bundle))
    }

    fn store_cache(&self, raw_docs: BTreeMap<String, Value>, bundle: Arc<CompiledPolicyBundle>) {
        if let Ok(mut g) = self.cache.write() {
            if g.loaded {
                self.principal_tags.clear();
            }
            g.loaded = true;
            g.raw_docs = raw_docs;
            g.bundle = bundle;
            self.dirty.store(false, Ordering::Release);
        }
    }

    fn observe_event_principals(
        &self,
        event: &StoreEvent,
        principals: &[String],
    ) -> (bool, Option<Arc<CompiledPolicyBundle>>) {
        // Hold `cache` read lock across `principal_tags` observation so `invalidate()` cannot
        // clear the tracker and then be re-populated with a snapshot from the prior bundle.
        let guard = self.cache.read().ok();
        let bundle = guard
            .as_ref()
            .filter(|g| g.loaded && !self.dirty.load(Ordering::Acquire))
            .map(|g| Arc::clone(&g.bundle));
        let changed = if principals.is_empty() {
            false
        } else if let Some(ref b) = bundle {
            let rbac = b.rbac.as_ref().filter(|r| r.enabled);
            let pred = |tag: &str| is_principal_auth_tag(tag, rbac);
            self.principal_tags
                .observe_principals(event, principals, Some(&pred))
        } else {
            self.principal_tags
                .observe_principals(event, principals, None)
        };
        (changed, bundle)
    }

    pub(crate) async fn normalize_async(
        &self,
        ctx: &CommitNormalizeContext,
        state: &StateFn,
        ops: &mut [CommitOp],
    ) -> Result<(), CommitError> {
        let state_opt = Some(Arc::clone(state));
        let (_, bundle) = self.load_bundle_with_state(&state_opt).await?;
        if bundle
            .protected_writes
            .as_ref()
            .is_some_and(|pw| pw.enforce_leases)
        {
            lease_commit_normalizer().normalize(ctx, state, ops).await?;
        }
        if bundle.table_rules.tables.is_empty() {
            return Ok(());
        }
        normalize_table_ops(ctx, state, &bundle.table_rules.tables, ops).await
    }

    pub(crate) async fn validate_async(
        &self,
        ctx: &CommitValidateContext,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        state: &Option<StateFn>,
    ) -> Result<(), CommitError> {
        let (mut raw_docs, loaded_bundle) = self.load_bundle_with_state(state).await?;
        let policy_touched = if ops_touch_declarative_policy(ops) {
            let caller = ctx.caller.principal.trim();
            let precommit_rbac = loaded_bundle.rbac.as_ref().filter(|r| r.enabled);
            let mut eff_mu = ctx.auth.multi_user;
            if precommit_rbac.is_none() && !eff_mu && is_human_principal(caller) {
                eff_mu = super::is_effective_multi_user_state(state)
                    .await
                    .map_err(CommitError::Backend)?;
            }
            let prov = clamp_provenance(ctx.auth.provenance, ctx.meta.provenance);
            let subj_auth = SubjectAuth {
                ctx_multi_user: eff_mu,
                auth_priv: ctx.auth.privilege,
                priv_cap: ctx.meta.caller_privilege,
                explicit_prov: prov,
                server_now_ms: ctx.server_now_ms,
            };
            let (is_owner, _) =
                resolve_effective_privilege(caller, subj_auth, precommit_rbac, state).await?;
            apply_policy_ops_preview(caller, is_owner, ops, &mut raw_docs, state).await?
        } else {
            false
        };

        let bundle: Arc<CompiledPolicyBundle> = if policy_touched {
            Arc::new(
                CompiledPolicyBundle::from_raw_docs(&raw_docs).map_err(CommitError::Validation)?,
            )
        } else {
            loaded_bundle
        };

        if !bundle.has_any {
            return Ok(());
        }

        if bundle
            .protected_writes
            .as_ref()
            .is_some_and(|pw| pw.enforce_leases)
        {
            lease_commit_validator()
                .validate(ctx, preconditions, ops, state)
                .await?;
        }

        let Some(sf) = state.as_ref() else {
            return Err(CommitError::Backend(
                "policy_engine: missing state reader for commit validation".into(),
            ));
        };

        let mut eval = CommitEvalContext::build(ctx, ops, preconditions, sf, &bundle).await?;
        eval.validate_all().await
    }

    pub fn commit_normalizer(self: &Arc<Self>) -> Arc<dyn CommitNormalizer> {
        Arc::new(DeclarativePolicyNormalizer {
            engine: Arc::clone(self),
        })
    }

    pub fn commit_validator(self: &Arc<Self>) -> Arc<dyn CommitValidator> {
        Arc::new(DeclarativePolicyValidator {
            engine: Arc::clone(self),
        })
    }

    pub fn read_authorizer(self: &Arc<Self>) -> Arc<dyn ReadAuthorizer> {
        Arc::new(DeclarativePolicyReadAuthorizer {
            engine: Arc::clone(self),
        })
    }
}

#[derive(Debug, Clone)]
pub struct DeclarativePolicyNormalizer {
    engine: Arc<DeclarativePolicyEngine>,
}

impl CommitNormalizer for DeclarativePolicyNormalizer {
    fn name(&self) -> &str {
        DECLARATIVE_POLICY_NORMALIZER_NAME
    }

    fn normalize<'a>(
        &'a self,
        ctx: &'a CommitNormalizeContext,
        state: &'a StateFn,
        ops: &'a mut [CommitOp],
    ) -> PipelineFut<'a, Result<(), CommitError>> {
        Box::pin(self.engine.normalize_async(ctx, state, ops))
    }
}

#[derive(Debug, Clone)]
pub struct DeclarativePolicyValidator {
    engine: Arc<DeclarativePolicyEngine>,
}

impl CommitValidator for DeclarativePolicyValidator {
    fn name(&self) -> &str {
        DECLARATIVE_POLICY_VALIDATOR_NAME
    }

    fn validate<'a>(
        &'a self,
        ctx: &'a CommitValidateContext,
        preconditions: &'a [Precondition],
        ops: &'a [CommitOp],
        state: &'a Option<StateFn>,
    ) -> PipelineFut<'a, Result<(), CommitError>> {
        Box::pin(self.engine.validate_async(ctx, preconditions, ops, state))
    }
}

#[derive(Debug, Clone)]
pub struct DeclarativePolicyReadAuthorizer {
    engine: Arc<DeclarativePolicyEngine>,
}

impl DeclarativePolicyReadAuthorizer {
    fn load_bundle(&self, read: Option<&StoreReadFn<'_>>) -> Result<Arc<CompiledPolicyBundle>, String> {
        match read {
            Some(r) => self.engine.load_bundle_with_read(r),
            None => self.engine.cached_bundle().ok_or_else(|| {
                "policy_engine: missing StoreReadFn for uncached policy check".into()
            }),
        }
    }
}

impl ReadAuthorizer for DeclarativePolicyReadAuthorizer {
    fn name(&self) -> &str {
        DECLARATIVE_POLICY_READ_AUTHORIZER_NAME
    }

    fn enforces_rbac(&self, read: Option<&StoreReadFn<'_>>) -> Result<bool, String> {
        Ok(self.load_bundle(read)?.rbac.as_ref().is_some_and(|r| r.enabled))
    }

    fn can_read_node(
        &self,
        ctx: &ReadAuthContext,
        node: &Node,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        let bundle = self.load_bundle(read)?;
        let Some(rbac) = bundle.rbac.as_ref().filter(|r| r.enabled) else {
            return baseline_can_read_node(ctx, node, read);
        };
        eval_can_read_node(ctx, node, rbac, read)
    }

    fn can_read_table(
        &self,
        ctx: &ReadAuthContext,
        table: &str,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        let bundle = self.load_bundle(read)?;
        let Some(rbac) = bundle.rbac.as_ref().filter(|r| r.enabled) else {
            return baseline_can_read_table(ctx, table, read);
        };
        eval_can_read_table(ctx, table, rbac, read)
    }

    fn allows_owner_only(
        &self,
        ctx: &ReadAuthContext,
        read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        let bundle = self.load_bundle(read)?;
        let Some(rbac) = bundle.rbac.as_ref().filter(|r| r.enabled) else {
            return baseline_allows_owner_only(ctx, read);
        };
        eval_allows_owner_only(ctx, rbac, read)
    }

    fn can_read_event(
        &self,
        ctx: &ReadAuthContext,
        event: &StoreEvent,
        read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        let bundle = self.engine.load_bundle_with_read(read)?;
        let Some(rbac) = bundle.rbac.as_ref().filter(|r| r.enabled) else {
            return baseline_can_read_event(ctx, event, read);
        };
        eval_can_read_event(ctx, event, rbac, read)
    }

    fn can_read_target(
        &self,
        ctx: &ReadAuthContext,
        req: &StoreRead,
        read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        let bundle = self.engine.load_bundle_with_read(read)?;
        let Some(rbac) = bundle.rbac.as_ref().filter(|r| r.enabled) else {
            return Ok(true);
        };
        let subj = resolve_read_subject(ctx, rbac, Some(read))?;
        super::scope_rbac::check_targeted_read_authorized_sync(
            rbac,
            super::scope_rbac::ScopeSubject {
                principal: &subj.principal,
                controller: subj.controller.as_deref(),
                is_human: ctx.is_human,
                role: subj.role,
            },
            subj.revoked,
            req,
            read,
        )
    }

    fn on_event(&self, event: &StoreEvent) -> bool {
        if event_any_node_id(event, is_policy_node_id) {
            self.engine.invalidate();
            return true;
        }
        let is_node_ev = event.kind.starts_with("node.");
        let mut matched = event_any_node_id(event, |id| id == STORE_META_NODE_ID)
            || event_matches_table(event, true, |t| t.eq_ignore_ascii_case(STORE_MEMBERS_TABLE));
        let principals = PrincipalAuthTagTracker::collect_principals(event);
        if matched && principals.is_empty() {
            return true;
        }
        let (principal_changed, bundle) = self.engine.observe_event_principals(event, &principals);
        matched |= principal_changed;
        if matched {
            return true;
        }
        let Some(bundle) = bundle else { return false };
        let Some(rbac) = bundle.rbac.as_ref().filter(|r| r.enabled) else { return false };
        let table_hit = event_matches_table(event, true, |t| {
            [&rbac.members_table, &rbac.scope_acl_table, &rbac.elevations_table]
                .into_iter()
                .filter_map(|opt| opt.as_deref())
                .chain(rbac.acl_tables.iter().map(String::as_str))
                .any(|m| m.trim().eq_ignore_ascii_case(t))
        });
        let prefix_hit = is_node_ev
            && event_any_node_id(event, |id| {
                [
                    &rbac.scope_acl_node_prefix,
                    &rbac.elevations_node_prefix,
                    &rbac.scope_node_id_prefix,
                ]
                .into_iter()
                .filter_map(|opt| opt.as_deref())
                .any(|p| !p.is_empty() && id.starts_with(p))
            });
        let edge_hit = event.kind.starts_with("edge.")
            && rbac
                .scope_parent_edge_kind
                .as_deref()
                .map(str::trim)
                .filter(|ek| !ek.is_empty())
                .is_some_and(|ek| {
                    event
                        .payload
                        .get("kind")
                        .and_then(Value::as_str)
                        .is_none_or(|k| k.trim() == ek)
                });
        table_hit || prefix_hit || edge_hit
    }

    fn invalidate_all(&self) {
        self.engine.invalidate();
    }
}

// ---------------------------------------------------------------------------
// Policy document preview & privilege check
// ---------------------------------------------------------------------------

async fn apply_policy_ops_preview(
    caller: &str,
    is_owner: bool,
    ops: &[CommitOp],
    docs: &mut BTreeMap<String, Value>,
    state: &Option<StateFn>,
) -> Result<bool, CommitError> {
    let mut touched = false;
    for op in ops {
        match op {
            CommitOp::PutNode {
                id: Some(raw_id),
                body,
                ..
            } if is_declarative_policy_node_id(raw_id) => {
                if !is_owner {
                    return Err(deny(format!(
                        "caller '{caller}' cannot modify policy node '{}'",
                        raw_id.trim()
                    )));
                }
                let nid = raw_id.trim().to_string();
                CompiledPolicyBundle::compile_policy_node(&nid, body)
                    .map_err(CommitError::Validation)?;
                docs.insert(nid, body.clone());
                touched = true;
            }
            CommitOp::PatchNode { id, patch, .. } if is_declarative_policy_node_id(id) => {
                if !is_owner {
                    return Err(deny(format!(
                        "caller '{caller}' cannot patch policy node '{}'",
                        id.trim()
                    )));
                }
                let nid = id.trim().to_string();
                let mut merged = match docs.get(&nid) {
                    Some(cur) => cur.clone(),
                    None => {
                        if let Some(sf) = state.as_ref() {
                            let opt = Some(Arc::clone(sf));
                            let cur: Option<Node> = impromptu_core::state_get_typed(&opt, &format!("node:{nid}"))
                                .await
                                .map_err(CommitError::Backend)?;
                            cur.filter(|n| !n.deleted).map_or_else(|| json!({}), |n| n.body)
                        } else {
                            json!({})
                        }
                    }
                };
                apply_json_merge_patch(&mut merged, patch).map_err(CommitError::Validation)?;
                CompiledPolicyBundle::compile_policy_node(&nid, &merged)
                    .map_err(CommitError::Validation)?;
                docs.insert(nid, merged);
                touched = true;
            }
            CommitOp::DeleteNode { id, .. } if is_declarative_policy_node_id(id) => {
                if !is_owner {
                    return Err(deny(format!(
                        "caller '{caller}' cannot delete policy node '{}'",
                        id.trim()
                    )));
                }
                docs.remove(id.trim());
                touched = true;
            }
            CommitOp::AddTags { id, .. } | CommitOp::RemoveTags { id, .. }
                if is_declarative_policy_node_id(id) && !is_owner =>
            {
                return Err(deny(format!(
                    "caller '{caller}' cannot alter tags on policy node '{}'",
                    id.trim()
                )));
            }
            _ => {}
        }
    }
    Ok(touched)
}

// ---------------------------------------------------------------------------
// Normalizer for table_rules (monotonic_max_cols, stamp_now_cols, require_silent)
// ---------------------------------------------------------------------------

async fn normalize_table_ops(
    ctx: &CommitNormalizeContext,
    state: &StateFn,
    rules: &BTreeMap<String, TablePolicyRule>,
    ops: &mut [CommitOp],
) -> Result<(), CommitError> {
    let mut max_seen: BTreeMap<(String, String, String), i64> = BTreeMap::new();
    for op in ops.iter_mut() {
        match op {
            CommitOp::TablePut { table, pk, values, silent, .. } => {
                let Some(rule) = find_table_rule(rules, table) else {
                    continue;
                };
                if rule.require_silent == Some(true) {
                    *silent = true;
                }
                for col in &rule.stamp_now_cols {
                    values.insert(col.clone(), SqlVal::Int(ctx.server_now_ms));
                }
                if !rule.monotonic_max_cols.is_empty() {
                    let pk_key = sql_val_pk_str(pk);
                    let existing = read_table_row_state(state, table, &pk_key).await?;
                    for col in &rule.monotonic_max_cols {
                        if let Some(SqlVal::Int(incoming)) = values.get(col).cloned() {
                            let cache_k = (table.to_ascii_lowercase(), pk_key.clone(), col.clone());
                            let cur = if let Some(&prev) = max_seen.get(&cache_k) {
                                prev
                            } else {
                                existing
                                    .as_ref()
                                    .and_then(|r| r.get(col))
                                    .and_then(Value::as_i64)
                                    .unwrap_or(0)
                            };
                            let clamped = incoming.max(cur);
                            max_seen.insert(cache_k, clamped);
                            values.insert(col.clone(), SqlVal::Int(clamped));
                        }
                    }
                }
            }
            CommitOp::TablePatch { table, pk, fields, silent, .. } => {
                let Some(rule) = find_table_rule(rules, table) else {
                    continue;
                };
                if rule.require_silent == Some(true) {
                    *silent = true;
                }
                for col in &rule.stamp_now_cols {
                    fields.insert(col.clone(), SqlVal::Int(ctx.server_now_ms));
                }
                if !rule.monotonic_max_cols.is_empty() {
                    let pk_key = sql_val_pk_str(pk);
                    let existing = read_table_row_state(state, table, &pk_key).await?;
                    for col in &rule.monotonic_max_cols {
                        if let Some(SqlVal::Int(incoming)) = fields.get(col).cloned() {
                            let cache_k = (table.to_ascii_lowercase(), pk_key.clone(), col.clone());
                            let cur = if let Some(&prev) = max_seen.get(&cache_k) {
                                prev
                            } else {
                                existing
                                    .as_ref()
                                    .and_then(|r| r.get(col))
                                    .and_then(Value::as_i64)
                                    .unwrap_or(0)
                            };
                            let clamped = incoming.max(cur);
                            max_seen.insert(cache_k, clamped);
                            fields.insert(col.clone(), SqlVal::Int(clamped));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

pub(super) fn normalize_tags_vec(tags: &[String]) -> Result<Vec<String>, CommitError> {
    let mut out = Vec::with_capacity(tags.len());
    for t in tags {
        let n = normalize_tag(t).map_err(CommitError::Validation)?;
        if !out.contains(&n) {
            out.push(n);
        }
    }
    Ok(out)
}

pub(super) fn find_table_rule<'a>(
    rules: &'a BTreeMap<String, TablePolicyRule>,
    table: &str,
) -> Option<&'a TablePolicyRule> {
    rules.get(table).or_else(|| {
        let low = table.trim().to_ascii_lowercase();
        rules
            .iter()
            .find(|(k, _)| k.trim().eq_ignore_ascii_case(&low))
            .map(|(_, v)| v)
    })
}

pub(super) fn sql_val_pk_str(pk: &SqlVal) -> String {
    match pk {
        SqlVal::Text(s) => s.clone(),
        SqlVal::Int(i) => i.to_string(),
        SqlVal::Bool(b) => b.to_string(),
        SqlVal::Real(f) => f.to_string(),
        SqlVal::Json(v) => v.to_string(),
        SqlVal::Blob(b) => format!("blob:{}", b.len()),
        SqlVal::Null => String::new(),
    }
}

pub(super) async fn read_table_row_state(
    state: &StateFn,
    table: &str,
    pk: &str,
) -> Result<Option<Value>, CommitError> {
    if pk.is_empty() {
        return Ok(None);
    }
    let key = format!("table:{}?pk={}", table.trim(), percent_encode(pk));
    state(key).await.map_err(CommitError::Backend)
}

pub(super) async fn read_table_scan_state(state: &StateFn, table: &str) -> Result<Vec<Value>, CommitError> {
    let tbl = table.trim();
    match state(format!("table:{tbl}?limit={MAX_SCAN_ROWS}")).await.map_err(CommitError::Backend)? {
        None => Ok(Vec::new()),
        Some(Value::Array(rows)) => Ok(rows),
        Some(_) => Err(CommitError::Backend(format!("invalid {tbl} state payload"))),
    }
}

pub(super) async fn read_node_state(state: &StateFn, id: &str) -> Result<Option<Node>, CommitError> {
    let opt = Some(Arc::clone(state));
    let n: Option<Node> = impromptu_core::state_get_typed(&opt, &format!("node:{}", id.trim()))
        .await
        .map_err(CommitError::Backend)?;
    Ok(n.filter(|node| !node.deleted))
}

pub(super) async fn read_nodes_by_tag_state(state: &StateFn, tag: &str) -> Result<Vec<Node>, CommitError> {
    let opt = Some(Arc::clone(state));
    let nodes: Option<Vec<Node>> =
        impromptu_core::state_get_typed(&opt, &format!("nodes?tag={}", percent_encode(tag)))
            .await
            .map_err(CommitError::Backend)?;
    Ok(nodes.unwrap_or_default())
}

pub(super) fn bare_node_id(raw: &str) -> &str {
    let t = raw.trim();
    t.strip_prefix("node:").unwrap_or(t)
}

pub(super) fn edge_dst_query(raw: &str) -> String {
    let t = raw.trim();
    if t.starts_with("node:")
        || t.starts_with("human:")
        || t.starts_with("agent:")
        || t.starts_with("role:")
    {
        t.to_string()
    } else {
        format!("node:{t}")
    }
}

pub(super) async fn read_edges_state(
    state: &StateFn,
    src: Option<&str>,
    dst: Option<&str>,
    kind: Option<&str>,
) -> Result<Vec<Edge>, CommitError> {
    let mut parts = Vec::new();
    if let Some(s) = src {
        parts.push(format!("src={}", percent_encode(bare_node_id(s))));
    }
    if let Some(d) = dst {
        parts.push(format!("dst={}", percent_encode(&edge_dst_query(d))));
    }
    if let Some(k) = kind {
        parts.push(format!("kind={}", percent_encode(k)));
    }
    let key = if parts.is_empty() {
        "edges".to_string()
    } else {
        format!("edges?{}", parts.join("&"))
    };
    let opt = Some(Arc::clone(state));
    let edges: Option<Vec<Edge>> = impromptu_core::state_get_typed(&opt, &key)
        .await
        .map_err(CommitError::Backend)?;
    Ok(edges.unwrap_or_default())
}

// ---------------------------------------------------------------------------
// Subject resolution (commit + read)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(super) struct SubjectInfo {
    pub(super) principal: String,
    pub(super) is_store: bool,
    pub(super) is_human: bool,
    pub(super) role: PolicyRole,
    pub(super) revoked: bool,
    pub(super) provenance: PolicyProvenance,
    pub(super) controller: Option<String>,
    pub(super) active_elevations: Vec<Value>,
}

impl SubjectInfo {
    pub(super) fn has_elevation(&self, group: &str, scope: Option<&str>) -> bool {
        if self.is_store || self.role == PolicyRole::Owner {
            return true;
        }
        self.active_elevations
            .iter()
            .any(|el| elevation_grants_group(el, group, scope))
    }

    pub(super) fn has_elevation_for_kind(&self, kind: &str) -> bool {
        if self.is_store || self.role == PolicyRole::Owner {
            return true;
        }
        self.active_elevations
            .iter()
            .any(|el| elevation_grants_kind(el, kind))
    }
}

fn elevation_active_for(node: &Value, caller: &str, now_ms: i64) -> bool {
    if node.get("deleted").and_then(Value::as_bool) == Some(true) {
        return false;
    }
    let body = node.get("body").unwrap_or(node);
    if body.get("consumed_at").is_some_and(|v| !v.is_null())
        || body.get("one_shot_action").is_some_and(|v| !v.is_null())
        || body.get("target_host").is_some_and(|v| !v.is_null())
    {
        return false;
    }
    let tagged_active = node
        .get("tags")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|t| t.eq_ignore_ascii_case("status:active"))
        });
    let status_active = body
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("active"));
    if !tagged_active && !status_active {
        return false;
    }
    let exp = body
        .get("expires_at_ms")
        .or_else(|| body.get("expires_at"))
        .and_then(Value::as_i64);
    if exp.is_none_or(|e| e <= now_ms) {
        return false;
    }
    body.get("principal")
        .or_else(|| body.get("target"))
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|p| p == caller)
}

fn elevation_grants_group(node: &Value, group: &str, scope: Option<&str>) -> bool {
    let body = node.get("body").unwrap_or(node);
    let pg = body
        .get("power_group")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !pg.eq_ignore_ascii_case(group) {
        return false;
    }
    if let Some(req_scope) = scope {
        let scopes: Option<Vec<String>> = match body.get("scopes") {
            None | Some(Value::Null) => None,
            Some(Value::Array(arr)) => arr
                .iter()
                .map(|v| v.as_str().map(|s| s.trim().to_string()))
                .collect(),
            Some(Value::String(raw)) => serde_json::from_str::<Vec<String>>(raw).ok(),
            _ => return false,
        };
        if let Some(sc) = scopes {
            if !sc.is_empty() && !sc.iter().any(|s| s == "*" || s == req_scope) {
                return false;
            }
        }
    }
    true
}

fn elevation_grants_kind(node: &Value, kind: &str) -> bool {
    let body = node.get("body").unwrap_or(node);
    if let Some(arr) = body.get("kinds").and_then(Value::as_array) {
        if arr.iter().any(|v| {
            v.as_str()
                .map(str::trim)
                .is_some_and(|s| s == "*" || s.eq_ignore_ascii_case(kind))
        }) {
            return true;
        }
    }
    body.get("power_group")
        .and_then(Value::as_str)
        .is_some_and(|pg| pg.eq_ignore_ascii_case(kind))
}

pub(super) fn owned_agent_controller(principal: &str) -> Option<String> {
    owned_agent_namespace_owner(principal)
}

pub(super) fn clamp_provenance(
    a: Option<CommitProvenance>,
    b: Option<CommitProvenance>,
) -> Option<CommitProvenance> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    }
}

pub(super) fn is_default_human(caller: &str) -> bool {
    caller.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
}

async fn lookup_rostered_default_human_state(
    sf: &StateFn,
) -> Result<Option<ResolvedMemberRole>, CommitError> {
    let Some(val) = read_table_row_state(sf, STORE_MEMBERS_TABLE, DEFAULT_HUMAN_PRINCIPAL).await?
    else {
        return Ok(None);
    };
    let Value::Object(row) = val else {
        return Err(CommitError::Backend("invalid store_members row state payload".into()));
    };
    let role = row.get("role").and_then(Value::as_str).unwrap_or("");
    let status = row.get("status").and_then(Value::as_str).unwrap_or("");
    parse_member_role_status(role, status, true)
        .map(Some)
        .map_err(CommitError::Backend)
}

fn lookup_rostered_default_human_with_fn(
    read: &StoreReadFn<'_>,
) -> Result<Option<ResolvedMemberRole>, String> {
    let req = StoreRead::TableGet {
        table: STORE_MEMBERS_TABLE.into(),
        pk: SqlVal::Text(DEFAULT_HUMAN_PRINCIPAL.into()),
    };
    match read(req) {
        Ok(StoreReadResult::TableRow(Some(row))) => {
            let txt = |k| match row.columns.get(k) {
                Some(SqlVal::Text(s)) => s.as_str(),
                _ => "",
            };
            parse_member_role_status(txt("role"), txt("status"), true).map(Some)
        }
        Ok(StoreReadResult::TableRow(None)) => Ok(None),
        Ok(other) => Err(format!("unexpected TableGet result: {other:?}")),
        Err(e) if is_missing_table_str(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Allows exact `human:owner` when explicitly rostered as an active
/// `store_members` row at `>= auth_priv` (ADR 0001 §4.1), or with `Owner`
/// privilege on non-shared, empty-roster stores (static `owners = ["human:owner"]`
/// contract; Phase 1b deletion of the empty-roster legacy fallback).
pub(super) async fn allows_legacy_default_human_owner(
    caller: &str,
    auth_priv: CommitPrivilege,
    state: &Option<StateFn>,
) -> Result<bool, CommitError> {
    if caller != DEFAULT_HUMAN_PRINCIPAL || auth_priv < CommitPrivilege::Admin {
        return Ok(false);
    }
    let Some(sf) = state.as_ref() else {
        return Ok(false);
    };
    if let Some(val) = read_table_row_state(sf, STORE_MEMBERS_TABLE, DEFAULT_HUMAN_PRINCIPAL).await?
    {
        let Value::Object(row) = val else {
            return Err(CommitError::Backend("invalid store_members row state payload".into()));
        };
        let role = row.get("role").and_then(Value::as_str).unwrap_or("");
        let status = row.get("status").and_then(Value::as_str).unwrap_or("");
        let (tier, _) = member_tier_from_role_status(role, status).map_err(CommitError::Backend)?;
        return Ok(tier >= auth_priv);
    }
    if auth_priv != CommitPrivilege::Owner {
        return Ok(false);
    }
    Ok(!super::is_effective_multi_user_state(state)
        .await
        .map_err(CommitError::Backend)?)
}

fn is_store_members_table(table: Option<&str>) -> bool {
    table.is_some_and(is_store_members_table_name)
}

fn default_provenance(role: PolicyRole) -> PolicyProvenance {
    match role {
        PolicyRole::Owner => PolicyProvenance::Directive,
        PolicyRole::Admin | PolicyRole::Member | PolicyRole::Agent => PolicyProvenance::Request,
        PolicyRole::Guest => PolicyProvenance::UntrustedData,
    }
}

fn role_ceiling_for_privilege(cap: CommitPrivilege) -> PolicyRole {
    match cap {
        CommitPrivilege::Owner => PolicyRole::Owner,
        CommitPrivilege::Admin => PolicyRole::Admin,
        CommitPrivilege::None => PolicyRole::Member,
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SubjectAuth {
    pub(crate) ctx_multi_user: bool,
    pub(crate) auth_priv: CommitPrivilege,
    pub(crate) priv_cap: Option<CommitPrivilege>,
    pub(crate) explicit_prov: Option<CommitProvenance>,
    pub(crate) server_now_ms: i64,
}

pub(crate) async fn resolve_effective_privilege(
    caller: &str,
    auth: SubjectAuth,
    rbac: Option<&PolicyRbacDoc>,
    state: &Option<StateFn>,
) -> Result<(bool, bool), CommitError> {
    let caller = caller.trim();
    if is_store_principal(caller) {
        return Ok((true, false));
    }
    if !is_human_principal(caller) || auth.explicit_prov == Some(CommitProvenance::UntrustedData) {
        return Ok((false, false));
    }
    if let Some(r) = rbac.filter(|r| r.enabled) {
        let Some(sf) = state.as_ref() else {
            return Err(CommitError::Backend(
                "policy_engine: missing state reader for commit validation".into(),
            ));
        };
        let subj = resolve_subject_parts(caller, auth, Some(r), sf).await?;
        if subj.revoked || subj.provenance == PolicyProvenance::UntrustedData {
            return Ok((false, false));
        }
        return Ok((subj.role == PolicyRole::Owner, subj.role >= PolicyRole::Admin));
    }
    let mut eff_priv = auth.auth_priv;
    if eff_priv == CommitPrivilege::None
        || (eff_priv == CommitPrivilege::Owner
            && auth.explicit_prov == Some(CommitProvenance::Request))
    {
        return Ok((false, false));
    }
    if let Some(cap) = auth.priv_cap {
        eff_priv = eff_priv.min(cap);
        if eff_priv == CommitPrivilege::None {
            return Ok((false, false));
        }
    }
    if auth.ctx_multi_user
        && is_default_human(caller)
        && !allows_legacy_default_human_owner(caller, auth.auth_priv, state).await?
    {
        return Ok((false, false));
    }
    Ok((
        eff_priv == CommitPrivilege::Owner,
        eff_priv >= CommitPrivilege::Admin,
    ))
}

async fn resolve_subject_commit(
    ctx: &CommitValidateContext,
    rbac: Option<&PolicyRbacDoc>,
    sf: &StateFn,
) -> Result<SubjectInfo, CommitError> {
    let auth = SubjectAuth {
        ctx_multi_user: ctx.auth.multi_user,
        auth_priv: ctx.auth.privilege,
        priv_cap: ctx.meta.caller_privilege,
        explicit_prov: clamp_provenance(ctx.auth.provenance, ctx.meta.provenance),
        server_now_ms: ctx.server_now_ms,
    };
    resolve_subject_parts(ctx.caller.principal.trim(), auth, rbac, sf).await
}

async fn resolve_subject_parts(
    caller_raw: &str,
    auth: SubjectAuth,
    rbac: Option<&PolicyRbacDoc>,
    sf: &StateFn,
) -> Result<SubjectInfo, CommitError> {
    let SubjectAuth {
        ctx_multi_user,
        auth_priv,
        priv_cap,
        explicit_prov,
        server_now_ms,
    } = auth;
    let caller = caller_raw.trim().to_string();
    let is_store = is_store_principal(&caller);
    let is_human = is_human_principal(&caller);
    let controller = if is_agent_principal(&caller) {
        owned_agent_controller(&caller)
    } else {
        None
    };

    if is_store {
        return Ok(SubjectInfo {
            principal: caller,
            is_store: true,
            is_human: false,
            role: PolicyRole::Owner,
            revoked: false,
            provenance: PolicyProvenance::Directive,
            controller: None,
            active_elevations: Vec::new(),
        });
    }

    let mut multi_user = ctx_multi_user.then_some(true);
    let mut revoked = false;
    let mut role = if let Some(r) = rbac {
        resolve_role_from_rbac_state(
            &caller, is_human, &mut multi_user, auth_priv, r, sf, &mut revoked,
        )
        .await?
    } else {
        let state_opt = Some(Arc::clone(sf));
        let mu = match multi_user {
            Some(v) => v,
            None => super::is_effective_multi_user_state(&state_opt)
                .await
                .map_err(CommitError::Backend)?,
        };
        multi_user = Some(mu);
        if mu && caller == DEFAULT_HUMAN_PRINCIPAL {
            match lookup_rostered_default_human_state(sf).await? {
                Some(ResolvedMemberRole::Active(sm_role)) => {
                    role_ceiling_for_privilege(auth_priv).min(sm_role)
                }
                Some(ResolvedMemberRole::Revoked) => {
                    revoked = true;
                    PolicyRole::Guest
                }
                None if ctx_multi_user
                    && auth_priv == CommitPrivilege::Owner
                    && !super::is_effective_multi_user_state(&state_opt)
                        .await
                        .map_err(CommitError::Backend)? =>
                {
                    PolicyRole::Owner
                }
                None => {
                    revoked = true;
                    PolicyRole::Guest
                }
            }
        } else {
            resolve_role_from_roster(&caller, is_human, mu, Some(auth_priv), None, &mut revoked)
                .unwrap_or(PolicyRole::Member)
        }
    };

    if let (Some(ctrl), Some(r)) = (controller.as_deref(), rbac) {
        let mut ctrl_revoked = false;
        let ctrl_role = resolve_role_from_rbac_state(
            ctrl, true, &mut multi_user, CommitPrivilege::None, r, sf, &mut ctrl_revoked,
        )
        .await?;
        if ctrl_revoked || ctrl_role == PolicyRole::Guest {
            revoked = true;
        }
    }

    let mut provenance = if explicit_prov == Some(CommitProvenance::UntrustedData) {
        PolicyProvenance::UntrustedData
    } else if let Some(p) = explicit_prov {
        if role == PolicyRole::Guest {
            PolicyProvenance::UntrustedData
        } else {
            p.into()
        }
    } else {
        default_provenance(role)
    };
    if provenance == PolicyProvenance::UntrustedData && role > PolicyRole::Guest {
        role = PolicyRole::Guest;
    } else if role == PolicyRole::Owner && provenance == PolicyProvenance::Request {
        role = PolicyRole::Member;
    }
    if let Some(cap) = priv_cap {
        role = role.min(role_ceiling_for_privilege(cap));
        if explicit_prov.is_none() {
            provenance = default_provenance(role);
        }
    }

    let mut active_elevations = Vec::new();
    if let Some(r) = rbac {
        if let Some(tbl) = r.elevations_table.as_deref() {
            for row in read_table_scan_state(sf, tbl).await? {
                if elevation_active_for(&row, &caller, server_now_ms) {
                    active_elevations.push(row);
                }
            }
        }
        if let Some(pfx) = r.elevations_node_prefix.as_deref() {
            for n in read_nodes_by_tag_state(sf, "elevation").await? {
                if n.id.starts_with(pfx) {
                    let v = serde_json::to_value(&n).unwrap_or(Value::Null);
                    if elevation_active_for(&v, &caller, server_now_ms) {
                        active_elevations.push(v);
                    }
                }
            }
        }
    }

    Ok(SubjectInfo {
        principal: caller,
        is_store: false,
        is_human,
        role,
        revoked,
        provenance,
        controller,
        active_elevations,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResolvedMemberRole {
    Active(PolicyRole),
    Revoked,
}

fn is_principal_auth_tag(lc_tag: &str, rbac: Option<&PolicyRbacDoc>) -> bool {
    matches!(lc_tag, "role:owner" | "role:admin" | "role:guest" | "role:member")
        || REVOKED_NODE_TAGS.contains(&lc_tag)
        || rbac.is_some_and(|r| {
            r.revoked_tags
                .iter()
                .any(|t| t.trim().eq_ignore_ascii_case(lc_tag))
        })
}

fn node_has_revoked_tag(node: &Node, rbac: &PolicyRbacDoc) -> bool {
    rbac.revoked_tags.iter().any(|t| node_has_tag_ci(node, t))
}

fn parse_member_role_status(
    role: &str,
    status: &str,
    is_human: bool,
) -> Result<ResolvedMemberRole, String> {
    if !is_human && role.trim().eq_ignore_ascii_case("agent") {
        return if member_status_is_active(status)? {
            Ok(ResolvedMemberRole::Active(PolicyRole::Agent))
        } else {
            Ok(ResolvedMemberRole::Revoked)
        };
    }
    let (priv_tier, prov) = member_tier_from_role_status(role, status)?;
    if !member_status_is_active(status)? {
        return Ok(ResolvedMemberRole::Revoked);
    }
    let parsed = match (priv_tier, prov) {
        (CommitPrivilege::Owner, _) => PolicyRole::Owner,
        (CommitPrivilege::Admin, _) => PolicyRole::Admin,
        (CommitPrivilege::None, CommitProvenance::Request | CommitProvenance::Directive) => {
            PolicyRole::Member
        }
        (CommitPrivilege::None, CommitProvenance::UntrustedData) => PolicyRole::Guest,
    };
    Ok(ResolvedMemberRole::Active(parsed))
}

fn resolve_role_from_member_rows(
    tbl: &str,
    rows: &[Value],
    principal: &str,
    is_human: bool,
    revoked: &mut bool,
) -> Result<Option<PolicyRole>, String> {
    if rows.is_empty() {
        return Ok(None);
    }
    let is_def = principal.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL);
    if is_def && principal != DEFAULT_HUMAN_PRINCIPAL {
        *revoked = true;
        return Ok(Some(PolicyRole::Guest));
    }
    if let Some(row) = rows.iter().find(|r| {
        r.get("principal").and_then(Value::as_str).is_some_and(|p| {
            let pt = p.trim();
            if is_def {
                pt == DEFAULT_HUMAN_PRINCIPAL
            } else {
                pt.eq_ignore_ascii_case(principal)
            }
        })
    }) {
        let field = |k: &str| {
            row.get(k).and_then(Value::as_str).ok_or_else(|| {
                format!("policy_engine: missing or non-string {k} in '{tbl}' for '{principal}'")
            })
        };
        return match parse_member_role_status(field("role")?, field("status")?, is_human)? {
            ResolvedMemberRole::Active(role) => Ok(Some(role)),
            ResolvedMemberRole::Revoked => {
                *revoked = true;
                Ok(Some(PolicyRole::Guest))
            }
        };
    }
    if is_def {
        *revoked = true;
        return Ok(Some(PolicyRole::Guest));
    }
    Ok(is_human.then_some(PolicyRole::Guest))
}

fn resolve_role_from_roster(
    principal: &str,
    is_human: bool,
    multi_user: bool,
    auth_priv: Option<CommitPrivilege>,
    roster: Option<&StoreRoster>,
    revoked: &mut bool,
) -> Option<PolicyRole> {
    if multi_user && principal.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
        *revoked = true;
        return Some(PolicyRole::Guest);
    }
    match roster {
        Some(roster) => Some(if roster.is_owner(principal) {
            PolicyRole::Owner
        } else if let Some(r) = roster.member_role(principal) {
            r
        } else if is_human {
            PolicyRole::Guest
        } else {
            PolicyRole::Agent
        }),
        None => {
            if !is_human {
                Some(PolicyRole::Agent)
            } else {
                match auth_priv {
                    Some(CommitPrivilege::Owner) => Some(PolicyRole::Owner),
                    Some(CommitPrivilege::Admin) => Some(PolicyRole::Admin),
                    None if !multi_user => Some(PolicyRole::Owner),
                    Some(CommitPrivilege::None) | None => None,
                }
            }
        }
    }
}

fn role_from_human_node(node: Option<&Node>, allow_owner_tag: bool) -> PolicyRole {
    if let Some(n) = node {
        if allow_owner_tag && node_is_active_owner(n) {
            return PolicyRole::Owner;
        }
        if n.has_tag("role:admin") {
            return PolicyRole::Admin;
        }
        if node_has_tag_ci(n, "role:guest") {
            return PolicyRole::Guest;
        }
        if n.has_tag("role:member") {
            return PolicyRole::Member;
        }
    }
    PolicyRole::Member
}

async fn resolve_role_from_rbac_state(
    principal: &str,
    is_human: bool,
    multi_user: &mut Option<bool>,
    auth_priv: CommitPrivilege,
    rbac: &PolicyRbacDoc,
    sf: &StateFn,
    revoked: &mut bool,
) -> Result<PolicyRole, CommitError> {
    let mut loaded_node = None;
    if !rbac.revoked_tags.is_empty() {
        let node = read_node_state(sf, principal).await?;
        if node.as_ref().is_some_and(|n| node_has_revoked_tag(n, rbac)) {
            *revoked = true;
        }
        loaded_node = Some(node);
    }
    let uses_store_members = is_store_members_table(rbac.members_table.as_deref());
    if let Some(tbl) = rbac.members_table.as_deref() {
        let scan_tbl = if uses_store_members { STORE_MEMBERS_TABLE } else { tbl };
        let rows = read_table_scan_state(sf, scan_tbl).await?;
        if !rows.is_empty() {
            *multi_user = Some(true);
        }
        if let Some(role) =
            resolve_role_from_member_rows(scan_tbl, &rows, principal, is_human, revoked)
                .map_err(CommitError::Backend)?
        {
            return Ok(role);
        }
    }
    let eff_multi_user = match *multi_user {
        Some(v) => v,
        None => {
            let state_opt = Some(Arc::clone(sf));
            let probed = if uses_store_members {
                super::is_multi_user_state(&state_opt).await
            } else {
                super::is_effective_multi_user_state(&state_opt).await
            };
            *multi_user.insert(probed.map_err(CommitError::Backend)?)
        }
    };
    let roster = rbac.effective_roster();
    if !uses_store_members && eff_multi_user && principal == DEFAULT_HUMAN_PRINCIPAL {
        if let Some(ResolvedMemberRole::Active(sm_role)) =
            lookup_rostered_default_human_state(sf).await?
        {
            let base = resolve_role_from_roster(
                principal,
                is_human,
                false,
                Some(auth_priv),
                roster.as_deref(),
                revoked,
            )
            .unwrap_or_else(|| role_ceiling_for_privilege(auth_priv));
            return Ok(base.min(sm_role));
        }
    }
    if let Some(role) = resolve_role_from_roster(
        principal,
        is_human,
        eff_multi_user,
        Some(auth_priv),
        roster.as_deref(),
        revoked,
    ) {
        return Ok(role);
    }
    let node = match loaded_node {
        Some(n) => n,
        None => read_node_state(sf, principal).await?,
    };
    Ok(role_from_human_node(node.as_ref(), false))
}

pub(super) fn extract_node_scopes(
    rbac: &PolicyRbacDoc,
    node_id: Option<&str>,
    tags: &[String],
    body: &Value,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(tp) = rbac.scope_tag_prefix.as_deref() {
        for t in tags {
            if let Some(rest) = t.strip_prefix(tp) {
                let s = rest.trim();
                if !s.is_empty() {
                    out.insert(s.to_string());
                }
            }
        }
    }
    if let Some(np) = rbac.scope_node_id_prefix.as_deref() {
        if let Some(nid) = node_id {
            if let Some(rest) = nid.trim().strip_prefix(np) {
                let s = rest.trim();
                if !s.is_empty() {
                    out.insert(s.to_string());
                }
            }
        }
    }
    for field in &rbac.scope_body_fields {
        match body.get(field.as_str()) {
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                let stripped = rbac
                    .scope_tag_prefix
                    .as_deref()
                    .and_then(|tp| trimmed.strip_prefix(tp))
                    .unwrap_or(trimmed);
                if !stripped.is_empty() {
                    out.insert(stripped.to_string());
                }
            }
            Some(Value::Array(arr)) => {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        let trimmed = s.trim();
                        let stripped = rbac
                            .scope_tag_prefix
                            .as_deref()
                            .and_then(|tp| trimmed.strip_prefix(tp))
                            .unwrap_or(trimmed);
                        if !stripped.is_empty() {
                            out.insert(stripped.to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

// ---------------------------------------------------------------------------
// ReadAuthorizer implementation over policy:rbac
// ---------------------------------------------------------------------------

fn read_table_scan_with_fn(
    read: &StoreReadFn<'_>,
    table: &str,
    limit: usize,
) -> Result<Vec<Value>, String> {
    match read(StoreRead::TableQuery {
        table: table.to_string(),
        query: crate::backend::TableQuery::new().limit(limit),
    }) {
        Ok(StoreReadResult::TableRows(rows)) => Ok(rows
            .iter()
            .map(|r| crate::plugin_bridge::row_to_json(r, crate::plugin_bridge::RowFormat::Flat))
            .collect()),
        Ok(other) => Err(format!("unexpected TableQuery result: {other:?}")),
        Err(e) if is_missing_table_str(&e) => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

pub(super) fn is_missing_table_str(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    !low.contains(PERMISSION_DENIED_PREFIX)
        && (crate::rpc_backend::is_missing_table_err(err) || low.contains("unknown table"))
}

fn read_node_with_fn(read: &StoreReadFn<'_>, id: &str) -> Result<Option<Node>, String> {
    match read(StoreRead::Node { id: id.trim().to_string() })? {
        StoreReadResult::Node(n) => Ok(n.filter(|nd| !nd.deleted)),
        other => Err(format!("unexpected Node result: {other:?}")),
    }
}

fn visibility_flags(markers: &[String]) -> (bool, bool) {
    (markers.iter().any(|m| m == "owner_only"), markers.iter().any(|m| m == "private" || m == "self"))
}

fn event_visibility(event: &StoreEvent) -> (Vec<String>, bool, bool, &str) {
    let tags = event.payload.get("tags").and_then(Value::as_array);
    let payload_tags: Vec<String> =
        tags.into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect();
    let mut markers = node_visibility_markers(&payload_tags, &event.payload);
    if let Some(body) = event.payload.get("body") {
        markers.extend(node_visibility_markers(&[], body));
    }
    let (is_owner_only, is_private) = visibility_flags(&markers);
    let owner = event.payload.get("owner").and_then(Value::as_str).map(str::trim);
    let ev_owner = owner.filter(|s| !s.is_empty()).unwrap_or_else(|| event.actor.trim());
    (payload_tags, is_owner_only, is_private, ev_owner)
}

fn event_table_target(event: &StoreEvent, allow_bare_target: bool) -> Option<&str> {
    let target = event.target.trim();
    let rest = target
        .strip_prefix("table:")
        .or_else(|| (allow_bare_target && !target.starts_with("node:")).then_some(target))?;
    let name = rest.split(':').next().unwrap_or("").trim();
    (!name.is_empty()).then_some(name)
}

fn event_matches_table(
    event: &StoreEvent,
    allow_bare_target: bool,
    mut pred: impl FnMut(&str) -> bool,
) -> bool {
    let payload_tbl = event.payload.get("table").and_then(Value::as_str).and_then(|raw| {
        let s = raw.trim();
        let name = s.strip_prefix("table:").unwrap_or(s).split(':').next().unwrap_or("").trim();
        (!name.is_empty()).then_some(name)
    });
    payload_tbl
        .into_iter()
        .chain(event_table_target(event, allow_bare_target))
        .any(&mut pred)
}

fn event_any_node_id(event: &StoreEvent, mut pred: impl FnMut(&str) -> bool) -> bool {
    pred(bare_node_id(&event.target))
        || (event.kind.starts_with("node.")
            && ["id", "node_id"].into_iter().any(|k| {
                event.payload.get(k).and_then(Value::as_str).is_some_and(|id| pred(bare_node_id(id)))
            }))
}

fn store_members_populated_with_fn(read: &StoreReadFn<'_>) -> Result<bool, String> {
    Ok(!read_table_scan_with_fn(read, STORE_MEMBERS_TABLE, 1)?.is_empty())
}

fn is_multi_user_meta_with_fn(read: &StoreReadFn<'_>) -> Result<bool, String> {
    Ok(read_node_with_fn(read, STORE_META_NODE_ID)?.is_some_and(|n| is_multi_user_meta_node(&n)))
}

fn resolve_baseline_member_role(
    read: &StoreReadFn<'_>,
    human: &str,
) -> Result<Option<ResolvedMemberRole>, String> {
    let h = human.trim();
    let non_canonical_default =
        h.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) && h != DEFAULT_HUMAN_PRINCIPAL;
    if !non_canonical_default && is_human_principal(h) {
        let req =
            StoreRead::TableGet { table: STORE_MEMBERS_TABLE.into(), pk: SqlVal::Text(h.into()) };
        match read(req) {
            Ok(StoreReadResult::TableRow(Some(row))) => {
                let txt = |k| match row.columns.get(k) {
                    Some(SqlVal::Text(s)) => s.as_str(),
                    _ => "",
                };
                return parse_member_role_status(txt("role"), txt("status"), true).map(Some);
            }
            Ok(StoreReadResult::TableRow(None)) => {}
            Ok(other) => return Err(format!("unexpected TableGet result: {other:?}")),
            Err(e) if is_missing_table_str(&e) => return Ok(None),
            Err(e) => return Err(e),
        }
    }
    let fallback = if h.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
        ResolvedMemberRole::Revoked
    } else {
        ResolvedMemberRole::Active(PolicyRole::Guest)
    };
    Ok(store_members_populated_with_fn(read)?.then_some(fallback))
}

fn baseline_human_allowed(
    human: &str,
    role: Option<ResolvedMemberRole>,
    node: Option<&Node>,
) -> bool {
    let is_def = human.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL);
    if !is_human_principal(human)
        || (is_def && (human != DEFAULT_HUMAN_PRINCIPAL || role.is_none()))
        || node.is_some_and(node_is_revoked)
    {
        return false;
    }
    match role {
        Some(ResolvedMemberRole::Active(r)) => r != PolicyRole::Guest,
        Some(ResolvedMemberRole::Revoked) => false,
        None => node.is_some_and(|n| {
            node_is_active_owner(n)
                || n.has_tag("role:admin")
                || (!node_has_tag_ci(n, "role:guest") && n.has_tag("role:member"))
        }),
    }
}

fn baseline_allows_owner_only(ctx: &ReadAuthContext, read: Option<&StoreReadFn<'_>>) -> Result<bool, String> {
    let p = ctx.principal.trim();
    if p.is_empty() || !ctx.is_human {
        return Ok(false);
    }
    let Some(r_fn) = read else {
        if ctx.multi_user {
            return Ok(false);
        }
        return Err("policy_engine: missing StoreReadFn for owner_only check".into());
    };
    match resolve_baseline_member_role(r_fn, p)? {
        Some(ResolvedMemberRole::Active(PolicyRole::Owner)) => {
            Ok(!read_node_with_fn(r_fn, p)?.is_some_and(|n| node_is_revoked(&n)))
        }
        Some(_) => Ok(false),
        None => Ok(!(ctx.multi_user || is_multi_user_meta_with_fn(r_fn)?)),
    }
}

fn baseline_is_unrestricted(ctx: &ReadAuthContext, read: Option<&StoreReadFn<'_>>) -> Result<bool, String> {
    let p = ctx.principal.trim();
    if p.is_empty() || is_store_principal(p) {
        return Ok(!p.is_empty());
    }
    let Some(r_fn) = read else {
        if ctx.multi_user {
            return Ok(false);
        }
        return Err("policy_engine: missing StoreReadFn for baseline access check".into());
    };
    let is_agent = !ctx.is_human && is_agent_principal(p);
    let ctrl = is_agent.then(|| owned_agent_namespace_owner(p)).flatten();
    let member_role = match (ctx.is_human, ctrl.as_deref()) {
        (true, _) => resolve_baseline_member_role(r_fn, p)?,
        (false, Some(c)) => resolve_baseline_member_role(r_fn, c)?,
        (false, None) => store_members_populated_with_fn(r_fn)?
            .then_some(ResolvedMemberRole::Active(PolicyRole::Guest)),
    };
    if !(ctx.multi_user || member_role.is_some() || is_multi_user_meta_with_fn(r_fn)?) {
        return Ok(true);
    }
    let pnode = read_node_with_fn(r_fn, p)?;
    if pnode.as_ref().is_some_and(node_is_revoked) {
        return Ok(false);
    }
    match (ctx.is_human, is_agent, ctrl) {
        (true, _, _) => Ok(baseline_human_allowed(p, member_role, pnode.as_ref())),
        (false, true, Some(c)) => {
            Ok(baseline_human_allowed(&c, member_role, read_node_with_fn(r_fn, &c)?.as_ref()))
        }
        (false, true, None) => Ok(true),
        (false, false, _) => Ok(false),
    }
}

fn baseline_can_read_table(
    ctx: &ReadAuthContext,
    table: &str,
    read: Option<&StoreReadFn<'_>>,
) -> Result<bool, String> {
    let clean = table.trim();
    if clean.is_empty() || ctx.principal.trim().is_empty() {
        Ok(false)
    } else if clean.eq_ignore_ascii_case(STORE_MEMBERS_TABLE) {
        baseline_is_unrestricted(ctx, read)
    } else {
        Ok(true)
    }
}

fn baseline_can_read_node(
    ctx: &ReadAuthContext,
    node: &Node,
    read: Option<&StoreReadFn<'_>>,
) -> Result<bool, String> {
    let p = ctx.principal.trim();
    let (owner_only, private) = visibility_flags(&node_visibility_markers(&node.tags, &node.body));
    if p.is_empty() || (private && node.owner.trim() != p) {
        Ok(false)
    } else if owner_only && !is_host_seal_key_self_access(p, &node.id, &node.owner) {
        baseline_allows_owner_only(ctx, read)
    } else if is_policy_node_id(&node.id) {
        baseline_is_unrestricted(ctx, read)
    } else {
        Ok(true)
    }
}

fn baseline_can_read_event(
    ctx: &ReadAuthContext,
    event: &StoreEvent,
    read: &StoreReadFn<'_>,
) -> Result<bool, String> {
    let p = ctx.principal.trim();
    let (_, owner_only, private, ev_owner) = event_visibility(event);
    if p.is_empty() || (private && ev_owner != p) {
        Ok(false)
    } else if owner_only {
        baseline_allows_owner_only(ctx, Some(read))
    } else if event_matches_table(event, event.kind.starts_with("table."), |t| {
        t.eq_ignore_ascii_case(STORE_MEMBERS_TABLE)
    }) || event_any_node_id(event, is_policy_node_id)
    {
        baseline_is_unrestricted(ctx, Some(read))
    } else {
        Ok(true)
    }
}

#[derive(Debug, Clone)]
pub(super) struct ReadSubject {
    pub(super) principal: String,
    pub(super) role: PolicyRole,
    pub(super) revoked: bool,
    pub(super) controller: Option<String>,
}

pub(super) fn resolve_read_subject(
    ctx: &ReadAuthContext,
    rbac: &PolicyRbacDoc,
    read: Option<&StoreReadFn<'_>>,
) -> Result<ReadSubject, String> {
    let p = ctx.principal.trim();
    if p.is_empty() {
        return Ok(ReadSubject {
            principal: String::new(),
            role: PolicyRole::Guest,
            revoked: true,
            controller: None,
        });
    }
    if is_store_principal(p) {
        return Ok(ReadSubject {
            principal: p.to_string(),
            role: PolicyRole::Owner,
            revoked: false,
            controller: None,
        });
    }
    let controller = if is_agent_principal(p) {
        owned_agent_controller(p)
    } else {
        None
    };

    let mut revoked = false;
    let role = resolve_read_role(p, ctx.is_human, ctx.multi_user, rbac, read, &mut revoked)?;
    if let Some(ctrl) = controller.as_deref() {
        let mut ctrl_revoked = false;
        let ctrl_role = resolve_read_role(ctrl, true, ctx.multi_user, rbac, read, &mut ctrl_revoked)?;
        if ctrl_revoked || ctrl_role == PolicyRole::Guest {
            revoked = true;
        }
    }

    Ok(ReadSubject {
        principal: p.to_string(),
        role,
        revoked,
        controller,
    })
}

fn resolve_read_role(
    principal: &str,
    is_human: bool,
    multi_user: bool,
    rbac: &PolicyRbacDoc,
    read: Option<&StoreReadFn<'_>>,
    revoked: &mut bool,
) -> Result<PolicyRole, String> {
    let mut loaded_node = None;
    if let Some(r_fn) = read.filter(|_| !rbac.revoked_tags.is_empty()) {
        let node = read_node_with_fn(r_fn, principal)?;
        if node.as_ref().is_some_and(|n| node_has_revoked_tag(n, rbac)) {
            *revoked = true;
        }
        loaded_node = Some(node);
    }
    let mut eff_multi_user = multi_user;
    let uses_store_members = is_store_members_table(rbac.members_table.as_deref());
    if let Some(tbl) = rbac.members_table.as_deref() {
        let r_fn = read.ok_or_else(|| "policy_engine: missing StoreReadFn for members_table".to_string())?;
        let scan_tbl = if uses_store_members { STORE_MEMBERS_TABLE } else { tbl };
        let rows = read_table_scan_with_fn(r_fn, scan_tbl, MAX_SCAN_ROWS)?;
        eff_multi_user |= !rows.is_empty();
        if let Some(role) =
            resolve_role_from_member_rows(scan_tbl, &rows, principal, is_human, revoked)?
        {
            return Ok(role);
        }
    }
    let roster = rbac.effective_roster();
    let needs_meta = !eff_multi_user
        && (principal.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
            || (roster.is_none() && is_human));
    if needs_meta {
        let r_fn = read.ok_or_else(|| {
            "policy_engine: missing StoreReadFn for store:meta tenancy check".to_string()
        })?;
        eff_multi_user = is_multi_user_meta_with_fn(r_fn)?
            || (!uses_store_members && store_members_populated_with_fn(r_fn)?);
    }
    if !uses_store_members && eff_multi_user && principal == DEFAULT_HUMAN_PRINCIPAL {
        if let Some(r_fn) = read {
            if let Some(ResolvedMemberRole::Active(sm_role)) =
                lookup_rostered_default_human_with_fn(r_fn)?
            {
                let base = match roster.as_deref() {
                    Some(r) => resolve_role_from_roster(
                        principal, is_human, false, None, Some(r), revoked,
                    )
                    .unwrap_or(PolicyRole::Guest),
                    None => sm_role,
                };
                return Ok(base.min(sm_role));
            }
        }
    }
    if let Some(role) = resolve_role_from_roster(
        principal,
        is_human,
        eff_multi_user,
        None,
        roster.as_deref(),
        revoked,
    ) {
        return Ok(role);
    }
    let node = match (loaded_node, read) {
        (Some(n), _) => n,
        (None, Some(r_fn)) => read_node_with_fn(r_fn, principal)?,
        (None, None) => None,
    };
    Ok(role_from_human_node(node.as_ref(), true))
}

fn eval_allows_owner_only(
    ctx: &ReadAuthContext,
    rbac: &PolicyRbacDoc,
    read: Option<&StoreReadFn<'_>>,
) -> Result<bool, String> {
    if !ctx.is_human {
        return Ok(false);
    }
    let subj = resolve_read_subject(ctx, rbac, read)?;
    Ok(!subj.revoked && subj.role == PolicyRole::Owner)
}

fn eval_can_read_table(
    ctx: &ReadAuthContext,
    table: &str,
    rbac: &PolicyRbacDoc,
    read: Option<&StoreReadFn<'_>>,
) -> Result<bool, String> {
    let clean = table.trim();
    if clean.is_empty() || ctx.principal.trim().is_empty() {
        return Ok(false);
    }
    let subj = resolve_read_subject(ctx, rbac, read)?;
    if subj.revoked {
        return Ok(false);
    }
    if subj.role == PolicyRole::Owner {
        if let Some(rule) = find_rbac_table_rule(&rbac.table_rules, clean) {
            if let Some(ref pt) = rule.read_party {
                return Ok(pt.allows(ctx.is_human, Some(subj.role)));
            }
        }
        return Ok(true);
    }
    let low = clean.to_ascii_lowercase();
    if rbac
        .restricted_read_tables
        .iter()
        .any(|t| t.trim().eq_ignore_ascii_case(&low))
    {
        return Ok(false);
    }
    if let Some(rule) = find_rbac_table_rule(&rbac.table_rules, clean) {
        if let Some(ref pt) = rule.read_party {
            if !pt.allows(ctx.is_human, Some(subj.role)) {
                return Ok(false);
            }
        }
        if let Some(min_r) = rule.read_min_role {
            if subj.role < min_r {
                return Ok(false);
            }
        }
    }
    if subj.role == PolicyRole::Guest {
        return Ok(rbac
            .guest_write_allow_tables
            .iter()
            .any(|t| t.trim().eq_ignore_ascii_case(&low)));
    }
    Ok(true)
}

pub(super) fn find_rbac_table_rule<'a>(
    rules: &'a BTreeMap<String, super::model::RbacTableRule>,
    table: &str,
) -> Option<&'a super::model::RbacTableRule> {
    rules.get(table).or_else(|| {
        rules
            .iter()
            .find(|(k, _)| k.trim().eq_ignore_ascii_case(table.trim()))
            .map(|(_, v)| v)
    })
}

fn eval_can_read_node(
    ctx: &ReadAuthContext,
    node: &Node,
    rbac: &PolicyRbacDoc,
    read: Option<&StoreReadFn<'_>>,
) -> Result<bool, String> {
    let p = ctx.principal.trim();
    if p.is_empty() {
        return Ok(false);
    }
    let (is_owner_only, is_private) =
        visibility_flags(&node_visibility_markers(&node.tags, &node.body));
    if is_private && node.owner.trim() != p {
        return Ok(false);
    }
    let nid = node.id.trim();
    let subj = resolve_read_subject(ctx, rbac, read)?;
    if subj.revoked {
        return Ok(false);
    }
    if is_owner_only
        && subj.role != PolicyRole::Owner
        && !is_host_seal_key_self_access(p, nid, &node.owner)
    {
        return Ok(false);
    }
    if is_policy_node_id(nid) && subj.role == PolicyRole::Guest {
        return Ok(false);
    }

    if let Some(ref brule) = rbac.blob_ref {
        let is_blob = nid.starts_with(&brule.id_prefix) || node.has_tag(&brule.tag);
        if is_blob {
            if node.deleted || !node.has_tag(&brule.tag) || !nid.starts_with(&brule.id_prefix) {
                return Ok(false);
            }
            let suffix = &nid[brule.id_prefix.len()..];
            if suffix.is_empty()
                || node
                    .body
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|v| v.trim() != suffix)
            {
                return Ok(false);
            }
        }
    }

    for (kind, nrule) in &rbac.node_kind_rules {
        if node.has_tag(kind) {
            if let Some(min_r) = nrule.min_read_role {
                if subj.role < min_r && !(nrule.self_owned_human_allowed && node.owner == p) {
                    return Ok(false);
                }
            }
        }
    }
    for (pfx, nrule) in &rbac.node_id_prefix_rules {
        if nid.starts_with(pfx.as_str()) {
            if let Some(min_r) = nrule.min_read_role {
                if subj.role < min_r && !(nrule.self_owned_human_allowed && node.owner == p) {
                    return Ok(false);
                }
            }
        }
    }

    let s_subj = super::scope_rbac::ScopeSubject {
        principal: &subj.principal,
        controller: subj.controller.as_deref(),
        is_human: ctx.is_human,
        role: subj.role,
    };
    if !super::scope_rbac::check_node_party_and_sender_assignee(
        rbac,
        s_subj,
        Some(nid),
        &node.tags,
        &node.body,
        Some(&node.owner),
        false,
    ) {
        return Ok(false);
    }

    let scopes = extract_node_scopes(rbac, Some(nid), &node.tags, &node.body);
    if !scopes.is_empty() && rbac.enforce_scope_acls {
        let r_fn = read.ok_or_else(|| "policy_engine: missing StoreReadFn for scope ACL read".to_string())?;
        for sc in &scopes {
            let eval = super::scope_rbac::eval_scope_access_sync(
                rbac,
                s_subj,
                sc,
                super::scope_rbac::ScopeOpKind::Read,
                r_fn,
            )?;
            if !eval.allowed {
                return Ok(false);
            }
        }
    } else if subj.role == PolicyRole::Guest {
        let tag_allowed = rbac
            .guest_read_allow_tags
            .iter()
            .any(|t| node.has_tag(t));
        let own_ok = rbac.guest_allow_read_own_node
            && guest_can_read_own_node(nid, &node.owner, &subj.principal);
        if !tag_allowed && !own_ok {
            return Ok(false);
        }
    }
    Ok(true)
}

fn eval_can_read_event(
    ctx: &ReadAuthContext,
    event: &StoreEvent,
    rbac: &PolicyRbacDoc,
    read: &StoreReadFn<'_>,
) -> Result<bool, String> {
    let p = ctx.principal.trim();
    if p.is_empty() {
        return Ok(false);
    }
    let (payload_tags, is_owner_only, is_private, ev_owner) = event_visibility(event);
    if is_private && ev_owner != p {
        return Ok(false);
    }
    let subj = resolve_read_subject(ctx, rbac, Some(read))?;
    if subj.revoked {
        return Ok(false);
    }
    if is_owner_only && subj.role != PolicyRole::Owner {
        return Ok(false);
    }
    let target = event.target.trim();
    let bare = target.strip_prefix("node:").unwrap_or(target);
    if is_policy_node_id(bare) && subj.role == PolicyRole::Guest {
        return Ok(false);
    }
    let payload_tbl = event
        .payload
        .get("table")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(tbl) = payload_tbl {
        if !eval_can_read_table(ctx, tbl, rbac, Some(read))? {
            return Ok(false);
        }
    }
    if let Some(tbl) = event_table_target(event, event.kind.starts_with("table.")) {
        if payload_tbl != Some(tbl) && !eval_can_read_table(ctx, tbl, rbac, Some(read))? {
            return Ok(false);
        }
    }
    let ev_body = event.payload.get("body").unwrap_or(&event.payload);
    let s_subj = super::scope_rbac::ScopeSubject {
        principal: &subj.principal,
        controller: subj.controller.as_deref(),
        is_human: ctx.is_human,
        role: subj.role,
    };
    if !super::scope_rbac::check_node_party_and_sender_assignee(
        rbac,
        s_subj,
        Some(bare),
        &payload_tags,
        ev_body,
        Some(ev_owner),
        false,
    ) {
        return Ok(false);
    }
    if rbac.enforce_scope_acls {
        let mut scopes = extract_node_scopes(rbac, Some(bare), &payload_tags, &event.payload);
        if let Some(body) = event.payload.get("body") {
            scopes.extend(extract_node_scopes(rbac, None, &[], body));
        }
        for sc in &scopes {
            let eval = super::scope_rbac::eval_scope_access_sync(
                rbac,
                s_subj,
                sc,
                super::scope_rbac::ScopeOpKind::Read,
                read,
            )?;
            if !eval.allowed {
                return Ok(false);
            }
        }
        if scopes.is_empty() && subj.role == PolicyRole::Guest {
            return Ok(false);
        }
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// Full Commit Evaluation Context (all 8 policy families)
// ---------------------------------------------------------------------------

pub(super) struct CommitEvalContext<'a> {
    pub(super) ctx: &'a CommitValidateContext,
    pub(super) ops: &'a [CommitOp],
    pub(super) preconditions: &'a [Precondition],
    pub(super) sf: &'a StateFn,
    pub(super) bundle: &'a CompiledPolicyBundle,
    pub(super) subj: SubjectInfo,
    pub(super) prior_nodes: BTreeMap<String, Option<Node>>,
    pub(super) staged_nodes: BTreeMap<String, Option<Node>>,
    pub(super) anon_nodes: Vec<Node>,
    pub(super) added_edges: Vec<(String, Handle, String)>,
    pub(super) deleted_edges: Vec<(String, Handle, String)>,
}

impl<'a> CommitEvalContext<'a> {
    async fn build(
        ctx: &'a CommitValidateContext,
        ops: &'a [CommitOp],
        preconditions: &'a [Precondition],
        sf: &'a StateFn,
        bundle: &'a CompiledPolicyBundle,
    ) -> Result<Self, CommitError> {
        let subj =
            resolve_subject_commit(ctx, bundle.rbac.as_ref().filter(|r| r.enabled), sf).await?;
        let mut node_ids = BTreeSet::new();
        for op in ops {
            match op {
                CommitOp::PutNode { id: Some(id), .. } => {
                    let clean = id.trim();
                    if !clean.is_empty() {
                        node_ids.insert(clean.to_string());
                    }
                }
                CommitOp::PatchNode { id, .. }
                | CommitOp::DeleteNode { id, .. }
                | CommitOp::AddTags { id, .. }
                | CommitOp::RemoveTags { id, .. } => {
                    let clean = id.trim();
                    if !clean.is_empty() {
                        node_ids.insert(clean.to_string());
                    }
                }
                CommitOp::PutEdge { src, dst, .. } | CommitOp::DeleteEdge { src, dst, .. } => {
                    let s = bare_node_id(src);
                    if !s.is_empty() {
                        node_ids.insert(s.to_string());
                    }
                    let ds = dst.as_str();
                    let d = bare_node_id(&ds);
                    if !d.is_empty() {
                        node_ids.insert(d.to_string());
                    }
                }
                _ => {}
            }
        }
        for pre in preconditions {
            match pre {
                Precondition::NodeVersion { id, .. } => {
                    let clean = bare_node_id(id);
                    if !clean.is_empty() {
                        node_ids.insert(clean.to_string());
                    }
                }
                Precondition::EdgeExists { src, dst, .. } => {
                    let s = bare_node_id(src);
                    if !s.is_empty() {
                        node_ids.insert(s.to_string());
                    }
                    let ds = dst.as_str();
                    let d = bare_node_id(&ds);
                    if !d.is_empty() {
                        node_ids.insert(d.to_string());
                    }
                }
                Precondition::TableVersion { .. } => {}
            }
        }

        let mut prior_nodes = BTreeMap::new();
        for nid in &node_ids {
            prior_nodes.insert(nid.clone(), read_node_state(sf, nid).await?);
        }
        let mut staged_nodes = prior_nodes.clone();
        let mut anon_nodes = Vec::new();
        let mut added_edges = Vec::new();
        let mut deleted_edges = Vec::new();

        for op in ops {
            match op {
                CommitOp::PutNode { id, tags, owner, body } => {
                    let norm = normalize_tags_vec(tags)?;
                    if let Some(nid) = id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        let prev = staged_nodes.get(nid).and_then(Option::as_ref);
                        let eff_tags = if norm.is_empty() {
                            prev.map(|p| p.tags.clone()).unwrap_or_default()
                        } else {
                            norm
                        };
                        let eff_owner = if owner == OMITTED_ACTOR {
                            prev.map_or_else(|| ctx.caller.principal.clone(), |p| p.owner.clone())
                        } else {
                            owner.clone()
                        };
                        let ver = prev.map_or(1, |p| p.version + 1);
                        staged_nodes.insert(
                            nid.to_string(),
                            Some(Node {
                                id: nid.to_string(),
                                tags: eff_tags,
                                owner: eff_owner,
                                body: body.clone(),
                                version: ver,
                                updated_at: 0,
                                deleted: false,
                            }),
                        );
                    } else {
                        let eff_owner = if owner == OMITTED_ACTOR {
                            ctx.caller.principal.clone()
                        } else {
                            owner.clone()
                        };
                        anon_nodes.push(Node {
                            id: String::new(),
                            tags: norm,
                            owner: eff_owner,
                            body: body.clone(),
                            version: 1,
                            updated_at: 0,
                            deleted: false,
                        });
                    }
                }
                CommitOp::PatchNode { id, patch, .. } => {
                    let nid = id.trim();
                    let create_cas = crate::backend::has_create_if_absent_node_pre(preconditions, nid);
                    let cur_opt = staged_nodes.get(nid).cloned().flatten();
                    match cur_opt {
                        Some(mut cur) => {
                            apply_json_merge_patch(&mut cur.body, patch)
                                .map_err(CommitError::Validation)?;
                            cur.version += 1;
                            staged_nodes.insert(nid.to_string(), Some(cur));
                        }
                        None if create_cas => {
                            let mut body = json!({});
                            apply_json_merge_patch(&mut body, patch)
                                .map_err(CommitError::Validation)?;
                            staged_nodes.insert(
                                nid.to_string(),
                                Some(Node {
                                    id: nid.to_string(),
                                    tags: Vec::new(),
                                    owner: ctx.caller.principal.clone(),
                                    body,
                                    version: 1,
                                    updated_at: 0,
                                    deleted: false,
                                }),
                            );
                        }
                        None => {}
                    }
                }
                CommitOp::AddTags { id, tags, .. } => {
                    let nid = id.trim();
                    let add = normalize_tags_vec(tags)?;
                    if let Some(Some(cur)) = staged_nodes.get_mut(nid) {
                        for t in add {
                            if !cur.tags.contains(&t) {
                                cur.tags.push(t);
                            }
                        }
                        cur.version += 1;
                    }
                }
                CommitOp::RemoveTags { id, tags, .. } => {
                    let nid = id.trim();
                    let rem: BTreeSet<String> = normalize_tags_vec(tags)?.into_iter().collect();
                    if let Some(Some(cur)) = staged_nodes.get_mut(nid) {
                        cur.tags.retain(|t| !rem.contains(t));
                        cur.version += 1;
                    }
                }
                CommitOp::DeleteNode { id, .. } => {
                    staged_nodes.insert(id.trim().to_string(), None);
                }
                CommitOp::PutEdge { src, dst, kind, .. } => {
                    let k = validate_put_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
                    let pair = (src.trim().to_string(), dst.clone(), k);
                    deleted_edges.retain(|e| e != &pair);
                    if !added_edges.contains(&pair) {
                        added_edges.push(pair);
                    }
                }
                CommitOp::DeleteEdge { src, dst, kind, .. } => {
                    let k = validate_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
                    let pair = (src.trim().to_string(), dst.clone(), k);
                    added_edges.retain(|e| e != &pair);
                    if !deleted_edges.contains(&pair) {
                        deleted_edges.push(pair);
                    }
                }
                _ => {}
            }
        }

        Ok(Self {
            ctx,
            ops,
            preconditions,
            sf,
            bundle,
            subj,
            prior_nodes,
            staged_nodes,
            anon_nodes,
            added_edges,
            deleted_edges,
        })
    }

    pub(super) fn validate_protected_writes_extras(
        &self,
        pw: &PolicyProtectedWritesDoc,
    ) -> Result<(), CommitError> {
        if self.subj.is_store || self.subj.role == PolicyRole::Owner {
            return Ok(());
        }
        let rules = pw.into_rules();
        // Match `ProtectedWrites::check_tag_grant`: host-authorized spawn registration may
        // grant a delegable, non-privileged protected tag strictly on the caller's own
        // `agent:<id>` node; never on `protected_node_tags` or `non_delegable_tags`.
        let is_delegated_self_grant = |node_id: Option<&str>, tag: &str| {
            let lower = tag.trim().to_ascii_lowercase();
            !lower.is_empty()
                && !rules.protected_node_tags.contains(tag)
                && rules.delegable_tag_prefixes.iter().any(|p| lower.starts_with(p.as_str()))
                && !rules.non_delegable_tags.contains(&lower)
                && node_id.is_some_and(|nid| {
                    crate::backend::is_agent_principal(nid) && nid == self.subj.principal
                })
                && self.ctx.meta.delegated_tags.iter().any(|t| t == tag)
        };
        for op in self.ops {
            match op {
                CommitOp::PutNode { id, tags, .. } => {
                    let norm = normalize_tags_vec(tags)?;
                    let clean = id.as_deref().map(str::trim).filter(|s| !s.is_empty());
                    let prev = clean.and_then(|nid| self.prior_nodes.get(nid)).and_then(Option::as_ref);
                    if let Some(nid) = clean {
                        if rules
                            .protected_node_id_prefixes
                            .iter()
                            .any(|p| nid.starts_with(p.as_str()))
                        {
                            return Err(deny(format!(
                                "caller '{}' cannot write protected node '{nid}'",
                                self.subj.principal
                            )));
                        }
                        if let Some(prev) = prev {
                            if prev.tags.iter().any(|t| rules.protected_node_tags.contains(t)) {
                                return Err(deny(format!(
                                    "caller '{}' cannot modify protected node '{nid}'",
                                    self.subj.principal
                                )));
                            }
                        }
                    }
                    for tag in &norm {
                        let is_node_tag = rules.protected_node_tags.contains(tag);
                        let is_prefix_tag = rules
                            .protected_tag_prefixes
                            .iter()
                            .any(|p| tag.starts_with(p.as_str()));
                        if is_node_tag || is_prefix_tag {
                            let retained = !is_node_tag
                                && prev.is_some_and(|p| !p.deleted && p.has_tag(tag));
                            if !retained && !is_delegated_self_grant(clean, tag) {
                                return Err(deny(format!(
                                    "caller '{}' cannot assign protected tag '{tag}'",
                                    self.subj.principal
                                )));
                            }
                        }
                    }
                    // Empty `tags` on `PutNode` preserves existing tags (matching `ProtectedWrites`).
                    if !norm.is_empty() {
                        if let Some(prev) = prev.filter(|p| !p.deleted) {
                            for old in &prev.tags {
                                if rules
                                    .protected_tag_prefixes
                                    .iter()
                                    .any(|p| old.starts_with(p.as_str()))
                                    && !norm.iter().any(|t| t == old)
                                {
                                    return Err(deny(format!(
                                        "caller '{}' cannot remove protected tag '{old}'",
                                        self.subj.principal
                                    )));
                                }
                            }
                        }
                    }
                }
                CommitOp::PatchNode { id, .. } | CommitOp::DeleteNode { id, .. } => {
                    let nid = id.trim();
                    if rules
                        .protected_node_id_prefixes
                        .iter()
                        .any(|p| nid.starts_with(p.as_str()))
                        || self
                            .prior_nodes
                            .get(nid)
                            .and_then(Option::as_ref)
                            .is_some_and(|n| {
                                n.tags.iter().any(|t| rules.protected_node_tags.contains(t))
                            })
                    {
                        return Err(deny(format!(
                            "caller '{}' cannot modify protected node '{nid}'",
                            self.subj.principal
                        )));
                    }
                }
                CommitOp::AddTags { id, tags, .. } => {
                    let nid = id.trim();
                    let prev = self.prior_nodes.get(nid).and_then(Option::as_ref);
                    for tag in normalize_tags_vec(tags)? {
                        let is_node_tag = rules.protected_node_tags.contains(&tag);
                        let is_prefix_tag = rules
                            .protected_tag_prefixes
                            .iter()
                            .any(|p| tag.starts_with(p.as_str()));
                        if is_node_tag || is_prefix_tag {
                            let retained = !is_node_tag
                                && prev.is_some_and(|p| !p.deleted && p.has_tag(&tag));
                            if !retained && !is_delegated_self_grant(Some(nid), &tag) {
                                return Err(deny(format!(
                                    "caller '{}' cannot modify protected tag '{tag}' on '{nid}'",
                                    self.subj.principal
                                )));
                            }
                        }
                    }
                }
                CommitOp::RemoveTags { id, tags, .. } => {
                    let nid = id.trim();
                    for tag in normalize_tags_vec(tags)? {
                        if rules
                            .protected_tag_prefixes
                            .iter()
                            .any(|p| tag.starts_with(p.as_str()))
                            || rules.protected_node_tags.contains(&tag)
                        {
                            return Err(deny(format!(
                                "caller '{}' cannot modify protected tag '{tag}' on '{nid}'",
                                self.subj.principal
                            )));
                        }
                    }
                }
                CommitOp::PutEdge { src, kind, .. } | CommitOp::DeleteEdge { src, kind, .. } => {
                    let k = kind.as_deref().unwrap_or("").trim();
                    if rules.caller_subject_edge_kinds.contains(k) && src.trim() != self.subj.principal {
                        return Err(deny(format!(
                            "caller-subject edge '{k}' requires src == caller '{}'",
                            self.subj.principal
                        )));
                    }
                }
                CommitOp::EmitEvent { target, .. } => {
                    let t = target.trim();
                    for pfx in &rules.self_target_event_prefixes {
                        if let Some(suf) = t.strip_prefix(pfx.as_str()) {
                            if suf != self.subj.principal {
                                return Err(deny(format!(
                                    "caller '{}' cannot emit restricted event to '{t}'",
                                    self.subj.principal
                                )));
                            }
                        }
                    }
                }
                CommitOp::TablePut { table, pk, .. }
                | CommitOp::TablePatch { table, pk, .. }
                | CommitOp::TableDelete { table, pk, .. } => {
                    let low = table.trim().to_ascii_lowercase();
                    if rules.human_only_tables.iter().any(|t| t.eq_ignore_ascii_case(&low))
                        && (!self.subj.is_human
                            || self.subj.revoked
                            || self.subj.role == PolicyRole::Guest)
                    {
                        return Err(deny(format!(
                            "table '{table}' requires non-guest human or store caller, got '{}'",
                            self.subj.principal
                        )));
                    }
                    if rules.self_pk_tables.iter().any(|t| t.eq_ignore_ascii_case(&low)) {
                        let pk_s = sql_val_pk_str(pk);
                        if !crate::backend::self_pk_op_matches_caller(
                            table,
                            &pk_s,
                            &self.subj.principal,
                            op,
                        ) {
                            return Err(deny(format!(
                                "caller '{}' cannot modify self-pk table '{table}' row '{pk_s}'",
                                self.subj.principal
                            )));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}


/// Idempotently registers the [`DeclarativePolicyNormalizer`] and
/// [`DeclarativePolicyValidator`] onto `store` using `store`'s shared policy engine.
pub fn register_declarative_policy_pipeline(store: &crate::store::Store) -> Result<(), String> {
    if !store.hooks().is_some_and(|h| h.has_schema_registry()) {
        return Ok(());
    }
    let Some(engine) = store.policy_engine() else {
        return Ok(());
    };
    let norm = engine.commit_normalizer();
    if !store.has_commit_normalizer(norm.name()) {
        store.register_commit_normalizer(norm)?;
    }
    let val = engine.commit_validator();
    if !store.has_commit_validator(val.name()) {
        store.register_commit_validator(val)?;
    }
    Ok(())
}
