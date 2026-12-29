//! In-process [`Views`] plugin, [`ViewsStoreSlot`], manifest-synced `view_*` tools (with Gemini/
//! OpenAPI-clean JSON Schemas — zero `"const"` or `"oneOf"`), `views/*` `core::rpc` v1 methods,
//! and `PluginBuilder`-backed `impromptu-views` OOP server (`specs/views.md` §§3.1, 6, 9 M1).

use crate::catalog::PageCatalogContext;
use crate::lifecycle::{ViewsEngine, ViewsError};
use crate::model::*;
use crate::validate::validate_standalone_payload_with_validator;
use impromptu_core::config::resolve_path;
use impromptu_core::pkg::runtime::{lookup_config_value, parse_config_str, ConfigFormat};
use impromptu_core::pkg::UiManifestValidator;
use impromptu_core::plugin::{
    core_contract_methods, Capability, ConfigReloadParams, ConfigReloadResult, GroupConfigEntry,
    HelloParams, PluginBuilder, PluginPeerSlot, ToolCallEnvelope, ToolCallResult, ToolDecl,
    METHOD_CONFIG_RELOAD, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST, PLUGIN_BIN_DIR_ENV,
};
use impromptu_core::rpc::{
    MethodSpec, RpcError, RpcErrorCode, RPC_CANCEL_METHOD, RPC_METHODS_METHOD,
};
use impromptu_core::state::{
    is_direct_store_target_syntax, is_human_principal, is_memory_target, is_noop_target,
    is_remote_backend_origin, is_remote_origin_target, is_remote_store_target, is_store_principal,
    is_valid_store_uid, opt_trimmed, parse_store_uri_scheme, parse_trusted_stores_map,
    redact_store_uri, redact_uri_passwords_in_text, resolve_alias_caller, socket_backend_matches,
    store_targets_match_with, try_resolve_store_profile_backend, turn_store_scope_from_trusted,
    validate_store_identifier, validate_trusted_caller_fields, verify_pinned_store_uid_backend,
    BridgeStoreBackend, Caller, PluginStoreHost, ResolvedTurnChoice, StoreAccessKind,
    StoreAccessMode, StoreBackend, StoreBackendKind, StoreProfile, StoreTarget, TurnRouteRequest,
    DEFAULT_STORE_ALIAS, PERMISSION_DENIED_PREFIX, STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
};
use impromptu_core::tool::{
    classify_turn_store_trust, tool_decl_from_func, ContextToolExt, DoorClass, FuncToolExt,
    OutputTurnExt, TurnStoreTrust, META_TOOL_SCHEMA,
};
use impromptu_core::{
    lock_or_recover, CancellationToken, Context, Event, Func, Input, Output, Plugin, StateFn,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};

pub const VIEWS_CONSUMED_EVENTS: &[&str] = &[];

const STORE_BRIDGE_TIMEOUT: Duration = Duration::from_secs(30);
const BRIDGE_CALLER_PRINCIPAL: &str = "agent:plugin.views";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewsGroupFlags {
    pub views_enabled: bool,
    pub lifecycle_enabled: bool,
}

impl Default for ViewsGroupFlags {
    fn default() -> Self {
        Self {
            views_enabled: true,
            lifecycle_enabled: true,
        }
    }
}

pub fn resolve_group_flags(groups: &BTreeMap<String, GroupConfigEntry>) -> ViewsGroupFlags {
    if groups.is_empty() {
        return ViewsGroupFlags::default();
    }
    let views_enabled = groups.get(GROUP_VIEWS).is_none_or(|g| g.enabled);
    let lifecycle_enabled = groups.get(GROUP_VIEWS_LIFECYCLE).is_none_or(|g| g.enabled);
    ViewsGroupFlags {
        views_enabled,
        lifecycle_enabled,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct HostPathPolicy {
    suppress_ui_dir: bool,
    suppress_store_plugin_paths: bool,
}

impl HostPathPolicy {
    const SUPPRESSED: Self = Self {
        suppress_ui_dir: true,
        suppress_store_plugin_paths: true,
    };

    const fn is_unsuppressed(self) -> bool {
        !self.suppress_ui_dir && !self.suppress_store_plugin_paths
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProfileProbeMode {
    Hosted,
    Bridged { can_probe: bool },
}

#[derive(Clone, Default)]
struct PendingStoreSpec {
    preconfigured: bool,
    opened_read_only: bool,
    recovered_on_open: bool,
    lifecycle_enabled: bool,
    target: Option<StoreTarget>,
    target_is_noop: bool,
    cfg_path: Option<PathBuf>,
    config: ViewsConfig,
    caller: Caller,
    bridge_can_read: bool,
    bridge_can_write: bool,
    bridge_can_tables: bool,
    suppressed_engine: Option<(HostPathPolicy, Arc<ViewsEngine>)>,
}

impl PendingStoreSpec {
    fn same_store_key(&self, other: &Self) -> bool {
        self.target == other.target
            && self.target_is_noop == other.target_is_noop
            && self.cfg_path == other.cfg_path
            && self.config.store_id == other.config.store_id
            && self.config.ui_dir == other.config.ui_dir
    }

    fn profile_probe_mode(&self, bridged: bool) -> ProfileProbeMode {
        if bridged {
            ProfileProbeMode::Bridged {
                can_probe: self.bridge_can_read && self.bridge_can_tables,
            }
        } else {
            ProfileProbeMode::Hosted
        }
    }

    fn can_run_startup_recovery(&self, bridged: bool, read_only: bool) -> bool {
        !read_only && (!bridged || (self.bridge_can_read && self.bridge_can_write))
    }

    fn effective_caller(&self, bridged: bool) -> Caller {
        if bridged {
            Caller::raw(BRIDGE_CALLER_PRINCIPAL)
        } else {
            self.caller.clone()
        }
    }
}

fn non_store_principal(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty() && !is_store_principal(trimmed)).then(|| trimmed.to_string())
}

fn resolve_hello_caller(
    params: &HelloParams,
    env_principal: Option<&str>,
) -> Result<Caller, String> {
    let principal_raw = params
        .host
        .principal
        .as_deref()
        .and_then(non_store_principal)
        .or_else(|| env_principal.and_then(non_store_principal))
        .or_else(|| non_store_principal(&params.agent_id));
    match principal_raw.as_deref() {
        Some(raw) => Caller::from_external(raw),
        None => Caller::agent(PLUGIN_NAME),
    }
}

/// Lazy/preconfigured Store + [`ViewsEngine`] slot shared across in-process tools and OOP RPCs.
#[derive(Clone, Default)]
pub struct ViewsStoreSlot {
    inner: Arc<Mutex<(Option<Arc<ViewsEngine>>, PendingStoreSpec)>>,
    open_lock: Arc<Mutex<()>>,
    store_socket: Option<PathBuf>,
    env: BTreeMap<String, String>,
    ui_validator: Option<Arc<dyn UiManifestValidator>>,
    store_host: Option<Arc<dyn PluginStoreHost>>,
    peer_slot: Option<PluginPeerSlot>,
}

impl ViewsStoreSlot {
    pub fn with_store(store: Arc<dyn StoreBackend>, caller: Caller, config: ViewsConfig) -> Self {
        Self::with_engine(Arc::new(ViewsEngine::new(store)), caller, config)
    }

    pub fn with_engine(engine: Arc<ViewsEngine>, caller: Caller, config: ViewsConfig) -> Self {
        let ui_validator = engine.ui_validator().cloned();
        Self {
            inner: Arc::new(Mutex::new((
                Some(engine),
                PendingStoreSpec {
                    preconfigured: true,
                    lifecycle_enabled: true,
                    config,
                    caller,
                    ..Default::default()
                },
            ))),
            open_lock: Arc::new(Mutex::new(())),
            store_socket: None,
            env: BTreeMap::new(),
            ui_validator,
            store_host: None,
            peer_slot: None,
        }
    }

    pub fn with_env(env: &BTreeMap<String, String>) -> Self {
        let store_socket = env
            .get(STORE_SOCKET_ENV)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        Self {
            inner: Arc::new(Mutex::new((None, PendingStoreSpec::default()))),
            open_lock: Arc::new(Mutex::new(())),
            store_socket,
            env: env.clone(),
            ui_validator: None,
            store_host: None,
            peer_slot: None,
        }
    }

    /// Injects a [`PluginStoreHost`] for in-process Store opening and multi-store `turn_store`
    /// routing. Without an injected host, non-noop targets attach [`BridgeStoreBackend`].
    pub fn with_store_host(mut self, host: Arc<dyn PluginStoreHost>) -> Self {
        self.store_host = Some(host);
        self
    }

    /// Builder-time injection of a [`UiManifestValidator`] for this slot before cloning/mounting.
    pub fn with_ui_validator(mut self, validator: Arc<dyn UiManifestValidator>) -> Self {
        let mut g = lock_or_recover(&self.inner);
        if let Some(ref mut eng) = g.0 {
            let updated = Arc::new((**eng).clone_with_validator(Arc::clone(&validator)));
            *eng = updated;
        }
        g.1.suppressed_engine = None;
        drop(g);
        self.ui_validator = Some(validator);
        self
    }

    pub fn ui_validator(&self) -> Option<&Arc<dyn UiManifestValidator>> {
        self.ui_validator.as_ref()
    }

    fn env_var(&self, key: &str) -> Option<String> {
        self.env
            .get(key)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                std::env::var(key)
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
    }

    fn catalog_context(
        &self,
        cfg_path: Option<PathBuf>,
        ui_dir: Option<PathBuf>,
        policy: HostPathPolicy,
    ) -> PageCatalogContext {
        let split = |key: &str| -> Vec<PathBuf> {
            self.env_var(key)
                .map(|raw| {
                    std::env::split_paths(std::ffi::OsStr::new(&raw))
                        .filter(|p| !p.as_os_str().is_empty())
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut ctx = PageCatalogContext::from_config_and_roots(
            cfg_path,
            split("IMP_BUILTIN_PLUGIN_ROOTS"),
            split("IMP_PLUGIN_ROOTS"),
        );
        ctx.ui_dir = (!policy.suppress_ui_dir).then_some(ui_dir).flatten();
        ctx.suppress_ui_dir = policy.suppress_ui_dir;
        ctx.suppress_store_plugin_paths = policy.suppress_store_plugin_paths;
        ctx.ui_validator = self.ui_validator.clone();
        ctx
    }

    pub fn is_preconfigured(&self) -> bool {
        lock_or_recover(&self.inner).1.preconfigured
    }

    pub fn current_context(&self) -> (ViewsConfig, Option<PathBuf>, Caller) {
        let g = lock_or_recover(&self.inner);
        let ui_dir = g.1.config.effective_ui_dir(g.1.cfg_path.as_deref());
        (g.1.config.clone(), ui_dir, g.1.caller.clone())
    }

    pub fn configure_from_hello(
        &self,
        params: &HelloParams,
        flags: ViewsGroupFlags,
    ) -> Result<(), String> {
        let cfg = if flags.views_enabled || flags.lifecycle_enabled {
            let raw_cfg = params
                .group_configs
                .get(GROUP_VIEWS)
                .map(|g| &g.config)
                .filter(|v| !v.is_null() && !v.as_object().is_some_and(|m| m.is_empty()))
                .unwrap_or(&params.config);
            ViewsConfig::from_value(raw_cfg)?
        } else {
            ViewsConfig::default()
        };
        let env_principal = self.env_var("IMP_PRINCIPAL");
        let caller = resolve_hello_caller(params, env_principal.as_deref())?;
        let raw_target = params
            .host
            .store_target
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.env_var("IMP_STORE_TARGET"))
            .or_else(|| self.env_var("IMP_STORE_PATH"));
        let target_is_noop = raw_target.as_deref().is_some_and(is_noop_target);
        let target = raw_target.as_deref().map(parse_store_target).transpose()?;
        let cfg_path = params
            .host
            .config_path
            .clone()
            .or_else(|| self.env_var("IMP_CONFIG_PATH").map(PathBuf::from));
        let bridge_can_read = params.granted.iter().any(|c| c == Capability::GraphRead.as_str());
        let bridge_can_write = params.granted.iter().any(|c| c == Capability::GraphWrite.as_str());
        let bridge_can_tables = params.granted.iter().any(|c| c == Capability::Tables.as_str());
        let mut g = lock_or_recover(&self.inner);
        g.0 = None;
        g.1.opened_read_only = false;
        g.1.suppressed_engine = None;
        g.1.recovered_on_open = false;
        g.1.lifecycle_enabled = flags.lifecycle_enabled;
        g.1.target = target;
        g.1.target_is_noop = target_is_noop;
        g.1.cfg_path = cfg_path;
        g.1.config = cfg;
        g.1.caller = caller;
        g.1.bridge_can_read = bridge_can_read;
        g.1.bridge_can_write = bridge_can_write;
        g.1.bridge_can_tables = bridge_can_tables;
        Ok(())
    }

    pub fn reload_config(
        &self,
        config: &Value,
        group_cfg: Option<&Value>,
        flags: ViewsGroupFlags,
    ) -> Result<(), String> {
        if !flags.views_enabled && !flags.lifecycle_enabled {
            let mut g = lock_or_recover(&self.inner);
            g.1.lifecycle_enabled = false;
            return Ok(());
        }
        let raw = group_cfg
            .filter(|v| !v.is_null() && !v.as_object().is_some_and(|m| m.is_empty()))
            .unwrap_or(config);
        let next_cfg = ViewsConfig::from_value(raw)?;
        let ro_probe = {
            let g = lock_or_recover(&self.inner);
            (!g.1.preconfigured && g.0.is_some() && g.1.cfg_path.is_some())
                .then(|| (g.1.cfg_path.clone(), g.1.target.clone(), g.1.opened_read_only))
        };
        let ro_changed = ro_probe.is_some_and(|(cfg_path, target, was_ro)| {
            match resolve_host_store_target(None, cfg_path.as_deref(), target.as_ref(), false) {
                Ok(HostStoreTarget::Primary(m) | HostStoreTarget::Open(_, m)) => {
                    m.read_only != was_ro
                }
                Err(_) => true,
            }
        });
        let mut g = lock_or_recover(&self.inner);
        let store_changed = next_cfg.store_id != g.1.config.store_id;
        let ui_dir_changed = next_cfg.ui_dir != g.1.config.ui_dir;
        g.1.config = next_cfg;
        g.1.lifecycle_enabled = flags.lifecycle_enabled;
        if ui_dir_changed {
            g.1.suppressed_engine = None;
        }
        if (store_changed || ui_dir_changed || ro_changed) && !g.1.preconfigured {
            g.0 = None;
            g.1.opened_read_only = false;
            g.1.suppressed_engine = None;
            if store_changed || ro_changed {
                g.1.recovered_on_open = false;
            }
        }
        Ok(())
    }

    fn socket_override(&self) -> Option<PathBuf> {
        self.store_socket
            .clone()
            .or_else(|| self.env_var(STORE_SOCKET_ENV).map(PathBuf::from))
    }

    fn scoped_primary_engine(
        &self,
        primary: &Arc<ViewsEngine>,
        spec: &PendingStoreSpec,
        policy: HostPathPolicy,
    ) -> Arc<ViewsEngine> {
        if policy.is_unsuppressed() {
            return Arc::clone(primary);
        }
        let same_backend = |a: &Arc<dyn StoreBackend>, b: &Arc<dyn StoreBackend>| {
            std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b))
        };
        {
            let g = lock_or_recover(&self.inner);
            if let Some((cached_pol, ref cached)) = g.1.suppressed_engine {
                if cached_pol == policy && same_backend(cached.store(), primary.store()) {
                    return Arc::clone(cached);
                }
            }
        }
        let cat_ctx = if spec.preconfigured {
            PageCatalogContext {
                suppress_ui_dir: policy.suppress_ui_dir,
                suppress_store_plugin_paths: policy.suppress_store_plugin_paths,
                ui_validator: self.ui_validator.clone(),
                ..Default::default()
            }
        } else {
            self.catalog_context(spec.cfg_path.clone(), spec.config.ui_dir.clone(), policy)
        };
        let built = Arc::new(
            ViewsEngine::with_catalog_context_and_validator(
                Arc::clone(primary.store()),
                cat_ctx,
                self.ui_validator.clone(),
            )
            .with_store_mutable_view_tags(primary.store_mutable_view_tags()),
        );
        let mut g = lock_or_recover(&self.inner);
        if let Some((cached_pol, ref cached)) = g.1.suppressed_engine {
            if cached_pol == policy && same_backend(cached.store(), primary.store()) {
                return Arc::clone(cached);
            }
        }
        if g.0
            .as_ref()
            .is_some_and(|cached_primary| same_backend(cached_primary.store(), primary.store()))
        {
            g.1.suppressed_engine = Some((policy, Arc::clone(&built)));
        }
        built
    }

    fn maybe_run_startup_recovery(&self, eng: &ViewsEngine, caller: &Caller, suppress_ui_dir: bool) {
        let maybe_ctx = {
            let mut g = lock_or_recover(&self.inner);
            if g.1.recovered_on_open || !g.1.lifecycle_enabled {
                None
            } else {
                g.1.recovered_on_open = true;
                Some(scoped_config_and_ui_dir(&g.1, suppress_ui_dir))
            }
        };
        if let Some((cfg, ui_dir)) = maybe_ctx {
            if eng
                .recover(caller, &cfg, ui_dir.as_deref(), &ViewRecoverReq::default())
                .is_err()
            {
                lock_or_recover(&self.inner).1.recovered_on_open = false;
            }
        }
    }

    pub fn try_get_or_open(&self) -> Result<Option<Arc<ViewsEngine>>, String> {
        let spec = {
            let g = lock_or_recover(&self.inner);
            if g.0.is_none() && g.1.target.is_none() {
                return Ok(None);
            }
            g.1.clone()
        };
        let host = self.store_host.as_deref();
        if !spec.preconfigured && host.is_none() && spec.target_is_noop {
            return Ok(None);
        }
        let meta = match resolve_host_store_target(
            None,
            spec.cfg_path.as_deref(),
            spec.target.as_ref(),
            spec.preconfigured,
        )? {
            HostStoreTarget::Primary(m) | HostStoreTarget::Open(_, m) => m,
        };
        let alias = meta.alias.as_deref().unwrap_or(DEFAULT_STORE_ALIAS);
        let Some((base, bridged)) = self.try_get_or_open_inner(
            StoreAccessKind::Read,
            meta.read_only,
            meta.read_only,
            alias,
            host,
        )?
        else {
            return Ok(None);
        };
        verify_pinned_uids(&meta.pinned_uids, base.store().as_ref())?;
        let raw_target = spec.target.as_ref().map(store_target_to_string);
        let policy = host_path_policy(
            base.store().as_ref(),
            raw_target.as_deref(),
            meta.configured_profile,
            None,
            meta.is_primary,
            spec.profile_probe_mode(bridged),
        );
        let eng = self.scoped_primary_engine(&base, &spec, policy);
        if spec.can_run_startup_recovery(bridged, meta.read_only) {
            let caller = spec.effective_caller(bridged);
            self.maybe_run_startup_recovery(&eng, &caller, policy.suppress_ui_dir);
        }
        Ok(Some(eng))
    }

    fn try_get_or_open_inner(
        &self,
        access: StoreAccessKind,
        open_ro: bool,
        cache_ro: bool,
        alias: &str,
        host: Option<&dyn PluginStoreHost>,
    ) -> Result<Option<(Arc<ViewsEngine>, bool)>, String> {
        let reusable = |g: &(Option<Arc<ViewsEngine>>, PendingStoreSpec)| {
            g.0.as_ref()
                .filter(|_| {
                    g.1.preconfigured
                        || (open_ro && g.1.opened_read_only)
                        || (!cache_ro && !g.1.opened_read_only)
                })
                .map(Arc::clone)
        };
        let bridged = host.is_none();
        let can_reuse_slot = self.store_host.is_some() == host.is_some();
        {
            let g = lock_or_recover(&self.inner);
            if g.1.preconfigured {
                return Ok(g.0.as_ref().map(|e| (Arc::clone(e), false)));
            }
            if g.1.target.is_none() || (bridged && g.1.target_is_noop) {
                return Ok(None);
            }
            if bridged {
                check_bridge_capability(&g.1, access)?;
            }
            if can_reuse_slot {
                if let Some(cloned) = reusable(&g) {
                    return Ok(Some((cloned, bridged)));
                }
            }
        }
        let _open_guard = lock_or_recover(&self.open_lock);
        let spec = {
            let g = lock_or_recover(&self.inner);
            if g.1.preconfigured {
                return Ok(g.0.as_ref().map(|e| (Arc::clone(e), false)));
            }
            if g.1.target.is_none() || (bridged && g.1.target_is_noop) {
                return Ok(None);
            }
            if bridged {
                check_bridge_capability(&g.1, access)?;
            }
            if can_reuse_slot {
                if let Some(cloned) = reusable(&g) {
                    return Ok(Some((cloned, bridged)));
                }
            }
            g.1.clone()
        };
        let Some(ref target) = spec.target else {
            return Ok(None);
        };
        let (store, opened_ro) = if let Some(host) = host {
            let socket_override = self.socket_override();
            let sock_backend = self.env_var(STORE_SOCKET_BACKEND_ENV);
            let backend = open_host_store(
                host,
                HostOpenSpec {
                    target,
                    alias,
                    read_only: open_ro,
                    spec: &spec,
                    socket_override: socket_override.as_deref(),
                    env_socket_backend: sock_backend.as_deref(),
                    label: "views store open",
                },
            )?;
            (backend, open_ro)
        } else {
            let peer_slot = self
                .peer_slot
                .clone()
                .ok_or_else(|| "views Store bridge peer unavailable".to_string())?;
            let handle = tokio::runtime::Handle::try_current()
                .map_err(|e| format!("views Store bridge runtime unavailable: {e}"))?;
            (build_bridge_store_backend(peer_slot, handle), cache_ro)
        };
        let eng = Arc::new(ViewsEngine::with_catalog_context(
            store,
            self.catalog_context(
                spec.cfg_path.clone(),
                spec.config.ui_dir.clone(),
                HostPathPolicy::default(),
            ),
        ));
        // Never cache a transient turn-scoped read-only open or a per-turn `ctx`-injected host
        // open on a hostless slot across turns.
        if (open_ro && !cache_ro) || !can_reuse_slot {
            return Ok(Some((eng, bridged)));
        }
        let mut g = lock_or_recover(&self.inner);
        if g.1.same_store_key(&spec) {
            if let Some(existing) = reusable(&g) {
                return Ok(Some((existing, bridged)));
            }
            g.0 = Some(Arc::clone(&eng));
            g.1.opened_read_only = opened_ro;
            g.1.suppressed_engine = None;
        }
        Ok(Some((eng, bridged)))
    }

    fn require_primary(
        &self,
        access: StoreAccessKind,
        open_ro: bool,
        cache_ro: bool,
        alias: &str,
        host: Option<&dyn PluginStoreHost>,
    ) -> Result<(Arc<ViewsEngine>, bool), String> {
        self.try_get_or_open_inner(access, open_ro, cache_ro, alias, host)?
            .ok_or_else(|| {
                "views plugin requires a Store target (IMP_STORE_TARGET / host.store_target)".into()
            })
    }

    fn finish_primary_host_rpc(
        &self,
        spec: &PendingStoreSpec,
        meta: &HostStoreMeta,
        access: StoreAccessKind,
        host: Option<&dyn PluginStoreHost>,
    ) -> Result<(Arc<ViewsEngine>, ViewsConfig, Option<PathBuf>, Caller), String> {
        let alias = meta.alias.as_deref().unwrap_or(DEFAULT_STORE_ALIAS);
        if access == StoreAccessKind::Write && meta.read_only {
            return Err(ro_deny_msg(alias));
        }
        let (base, bridged) =
            self.require_primary(access, meta.read_only, meta.read_only, alias, host)?;
        verify_pinned_uids(&meta.pinned_uids, base.store().as_ref())?;
        let raw_target = spec.target.as_ref().map(store_target_to_string);
        let policy = host_path_policy(
            base.store().as_ref(),
            raw_target.as_deref(),
            meta.configured_profile,
            None,
            meta.is_primary,
            spec.profile_probe_mode(bridged),
        );
        let eng = self.scoped_primary_engine(&base, spec, policy);
        let caller = spec.effective_caller(bridged);
        if spec.can_run_startup_recovery(bridged, meta.read_only) {
            self.maybe_run_startup_recovery(&eng, &caller, policy.suppress_ui_dir);
        }
        let (cfg, ui_dir) = scoped_config_and_ui_dir(spec, policy.suppress_ui_dir);
        Ok((eng, cfg, ui_dir, caller))
    }

    pub fn engine_for_store(&self, requested_store: Option<&str>) -> Result<Arc<ViewsEngine>, String> {
        self.engine_for_host_rpc(requested_store, StoreAccessKind::Write)
            .map(|(eng, _, _, _)| eng)
    }

    fn engine_for_host_rpc(
        &self,
        requested_store: Option<&str>,
        access: StoreAccessKind,
    ) -> Result<(Arc<ViewsEngine>, ViewsConfig, Option<PathBuf>, Caller), String> {
        self.engine_for_host_rpc_with_host(requested_store, access, self.store_host.as_deref())
    }

    fn engine_for_host_rpc_with_host(
        &self,
        requested_store: Option<&str>,
        access: StoreAccessKind,
        host: Option<&dyn PluginStoreHost>,
    ) -> Result<(Arc<ViewsEngine>, ViewsConfig, Option<PathBuf>, Caller), String> {
        let spec = lock_or_recover(&self.inner).1.clone();
        let explicit = requested_store.map(str::trim).filter(|s| !s.is_empty());
        let effective = explicit
            .or_else(|| spec.config.store_id.as_deref().map(str::trim).filter(|s| !s.is_empty()));
        if host.is_none() {
            if let Some(raw) = effective {
                if !(explicit.is_none() && spec.preconfigured && spec.cfg_path.is_none())
                    && is_direct_store_target_syntax(raw)
                {
                    return Err(host_required_store_err(raw));
                }
            }
            if !spec.preconfigured && spec.target_is_noop && effective.is_none() {
                return Err(
                    "views plugin requires a Store target (IMP_STORE_TARGET / host.store_target)"
                        .into(),
                );
            }
        }
        let resolved = if explicit.is_none() && spec.preconfigured && spec.cfg_path.is_none() {
            HostStoreTarget::Primary(HostStoreMeta::unconfigured_primary(None))
        } else {
            resolve_host_store_target(
                effective,
                spec.cfg_path.as_deref(),
                spec.target.as_ref(),
                spec.preconfigured,
            )
            .map_err(|err| {
                if host.is_none() && err.starts_with("unknown store alias ") {
                    host_required_store_err(effective.unwrap_or(DEFAULT_STORE_ALIAS))
                } else {
                    err
                }
            })?
        };
        match resolved {
            HostStoreTarget::Primary(meta) => {
                self.finish_primary_host_rpc(&spec, &meta, access, host)
            }
            HostStoreTarget::Open(target, meta) => {
                let raw = effective.unwrap_or(DEFAULT_STORE_ALIAS);
                let Some(host) = host else {
                    if meta.is_primary
                        && !is_direct_store_target_syntax(raw)
                        && spec.target.as_ref().is_some_and(|pt| store_targets_match(pt, &target))
                    {
                        return self.finish_primary_host_rpc(&spec, &meta, access, None);
                    }
                    return Err(host_required_store_err(raw));
                };
                let alias_label = meta.alias.as_deref().unwrap_or(raw);
                if access == StoreAccessKind::Write && meta.read_only {
                    return Err(ro_deny_msg(alias_label));
                }
                let socket_override = self.socket_override();
                let sock_backend = self.env_var(STORE_SOCKET_BACKEND_ENV);
                let safe_alias = redact_store_uri(alias_label);
                let label = format!("views store open '{}'", redact_store_uri(raw));
                let store = open_host_store(
                    host,
                    HostOpenSpec {
                        target: &target,
                        alias: &safe_alias,
                        read_only: meta.read_only,
                        spec: &spec,
                        socket_override: socket_override.as_deref(),
                        env_socket_backend: sock_backend.as_deref(),
                        label: &label,
                    },
                )?;
                verify_pinned_uids(&meta.pinned_uids, store.as_ref())?;
                let raw_target = store_target_to_string(&target);
                let policy = host_path_policy(
                    store.as_ref(),
                    Some(&raw_target),
                    meta.configured_profile,
                    None,
                    meta.is_primary,
                    ProfileProbeMode::Hosted,
                );
                let (cfg, ui_dir) = scoped_config_and_ui_dir(&spec, policy.suppress_ui_dir);
                let cat_ctx =
                    self.catalog_context(spec.cfg_path.clone(), cfg.ui_dir.clone(), policy);
                let eng = Arc::new(ViewsEngine::with_catalog_context(store, cat_ctx));
                Ok((eng, cfg, ui_dir, spec.caller))
            }
        }
    }

    /// Resolves `(ViewsEngine, ViewsConfig, ui_dir, Caller)` for a tool call under
    /// `TurnStoreScope` and per-alias `trusted["stores"]` / `PluginStoreHost` bindings without
    /// mutating caller `args`. Non-primary and shared-primary stores suppress the primary `ui_dir`
    /// disk mirror (unless host `shared_execution` is allowed on a shared primary) and untrusted
    /// `plugins` table host paths.
    pub fn engine_for_turn(
        &self,
        requested_store: Option<&str>,
        inp: Option<&Input>,
        access: StoreAccessKind,
    ) -> Result<(Arc<ViewsEngine>, ViewsConfig, Option<PathBuf>, Caller), String> {
        let spec = lock_or_recover(&self.inner).1.clone();
        let ctx = inp.and_then(|i| i.ctx.as_deref());
        let trusted_arc = ctx.map(|c| c.trusted());
        let trusted = trusted_arc.as_deref();
        let ctx_host = if self.store_host.is_none() {
            ctx.and_then(|c| c.extensions.get::<Arc<dyn PluginStoreHost>>())
        } else {
            None
        };
        let host = self.store_host.as_deref().or_else(|| ctx_host.as_deref().map(Arc::as_ref));
        let Some(host) = host else {
            let scope = trusted.map(turn_store_scope_from_trusted).transpose()?.flatten();
            let stores_map = parse_trusted_stores_map(trusted, false)?;
            if scope.is_some() || stores_map.is_some() {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}turn-scoped store routing requires a host-injected PluginStoreHost"
                ));
            }
            if let Some(raw) = requested_store.map(str::trim).filter(|s| !s.is_empty()) {
                if is_direct_store_target_syntax(raw) {
                    return Err(host_required_store_err(raw));
                }
            }
            if spec.preconfigured {
                let caller =
                    resolve_alias_caller(trusted, DEFAULT_STORE_ALIAS, true, &spec.caller, None)?;
                let (eng, cfg, ui_dir, _) =
                    self.engine_for_host_rpc_with_host(requested_store, access, None)?;
                return Ok((eng, cfg, ui_dir, caller));
            }
            if let Some(t) = trusted {
                validate_trusted_caller_fields(t, None)?;
                check_bridged_delegated_caller(t)?;
            }
            return self.engine_for_host_rpc_with_host(requested_store, access, None);
        };
        if let Some(raw) = requested_store.map(str::trim).filter(|s| !s.is_empty()) {
            if ctx.is_none_or(|c| !host.has_scoped_router(c))
                && trusted.map(turn_store_scope_from_trusted).transpose()?.flatten().is_none()
                && parse_trusted_stores_map(trusted, false)?.is_none()
            {
                if let Some(caller) =
                    host_ui_direct_caller(raw, inp, trusted, spec.target.as_ref())?
                {
                    let (eng, cfg, ui_dir, _) =
                        self.engine_for_host_rpc_with_host(Some(raw), access, Some(host))?;
                    return Ok((eng, cfg, ui_dir, caller));
                }
            }
        }
        let primary_socket = self.socket_override();
        let opts = TurnRouteRequest {
            label: PLUGIN_NAME,
            cfg_path: spec.cfg_path.as_deref(),
            primary_target: spec.target.as_ref(),
            primary_socket: primary_socket.as_deref(),
            cfg_store_id: spec.config.store_id.as_deref(),
            preconfigured: spec.preconfigured,
            fallback_caller: &spec.caller,
        };
        match host.resolve_turn_store(requested_store, inp, access, &opts)? {
            ResolvedTurnChoice::Primary { alias, caller, pinned_uid, write_deny, .. } => {
                let open_ro = write_deny.is_some();
                let (base, _) = self.require_primary(access, open_ro, false, &alias, Some(host))?;
                if let Some(uid) = pinned_uid.as_deref() {
                    verify_pinned_store_uid_backend(&alias, base.store().as_ref(), uid)
                        .map_err(|e| redact_uri_passwords_in_text(&e))?;
                }
                let raw_target = spec
                    .target
                    .as_ref()
                    .map(store_target_to_string)
                    .or_else(|| trusted_primary_target(trusted));
                let policy = turn_primary_host_path_policy(
                    base.store().as_ref(),
                    raw_target.as_deref(),
                    &spec,
                    host,
                    trusted,
                    requested_store,
                );
                let eng = self.scoped_primary_engine(&base, &spec, policy);
                if write_deny.is_none() {
                    self.maybe_run_startup_recovery(&eng, &spec.caller, policy.suppress_ui_dir);
                }
                let (cfg, ui_dir) = scoped_config_and_ui_dir(&spec, policy.suppress_ui_dir);
                Ok((eng, cfg, ui_dir, caller))
            }
            ResolvedTurnChoice::HostDirect { raw, caller } => {
                let (eng, cfg, ui_dir, _) =
                    self.engine_for_host_rpc_with_host(Some(&raw), access, Some(host))?;
                Ok((eng, cfg, ui_dir, caller))
            }
            ResolvedTurnChoice::Opened { backend, caller, is_primary, .. } => {
                let policy = if is_primary {
                    let raw_target = trusted_primary_target(trusted)
                        .or_else(|| backend.path().map(|p| p.to_string_lossy().into_owned()))
                        .or_else(|| spec.target.as_ref().map(store_target_to_string));
                    turn_primary_host_path_policy(
                        backend.as_ref(),
                        raw_target.as_deref(),
                        &spec,
                        host,
                        trusted,
                        requested_store,
                    )
                } else {
                    HostPathPolicy::SUPPRESSED
                };
                let (cfg, mirror_ui_dir) =
                    scoped_config_and_ui_dir(&spec, policy.suppress_ui_dir);
                let cat_ctx =
                    self.catalog_context(spec.cfg_path.clone(), cfg.ui_dir.clone(), policy);
                let eng = Arc::new(ViewsEngine::with_catalog_context(backend, cat_ctx));
                Ok((eng, cfg, mirror_ui_dir, caller))
            }
        }
    }
}

/// Classifies a `view_*` tool name as read or write, defaulting unknown or mutating tools to
/// [`StoreAccessKind::Write`].
pub fn view_tool_access_kind(name: &str) -> StoreAccessKind {
    match name {
        TOOL_VIEW_CLASS_LIST
        | TOOL_VIEW_CLASS_GET
        | TOOL_VIEW_CLASS_DELETE_PLAN
        | TOOL_VIEW_INSTANCE_LIST
        | TOOL_VIEW_RECORD_LIST
        | TOOL_VIEW_ANNOTATION_LIST
        | TOOL_VIEW_SAVED_FILTER_LIST
        | TOOL_VIEW_ROLLUP_LIST
        | TOOL_VIEW_TRIGGER_LIST => StoreAccessKind::from_door(DoorClass::Read),
        _ => StoreAccessKind::Write,
    }
}

fn scoped_config_and_ui_dir(
    spec: &PendingStoreSpec,
    suppress_ui_dir: bool,
) -> (ViewsConfig, Option<PathBuf>) {
    let mut cfg = spec.config.clone();
    if suppress_ui_dir {
        cfg.mirror_user_specs = false;
        cfg.ui_dir = None;
        return (cfg, None);
    }
    let ui_dir = cfg.effective_ui_dir(spec.cfg_path.as_deref());
    (cfg, ui_dir)
}

fn store_target_to_string(target: &StoreTarget) -> String {
    match target {
        StoreTarget::Sqlite(p) => p.to_string_lossy().into_owned(),
        StoreTarget::Memory => "memory".into(),
        StoreTarget::Uri(u) => u.clone(),
    }
}

fn ro_deny_msg(label: &str) -> String {
    format!(
        "{PERMISSION_DENIED_PREFIX}store '{}' is mounted read-only (mode=ro)",
        redact_uri_passwords_in_text(label)
    )
}

fn host_store_err_to_rpc(err: String) -> RpcError {
    let code = if err.starts_with(PERMISSION_DENIED_PREFIX) {
        RpcErrorCode::Forbidden
    } else {
        RpcErrorCode::InvalidParams
    };
    RpcError::new(code, err)
}

fn host_required_store_err(raw: &str) -> String {
    format!(
        "{PERMISSION_DENIED_PREFIX}explicit store '{}' requires a host-injected PluginStoreHost",
        redact_uri_passwords_in_text(raw)
    )
}

fn check_bridge_capability(spec: &PendingStoreSpec, access: StoreAccessKind) -> Result<(), String> {
    match access {
        StoreAccessKind::Read if !spec.bridge_can_read => Err(format!(
            "{PERMISSION_DENIED_PREFIX}views Store bridge requires capability '{}'",
            Capability::GraphRead.as_str()
        )),
        StoreAccessKind::Write if !spec.bridge_can_write => Err(format!(
            "{PERMISSION_DENIED_PREFIX}views Store bridge requires capability '{}'",
            Capability::GraphWrite.as_str()
        )),
        _ => Ok(()),
    }
}

fn check_bridged_delegated_caller(trusted: &BTreeMap<String, Value>) -> Result<(), String> {
    match trusted.get("caller") {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(s)) => {
            let Some(raw) = opt_trimmed(Some(s)) else {
                return Ok(());
            };
            let caller = Caller::from_external(&raw).map_err(|e| {
                format!("{PERMISSION_DENIED_PREFIX}{}", redact_uri_passwords_in_text(&e))
            })?;
            if caller.principal != BRIDGE_CALLER_PRINCIPAL {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}delegated caller '{}' requires a host-injected PluginStoreHost",
                    redact_uri_passwords_in_text(&caller.principal)
                ));
            }
            Ok(())
        }
        Some(_) => Err(format!(
            "{PERMISSION_DENIED_PREFIX}trusted field 'caller' must be a string"
        )),
    }
}

fn build_bridge_store_backend(
    slot: PluginPeerSlot,
    handle: tokio::runtime::Handle,
) -> Arc<dyn StoreBackend> {
    Arc::new(BridgeStoreBackend::new(Arc::new(move |method: &str, params: Value| {
        let slot = slot.clone();
        let method = method.to_string();
        let cancel = slot.stop.clone();
        handle.block_on(async move {
            let peer = tokio::time::timeout(STORE_BRIDGE_TIMEOUT, slot.wait())
                .await
                .map_err(|_| {
                    RpcError::new(
                        RpcErrorCode::InternalError,
                        "timed out waiting for Store bridge peer",
                    )
                })?
                .ok_or_else(|| {
                    RpcError::new(RpcErrorCode::InternalError, "Store bridge peer unavailable")
                })?
                .clone();
            peer.call(&method, params, Some(STORE_BRIDGE_TIMEOUT), Some(cancel))
                .await
                .map_err(|mut err| {
                    // Preserve `Forbidden` across `BridgeStoreBackend::read` (string-only) and
                    // `rpc_error_to_commit` (which checks `data.kind == "permission_denied"`).
                    if err.code == RpcErrorCode::Forbidden.code() {
                        if !err.message.starts_with(PERMISSION_DENIED_PREFIX) {
                            err.message = format!("{PERMISSION_DENIED_PREFIX}{}", err.message);
                        }
                        if err.data.is_none() {
                            err.data = Some(json!({ "kind": "permission_denied" }));
                        }
                    }
                    err
                })
        })
    })))
}

fn expand_local_store_path(raw: &str) -> PathBuf {
    if is_noop_target(raw) || is_memory_target(raw) {
        PathBuf::from(raw)
    } else {
        resolve_path(raw).unwrap_or_else(|| PathBuf::from(raw))
    }
}

fn parse_store_target(raw: &str) -> Result<StoreTarget, String> {
    StoreTarget::parse_with(raw, expand_local_store_path)
        .map_err(|e| redact_uri_passwords_in_text(&e))
}

fn store_targets_match(a: &StoreTarget, b: &StoreTarget) -> bool {
    store_targets_match_with(a, b, |p| std::fs::canonicalize(p).ok())
}

fn verify_pinned_uids(
    pinned_uids: &[(String, String)],
    store: &dyn StoreBackend,
) -> Result<(), String> {
    for (alias, uid) in pinned_uids {
        verify_pinned_store_uid_backend(alias, store, uid)
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
    }
    Ok(())
}

struct HostOpenSpec<'a> {
    target: &'a StoreTarget,
    alias: &'a str,
    read_only: bool,
    spec: &'a PendingStoreSpec,
    socket_override: Option<&'a Path>,
    env_socket_backend: Option<&'a str>,
    label: &'a str,
}

fn open_host_store(
    host: &dyn PluginStoreHost,
    req: HostOpenSpec<'_>,
) -> Result<Arc<dyn StoreBackend>, String> {
    let fmt_err = |e: String| format!("{}: {}", req.label, redact_uri_passwords_in_text(&e));
    if req.read_only {
        let env_sock = std::env::var(STORE_SOCKET_ENV)
            .ok()
            .and_then(|v| opt_trimmed(Some(&v)))
            .map(PathBuf::from);
        let filter_sqlite_sock = match req.target {
            StoreTarget::Memory => true,
            StoreTarget::Sqlite(p) => {
                let raw = p.to_string_lossy();
                !is_noop_target(&raw) && !is_memory_target(&raw)
            }
            StoreTarget::Uri(_) => false,
        };
        let ro_socket = if filter_sqlite_sock {
            req.socket_override
                .map(Path::to_path_buf)
                .or_else(|| env_sock.clone())
                .filter(|s| {
                    env_sock.as_deref() != Some(s.as_path())
                        || socket_backend_matches(&StoreBackendKind::Sqlite, req.env_socket_backend)
                })
        } else {
            req.socket_override.map(Path::to_path_buf)
        };
        let opts = TurnRouteRequest {
            label: PLUGIN_NAME,
            cfg_path: req.spec.cfg_path.as_deref(),
            primary_target: req.spec.target.as_ref().or(Some(req.target)),
            primary_socket: ro_socket.as_deref(),
            cfg_store_id: req.spec.config.store_id.as_deref(),
            preconfigured: req.spec.preconfigured,
            fallback_caller: &req.spec.caller,
        };
        return host
            .open_primary_read_only(req.alias, req.target, &opts)
            .map_err(fmt_err);
    }
    host.open_from_config_with_socket(req.target, req.spec.cfg_path.as_deref(), req.socket_override)
        .map_err(fmt_err)
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct ParsedStoreSection {
    path: Option<String>,
    backend: Option<String>,
    profile: Option<StoreProfile>,
    attachments: Vec<ParsedStoreAttachment>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct ParsedStoreAttachment {
    alias: String,
    path: Option<String>,
    mode: StoreAccessMode,
    primary: bool,
    profile: Option<StoreProfile>,
    store_uid: Option<String>,
}

impl ParsedStoreSection {
    fn resolve_backend(&self) -> Result<StoreBackendKind, String> {
        if let Some(raw) = opt_trimmed(self.backend.as_deref()) {
            return StoreBackendKind::parse(&raw);
        }
        if let Some(p) = opt_trimmed(self.path.as_deref()) {
            if is_memory_target(&p) {
                return Ok(StoreBackendKind::Memory);
            }
            if let Some((scheme, _)) = parse_store_uri_scheme(&p) {
                return StoreBackendKind::parse(scheme);
            }
        }
        Ok(StoreBackendKind::Sqlite)
    }

    fn default_target(&self, kind: &StoreBackendKind) -> Result<Option<String>, String> {
        match kind {
            StoreBackendKind::Memory => Ok(Some("memory".into())),
            StoreBackendKind::Sqlite => {
                let raw_p = opt_trimmed(self.path.as_deref());
                if let Some(p) = raw_p.as_deref().filter(|p| is_remote_store_target(p)) {
                    return Err(format!(
                        "[store] backend = 'sqlite' conflicts with remote store URI '{}'",
                        redact_store_uri(p)
                    ));
                }
                Ok(raw_p
                    .and_then(|p| resolve_path(&p))
                    .map(|p| p.to_string_lossy().into_owned()))
            }
            StoreBackendKind::Plugin(name) => {
                let raw_p = opt_trimmed(self.path.as_deref());
                if raw_p.as_deref().is_some_and(is_memory_target) {
                    return Err(format!(
                        "[store] backend = '{name}' conflicts with memory target in [store].path"
                    ));
                }
                Ok(raw_p.filter(|p| parse_store_uri_scheme(p).is_some()))
            }
        }
    }

    fn as_default_attachment(&self, primary: bool, path: Option<String>) -> ParsedStoreAttachment {
        ParsedStoreAttachment {
            alias: DEFAULT_STORE_ALIAS.to_string(),
            path,
            mode: StoreAccessMode::Rw,
            primary,
            profile: self.profile,
            store_uid: None,
        }
    }
}

fn parse_stores_value(raw: &Value) -> Result<Vec<ParsedStoreAttachment>, String> {
    match raw {
        Value::Null => Ok(Vec::new()),
        Value::Array(arr) => arr
            .iter()
            .map(|v| {
                let mut att: ParsedStoreAttachment = serde_json::from_value(v.clone())
                    .map_err(|e| format!("invalid [[stores]] entry: {e}"))?;
                att.alias = validate_store_identifier("store alias", &att.alias)?;
                Ok(att)
            })
            .collect(),
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| {
                let alias = validate_store_identifier("store alias", k)?;
                let mut att: ParsedStoreAttachment = serde_json::from_value(v.clone())
                    .map_err(|e| format!("invalid [stores.{alias}] entry: {e}"))?;
                let inner = att.alias.trim();
                if !inner.is_empty() && inner != alias {
                    return Err(format!(
                        "[stores.{alias}] alias '{inner}' does not match section key '{alias}'"
                    ));
                }
                att.alias = alias;
                Ok(att)
            })
            .collect(),
        _ => Err(
            "[stores] must be an array of tables (`[[stores]]`) or table map (`[stores.<alias>]`)"
                .into(),
        ),
    }
}

fn load_parsed_store_section(path: &Path) -> Result<ParsedStoreSection, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| redact_uri_passwords_in_text(&format!("failed to read {}: {e}", path.display())))?;
    let fmt = ConfigFormat::from_path(path);
    let root = parse_config_str(Some(fmt.as_str()), &raw)
        .map_err(|e| redact_uri_passwords_in_text(&format!("{}: {e}", path.display())))?;
    let mut cfg: ParsedStoreSection = match lookup_config_value(&root, "store") {
        None | Some(Value::Null) => ParsedStoreSection::default(),
        Some(v) => {
            if v.as_object().is_some_and(|m| m.contains_key("plugins")) {
                return Err(
                    "legacy [store.plugins] section is no longer supported; move entries under [plugins]"
                        .into(),
                );
            }
            serde_json::from_value(v.clone()).map_err(|e| {
                redact_uri_passwords_in_text(&format!(
                    "invalid [store] in {}: {e}",
                    path.display()
                ))
            })?
        }
    };
    if let Some(raw_stores) = lookup_config_value(&root, "stores") {
        let extra =
            parse_stores_value(raw_stores).map_err(|e| redact_uri_passwords_in_text(&e))?;
        cfg.attachments.extend(extra);
    }
    Ok(cfg)
}

/// Parses effective `[store]` / `[store].attachments` / `[[stores]]` / `[stores.<alias>]`
/// attachments fail-closed with URI password redaction (preserving `path`, `mode`, `primary`,
/// `profile`, and `store_uid`, which `PluginStoreHost::load_store_attachment_modes` omits).
fn load_config_attachments(
    cfg_path: Option<&Path>,
    primary_target: Option<&StoreTarget>,
    preconfigured: bool,
) -> Result<Vec<ParsedStoreAttachment>, String> {
    let Some(cp) = cfg_path.filter(|p| p.exists()) else {
        return Ok(Vec::new());
    };
    let cfg = load_parsed_store_section(cp)?;
    let kind = cfg.resolve_backend().map_err(|e| redact_uri_passwords_in_text(&e))?;
    if cfg.attachments.is_empty() && (primary_target.is_some() || preconfigured) {
        return Ok(Vec::new());
    }
    let mut default_target = cfg
        .default_target(&kind)
        .map_err(|e| redact_uri_passwords_in_text(&e))?;
    if cfg.attachments.is_empty() {
        return Ok(if default_target.is_some() {
            vec![cfg.as_default_attachment(true, default_target)]
        } else {
            Vec::new()
        });
    }
    if default_target.is_none()
        && matches!(kind, StoreBackendKind::Plugin(_))
        && opt_trimmed(cfg.path.as_deref()).is_none()
    {
        let has_prim_or_def = cfg
            .attachments
            .iter()
            .any(|a| a.primary || a.alias.eq_ignore_ascii_case(DEFAULT_STORE_ALIAS));
        if let Some(StoreTarget::Uri(raw_u)) = primary_target {
            let matches_att = cfg.attachments.iter().any(|a| {
                a.path
                    .as_deref()
                    .is_some_and(|p| redact_store_uri(p.trim()) == redact_store_uri(raw_u))
            });
            if !has_prim_or_def && !matches_att && parse_store_uri_scheme(raw_u).is_some() {
                default_target = Some(raw_u.clone());
            }
        }
    }
    let has_single_path = default_target.is_some();
    let mut out = Vec::with_capacity(cfg.attachments.len() + usize::from(has_single_path));
    let mut seen = BTreeSet::new();
    if has_single_path {
        seen.insert(DEFAULT_STORE_ALIAS.to_ascii_lowercase());
        out.push(cfg.as_default_attachment(false, default_target));
    }
    for mut att in cfg.attachments {
        att.alias = validate_store_identifier("store alias", &att.alias)
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        if let Some(uid) = opt_trimmed(att.store_uid.as_deref()) {
            if !is_valid_store_uid(&uid) {
                let scrubbed = redact_uri_passwords_in_text(&uid);
                return Err(format!(
                    "store attachment '{}' has invalid store_uid '{scrubbed}' (expected 32 lowercase hex chars)",
                    att.alias
                ));
            }
            att.store_uid = Some(uid);
        } else {
            att.store_uid = None;
        }
        if !seen.insert(att.alias.to_ascii_lowercase()) {
            return Err(format!("duplicate store alias '{}'", att.alias));
        }
        let valid_target = opt_trimmed(att.path.as_deref()).is_some_and(|p| {
            is_memory_target(&p) || is_remote_store_target(&p) || resolve_path(&p).is_some()
        });
        if !valid_target {
            return Err(format!("store attachment '{}' requires a valid path", att.alias));
        }
        out.push(att);
    }
    let primaries = out.iter().filter(|a| a.primary).count();
    if primaries > 1 {
        return Err("at most one store attachment may set primary = true".into());
    }
    if primaries == 0 {
        if let Some(first) = out.first_mut() {
            first.primary = true;
        }
    }
    Ok(out)
}

fn load_single_store_profile(cfg_path: Option<&Path>) -> Option<StoreProfile> {
    let cp = cfg_path.filter(|p| p.exists())?;
    match load_parsed_store_section(cp) {
        Ok(cfg) => cfg.profile,
        Err(err) => {
            eprintln!(
                "[views] failed to load store profile config (defaulting to shared): {}",
                redact_uri_passwords_in_text(&err)
            );
            Some(StoreProfile::Shared)
        }
    }
}

fn load_configured_primary_profile(
    spec: &PendingStoreSpec,
    host: &dyn PluginStoreHost,
) -> Option<StoreProfile> {
    let cp = spec.cfg_path.as_deref().filter(|p| p.exists())?;
    match host.load_primary_store_config(Some(cp), spec.target.as_ref()) {
        Ok(meta) => meta.profile,
        Err(err) => {
            eprintln!(
                "[views] failed to load store profile config (defaulting to shared): {}",
                redact_uri_passwords_in_text(&err)
            );
            Some(StoreProfile::Shared)
        }
    }
}

fn trusted_primary_target(trusted: Option<&BTreeMap<String, Value>>) -> Option<String> {
    let map = parse_trusted_stores_map(trusted, false).ok()??;
    let (_, entry) = map
        .iter()
        .find(|(_, v)| v.get("primary").and_then(Value::as_bool) == Some(true))?;
    opt_trimmed(entry.get("path").and_then(Value::as_str))
        .or_else(|| opt_trimmed(entry.get("target").and_then(Value::as_str)))
}

fn trust_short_circuit_policy(
    trusted: Option<&BTreeMap<String, Value>>,
    requested_store: Option<&str>,
) -> Option<HostPathPolicy> {
    let t = trusted?;
    match classify_turn_store_trust(t) {
        TurnStoreTrust::Shared {
            origin_alias,
            origin_primary: true,
            host_execution_allowed: true,
        } => {
            // `classify_turn_store_trust` keeps `origin_primary = true` when a secondary omits
            // `primary: false` or when `trusted["stores"]` is absent, so require the origin itself
            // to be the resolved primary (never a cross-store read from a shared secondary).
            let same_req = requested_store
                .and_then(|s| opt_trimmed(Some(s)))
                .is_none_or(|req| req.eq_ignore_ascii_case(&origin_alias));
            let explicit_primary = match parse_trusted_stores_map(Some(t), false) {
                Ok(Some(map)) => map
                    .get(&origin_alias)
                    .and_then(|v| v.get("primary"))
                    .and_then(Value::as_bool)
                    .is_some_and(|b| b),
                Ok(None) => true,
                Err(_) => false,
            };
            if same_req && explicit_primary {
                Some(HostPathPolicy {
                    suppress_ui_dir: false,
                    suppress_store_plugin_paths: true,
                })
            } else {
                Some(HostPathPolicy::SUPPRESSED)
            }
        }
        TurnStoreTrust::Shared { .. } | TurnStoreTrust::Malformed { .. } => {
            Some(HostPathPolicy::SUPPRESSED)
        }
        TurnStoreTrust::Personal { .. } => None,
    }
}

fn host_path_policy(
    store: &dyn StoreBackend,
    raw_target: Option<&str>,
    configured_profile: Option<StoreProfile>,
    trusted: Option<&BTreeMap<String, Value>>,
    is_primary: bool,
    probe_mode: ProfileProbeMode,
) -> HostPathPolicy {
    if !is_primary {
        return HostPathPolicy::SUPPRESSED;
    }
    if let Some(policy) = trust_short_circuit_policy(trusted, None) {
        return policy;
    }
    let origin_remote =
        raw_target.is_some_and(is_remote_origin_target) || is_remote_backend_origin(store);
    if let ProfileProbeMode::Bridged { can_probe } = probe_mode {
        // `BridgeStoreBackend` hides the underlying `StoreOpenResult.path` and `is_distributed()`,
        // and probing `store:meta`/`store_members` requires both `graph.read` and `tables`.
        if !can_probe || (origin_remote && configured_profile != Some(StoreProfile::Personal)) {
            return HostPathPolicy::SUPPRESSED;
        }
    }
    let profile = match try_resolve_store_profile_backend(
        store,
        true,
        origin_remote,
        raw_target,
        configured_profile,
    ) {
        Ok(profile) => profile,
        Err(err) => {
            eprintln!(
                "[views] failed to resolve store profile (defaulting to shared): {}",
                redact_uri_passwords_in_text(&err)
            );
            StoreProfile::Shared
        }
    };
    if profile == StoreProfile::Shared {
        HostPathPolicy::SUPPRESSED
    } else {
        HostPathPolicy::default()
    }
}

fn turn_primary_host_path_policy(
    store: &dyn StoreBackend,
    raw_target: Option<&str>,
    spec: &PendingStoreSpec,
    host: &dyn PluginStoreHost,
    trusted: Option<&BTreeMap<String, Value>>,
    requested_store: Option<&str>,
) -> HostPathPolicy {
    if let Some(policy) = trust_short_circuit_policy(trusted, requested_store) {
        return policy;
    }
    let configured_profile = load_configured_primary_profile(spec, host);
    host_path_policy(
        store,
        raw_target,
        configured_profile,
        None,
        true,
        ProfileProbeMode::Hosted,
    )
}

struct HostStoreMeta {
    read_only: bool,
    pinned_uids: Vec<(String, String)>,
    alias: Option<String>,
    is_primary: bool,
    configured_profile: Option<StoreProfile>,
}

impl HostStoreMeta {
    fn unconfigured_primary(configured_profile: Option<StoreProfile>) -> Self {
        Self {
            read_only: false,
            pinned_uids: Vec::new(),
            alias: None,
            is_primary: true,
            configured_profile,
        }
    }

    fn from_matches(matches: &[&ParsedStoreAttachment], primary_alias: Option<&str>) -> Self {
        let is_pri =
            |a: &ParsedStoreAttachment| a.primary || Some(a.alias.as_str()) == primary_alias;
        let read_only = matches.iter().any(|a| a.mode.is_read_only());
        let is_primary = matches.iter().any(|a| is_pri(a));
        let alias = matches
            .iter()
            .find(|a| read_only && a.mode.is_read_only())
            .or_else(|| matches.iter().find(|a| is_pri(a)))
            .or_else(|| matches.first())
            .map(|a| a.alias.clone());
        let pinned_uids = matches
            .iter()
            .filter_map(|a| opt_trimmed(a.store_uid.as_deref()).map(|u| (a.alias.clone(), u)))
            .collect();
        let configured_profile = if matches.iter().any(|a| a.profile == Some(StoreProfile::Shared))
        {
            Some(StoreProfile::Shared)
        } else {
            matches.iter().find(|a| is_pri(a)).and_then(|a| a.profile)
        };
        Self { read_only, pinned_uids, alias, is_primary, configured_profile }
    }
}

enum HostStoreTarget {
    Primary(HostStoreMeta),
    Open(StoreTarget, HostStoreMeta),
}

fn parse_host_target(raw: Option<&str>, cfg_path: Option<&Path>) -> Result<StoreTarget, String> {
    let resolved = if let Some(raw) = raw {
        let t = raw.trim();
        if t.is_empty() {
            return Err("--store must not be empty".into());
        }
        if is_memory_target(t) {
            "memory".to_string()
        } else if is_remote_store_target(t) {
            t.to_string()
        } else {
            resolve_path(t)
                .map(|pb| pb.to_string_lossy().into_owned())
                .unwrap_or_else(|| t.to_string())
        }
    } else {
        let atts = load_config_attachments(cfg_path, None, false)?;
        atts.iter()
            .find(|a| a.primary)
            .or_else(|| atts.first())
            .and_then(|a| opt_trimmed(a.path.as_deref()))
            .ok_or_else(|| "no store target configured in [store] or [[stores]]".to_string())?
    };
    parse_store_target(&resolved)
}

fn matching_attachments<'a>(
    atts: &'a [ParsedStoreAttachment],
    target: &StoreTarget,
    cfg_path: Option<&Path>,
) -> Result<Vec<&'a ParsedStoreAttachment>, String> {
    let mut out = Vec::new();
    for att in atts {
        if let Some(p) = opt_trimmed(att.path.as_deref()) {
            let parsed = parse_host_target(Some(&p), cfg_path)?;
            if store_targets_match(&parsed, target) {
                out.push(att);
            }
        }
    }
    Ok(out)
}

fn resolve_host_store_target(
    raw: Option<&str>,
    cfg_path: Option<&Path>,
    primary_target: Option<&StoreTarget>,
    preconfigured: bool,
) -> Result<HostStoreTarget, String> {
    let atts = load_config_attachments(cfg_path, primary_target, preconfigured)?;
    let primary_att = atts.iter().find(|a| a.primary).or_else(|| atts.first());
    let primary_alias = primary_att.map(|a| a.alias.as_str());
    let Some(raw) = raw else {
        if atts.is_empty() {
            return Ok(HostStoreTarget::Primary(HostStoreMeta::unconfigured_primary(
                load_single_store_profile(cfg_path),
            )));
        }
        if let Some(pt) = primary_target {
            let hits = matching_attachments(&atts, pt, cfg_path)?;
            if !hits.is_empty() {
                return Ok(HostStoreTarget::Primary(HostStoreMeta::from_matches(
                    &hits,
                    primary_alias,
                )));
            }
        }
        let meta = match primary_att {
            Some(att) => HostStoreMeta::from_matches(&[att], primary_alias),
            None => HostStoreMeta::unconfigured_primary(load_single_store_profile(cfg_path)),
        };
        return Ok(HostStoreTarget::Primary(meta));
    };
    if atts.is_empty() && raw.eq_ignore_ascii_case(DEFAULT_STORE_ALIAS) {
        return Ok(HostStoreTarget::Primary(HostStoreMeta::unconfigured_primary(
            load_single_store_profile(cfg_path),
        )));
    }
    if let Some(att) = atts.iter().find(|a| a.alias.eq_ignore_ascii_case(raw)) {
        let target = parse_host_target(att.path.as_deref(), cfg_path)?;
        return Ok(HostStoreTarget::Open(
            target,
            HostStoreMeta::from_matches(&[att], primary_alias),
        ));
    }
    if is_direct_store_target_syntax(raw) {
        let target = parse_host_target(Some(raw), cfg_path)?;
        let hits = matching_attachments(&atts, &target, cfg_path)?;
        if !hits.is_empty() {
            return Ok(HostStoreTarget::Open(
                target,
                HostStoreMeta::from_matches(&hits, primary_alias),
            ));
        }
        let is_primary = primary_target.is_some_and(|pt| store_targets_match(pt, &target));
        let configured_profile = if !is_primary {
            None
        } else if atts.is_empty() {
            load_single_store_profile(cfg_path)
        } else {
            primary_att.and_then(|a| a.profile)
        };
        return Ok(HostStoreTarget::Open(
            target,
            HostStoreMeta {
                read_only: false,
                pinned_uids: Vec::new(),
                alias: None,
                is_primary,
                configured_profile,
            },
        ));
    }
    let scrubbed = redact_uri_passwords_in_text(raw);
    Err(format!(
        "unknown store alias '{scrubbed}': configure [stores.{scrubbed}] in config.toml"
    ))
}

fn host_ui_direct_caller(
    raw: &str,
    inp: Option<&Input>,
    trusted: Option<&BTreeMap<String, Value>>,
    primary_target: Option<&StoreTarget>,
) -> Result<Option<Caller>, String> {
    if inp.is_none_or(|i| i.seq != 0) || !is_direct_store_target_syntax(raw) {
        return Ok(None);
    }
    let Some(raw_caller) = trusted
        .and_then(|t| t.get("caller"))
        .and_then(Value::as_str)
        .and_then(non_store_principal)
    else {
        return Ok(None);
    };
    let matches_primary = primary_target.is_some_and(|pt| {
        parse_store_target(raw)
            .ok()
            .is_some_and(|parsed| store_targets_match(&parsed, pt))
    });
    if is_human_principal(&raw_caller) || matches_primary {
        return Caller::from_external(&raw_caller).map(Some);
    }
    Ok(None)
}

fn views_err_to_rpc(err: ViewsError) -> RpcError {
    let code = match err {
        ViewsError::Invalid(_) => RpcErrorCode::InvalidParams,
        ViewsError::NotFound(_) => RpcErrorCode::NotFound,
        ViewsError::Forbidden(_) => RpcErrorCode::Forbidden,
        ViewsError::Conflict(_) => RpcErrorCode::PreconditionFailed,
        ViewsError::Internal(ref msg) if msg.starts_with(PERMISSION_DENIED_PREFIX) => {
            RpcErrorCode::Forbidden
        }
        ViewsError::Internal(_) => RpcErrorCode::InternalError,
    };
    RpcError::new(code, err.to_string())
}

fn json_output<T: Serialize>(value: &T) -> Result<Output, String> {
    Ok(Output {
        value: serde_json::to_value(value).map_err(|e| e.to_string())?,
        ..Default::default()
    })
}

async fn run_blocking_tool<F>(f: F) -> Result<Output, String>
where
    F: FnOnce() -> Result<Output, String> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("views blocking task failed: {e}"))?
}

async fn run_blocking_rpc<T, F>(f: F) -> Result<T, RpcError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, RpcError> + Send + 'static,
{
    tokio::task::spawn_blocking(f).await.map_err(|e| {
        RpcError::new(
            RpcErrorCode::InternalError,
            format!("views blocking task failed: {e}"),
        )
    })?
}

fn finalize_tool(mut func: Func, door: DoorClass) -> Func {
    if let Some(schema) = func.meta.get_mut(META_TOOL_SCHEMA) {
        sanitize_gemini_schema_value(schema);
    }
    func.with_door(door)
        .with_meta_field("plugin", json!(PLUGIN_NAME))
}

/// Agent-scoped Views capability plugin (`pub struct Views`, bare domain noun per `AGENTS.md`).
#[derive(Clone)]
pub struct Views {
    slot: ViewsStoreSlot,
    enabled: bool,
}

impl Views {
    pub fn new(store: Arc<dyn StoreBackend>, caller: Caller, config: ViewsConfig) -> Self {
        Self {
            slot: ViewsStoreSlot::with_store(store, caller, config),
            enabled: true,
        }
    }

    pub fn from_engine(engine: Arc<ViewsEngine>, caller: Caller, config: ViewsConfig) -> Self {
        Self {
            slot: ViewsStoreSlot::with_engine(engine, caller, config),
            enabled: true,
        }
    }

    pub fn from_slot(slot: ViewsStoreSlot) -> Self {
        Self {
            slot,
            enabled: true,
        }
    }

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn with_store_host(mut self, host: Arc<dyn PluginStoreHost>) -> Self {
        self.slot = self.slot.with_store_host(host);
        self
    }

    pub fn with_ui_validator(mut self, validator: Arc<dyn UiManifestValidator>) -> Self {
        self.slot = self.slot.with_ui_validator(validator);
        self
    }

    pub fn slot(&self) -> &ViewsStoreSlot {
        &self.slot
    }
}

impl Plugin for Views {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        for tool in build_views_tools(&self.slot) {
            ctx.tool(tool);
        }
        Ok(())
    }
}

pub fn build_views_tools(slot: &ViewsStoreSlot) -> Vec<Func> {
    let mut tools = Vec::new();

    {
        let s = slot.clone();
        tools.push(finalize_tool(
            Func::tool_typed(
                TOOL_VIEW_CLASS_LIST,
                "List registered View Classes filtered by lifecycle or origin (read-only).",
                move |req: ViewClassListReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, _, _, _) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind(TOOL_VIEW_CLASS_LIST),
                        )?;
                        json_output(&eng.class_list(&req).map_err(String::from)?)
                    })
                },
            ),
            DoorClass::Read,
        ));
    }

    {
        let s = slot.clone();
        tools.push(finalize_tool(
            Func::tool_typed(
                TOOL_VIEW_CLASS_GET,
                "Fetch a View Class, its verified spec (or specific revision), LKG history, and .view.json mirror sync status.",
                move |req: ViewClassGetReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, cfg, ui_dir, _) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind(TOOL_VIEW_CLASS_GET),
                        )?;
                        json_output(
                            &eng.class_get(&cfg, ui_dir.as_deref(), &req)
                                .map_err(String::from)?,
                        )
                    })
                },
            ),
            DoorClass::Read,
        ));
    }

    {
        let s = slot.clone();
        tools.push(finalize_tool(
            Func::tool_typed(
                TOOL_VIEW_CLASS_SAVE,
                "Create or CAS-update a verified View Class + immutable ViewRevision, staging capability widening, LKG-pinning incompatible instances, and syncing widgets/<slug>.view.json.",
                move |req: ViewClassSaveReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, cfg, ui_dir, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind(TOOL_VIEW_CLASS_SAVE),
                        )?;
                        json_output(
                            &eng.class_save(&caller, &cfg, ui_dir.as_deref(), &req)
                                .map_err(String::from)?,
                        )
                    })
                },
            ),
            DoorClass::TwoWay,
        ));
    }

    {
        let s = slot.clone();
        tools.push(finalize_tool(
            Func::tool_typed(
                TOOL_VIEW_CLASS_FORK,
                "Fork an existing View Class into a new slug with derived_from provenance and optional atomic instance rebind.",
                move |req: ViewClassForkReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, cfg, ui_dir, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind(TOOL_VIEW_CLASS_FORK),
                        )?;
                        json_output(
                            &eng.class_fork(&caller, &cfg, ui_dir.as_deref(), &req)
                                .map_err(String::from)?,
                        )
                    })
                },
            ),
            DoorClass::TwoWay,
        ));
    }

    {
        let s = slot.clone();
        tools.push(finalize_tool(
            Func::tool_typed(
                TOOL_VIEW_CLASS_REVERT,
                "CAS-revert a View Class to its prior LKG (or specified verified) revision and re-sync its .view.json mirror.",
                move |req: ViewClassRevertReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, cfg, ui_dir, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind(TOOL_VIEW_CLASS_REVERT),
                        )?;
                        json_output(
                            &eng.class_revert(&caller, &cfg, ui_dir.as_deref(), &req)
                                .map_err(String::from)?,
                        )
                    })
                },
            ),
            DoorClass::TwoWay,
        ));
    }

    {
        let s = slot.clone();
        tools.push(finalize_tool(
            Func::tool_typed(
                TOOL_VIEW_CLASS_DELETE_PLAN,
                "Compute a read-only Phase-1 ClassDeletionPlan impact preview (live instances, owned artifacts, untouched shared_reads, ConfirmSpec, and CAS plan_hash).",
                move |req: ViewClassDeletePlanReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, cfg, ui_dir, _) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind(TOOL_VIEW_CLASS_DELETE_PLAN),
                        )?;
                        json_output(
                            &eng.class_delete_plan(&cfg, ui_dir.as_deref(), &req)
                                .map_err(String::from)?,
                        )
                    })
                },
            ),
            DoorClass::Read,
        ));
    }

    {
        let s = slot.clone();
        tools.push(finalize_tool(
            Func::tool_typed(
                TOOL_VIEW_CLASS_DELETE,
                "Execute 3-phase crash-safe View Class deletion (one_way, human-gated; defaults block_if_active + retain; never touches shared_reads).",
                move |req: ViewClassDeleteReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, cfg, ui_dir, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind(TOOL_VIEW_CLASS_DELETE),
                        )?;
                        json_output(
                            &eng.class_delete(&caller, &cfg, ui_dir.as_deref(), &req)
                                .map_err(String::from)?,
                        )
                    })
                },
            ),
            DoorClass::OneWay,
        ));
    }

    {
        let s = slot.clone();
        tools.push(finalize_tool(
            Func::tool_typed(
                TOOL_VIEW_CLASS_RESTORE,
                "Restore a trashed View Class, its trashed view-owned records, and its confined .trash/ spec/Markdown files before TTL expiry.",
                move |req: ViewClassRestoreReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, cfg, ui_dir, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind(TOOL_VIEW_CLASS_RESTORE),
                        )?;
                        json_output(
                            &eng.class_restore(&caller, &cfg, ui_dir.as_deref(), &req)
                                .map_err(String::from)?,
                        )
                    })
                },
            ),
            DoorClass::TwoWay,
        ));
    }

    {
        let s = slot.clone();
        tools.push(finalize_tool(
            Func::tool_typed(
                TOOL_VIEW_INSTANCE_LIST,
                "List placed View Instances filtered by class, workbench, surface, or lifecycle (read-only).",
                move |req: ViewInstanceListReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, _, _, _) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind(TOOL_VIEW_INSTANCE_LIST),
                        )?;
                        json_output(&eng.instance_list(&req).map_err(String::from)?)
                    })
                },
            ),
            DoorClass::Read,
        ));
    }

    {
        let s = slot.clone();
        tools.push(finalize_tool(
            Func::tool_typed(
                TOOL_VIEW_INSTANCE_CREATE,
                "Instantiate or clone a View Instance on a target workbench/surface with schema-validated param_values and cycle-checked link_bindings.",
                move |req: ViewInstanceCreateReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, _, _, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind(TOOL_VIEW_INSTANCE_CREATE),
                        )?;
                        json_output(&eng.instance_create(&caller, &req).map_err(String::from)?)
                    })
                },
            ),
            DoorClass::TwoWay,
        ));
    }

    {
        let s = slot.clone();
        tools.push(finalize_tool(
            Func::tool_typed(
                TOOL_VIEW_INSTANCE_UPDATE,
                "CAS-update an isolated View Instance's param_values, filter_state, title_override, upgrade_policy, or selection/parameter links.",
                move |req: ViewInstanceUpdateReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, _, _, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind(TOOL_VIEW_INSTANCE_UPDATE),
                        )?;
                        json_output(&eng.instance_update(&caller, &req).map_err(String::from)?)
                    })
                },
            ),
            DoorClass::TwoWay,
        ));
    }

    {
        let s = slot.clone();
        tools.push(finalize_tool(
            Func::tool_typed(
                TOOL_VIEW_INSTANCE_MOVE,
                "CAS-move, reorder, resize, apply PerTierLayoutDeltas, or promote/demote a View Instance across inline/split/pane/grid/page/glance surfaces.",
                move |req: ViewInstanceMoveReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, _, _, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind(TOOL_VIEW_INSTANCE_MOVE),
                        )?;
                        json_output(&eng.instance_move(&caller, &req).map_err(String::from)?)
                    })
                },
            ),
            DoorClass::TwoWay,
        ));
    }

    {
        let s = slot.clone();
        tools.push(finalize_tool(
            Func::tool_typed(
                TOOL_VIEW_INSTANCE_DELETE,
                "Soft-close (reversible 30s default undo window), restore, or force-close a single View Instance without touching its View Class, siblings, or shared data.",
                move |req: ViewInstanceDeleteReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, cfg, _, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind(TOOL_VIEW_INSTANCE_DELETE),
                        )?;
                        json_output(
                            &eng.instance_delete(&caller, &cfg, &req)
                                .map_err(String::from)?,
                        )
                    })
                },
            ),
            DoorClass::TwoWay,
        ));
    }

    {
        let s = slot.clone();
        tools.push(finalize_tool(
            Func::tool_typed(
                TOOL_VIEW_RECORD_LIST,
                "List schema-validated view_record rows owned by a View Class collection (read-only).",
                move |req: ViewRecordListReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, _, _, _) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind(TOOL_VIEW_RECORD_LIST),
                        )?;
                        json_output(&eng.record_list(&req).map_err(String::from)?)
                    })
                },
            ),
            DoorClass::Read,
        ));
    }

    {
        let s = slot.clone();
        tools.push(finalize_tool(
            Func::tool_typed(
                TOOL_VIEW_RECORD_SAVE,
                "Create or CAS-update a schema-validated view_record row (<= 5,000 rows per View Class; rejected on Ring 3b/tainted classes).",
                move |req: ViewRecordSaveReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, _, _, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind(TOOL_VIEW_RECORD_SAVE),
                        )?;
                        json_output(&eng.record_save(&caller, &req).map_err(String::from)?)
                    })
                },
            ),
            DoorClass::TwoWay,
        ));
    }

    {
        let s = slot.clone();
        tools.push(finalize_tool(
            Func::tool_typed(
                TOOL_VIEW_RECORD_DELETE,
                "Delete a single view_record row owned by a View Class (never deletes shared/domain nodes; rejected on Ring 3b/tainted classes).",
                move |req: ViewRecordDeleteReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, _, _, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind(TOOL_VIEW_RECORD_DELETE),
                        )?;
                        json_output(&eng.record_delete(&caller, &req).map_err(String::from)?)
                    })
                },
            ),
            DoorClass::TwoWay,
        ));
    }

    macro_rules! push_read_tool {
        ($name:expr, $desc:expr, $req:ty, $call:expr) => {{
            let s = slot.clone();
            tools.push(finalize_tool(
                Func::tool_typed($name, $desc, move |req: $req, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, _, _, _) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind($name),
                        )?;
                        json_output(&($call)(&eng, &req).map_err(String::from)?)
                    })
                }),
                DoorClass::Read,
            ));
        }};
    }

    macro_rules! push_caller_tool {
        ($name:expr, $desc:expr, $door:expr, $req:ty, $call:expr) => {{
            let s = slot.clone();
            tools.push(finalize_tool(
                Func::tool_typed($name, $desc, move |req: $req, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, _, _, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind($name),
                        )?;
                        json_output(&($call)(&eng, &caller, &req).map_err(String::from)?)
                    })
                }),
                $door,
            ));
        }};
    }

    {
        let s = slot.clone();
        tools.push(finalize_tool(
            Func::tool_typed(
                TOOL_VIEW_CLASS_APPROVE_STAGED,
                "Approve or reject a held staged_version capability-widening View Class revision (one_way, human-gated, fails closed offline).",
                move |req: ViewClassApproveStagedReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, cfg, ui_dir, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind(TOOL_VIEW_CLASS_APPROVE_STAGED),
                        )?;
                        json_output(
                            &eng.class_approve_staged(&caller, &cfg, ui_dir.as_deref(), &req)
                                .map_err(String::from)?,
                        )
                    })
                },
            ),
            DoorClass::OneWay,
        ));
    }

    push_caller_tool!(
        TOOL_VIEW_INSTANCE_SELECT,
        "Update caller-scoped selection[principal] on a View Instance for live follows_selection cross-filtering without clobbering other principals.",
        DoorClass::TwoWay,
        ViewInstanceSelectReq,
        ViewsEngine::instance_select
    );

    push_read_tool!(
        TOOL_VIEW_ANNOTATION_LIST,
        "List schema-validated view_annotation overlay nodes owned by a View Class (read-only).",
        ViewAnnotationListReq,
        ViewsEngine::annotation_list
    );
    push_caller_tool!(
        TOOL_VIEW_ANNOTATION_SAVE,
        "Create or CAS-update a view_annotation overlay node linked via owned_by_class and annotates (rejected on Ring 3b/tainted classes).",
        DoorClass::TwoWay,
        ViewAnnotationSaveReq,
        ViewsEngine::annotation_save
    );
    push_caller_tool!(
        TOOL_VIEW_ANNOTATION_DELETE,
        "Delete a view_annotation overlay node owned by a View Class (never touches annotated shared/domain nodes; rejected on Ring 3b/tainted classes).",
        DoorClass::TwoWay,
        ViewAnnotationDeleteReq,
        ViewsEngine::annotation_delete
    );

    push_read_tool!(
        TOOL_VIEW_SAVED_FILTER_LIST,
        "List schema-validated view_saved_filter presets owned by a View Class (read-only).",
        ViewSavedFilterListReq,
        ViewsEngine::saved_filter_list
    );
    push_caller_tool!(
        TOOL_VIEW_SAVED_FILTER_SAVE,
        "Create or CAS-update a schema-validated view_saved_filter preset scoped to a View Class or View Instance (rejected on Ring 3b/tainted classes).",
        DoorClass::TwoWay,
        ViewSavedFilterSaveReq,
        ViewsEngine::saved_filter_save
    );
    push_caller_tool!(
        TOOL_VIEW_SAVED_FILTER_DELETE,
        "Delete a view_saved_filter preset owned by a View Class (rejected on Ring 3b/tainted classes).",
        DoorClass::TwoWay,
        ViewSavedFilterDeleteReq,
        ViewsEngine::saved_filter_delete
    );

    push_read_tool!(
        TOOL_VIEW_ROLLUP_LIST,
        "List materialized view_rollup summary nodes owned by a View Class (read-only).",
        ViewRollupListReq,
        ViewsEngine::rollup_list
    );
    push_caller_tool!(
        TOOL_VIEW_ROLLUP_SAVE,
        "Materialize or CAS-update a zero-token view_rollup summary node from a bounded Store query (rejected on Ring 3b/tainted classes).",
        DoorClass::TwoWay,
        ViewRollupSaveReq,
        ViewsEngine::rollup_save
    );
    push_caller_tool!(
        TOOL_VIEW_ROLLUP_DELETE,
        "Delete a view_rollup node owned by a View Class (never touches shared source nodes; rejected on Ring 3b/tainted classes).",
        DoorClass::TwoWay,
        ViewRollupDeleteReq,
        ViewsEngine::rollup_delete
    );

    push_read_tool!(
        TOOL_VIEW_TRIGGER_LIST,
        "List Store-first owns_trigger cron ingestion triggers linked to a View Class or View Instance (read-only).",
        ViewTriggerListReq,
        ViewsEngine::trigger_list
    );
    push_caller_tool!(
        TOOL_VIEW_TRIGGER_SAVE,
        "Create or CAS-update a budgeted Store-first owns_trigger cron ingestion job with idle auto-sleep (rejected on Ring 3b/tainted classes).",
        DoorClass::TwoWay,
        ViewTriggerSaveReq,
        ViewsEngine::trigger_save
    );
    push_caller_tool!(
        TOOL_VIEW_TRIGGER_PRESENCE,
        "Record open/subscribed View Instance attachment presence to wake or idle auto-sleep linked owns_trigger cron jobs.",
        DoorClass::TwoWay,
        ViewTriggerPresenceReq,
        ViewsEngine::trigger_presence
    );
    push_caller_tool!(
        TOOL_VIEW_TRIGGER_DELETE,
        "Delete and unlink a view-owned owns_trigger cron ingestion job (rejected on Ring 3b/tainted classes).",
        DoorClass::TwoWay,
        ViewTriggerDeleteReq,
        ViewsEngine::trigger_delete
    );

    {
        let s = slot.clone();
        tools.push(finalize_tool(
            Func::tool_typed(
                TOOL_VIEW_RECOVER,
                "Idempotently replay incomplete view_deletion_journal entries, reap expired soft_closed instances and expired .trash/ View Class artifacts, and optionally reconcile drifted widgets/<slug>.view.json mirrors.",
                move |req: ViewRecoverReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, cfg, ui_dir, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            view_tool_access_kind(TOOL_VIEW_RECOVER),
                        )?;
                        json_output(
                            &eng.recover(&caller, &cfg, ui_dir.as_deref(), &req)
                                .map_err(String::from)?,
                        )
                    })
                },
            ),
            DoorClass::TwoWay,
        ));
    }

    tools
}

async fn invoke_views_tool(
    func: Option<Func>,
    env: ToolCallEnvelope,
    peer_slot: PluginPeerSlot,
    cancel: CancellationToken,
) -> Result<ToolCallResult, RpcError> {
    let Some(func) = func else {
        return Err(RpcError::new(
            RpcErrorCode::MethodNotFound,
            format!("{PLUGIN_NAME}: unknown tool '{}'", env.name),
        ));
    };
    let mut inp = Input::new(env.name, Event::new("tool.call", env.args), env.turn);
    if !env.trusted.is_empty() {
        let mut ctx = Context::default();
        ctx.cancel = cancel;
        ctx.set_trusted_map(Arc::new(env.trusted));
        inp = inp.with_ctx(Arc::new(ctx));
    }
    let state_fn: StateFn = Arc::new(move |key: String| {
        let peer_slot = peer_slot.clone();
        Box::pin(async move { peer_slot.state_get(key).await.map_err(|e| e.message) })
    });
    let out = func
        .invoke(inp, Some(state_fn))
        .await
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
    let parts = out.parts();
    let text = match &out.value {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    };
    Ok(ToolCallResult {
        text,
        parts,
        state_patch: out.state_patch,
    })
}

pub fn build_plugin_from_slot(mut slot: ViewsStoreSlot) -> PluginBuilder {
    let peer_slot = slot.peer_slot.clone().unwrap_or_default();
    slot.peer_slot = Some(peer_slot.clone());
    let tools = build_views_tools(&slot);
    let reload_tools: Vec<ToolDecl> = tools.iter().map(|f| tool_decl_from_func(f, None)).collect();
    let tool_map: Arc<BTreeMap<String, Func>> =
        Arc::new(tools.into_iter().map(|f| (f.name.clone(), f)).collect());
    let flags_state = Arc::new(Mutex::new(ViewsGroupFlags::default()));
    let flags_hello = Arc::clone(&flags_state);
    let flags_reload = Arc::clone(&flags_state);

    let s_cl = slot.clone();
    let s_cg = slot.clone();
    let s_cs = slot.clone();
    let s_cf = slot.clone();
    let s_cr = slot.clone();
    let s_cdp = slot.clone();
    let s_cd = slot.clone();
    let s_crs = slot.clone();
    let s_il = slot.clone();
    let s_ic = slot.clone();
    let s_iu = slot.clone();
    let s_im = slot.clone();
    let s_id = slot.clone();
    let s_rl = slot.clone();
    let s_rs = slot.clone();
    let s_rd = slot.clone();
    let s_cas = slot.clone();
    let s_isel = slot.clone();
    let s_al = slot.clone();
    let s_as = slot.clone();
    let s_ad = slot.clone();
    let s_sfl = slot.clone();
    let s_sfs = slot.clone();
    let s_sfd = slot.clone();
    let s_rul = slot.clone();
    let s_rus = slot.clone();
    let s_rud = slot.clone();
    let s_tl = slot.clone();
    let s_ts = slot.clone();
    let s_tp = slot.clone();
    let s_td = slot.clone();
    let s_rec = slot.clone();
    let s_hello = slot.clone();
    let s_reload = slot.clone();

    let builder = PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .with_slot(peer_slot.clone())
        .config::<ViewsConfig>()
        .tool_decls_extend(reload_tools.clone());
    builder
        .on_tool_call(move |env, cancel| {
            let func = tool_map.get(&env.name).cloned();
            let peer_slot = peer_slot.clone();
            invoke_views_tool(func, env, peer_slot, cancel)
        })
        .rpc_method(METHOD_VIEWS_CLASS_LIST, move |req: ViewClassListReq| {
            let s = s_cl.clone();
            run_blocking_rpc(move || {
                let (eng, _, _, _) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Read)
                    .map_err(host_store_err_to_rpc)?;
                eng.class_list(&req).map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_CLASS_GET, move |req: ViewClassGetReq| {
            let s = s_cg.clone();
            run_blocking_rpc(move || {
                let (eng, cfg, ui_dir, _) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Read)
                    .map_err(host_store_err_to_rpc)?;
                eng.class_get(&cfg, ui_dir.as_deref(), &req)
                    .map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_CLASS_SAVE, move |req: ViewClassSaveReq| {
            let s = s_cs.clone();
            run_blocking_rpc(move || {
                let (eng, cfg, ui_dir, caller) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                eng.class_save(&caller, &cfg, ui_dir.as_deref(), &req)
                    .map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_CLASS_FORK, move |req: ViewClassForkReq| {
            let s = s_cf.clone();
            run_blocking_rpc(move || {
                let (eng, cfg, ui_dir, caller) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                eng.class_fork(&caller, &cfg, ui_dir.as_deref(), &req)
                    .map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_CLASS_REVERT, move |req: ViewClassRevertReq| {
            let s = s_cr.clone();
            run_blocking_rpc(move || {
                let (eng, cfg, ui_dir, caller) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                eng.class_revert(&caller, &cfg, ui_dir.as_deref(), &req)
                    .map_err(views_err_to_rpc)
            })
        })
        .rpc_method(
            METHOD_VIEWS_CLASS_DELETE_PLAN,
            move |req: ViewClassDeletePlanReq| {
                let s = s_cdp.clone();
                run_blocking_rpc(move || {
                    let (eng, cfg, ui_dir, _) = s
                        .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Read)
                        .map_err(host_store_err_to_rpc)?;
                    eng.class_delete_plan(&cfg, ui_dir.as_deref(), &req)
                        .map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(METHOD_VIEWS_CLASS_DELETE, move |req: ViewClassDeleteReq| {
            let s = s_cd.clone();
            run_blocking_rpc(move || {
                let (eng, cfg, ui_dir, caller) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                eng.class_delete(&caller, &cfg, ui_dir.as_deref(), &req)
                    .map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_CLASS_RESTORE, move |req: ViewClassRestoreReq| {
            let s = s_crs.clone();
            run_blocking_rpc(move || {
                let (eng, cfg, ui_dir, caller) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                eng.class_restore(&caller, &cfg, ui_dir.as_deref(), &req)
                    .map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_INSTANCE_LIST, move |req: ViewInstanceListReq| {
            let s = s_il.clone();
            run_blocking_rpc(move || {
                let (eng, _, _, _) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Read)
                    .map_err(host_store_err_to_rpc)?;
                eng.instance_list(&req).map_err(views_err_to_rpc)
            })
        })
        .rpc_method(
            METHOD_VIEWS_INSTANCE_CREATE,
            move |req: ViewInstanceCreateReq| {
                let s = s_ic.clone();
                run_blocking_rpc(move || {
                    let (eng, _, _, caller) = s
                        .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                        .map_err(host_store_err_to_rpc)?;
                    eng.instance_create(&caller, &req).map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(
            METHOD_VIEWS_INSTANCE_UPDATE,
            move |req: ViewInstanceUpdateReq| {
                let s = s_iu.clone();
                run_blocking_rpc(move || {
                    let (eng, _, _, caller) = s
                        .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                        .map_err(host_store_err_to_rpc)?;
                    eng.instance_update(&caller, &req).map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(METHOD_VIEWS_INSTANCE_MOVE, move |req: ViewInstanceMoveReq| {
            let s = s_im.clone();
            run_blocking_rpc(move || {
                let (eng, _, _, caller) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                eng.instance_move(&caller, &req).map_err(views_err_to_rpc)
            })
        })
        .rpc_method(
            METHOD_VIEWS_INSTANCE_DELETE,
            move |req: ViewInstanceDeleteReq| {
                let s = s_id.clone();
                run_blocking_rpc(move || {
                    let (eng, cfg, _, caller) = s
                        .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                        .map_err(host_store_err_to_rpc)?;
                    eng.instance_delete(&caller, &cfg, &req)
                        .map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(METHOD_VIEWS_RECORD_LIST, move |req: ViewRecordListReq| {
            let s = s_rl.clone();
            run_blocking_rpc(move || {
                let (eng, _, _, _) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Read)
                    .map_err(host_store_err_to_rpc)?;
                eng.record_list(&req).map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_RECORD_SAVE, move |req: ViewRecordSaveReq| {
            let s = s_rs.clone();
            run_blocking_rpc(move || {
                let (eng, _, _, caller) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                eng.record_save(&caller, &req).map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_RECORD_DELETE, move |req: ViewRecordDeleteReq| {
            let s = s_rd.clone();
            run_blocking_rpc(move || {
                let (eng, _, _, caller) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                eng.record_delete(&caller, &req).map_err(views_err_to_rpc)
            })
        })
        .rpc_method(
            METHOD_VIEWS_CLASS_APPROVE_STAGED,
            move |req: ViewClassApproveStagedReq| {
                let s = s_cas.clone();
                run_blocking_rpc(move || {
                    let (eng, cfg, ui_dir, caller) = s
                        .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                        .map_err(host_store_err_to_rpc)?;
                    eng.class_approve_staged(&caller, &cfg, ui_dir.as_deref(), &req)
                        .map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(
            METHOD_VIEWS_INSTANCE_SELECT,
            move |req: ViewInstanceSelectReq| {
                let s = s_isel.clone();
                run_blocking_rpc(move || {
                    let (eng, _, _, caller) = s
                        .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                        .map_err(host_store_err_to_rpc)?;
                    eng.instance_select(&caller, &req).map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(
            METHOD_VIEWS_ANNOTATION_LIST,
            move |req: ViewAnnotationListReq| {
                let s = s_al.clone();
                run_blocking_rpc(move || {
                    let (eng, _, _, _) = s
                        .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Read)
                        .map_err(host_store_err_to_rpc)?;
                    eng.annotation_list(&req).map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(
            METHOD_VIEWS_ANNOTATION_SAVE,
            move |req: ViewAnnotationSaveReq| {
                let s = s_as.clone();
                run_blocking_rpc(move || {
                    let (eng, _, _, caller) = s
                        .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                        .map_err(host_store_err_to_rpc)?;
                    eng.annotation_save(&caller, &req).map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(
            METHOD_VIEWS_ANNOTATION_DELETE,
            move |req: ViewAnnotationDeleteReq| {
                let s = s_ad.clone();
                run_blocking_rpc(move || {
                    let (eng, _, _, caller) = s
                        .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                        .map_err(host_store_err_to_rpc)?;
                    eng.annotation_delete(&caller, &req).map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(
            METHOD_VIEWS_SAVED_FILTER_LIST,
            move |req: ViewSavedFilterListReq| {
                let s = s_sfl.clone();
                run_blocking_rpc(move || {
                    let (eng, _, _, _) = s
                        .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Read)
                        .map_err(host_store_err_to_rpc)?;
                    eng.saved_filter_list(&req).map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(
            METHOD_VIEWS_SAVED_FILTER_SAVE,
            move |req: ViewSavedFilterSaveReq| {
                let s = s_sfs.clone();
                run_blocking_rpc(move || {
                    let (eng, _, _, caller) = s
                        .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                        .map_err(host_store_err_to_rpc)?;
                    eng.saved_filter_save(&caller, &req).map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(
            METHOD_VIEWS_SAVED_FILTER_DELETE,
            move |req: ViewSavedFilterDeleteReq| {
                let s = s_sfd.clone();
                run_blocking_rpc(move || {
                    let (eng, _, _, caller) = s
                        .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                        .map_err(host_store_err_to_rpc)?;
                    eng.saved_filter_delete(&caller, &req).map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(METHOD_VIEWS_ROLLUP_LIST, move |req: ViewRollupListReq| {
            let s = s_rul.clone();
            run_blocking_rpc(move || {
                let (eng, _, _, _) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Read)
                    .map_err(host_store_err_to_rpc)?;
                eng.rollup_list(&req).map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_ROLLUP_SAVE, move |req: ViewRollupSaveReq| {
            let s = s_rus.clone();
            run_blocking_rpc(move || {
                let (eng, _, _, caller) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                eng.rollup_save(&caller, &req).map_err(views_err_to_rpc)
            })
        })
        .rpc_method(
            METHOD_VIEWS_ROLLUP_DELETE,
            move |req: ViewRollupDeleteReq| {
                let s = s_rud.clone();
                run_blocking_rpc(move || {
                    let (eng, _, _, caller) = s
                        .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                        .map_err(host_store_err_to_rpc)?;
                    eng.rollup_delete(&caller, &req).map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(METHOD_VIEWS_TRIGGER_LIST, move |req: ViewTriggerListReq| {
            let s = s_tl.clone();
            run_blocking_rpc(move || {
                let (eng, _, _, _) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Read)
                    .map_err(host_store_err_to_rpc)?;
                eng.trigger_list(&req).map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_TRIGGER_SAVE, move |req: ViewTriggerSaveReq| {
            let s = s_ts.clone();
            run_blocking_rpc(move || {
                let (eng, _, _, caller) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                eng.trigger_save(&caller, &req).map_err(views_err_to_rpc)
            })
        })
        .rpc_method(
            METHOD_VIEWS_TRIGGER_PRESENCE,
            move |req: ViewTriggerPresenceReq| {
                let s = s_tp.clone();
                run_blocking_rpc(move || {
                    let (eng, _, _, caller) = s
                        .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                        .map_err(host_store_err_to_rpc)?;
                    eng.trigger_presence(&caller, &req).map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(
            METHOD_VIEWS_TRIGGER_DELETE,
            move |req: ViewTriggerDeleteReq| {
                let s = s_td.clone();
                run_blocking_rpc(move || {
                    let (eng, _, _, caller) = s
                        .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                        .map_err(host_store_err_to_rpc)?;
                    eng.trigger_delete(&caller, &req).map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(METHOD_VIEWS_RECOVER, move |req: ViewRecoverReq| {
            let s = s_rec.clone();
            run_blocking_rpc(move || {
                let (eng, cfg, ui_dir, caller) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                eng.recover(&caller, &cfg, ui_dir.as_deref(), &req)
                    .map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_VALIDATE, {
            let s_val = slot.clone();
            move |req: ViewValidateReq| {
                let s = s_val.clone();
                async move {
                    Ok(validate_standalone_payload_with_validator(
                        &req.payload,
                        req.paradigm,
                        req.mode.unwrap_or_default(),
                        req.tainted.unwrap_or(false),
                        s.ui_validator().map(|v| v.as_ref()),
                    ))
                }
            }
        })
        .on_hello(move |params, reply, _| {
            let flags = resolve_group_flags(&params.group_configs);
            *lock_or_recover(&flags_hello) = flags;
            reply.events.clear();
            if !s_hello.is_preconfigured() {
                s_hello
                    .configure_from_hello(&params, flags)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            }
            if !flags.views_enabled {
                reply.tools.clear();
            }
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let s = s_reload.clone();
            let flags_r = Arc::clone(&flags_reload);
            let reload_tools = reload_tools.clone();
            run_blocking_rpc(move || {
                let flags = if params.group_configs.is_empty() {
                    *lock_or_recover(&flags_r)
                } else {
                    resolve_group_flags(&params.group_configs)
                };
                let group_cfg = params.group_configs.get(GROUP_VIEWS).map(|g| &g.config);
                s.reload_config(&params.config, group_cfg, flags)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                *lock_or_recover(&flags_r) = flags;
                let mut active_groups = Vec::new();
                if flags.views_enabled {
                    active_groups.push(GROUP_VIEWS.to_string());
                }
                if flags.lifecycle_enabled {
                    active_groups.push(GROUP_VIEWS_LIFECYCLE.to_string());
                }
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups,
                    tools: if flags.views_enabled {
                        reload_tools
                    } else {
                        Vec::new()
                    },
                    events: Vec::new(),
                })
            })
        })
}

pub fn plugin_builder() -> PluginBuilder {
    build_plugin_from_slot(ViewsStoreSlot::default())
}

pub fn views_plugin_methods() -> Vec<MethodSpec> {
    let contracts = core_contract_methods();
    let mut specs: Vec<MethodSpec> = [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_CONFIG_RELOAD,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        RPC_METHODS_METHOD,
        RPC_CANCEL_METHOD,
    ]
    .into_iter()
    .map(|m| {
        contracts
            .iter()
            .find(|s| s.method == m)
            .cloned()
            .unwrap_or_else(|| panic!("missing contract method spec: {m}"))
    })
    .collect();
    specs.extend([
        MethodSpec::rpc::<ViewClassListReq, ViewClassListResp>(METHOD_VIEWS_CLASS_LIST),
        MethodSpec::rpc::<ViewClassGetReq, ViewClassGetResp>(METHOD_VIEWS_CLASS_GET),
        MethodSpec::rpc::<ViewClassSaveReq, ViewClassSaveResp>(METHOD_VIEWS_CLASS_SAVE),
        MethodSpec::rpc::<ViewClassApproveStagedReq, ViewClassApproveStagedResp>(
            METHOD_VIEWS_CLASS_APPROVE_STAGED,
        ),
        MethodSpec::rpc::<ViewClassForkReq, ViewClassForkResp>(METHOD_VIEWS_CLASS_FORK),
        MethodSpec::rpc::<ViewClassRevertReq, ViewClassRevertResp>(METHOD_VIEWS_CLASS_REVERT),
        MethodSpec::rpc::<ViewClassDeletePlanReq, ClassDeletionPlan>(
            METHOD_VIEWS_CLASS_DELETE_PLAN,
        ),
        MethodSpec::rpc::<ViewClassDeleteReq, ViewClassDeleteResp>(METHOD_VIEWS_CLASS_DELETE),
        MethodSpec::rpc::<ViewClassRestoreReq, ViewClassRestoreResp>(METHOD_VIEWS_CLASS_RESTORE),
        MethodSpec::rpc::<ViewInstanceListReq, ViewInstanceListResp>(METHOD_VIEWS_INSTANCE_LIST),
        MethodSpec::rpc::<ViewInstanceCreateReq, ViewInstanceRecord>(METHOD_VIEWS_INSTANCE_CREATE),
        MethodSpec::rpc::<ViewInstanceUpdateReq, ViewInstanceRecord>(METHOD_VIEWS_INSTANCE_UPDATE),
        MethodSpec::rpc::<ViewInstanceSelectReq, ViewInstanceSelectResp>(
            METHOD_VIEWS_INSTANCE_SELECT,
        ),
        MethodSpec::rpc::<ViewInstanceMoveReq, ViewInstanceMoveResp>(METHOD_VIEWS_INSTANCE_MOVE),
        MethodSpec::rpc::<ViewInstanceDeleteReq, ViewInstanceDeleteResp>(
            METHOD_VIEWS_INSTANCE_DELETE,
        ),
        MethodSpec::rpc::<ViewRecordListReq, ViewRecordListResp>(METHOD_VIEWS_RECORD_LIST),
        MethodSpec::rpc::<ViewRecordSaveReq, ViewRecordSaveResp>(METHOD_VIEWS_RECORD_SAVE),
        MethodSpec::rpc::<ViewRecordDeleteReq, ViewRecordDeleteResp>(METHOD_VIEWS_RECORD_DELETE),
        MethodSpec::rpc::<ViewAnnotationListReq, ViewAnnotationListResp>(
            METHOD_VIEWS_ANNOTATION_LIST,
        ),
        MethodSpec::rpc::<ViewAnnotationSaveReq, ViewAnnotationSaveResp>(
            METHOD_VIEWS_ANNOTATION_SAVE,
        ),
        MethodSpec::rpc::<ViewAnnotationDeleteReq, ViewAnnotationDeleteResp>(
            METHOD_VIEWS_ANNOTATION_DELETE,
        ),
        MethodSpec::rpc::<ViewSavedFilterListReq, ViewSavedFilterListResp>(
            METHOD_VIEWS_SAVED_FILTER_LIST,
        ),
        MethodSpec::rpc::<ViewSavedFilterSaveReq, ViewSavedFilterSaveResp>(
            METHOD_VIEWS_SAVED_FILTER_SAVE,
        ),
        MethodSpec::rpc::<ViewSavedFilterDeleteReq, ViewSavedFilterDeleteResp>(
            METHOD_VIEWS_SAVED_FILTER_DELETE,
        ),
        MethodSpec::rpc::<ViewRollupListReq, ViewRollupListResp>(METHOD_VIEWS_ROLLUP_LIST),
        MethodSpec::rpc::<ViewRollupSaveReq, ViewRollupSaveResp>(METHOD_VIEWS_ROLLUP_SAVE),
        MethodSpec::rpc::<ViewRollupDeleteReq, ViewRollupDeleteResp>(METHOD_VIEWS_ROLLUP_DELETE),
        MethodSpec::rpc::<ViewTriggerListReq, ViewTriggerListResp>(METHOD_VIEWS_TRIGGER_LIST),
        MethodSpec::rpc::<ViewTriggerSaveReq, ViewTriggerSaveResp>(METHOD_VIEWS_TRIGGER_SAVE),
        MethodSpec::rpc::<ViewTriggerPresenceReq, ViewTriggerPresenceResp>(
            METHOD_VIEWS_TRIGGER_PRESENCE,
        ),
        MethodSpec::rpc::<ViewTriggerDeleteReq, ViewTriggerDeleteResp>(
            METHOD_VIEWS_TRIGGER_DELETE,
        ),
        MethodSpec::rpc::<ViewRecoverReq, ViewRecoverResp>(METHOD_VIEWS_RECOVER),
        MethodSpec::rpc::<ViewValidateReq, ViewValidationReport>(METHOD_VIEWS_VALIDATE),
    ]);
    specs.sort_by(|a, b| a.method.cmp(&b.method));
    specs
}

fn absolutize_path(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().map(|c| c.join(&p)).unwrap_or(p)
    }
}

fn resolve_bare_plugin_exe(prog: &str) -> Option<PathBuf> {
    if prog.contains('/') || prog.contains('\\') {
        return None;
    }
    let has_ext = Path::new(prog).extension().is_some();
    let check_dir = |dir: &Path| -> Option<PathBuf> {
        #[cfg(windows)]
        if !has_ext {
            let exe = dir.join(format!("{prog}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
        let _ = has_ext;
        let p = dir.join(prog);
        p.is_file().then_some(p)
    };
    if let Some(dir) = std::env::var_os(PLUGIN_BIN_DIR_ENV).filter(|v| !v.is_empty()) {
        if let Some(p) = check_dir(Path::new(&dir)) {
            return Some(p);
        }
    }
    let cur = std::env::current_exe().ok();
    let exe_dir = cur.as_deref().and_then(Path::parent);
    let deps_parent = exe_dir
        .filter(|d| d.file_name().is_some_and(|n| n == "deps"))
        .and_then(Path::parent);
    for dir in [exe_dir, deps_parent].into_iter().flatten() {
        if let Some(p) = check_dir(dir) {
            return Some(p);
        }
    }
    if let Some(tdir) = std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        for profile in ["debug", "release"] {
            if let Some(p) = check_dir(&Path::new(&tdir).join(profile)) {
                return Some(p);
            }
        }
    }
    for key in ["TEST_BINARY", "CARGO_MANIFEST_DIR"] {
        if let Some(val) = std::env::var_os(key).filter(|v| !v.is_empty()) {
            let mut cur = Path::new(&val);
            for _ in 0..5 {
                let Some(dir) = cur.parent() else { break };
                for profile in ["target/debug", "target/release"] {
                    if let Some(p) = check_dir(&dir.join(profile)) {
                        return Some(p);
                    }
                }
                cur = dir;
            }
        }
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR").filter(|v| !v.is_empty()) {
        let base = match std::env::var_os("TEST_WORKSPACE").filter(|v| !v.is_empty()) {
            Some(w) => Path::new(&srcdir).join(w),
            None => PathBuf::from(&srcdir),
        };
        let mut seeds = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            seeds.push(exe);
        }
        if let Some(tb) = std::env::var_os("TEST_BINARY").filter(|v| !v.is_empty()) {
            let p = Path::new(&tb);
            seeds.push(if p.is_absolute() { p.to_path_buf() } else { base.join(p) });
        }
        let mut roots = Vec::new();
        for seed in seeds {
            for anc in seed.ancestors() {
                if !anc.starts_with(&base) || anc == base {
                    continue;
                }
                for rel in ["packages", "plugins", "ui"] {
                    let direct = anc.join(rel);
                    if direct.is_dir() && !roots.contains(&direct) {
                        roots.push(direct);
                    }
                    if let Ok(subs) = std::fs::read_dir(anc) {
                        for sub in subs.flatten() {
                            let nested = sub.path().join(rel);
                            if nested.is_dir() && !roots.contains(&nested) {
                                roots.push(nested);
                            }
                        }
                    }
                }
            }
        }
        for root in roots {
            if let Some(p) = check_dir(&root) {
                return Some(p);
            }
            if let Ok(rd) = std::fs::read_dir(root) {
                for ent in rd.flatten() {
                    if ent.path().is_dir() {
                        if let Some(p) = check_dir(&ent.path()) {
                            return Some(p);
                        }
                    }
                }
            }
        }
    }
    None
}

pub fn find_views_bin() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("IMP_VIEWS_BIN") {
        let p = PathBuf::from(raw.trim());
        if p.is_file() {
            return Some(absolutize_path(p));
        }
    }
    if let Some(p) = std::env::var_os("CARGO_BIN_EXE_impromptu-views") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(absolutize_path(pb));
        }
    }
    resolve_bare_plugin_exe(VIEWS_BIN_NAME)
}

pub async fn run_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder().serve_io(reader, writer).await
}

pub async fn run_plugin_io_with_env<R, W>(
    reader: R,
    writer: W,
    env: &BTreeMap<String, String>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    build_plugin_from_slot(ViewsStoreSlot::with_env(env))
        .serve_io(reader, writer)
        .await
}

/// Serves the `views` JSON-RPC plugin over `(reader, writer)` with a host-injected
/// [`PluginStoreHost`] for in-process Store opening and multi-store `turn_store` routing.
pub async fn run_plugin_io_with_env_and_host<R, W>(
    reader: R,
    writer: W,
    env: &BTreeMap<String, String>,
    host: Arc<dyn PluginStoreHost>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    build_plugin_from_slot(ViewsStoreSlot::with_env(env).with_store_host(host))
        .serve_io(reader, writer)
        .await
}

pub async fn run_stdio_plugin() -> Result<(), String> {
    plugin_builder().serve_stdio().await
}

/// Serves the `views` JSON-RPC plugin over stdio with a host-injected [`PluginStoreHost`].
pub async fn run_stdio_plugin_with_host(host: Arc<dyn PluginStoreHost>) -> Result<(), String> {
    build_plugin_from_slot(ViewsStoreSlot::default().with_store_host(host))
        .serve_stdio()
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_core::tool::TRUSTED_SHARED_EXECUTION_APPROVAL;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn shared_ui_allowed() -> Option<HostPathPolicy> {
        Some(HostPathPolicy {
            suppress_ui_dir: false,
            suppress_store_plugin_paths: true,
        })
    }

    #[test]
    fn trust_short_circuit_personal_and_malformed_cases() {
        assert_eq!(trust_short_circuit_policy(None, None), None);
        assert_eq!(trust_short_circuit_policy(Some(&BTreeMap::new()), None), None);
        // Empty stores map without turn_store is unscoped personal.
        assert_eq!(
            trust_short_circuit_policy(Some(&BTreeMap::from([("stores".into(), json!({}))])), None),
            None
        );
        // Remote personal primary stays personal when explicitly labeled personal.
        let remote_personal = BTreeMap::from([
            (
                "turn_store".into(),
                json!({ "origin_alias": "default", "origin_profile": "personal", "origin_remote": true }),
            ),
            (
                "stores".into(),
                json!({ "default": { "primary": true, "remote": true, "profile": "personal" } }),
            ),
        ]);
        assert_eq!(trust_short_circuit_policy(Some(&remote_personal), None), None);

        // Unscoped remote primary without explicit profile is shared and suppressed.
        let remote_unscoped = BTreeMap::from([(
            "stores".into(),
            json!({ "default": { "primary": true, "remote": true } }),
        )]);
        assert_eq!(
            trust_short_circuit_policy(Some(&remote_unscoped), None),
            Some(HostPathPolicy::SUPPRESSED)
        );

        let malformed_cases = [
            BTreeMap::from([("turn_store".into(), json!("bad"))]),
            BTreeMap::from([("stores".into(), json!(42))]),
            // Missing / empty / invalid origin_profile.
            BTreeMap::from([("turn_store".into(), json!({ "origin_alias": "default" }))]),
            BTreeMap::from([(
                "turn_store".into(),
                json!({ "origin_alias": "default", "origin_profile": "" }),
            )]),
            BTreeMap::from([(
                "turn_store".into(),
                json!({ "origin_alias": "default", "origin_profile": "owner" }),
            )]),
            // Empty stores map when turn_store is present.
            BTreeMap::from([
                (
                    "turn_store".into(),
                    json!({ "origin_alias": "default", "origin_profile": "personal" }),
                ),
                ("stores".into(), json!({})),
            ]),
            // origin_uid mismatch against trusted store_uid (even with shared_execution = true).
            BTreeMap::from([
                (
                    "turn_store".into(),
                    json!({ "origin_alias": "default", "origin_profile": "shared", "origin_uid": "u1" }),
                ),
                (
                    "stores".into(),
                    json!({ "default": { "primary": true, "profile": "shared", "store_uid": "u2", "shared_execution": true } }),
                ),
            ]),
            // Malformed store_uid on an otherwise personal unscoped primary must fail closed.
            BTreeMap::from([(
                "stores".into(),
                json!({ "default": { "primary": true, "profile": "personal", "store_uid": 123 } }),
            )]),
            // Malformed primary/remote/profile and invalid alias.
            BTreeMap::from([(
                "stores".into(),
                json!({ "default": { "primary": "yes", "profile": "personal" } }),
            )]),
            BTreeMap::from([(
                "stores".into(),
                json!({ "default": { "primary": true, "remote": "no", "profile": "personal" } }),
            )]),
            BTreeMap::from([(
                "stores".into(),
                json!({ "default": { "primary": true, "profile": "bogus" } }),
            )]),
            BTreeMap::from([(
                "stores".into(),
                json!({ "bad/alias": { "primary": true, "profile": "personal" } }),
            )]),
        ];
        for (idx, case) in malformed_cases.iter().enumerate() {
            assert!(
                matches!(classify_turn_store_trust(case), TurnStoreTrust::Malformed { .. }),
                "case {idx} must be Malformed"
            );
            assert_eq!(
                trust_short_circuit_policy(Some(case), None),
                Some(HostPathPolicy::SUPPRESSED),
                "case {idx} must suppress host paths"
            );
        }
    }

    #[test]
    fn trust_short_circuit_shared_execution_and_approval_receipts() {
        let base = BTreeMap::from([
            (
                "turn_store".into(),
                json!({ "origin_alias": "default", "origin_profile": "shared", "origin_uid": "uid-1" }),
            ),
            (
                "stores".into(),
                json!({ "default": { "primary": true, "profile": "shared", "store_uid": "uid-1" } }),
            ),
        ]);
        assert_eq!(
            trust_short_circuit_policy(Some(&base), None),
            Some(HostPathPolicy::SUPPRESSED)
        );

        let now_ms = i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap();
        let mut approved = base.clone();
        approved.insert(
            TRUSTED_SHARED_EXECUTION_APPROVAL.into(),
            json!({
                "verified": true,
                "store_alias": "default",
                "receipt": "rcpt-1",
                "store_uid": "uid-1",
                "expires_at_ms": now_ms + 60_000,
            }),
        );
        assert_eq!(
            trust_short_circuit_policy(Some(&approved), None),
            shared_ui_allowed()
        );
        assert_eq!(
            trust_short_circuit_policy(Some(&approved), Some("DEFAULT")),
            shared_ui_allowed()
        );
        // Cross-store request remains fully suppressed.
        assert_eq!(
            trust_short_circuit_policy(Some(&approved), Some("other")),
            Some(HostPathPolicy::SUPPRESSED)
        );

        // Secondary omitting explicit `primary: true` remains fully suppressed even with opt-in.
        let implicit_primary = BTreeMap::from([
            (
                "turn_store".into(),
                json!({ "origin_alias": "team", "origin_profile": "shared" }),
            ),
            (
                "stores".into(),
                json!({ "team": { "profile": "shared", "shared_execution": true } }),
            ),
        ]);
        assert_eq!(
            trust_short_circuit_policy(Some(&implicit_primary), None),
            Some(HostPathPolicy::SUPPRESSED)
        );

        let bad_receipts = [
            json!({ "verified": false, "store_alias": "default", "receipt": "r" }),
            json!({ "verified": true, "store_alias": "other", "receipt": "r" }),
            json!({ "verified": true, "store_alias": "default", "receipt": "   " }),
            json!({ "verified": true, "store_alias": "default", "receipt": "r", "store_uid": "" }),
            json!({ "verified": true, "store_alias": "default", "receipt": "r", "store_uid": "uid-2" }),
            json!({ "verified": true, "store_alias": "default", "receipt": "r", "store_uid": 7 }),
            json!({ "verified": true, "store_alias": "default", "receipt": "r", "expires_at_ms": now_ms - 1 }),
            json!({ "verified": true, "store_alias": "default", "receipt": "r", "expires_at_ms": "later" }),
        ];
        for (idx, rcpt) in bad_receipts.into_iter().enumerate() {
            let mut t = base.clone();
            t.insert(TRUSTED_SHARED_EXECUTION_APPROVAL.into(), rcpt);
            assert_eq!(
                trust_short_circuit_policy(Some(&t), None),
                Some(HostPathPolicy::SUPPRESSED),
                "bad receipt {idx} must stay suppressed"
            );
        }
    }

    #[test]
    fn transient_ro_open_is_not_cached_and_reload_invalidates_ro_change() {
        use impromptu_core::plugin::HostContext;
        use impromptu_core::state::PrimaryStoreConfigMeta;
        use impromptu_store::tools::DefaultPluginStoreHost;
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Default)]
        struct CountingHost {
            rw_opens: AtomicUsize,
            ro_opens: AtomicUsize,
        }

        impl PluginStoreHost for CountingHost {
            fn in_memory_backend(&self) -> Arc<dyn StoreBackend> {
                DefaultPluginStoreHost.in_memory_backend()
            }

            fn open_from_config(
                &self,
                _target: &StoreTarget,
                _cfg_path: Option<&Path>,
            ) -> Result<Arc<dyn StoreBackend>, String> {
                self.rw_opens.fetch_add(1, Ordering::SeqCst);
                Ok(DefaultPluginStoreHost.in_memory_backend())
            }

            fn open_from_config_with_socket(
                &self,
                target: &StoreTarget,
                cfg_path: Option<&Path>,
                _store_socket: Option<&Path>,
            ) -> Result<Arc<dyn StoreBackend>, String> {
                self.open_from_config(target, cfg_path)
            }

            fn open_primary_read_only(
                &self,
                _alias: &str,
                _target: &StoreTarget,
                _opts: &TurnRouteRequest<'_>,
            ) -> Result<Arc<dyn StoreBackend>, String> {
                self.ro_opens.fetch_add(1, Ordering::SeqCst);
                Ok(DefaultPluginStoreHost.in_memory_backend())
            }

            fn load_primary_store_config(
                &self,
                cfg_path: Option<&Path>,
                primary_target: Option<&StoreTarget>,
            ) -> Result<PrimaryStoreConfigMeta, String> {
                DefaultPluginStoreHost.load_primary_store_config(cfg_path, primary_target)
            }

            fn has_scoped_router(&self, ctx: &Context) -> bool {
                DefaultPluginStoreHost.has_scoped_router(ctx)
            }

            fn resolve_turn_store(
                &self,
                requested_store: Option<&str>,
                inp: Option<&Input>,
                access: StoreAccessKind,
                opts: &TurnRouteRequest<'_>,
            ) -> Result<ResolvedTurnChoice, String> {
                DefaultPluginStoreHost.resolve_turn_store(requested_store, inp, access, opts)
            }
        }

        let tmp = tempfile::TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            "[stores.main]\npath = \"memory\"\nprimary = true\nmode = \"rw\"\n",
        )
        .unwrap();
        let host = Arc::new(CountingHost::default());
        let slot = ViewsStoreSlot::default().with_store_host(Arc::clone(&host) as _);
        let hello = HelloParams {
            rpc_version: RPC_VERSION,
            agent_id: "test".into(),
            host: HostContext {
                principal: Some("human:owner".into()),
                store_target: Some("memory".into()),
                config_path: Some(cfg_path.clone()),
                ..Default::default()
            },
            ..Default::default()
        };
        slot.configure_from_hello(&hello, ViewsGroupFlags::default())
            .unwrap();
        assert_eq!((host.rw_opens.load(Ordering::SeqCst), host.ro_opens.load(Ordering::SeqCst)), (0, 0));

        // Transient RO opens (open_ro=true, cache_ro=false) never populate the cached slot.
        let _ = slot
            .try_get_or_open_inner(StoreAccessKind::Read, true, false, "main", Some(host.as_ref()))
            .unwrap()
            .unwrap();
        assert!(lock_or_recover(&slot.inner).0.is_none());
        let _ = slot
            .try_get_or_open_inner(StoreAccessKind::Read, true, false, "main", Some(host.as_ref()))
            .unwrap()
            .unwrap();
        assert_eq!((host.rw_opens.load(Ordering::SeqCst), host.ro_opens.load(Ordering::SeqCst)), (0, 2));

        // RW open caches; flipping config.toml to mode="ro" + reload_config invalidates it.
        let _ = slot.try_get_or_open().unwrap().unwrap();
        let _ = slot.try_get_or_open().unwrap().unwrap();
        assert_eq!((host.rw_opens.load(Ordering::SeqCst), host.ro_opens.load(Ordering::SeqCst)), (1, 2));

        std::fs::write(
            &cfg_path,
            "[stores.main]\npath = \"memory\"\nprimary = true\nmode = \"ro\"\n",
        )
        .unwrap();
        slot.reload_config(&json!({}), None, ViewsGroupFlags::default())
            .unwrap();
        assert!(lock_or_recover(&slot.inner).0.is_none());
        let _ = slot.try_get_or_open().unwrap().unwrap();
        let _ = slot.try_get_or_open().unwrap().unwrap();
        assert_eq!((host.rw_opens.load(Ordering::SeqCst), host.ro_opens.load(Ordering::SeqCst)), (1, 3));
    }
}
