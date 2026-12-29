//! Host-side [`SwarmStoreHost`] and [`SwarmHookRegistrar`] implementation composing
//! `impromptu_store` with the Store-free `impromptu_swarm` package (`specs/packages.md` W5.1).

use impromptu_core::rpc::RpcError;
use impromptu_core::state::{
    AttachedBackend, AttachedBackendWatch, Caller, CommitAuthResolver, CommitNormalizer,
    CommitValidator, EventsPageQuery, EventsPageResult, GraphSchemaRegistry, ReadAuthorizerHandle,
    StoreAccessMode, StoreBackend, StoreTarget, TurnStoreResolver,
};
use impromptu_core::{lock_or_recover, Context, Func};
use impromptu_store::adapter::{is_remote_store_origin, CoreStoreSection, StoreAttachmentInfo};
use impromptu_store::{
    build_store_registry_with_auth, ensure_store_daemon_for_target,
    mint_principal_token_for_socket, resolve_shared_store_socket_path, AttachedStore,
    EphemeralStore, HookedStoreBackend, OpenedStore, ProtectedWrites, RpcStoreBackend,
    RpcStoreOpener, SessionReadPolicy, Store, StoreAdapter, StoreHandle, StoreOpenParams,
    StoreOpener, StoreRouter, StoreServerAuth, StoreServerOpener, StoreSlot, StoreWatcher,
    StoreWatcherConfig, StoreWatcherHooks,
};
use impromptu_swarm::{
    configure_swarm_store, BindInprocChildStoreReq, InprocChildStoreReq, NodeVisibilityReq,
    SpawnSwarmWatcherReq, SwarmBackendSlot, SwarmHookRegistrar, SwarmHookTarget, SwarmStoreHost, SwarmWatcherConfig,
    SwarmWatcherHooksTrait as SwarmWatcherHooks, WireAttachmentOpenReq, WiredAttachmentSpec,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};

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
        Ok(OpenedStore {
            backend: Arc::clone(self.store.backend()),
            backend_name: "inproc-rpc".into(),
            path: None,
            shared_hooks: self.store.hooks().cloned(),
        })
    }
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
        let opener: Arc<dyn StoreServerOpener> =
            Arc::new(InprocSharedStoreOpener { store: target_store.clone() });
        let mut server_auth =
            StoreServerAuth::with_secret(req.secret, Some(req.scope.to_string()))
                .with_primary_target(":inproc:");
        if let Some(hooks) = target_store.hooks() {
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
        Ok(wrap_host_swarm_store(store))
    }

    fn bind_inproc_child_store(
        &self,
        child_ctx: &mut Context,
        fresh_tools_ctx: &mut Context,
        req: BindInprocChildStoreReq,
    ) -> Result<Arc<dyn TurnStoreResolver>, String> {
        let child_store = recover_host_swarm_store(&req.child_store);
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
        lookup_tracked_store(store.as_ref())
            .and_then(|st| st.hooks_context_snapshot().and_then(|c| c.extensions.get::<ReadAuthorizerHandle>().map(|r| (*r).clone())).or_else(|| st.declarative_policy_read_authorizer().map(ReadAuthorizerHandle::new)))
    }

    fn store_commit_auth_resolver(&self, store: &dyn StoreBackend) -> Option<CommitAuthResolver> {
        lookup_tracked_store(store).and_then(|st| st.hooks_context_snapshot().and_then(|c| c.extensions.get::<CommitAuthResolver>().map(|r| (*r).clone())))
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
            .or_else(|| tracked.as_ref().and_then(|st| st.hooks_context_snapshot().and_then(|c| c.extensions.get::<ReadAuthorizerHandle>().map(|r| (*r).clone())).or_else(|| st.declarative_policy_read_authorizer().map(ReadAuthorizerHandle::new))));
        let target: &dyn StoreBackend = match tracked.as_ref() {
            Some(st) => st.backend().as_ref(),
            None => store,
        };
        let multi_user = impromptu_core::state::is_effective_multi_user_backend(target)?;
        let policy = SessionReadPolicy::Principal {
            bound: caller.to_string(),
            is_human: impromptu_core::state::is_human_principal(caller),
            restricted_tables: BTreeSet::new(),
            multi_user,
            authorizer: auth,
        };
        policy.execute_events_page(target, query).map_err(|e| e.to_string())
    }

    fn is_node_visible_for_principal(&self, req: NodeVisibilityReq<'_>) -> Result<bool, String> {
        let authorizer = req.fallback_authorizer.cloned().or_else(|| {
            lookup_tracked_store(req.store)
                .and_then(|st| st.hooks_context_snapshot().and_then(|c| c.extensions.get::<ReadAuthorizerHandle>().map(|r| (*r).clone())).or_else(|| st.declarative_policy_read_authorizer().map(ReadAuthorizerHandle::new)))
        });
        let policy = SessionReadPolicy::Principal {
            bound: req.caller.to_string(),
            is_human: req.is_human,
            restricted_tables: BTreeSet::new(),
            multi_user: req.multi_user,
            authorizer,
        };
        let raw_be = lookup_tracked_store(req.store);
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
