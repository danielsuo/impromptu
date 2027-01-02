//! Standalone OSS runnable agent runtime (`impromptu`) composing `core` +
//! `plugins/*` (with [`UiBackend`] inversion for embedded or detached `imp ui`).

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
pub mod agent_cli;
pub mod builtins;
pub mod cli;
pub mod default_config;
#[cfg(feature = "pkg-turn")]
pub mod event_router;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
pub mod host_commands;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-turn"))]
pub mod net_authorizer;
pub mod pkg;
#[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
mod runner;
pub mod runtime;
#[cfg(feature = "pkg-store")]
pub mod scope_binding;
#[cfg(feature = "pkg-store")]
pub use scope_binding::{
    mint_attenuated_child_token, normalize_scope_actor, project_context_scope,
    read_scope_token_from_env, redact_scope_error, resolve_store_scope_secret,
    validate_scope_ttl_ms, ChildScopeRequest, ScopeSecretLookup, ScopeSigningSecret,
    TurnScopeInfo, TurnScopeSession, TurnScopeSpec, DEFAULT_TURN_SCOPE_TTL_SECS,
    MAX_TURN_SCOPE_COUNT, MAX_TURN_SCOPE_TTL_SECS, STORE_SCOPE_TOKEN_ENV, TRUSTED_SCOPE_ID,
};
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http"))]
pub use scope_binding::{attach_scope_token_to_http_config, attenuate_scope_token_http};
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub mod state_migrate;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub mod store_cli;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub mod store_seed;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub mod store_server;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub mod supervise;
#[cfg(all(feature = "pkg-store", feature = "pkg-swarm"))]
pub mod swarm_store_host;
#[cfg(all(feature = "pkg-store", feature = "pkg-swarm"))]
pub use swarm_store_host::{
    configure_host_swarm_store, default_swarm_store_host, recover_host_swarm_store, wrap_host_swarm_store,
    DefaultSwarmStoreHost, HookedSwarmStore, ScopedSwarmStoreHost,
};
pub mod ui_static;
pub mod widgets;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
mod wiring;

#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
pub use agent_cli::{
    resolve_agent_pool_config, run_agent_cli, run_agent_cli_with_runner,
    try_run_agent_cli_from_env, try_run_subsystem_cli_from_env, AgentArgs, AgentCliOpts,
    AgentCommandRunner, AgentEventStream, AgentStoreEndpointConfig, AgentStorePool,
    AgentStorePoolConfig, AgentStoreTarget, BoundStore, StoreEndpointConfig, StoresFileConfig,
    PRIMARY_STORE_ID,
};
#[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn")))]
pub async fn try_run_subsystem_cli_from_env() -> Option<Result<(), String>> {
    #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
    {
        try_run_store_cli_from_env().await
    }
    #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
    {
        None
    }
}
pub use builtins::{
    oss_builtin_entries, register_oss_builtins, register_self_store_daemon, sync_cos_for_config,
    CosSyncSummary, OSS_BUILTIN_PLUGIN_NAMES,
};
#[cfg(feature = "pkg-cos")]
pub use builtins::{bind_cos_protocol_if_enabled, BoundCosProtocol};
#[cfg(feature = "pkg-automations")]
pub use builtins::{
    bind_automation_host_context, build_builtin_cron_runtime, is_cron_enabled_for_config,
    resolve_automation_tool_ceiling, AutomationHostContextGuard,
};
#[cfg(feature = "pkg-store")]
pub use builtins::{
    builtin_strict_graph_schema_registry, configure_builtin_store_schemas,
    register_builtin_graph_schemas, register_extra_graph_schemas, ExtraGraphSchemaFn,
};
#[cfg(all(feature = "pkg-store", feature = "pkg-swarm"))]
pub use builtins::backfill_and_validate_builtin_store;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
pub use builtins::run_agent_cli_with;
pub use cli::{
    apply_global_output_format, apply_subcommand_store, augment_non_ui_global_store, is_headless,
    parse_output_schema, read_cli_token_from_env, validate_cli_env_var_name,
    AgentCli, AgentCliWith, DoctorArgs, EngineCommand, EngineOpts, GlobalOpts, InspectArgs,
    InspectCommand, MapArgs, MapCommand, OutputFormat, PkgCommand, RunOpts, ServeSubcommand,
    ServeUiArgs, StatusArgs, TestArgs, UiCommand, VersionArgs,
};
#[cfg(feature = "pkg-automations")]
pub use cli::{AutomationArgs, AutomationCommand};
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub use cli::{DownArgs, ServeStateArgs, StateArgs, StateSubcommand, UpArgs, UpTarget, UpgradeArgs};
#[cfg(feature = "pkg-turn")]
pub use event_router::EventRouter;
#[cfg(feature = "pkg-services")]
pub use impromptu_services::services::{
    AgentConfigState, AgentModelsState, AgentOopPluginsState, AgentServices, AgentServicesInitOpts,
    AgentToolsState, DiagnosticSeverity, StartupDiagnostic,
};
#[cfg(all(feature = "pkg-store", feature = "pkg-services"))]
mod services_host {
    use impromptu_core::plugin::{TableAccessDecl, TableDecl};
    use impromptu_core::rpc::RpcError;
    use serde_json::Value;
    use impromptu_core::state::{
        redact_uri_passwords_in_text, verify_pinned_store_uid_backend, AttachedBackend, Caller,
        StoreAccessKind, StoreBackend, StoreBackendOpener, StoreTarget, TrustedStoreEntry,
        TurnStoreResolver,
    };
    use impromptu_core::{lock_or_recover, Context, Plugin};
    use impromptu_services::plugin_bridge::PluginBridgeRpcHost;
    use impromptu_services::services::{
        is_local_sqlite_target, ServiceStoreOpenReq, ServicesRouterHit, ServicesStoreHost,
        ServicesTurnHost,
    };
    use impromptu_store::plugin_bridge::{
        exec_store_bridge_rpc, exec_store_table_rpc, extract_store_table_and_write, RowFormat,
    };
    use impromptu_store::rpc::StoreOpenParams;
    use impromptu_store::tools::{
        has_ambient_store_auth, open_alias_store, AliasOpenSpec, TurnRouteOpts,
    };
    use impromptu_store::{
        ensure_store_daemon_for_target, AttachedStore, RpcStoreBackend, RpcStoreOpener, Store,
        StoreOpener, StoreRouter,
    };
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    pub struct DefaultServicesStoreHost {
        opener: Mutex<Option<Arc<RpcStoreOpener>>>,
        cfg_path: Mutex<Option<PathBuf>>,
        primary: Mutex<Option<Store>>,
        stores: Mutex<Vec<(String, PathBuf, Store)>>,
    }

    impl DefaultServicesStoreHost {
        pub fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }

        pub fn take_primary_store(&self) -> Option<Store> {
            lock_or_recover(&self.primary).take()
        }

        pub fn take_stores(&self) -> Vec<(String, PathBuf, Store)> {
            std::mem::take(&mut *lock_or_recover(&self.stores))
        }
    }

    impl ServicesStoreHost for DefaultServicesStoreHost {
        fn ensure_daemon(
            &self,
            cfg_path: Option<&Path>,
            sock: &Path,
            db_path: &Path,
            store_plugin_roots: &[PathBuf],
        ) -> Result<(), String> {
            #[cfg(all(
                feature = "pkg-store-http",
                feature = "pkg-postgres-store",
                feature = "pkg-swarm"
            ))]
            if !sock.exists()
                && !db_path.exists()
                && !has_ambient_store_auth()
            {
                if let Some(owner) =
                    crate::store_server::fresh_local_solo_bootstrap_owner(cfg_path)?
                {
                    let st = crate::builtins::open_sqlite_http_store_blocking(
                        db_path.to_string_lossy().into_owned(),
                        false,
                        impromptu_store::StoreServerAuth::default(),
                    )?;
                    if !impromptu_store::backend::store_members_is_populated(st.backend().as_ref())?
                    {
                        st.seed_owner(&owner)?;
                    }
                }
            }
            ensure_store_daemon_for_target(None, cfg_path, sock, Some(db_path), store_plugin_roots)
                .map(|_| ())
        }

        fn build_opener(
            &self,
            cfg_path: Option<&Path>,
            store_plugin_roots: &[PathBuf],
            store_socket: Option<&Path>,
        ) -> Result<Arc<dyn StoreBackendOpener>, String> {
            let rpc = Arc::new(
                RpcStoreOpener::from_config_path(cfg_path)?
                    .with_store_plugin_roots(store_plugin_roots.to_vec())
                    .with_optional_store_socket(store_socket),
            );
            *lock_or_recover(&self.cfg_path) = cfg_path.map(Path::to_path_buf);
            *lock_or_recover(&self.opener) = Some(Arc::clone(&rpc));
            Ok(rpc)
        }

        fn open_store(
            &self,
            _opener: &dyn StoreBackendOpener,
            req: &ServiceStoreOpenReq<'_>,
        ) -> Result<Arc<dyn StoreBackend>, String> {
            let store_op = lock_or_recover(&self.opener)
                .clone()
                .ok_or_else(|| "DefaultServicesStoreHost opener not initialized".to_string())?;
            let mut st = match req.target {
                StoreTarget::Sqlite(p) if req.read_only && is_local_sqlite_target(req.target) => {
                    if let Some(sock) = req.sqlite_socket {
                        let be = RpcStoreBackend::connect_unix(
                            sock,
                            StoreOpenParams {
                                target: p.to_string_lossy().into_owned(),
                                read_only: true,
                                ..Default::default()
                            },
                        )
                        .map_err(|e| redact_uri_passwords_in_text(&e))?;
                        Store::from_backend(Arc::new(be))
                    } else {
                        store_op.open_read_only_sqlite(p)?
                    }
                }
                #[cfg(all(
                    feature = "pkg-store-http",
                    feature = "pkg-postgres-store",
                    feature = "pkg-swarm"
                ))]
                StoreTarget::Uri(u) if crate::store_server::is_http_store_target(u) => {
                    if !req.primary {
                        return Err(format!(
                            "secondary HTTP store '{}' ({}) cannot inherit ambient primary credentials; use 'imp agent --secondary-state' with '--secondary-token-env' or '--states-config'",
                            req.alias,
                            impromptu_store::redact_store_url_secrets(u),
                        ));
                    }
                    let cfg_p = lock_or_recover(&self.cfg_path).clone();
                    crate::store_server::open_http_store_from_env_or_config(
                        u,
                        cfg_p.as_deref(),
                        false,
                    )?
                }
                _ => {
                    #[cfg(all(
                        feature = "pkg-store-http",
                        feature = "pkg-postgres-store",
                        feature = "pkg-swarm"
                    ))]
                    if req.primary
                        && !req.read_only
                        && req.sqlite_socket.is_none()
                        && !has_ambient_store_auth()
                    {
                        if let StoreTarget::Sqlite(p) = req.target {
                            if is_local_sqlite_target(req.target) && !p.exists() {
                                let cfg_p = lock_or_recover(&self.cfg_path).clone();
                                if let Some(owner) =
                                    crate::store_server::fresh_local_solo_bootstrap_owner(
                                        cfg_p.as_deref(),
                                    )?
                                {
                                    let seed_st =
                                        crate::builtins::open_sqlite_http_store_blocking(
                                            p.to_string_lossy().into_owned(),
                                            false,
                                            impromptu_store::StoreServerAuth::default(),
                                        )?;
                                    if !impromptu_store::backend::store_members_is_populated(
                                        seed_st.backend().as_ref(),
                                    )? {
                                        seed_st.seed_owner(&owner)?;
                                    }
                                }
                            }
                        }
                    }
                    StoreOpener::open(
                        store_op.as_ref(),
                        &impromptu_store::StoreTarget::from(req.target.clone()),
                    )?
                }
            };
            let hooked = st.as_hooked_backend();
            if let Some(uid) = req.pinned_store_uid {
                verify_pinned_store_uid_backend(req.alias, hooked.as_ref(), uid)
                    .map_err(|e| redact_uri_passwords_in_text(&e))?;
            }
            if req.disable_protected_writes {
                st = st.without_protected_writes();
            }
            if st.hooks().is_some() {
                st.mutate_hook_context(|ctx| Plugin::register(req.store_rbac, ctx))?;
            }
            let out = st.as_hooked_backend();
            if req.primary {
                *lock_or_recover(&self.primary) = Some(st.clone());
            }
            if !req.read_only || req.primary {
                lock_or_recover(&self.stores)
                    .push((req.alias.to_string(), req.path.to_path_buf(), st));
            }
            Ok(out)
        }
    }

    pub fn default_services_store_host() -> Arc<dyn ServicesStoreHost> {
        DefaultServicesStoreHost::new()
    }

    struct DefaultServicesTurnHost {
        deny_unscoped_alias_open: bool,
    }

    impl ServicesTurnHost for DefaultServicesTurnHost {
        fn attached_backend(&self, ctx: &Context) -> Option<AttachedBackend> {
            ctx.extensions
                .get::<AttachedStore>()
                .as_deref()
                .map(AttachedStore::to_attached_backend)
        }

        fn has_router(&self, ctx: &Context) -> bool {
            ctx.extensions.contains::<StoreRouter>()
        }

        fn resolve_router(
            &self,
            ctx: &Context,
            store_arg: Option<&str>,
            trusted: Option<&BTreeMap<String, Value>>,
            access: StoreAccessKind,
        ) -> Option<Result<ServicesRouterHit, String>> {
            let router = ctx.extensions.get::<StoreRouter>()?;
            Some(
                TurnStoreResolver::resolve_turn_store(&*router, store_arg, trusted, access).map(
                    |resolved| {
                        let read_only = router.mode_for(&resolved.alias).is_read_only();
                        ServicesRouterHit { resolved, read_only }
                    },
                ),
            )
        }

        fn open_trusted_alias(
            &self,
            alias: &str,
            entry: &TrustedStoreEntry,
            open_ro: bool,
            fallback_caller: &Caller,
            cfg_path: Option<&Path>,
        ) -> Result<Arc<dyn StoreBackend>, String> {
            if self.deny_unscoped_alias_open {
                return Err(format!(
                    "permission denied: scope-bound turn cannot open unscoped store alias '{alias}'"
                ));
            }
            let raw_target = entry.path.as_deref().ok_or_else(|| {
                format!("permission denied: store '{alias}' has no configured target path")
            })?;
            let opts = TurnRouteOpts {
                label: "services",
                cfg_path,
                primary_target: None,
                primary_socket: None,
                cfg_store_id: None,
                preconfigured: false,
                fallback_caller,
                has_ambient_auth: has_ambient_store_auth(),
            };
            let st = open_alias_store(
                AliasOpenSpec {
                    alias,
                    raw_target,
                    socket: entry.socket.as_deref(),
                    auth_token: entry.auth_token.clone(),
                    scope_param: entry.scope.clone(),
                    pinned_uid: entry.store_uid.as_deref(),
                    is_primary: entry.primary,
                    open_ro,
                    strict_env_socket: true,
                },
                &opts,
            )
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
            Ok(st.as_hooked_backend())
        }
    }

    pub fn default_services_turn_host() -> Arc<dyn ServicesTurnHost> {
        Arc::new(DefaultServicesTurnHost { deny_unscoped_alias_open: false })
    }

    pub fn scoped_services_turn_host() -> Arc<dyn ServicesTurnHost> {
        Arc::new(DefaultServicesTurnHost { deny_unscoped_alias_open: true })
    }

    struct StoreBridgeRpcHost(Store);

    impl PluginBridgeRpcHost for StoreBridgeRpcHost {
        fn exec_bridge_rpc(
            &self,
            plugin: &str,
            resolver: Option<&dyn TurnStoreResolver>,
            method: &str,
            params: Value,
        ) -> Result<Value, RpcError> {
            exec_store_bridge_rpc(&self.0, plugin, resolver, method, params)
        }

        fn extract_table_and_write(
            &self,
            method: &str,
            params: &Value,
        ) -> Result<(String, bool), RpcError> {
            extract_store_table_and_write(method, params)
        }

        fn exec_table_rpc(
            &self,
            actor: &str,
            decl: Option<&TableDecl>,
            access: Option<&TableAccessDecl>,
            method: &str,
            params: Value,
        ) -> Result<Value, RpcError> {
            exec_store_table_rpc(&self.0, actor, decl, access, method, params, RowFormat::Nested)
        }
    }

    pub fn default_plugin_bridge_rpc_host(store: Store) -> Arc<dyn PluginBridgeRpcHost> {
        Arc::new(StoreBridgeRpcHost(store))
    }
}
#[cfg(all(feature = "pkg-store", feature = "pkg-services"))]
pub use services_host::{
    default_plugin_bridge_rpc_host, default_services_store_host, default_services_turn_host,
    scoped_services_turn_host, DefaultServicesStoreHost,
};
#[cfg(feature = "pkg-swarm")]
pub use impromptu_swarm::{
    attach_error_escalation, register_agent_spec, wire_store_agent_lifecycle, Actor, ActorBridge,
    ActorBridgeConfig, ActorUpsertReq, ErrorRelay, InprocForkMode, InprocLifetime, InprocOptions,
    InprocStateMode, InprocWorkspaceMode, Spawn, SpawnConfig, SpawnHandle, SpawnLimits,
    StoreAgentSpec, StoreWireResult, StoreWiringOpts, WiredStore, DEFAULT_SPAWN_SCHEME,
    INPROC_SCHEME, MAX_CHILDREN_PER_PARENT, MAX_SPAWN_DEPTH, PROC_SCHEME, REPLY_BOUNDARY_PROMPT,
    STDIO_SCHEME, UNIX_SCHEME,
};
#[cfg(feature = "pkg-turn")]
pub use impromptu_turn::{
    run_single_turn_prompt, run_turn_loop, Turn, TurnConfig, TurnRetry, TURN_RETRY_NAME,
};
#[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
pub use runner::RunOutcome;
#[cfg(all(feature = "pkg-store", feature = "pkg-services"))]
pub use builtins::spawn_colocated_setup_worker;
#[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
pub use store_server::{
    arm_parent_death_watch, ensure_set_cookie_secure, postgres_backend_entry,
    register_store_backend, run_store_http_server, run_store_server, run_store_server_with_opts,
    start_colocated_store_http, start_store_http_server, start_store_http_server_with,
    try_run_store_cli_from_env, ColocatedProxyAction, ColocatedProxyPolicy, ColocatedProxyReject,
    ColocatedProxyReq, ColocatedStoreHttp, ColocatedStoreHttpOpts, ResolvedStoreBackend,
    RunningStoreHttpServer, StoreBackendCaps, StoreBackendEntry, StoreBackendOpenCtx,
    StoreBackendRegistry, StoreOpenerFactory, StoreServerCliOpts, UiDiscoveryGuard,
    COLOCATED_LOOPBACK_AUTO_AUTH_HEADER, COLOCATED_LOOPBACK_AUTO_AUTH_PROXY_GATED,
    COLOCATED_STORE_UID_HEADER, COLOCATED_TAILSCALE_FUNNEL_HEADER, ENV_IMP_DATABASE_URL,
};
pub use ui_static::{
    extract_http_origin, is_valid_static_store_id, resolve_static_bind_addrs,
    resolve_static_ui_plan, StaticUiFileConfig, StaticUiFileStoreEntry, StaticUiServePlan,
    StaticUiStoreConfig,
};
pub use widgets::{UiBackend, UiCliArgs, UiHandle, UiWireOpts};
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
pub use wiring::{
    init_services_for_cli, resolve_effective_oop_specs, wire_store_agent_context,
    DEFAULT_AGENT_SYSTEM_PROMPT,
};

use clap::Parser;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
use impromptu_core::pkg::runtime::{ExecPluginsConfig, RuntimeExecPlugins};
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
use impromptu_core::plugin::{DefaultRuntimeBridge, ModelDecl, PluginSpec};
#[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
use impromptu_core::Context;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
use impromptu_models::PluginModel;
#[cfg(feature = "pkg-services")]
pub use impromptu_services::auto_update::{build_version, set_build_version};
#[cfg(not(feature = "pkg-services"))]
static RUNTIME_BUILD_VERSION: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
#[cfg(not(feature = "pkg-services"))]
pub fn set_build_version(version: Option<&'static str>) {
    if let Some(v) = version.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = RUNTIME_BUILD_VERSION.set(v);
    }
}
#[cfg(not(feature = "pkg-services"))]
pub fn build_version() -> &'static str {
    RUNTIME_BUILD_VERSION.get().copied().unwrap_or(impromptu_core::IMP_VERSION)
}

static OSS_DEFAULT_UPDATE_CHECKER: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Enables the default OSS GitHub Releases update checker for the `imp` leaf binary.
///
/// Downstream or custom binaries omit this call so their `[upgrade]` behavior stays
/// strictly opt-in and never defaults to upstream OSS release artifacts.
pub fn enable_oss_default_update_checker() {
    OSS_DEFAULT_UPDATE_CHECKER.store(true, std::sync::atomic::Ordering::Release);
}

/// Returns `true` when the active leaf binary opted into the default OSS GitHub
/// Releases update checker.
pub fn oss_default_update_checker_enabled() -> bool {
    OSS_DEFAULT_UPDATE_CHECKER.load(std::sync::atomic::Ordering::Acquire)
}

/// Projects `ctx`'s attached Store handle into a pure [`impromptu_core::state::AttachedBackend`]
/// so binary-only UI adapters stay decoupled from `impromptu_store` while preserving forked
/// `inproc://` child store handles and principals.
pub fn ctx_attached_backend(
    ctx: &impromptu_core::Context,
) -> Option<impromptu_core::state::AttachedBackend> {
    #[cfg(feature = "pkg-store")]
    {
        if let Some(att) = ctx.extensions.get::<impromptu_store::AttachedStore>() {
            let mut proj = att.to_attached_backend();
            if att.store.has_explicit_caller() {
                proj.principal = Some(att.store.default_caller().principal.clone());
            }
            return Some(proj);
        }
    }
    ctx.extensions.get::<impromptu_core::state::AttachedBackend>().map(|a| (*a).clone())
}

/// Returns the default [`impromptu_core::state::PluginStoreHost`] when `pkg-store` is enabled.
pub fn default_plugin_store_host() -> Option<Arc<dyn impromptu_core::state::PluginStoreHost>> {
    #[cfg(feature = "pkg-store")]
    {
        Some(Arc::new(impromptu_store::tools::DefaultPluginStoreHost))
    }
    #[cfg(not(feature = "pkg-store"))]
    {
        None
    }
}
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
use impromptu_store::Store;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
pub use wiring::ModelWiringHook;
#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
use wiring::{
    build_bootstrap_opts, init_agent_context, wire_plugins_and_models, AgentContextInitOpts,
    BootstrapBuildOpts, PluginHook, PluginModelWireOpts, PluginSetupHooks,
};

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn"))]
pub(crate) const DEFAULT_COMMAND_TIMEOUT_SECS: u64 = 120;

pub struct EngineRunOpts<'a> {
    pub bin_name: &'a str,
    pub dir: &'a Path,
    pub cfg_path: Option<&'a Path>,
    pub session: &'a str,
    pub resume: Option<&'a str>,
    pub fork: Option<&'a str>,
    pub output_format: OutputFormat,
    pub output_schema: Option<Value>,
    pub verbose: bool,
    pub has_bg: bool,
    pub print_banner: bool,
}

type DefaultConfigFn = Arc<dyn Fn() -> Result<Option<PathBuf>, String> + Send + Sync>;

#[derive(Default)]
pub struct Agent {
    cli: Option<AgentCli>,
    #[cfg(feature = "pkg-turn")]
    pub event_router: Arc<EventRouter>,
    pub fallback_principal: Option<String>,
    pub has_bg: bool,
    pub bin_name: Option<String>,
    pub print_banner: Option<bool>,
    pub ui: Option<Box<dyn UiBackend>>,
    pub ui_detached: bool,
    pub builtin_plugin_roots: Vec<std::path::PathBuf>,
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
    input_handler: Option<impromptu_services::InputHandler>,
    pub init_plugin_state: BTreeMap<String, Value>,
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
    plugin_env: BTreeMap<String, BTreeMap<String, String>>,
    default_config: Option<DefaultConfigFn>,
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
    extra_plugins: Vec<PluginSpec>,
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
    model_wiring: Option<ModelWiringHook>,
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
    pub(crate) remote_transport: Option<Arc<dyn impromptu_swarm::RemoteTransport>>,
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
    plugins: Vec<PluginHook>,
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
    turn_scope: Option<TurnScopeSpec>,
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
    scope_secret: Option<ScopeSigningSecret>,
}

impl Agent {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_cli(mut self, cli: AgentCli) -> Self {
        self.cli = Some(cli);
        self
    }
    pub fn with_ui<U: UiBackend + 'static>(mut self, ui: U) -> Self {
        self.ui = Some(Box::new(ui));
        self
    }
    pub fn with_detached_ui<U: UiBackend + 'static>(mut self, ui: U) -> Self {
        self.ui = Some(Box::new(ui));
        self.ui_detached = true;
        self
    }
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
    pub fn with_turn_scope(mut self, spec: TurnScopeSpec) -> Self {
        self.turn_scope = Some(spec);
        self
    }
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
    pub fn with_scope_secret(mut self, secret: ScopeSigningSecret) -> Self {
        self.scope_secret = Some(secret);
        self
    }
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
    pub fn with_input_handler(mut self, handler: impromptu_services::InputHandler) -> Self {
        self.input_handler = Some(handler);
        self
    }
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
    pub fn with_remote_transport(
        mut self,
        remote: Arc<dyn impromptu_swarm::RemoteTransport>,
    ) -> Self {
        self.remote_transport = Some(remote);
        self
    }
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
    pub fn with_plugin_env(
        mut self,
        plugin: impl Into<String>,
        key: impl Into<String>,
        val: impl Into<String>,
    ) -> Self {
        self.plugin_env.entry(plugin.into()).or_default().insert(key.into(), val.into());
        self
    }
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
    pub fn with_plugin_envs<I, K, V>(mut self, plugin: impl Into<String>, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let entry = self.plugin_env.entry(plugin.into()).or_default();
        for (k, v) in vars {
            entry.insert(k.into(), v.into());
        }
        self
    }
    pub fn with_default_config(
        mut self,
        f: impl Fn() -> Result<Option<PathBuf>, String> + Send + Sync + 'static,
    ) -> Self {
        self.default_config = Some(Arc::new(f));
        self
    }
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
    pub fn with_plugin_specs(mut self, specs: Vec<PluginSpec>) -> Self {
        self.extra_plugins.extend(specs);
        self
    }
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
    pub fn with_model_wiring<F>(mut self, hook: F) -> Self
    where
        F: FnOnce(
                &mut Context,
                &[(String, ModelDecl, PluginModel)],
                &Value,
                Option<&str>,
                Option<&Store>,
                bool,
            ) + Send
            + 'static,
    {
        self.model_wiring = Some(Box::new(hook));
        self
    }
    pub fn with_builtin_plugin_roots(
        mut self,
        roots: impl IntoIterator<Item = std::path::PathBuf>,
    ) -> Self {
        self.builtin_plugin_roots.extend(roots);
        self
    }
    #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
    pub fn hook(mut self, f: impl FnOnce(&mut Context) + Send + 'static) -> Self {
        self.plugins.push(Box::new(f));
        self
    }
    pub fn with_plugin_state(mut self, key: impl Into<String>, value: Value) -> Self {
        self.init_plugin_state.insert(key.into(), value);
        self
    }
    fn resolve_cfg_path(&self, cli: &AgentCli) -> Result<Option<PathBuf>, String> {
        match runtime::resolve_config_path(cli.opts.config.as_deref()) {
            Some(p) => Ok(Some(p)),
            None => match &self.default_config {
                Some(f) => f(),
                None => Ok(None),
            },
        }
    }

    /// Runs the configured [`Agent`], preserving exact process exit codes for CLI subcommands
    /// (`doctor`, `map`, `test`) that emit their own output and diagnostics.
    pub async fn run_with_exit_code(mut self) -> Result<std::process::ExitCode, String> {
        if impromptu_core::plugin::maybe_handle_build_info_flag(
            env!("CARGO_PKG_NAME"),
            build_version(),
        ) {
            return Ok(std::process::ExitCode::SUCCESS);
        }
        let cli = self.cli.take().unwrap_or_else(AgentCli::parse);
        if matches!(cli.command, Some(EngineCommand::Doctor(_))) {
            register_oss_builtins();
        }
        if let Some(code) = cli::dispatch_cli_command_exit(&cli, self.ui.as_deref()).await {
            return Ok(std::process::ExitCode::from(code));
        }
        self.cli = Some(cli);
        self.run().await.map(|()| std::process::ExitCode::SUCCESS)
    }

    pub async fn run(mut self) -> Result<(), String> {
        if impromptu_core::plugin::maybe_handle_build_info_flag(
            env!("CARGO_PKG_NAME"),
            build_version(),
        ) {
            return Ok(());
        }
        let cli = self.cli.take().unwrap_or_else(AgentCli::parse);
        let bin = self.bin_name.as_deref().unwrap_or("imp");
        let cmd = cli.command.clone().unwrap_or_default().into_canonical_service();
        let is_serve_subsystem = matches!(
            cmd,
            EngineCommand::State(_) | EngineCommand::Agent(_) | EngineCommand::Mcp(_)
        ) || matches!(cmd, EngineCommand::Ui(ref u) if u.is_static_mode() || u.service);
        if !matches!(
            cmd,
            EngineCommand::Down(_)
                | EngineCommand::Pkg { .. }
                | EngineCommand::Status(_)
                | EngineCommand::Version(_)
                | EngineCommand::Map(_)
                | EngineCommand::Test(_)
        ) && !is_serve_subsystem
        {
            register_oss_builtins();
        }
        if cli.resume.is_some() && cli.opts.fork.is_some() {
            return Err("--resume and --fork are mutually exclusive".into());
        }
        if let Some(res) = cli::dispatch_cli_command(&cli, self.ui.as_deref()).await {
            return res;
        }
        if let EngineCommand::Inspect(ref args) = cmd {
            let ro_cfg = runtime::resolve_config_path(cli.opts.config.as_deref());
            return cli::inspect::run_inspect_command(
                &cli,
                args,
                ro_cfg.as_deref(),
                &self.builtin_plugin_roots,
            )
            .await;
        }
        #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
        let dir = runtime::default_state_dir();
        let cfg_p = self.resolve_cfg_path(&cli)?;
        let cfg = cfg_p.as_deref();
        let has_br = cli.resume.is_some() || cli.opts.fork.is_some();
        let (ui_preset, ui_detached) = (self.ui, self.ui_detached);
        if let EngineCommand::Ui(ref u) = cmd {
            let ui_args = u.to_ui_cli_args()?;
            return widgets::run_subcommand(
                cli.opts.store.as_deref(),
                cfg,
                has_br,
                ui_args,
                cli.opts.output_format,
                ui_preset.as_deref(),
            )
            .await;
        }
        #[cfg(all(
            feature = "pkg-store",
            feature = "pkg-store-http",
            feature = "pkg-postgres-store",
            feature = "pkg-services",
            feature = "pkg-swarm",
            feature = "pkg-agents"
        ))]
        if let Some(provider) = std::env::var(supervise::ENV_SUPERVISOR_LEAD_RUNTIME)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
        {
            let store_path = cli.opts.store.as_deref().ok_or_else(|| {
                format!("{} requires --state <PATH>", supervise::ENV_SUPERVISOR_LEAD_RUNTIME)
            })?;
            return builtins::run_supervised_standing_lead(
                &provider,
                store_path,
                cli.opts.config.as_deref().or(cfg),
                cli.model.as_deref(),
                cli.opts.output_format,
            )
            .await;
        }
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models")))]
        {
            let _ = (bin, ui_preset, ui_detached);
            Err(cli::emit_missing_provider(
                "run",
                "contract:agent_runtime@1",
                "pkg-store, pkg-services, pkg-swarm, pkg-turn, pkg-models",
                cli.opts.output_format,
            ))
        }
        #[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
        {
        let headless_ui = ui_preset.is_none() || ui_detached;
        if headless_ui
            && (cli.opts.ui || widgets::is_ui_enabled(cfg)?)
            && cli
                .opts
                .store
                .as_deref()
                .is_some_and(|p| impromptu_store::is_memory_target(&p.to_string_lossy()))
        {
            return Err(
                "detached --ui requires a SQLite or remote --state target (cannot share an in-memory store across processes)"
                    .into(),
            );
        }
        let schema = cli.opts.output_schema.as_deref().map(parse_output_schema).transpose()?;
        let services = wiring::init_services_for_cli_with_builtins_and_daemon(
            &cli,
            cfg,
            &self.builtin_plugin_roots,
            headless_ui,
        )?;
        let (mut ctx, w, get_input, sess, cmd_timeout) =
            init_agent_context(AgentContextInitOpts {
                cli: &cli,
                cmd: &cmd,
                cfg,
                bin,
                services: &services,
                fallback_principal: self.fallback_principal.as_deref(),
                headless_ui_daemon: headless_ui,
                init_plugin_state: self.init_plugin_state,
                input_handler: self.input_handler,
                event_router: &self.event_router,
                turn_scope: self.turn_scope,
                scope_secret: self.scope_secret,
            })?;
        let headless = is_headless(&cmd, cli.opts.output_format);
        let idle = matches!(cmd, EngineCommand::Run { prompt: None, keep_alive: false, .. });
        let ui_target = widgets::WireUiTarget {
            resolved_store: w.resolved_store_path.as_deref().or(services.store_path.as_deref()),
            store_socket: w.store_socket.as_deref(),
            builtin_plugin_roots: &self.builtin_plugin_roots,
        };
        // Pre-register a shared `Arc<dyn RuntimeExecPlugins>` alongside `PluginReloadHandle`
        // before `wire_ui` so the embedded UI settings endpoint binds `RuntimeExecPlugins` and
        // receives live `config/reload` slots + bootstrap plugin overrides once
        // `wire_plugins_and_models` prepares OOP plugins (keeping `PluginReloadHandle` intact).
        let reload_hook: Option<runtime::exec_plugins::ConfigReloadHook> = {
            #[cfg(feature = "pkg-cos")]
            {
                use impromptu_core::tool::ContextToolExt as _;
                let is_scope_bound = w
                    .store
                    .as_ref()
                    .is_some_and(|s| swarm_store_host::recover_host_swarm_store(s).scope_token().is_some());
                if !runtime::is_child_agent_process(&ctx.trusted()) && !is_scope_bound && !w.stores.is_empty() {
                    let targets: Vec<(impromptu_store::Store, String)> = w
                        .stores
                        .iter()
                        .map(|ws| {
                            let host_st = swarm_store_host::recover_host_swarm_store(&ws.store);
                            let actor = if host_st.hooks().is_some() {
                                impromptu_core::state::STORE_PRINCIPAL.to_string()
                            } else {
                                ws.principal
                                    .clone()
                                    .or_else(|| w.effective_principal.clone())
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or_else(|| host_st.default_caller().principal.clone())
                            };
                            (host_st, actor)
                        })
                        .collect();
                    let fallback_cfg = cfg.map(Path::to_path_buf);
                    Some(Arc::new(move |reload_cfg: Option<&Path>| {
                        let eff = reload_cfg.or(fallback_cfg.as_deref());
                        for (host_st, actor) in &targets {
                            builtins::ensure_cos_store_schemas_if_enabled(host_st, eff)?;
                            let _ = builtins::sync_cos_for_config(host_st, eff, actor)?;
                        }
                        Ok(())
                    }) as runtime::exec_plugins::ConfigReloadHook)
                } else {
                    None
                }
            }
            #[cfg(not(feature = "pkg-cos"))]
            {
                None
            }
        };
        preregister_runtime_exec_reload_with_hook(&mut ctx, bin, reload_hook)?;
        let (has_ui_bg, ui_srv) = widgets::wire_ui(
            ui_preset.as_deref(),
            ui_detached,
            &cli.opts,
            ui_target,
            idle,
            &mut ctx,
        )
        .await?;
        let bootstrap_opts = build_bootstrap_opts(BootstrapBuildOpts {
            cli: &cli,
            cmd: &cmd,
            cfg,
            w: &w,
            dir: &dir,
            sess: &sess,
            bin,
            headless,
            cmd_timeout,
        });
        let (oop_wire, err_relay) = match wire_plugins_and_models(
            &mut ctx,
            PluginModelWireOpts {
                cli: &cli,
                cmd: &cmd,
                cfg,
                services: &services,
                w: &w,
                get_input: &get_input,
                bootstrap_opts,
                headless,
                hooks: PluginSetupHooks {
                    bin,
                    plugin_env: &self.plugin_env,
                    extra_plugins: self.extra_plugins,
                    model_wiring: self.model_wiring,
                    reg_plugins: self.plugins,
                    remote_transport: self.remote_transport,
                },
            },
        )
        .await
        {
            Ok(v) => v,
            Err(e) => {
                if let Some(h) = ui_srv {
                    h.shutdown().await;
                }
                return Err(e);
            }
        };
        let spawn_handle = ctx.extensions.get::<SpawnHandle>();
        if let Some(ref sh) = spawn_handle {
            sh.sync_context(&ctx);
        }
        #[cfg(feature = "pkg-automations")]
        let automation_ctx_guard = builtins::bind_automation_host_context(&ctx);
        let run_hb = wiring::start_run_heartbeat(&cmd, &mut ctx, &w);
        let opts = EngineRunOpts {
            bin_name: bin,
            dir: &dir,
            cfg_path: cfg,
            session: &sess,
            resume: cli.resume.as_deref(),
            fork: cli.opts.fork.as_deref(),
            output_format: cli.opts.output_format,
            output_schema: schema,
            verbose: cli.opts.verbose,
            has_bg: w.watcher_bg || has_ui_bg || oop_wire.has_bg || self.has_bg,
            print_banner: self.print_banner.unwrap_or(true),
        };
        let res = execute_engine_command(cmd, &mut ctx, opts).await;
        if let Some(hb) = run_hb {
            hb.shutdown().await;
        }
        #[cfg(feature = "pkg-automations")]
        drop(automation_ctx_guard);
        if let Some(sh) = spawn_handle {
            sh.clear_base_context();
        }
        if let Some(srv) = ui_srv {
            srv.shutdown().await;
        }
        let res = match res {
            Err(ref err) if impromptu_swarm::checkpoint::is_checkpointed_pause_error(&ctx, err) => {
                Ok(())
            }
            other => {
                other.inspect_err(|err| err_relay.iter().for_each(|r| r.notify_fatal_exit(err)))
            }
        };
        drop(err_relay);
        drop(w);
        drop(ctx);
        drop(oop_wire);
        res
        }
    }
}

#[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
pub async fn execute_engine_command(
    cmd: EngineCommand,
    ctx: &mut Context,
    opts: EngineRunOpts<'_>,
) -> Result<(), String> {
    let cmd = cmd.into_canonical_service();
    match cmd {
        #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm"))]
        EngineCommand::State(s) if !s.service => {
            if let Some(ref st_sub) = s.state.command {
                let engine = EngineOpts {
                    config: opts.cfg_path.map(Path::to_path_buf),
                    output_format: opts.output_format,
                    ..EngineOpts::default()
                };
                return state_migrate::run_state_subcommand(st_sub, &s.state, &engine).await;
            }
            return run_store_server_with_opts(
                s.state.as_cli_opts_with_config(opts.cfg_path, opts.output_format),
            )
            .await;
        }
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm")))]
        EngineCommand::State(_) => {
            return Err(cli::emit_missing_provider(
                "state",
                "contract:store@1",
                "pkg-store, pkg-store-http, pkg-postgres-store, pkg-services, pkg-swarm",
                opts.output_format,
            ));
        }
        #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
        EngineCommand::Agent(a) if !a.service => {
            let engine = EngineOpts {
                config: opts.cfg_path.map(Path::to_path_buf),
                output_format: opts.output_format,
                ..EngineOpts::default()
            };
            if let Some(ref sub) = a.agent.command {
                return cli::agent::run_agent_subcommand(sub, &a.agent, &engine).await;
            }
            return run_agent_cli(a.agent.as_cli_opts(&engine, None)).await;
        }
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn")))]
        EngineCommand::Agent(_) => {
            return Err(cli::emit_missing_provider(
                "agent",
                "contract:agent_runtime@1",
                "pkg-agents, pkg-store, pkg-store-http, pkg-postgres-store, pkg-services, pkg-swarm, pkg-turn",
                opts.output_format,
            ));
        }
        #[cfg(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn"))]
        EngineCommand::Mcp(args) => {
            let engine = EngineOpts {
                config: opts.cfg_path.map(Path::to_path_buf),
                output_format: opts.output_format,
                ..EngineOpts::default()
            };
            return cli::agent::run_agent_mcp(&args, &engine).await;
        }
        #[cfg(not(all(feature = "pkg-store", feature = "pkg-store-http", feature = "pkg-postgres-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-agents", feature = "pkg-turn")))]
        EngineCommand::Mcp(_) => {
            return Err(cli::emit_missing_provider(
                "mcp",
                "contract:agent_runtime@1",
                "pkg-agents, pkg-store, pkg-store-http, pkg-postgres-store, pkg-services, pkg-swarm, pkg-turn",
                opts.output_format,
            ));
        }
        ref c if c.is_service_command() => {
            return Err("ui and --service must be dispatched via Agent::run".into());
        }
        EngineCommand::Pkg { command } => {
            return cli::pkg::run_pkg_command(&command, opts.cfg_path, opts.output_format, &[])
                .await;
        }
        #[cfg(feature = "pkg-automations")]
        EngineCommand::Automation(args) => {
            let engine = EngineOpts {
                config: opts.cfg_path.map(Path::to_path_buf),
                output_format: opts.output_format,
                ..EngineOpts::default()
            };
            return builtins::run_automation_cli_command(&args, &engine).await;
        }
        #[cfg(not(feature = "pkg-automations"))]
        EngineCommand::Automation(_) => {
            return Err(cli::emit_missing_provider(
                "automation",
                "protocol:automations@1",
                "pkg-automations",
                opts.output_format,
            ));
        }
        EngineCommand::Status(args) => {
            return cli::lifecycle::run_unified_status_command(
                &args,
                opts.cfg_path,
                None,
                opts.output_format,
                None,
            )
            .await;
        }
        EngineCommand::Version(args) => {
            return cli::version::run_version_command(
                &args,
                opts.cfg_path,
                opts.output_format,
                false,
            );
        }
        EngineCommand::Doctor(args) => {
            return cli::exit_code_to_result(
                "doctor",
                cli::doctor::run_doctor_command_exit(
                    &args,
                    opts.cfg_path,
                    None,
                    opts.output_format,
                    None,
                )
                .await,
            );
        }
        EngineCommand::Map(args) => {
            return cli::exit_code_to_result(
                "map",
                cli::verify::run_map_command_exit(&args, opts.output_format).await,
            );
        }
        EngineCommand::Test(args) => {
            return cli::exit_code_to_result(
                "test",
                cli::verify::run_test_command_exit(&args, opts.cfg_path, opts.output_format).await,
            );
        }
        _ => {}
    }
    if let EngineCommand::Inspect(args) = cmd {
        let mut synth = AgentCli::parse_from(["imp"]);
        synth.opts.config = opts.cfg_path.map(Path::to_path_buf);
        synth.opts.output_format = opts.output_format;
        synth.opts.verbose = opts.verbose;
        return cli::inspect::run_inspect_command(&synth, &args, opts.cfg_path, &[]).await;
    }
    if !is_headless(&cmd, opts.output_format) {
        opts.print_banner.then(|| println!("[{}] Harness v{}", opts.bin_name, build_version()));
    }
    runner::dispatch_engine_command(cmd, ctx, opts).await
}

/// Pre-registers a late-bound reload/shutdown [`RuntimeExecPlugins`] facade sharing `ctx`'s
/// [`impromptu_core::plugin::PluginReloadHandle`] (`mounted_slots()` remains empty until `W4.1b`
/// mounts OOP slots directly through [`runtime::HostExecPlugins`]).
#[cfg(all(test, feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
pub(crate) fn preregister_runtime_exec_reload(
    ctx: &mut Context,
    bin: &str,
) -> Result<(), String> {
    preregister_runtime_exec_reload_with_hook(ctx, bin, None)
}

#[cfg(all(feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
pub(crate) fn preregister_runtime_exec_reload_with_hook(
    ctx: &mut Context,
    bin: &str,
    on_config_reload: Option<runtime::exec_plugins::ConfigReloadHook>,
) -> Result<(), String> {
    let shared_reload = impromptu_core::plugin::PluginReloadHandle::default();
    let exec_cfg = if bin.trim().is_empty() {
        ExecPluginsConfig::default()
    } else {
        ExecPluginsConfig { agent_id: bin.to_string(), ..ExecPluginsConfig::default() }
    };
    let mut host_exec = runtime::HostExecPlugins::from_mounted(
        Vec::new(),
        exec_cfg,
        Arc::new(DefaultRuntimeBridge),
    )?
    .with_reload_handle(shared_reload.clone());
    if let Some(hook) = on_config_reload {
        host_exec = host_exec.with_on_config_reload(hook);
    }
    let shared_runtime_exec: Arc<dyn RuntimeExecPlugins> = Arc::new(host_exec);
    ctx.extensions.insert(shared_reload);
    ctx.extensions.insert(shared_runtime_exec);
    Ok(())
}

#[cfg(all(test, feature = "pkg-store", feature = "pkg-services", feature = "pkg-swarm", feature = "pkg-turn", feature = "pkg-models"))]
mod tests {
    use super::*;
    use impromptu_core::lock_or_recover;
    use impromptu_core::plugin::inproc::{register_builtin_plugin, BuiltinEntry};
    use impromptu_core::plugin::{
        apply_host_and_config, ConfigReloadParams, ConfigReloadResult, HostContext, PluginBuilder,
        PluginPolicyConfig, PluginReloadHandle,
    };
    use serde_json::json;
    use std::sync::Mutex;

    #[tokio::test]
    async fn preregistered_runtime_exec_plugins_delivers_late_bound_reload_and_preserves_bootstrap() {
        static SEEN: Mutex<Vec<Value>> = Mutex::new(Vec::new());
        lock_or_recover(&SEEN).clear();
        const MANIFEST: &str = r#"
name = "lib_late_reload_probe"
version = "0.1.0"
rpc_version = 1
cmd = ["impromptu-lib-late-reload-probe"]
"#;
        register_builtin_plugin(BuiltinEntry::new(
            "lib_late_reload_probe",
            "impromptu-lib-late-reload-probe",
            Some(MANIFEST),
            |_launch, reader, writer| async move {
                PluginBuilder::new("lib_late_reload_probe")
                    .version("0.1.0")
                    .on_config_reload(|params: ConfigReloadParams| async move {
                        lock_or_recover(&SEEN).push(params.config);
                        Ok(ConfigReloadResult { ok: true, ..Default::default() })
                    })
                    .serve_io(reader, writer)
                    .await
            },
        ));

        let tmp = tempfile::tempdir().unwrap();
        let cfg_path = tmp.path().join("config.toml");
        std::fs::write(&cfg_path, "[lib_late_reload_probe]\ntag = \"v1\"\n").unwrap();

        // 1. Pre-register before UI wiring (also verify empty `bin` falls back cleanly).
        let mut empty_ctx = Context::default();
        preregister_runtime_exec_reload(&mut empty_ctx, "   ").unwrap();
        assert!(empty_ctx.extensions.get::<Arc<dyn RuntimeExecPlugins>>().is_some());

        let mut ctx = Context::default();
        preregister_runtime_exec_reload(&mut ctx, "imp").unwrap();
        let early_exec = Arc::clone(
            &ctx.extensions
                .get::<Arc<dyn RuntimeExecPlugins>>()
                .expect("Arc<dyn RuntimeExecPlugins> pre-registered for wire_ui"),
        );

        // 2. Late-bind OOP/inproc plugin onto the shared PluginReloadHandle (as in wiring/oop.rs).
        let shared_reload = (*ctx
            .extensions
            .get::<PluginReloadHandle>()
            .expect("PluginReloadHandle fallback preserved"))
        .clone();
        let bootstrap = BTreeMap::from([(
            "lib_late_reload_probe".to_string(),
            json!({"cli_pin": "kept"}),
        )]);
        shared_reload.set_bootstrap_configs(bootstrap.clone());

        let policy = PluginPolicyConfig { grant_manifest: true, ..Default::default() };
        let mut specs = vec![runtime::plugin_fs::plugin_spec_from_manifest_toml(
            "lib_late_reload_probe",
            MANIFEST,
            tmp.path().to_path_buf(),
            &policy,
        )
        .unwrap()];
        let host = HostContext { config_path: Some(cfg_path.clone()), ..Default::default() };
        apply_host_and_config(&mut specs, &host, &bootstrap);

        let mut oop = impromptu_turn::plugin::ExecPlugins::from_specs(specs)
            .with_agent_id("imp")
            .with_reload_handle(shared_reload);
        oop.prepare().await.unwrap();
        oop.register(&mut ctx);

        // 3. Reload through the early-captured `Arc<dyn RuntimeExecPlugins>` after editing config.
        std::fs::write(&cfg_path, "[lib_late_reload_probe]\ntag = \"v2\"\n").unwrap();
        let empty_cfgs = BTreeMap::new();
        let empty_groups = BTreeMap::new();
        let results = early_exec
            .reload_from_config(Some(&cfg_path), &empty_cfgs, &empty_groups)
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "lib_late_reload_probe");
        assert!(results[0].1.ok);

        let last = lock_or_recover(&SEEN).last().cloned().expect("config/reload delivered");
        assert_eq!(last.get("tag"), Some(&json!("v2")));
        assert_eq!(last.get("cli_pin"), Some(&json!("kept")));

        // 4. Shutdown through `Arc<dyn RuntimeExecPlugins>` reaps the late-bound slot cleanly.
        early_exec.shutdown_all().await;
        assert_eq!(
            ctx.extensions.get::<PluginReloadHandle>().unwrap().live_plugin_count(),
            0
        );
    }
}
