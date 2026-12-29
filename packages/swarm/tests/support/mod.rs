#![allow(dead_code)]
//! Dev-only (`#[cfg(test)]`) [`SwarmStoreHost`] and [`SwarmHookTarget`] implementation backed by
//! the `impromptu_store` dev-dependency (`0` production dependency on `impromptu_store`).

use impromptu_swarm::{SwarmWatcherConfig, SwarmWatcherHooksTrait as SwarmWatcherHooks};
use impromptu_swarm::{
    BindInprocChildStoreReq, InprocChildStoreReq, NodeVisibilityReq, SpawnSwarmWatcherReq,
    SwarmBackendSlot, SwarmHookRegistrar, SwarmHookTarget, SwarmStoreHost, WireAttachmentOpenReq,
    WiredAttachmentSpec,
};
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
    EphemeralStore, OpenedStore, ProtectedWrites, RpcStoreBackend, RpcStoreOpener,
    SessionReadPolicy, Store, StoreAdapter, StoreHandle, StoreOpenParams, StoreOpener, StoreRouter,
    StoreServerAuth, StoreServerOpener, StoreSlot, StoreWatcher, StoreWatcherConfig,
    StoreWatcherHooks,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};

fn push_unique_prefixes(dst: &mut Vec<String>, prefixes: &[&str]) {
    for raw in prefixes {
        if !dst.iter().any(|p| p == raw) {
            dst.push((*raw).to_string());
        }
    }
}

pub struct HookedTestStore<'a>(pub &'a Store);

impl SwarmHookRegistrar for HookedTestStore<'_> {
    fn has_hooks(&self) -> bool {
        self.0.hooks().is_some()
    }
    fn has_schema_registry(&self) -> bool {
        self.0.hooks().is_some()
    }
    fn register_graph_schemas(
        &self,
        f: &mut dyn FnMut(&mut GraphSchemaRegistry) -> Result<(), String>,
    ) -> Result<(), String> {
        if !self.has_hooks() {
            return Err("permission denied: unhooked Store cannot register Swarm graph schemas".into());
        }
        self.0.register_graph_schemas(f)
    }
    fn add_mutable_tag_prefixes(
        &self,
        mutable_prefixes: &[&str],
        store_mutable_prefixes: &[&str],
    ) -> Result<bool, String> {
        if self.0.hooks().is_none() {
            return Ok(false);
        }
        self.0.update_protected_writes(|pw| {
            push_unique_prefixes(&mut pw.mutable_tag_prefixes, mutable_prefixes);
            push_unique_prefixes(&mut pw.store_mutable_tag_prefixes, store_mutable_prefixes);
        })
    }
    fn has_commit_normalizer(&self, name: &str) -> bool {
        self.0.has_commit_normalizer(name)
    }
    fn register_commit_normalizer(&self, n: Arc<dyn CommitNormalizer>) -> Result<(), String> {
        self.0.register_commit_normalizer(n)
    }
    fn has_commit_validator(&self, name: &str) -> bool {
        self.0.has_commit_validator(name)
    }
    fn register_commit_validator(&self, v: Arc<dyn CommitValidator>) -> Result<(), String> {
        self.0.register_commit_validator(v)
    }
}

impl SwarmHookTarget for HookedTestStore<'_> {
    fn store_backend(&self) -> &dyn StoreBackend {
        self.0
    }
}

pub fn configure_swarm_store(store: &Store) {
    impromptu_swarm::configure_swarm_store(&HookedTestStore(store));
}

pub fn register_swarm_schemas_on_store(store: &Store) -> Result<(), String> {
    impromptu_swarm::register_swarm_schemas_on_store(&HookedTestStore(store))
}

pub fn apply_swarm_mutable_tag_prefixes(store: &Store) -> Result<bool, String> {
    impromptu_swarm::apply_swarm_mutable_tag_prefixes(&HookedTestStore(store))
}

pub fn wire_store_agent_lifecycle(
    ctx: &mut Context,
    mut opts: impromptu_swarm::StoreWiringOpts<'_>,
) -> Result<impromptu_swarm::StoreWireResult, String> {
    if opts.store_host.is_none() && impromptu_swarm::ctx_swarm_store_host(ctx).is_none() {
        opts.store_host = Some(test_swarm_store_host());
    }
    impromptu_swarm::wire_store_agent_lifecycle(ctx, opts)
}

pub fn to_swarm_watcher_cfg(cfg: &StoreWatcherConfig) -> SwarmWatcherConfig {
    SwarmWatcherConfig {
        caller: cfg.caller.clone(),
        filter: cfg.filter.clone(),
        since_seq: cfg.since_seq,
        turn: cfg.turn,
        hooks: cfg.hooks.as_ref().map(|h| Arc::new(StoreToSwarm(Arc::clone(h))) as _),
    }
}

type TrackedStoreEntry = (Weak<dyn StoreBackend>, Store);

static TEST_STORES: LazyLock<Mutex<HashMap<usize, TrackedStoreEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn wrap_test_store(store: Store) -> Arc<dyn StoreBackend> {
    let be = store.as_hooked_backend();
    let key = Arc::as_ptr(&be) as *const () as usize;
    let weak = Arc::downgrade(&be);
    let mut map = lock_or_recover(&TEST_STORES);
    if map.len() >= 128 {
        map.retain(|_, (w, _)| w.strong_count() > 0);
    }
    map.insert(key, (weak, store));
    be
}

fn lookup_test_store(b: &dyn StoreBackend) -> Option<Store> {
    let key = std::ptr::from_ref(b) as *const () as usize;
    let mut map = lock_or_recover(&TEST_STORES);
    match map.get(&key) {
        Some((w, st)) if w.strong_count() > 0 => Some(st.clone()),
        Some(_) => {
            map.remove(&key);
            None
        }
        None => None,
    }
}

pub fn recover_test_store(b: &Arc<dyn StoreBackend>) -> Store {
    lookup_test_store(b.as_ref()).unwrap_or_else(|| Store::from_backend(Arc::clone(b)))
}

struct SwarmToStore(Arc<dyn SwarmWatcherHooks>);

impl StoreWatcherHooks for SwarmToStore {
    fn cursor_get(&self, s: &Store, p: &str) -> Result<Option<u64>, String> {
        self.0.cursor_get(s, p)
    }
    fn cursor_set(&self, s: &Store, p: &str, seq: u64) -> Result<(), String> {
        self.0.cursor_set(s, p, seq)
    }
    fn cursor_advance(&self, s: &Store, p: &str, seq: u64, ts: &[u64]) -> Result<(), String> {
        self.0.cursor_advance(s, p, seq, ts)
    }
    fn on_heartbeat(&self, s: &Store, p: &str, ms: i64) {
        self.0.on_heartbeat(s, p, ms);
    }
}

struct StoreToSwarm(Arc<dyn StoreWatcherHooks>);

impl SwarmWatcherHooks for StoreToSwarm {
    fn cursor_get(&self, s: &dyn StoreBackend, p: &str) -> Result<Option<u64>, String> {
        let st = lookup_test_store(s).ok_or("missing test store")?;
        self.0.cursor_get(&st, p)
    }
    fn cursor_set(&self, s: &dyn StoreBackend, p: &str, seq: u64) -> Result<(), String> {
        let st = lookup_test_store(s).ok_or("missing test store")?;
        self.0.cursor_set(&st, p, seq)
    }
    fn cursor_advance(
        &self,
        s: &dyn StoreBackend,
        p: &str,
        seq: u64,
        ts: &[u64],
    ) -> Result<(), String> {
        let st = lookup_test_store(s).ok_or("missing test store")?;
        self.0.cursor_advance(&st, p, seq, ts)
    }
    fn on_heartbeat(&self, s: &dyn StoreBackend, p: &str, ms: i64) {
        if let Some(st) = lookup_test_store(s) {
            self.0.on_heartbeat(&st, p, ms);
        }
    }
}

pub fn to_store_watcher_cfg(cfg: &SwarmWatcherConfig) -> StoreWatcherConfig {
    StoreWatcherConfig {
        caller: cfg.caller.clone(),
        filter: cfg.filter.clone(),
        since_seq: cfg.since_seq,
        turn: cfg.turn,
        hooks: cfg.hooks.as_ref().map(|h| Arc::new(SwarmToStore(Arc::clone(h))) as _),
    }
}

fn to_store_target(t: &StoreTarget) -> impromptu_store::StoreTarget {
    match t {
        StoreTarget::Sqlite(p) => impromptu_store::StoreTarget::Sqlite(p.clone()),
        StoreTarget::Memory => impromptu_store::StoreTarget::Memory,
        StoreTarget::Uri(u) => impromptu_store::StoreTarget::Uri(u.clone()),
    }
}

struct InprocOpener(Store);

impl StoreServerOpener for InprocOpener {
    fn open(&self, _: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
        Ok(OpenedStore {
            backend: Arc::clone(self.0.backend()),
            backend_name: "inproc-rpc".into(),
            path: None,
            shared_hooks: self.0.hooks().cloned(),
        })
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct TestSwarmStoreHost;

pub fn test_swarm_store_host() -> Arc<dyn SwarmStoreHost> {
    Arc::new(TestSwarmStoreHost)
}

fn store_read_authz(st: &Store) -> Option<ReadAuthorizerHandle> {
    st.hooks_context_snapshot()
        .and_then(|c| c.extensions.get::<ReadAuthorizerHandle>().map(|r| (*r).clone()))
        .or_else(|| st.declarative_policy_read_authorizer().map(ReadAuthorizerHandle::new))
}

impl SwarmStoreHost for TestSwarmStoreHost {
    fn open_wired_attachment(
        &self,
        req: &WireAttachmentOpenReq<'_>,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        if req.ephemeral_inproc_memory {
            let st = EphemeralStore::memory().store().clone().with_caller(req.caller.clone());
            return Ok(wrap_test_store(st));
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
                )?;
                Store::from_backend(Arc::new(be))
            } else {
                opener.open_read_only_sqlite(p)?
            }
        } else {
            opener.open(&to_store_target(req.target))?
        };
        Ok(wrap_test_store(opened.with_caller(req.caller.clone())))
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
        if let Some(st) = lookup_test_store(store.as_ref()) {
            configure_swarm_store(&st);
        }
    }

    fn register_wired_context(
        &self,
        ctx: &mut Context,
        attached: Vec<WiredAttachmentSpec>,
    ) -> Result<(Arc<dyn TurnStoreResolver>, String), String> {
        let mut slots = Vec::with_capacity(attached.len());
        let mut store_atts = Vec::with_capacity(attached.len());
        let (mut modes, mut profiles, mut co, mut uids, mut remotes) = (
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
        );
        for spec in attached {
            let st = recover_test_store(&spec.backend);
            modes.insert(spec.alias.clone(), spec.mode);
            profiles.insert(spec.alias.clone(), spec.profile);
            if let Some(c) = spec.client_only {
                co.insert(spec.alias.clone(), c);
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
            .with_client_only(co)
            .with_store_uids(uids)
            .with_remotes(remotes)
            .register(ctx);
        let router = StoreRouter::from_stores(slots)?.with_modes(modes);
        let hint = router.system_prompt_hint();
        ctx.extensions.insert(router.clone());
        Ok((Arc::new(router), hint))
    }

    fn spawn_watcher(&self, req: SpawnSwarmWatcherReq) -> tokio::task::JoinHandle<()> {
        let st = recover_test_store(&req.store);
        let (active, ctrl, urg) = (req.turn_active, req.control_predicate, req.urgent_predicate);
        let mut w = StoreWatcher::new(st, to_store_watcher_cfg(&req.cfg))
            .with_alias(&req.alias)
            .with_primary(req.primary)
            .with_remote(req.remote)
            .with_profile(req.profile)
            .with_turn_active_predicate(move || active())
            .with_control_predicate(move |ev| ctrl(ev))
            .with_urgent_predicate(move |ev, p| urg(ev, p));
        if let Some(ref uid) = req.store_uid {
            w = w.with_store_uid(uid);
        }
        tokio::spawn(w.run(req.queue, req.stop))
    }

    fn open_inproc_child_store(
        &self,
        req: &InprocChildStoreReq<'_>,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        let target = recover_test_store(req.target_store);
        let opener: Arc<dyn StoreServerOpener> = Arc::new(InprocOpener(target.clone()));
        let mut auth = StoreServerAuth::with_secret(req.secret, Some(req.scope.to_string()))
            .with_primary_target(":inproc:");
        if let Some(h) = target.hooks() {
            auth = auth.with_preinstalled_hooks(Arc::clone(h));
        }
        let be = RpcStoreBackend::connect_in_process_registry_with_token(
            move |sd| build_store_registry_with_auth("store-inproc", Some("0.1.0"), opener, auth, sd),
            Some(req.child_token.to_string()),
            StoreOpenParams { target: ":inproc:".into(), read_only: req.read_only, ..Default::default() },
        )?;
        let mut st = Store::from_backend(Arc::new(be)).with_caller(Caller::raw(req.canonical_principal));
        let prefixes = target.mutable_tag_prefixes();
        if !prefixes.is_empty() {
            let mut pw = ProtectedWrites::default();
            pw.mutable_tag_prefixes = prefixes;
            st = st.with_protected_writes(pw);
        }
        if req.configure_swarm {
            configure_swarm_store(&st);
        }
        Ok(wrap_test_store(st))
    }

    fn bind_inproc_child_store(
        &self,
        child_ctx: &mut Context,
        fresh_ctx: &mut Context,
        req: BindInprocChildStoreReq,
    ) -> Result<Arc<dyn TurnStoreResolver>, String> {
        let st = recover_test_store(&req.child_store);
        child_ctx.extensions.insert(AttachedStore {
            alias: req.alias.clone(),
            store: st.clone(),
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
            let ro = req.alias.clone();
            child_ctx.emit_handler(
                "store",
                Func::on("store.emit_ro", std::iter::empty::<&str>(), move |_, _| {
                    let msg = format!("permission denied: store '{ro}' is mounted read-only (mode=ro)");
                    async move { Err(msg) }
                }),
            );
        } else {
            child_ctx.emit_handler(
                "store",
                impromptu_store::store_emit_func(st.clone(), req.child_caller.clone()),
            );
        }
        let slots = vec![StoreSlot {
            alias: req.alias.clone(),
            store: st,
            default_caller: req.child_caller,
            primary: true,
        }];
        let router = StoreRouter::from_stores(slots)?
            .with_modes(BTreeMap::from([(req.alias, req.mode)]));
        child_ctx.extensions.insert(router.clone());
        router.clone().register(fresh_ctx);
        Ok(Arc::new(router))
    }

    fn bind_ephemeral_fork_memory_store(
        &self,
        fork_ctx: &mut Context,
        fresh_ctx: &mut Context,
        alias: &str,
        caller: &Caller,
        role: Option<&str>,
    ) -> Result<Arc<dyn StoreBackend>, String> {
        let st = EphemeralStore::memory().store().clone().with_caller(caller.clone());
        configure_swarm_store(&st);
        let wrapped = wrap_test_store(st.clone());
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
        router.register(fresh_ctx);
        Ok(wrapped)
    }

    fn open_memory_store_for_test(&self) -> Result<Arc<dyn StoreBackend>, String> {
        let st = EphemeralStore::memory().store().clone();
        configure_swarm_store(&st);
        Ok(wrap_test_store(st))
    }

    fn explicit_caller(&self, store: &dyn StoreBackend) -> Option<Caller> {
        store.explicit_caller()
    }

    fn rebind_store_caller(&self, store: &Arc<dyn StoreBackend>, caller: Caller) -> Arc<dyn StoreBackend> {
        wrap_test_store(recover_test_store(store).with_caller(caller))
    }

    fn stores_share_backend(&self, a: &dyn StoreBackend, b: &dyn StoreBackend) -> Option<bool> {
        Some(Arc::ptr_eq(lookup_test_store(a)?.backend(), lookup_test_store(b)?.backend()))
    }

    fn ctx_turn_store_resolver(&self, ctx: &Context) -> Option<Arc<dyn TurnStoreResolver>> {
        ctx.extensions.get::<StoreRouter>().map(|r| Arc::new((*r).clone()) as _)
    }

    fn ctx_attached_backend(&self, ctx: &Context) -> Option<AttachedBackend> {
        ctx.extensions.get::<AttachedStore>().map(|a| AttachedBackend {
            alias: a.alias.clone(),
            backend: wrap_test_store(a.store.clone()),
            principal: a.principal.clone(),
            role: a.role.clone(),
            primary: a.primary,
            watcher: a.watcher.as_ref().map(|w| AttachedBackendWatch {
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
            .and_then(|a| a.watcher.as_ref().and_then(|w| w.hooks.as_ref().cloned()))
            .map(|h| Arc::new(StoreToSwarm(h)) as _)
    }

    fn store_read_authorizer(&self, store: &Arc<dyn StoreBackend>) -> Option<ReadAuthorizerHandle> {
        lookup_test_store(store.as_ref()).and_then(|st| store_read_authz(&st))
    }

    fn store_commit_auth_resolver(&self, store: &dyn StoreBackend) -> Option<CommitAuthResolver> {
        lookup_test_store(store).and_then(|st| {
            st.hooks_context_snapshot()
                .and_then(|c| c.extensions.get::<CommitAuthResolver>().map(|r| (*r).clone()))
        })
    }

    fn store_is_remote_origin(&self, store: &Arc<dyn StoreBackend>) -> bool {
        lookup_test_store(store.as_ref()).map_or_else(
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
        let tracked = lookup_test_store(store);
        let auth = authorizer.cloned().or_else(|| tracked.as_ref().and_then(store_read_authz));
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
        let auth = req
            .fallback_authorizer
            .cloned()
            .or_else(|| lookup_test_store(req.store).and_then(|st| store_read_authz(&st)));
        let policy = SessionReadPolicy::Principal {
            bound: req.caller.to_string(),
            is_human: req.is_human,
            restricted_tables: BTreeSet::new(),
            multi_user: req.multi_user,
            authorizer: auth,
        };
        let tracked = lookup_test_store(req.store);
        let target: &dyn StoreBackend = match tracked.as_ref() {
            Some(st) => st.backend().as_ref(),
            None => req.store,
        };
        policy.is_node_visible_for_backend(target, req.node).map_err(|e| e.to_string())
    }

    fn mint_socket_principal_token(
        &self,
        sock: Option<&Path>,
        scope: Option<&str>,
        principal: &str,
    ) -> Option<String> {
        mint_principal_token_for_socket(sock, scope, principal)
    }

    fn project_router_slots(&self, ctx: &Context) -> Option<Vec<(SwarmBackendSlot, StoreAccessMode)>> {
        let router = ctx.extensions.get::<StoreRouter>()?;
        Some(
            router
                .slots()
                .iter()
                .map(|s| {
                    (
                        SwarmBackendSlot {
                            alias: s.alias.clone(),
                            backend: wrap_test_store(s.store.clone()),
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
        let st = recover_test_store(&att.backend);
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

    fn store_has_registered_node_kind(&self, store: &dyn StoreBackend, kind: &str) -> Option<bool> {
        let st = lookup_test_store(store)?;
        st.hooks().map(|_| st.has_registered_node_kind(kind))
    }

    fn store_graph_schema_registry(&self, store: &dyn StoreBackend) -> Option<GraphSchemaRegistry> {
        lookup_test_store(store)?.hooks().map(|h| h.graph_schema_registry())
    }
}
