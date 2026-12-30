//! Host-side [`SwarmStoreHost`] and [`SwarmHookRegistrar`] implementation composing
//! `impromptu_store` with the Store-free `impromptu_swarm` package (`specs/packages.md` W5.1).

use crate::scope_binding::{
    mint_attenuated_child_token, normalize_scope_actor, principal_node_is_revoked,
    project_context_scope, redact_scope_error, ChildScopeRequest, ScopeSigningSecret,
    TurnScopeSession, TurnScopeSpec, TRUSTED_SCOPE_ID,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::state::{
    is_agent_principal, is_effective_multi_user_backend, is_human_principal,
    is_multi_user_backend, resolve_store_members_caller_auth, AttachedBackend,
    AttachedBackendWatch, Caller, CommitAuthResolver, CommitCallerAuth, CommitNormalizer,
    CommitPrivilege, CommitProvenance, CommitValidator, EventsPageQuery, EventsPageResult,
    GraphSchemaRegistry, Node, ReadAuthContext, ReadAuthorizer, ReadAuthorizerHandle,
    StoreAccessMode, StoreBackend, StoreEvent, StoreRead, StoreReadFn, StoreReadResult,
    StoreTarget, TurnStoreResolver, STORE_MEMBERS_TABLE,
};
use impromptu_core::{lock_or_recover, Context, Func};
use impromptu_store::adapter::{is_remote_store_origin, CoreStoreSection, StoreAttachmentInfo};
use impromptu_store::policy::owned_agent_namespace_owner;
use impromptu_store::{
    build_store_registry_with_auth, ensure_store_daemon_for_target, is_strict_child_scope,
    mint_principal_token_for_socket, resolve_shared_store_socket_path, validate_scope_id,
    verify_scope_token_live, AttachedStore, EphemeralStore, HookedStoreBackend, OpenedStore,
    ProtectedWrites, RpcStoreBackend, RpcStoreOpener, SessionReadPolicy, Store, StoreAdapter,
    StoreHandle, StoreOpenParams, StoreOpener, StoreRouter, StoreServerAuth, StoreServerOpener,
    StoreSlot, StoreWatcher, StoreWatcherConfig, StoreWatcherHooks, DEFAULT_HUMAN_PRINCIPAL,
    DEFAULT_SCOPE_ID, MAX_EVENT_PAGE_SCAN_EVENTS,
};
use impromptu_swarm::{
    configure_swarm_store, BindInprocChildStoreReq, InprocChildStoreReq, NodeVisibilityReq,
    SpawnSwarmWatcherReq, SwarmBackendSlot, SwarmHookRegistrar, SwarmHookTarget, SwarmStoreHost, SwarmWatcherConfig,
    SwarmWatcherHooksTrait as SwarmWatcherHooks, WireAttachmentOpenReq, WiredAttachmentSpec,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use zeroize::Zeroizing;

// ── Explicit, fail-closed `SwarmHookRegistrar, SwarmHookTarget` on `Store` (kept off `StoreBackend`) ─────────────

/// Explicit hooked-Store wrapper for [`configure_swarm_store`] so unhooked/remote backends can
/// never silently no-op `ProtectedWrites` mutable tags, `GraphSchemaRegistry`, or commit rules.
pub struct HookedSwarmStore<'a> {
    store: &'a Store,
    hooked: HookedStoreBackend,
}

impl<'a> HookedSwarmStore<'a> {
    pub fn new(store: &'a Store) -> Self {
        Self { store, hooked: HookedStoreBackend::new(store.clone()) }
    }
}

impl SwarmHookTarget for HookedSwarmStore<'_> {
    fn store_backend(&self) -> &dyn StoreBackend {
        &self.hooked
    }
}

fn push_unique_prefixes(dst: &mut Vec<String>, prefixes: &[&str]) {
    for raw in prefixes {
        if !dst.iter().any(|p| p == raw) {
            dst.push((*raw).to_string());
        }
    }
}

impl SwarmHookRegistrar for HookedSwarmStore<'_> {
    fn has_hooks(&self) -> bool {
        self.store.hooks().is_some()
    }

    fn has_schema_registry(&self) -> bool {
        self.store.hooks().is_some()
    }

    fn register_graph_schemas(
        &self,
        f: &mut dyn FnMut(&mut GraphSchemaRegistry) -> Result<(), String>,
    ) -> Result<(), String> {
        self.store.register_graph_schemas(f)
    }

    fn add_mutable_tag_prefixes(
        &self,
        mutable_prefixes: &[&str],
        store_mutable_prefixes: &[&str],
    ) -> Result<bool, String> {
        if self.store.hooks().is_none() {
            return Ok(false);
        }
        self.store.update_protected_writes(|pw| {
            push_unique_prefixes(&mut pw.mutable_tag_prefixes, mutable_prefixes);
            push_unique_prefixes(&mut pw.store_mutable_tag_prefixes, store_mutable_prefixes);
        })
    }

    fn has_commit_normalizer(&self, name: &str) -> bool {
        self.store.has_commit_normalizer(name)
    }

    fn register_commit_normalizer(
        &self,
        normalizer: Arc<dyn CommitNormalizer>,
    ) -> Result<(), String> {
        self.store.register_commit_normalizer(normalizer)
    }

    fn has_commit_validator(&self, name: &str) -> bool {
        self.store.has_commit_validator(name)
    }

    fn register_commit_validator(&self, validator: Arc<dyn CommitValidator>) -> Result<(), String> {
        self.store.register_commit_validator(validator)
    }
}

/// Configures Swarm schemas, mutable tag prefixes, commit validators, isolated provenance edges,
/// and reaction/read-marker tables on an authoritative host [`Store`].
pub fn configure_host_swarm_store(store: &Store) {
    configure_swarm_store(&HookedSwarmStore::new(store));
}

// ── RAII-tracked hooked `Store` <-> `Arc<dyn StoreBackend>` bridge (zero `unsafe`) ──────────────

type TrackedStoreEntry = (Weak<dyn StoreBackend>, Store);

static LIVE_HOST_STORES: LazyLock<Mutex<HashMap<usize, TrackedStoreEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Wraps a host [`Store`] as an `Arc<dyn StoreBackend>` (via [`Store::as_hooked_backend`])
/// preserving 100% of `StoreHooks`, `ProtectedWrites`, caller binding, and O(1) lossless recovery.
pub fn wrap_host_swarm_store(store: Store) -> Arc<dyn StoreBackend> {
    let backend: Arc<dyn StoreBackend> = store.as_hooked_backend();
    let key = Arc::as_ptr(&backend) as *const () as usize;
    let weak = Arc::downgrade(&backend);
    let mut map = lock_or_recover(&LIVE_HOST_STORES);
    if map.len() >= 64 {
        map.retain(|_, (w, _)| w.strong_count() > 0);
    }
    map.insert(key, (weak, store));
    backend
}

fn lookup_tracked_store(backend: &dyn StoreBackend) -> Option<Store> {
    let key = std::ptr::from_ref(backend) as *const () as usize;
    let mut map = lock_or_recover(&LIVE_HOST_STORES);
    match map.get(&key) {
        Some((w, st)) if w.strong_count() > 0 => Some(st.clone()),
        Some(_) => {
            map.remove(&key);
            None
        }
        None => None,
    }
}

pub fn recover_host_swarm_store(backend: &Arc<dyn StoreBackend>) -> Store {
    lookup_tracked_store(backend.as_ref())
        .unwrap_or_else(|| Store::from_backend(Arc::clone(backend)))
}

// ── Watcher hooks adapters (`SwarmWatcherHooks` <-> `StoreWatcherHooks`) ────────────────────────

struct SwarmToStoreHooks(Arc<dyn SwarmWatcherHooks>);

impl StoreWatcherHooks for SwarmToStoreHooks {
    fn cursor_get(&self, store: &Store, principal: &str) -> Result<Option<u64>, String> {
        let be = HookedStoreBackend::new(store.clone());
        self.0.cursor_get(&be, principal)
    }
    fn cursor_set(&self, store: &Store, principal: &str, seq: u64) -> Result<(), String> {
        let be = HookedStoreBackend::new(store.clone());
        self.0.cursor_set(&be, principal, seq)
    }
    fn cursor_advance(
        &self,
        store: &Store,
        principal: &str,
        seq: u64,
        emitted_turn_seqs: &[u64],
    ) -> Result<(), String> {
        let be = HookedStoreBackend::new(store.clone());
        self.0.cursor_advance(&be, principal, seq, emitted_turn_seqs)
    }
    fn on_heartbeat(&self, store: &Store, principal: &str, interval_ms: i64) {
        let be = HookedStoreBackend::new(store.clone());
        self.0.on_heartbeat(&be, principal, interval_ms);
    }
}

struct StoreToSwarmHooks(Arc<dyn StoreWatcherHooks>);

impl SwarmWatcherHooks for StoreToSwarmHooks {
    fn cursor_get(&self, store: &dyn StoreBackend, principal: &str) -> Result<Option<u64>, String> {
        let Some(st) = lookup_tracked_store(store) else {
            return Err("cannot read watcher cursor without host Store".into());
        };
        self.0.cursor_get(&st, principal)
    }
    fn cursor_set(
        &self,
        store: &dyn StoreBackend,
        principal: &str,
        seq: u64,
    ) -> Result<(), String> {
        let Some(st) = lookup_tracked_store(store) else {
            return Err("cannot advance watcher cursor without host Store".into());
        };
        self.0.cursor_set(&st, principal, seq)
    }
    fn cursor_advance(
        &self,
        store: &dyn StoreBackend,
        principal: &str,
        seq: u64,
        emitted_turn_seqs: &[u64],
    ) -> Result<(), String> {
        let Some(st) = lookup_tracked_store(store) else {
            return Err("cannot advance watcher cursor without host Store".into());
        };
        self.0.cursor_advance(&st, principal, seq, emitted_turn_seqs)
    }
    fn on_heartbeat(&self, store: &dyn StoreBackend, principal: &str, interval_ms: i64) {
        if let Some(st) = lookup_tracked_store(store) {
            self.0.on_heartbeat(&st, principal, interval_ms);
        }
    }
}

fn to_store_watcher_cfg(cfg: &SwarmWatcherConfig) -> StoreWatcherConfig {
    StoreWatcherConfig {
        caller: cfg.caller.clone(),
        filter: cfg.filter.clone(),
        since_seq: cfg.since_seq,
        turn: cfg.turn,
        hooks: cfg.hooks.as_ref().map(|h| Arc::new(SwarmToStoreHooks(Arc::clone(h))) as _),
    }
}

fn to_store_target(t: &StoreTarget) -> impromptu_store::StoreTarget {
    match t {
        StoreTarget::Sqlite(p) => impromptu_store::StoreTarget::Sqlite(p.clone()),
        StoreTarget::Memory => impromptu_store::StoreTarget::Memory,
        StoreTarget::Uri(u) => impromptu_store::StoreTarget::Uri(u.clone()),
    }
}

struct InprocSharedStoreOpener {
    store: Store,
}

impl StoreServerOpener for InprocSharedStoreOpener {
    fn open(&self, _params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
        if self.store.scope_token().is_some() {
            // Never unwrap raw `self.store.backend()` for a scope-bound handle; route
            // through `as_hooked_backend()` so every in-process RPC enforces the token.
            return Ok(OpenedStore {
                backend: self.store.as_hooked_backend(),
                backend_name: "inproc-rpc".into(),
                path: None,
                shared_hooks: None,
            });
        }
        Ok(OpenedStore {
            backend: Arc::clone(self.store.backend()),
            backend_name: "inproc-rpc".into(),
            path: None,
            shared_hooks: self.store.hooks().cloned(),
        })
    }
}

fn base_store_read_authorizer(st: &Store) -> Option<ReadAuthorizerHandle> {
    st.hooks_context_snapshot()
        .and_then(|c| c.extensions.get::<ReadAuthorizerHandle>().map(|r| (*r).clone()))
        .or_else(|| st.declarative_policy_read_authorizer().map(ReadAuthorizerHandle::new))
}

fn base_store_commit_auth_resolver(st: &Store) -> Option<CommitAuthResolver> {
    st.hooks_context_snapshot()
        .and_then(|c| c.extensions.get::<CommitAuthResolver>().map(|r| (*r).clone()))
}

fn read_raw_active_node(backend: &dyn StoreBackend, id: &str) -> Result<Option<Node>, String> {
    let clean = id.trim();
    match backend.read(StoreRead::Node { id: clean.to_string() })? {
        StoreReadResult::Node(n) => Ok(n.filter(|n| !n.deleted)),
        other => Err(format!("unexpected node '{clean}' read result: {other:?}")),
    }
}

fn raw_node_is_revoked(backend: &dyn StoreBackend, id: &str) -> Result<bool, String> {
    Ok(read_raw_active_node(backend, id)?
        .as_ref()
        .is_some_and(principal_node_is_revoked))
}

fn human_node_tier(node: Option<&Node>) -> (CommitPrivilege, CommitProvenance) {
    let Some(n) = node.filter(|n| !principal_node_is_revoked(n)) else {
        return (CommitPrivilege::None, CommitProvenance::UntrustedData);
    };
    if n.has_tag("role:owner") || n.has_tag("role:admin") {
        (CommitPrivilege::Admin, CommitProvenance::Request)
    } else if n
        .tags
        .iter()
        .any(|t| t.trim().eq_ignore_ascii_case("role:guest"))
    {
        (CommitPrivilege::None, CommitProvenance::UntrustedData)
    } else if n.has_tag("role:member") {
        (CommitPrivilege::None, CommitProvenance::Request)
    } else {
        (CommitPrivilege::None, CommitProvenance::UntrustedData)
    }
}

fn collect_inbox_targets<'a>(req: &'a StoreRead, out: &mut Vec<&'a str>) {
    let push_if_inbox = |raw: &'a str, dst: &mut Vec<&'a str>| {
        let trimmed = raw.trim();
        let bare = trimmed.strip_prefix("node:").unwrap_or(trimmed);
        // Match `SessionReadPolicy`'s inbox classifier: bare `inbox:` is malformed
        // and `inbox:<ns>:<agent>` is an inbox target, while `inbox:foo` is ordinary.
        if bare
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

/// [`ReadAuthorizer`] that evaluates [`SessionReadPolicy`] and the store's base
/// authorizer strictly against `raw_backend`, ignoring any caller-supplied
/// (potentially scope-filtered) [`StoreReadFn`].
///
/// This keeps `default`-scoped tenancy/RBAC metadata (`store:meta`, `store_members`,
/// `policy:*`, actor revocation nodes, and `channel_acls`) visible to authorization
/// without leaking them to the caller or poisoning the shared
/// `DeclarativePolicyEngine` cache when a `ScopeToken` omits `"default"`.
struct RawPinnedSessionAuthorizer {
    raw_backend: Arc<dyn StoreBackend>,
    base: Option<ReadAuthorizerHandle>,
    scope_auth: Option<Arc<dyn ReadAuthorizer>>,
}

impl RawPinnedSessionAuthorizer {
    fn raw_ctx(&self, ctx: &ReadAuthContext) -> Result<ReadAuthContext, String> {
        let multi_user =
            ctx.multi_user || is_effective_multi_user_backend(self.raw_backend.as_ref())?;
        Ok(ReadAuthContext {
            principal: ctx.principal.clone(),
            is_human: ctx.is_human,
            multi_user,
        })
    }

    fn raw_policy(&self, rctx: &ReadAuthContext) -> SessionReadPolicy {
        SessionReadPolicy::Principal {
            bound: rctx.principal.clone(),
            is_human: rctx.is_human,
            restricted_tables: BTreeSet::new(),
            multi_user: rctx.multi_user,
            authorizer: self.base.clone(),
        }
    }
}

impl ReadAuthorizer for RawPinnedSessionAuthorizer {
    fn name(&self) -> &str {
        "raw-pinned-scoped-session"
    }

    fn enforces_rbac(&self, _read: Option<&StoreReadFn<'_>>) -> Result<bool, String> {
        let rf = |r| self.raw_backend.read(r);
        let base_on = match &self.base {
            Some(b) => b.enforces_rbac(Some(&rf))?,
            None => false,
        };
        let scope_on = match &self.scope_auth {
            Some(s) => s.enforces_rbac(Some(&rf))?,
            None => false,
        };
        Ok(base_on || scope_on)
    }

    fn allows_owner_only(
        &self,
        ctx: &ReadAuthContext,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        if !ctx.is_human {
            return Ok(false);
        }
        let rctx = self.raw_ctx(ctx)?;
        let raw = self.raw_backend.as_ref();
        let rf = |r| raw.read(r);
        if let Some(sa) = &self.scope_auth {
            if !sa.allows_owner_only(&rctx, Some(&rf))? {
                return Ok(false);
            }
        }
        let active_rbac = match &self.base {
            Some(b) => {
                let active = b.enforces_rbac(Some(&rf))?;
                if (rctx.multi_user && !active) || !b.allows_owner_only(&rctx, Some(&rf))? {
                    return Ok(false);
                }
                active
            }
            None if rctx.multi_user => return Ok(false),
            None => false,
        };
        let who = ctx.principal.trim();
        match resolve_store_members_caller_auth(raw, who)? {
            Some(a) => Ok(!who.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
                && a.privilege == CommitPrivilege::Owner
                && a.provenance == Some(CommitProvenance::Directive)
                && !raw_node_is_revoked(raw, who)?),
            None => Ok(active_rbac || !is_multi_user_backend(raw)?),
        }
    }

    fn can_read_node(
        &self,
        ctx: &ReadAuthContext,
        node: &Node,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        let rctx = self.raw_ctx(ctx)?;
        let raw = self.raw_backend.as_ref();
        if let Some(sa) = &self.scope_auth {
            let rf = |r| raw.read(r);
            if !sa.can_read_node(&rctx, node, Some(&rf))? {
                return Ok(false);
            }
        }
        self.raw_policy(&rctx)
            .is_node_visible_for_backend(raw, node)
            .map_err(|e| e.to_string())
    }

    fn can_read_table(
        &self,
        ctx: &ReadAuthContext,
        table: &str,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        let rctx = self.raw_ctx(ctx)?;
        let raw = self.raw_backend.as_ref();
        if let Some(sa) = &self.scope_auth {
            let rf = |r| raw.read(r);
            if !sa.can_read_table(&rctx, table, Some(&rf))? {
                return Ok(false);
            }
        }
        self.raw_policy(&rctx)
            .is_table_readable_for_backend(raw, table)
            .map_err(|e| e.to_string())
    }

    fn can_read_event(
        &self,
        ctx: &ReadAuthContext,
        event: &StoreEvent,
        _read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        let rctx = self.raw_ctx(ctx)?;
        let raw = self.raw_backend.as_ref();
        if let Some(sa) = &self.scope_auth {
            let rf = |r| raw.read(r);
            if !sa.can_read_event(&rctx, event, &rf)? {
                return Ok(false);
            }
        }
        let mut cache = HashMap::new();
        self.raw_policy(&rctx)
            .is_event_visible(raw, event, &mut cache)
            .map_err(|e| e.to_string())
    }

    fn can_read_target(
        &self,
        ctx: &ReadAuthContext,
        req: &StoreRead,
        _read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        let rctx = self.raw_ctx(ctx)?;
        let raw = self.raw_backend.as_ref();
        let rf = |r| raw.read(r);
        if let Some(sa) = &self.scope_auth {
            if !sa.can_read_target(&rctx, req, &rf)? {
                return Ok(false);
            }
        }
        let mut inbox_ids = Vec::new();
        collect_inbox_targets(req, &mut inbox_ids);
        if !inbox_ids.is_empty() {
            // Probe via an authorizer-free, empty-window `NodeTagEntries` read so
            // `SessionReadPolicy` enforces its exact inbox-target check against
            // `raw` without leaking out-of-scope node existence.
            let inbox_policy = SessionReadPolicy::Principal {
                bound: rctx.principal.clone(),
                is_human: rctx.is_human,
                restricted_tables: BTreeSet::new(),
                multi_user: rctx.multi_user,
                authorizer: None,
            };
            for id in inbox_ids {
                match inbox_policy.execute_read(
                    raw,
                    StoreRead::NodeTagEntries {
                        id: Some(id.to_string()),
                        tag: None,
                        before_ts: Some(i64::MIN),
                        before_id: None,
                        limit: Some(1),
                    },
                ) {
                    Ok(_) => {}
                    Err(e) if e.code == RpcErrorCode::Forbidden.code() => return Ok(false),
                    Err(e) => return Err(e.to_string()),
                }
            }
        }
        match &self.base {
            Some(b) => b.can_read_target(&rctx, req, &rf),
            None => Ok(true),
        }
    }

    fn on_event(&self, event: &StoreEvent) -> bool {
        let a = self.base.as_ref().is_some_and(|b| b.on_event(event));
        let b = self.scope_auth.as_ref().is_some_and(|s| s.on_event(event));
        a || b
    }

    fn invalidate_all(&self) {
        if let Some(b) = &self.base {
            b.invalidate_all();
        }
        if let Some(s) = &self.scope_auth {
            s.invalidate_all();
        }
    }
}

fn raw_pinned_auth_resolver(
    raw_backend: Arc<dyn StoreBackend>,
    base_resolver: Option<CommitAuthResolver>,
) -> CommitAuthResolver {
    CommitAuthResolver::new(move |_scoped, principal| {
        let raw = raw_backend.as_ref();
        let p = principal.trim();
        let resolved = match &base_resolver {
            Some(r) => r.resolve(raw, p)?,
            None => None,
        };
        let auth = match resolved {
            Some(a) => Some(a),
            None => resolve_store_members_caller_auth(raw, p)?,
        };
        let is_mu = is_effective_multi_user_backend(raw)?;
        let revoked = if is_human_principal(p) {
            raw_node_is_revoked(raw, p)?
        } else if let Some(ctrl) = owned_agent_namespace_owner(p) {
            raw_node_is_revoked(raw, &ctrl)? || raw_node_is_revoked(raw, p)?
        } else if is_agent_principal(p) {
            raw_node_is_revoked(raw, p)?
        } else {
            false
        };
        if let Some(mut a) = auth {
            if is_mu {
                a.multi_user = true;
            }
            if revoked {
                a.privilege = CommitPrivilege::None;
                a.provenance = Some(CommitProvenance::UntrustedData);
            }
            return Ok(Some(a));
        }
        if !is_mu {
            return Ok(None);
        }
        if is_human_principal(p) {
            let (privilege, prov) = if revoked || p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
                (CommitPrivilege::None, CommitProvenance::UntrustedData)
            } else {
                human_node_tier(read_raw_active_node(raw, p)?.as_ref())
            };
            return Ok(Some(CommitCallerAuth {
                multi_user: true,
                privilege,
                provenance: Some(prov),
                initiating_principal: Some(p.to_string()),
            }));
        }
        if let Some(ctrl) = owned_agent_namespace_owner(p) {
            let prov = if revoked || ctrl.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
                CommitProvenance::UntrustedData
            } else {
                human_node_tier(read_raw_active_node(raw, &ctrl)?.as_ref())
                    .1
                    .min(CommitProvenance::Request)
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
            provenance: revoked.then_some(CommitProvenance::UntrustedData),
            initiating_principal: None,
        }))
    })
}

fn advance_scoped_seq_cursor(
    seq: u64,
    cur_since: u64,
    cur_max: Option<u64>,
    descending: bool,
) -> Option<(Option<u64>, bool)> {
    if seq <= cur_since || cur_max.is_some_and(|hi| seq > hi) {
        return None;
    }
    if descending {
        let next_max = seq.checked_sub(1);
        let can_advance =
            next_max.is_some_and(|m| m > cur_since && cur_max.is_none_or(|prev| m < prev));
        Some((next_max, can_advance))
    } else {
        let can_advance = cur_max.is_none_or(|hi| seq < hi);
        Some((Some(seq), can_advance))
    }
}

/// Fetches scoped event batches from `scoped` (preserving `deleted_node_tags` and
/// in-scope `next_seq`/`has_more`) and filters each batch through `policy` against
/// `raw_backend` so `default`-scoped RBAC metadata stays visible without poisoning
/// the shared `DeclarativePolicyEngine` cache.
fn execute_scoped_events_page(
    scoped: &Store,
    raw_backend: &dyn StoreBackend,
    policy: &SessionReadPolicy,
    req: &EventsPageQuery,
) -> Result<EventsPageResult, String> {
    req.validate()?;
    if req.is_empty_range() {
        return Ok(EventsPageResult::default());
    }
    let cap = req.clamped_limit();
    let mut cur_since = req.since_seq;
    let mut cur_max = req.max_seq;
    let descending = req.descending;
    let plain_since = req.is_plain_events_since();
    let orig_req = if plain_since {
        StoreRead::EventsSince { since_seq: req.since_seq, limit: Some(cap) }
    } else {
        StoreRead::EventsQuery { query: req.to_event_query_with_limit(cap) }
    };
    let mut batch_lim = cap;
    let mut scanned = 0usize;
    let mut out = Vec::new();
    let mut cache = HashMap::new();
    let mut next_seq = None;
    let mut has_more = false;
    while out.len() < cap && scanned < MAX_EVENT_PAGE_SCAN_EVENTS {
        let fetch_lim = batch_lim.min(MAX_EVENT_PAGE_SCAN_EVENTS - scanned);
        let batch_req = if plain_since {
            StoreRead::EventsSince { since_seq: cur_since, limit: Some(fetch_lim) }
        } else {
            let mut q = req.to_event_query_with_limit(fetch_lim);
            q.since_seq = cur_since;
            q.max_seq = cur_max;
            q.omit_payload_body = false;
            StoreRead::EventsQuery { query: q }
        };
        let raw = match scoped.read(batch_req)? {
            StoreReadResult::Events(evs) => evs,
            _ => return Err("unexpected event read result variant".into()),
        };
        let raw_len = raw.len();
        scanned = scanned.saturating_add(raw_len);
        let Some(last_raw_seq) = raw.last().map(|e| e.seq) else {
            has_more = false;
            break;
        };
        let exhausted_raw = raw_len < fetch_lim;
        let kept_events = match policy
            .filter_read_result(raw_backend, &orig_req, StoreReadResult::Events(raw), &mut cache)
            .map_err(|e| e.to_string())?
        {
            StoreReadResult::Events(evs) => evs,
            _ => return Err("unexpected filtered event read result variant".into()),
        };
        let kept = kept_events.len();
        out.extend(kept_events.into_iter().take(cap - out.len()));
        if out.len() >= cap {
            let Some(last_kept_seq) = out.last().map(|e| e.seq) else {
                has_more = false;
                break;
            };
            let mid_batch_stop = last_kept_seq != last_raw_seq;
            if let Some((cursor, can_advance)) =
                advance_scoped_seq_cursor(last_kept_seq, cur_since, cur_max, descending)
            {
                next_seq = cursor;
                has_more = (!exhausted_raw || mid_batch_stop) && can_advance;
            } else {
                has_more = false;
            }
            break;
        }
        let Some((cursor, can_advance)) =
            advance_scoped_seq_cursor(last_raw_seq, cur_since, cur_max, descending)
        else {
            has_more = false;
            break;
        };
        next_seq = cursor;
        if exhausted_raw || !can_advance {
            has_more = false;
            break;
        }
        if scanned >= MAX_EVENT_PAGE_SCAN_EVENTS {
            has_more = true;
            break;
        }
        if descending {
            cur_max = cursor;
        } else {
            cur_since = last_raw_seq;
        }
        if kept == 0 {
            batch_lim = batch_lim.saturating_mul(2).min(5_000);
        }
    }
    Ok(EventsPageResult { events: out, next_seq, has_more })
}

fn open_inproc_child_store_inner(
    target_store: Store,
    req: &InprocChildStoreReq<'_>,
) -> Result<Store, String> {
    let opener: Arc<dyn StoreServerOpener> =
        Arc::new(InprocSharedStoreOpener { store: target_store.clone() });
    let mut server_auth =
        StoreServerAuth::with_secret(req.secret, Some(req.scope.to_string()))
            .with_primary_target(":inproc:");
    if let Some(tok) = target_store.scope_token() {
        // Pin tenancy/RBAC/revocation reads to the raw backend without setting
        // `with_multi_user(true)` (which would trigger `ensure_store_multi_user`
        // writing `store:meta` through the scoped backend on `!read_only`).
        let raw_backend = Arc::clone(target_store.backend());
        let pinned_authz = Arc::new(RawPinnedSessionAuthorizer {
            raw_backend: Arc::clone(&raw_backend),
            base: base_store_read_authorizer(&target_store),
            scope_auth: None,
        });
        let pinned_resolver =
            raw_pinned_auth_resolver(raw_backend, base_store_commit_auth_resolver(&target_store));
        server_auth = server_auth
            .with_read_authorizer(pinned_authz)
            .with_auth_resolver(pinned_resolver)
            .with_allowed_siblings(std::iter::empty::<&str>());
        if !tok.can_read(DEFAULT_SCOPE_ID) {
            let mut restricted = server_auth.restricted_tables();
            restricted.insert(STORE_MEMBERS_TABLE.to_string());
            server_auth = server_auth.with_restricted_tables(restricted);
        }
    } else if let Some(hooks) = target_store.hooks() {
        server_auth = server_auth.with_preinstalled_hooks(Arc::clone(hooks));
    }
    let rpc_backend = RpcStoreBackend::connect_in_process_registry_with_token(
        move |shutdown| {
            build_store_registry_with_auth(
                "store-inproc",
                Some("0.1.0"),
                opener,
                server_auth,
                shutdown,
            )
        },
        Some(req.child_token.to_string()),
        StoreOpenParams {
            target: ":inproc:".into(),
            read_only: req.read_only,
            ..Default::default()
        },
    )?;
    let mut store = Store::from_backend(Arc::new(rpc_backend))
        .with_caller(Caller::raw(req.canonical_principal));
    let prefixes = target_store.mutable_tag_prefixes();
    if !prefixes.is_empty() {
        let mut pw = ProtectedWrites::default();
        pw.mutable_tag_prefixes = prefixes;
        store = store.with_protected_writes(pw);
    }
    if req.configure_swarm {
        configure_host_swarm_store(&store);
    }
    Ok(store)
}

// ── `DefaultSwarmStoreHost` ─────────────────────────────────────────────────────────────────────

/// Production host implementation of [`SwarmStoreHost`].
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultSwarmStoreHost;

/// Returns a shared [`DefaultSwarmStoreHost`] trait object for `Context::extensions` / `StoreWiringOpts`.
pub fn default_swarm_store_host() -> Arc<dyn SwarmStoreHost> {
    Arc::new(DefaultSwarmStoreHost)
}

impl SwarmStoreHost for DefaultSwarmStoreHost {
    fn open_wired_attachment(
        &self,
        req: &WireAttachmentOpenReq<'_>,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        if req.ephemeral_inproc_memory {
            let st = EphemeralStore::memory().store().clone().with_caller(req.caller.clone());
            return Ok(wrap_host_swarm_store(st));
        }
        let opener = RpcStoreOpener::from_core_config(CoreStoreSection::default())
            .with_config_path(req.cfg_path)
            .with_optional_store_socket(req.store_socket);
        let opened = if let Some(p) = req.local_sqlite_ro_path {
            if let Some(sock) = req.sqlite_socket {
                let be = RpcStoreBackend::connect_unix(
                    sock,
                    StoreOpenParams {
                        target: p.to_string_lossy().into_owned(),
                        read_only: true,
                        ..Default::default()
                    },
                )
                .map_err(|e| impromptu_core::state::redact_uri_passwords_in_text(&e))?;
                Store::from_backend(Arc::new(be))
            } else {
                opener.open_read_only_sqlite(p)?
            }
        } else {
            #[cfg(all(
                feature = "pkg-store-http",
                feature = "pkg-postgres-store",
                feature = "pkg-services"
            ))]
            if let StoreTarget::Uri(u) = req.target {
                if crate::store_server::is_http_store_target(u) {
                    if !req.primary {
                        return Err(format!(
                            "secondary HTTP store '{}' ({}) cannot inherit ambient primary credentials; use 'imp serve agent --secondary-state' with '--secondary-token-env' or '--states-config'",
                            req.alias,
                            impromptu_store::redact_store_url_secrets(u),
                        ));
                    }
                    let st = crate::store_server::open_http_store_from_env_or_config(
                        u,
                        req.cfg_path,
                        false,
                    )?;
                    return Ok(wrap_host_swarm_store(st));
                }
            }
            opener.open(&to_store_target(req.target))?
        };
        Ok(wrap_host_swarm_store(opened.with_caller(req.caller.clone())))
    }

    fn ensure_shared_store_daemon(
        &self,
        cfg_path: Option<&Path>,
        db_path: &Path,
    ) -> Result<PathBuf, String> {
        let sock = resolve_shared_store_socket_path(db_path);
        ensure_store_daemon_for_target(None, cfg_path, &sock, Some(db_path), &[])?;
        Ok(sock)
    }

    fn configure_wired_swarm_store(&self, store: &Arc<dyn StoreBackend>) {
        if let Some(st) = lookup_tracked_store(store.as_ref()) {
            configure_host_swarm_store(&st);
        }
    }

    fn register_wired_context(
        &self,
        ctx: &mut Context,
        attached: Vec<WiredAttachmentSpec>,
    ) -> Result<(Arc<dyn TurnStoreResolver>, String), String> {
        let mut slots = Vec::with_capacity(attached.len());
        let mut store_atts = Vec::with_capacity(attached.len());
        let mut modes = BTreeMap::new();
        let mut profiles = BTreeMap::new();
        let mut client_only = BTreeMap::new();
        let mut uids = BTreeMap::new();
        let mut remotes = BTreeMap::new();
        for spec in attached {
            let st = recover_host_swarm_store(&spec.backend);
            modes.insert(spec.alias.clone(), spec.mode);
            profiles.insert(spec.alias.clone(), spec.profile);
            if let Some(c) = spec.client_only {
                client_only.insert(spec.alias.clone(), c);
            }
            if let Some(uid) = spec.store_uid {
                uids.insert(spec.alias.clone(), uid);
            }
            remotes.insert(spec.alias.clone(), spec.remote);
            slots.push(StoreSlot {
                alias: spec.alias.clone(),
                store: st.clone(),
                default_caller: spec.default_caller,
                primary: spec.primary,
            });
            store_atts.push(AttachedStore {
                alias: spec.alias,
                store: st,
                principal: spec.principal,
                role: spec.role,
                primary: spec.primary,
                watcher: spec.watcher.as_ref().map(to_store_watcher_cfg),
            });
        }
        StoreAdapter::from_attached(store_atts)?
            .with_modes(modes.clone())
            .with_profiles(profiles)
            .with_client_only(client_only)
            .with_store_uids(uids)
            .with_remotes(remotes)
            .register(ctx);
        let router = StoreRouter::from_stores(slots)?.with_modes(modes);
        let hint = router.system_prompt_hint();
        ctx.extensions.insert(router.clone());
        Ok((Arc::new(router), hint))
    }

    fn spawn_watcher(&self, req: SpawnSwarmWatcherReq) -> tokio::task::JoinHandle<()> {
        let st = recover_host_swarm_store(&req.store);
        let active = req.turn_active;
        let ctrl = req.control_predicate;
        let urg = req.urgent_predicate;
        let mut watcher = StoreWatcher::new(st, to_store_watcher_cfg(&req.cfg))
            .with_alias(&req.alias)
            .with_primary(req.primary)
            .with_remote(req.remote)
            .with_profile(req.profile)
            .with_turn_active_predicate(move || active())
            .with_control_predicate(move |ev| ctrl(ev))
            .with_urgent_predicate(move |ev, p| urg(ev, p));
        if let Some(ref uid) = req.store_uid {
            watcher = watcher.with_store_uid(uid);
        }
        tokio::spawn(watcher.run(req.queue, req.stop))
    }

    fn open_inproc_child_store(
        &self,
        req: &InprocChildStoreReq<'_>,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        let target_store = recover_host_swarm_store(req.target_store);
        if target_store.scope_token().is_some() {
            return Err(
                "permission denied: cannot open in-process child store from a scope-bound Store without ScopedSwarmStoreHost"
                    .into(),
            );
        }
        Ok(wrap_host_swarm_store(open_inproc_child_store_inner(target_store, req)?))
    }

    fn bind_inproc_child_store(
        &self,
        child_ctx: &mut Context,
        fresh_tools_ctx: &mut Context,
        req: BindInprocChildStoreReq,
    ) -> Result<Arc<dyn TurnStoreResolver>, String> {
        let child_store = recover_host_swarm_store(&req.child_store);
        if let Some(tok) = child_store.scope_token() {
            if tok.actor() != req.canonical_principal {
                return Err(format!(
                    "permission denied: child scope token actor '{}' does not match '{}'",
                    tok.actor(),
                    req.canonical_principal
                ));
            }
            if req.mode.is_read_only() && !tok.write_scopes().is_empty() {
                return Err(
                    "permission denied: read-only child requires an attenuated scope token with empty write_scopes"
                        .into(),
                );
            }
        }
        child_ctx.extensions.insert(AttachedStore {
            alias: req.alias.clone(),
            store: child_store.clone(),
            principal: Some(req.bare_principal),
            role: req.role.clone(),
            primary: true,
            watcher: None,
        });
        child_ctx.extensions.insert(StoreHandle {
            primary_path: req.primary_path.clone(),
            primary_target: req.primary_target,
            primary_principal: Some(req.canonical_principal.clone()),
            stores: vec![StoreAttachmentInfo {
                alias: req.alias.clone(),
                path: req.primary_path,
                principal: req.canonical_principal,
                role: req.role,
                primary: true,
            }],
        });
        if req.mode.is_read_only() {
            let ro_alias = req.alias.clone();
            child_ctx.emit_handler(
                "store",
                Func::on("store.emit_ro", std::iter::empty::<&str>(), move |_, _| {
                    let msg = format!(
                        "permission denied: store '{ro_alias}' is mounted read-only (mode=ro)"
                    );
                    async move { Err(msg) }
                }),
            );
        } else {
            child_ctx.emit_handler(
                "store",
                impromptu_store::store_emit_func(child_store.clone(), req.child_caller.clone()),
            );
        }
        let slots = vec![StoreSlot {
            alias: req.alias.clone(),
            store: child_store,
            default_caller: req.child_caller,
            primary: true,
        }];
        let modes = BTreeMap::from([(req.alias, req.mode)]);
        let router = StoreRouter::from_stores(slots)?.with_modes(modes);
        child_ctx.extensions.insert(router.clone());
        router.clone().register(fresh_tools_ctx);
        Ok(Arc::new(router))
    }

    fn bind_ephemeral_fork_memory_store(
        &self,
        fork_ctx: &mut Context,
        fresh_tools_ctx: &mut Context,
        alias: &str,
        caller: &Caller,
        role: Option<&str>,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        let st = EphemeralStore::memory().store().clone().with_caller(caller.clone());
        configure_host_swarm_store(&st);
        let wrapped = wrap_host_swarm_store(st.clone());
        fork_ctx.extensions.insert(AttachedStore {
            alias: alias.to_string(),
            store: st.clone(),
            principal: Some(caller.principal.clone()),
            role: role.map(str::to_string),
            primary: true,
            watcher: None,
        });
        let router = StoreRouter::from_stores(vec![StoreSlot {
            alias: alias.to_string(),
            store: st,
            default_caller: caller.clone(),
            primary: true,
        }])?;
        fork_ctx.extensions.insert(router.clone());
        router.register(fresh_tools_ctx);
        Ok(wrapped)
    }

    fn open_memory_store_for_test(&self) -> Result<Arc<dyn StoreBackend>, String> {
        let st = EphemeralStore::memory().store().clone();
        configure_host_swarm_store(&st);
        Ok(wrap_host_swarm_store(st))
    }

    fn explicit_caller(&self, store: &dyn StoreBackend) -> Option<Caller> {
        lookup_tracked_store(store).and_then(|st| st.explicit_caller())
    }

    fn rebind_store_caller(
        &self,
        store: &Arc<dyn StoreBackend>,
        caller: Caller,
    ) -> Arc<dyn StoreBackend> {
        match lookup_tracked_store(store.as_ref()) {
            Some(st) => wrap_host_swarm_store(st.with_caller(caller)),
            None => Arc::clone(store),
        }
    }

    fn stores_share_backend(
        &self,
        a: &dyn StoreBackend,
        b: &dyn StoreBackend,
    ) -> Option<bool> {
        let (sa, sb) = (lookup_tracked_store(a)?, lookup_tracked_store(b)?);
        Some(Arc::ptr_eq(sa.backend(), sb.backend()))
    }

    fn ctx_turn_store_resolver(&self, ctx: &Context) -> Option<Arc<dyn TurnStoreResolver>> {
        ctx.extensions.get::<StoreRouter>().map(|r| Arc::new((*r).clone()) as _)
    }

    fn ctx_attached_backend(&self, ctx: &Context) -> Option<AttachedBackend> {
        ctx.extensions.get::<AttachedStore>().map(|att| AttachedBackend {
            alias: att.alias.clone(),
            backend: wrap_host_swarm_store(att.store.clone()),
            principal: att.principal.clone(),
            role: att.role.clone(),
            primary: att.primary,
            watcher: att.watcher.as_ref().map(|w| AttachedBackendWatch {
                caller: w.caller.clone(),
                filter: w.filter.clone(),
                since_seq: w.since_seq,
                turn: w.turn,
            }),
        })
    }

    fn ctx_attached_watch(&self, ctx: &Context) -> Option<AttachedBackendWatch> {
        self.ctx_attached_backend(ctx).and_then(|a| a.watcher)
    }

    fn ctx_attached_hooks(&self, ctx: &Context) -> Option<Arc<dyn SwarmWatcherHooks>> {
        ctx.extensions
            .get::<AttachedStore>()
            .and_then(|att| att.watcher.as_ref().and_then(|w| w.hooks.as_ref().cloned()))
            .map(|h| Arc::new(StoreToSwarmHooks(h)) as _)
    }

    fn store_read_authorizer(&self, store: &Arc<dyn StoreBackend>) -> Option<ReadAuthorizerHandle> {
        let st = lookup_tracked_store(store.as_ref())?;
        let base = base_store_read_authorizer(&st);
        if st.scope_token().is_some() {
            return Some(ReadAuthorizerHandle::new(Arc::new(
                RawPinnedSessionAuthorizer {
                    raw_backend: Arc::clone(st.backend()),
                    base,
                    scope_auth: st.scope_read_authorizer().map(|a| Arc::new(a) as _),
                },
            )));
        }
        base
    }

    fn store_commit_auth_resolver(&self, store: &dyn StoreBackend) -> Option<CommitAuthResolver> {
        lookup_tracked_store(store).and_then(|st| base_store_commit_auth_resolver(&st))
    }

    fn store_is_remote_origin(&self, store: &Arc<dyn StoreBackend>) -> bool {
        lookup_tracked_store(store.as_ref()).map_or_else(
            || impromptu_core::state::is_remote_backend_origin(store.as_ref()),
            |st| is_remote_store_origin(&st),
        )
    }

    fn query_visible_events_page(
        &self,
        store: &dyn StoreBackend,
        caller: &str,
        query: &EventsPageQuery,
        authorizer: Option<&ReadAuthorizerHandle>,
    ) -> Result<EventsPageResult, String> {
        let tracked = lookup_tracked_store(store);
        let auth = authorizer
            .cloned()
            .or_else(|| tracked.as_ref().and_then(base_store_read_authorizer));
        if let Some(st) = tracked.as_ref() {
            if let Some(tok) = st.scope_token() {
                if tok.actor() != caller.trim() {
                    return Err(format!(
                        "permission denied: scope token actor '{}' does not match caller '{}'",
                        tok.actor(),
                        caller.trim()
                    ));
                }
                let raw_backend = st.backend().as_ref();
                verify_scope_token_live(raw_backend, tok).map_err(|e| e.to_string())?;
                let multi_user = is_effective_multi_user_backend(raw_backend)?;
                let policy = SessionReadPolicy::Principal {
                    bound: caller.to_string(),
                    is_human: is_human_principal(caller),
                    restricted_tables: BTreeSet::new(),
                    multi_user,
                    authorizer: auth,
                };
                let page = execute_scoped_events_page(st, raw_backend, &policy, query)?;
                verify_scope_token_live(raw_backend, tok).map_err(|e| e.to_string())?;
                return Ok(page);
            }
        }
        let target: &dyn StoreBackend = match tracked.as_ref() {
            Some(st) => st.backend().as_ref(),
            None => store,
        };
        let multi_user = is_effective_multi_user_backend(target)?;
        let policy = SessionReadPolicy::Principal {
            bound: caller.to_string(),
            is_human: is_human_principal(caller),
            restricted_tables: BTreeSet::new(),
            multi_user,
            authorizer: auth,
        };
        policy.execute_events_page(target, query).map_err(|e| e.to_string())
    }

    fn is_node_visible_for_principal(&self, req: NodeVisibilityReq<'_>) -> Result<bool, String> {
        let raw_be = lookup_tracked_store(req.store);
        if let Some(scope_auth) = raw_be.as_ref().and_then(Store::scope_read_authorizer) {
            let rctx = ReadAuthContext {
                principal: req.caller.to_string(),
                is_human: req.is_human,
                multi_user: req.multi_user,
            };
            let Some(st) = raw_be.as_ref() else {
                return Ok(false);
            };
            let read_fn = |r| st.backend().read(r);
            let allowed = scope_auth
                .can_read_node(&rctx, req.node, Some(&read_fn))
                .map_err(|e| {
                    format!(
                        "permission denied: failed to evaluate scope visibility in store '{}': {}",
                        req.alias,
                        redact_scope_error(&e, &[])
                    )
                })?;
            if !allowed {
                return Ok(false);
            }
        }
        let authorizer = req.fallback_authorizer.cloned().or_else(|| {
            raw_be
                .as_ref()
                .and_then(|st| st.hooks_context_snapshot().and_then(|c| c.extensions.get::<ReadAuthorizerHandle>().map(|r| (*r).clone())).or_else(|| st.declarative_policy_read_authorizer().map(ReadAuthorizerHandle::new)))
        });
        let policy = SessionReadPolicy::Principal {
            bound: req.caller.to_string(),
            is_human: req.is_human,
            restricted_tables: BTreeSet::new(),
            multi_user: req.multi_user,
            authorizer,
        };
        let target: &dyn StoreBackend = match raw_be.as_ref() {
            Some(st) => st.backend().as_ref(),
            None => req.store,
        };
        policy.is_node_visible_for_backend(target, req.node).map_err(|e| {
            format!(
                "permission denied: failed to evaluate read visibility in store '{}': {}",
                req.alias,
                impromptu_core::state::redact_uri_passwords_in_text(&e.to_string())
            )
        })
    }

    fn mint_socket_principal_token(
        &self,
        sock: Option<&Path>,
        auth_scope: Option<&str>,
        canonical_principal: &str,
    ) -> Option<String> {
        mint_principal_token_for_socket(sock, auth_scope, canonical_principal)
    }

    fn project_router_slots(
        &self,
        ctx: &Context,
    ) -> Option<Vec<(SwarmBackendSlot, StoreAccessMode)>> {
        let router = ctx.extensions.get::<StoreRouter>()?;
        Some(
            router
                .slots()
                .iter()
                .map(|s| {
                    (
                        SwarmBackendSlot {
                            alias: s.alias.clone(),
                            backend: wrap_host_swarm_store(s.store.clone()),
                            default_caller: s.default_caller.clone(),
                            primary: s.primary,
                        },
                        router.mode_for(&s.alias),
                    )
                })
                .collect(),
        )
    }

    fn attach_backend_extension(&self, ctx: &mut Context, att: AttachedBackend) {
        let st = recover_host_swarm_store(&att.backend);
        ctx.extensions.insert(AttachedStore {
            alias: att.alias.clone(),
            store: st,
            principal: att.principal.clone(),
            role: att.role.clone(),
            primary: att.primary,
            watcher: None,
        });
        ctx.extensions.insert(att);
    }

    fn store_has_registered_node_kind(
        &self,
        store: &dyn StoreBackend,
        kind: &str,
    ) -> Option<bool> {
        let st = lookup_tracked_store(store)?;
        st.hooks().map(|_| st.has_registered_node_kind(kind))
    }

    fn store_graph_schema_registry(&self, store: &dyn StoreBackend) -> Option<GraphSchemaRegistry> {
        let st = lookup_tracked_store(store)?;
        st.hooks().map(|h| h.graph_schema_registry())
    }
}

// ── `ScopedSwarmStoreHost` ──────────────────────────────────────────────────────────────────────

#[derive(Clone)]
enum ScopeHostMode {
    Mint(TurnScopeSpec),
    SignedToken {
        raw_token: Arc<Zeroizing<String>>,
        active_scope_id: Option<String>,
    },
}

/// [`SwarmStoreHost`] wrapping [`DefaultSwarmStoreHost`] to bind every opened turn Store
/// with an HMAC-signed `ScopeToken` (`Store::with_signed_scope_token`) and mint strictly
/// attenuated live-epoch child tokens for in-process sub-agents without exposing the
/// signing secret to agent environments, `Context::trusted()`, prompts, or logs.
pub struct ScopedSwarmStoreHost {
    mode: ScopeHostMode,
    secret: ScopeSigningSecret,
    resolved_active_scope: Mutex<Option<String>>,
    rpc_child_backends: Mutex<HashMap<usize, Weak<dyn StoreBackend>>>,
}

impl fmt::Debug for ScopedSwarmStoreHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mode_label = match &self.mode {
            ScopeHostMode::Mint(spec) => format!("Mint({})", spec.scope_id),
            ScopeHostMode::SignedToken { .. } => "SignedToken(<redacted>)".to_string(),
        };
        f.debug_struct("ScopedSwarmStoreHost")
            .field("mode", &mode_label)
            .field("secret", &self.secret)
            .finish_non_exhaustive()
    }
}

impl ScopedSwarmStoreHost {
    /// Creates a host that mints short-lived `ScopeToken`s from `spec` using `secret`.
    pub fn for_spec(spec: TurnScopeSpec, secret: ScopeSigningSecret) -> Arc<Self> {
        let active = spec.scope_id.clone();
        Arc::new(Self {
            mode: ScopeHostMode::Mint(spec),
            secret,
            resolved_active_scope: Mutex::new(Some(active)),
            rpc_child_backends: Mutex::new(HashMap::new()),
        })
    }

    /// Creates a host that verifies and binds a pre-minted `st1.*` token using `secret`.
    pub fn for_signed_token(
        raw_token: Zeroizing<String>,
        active_scope_id: Option<String>,
        secret: ScopeSigningSecret,
    ) -> Arc<Self> {
        Arc::new(Self {
            mode: ScopeHostMode::SignedToken {
                raw_token: Arc::new(raw_token),
                active_scope_id: active_scope_id.clone(),
            },
            secret,
            resolved_active_scope: Mutex::new(active_scope_id),
            rpc_child_backends: Mutex::new(HashMap::new()),
        })
    }

    fn record_rpc_child_backend(&self, backend: &Arc<dyn StoreBackend>) {
        let key = Arc::as_ptr(backend) as *const () as usize;
        let mut map = lock_or_recover(&self.rpc_child_backends);
        if map.len() >= 64 {
            map.retain(|_, w| w.strong_count() > 0);
        }
        map.insert(key, Arc::downgrade(backend));
    }

    fn is_rpc_child_backend(&self, backend: &dyn StoreBackend) -> bool {
        let key = std::ptr::from_ref(backend) as *const () as usize;
        let mut map = lock_or_recover(&self.rpc_child_backends);
        match map.get(&key) {
            Some(w) if w.strong_count() > 0 => true,
            Some(_) => {
                map.remove(&key);
                false
            }
            None => false,
        }
    }

    pub fn active_scope_id(&self) -> Option<String> {
        lock_or_recover(&self.resolved_active_scope).clone()
    }

    fn bind_opened_store(&self, store: Store, caller: &Caller, read_only: bool) -> Result<Store, String> {
        let session = match &self.mode {
            ScopeHostMode::Mint(spec) => {
                let eff = if read_only { spec.as_read_only() } else { spec.clone() };
                TurnScopeSession::bind_store(store, &caller.principal, &eff, self.secret.clone())?
            }
            ScopeHostMode::SignedToken { raw_token, active_scope_id } => {
                let base = TurnScopeSession::bind_signed_token(
                    store,
                    raw_token.as_str(),
                    self.secret.clone(),
                    active_scope_id.as_deref(),
                )?;
                let canon_caller = normalize_scope_actor(&caller.principal)?;
                if base.token().actor() != canon_caller {
                    return Err(format!(
                        "permission denied: scope token actor '{}' does not match caller '{canon_caller}'",
                        base.token().actor()
                    ));
                }
                if read_only && !base.token().write_scopes().is_empty() {
                    base.attenuate_child(&ChildScopeRequest {
                        actor: canon_caller,
                        read_only: true,
                        ..ChildScopeRequest::default()
                    })?
                } else {
                    base
                }
            }
        };
        let mut slot = lock_or_recover(&self.resolved_active_scope);
        if slot.is_none() {
            *slot = Some(session.active_scope_id().to_string());
        }
        Ok(session.store().clone())
    }
}

impl SwarmStoreHost for ScopedSwarmStoreHost {
    fn open_wired_attachment(
        &self,
        req: &WireAttachmentOpenReq<'_>,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        let raw = DefaultSwarmStoreHost.open_wired_attachment(req)?;
        let opened = recover_host_swarm_store(&raw);
        let scoped = self.bind_opened_store(opened, req.caller, req.read_only)?;
        Ok(wrap_host_swarm_store(scoped))
    }

    fn ensure_shared_store_daemon(
        &self,
        cfg_path: Option<&Path>,
        db_path: &Path,
    ) -> Result<PathBuf, String> {
        DefaultSwarmStoreHost.ensure_shared_store_daemon(cfg_path, db_path)
    }

    fn configure_wired_swarm_store(&self, store: &Arc<dyn StoreBackend>) {
        DefaultSwarmStoreHost.configure_wired_swarm_store(store);
    }

    fn register_wired_context(
        &self,
        ctx: &mut Context,
        attached: Vec<WiredAttachmentSpec>,
    ) -> Result<(Arc<dyn TurnStoreResolver>, String), String> {
        let primary_meta = attached
            .iter()
            .find(|a| a.primary)
            .or_else(|| attached.first())
            .map(|a| {
                let st = recover_host_swarm_store(&a.backend);
                (a.alias.clone(), a.principal.clone(), a.role.clone(), st)
            });
        let out = DefaultSwarmStoreHost.register_wired_context(ctx, attached)?;
        if let (Some((alias, principal, role, st)), Some(active)) =
            (primary_meta, self.active_scope_id())
        {
            if let Some(tok) = st.scope_token().cloned() {
                if !ctx.extensions.contains::<AttachedStore>() {
                    ctx.extensions.insert(AttachedStore {
                        alias,
                        store: st,
                        principal,
                        role,
                        primary: true,
                        watcher: None,
                    });
                }
                project_context_scope(ctx, &active, &tok);
            }
        }
        Ok(out)
    }

    fn spawn_watcher(&self, req: SpawnSwarmWatcherReq) -> tokio::task::JoinHandle<()> {
        DefaultSwarmStoreHost.spawn_watcher(req)
    }

    fn open_inproc_child_store(
        &self,
        req: &InprocChildStoreReq<'_>,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        let target_store = recover_host_swarm_store(req.target_store);
        if target_store.scope_token().is_none() {
            return DefaultSwarmStoreHost.open_inproc_child_store(req);
        }
        let child_tok = mint_attenuated_child_token(
            &target_store,
            &self.secret,
            &ChildScopeRequest {
                actor: req.canonical_principal.to_string(),
                read_only: req.read_only,
                ..ChildScopeRequest::default()
            },
        )?;
        if let Some(w) = child_tok.write_scopes().iter().find(|w| !child_tok.can_read(w)) {
            return Err(format!(
                "in-process RPC child cannot bind write-only scope '{w}' because its policy:scope:{w} descriptor is unreadable over the scoped RPC server; include '{w}' in read_scopes or use SharedInproc"
            ));
        }
        let server_store = target_store
            .with_signed_scope_token(self.secret.as_bytes(), child_tok.as_str())
            .map_err(|e| redact_scope_error(&e.to_string(), &[child_tok.as_str()]))?;
        let client_store = open_inproc_child_store_inner(server_store, req)?;
        let scoped_client = client_store
            .with_signed_scope_token(self.secret.as_bytes(), child_tok.as_str())
            .map_err(|e| redact_scope_error(&e.to_string(), &[child_tok.as_str()]))?;
        self.record_rpc_child_backend(scoped_client.backend());
        Ok(wrap_host_swarm_store(scoped_client))
    }

    fn bind_inproc_child_store(
        &self,
        child_ctx: &mut Context,
        fresh_tools_ctx: &mut Context,
        mut req: BindInprocChildStoreReq,
    ) -> Result<Arc<dyn TurnStoreResolver>, String> {
        use impromptu_core::tool::ContextToolExt as _;
        let mut child_store = recover_host_swarm_store(&req.child_store);
        let mut projected: Option<(String, impromptu_store::ScopeToken)> = None;
        if let Some(parent_tok) = child_store.scope_token().cloned() {
            let parent_active = self.active_scope_id();
            let requested_scope = match child_ctx.trusted().get(TRUSTED_SCOPE_ID) {
                Some(serde_json::Value::String(s)) => {
                    let clean = validate_scope_id(s.trim()).map_err(|e| e.to_string())?;
                    Some(clean.to_string())
                }
                Some(_) => {
                    return Err("permission denied: trusted scope_id must be a canonical string".into());
                }
                None => None,
            };
            let is_narrowed = requested_scope
                .as_deref()
                .is_some_and(|rs| parent_active.as_deref() != Some(rs));
            let needs_attenuate = parent_tok.actor() != req.canonical_principal
                || (req.mode.is_read_only() && !parent_tok.write_scopes().is_empty())
                || is_narrowed;
            let is_rpc_child = self.is_rpc_child_backend(child_store.backend().as_ref());
            if is_rpc_child && parent_tok.actor() != req.canonical_principal {
                return Err(format!(
                    "permission denied: in-process RPC child store is pinned to actor '{}', cannot rebind to '{}'",
                    parent_tok.actor(),
                    req.canonical_principal
                ));
            }
            let (eff_tok, eff_active) = if needs_attenuate {
                let mut child_req = ChildScopeRequest {
                    actor: req.canonical_principal.clone(),
                    read_only: req.mode.is_read_only(),
                    ..ChildScopeRequest::default()
                };
                if is_narrowed {
                    if let Some(ref rs) = requested_scope {
                        let is_strict_write_child = !parent_tok.can_read(rs)
                            && !parent_tok.can_write(rs)
                            && parent_tok
                                .write_scopes()
                                .iter()
                                .any(|p| is_strict_child_scope(p, rs));
                        if is_strict_write_child && !req.mode.is_read_only() {
                            if is_rpc_child {
                                return Err(format!(
                                    "in-process RPC child cannot narrow to strict child write scope '{rs}' after opening its scoped RPC server; use SharedInproc or grant '{rs}' before opening"
                                ));
                            }
                            child_req.disposable_write_scope = Some(rs.clone());
                        } else {
                            child_req.read_scopes = Some(BTreeSet::from([rs.clone()]));
                            if !req.mode.is_read_only() {
                                child_req.write_scopes = Some(if parent_tok.can_write(rs) {
                                    BTreeSet::from([rs.clone()])
                                } else {
                                    BTreeSet::new()
                                });
                            }
                        }
                    }
                }
                let next_tok = mint_attenuated_child_token(&child_store, &self.secret, &child_req)?;
                child_store = child_store
                    .with_signed_scope_token(self.secret.as_bytes(), next_tok.as_str())
                    .map_err(|e| redact_scope_error(&e.to_string(), &[next_tok.as_str()]))?;
                req.child_store = wrap_host_swarm_store(child_store.clone());
                let active = requested_scope
                    .or(parent_active)
                    .or_else(|| next_tok.write_scopes().iter().chain(next_tok.read_scopes()).next().cloned())
                    .unwrap_or_else(|| impromptu_store::DEFAULT_SCOPE_ID.to_string());
                (next_tok, active)
            } else {
                let active = requested_scope
                    .or(parent_active)
                    .or_else(|| parent_tok.write_scopes().iter().chain(parent_tok.read_scopes()).next().cloned())
                    .unwrap_or_else(|| impromptu_store::DEFAULT_SCOPE_ID.to_string());
                (parent_tok, active)
            };
            projected = Some((eff_active, eff_tok));
        }
        let resolver = DefaultSwarmStoreHost.bind_inproc_child_store(child_ctx, fresh_tools_ctx, req)?;
        if let Some((active, tok)) = projected {
            project_context_scope(child_ctx, &active, &tok);
            #[cfg(feature = "pkg-services")]
            {
                let turn_host = crate::scoped_services_turn_host();
                child_ctx.extensions.insert(Arc::clone(&turn_host));
                fresh_tools_ctx.extensions.insert(turn_host);
            }
        }
        Ok(resolver)
    }

    fn bind_ephemeral_fork_memory_store(
        &self,
        fork_ctx: &mut Context,
        fresh_tools_ctx: &mut Context,
        alias: &str,
        caller: &Caller,
        role: Option<&str>,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        DefaultSwarmStoreHost.bind_ephemeral_fork_memory_store(
            fork_ctx,
            fresh_tools_ctx,
            alias,
            caller,
            role,
        )
    }

    fn open_memory_store_for_test(&self) -> Result<Arc<dyn StoreBackend>, String> {
        DefaultSwarmStoreHost.open_memory_store_for_test()
    }

    fn explicit_caller(&self, store: &dyn StoreBackend) -> Option<Caller> {
        DefaultSwarmStoreHost.explicit_caller(store)
    }

    fn rebind_store_caller(
        &self,
        store: &Arc<dyn StoreBackend>,
        caller: Caller,
    ) -> Arc<dyn StoreBackend> {
        DefaultSwarmStoreHost.rebind_store_caller(store, caller)
    }

    fn stores_share_backend(&self, a: &dyn StoreBackend, b: &dyn StoreBackend) -> Option<bool> {
        DefaultSwarmStoreHost.stores_share_backend(a, b)
    }

    fn ctx_turn_store_resolver(&self, ctx: &Context) -> Option<Arc<dyn TurnStoreResolver>> {
        DefaultSwarmStoreHost.ctx_turn_store_resolver(ctx)
    }

    fn ctx_attached_backend(&self, ctx: &Context) -> Option<AttachedBackend> {
        DefaultSwarmStoreHost.ctx_attached_backend(ctx)
    }

    fn ctx_attached_watch(&self, ctx: &Context) -> Option<AttachedBackendWatch> {
        DefaultSwarmStoreHost.ctx_attached_watch(ctx)
    }

    fn ctx_attached_hooks(&self, ctx: &Context) -> Option<Arc<dyn SwarmWatcherHooks>> {
        DefaultSwarmStoreHost.ctx_attached_hooks(ctx)
    }

    fn store_read_authorizer(&self, store: &Arc<dyn StoreBackend>) -> Option<ReadAuthorizerHandle> {
        DefaultSwarmStoreHost.store_read_authorizer(store)
    }

    fn store_commit_auth_resolver(&self, store: &dyn StoreBackend) -> Option<CommitAuthResolver> {
        DefaultSwarmStoreHost.store_commit_auth_resolver(store)
    }

    fn store_is_remote_origin(&self, store: &Arc<dyn StoreBackend>) -> bool {
        DefaultSwarmStoreHost.store_is_remote_origin(store)
    }

    fn query_visible_events_page(
        &self,
        store: &dyn StoreBackend,
        caller: &str,
        query: &EventsPageQuery,
        authorizer: Option<&ReadAuthorizerHandle>,
    ) -> Result<EventsPageResult, String> {
        DefaultSwarmStoreHost.query_visible_events_page(store, caller, query, authorizer)
    }

    fn is_node_visible_for_principal(&self, req: NodeVisibilityReq<'_>) -> Result<bool, String> {
        DefaultSwarmStoreHost.is_node_visible_for_principal(req)
    }

    fn mint_socket_principal_token(
        &self,
        _sock: Option<&Path>,
        _auth_scope: Option<&str>,
        _canonical_principal: &str,
    ) -> Option<String> {
        // Defense-in-depth alongside `scope_spawn_guard`: scope-bound turns only
        // spawn `inproc://` children and must not mint unscoped socket tokens.
        None
    }

    fn project_router_slots(
        &self,
        ctx: &Context,
    ) -> Option<Vec<(SwarmBackendSlot, StoreAccessMode)>> {
        DefaultSwarmStoreHost.project_router_slots(ctx)
    }

    fn attach_backend_extension(&self, ctx: &mut Context, att: AttachedBackend) {
        DefaultSwarmStoreHost.attach_backend_extension(ctx, att);
    }

    fn store_has_registered_node_kind(
        &self,
        store: &dyn StoreBackend,
        kind: &str,
    ) -> Option<bool> {
        DefaultSwarmStoreHost.store_has_registered_node_kind(store, kind)
    }

    fn store_graph_schema_registry(&self, store: &dyn StoreBackend) -> Option<GraphSchemaRegistry> {
        DefaultSwarmStoreHost.store_graph_schema_registry(store)
    }
}
