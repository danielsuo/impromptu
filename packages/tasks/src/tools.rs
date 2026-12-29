//! `TasksTools` (`tasks` agent capability) and OOP `impromptu-tasks` JSON-RPC plugin server
//! (`specs/tasks.md`, `packages/tasks/plugin.toml`).

use crate::config::{
    resolve_group_flags, TaskFreshnessConfig, TasksConfig, TasksGroupFlags,
};
use crate::dag::TaskDag;
use crate::engine::{now_unix_ms, TaskEngine, TaskFreshness};
use crate::migrate::TaskMigrator;
use crate::organize::{TaskOrganizeApplier, TaskOrganizePlanner};
use crate::pulse::{collect_tasks_for_pulse, proposal_pulse_signal};
use crate::review::TaskReviewReq;
use crate::types::{
    TaskCreateReq, TaskDecideReq, TaskGetReq, TaskLinkReq, TaskListReq, TaskMigrateReq,
    TaskMigrateResp, TaskOrganizeReq, TaskReadinessReq, TaskUpdateReq, EVENT_CRON_TICK,
    EVENT_PULSE_COLLECTED, EVENT_PULSE_SIGNAL, EVENT_TASK_GROUPED, EVENT_TASK_PROPOSAL_CREATED,
    METHOD_TASKS_MIGRATE, PULSE_COLLECT_TASKS, TASKS_BIN_NAME, TASK_DAG_NAME, TASK_FRESHNESS_NAME,
    TASK_ORGANIZE_NAME, TASK_PULSE_NAME, PLUGIN_NAME, PLUGIN_VERSION,
};
use impromptu_core::config::{resolve_path, state_dir};
use impromptu_core::pkg::runtime::{
    lookup_config_value, opt_trimmed, parse_config_str, ConfigFormat,
};
use impromptu_core::plugin::{
    core_contract_methods, resolve_named_plugin_group, CallbackDecl, CallbackDelivery,
    CallbackMode, Capability, ConfigReloadParams, ConfigReloadResult, EmitMsg, EventHandleResult,
    EventParams, HelloParams, OnTimeout, PluginBuilder, PluginPeerSlot, StateView,
    ToolCallEnvelope, ToolCallResult, ToolDecl, CORE_PLUGIN_RPC_VERSION, METHOD_CONFIG_RELOAD,
    METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST, PLUGIN_BIN_DIR_ENV,
};
use impromptu_core::rpc::{MethodSpec, RpcError, RpcErrorCode, RPC_CANCEL_METHOD, RPC_METHODS_METHOD};
use impromptu_core::state::{
    check_turn_store_access, is_direct_store_target_syntax, is_effective_multi_user_backend,
    is_memory_target, is_noop_target, is_remote_store_target, normalize_store_arg,
    parse_store_uri_scheme, parse_trusted_stores_map, redact_store_uri,
    redact_uri_passwords_in_text, resolve_alias_caller, socket_backend_matches,
    store_targets_match_with, turn_store_scope_from_trusted, validate_multi_user_principal,
    validate_store_identifier, verify_pinned_store_uid_backend, BridgeStoreBackend, Caller,
    PluginStoreHost, ResolvedTurnChoice, StoreAccessKind, StoreAccessMode, StoreBackend,
    StoreBackendExt, StoreBackendKind, StoreTarget, TurnRouteRequest, DEFAULT_HUMAN_PRINCIPAL,
    DEFAULT_STORE_ALIAS, DEFAULT_STORE_DB_NAME, EVENT_STORE_COMMIT_AFTER,
    EVENT_STORE_COMMIT_BEFORE, PERMISSION_DENIED_PREFIX, STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
};
use impromptu_core::tool::{
    tool_decl_from_func, ContextToolExt, DoorClass, FuncToolExt, OutputTurnExt,
};
use impromptu_core::{lock_or_recover, BoxFut, Context, Event, Func, Input, Output, Plugin, StateFn};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::sync::CancellationToken;

const BRIDGE_CALLER_PRINCIPAL: &str = "agent:plugin.tasks";
const STORE_BRIDGE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Default)]
struct PendingStoreSpec {
    preconfigured: bool,
    opened_read_only: bool,
    opened_bridged: bool,
    target: Option<StoreTarget>,
    target_is_noop: bool,
    cfg_path: Option<PathBuf>,
    config: TasksConfig,
    caller: Caller,
    bridge_can_read: bool,
    bridge_can_write: bool,
}

impl PendingStoreSpec {
    fn same_store_key(&self, other: &Self) -> bool {
        self.target == other.target
            && self.target_is_noop == other.target_is_noop
            && self.cfg_path == other.cfg_path
    }
}

fn non_store_principal(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("store")).then(|| trimmed.to_string())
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
            peer.call(&method, params, Some(STORE_BRIDGE_TIMEOUT), Some(cancel)).await
        })
    })))
}

struct OpenedPrimary {
    engine: Arc<TaskEngine>,
    bridged: bool,
    read_only: bool,
    bridge_can_write: bool,
}

#[derive(Clone, Default)]
pub struct TaskStoreSlot {
    inner: Arc<Mutex<(Option<Arc<TaskEngine>>, PendingStoreSpec)>>,
    store_socket: Option<PathBuf>,
    env: BTreeMap<String, String>,
    store_host: Option<Arc<dyn PluginStoreHost>>,
    peer_slot: Option<PluginPeerSlot>,
}

impl TaskStoreSlot {
    pub fn with_store(store: Arc<dyn StoreBackend>, caller: Caller, config: TasksConfig) -> Self {
        let eng = Arc::new(TaskEngine::new(store));
        Self {
            inner: Arc::new(Mutex::new((
                Some(eng),
                PendingStoreSpec {
                    preconfigured: true,
                    config,
                    caller,
                    ..PendingStoreSpec::default()
                },
            ))),
            store_socket: None,
            env: BTreeMap::new(),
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
            store_socket,
            env: env.clone(),
            store_host: None,
            peer_slot: None,
        }
    }

    /// Injects a host-side [`PluginStoreHost`] for in-process Store opening and multi-store
    /// `turn_store` routing.
    pub fn with_store_host(mut self, host: Arc<dyn PluginStoreHost>) -> Self {
        self.store_host = Some(host);
        self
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

    pub fn is_preconfigured(&self) -> bool {
        lock_or_recover(&self.inner).1.preconfigured
    }

    pub fn override_roles(&self) -> Vec<String> {
        lock_or_recover(&self.inner).1.config.override_roles.clone()
    }

    pub fn configure_from_hello(
        &self,
        params: &HelloParams,
        tasks_enabled: bool,
    ) -> Result<(), String> {
        let cfg = if tasks_enabled {
            let raw_cfg = params
                .group_configs
                .get(PLUGIN_NAME)
                .map(|g| &g.config)
                .filter(|v| !v.is_null() && !v.as_object().is_some_and(|m| m.is_empty()))
                .unwrap_or(&params.config);
            TasksConfig::from_value(raw_cfg)?
        } else {
            TasksConfig::default()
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
        let target = raw_target
            .as_deref()
            .map(parse_store_target_local)
            .transpose()
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        let cfg_path = params
            .host
            .config_path
            .clone()
            .or_else(|| self.env_var("IMP_CONFIG_PATH").map(PathBuf::from));
        let bridge_can_read = params.granted.iter().any(|c| c == Capability::GraphRead.as_str());
        let bridge_can_write = params.granted.iter().any(|c| c == Capability::GraphWrite.as_str());
        let mut g = lock_or_recover(&self.inner);
        let key_changed = g.1.target != target
            || g.1.target_is_noop != target_is_noop
            || g.1.cfg_path != cfg_path
            || g.1.config.store_id != cfg.store_id;
        g.1.target = target;
        g.1.target_is_noop = target_is_noop;
        g.1.cfg_path = cfg_path;
        g.1.config = cfg;
        g.1.caller = caller;
        g.1.bridge_can_read = bridge_can_read;
        g.1.bridge_can_write = bridge_can_write;
        if !g.1.preconfigured && (key_changed || g.1.opened_read_only || g.1.cfg_path.is_some()) {
            g.0 = None;
            g.1.opened_read_only = false;
            g.1.opened_bridged = false;
        }
        Ok(())
    }

    pub fn reload_config(
        &self,
        config: &Value,
        group_cfg: Option<&Value>,
        tasks_enabled: bool,
    ) -> Result<(), String> {
        if !tasks_enabled {
            return Ok(());
        }
        let raw = group_cfg
            .filter(|v| !v.is_null() && !v.as_object().is_some_and(|m| m.is_empty()))
            .unwrap_or(config);
        let next_cfg = TasksConfig::from_value(raw)?;
        let mut g = lock_or_recover(&self.inner);
        let store_id_changed = g.1.config.store_id != next_cfg.store_id;
        g.1.config = next_cfg;
        if !g.1.preconfigured
            && (store_id_changed || g.1.opened_read_only || g.1.cfg_path.is_some())
        {
            g.0 = None;
            g.1.opened_read_only = false;
            g.1.opened_bridged = false;
        }
        Ok(())
    }

    pub fn current_config_and_caller(&self) -> (TasksConfig, Caller) {
        let g = lock_or_recover(&self.inner);
        (g.1.config.clone(), g.1.caller.clone())
    }

    pub fn try_get_or_open(&self) -> Result<Option<Arc<TaskEngine>>, String> {
        Ok(self.try_get_or_open_primary(StoreAccessKind::Read)?.map(|o| o.engine))
    }

    fn try_get_or_open_primary(
        &self,
        access: StoreAccessKind,
    ) -> Result<Option<OpenedPrimary>, String> {
        let spec = {
            let g = lock_or_recover(&self.inner);
            if g.0.is_none() && g.1.target.is_none() {
                return Ok(None);
            }
            g.1.clone()
        };
        if !spec.preconfigured && self.store_host.is_none() && spec.target_is_noop {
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
        let Some((engine, bridged)) = self.try_get_or_open_inner(
            self.store_host.as_deref(),
            alias,
            access,
            meta.read_only,
        )?
        else {
            return Ok(None);
        };
        verify_pinned_uids(&meta.pinned_uids, engine.store.as_ref())?;
        Ok(Some(OpenedPrimary {
            engine,
            bridged,
            read_only: meta.read_only,
            bridge_can_write: spec.bridge_can_write,
        }))
    }

    fn try_get_or_open_inner(
        &self,
        host: Option<&dyn PluginStoreHost>,
        alias: &str,
        access: StoreAccessKind,
        open_ro: bool,
    ) -> Result<Option<(Arc<TaskEngine>, bool)>, String> {
        let (cached, spec) = {
            let g = lock_or_recover(&self.inner);
            (g.0.clone(), g.1.clone())
        };
        if spec.preconfigured {
            return Ok(cached.map(|eng| (eng, false)));
        }
        let Some(ref target) = spec.target else {
            return Ok(None);
        };
        if let Some(host) = host {
            if let Some(eng) =
                cached.filter(|_| !spec.opened_bridged && (open_ro || !spec.opened_read_only))
            {
                return Ok(Some((eng, false)));
            }
            let sock_backend = self.env_var(STORE_SOCKET_BACKEND_ENV);
            let (store, opened_ro) = open_host_store_with(
                host,
                HostOpenCtx {
                    alias,
                    target,
                    read_only: open_ro,
                    spec: &spec,
                    socket_override: self.store_socket.as_deref(),
                    env_socket_backend: sock_backend.as_deref(),
                    label: "tasks store open",
                },
            )?;
            let eng = Arc::new(TaskEngine::new(store));
            let mut g = lock_or_recover(&self.inner);
            if g.1.same_store_key(&spec) {
                if let Some(existing) = g
                    .0
                    .as_ref()
                    .filter(|_| !g.1.opened_bridged && (open_ro || !g.1.opened_read_only))
                {
                    return Ok(Some((Arc::clone(existing), false)));
                }
                g.0 = Some(Arc::clone(&eng));
                g.1.opened_read_only = opened_ro;
                g.1.opened_bridged = false;
            }
            return Ok(Some((eng, false)));
        }

        if spec.target_is_noop {
            return Ok(None);
        }
        match access {
            StoreAccessKind::Read if !spec.bridge_can_read => {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}tasks Store bridge requires capability '{}'",
                    Capability::GraphRead.as_str()
                ));
            }
            StoreAccessKind::Write if !spec.bridge_can_write => {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}tasks Store bridge requires capability '{}'",
                    Capability::GraphWrite.as_str()
                ));
            }
            _ => {}
        }
        if let Some(eng) = cached.filter(|_| spec.opened_bridged) {
            return Ok(Some((eng, true)));
        }
        let peer_slot = self
            .peer_slot
            .clone()
            .ok_or_else(|| "tasks Store bridge peer unavailable".to_string())?;
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|e| format!("tasks Store bridge runtime unavailable: {e}"))?;
        let eng = Arc::new(TaskEngine::new(build_bridge_store_backend(peer_slot, handle)));
        let mut g = lock_or_recover(&self.inner);
        if g.1.same_store_key(&spec) {
            if let Some(existing) = g.0.as_ref().filter(|_| g.1.opened_bridged) {
                return Ok(Some((Arc::clone(existing), true)));
            }
            g.0 = Some(Arc::clone(&eng));
            g.1.opened_read_only = false;
            g.1.opened_bridged = true;
        }
        Ok(Some((eng, true)))
    }

    pub fn engine_for_store(&self, requested_store: Option<&str>) -> Result<Arc<TaskEngine>, String> {
        Ok(self.engine_for_host_rpc(requested_store, StoreAccessKind::Write)?.0)
    }

    fn engine_for_host_rpc(
        &self,
        requested_store: Option<&str>,
        access: StoreAccessKind,
    ) -> Result<(Arc<TaskEngine>, bool), String> {
        self.engine_for_host_rpc_with_host(self.store_host.as_deref(), requested_store, access)
    }

    fn engine_for_host_rpc_with_host(
        &self,
        host: Option<&dyn PluginStoreHost>,
        requested_store: Option<&str>,
        access: StoreAccessKind,
    ) -> Result<(Arc<TaskEngine>, bool), String> {
        let spec = lock_or_recover(&self.inner).1.clone();
        let explicit_req = requested_store.map(str::trim).filter(|s| !s.is_empty());
        let effective = explicit_req.or_else(|| {
            spec.config
                .store_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
        let resolved = if explicit_req.is_none() && spec.preconfigured && spec.cfg_path.is_none() {
            HostStoreTarget::Primary(HostStoreMeta::default())
        } else {
            match resolve_host_store_target(
                effective,
                spec.cfg_path.as_deref(),
                spec.target.as_ref(),
                spec.preconfigured,
            ) {
                Ok(r) => r,
                Err(e)
                    if host.is_none()
                        && effective.is_some()
                        && e.starts_with("unknown store alias ") =>
                {
                    let raw = effective.unwrap_or(DEFAULT_STORE_ALIAS);
                    return Err(format!(
                        "{PERMISSION_DENIED_PREFIX}explicit store '{}' requires a host-injected PluginStoreHost",
                        redact_store_uri(raw)
                    ));
                }
                Err(e) => return Err(e),
            }
        };
        match resolved {
            HostStoreTarget::Primary(meta) => {
                let alias = meta.alias.as_deref().unwrap_or(DEFAULT_STORE_ALIAS);
                if access == StoreAccessKind::Write && meta.read_only {
                    return Err(ro_deny_msg(alias));
                }
                let (eng, bridged) = self.require_primary(host, alias, access, meta.read_only)?;
                verify_pinned_uids(&meta.pinned_uids, eng.store.as_ref())?;
                Ok((eng, bridged))
            }
            HostStoreTarget::Open(target, meta) => {
                let raw = effective.unwrap_or(DEFAULT_STORE_ALIAS);
                let alias = meta.alias.as_deref().unwrap_or(raw);
                if access == StoreAccessKind::Write && meta.read_only {
                    return Err(ro_deny_msg(alias));
                }
                let Some(host) = host else {
                    if meta.is_primary_alias
                        && !is_direct_store_target_syntax(raw)
                        && spec.target.as_ref().is_none_or(|pt| store_targets_match(pt, &target))
                    {
                        let (eng, bridged) =
                            self.require_primary(None, alias, access, meta.read_only)?;
                        verify_pinned_uids(&meta.pinned_uids, eng.store.as_ref())?;
                        return Ok((eng, bridged));
                    }
                    return Err(format!(
                        "{PERMISSION_DENIED_PREFIX}explicit store '{}' requires a host-injected PluginStoreHost",
                        redact_store_uri(raw)
                    ));
                };
                let sock_backend = self.env_var(STORE_SOCKET_BACKEND_ENV);
                let label = format!("tasks store open '{}'", redact_store_uri(raw));
                let (store, _) = open_host_store_with(
                    host,
                    HostOpenCtx {
                        alias,
                        target: &target,
                        read_only: meta.read_only,
                        spec: &spec,
                        socket_override: self.store_socket.as_deref(),
                        env_socket_backend: sock_backend.as_deref(),
                        label: &label,
                    },
                )?;
                verify_pinned_uids(&meta.pinned_uids, store.as_ref())?;
                Ok((Arc::new(TaskEngine::new(store)), false))
            }
        }
    }

    fn require_primary(
        &self,
        host: Option<&dyn PluginStoreHost>,
        alias: &str,
        access: StoreAccessKind,
        open_ro: bool,
    ) -> Result<(Arc<TaskEngine>, bool), String> {
        self.try_get_or_open_inner(host, alias, access, open_ro)?.ok_or_else(|| {
            "tasks plugin requires a Store target (IMP_STORE_TARGET / host.store_target)".into()
        })
    }

    /// Resolves `(TaskEngine, Caller)` for a tool call under `TurnStoreScope` and per-alias
    /// `trusted["stores"]` / `StoreRouter` bindings without mutating caller `args`.
    pub fn engine_for_turn(
        &self,
        requested_store: Option<&str>,
        inp: Option<&Input>,
        access: StoreAccessKind,
    ) -> Result<(Arc<TaskEngine>, Caller), String> {
        let spec = lock_or_recover(&self.inner).1.clone();
        let ctx = inp.and_then(|i| i.ctx.as_deref());
        let ctx_host = if self.store_host.is_none() {
            ctx.and_then(|c| c.extensions.get::<Arc<dyn PluginStoreHost>>())
        } else {
            None
        };
        let host = self.store_host.as_deref().or_else(|| ctx_host.as_deref().map(Arc::as_ref));
        if let Some(host) = host {
            let opts = TurnRouteRequest {
                label: PLUGIN_NAME,
                cfg_path: spec.cfg_path.as_deref(),
                primary_target: spec.target.as_ref(),
                primary_socket: self.store_socket.as_deref(),
                cfg_store_id: spec.config.store_id.as_deref(),
                preconfigured: spec.preconfigured,
                fallback_caller: &spec.caller,
            };
            return match host.resolve_turn_store(requested_store, inp, access, &opts)? {
                ResolvedTurnChoice::Primary { alias, caller, pinned_uid, write_deny, .. } => {
                    let (eng, _) =
                        self.require_primary(Some(host), &alias, access, write_deny.is_some())?;
                    if let Some(uid) = pinned_uid.as_deref() {
                        verify_pinned_store_uid_backend(&alias, eng.store.as_ref(), uid)
                            .map_err(|e| redact_uri_passwords_in_text(&e))?;
                    }
                    Ok((eng, caller))
                }
                ResolvedTurnChoice::HostDirect { raw, caller } => {
                    let (eng, _) =
                        self.engine_for_host_rpc_with_host(Some(host), Some(&raw), access)?;
                    Ok((eng, caller))
                }
                ResolvedTurnChoice::Opened { backend, caller, .. } => {
                    Ok((Arc::new(TaskEngine::new(backend)), caller))
                }
            };
        }

        let trusted_arc = ctx.map(|c| c.trusted());
        let trusted = trusted_arc.as_deref();
        let scope = trusted.map(turn_store_scope_from_trusted).transpose()?.flatten();
        let trusted_stores = parse_trusted_stores_map(trusted, scope.is_some())?;
        if scope.is_some() || trusted_stores.is_some() {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}turn-scoped store routing requires a host-injected PluginStoreHost"
            ));
        }
        let explicit_alias = requested_store.map(normalize_store_arg).transpose()?;
        let effective = explicit_alias.or_else(|| {
            spec.config
                .store_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
        let meta = if explicit_alias.is_none() && spec.preconfigured && spec.cfg_path.is_none() {
            HostStoreMeta::default()
        } else {
            match resolve_host_store_target(
                effective,
                spec.cfg_path.as_deref(),
                spec.target.as_ref(),
                spec.preconfigured,
            ) {
                Ok(HostStoreTarget::Primary(m)) => m,
                Ok(HostStoreTarget::Open(target, m))
                    if m.is_primary_alias
                        && effective.is_some_and(|r| !is_direct_store_target_syntax(r))
                        && spec
                            .target
                            .as_ref()
                            .is_none_or(|pt| store_targets_match(pt, &target)) =>
                {
                    m
                }
                Ok(HostStoreTarget::Open(_, _)) => {
                    let raw = effective.unwrap_or(DEFAULT_STORE_ALIAS);
                    return Err(format!(
                        "{PERMISSION_DENIED_PREFIX}explicit store '{}' requires a host-injected PluginStoreHost",
                        redact_store_uri(raw)
                    ));
                }
                Err(e) if effective.is_some() && e.starts_with("unknown store alias ") => {
                    let raw = effective.unwrap_or(DEFAULT_STORE_ALIAS);
                    return Err(format!(
                        "{PERMISSION_DENIED_PREFIX}explicit store '{}' requires a host-injected PluginStoreHost",
                        redact_store_uri(raw)
                    ));
                }
                Err(e) => return Err(e),
            }
        };
        let alias = meta.alias.as_deref().unwrap_or(DEFAULT_STORE_ALIAS);
        check_turn_store_access(alias, None, trusted, meta.read_only, access)?;
        let (eng, bridged) = self.require_primary(None, alias, access, meta.read_only)?;
        verify_pinned_uids(&meta.pinned_uids, eng.store.as_ref())?;
        let caller = if bridged {
            Caller::raw(BRIDGE_CALLER_PRINCIPAL)
        } else {
            resolve_alias_caller(trusted, alias, true, &spec.caller, None)?
        };
        Ok((eng, caller))
    }
}

/// Classifies a `task_*` tool name as read or write, defaulting unknown or mutating tools to
/// [`StoreAccessKind::Write`].
pub fn task_tool_access_kind(name: &str) -> StoreAccessKind {
    match name {
        "task_get" | "task_list" | "task_readiness" => {
            StoreAccessKind::from_door(DoorClass::Read)
        }
        _ => StoreAccessKind::Write,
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

struct HostOpenCtx<'a> {
    alias: &'a str,
    target: &'a StoreTarget,
    read_only: bool,
    spec: &'a PendingStoreSpec,
    socket_override: Option<&'a Path>,
    env_socket_backend: Option<&'a str>,
    label: &'a str,
}

fn open_host_store_with(
    host: &dyn PluginStoreHost,
    req: HostOpenCtx<'_>,
) -> Result<(Arc<dyn StoreBackend>, bool), String> {
    let fmt_err = |e: String| {
        let scrubbed = redact_uri_passwords_in_text(&e);
        if scrubbed.starts_with(PERMISSION_DENIED_PREFIX) {
            scrubbed
        } else {
            format!("{}: {scrubbed}", req.label)
        }
    };
    if req.read_only {
        let env_mem_sock = if matches!(req.target, StoreTarget::Memory)
            && req.socket_override.is_none()
            && socket_backend_matches(&StoreBackendKind::Sqlite, req.env_socket_backend)
        {
            std::env::var(STORE_SOCKET_ENV)
                .ok()
                .and_then(|v| opt_trimmed(Some(&v)))
                .map(PathBuf::from)
        } else {
            None
        };
        let opts = TurnRouteRequest {
            label: PLUGIN_NAME,
            cfg_path: req.spec.cfg_path.as_deref(),
            primary_target: req.spec.target.as_ref().or(Some(req.target)),
            primary_socket: req.socket_override.or(env_mem_sock.as_deref()),
            cfg_store_id: req.spec.config.store_id.as_deref(),
            preconfigured: req.spec.preconfigured,
            fallback_caller: &req.spec.caller,
        };
        let backend = host
            .open_primary_read_only(req.alias, req.target, &opts)
            .map_err(fmt_err)?;
        let opened_ro = match req.target {
            StoreTarget::Sqlite(p) => {
                let raw = p.to_string_lossy();
                !is_noop_target(&raw) && !is_memory_target(&raw)
            }
            StoreTarget::Memory => opts.primary_socket.is_some(),
            StoreTarget::Uri(_) => false,
        };
        return Ok((backend, opened_ro));
    }
    host.open_from_config_with_socket(
        req.target,
        req.spec.cfg_path.as_deref(),
        req.socket_override,
    )
    .map(|b| (b, false))
    .map_err(fmt_err)
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ConfigStoreSection {
    backend: Option<String>,
    path: Option<String>,
    attachments: Vec<ConfigStoreAttachment>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct ConfigStoreAttachment {
    alias: String,
    path: Option<String>,
    mode: StoreAccessMode,
    primary: bool,
    store_uid: Option<String>,
}

fn parse_stores_value(raw: &Value) -> Result<Vec<ConfigStoreAttachment>, String> {
    match raw {
        Value::Null => Ok(Vec::new()),
        Value::Array(arr) => arr
            .iter()
            .map(|v| {
                let mut att: ConfigStoreAttachment = serde_json::from_value(v.clone())
                    .map_err(|e| format!("invalid [[stores]] entry: {e}"))?;
                att.alias = validate_store_identifier("store alias", &att.alias)?;
                Ok(att)
            })
            .collect(),
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| {
                let alias = validate_store_identifier("store alias", k)?;
                let mut att: ConfigStoreAttachment = serde_json::from_value(v.clone())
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

fn default_store_db_path() -> PathBuf {
    state_dir().join(DEFAULT_STORE_DB_NAME)
}

fn load_config_attachments_local(
    cfg_path: Option<&Path>,
    primary_target: Option<&StoreTarget>,
    preconfigured: bool,
) -> Result<Vec<ConfigStoreAttachment>, String> {
    let Some(cp) = cfg_path.filter(|p| p.exists()) else {
        return Ok(Vec::new());
    };
    let root = load_config_json(cp).map_err(|e| redact_uri_passwords_in_text(&e))?;
    let mut cfg: ConfigStoreSection = match lookup_config_value(&root, "store") {
        None | Some(Value::Null) => ConfigStoreSection::default(),
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
            redact_uri_passwords_in_text(&format!("invalid [store] in {}: {e}", cp.display()))
        })?,
    };
    for att in &mut cfg.attachments {
        att.alias = validate_store_identifier("store alias", &att.alias)
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
    }
    if let Some(raw_stores) = lookup_config_value(&root, "stores") {
        let extra = parse_stores_value(raw_stores).map_err(|e| redact_uri_passwords_in_text(&e))?;
        cfg.attachments.extend(extra);
    }
    let backend = match opt_trimmed(cfg.backend.as_deref()) {
        Some(b) => StoreBackendKind::parse(&b).map_err(|e| redact_uri_passwords_in_text(&e))?,
        None => StoreBackendKind::Sqlite,
    };
    let mut single_path = opt_trimmed(cfg.path.as_deref());
    if cfg.attachments.is_empty() {
        if primary_target.is_some() || preconfigured {
            return Ok(Vec::new());
        }
        if let Some(p) = single_path {
            return Ok(vec![ConfigStoreAttachment {
                alias: DEFAULT_STORE_ALIAS.to_string(),
                path: Some(p),
                mode: StoreAccessMode::Rw,
                primary: true,
                store_uid: None,
            }]);
        }
        return Ok(Vec::new());
    }
    if single_path.is_none() && matches!(backend, StoreBackendKind::Plugin(_)) {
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
                single_path = Some(raw_u.clone());
            }
        }
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(cfg.attachments.len() + usize::from(single_path.is_some()));
    if let Some(p) = single_path {
        seen.insert(DEFAULT_STORE_ALIAS.to_ascii_lowercase());
        out.push(ConfigStoreAttachment {
            alias: DEFAULT_STORE_ALIAS.to_string(),
            path: Some(p),
            mode: StoreAccessMode::Rw,
            primary: false,
            store_uid: None,
        });
    }
    for att in cfg.attachments {
        if !seen.insert(att.alias.to_ascii_lowercase()) {
            return Err(format!("duplicate store alias '{}'", att.alias));
        }
        if opt_trimmed(att.path.as_deref()).is_none() {
            return Err(format!("store attachment '{}' requires a valid path", att.alias));
        }
        out.push(att);
    }
    if out.iter().filter(|a| a.primary).count() > 1 {
        return Err("at most one store attachment may set primary = true".into());
    }
    Ok(out)
}

#[derive(Default)]
struct HostStoreMeta {
    read_only: bool,
    is_primary_alias: bool,
    pinned_uids: Vec<(String, String)>,
    alias: Option<String>,
}

impl HostStoreMeta {
    fn from_matches(matches: &[&ConfigStoreAttachment], primary_alias: Option<&str>) -> Self {
        let is_pri =
            |a: &ConfigStoreAttachment| a.primary || Some(a.alias.as_str()) == primary_alias;
        let read_only = matches.iter().any(|a| a.mode.is_read_only());
        let is_primary_alias = matches.len() == 1 && is_pri(matches[0]);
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
        Self { read_only, is_primary_alias, pinned_uids, alias }
    }
}

enum HostStoreTarget {
    Primary(HostStoreMeta),
    Open(StoreTarget, HostStoreMeta),
}

fn parse_store_target_local(raw: &str) -> Result<StoreTarget, String> {
    StoreTarget::parse_with(raw, |p| resolve_path(p).unwrap_or_else(|| PathBuf::from(p)))
}

fn parse_host_target(raw: Option<&str>, cfg_path: Option<&Path>) -> Result<StoreTarget, String> {
    let resolved = if let Some(raw) = raw {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("--store must not be empty".into());
        }
        if is_memory_target(trimmed) {
            "memory".to_string()
        } else if is_remote_store_target(trimmed) {
            trimmed.to_string()
        } else {
            resolve_path(trimmed)
                .map(|pb| pb.to_string_lossy().into_owned())
                .unwrap_or_else(|| trimmed.to_string())
        }
    } else {
        let atts = load_config_attachments_local(cfg_path, None, false)?;
        atts.iter()
            .find(|a| a.primary)
            .or_else(|| atts.first())
            .and_then(|a| opt_trimmed(a.path.as_deref()))
            .unwrap_or_else(|| default_store_db_path().to_string_lossy().into_owned())
    };
    parse_store_target_local(&resolved).map_err(|e| redact_uri_passwords_in_text(&e))
}

fn store_targets_match(a: &StoreTarget, b: &StoreTarget) -> bool {
    store_targets_match_with(a, b, |p| std::fs::canonicalize(p).ok())
}

fn matching_attachments<'a>(
    atts: &'a [ConfigStoreAttachment],
    target: &StoreTarget,
    cfg_path: Option<&Path>,
) -> Result<Vec<&'a ConfigStoreAttachment>, String> {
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
    let atts = load_config_attachments_local(cfg_path, primary_target, preconfigured)?;
    let primary_att = atts.iter().find(|a| a.primary).or_else(|| atts.first());
    let primary_alias = primary_att.map(|a| a.alias.as_str());
    let Some(raw) = raw else {
        if atts.is_empty() {
            return Ok(HostStoreTarget::Primary(HostStoreMeta::default()));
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
        let meta = primary_att.map_or_else(HostStoreMeta::default, |att| {
            HostStoreMeta::from_matches(&[att], primary_alias)
        });
        return Ok(HostStoreTarget::Primary(meta));
    };
    if atts.is_empty() && raw.eq_ignore_ascii_case(DEFAULT_STORE_ALIAS) {
        return Ok(HostStoreTarget::Primary(HostStoreMeta::default()));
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
        let meta = if !hits.is_empty() {
            HostStoreMeta::from_matches(&hits, primary_alias)
        } else if primary_target.is_some_and(|pt| store_targets_match(pt, &target)) {
            match primary_att.filter(|a| opt_trimmed(a.path.as_deref()).is_none()) {
                Some(att) => HostStoreMeta::from_matches(&[att], primary_alias),
                None => HostStoreMeta::default(),
            }
        } else {
            HostStoreMeta::default()
        };
        return Ok(HostStoreTarget::Open(target, meta));
    }
    let scrubbed = redact_uri_passwords_in_text(raw);
    Err(format!(
        "unknown store alias '{scrubbed}': configure [stores.{scrubbed}] in config.toml"
    ))
}

async fn run_blocking_task<F>(f: F) -> Result<Output, String>
where
    F: FnOnce() -> Result<Output, String> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("tasks worker join: {e}"))?
}

pub fn build_task_tools(slot: &TaskStoreSlot) -> Vec<Func> {
    let s_create = slot.clone();
    let t_create = Func::tool_typed_with_door(
        "task_create",
        "Create a task node with optional parent_id (subtask_of), depends_on prerequisites, and derived_from origin message provenance.",
        DoorClass::TwoWay,
        move |req: TaskCreateReq, inp: Input| {
            let slot = s_create.clone();
            run_blocking_task(move || {
                let (eng, caller) = slot.engine_for_turn(
                    req.store.as_deref(),
                    Some(&inp),
                    task_tool_access_kind("task_create"),
                )?;
                let resp = eng.create(&caller, req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            })
        },
    );

    let s_update = slot.clone();
    let t_update = Func::tool_typed_with_door(
        "task_update",
        "CAS-guarded update of a task node (claim_if_unassigned, quiet active_form/steps updates, add_origins/remove_origins, vendor-neutral pending_change/submitted_change).",
        DoorClass::TwoWay,
        move |req: TaskUpdateReq, inp: Input| {
            let slot = s_update.clone();
            run_blocking_task(move || {
                let (eng, caller) = slot.engine_for_turn(
                    req.store.as_deref(),
                    Some(&inp),
                    task_tool_access_kind("task_update"),
                )?;
                let (cfg, _) = slot.current_config_and_caller();
                let resp = eng.update(&caller, &cfg, req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            })
        },
    );

    let s_get = slot.clone();
    let t_get = Func::tool_typed_with_door(
        "task_get",
        "Fetch a single task with rollup, children, readiness, derived_from provenance, and optional timeline.",
        DoorClass::Read,
        move |req: TaskGetReq, inp: Input| {
            let slot = s_get.clone();
            run_blocking_task(move || {
                let (eng, _) = slot.engine_for_turn(
                    req.store.as_deref(),
                    Some(&inp),
                    task_tool_access_kind("task_get"),
                )?;
                let resp = eng.get(req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            })
        },
    );

    let s_list = slot.clone();
    let t_list = Func::tool_typed_with_door(
        "task_list",
        "List tasks for attention or global views using NodeTagEntries pagination and configurable badge evaluation.",
        DoorClass::Read,
        move |req: TaskListReq, inp: Input| {
            let slot = s_list.clone();
            run_blocking_task(move || {
                let (eng, _) = slot.engine_for_turn(
                    req.store.as_deref(),
                    Some(&inp),
                    task_tool_access_kind("task_list"),
                )?;
                let resp = eng.list(req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            })
        },
    );

    let s_link = slot.clone();
    let t_link = Func::tool_typed_with_door(
        "task_link",
        "Atomically CAS-reparent/ungroup a task (with sticky parent_lock) or update depends_on, derived_from, and relates_to edges.",
        DoorClass::TwoWay,
        move |req: TaskLinkReq, inp: Input| {
            let slot = s_link.clone();
            run_blocking_task(move || {
                let (eng, caller) = slot.engine_for_turn(
                    req.store.as_deref(),
                    Some(&inp),
                    task_tool_access_kind("task_link"),
                )?;
                let resp = eng.link(&caller, req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            })
        },
    );

    let s_decide = slot.clone();
    let t_decide = Func::tool_typed_with_door(
        "task_decide",
        "Open or resolve a blocking decision on a task, emitting a canonical Decision inbox node (via decision_packet or question/why_blocked/options) and syncing decision_history.",
        DoorClass::TwoWay,
        move |req: TaskDecideReq, inp: Input| {
            let slot = s_decide.clone();
            run_blocking_task(move || {
                let (eng, caller) = slot.engine_for_turn(
                    req.store.as_deref(),
                    Some(&inp),
                    task_tool_access_kind("task_decide"),
                )?;
                let resp = eng.decide(&caller, req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            })
        },
    );

    let s_organize = slot.clone();
    let t_organize = Func::tool_typed_with_door(
        "task_organize",
        "Run hybrid bottom-up clustering (with dry_run) or accept/dismiss a pending task_proposal.",
        DoorClass::TwoWay,
        move |req: TaskOrganizeReq, inp: Input| {
            let slot = s_organize.clone();
            run_blocking_task(move || {
                let (eng, caller) = slot.engine_for_turn(
                    req.store.as_deref(),
                    Some(&inp),
                    task_tool_access_kind("task_organize"),
                )?;
                let (cfg, _) = slot.current_config_and_caller();
                let resp = TaskOrganizeApplier::handle_tool(eng.store.as_ref(), &caller, &cfg.organize, req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            })
        },
    );

    let s_readiness = slot.clone();
    let t_readiness = Func::tool_typed_with_door(
        "task_readiness",
        "Compute own and inherited ancestor depends_on readiness plus transitive unblocks_count for a task.",
        DoorClass::Read,
        move |req: TaskReadinessReq, inp: Input| {
            let slot = s_readiness.clone();
            run_blocking_task(move || {
                let (eng, _) = slot.engine_for_turn(
                    req.store.as_deref(),
                    Some(&inp),
                    task_tool_access_kind("task_readiness"),
                )?;
                let resp = eng.readiness(req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            })
        },
    );

    let s_migrate = slot.clone();
    let t_migrate = Func::tool_typed_with_door(
        "task_migrate",
        "Idempotently migrate legacy task/goal nodes, auto-wrappers, step_of/blocks edges, and container rollups to canonical tasks.",
        DoorClass::TwoWay,
        move |req: TaskMigrateReq, inp: Input| {
            let slot = s_migrate.clone();
            run_blocking_task(move || {
                let (eng, caller) = slot.engine_for_turn(
                    req.store.as_deref(),
                    Some(&inp),
                    task_tool_access_kind("task_migrate"),
                )?;
                let resp = TaskMigrator::migrate(eng.store.as_ref(), &caller, req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            })
        },
    );

    let s_review = slot.clone();
    let t_review = Func::tool_typed_with_door(
        "task_review",
        "Atomically record a typed review node and approves/requests_changes edge on a task (enforcing self-approval veto, prior opposite-verdict retraction, and quorum promotion).",
        DoorClass::TwoWay,
        move |req: TaskReviewReq, inp: Input| {
            let slot = s_review.clone();
            run_blocking_task(move || {
                let (eng, caller) = slot.engine_for_turn(
                    req.store.as_deref(),
                    Some(&inp),
                    task_tool_access_kind("task_review"),
                )?;
                let resp = eng.review(&caller, req)?;
                Ok(Output {
                    value: serde_json::to_value(&resp).map_err(|e| e.to_string())?,
                    ..Output::default()
                })
            })
        },
    );

    vec![
        t_create,
        t_update,
        t_get,
        t_list,
        t_review,
        t_link,
        t_decide,
        t_organize,
        t_readiness,
        t_migrate,
    ]
}

fn is_legacy_overlap_crud_tool(name: &str) -> bool {
    matches!(name, "task_create" | "task_update" | "task_get" | "task_list" | "task_review")
}

/// Canonical `Tasks` `Plugin` registering `task_*` tools (gating `task_create`/`task_update`/
/// `task_get`/`task_list` via `config.expose_task_crud` to avoid overlap with legacy
/// `packages/swarm` / board tools until M3 cutover).
#[derive(Clone)]
pub struct Tasks {
    pub config: TasksConfig,
    pub slot: TaskStoreSlot,
    pub pulse_enabled: bool,
}

pub type TasksTools = Tasks;

impl Tasks {
    pub fn with_store(store: Arc<dyn StoreBackend>, caller: Caller, config: TasksConfig) -> Self {
        Self {
            slot: TaskStoreSlot::with_store(store, caller, config.clone()),
            config,
            pulse_enabled: false,
        }
    }

    pub fn with_store_host(mut self, host: Arc<dyn PluginStoreHost>) -> Self {
        self.slot = self.slot.with_store_host(host);
        self
    }

    pub fn with_pulse(mut self, enabled: bool) -> Self {
        self.pulse_enabled = enabled;
        self
    }
}

fn pulse_store_hint(payload: &Value) -> Result<Option<&str>, String> {
    match payload.pointer("/config/store") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(format!(
            "invalid {PULSE_COLLECT_TASKS} request: config.store must be a string"
        )),
    }
}

fn build_pulse_collect_func(slot: &TaskStoreSlot) -> Func {
    let slot = slot.clone();
    Func::on(PULSE_COLLECT_TASKS, [PULSE_COLLECT_TASKS], move |inp: Input, _| {
        let slot = slot.clone();
        run_blocking_task(move || {
            let store_hint = pulse_store_hint(&inp.event.payload)?;
            let (eng, _) = slot.engine_for_turn(store_hint, Some(&inp), StoreAccessKind::Read)?;
            let val = collect_tasks_for_pulse(eng.store.as_ref(), &inp.event.payload, now_unix_ms())?;
            Ok(Output {
                value: val,
                ..Output::default()
            })
        })
    })
    .with_door(DoorClass::Read)
    .with_meta_field("plugin", json!(PLUGIN_NAME))
}

impl Plugin for Tasks {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.config.enabled {
            return Ok(());
        }
        for tool in build_task_tools(&self.slot) {
            if !self.config.expose_task_crud && is_legacy_overlap_crud_tool(&tool.name) {
                continue;
            }
            ctx.tool(tool);
        }
        if self.pulse_enabled {
            ctx.func(build_pulse_collect_func(&self.slot));
        }
        Ok(())
    }
}

fn to_emit_msgs(events: Vec<Event>) -> Vec<EmitMsg> {
    events
        .into_iter()
        .map(|em| {
            let targets = em
                .meta
                .get("targets")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            EmitMsg {
                kind: em.kind,
                payload: em.payload,
                parts: Vec::new(),
                priority: em.priority,
                targets,
            }
        })
        .collect()
}

fn state_fn_from_peer(peer: PluginPeerSlot) -> StateFn {
    Arc::new(move |key: String| -> BoxFut<Result<Option<Value>, String>> {
        let peer = peer.clone();
        Box::pin(async move { peer.state_get(&key).await.map_err(|e| e.to_string()) })
    })
}

fn parse_freshness_cfg(
    _params_cfg: &Value,
    group_configs: &BTreeMap<String, Value>,
) -> Result<TaskFreshnessConfig, String> {
    if let Some(v) = group_configs.get(TASK_FRESHNESS_NAME).filter(|v| !v.is_null()) {
        TaskFreshnessConfig::from_value(v)
    } else {
        Ok(TaskFreshnessConfig::default())
    }
}

fn filter_callbacks(all: &[CallbackDecl], flags: &TasksGroupFlags) -> Vec<CallbackDecl> {
    let need_cron = flags.organize_enabled || flags.freshness_enabled;
    all.iter()
        .filter(|cb| match cb.pattern.as_str() {
            EVENT_STORE_COMMIT_BEFORE | EVENT_STORE_COMMIT_AFTER => flags.dag_enabled,
            EVENT_CRON_TICK => need_cron,
            PULSE_COLLECT_TASKS => flags.tasks_enabled && flags.pulse_enabled,
            _ => true,
        })
        .cloned()
        .collect()
}

async fn invoke_task_tool(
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
    let mut ctx = Context::default();
    ctx.cancel = cancel;
    if !env.trusted.is_empty() {
        ctx.set_trusted_map(Arc::new(env.trusted));
    }
    let inp = Input::new(env.name, Event::new("tool.call", env.args), env.turn)
        .with_ctx(Arc::new(ctx));
    let state_fn: StateFn = Arc::new(move |key: String| -> BoxFut<Result<Option<Value>, String>> {
        let peer_slot = peer_slot.clone();
        Box::pin(async move { peer_slot.state_get(key).await.map_err(|e| e.message) })
    });
    let out = func
        .invoke(inp, Some(state_fn))
        .await
        .map_err(|e| {
            let code = if e.starts_with(PERMISSION_DENIED_PREFIX)
                || e.starts_with("PermissionDenied:")
            {
                RpcErrorCode::Forbidden
            } else {
                RpcErrorCode::InternalError
            };
            RpcError::new(code, e)
        })?;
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

pub fn build_plugin_from_slot(mut slot: TaskStoreSlot) -> PluginBuilder {
    let peer_slot = PluginPeerSlot::default();
    slot.peer_slot = Some(peer_slot.clone());
    let flags_state = Arc::new(Mutex::new(TasksGroupFlags::default()));
    let freshness_state = Arc::new(RwLock::new(TaskFreshness::new(
        TaskFreshnessConfig::default(),
        None,
    )));

    let before_cb = CallbackDecl {
        pattern: EVENT_STORE_COMMIT_BEFORE.to_string(),
        mode: CallbackMode::Blocking,
        priority: 10,
        on_timeout: OnTimeout::FailClosed,
        state: StateView::Full,
        include_state: true,
        ..CallbackDecl::default()
    };
    let after_cb = CallbackDecl {
        pattern: EVENT_STORE_COMMIT_AFTER.to_string(),
        mode: CallbackMode::Blocking,
        state: StateView::Full,
        include_state: true,
        non_lossy: true,
        delivery: CallbackDelivery::Reliable,
        ..CallbackDecl::default()
    };
    let cron_cb = CallbackDecl {
        pattern: EVENT_CRON_TICK.to_string(),
        mode: CallbackMode::Blocking,
        state: StateView::Full,
        include_state: true,
        on_timeout: OnTimeout::FailOpen,
        ..CallbackDecl::default()
    };
    let pulse_cb = CallbackDecl {
        pattern: PULSE_COLLECT_TASKS.to_string(),
        mode: CallbackMode::Blocking,
        state: StateView::None,
        include_state: false,
        on_timeout: OnTimeout::FailOpen,
        ..CallbackDecl::default()
    };
    let all_cbs = vec![before_cb, after_cb, cron_cb, pulse_cb];

    let tool_funcs = build_task_tools(&slot);
    let reload_tools: Vec<ToolDecl> = tool_funcs
        .iter()
        .map(|f| tool_decl_from_func(f, None))
        .collect();
    let tool_map: Arc<BTreeMap<String, Func>> = Arc::new(
        tool_funcs
            .into_iter()
            .map(|f| (f.name.clone(), f))
            .collect(),
    );

    let slot_hello = slot.clone();
    let flags_hello = Arc::clone(&flags_state);
    let fresh_hello = Arc::clone(&freshness_state);
    let cbs_hello = all_cbs.clone();

    let slot_reload = slot.clone();
    let flags_reload = Arc::clone(&flags_state);
    let fresh_reload = Arc::clone(&freshness_state);
    let cbs_reload = all_cbs.clone();

    let slot_ev = slot.clone();
    let slot_rpc_migrate = slot.clone();
    let flags_ev = Arc::clone(&flags_state);
    let fresh_ev = Arc::clone(&freshness_state);
    let peer_ev = peer_slot.clone();
    let peer_tool = peer_slot.clone();

    PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .with_slot(peer_slot)
        .config::<TasksConfig>()
        .callbacks(all_cbs)
        .tool_decls_extend(reload_tools.clone())
        .on_tool_call(move |env, cancel| {
            let func = tool_map.get(&env.name).cloned();
            let peer_tool = peer_tool.clone();
            invoke_task_tool(func, env, peer_tool, cancel)
        })
        .rpc_method(METHOD_TASKS_MIGRATE, move |req: TaskMigrateReq| {
            let slot = slot_rpc_migrate.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    let (eng, bridged) = slot
                        .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                        .map_err(host_store_err_to_rpc)?;
                    let caller = if bridged {
                        Caller::raw(BRIDGE_CALLER_PRINCIPAL)
                    } else {
                        slot.current_config_and_caller().1
                    };
                    TaskMigrator::migrate(eng.store.as_ref(), &caller, req)
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
                })
                .await
                .map_err(|e| {
                    RpcError::new(RpcErrorCode::InternalError, format!("tasks worker join: {e}"))
                })?
            }
        })
        .on_hello(move |params, reply, _| {
            let flags = resolve_group_flags(&params.group_configs);
            *lock_or_recover(&flags_hello) = flags;
            reply.events = filter_callbacks(&cbs_hello, &flags);
            let raw_groups: BTreeMap<String, Value> = params
                .group_configs
                .iter()
                .map(|(k, v)| (k.clone(), v.config.clone()))
                .collect();
            let mut fcfg = parse_freshness_cfg(&params.config, &raw_groups)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            fcfg.enabled = flags.freshness_enabled;
            *fresh_hello.write().unwrap_or_else(|e| e.into_inner()) = TaskFreshness::new(fcfg, None);

            if !slot_hello.is_preconfigured() {
                slot_hello
                    .configure_from_hello(&params, flags.tasks_enabled)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            }
            let expose_crud = slot_hello.current_config_and_caller().0.expose_task_crud;
            if !flags.tasks_enabled {
                reply.tools.clear();
            } else if !expose_crud {
                reply.tools.retain(|t| !is_legacy_overlap_crud_tool(&t.name));
            }
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let slot_r = slot_reload.clone();
            let flags_r = Arc::clone(&flags_reload);
            let fresh_r = Arc::clone(&fresh_reload);
            let cbs_r = cbs_reload.clone();
            let reload_tools = reload_tools.clone();
            async move {
                let flags = if params.group_configs.is_empty() {
                    *lock_or_recover(&flags_r)
                } else {
                    resolve_group_flags(&params.group_configs)
                };
                *lock_or_recover(&flags_r) = flags;

                let tasks_cfg = params.group_configs.get(PLUGIN_NAME).map(|g| &g.config);
                slot_r
                    .reload_config(&params.config, tasks_cfg, flags.tasks_enabled)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;

                let raw_groups: BTreeMap<String, Value> = params
                    .group_configs
                    .iter()
                    .map(|(k, v)| (k.clone(), v.config.clone()))
                    .collect();
                let mut fcfg = parse_freshness_cfg(&params.config, &raw_groups)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                fcfg.enabled = flags.freshness_enabled;
                *fresh_r.write().unwrap_or_else(|e| e.into_inner()) =
                    TaskFreshness::new(fcfg, None);

                let mut active_groups = Vec::new();
                if flags.tasks_enabled {
                    active_groups.push(PLUGIN_NAME.to_string());
                }
                if flags.dag_enabled {
                    active_groups.push(TASK_DAG_NAME.to_string());
                }
                if flags.organize_enabled {
                    active_groups.push(TASK_ORGANIZE_NAME.to_string());
                }
                if flags.freshness_enabled {
                    active_groups.push(TASK_FRESHNESS_NAME.to_string());
                }
                if flags.pulse_enabled {
                    active_groups.push(TASK_PULSE_NAME.to_string());
                }
                let expose_crud = slot_r.current_config_and_caller().0.expose_task_crud;
                let tools = if flags.tasks_enabled {
                    reload_tools
                        .into_iter()
                        .filter(|t| expose_crud || !is_legacy_overlap_crud_tool(&t.name))
                        .collect()
                } else {
                    Vec::new()
                };
                let events = filter_callbacks(&cbs_r, &flags);
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups,
                    tools,
                    events,
                })
            }
        })
        .on_event_handle_with_trusted(move |ev: EventParams, trusted: BTreeMap<String, Value>| {
            let slot_e = slot_ev.clone();
            let flags_e = Arc::clone(&flags_ev);
            let fresh_e = Arc::clone(&fresh_ev);
            let peer_e = peer_ev.clone();
            async move {
                let flags = *lock_or_recover(&flags_e);
                let sf = state_fn_from_peer(peer_e);

                if ev.kind == EVENT_STORE_COMMIT_BEFORE {
                    if !flags.dag_enabled {
                        return Ok(EventHandleResult::default());
                    }
                    let mut ctx = Context::new();
                    let dag = TaskDag::with_override_roles(slot_e.override_roles());
                    ctx.install(&dag)
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                    let inp = Input::new(TASK_DAG_NAME, Event::new(ev.kind, ev.payload), 0);
                    let out = ctx.funcs[0]
                        .invoke(inp, Some(sf))
                        .await
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                    return Ok(EventHandleResult {
                        state_patch: out.state_patch,
                        emit: to_emit_msgs(out.emit),
                        ..Default::default()
                    });
                }

                if ev.kind == EVENT_STORE_COMMIT_AFTER {
                    if !flags.dag_enabled {
                        return Ok(EventHandleResult::default());
                    }
                    let mut ctx = Context::new();
                    ctx.install(&TaskDag::default())
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                    let inp = Input::new(TASK_DAG_NAME, Event::new(ev.kind, ev.payload), 0);
                    let out = ctx.funcs[0]
                        .invoke(inp, Some(sf))
                        .await
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                    return Ok(EventHandleResult {
                        state_patch: out.state_patch,
                        emit: to_emit_msgs(out.emit),
                        ..Default::default()
                    });
                }

                if ev.kind == EVENT_CRON_TICK {
                    return tokio::task::spawn_blocking(move || {
                        let mut emit = Vec::new();
                        let opened = match slot_e.try_get_or_open_primary(StoreAccessKind::Read) {
                            Ok(Some(o)) => o,
                            Ok(None) => return Ok(EventHandleResult::default()),
                            Err(e) if e.starts_with(PERMISSION_DENIED_PREFIX) => {
                                return Ok(EventHandleResult::default());
                            }
                            Err(e) => return Err(RpcError::new(RpcErrorCode::InternalError, e)),
                        };
                        let eng = opened.engine;
                        let (cfg, _caller) = slot_e.current_config_and_caller();
                        let can_write =
                            !opened.read_only && (!opened.bridged || opened.bridge_can_write);
                        if flags.organize_enabled && can_write {
                            let now_ms = now_unix_ms();
                            let plan = TaskOrganizePlanner::plan(
                                eng.store.as_ref(),
                                &cfg.organize,
                                now_ms,
                            )
                            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                            if !plan.clusters.is_empty() {
                                let caller = if opened.bridged {
                                    Caller::raw(BRIDGE_CALLER_PRINCIPAL)
                                } else {
                                    Caller::agent(TASK_ORGANIZE_NAME).map_err(|e| {
                                        RpcError::new(RpcErrorCode::InternalError, e.to_string())
                                    })?
                                };
                                let resp = TaskOrganizeApplier::apply(
                                    eng.store.as_ref(),
                                    &caller,
                                    &cfg.organize,
                                    &plan,
                                    now_ms,
                                )
                                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                                for cid in resp.created_containers {
                                    emit.push(EmitMsg {
                                        kind: EVENT_TASK_GROUPED.to_string(),
                                        payload: json!({ "container_id": cid }),
                                        parts: Vec::new(),
                                        priority: 0,
                                        targets: Vec::new(),
                                    });
                                }
                                for pid in resp.created_proposals {
                                    emit.push(EmitMsg {
                                        kind: EVENT_TASK_PROPOSAL_CREATED.to_string(),
                                        payload: json!({ "proposal_id": pid }),
                                        parts: Vec::new(),
                                        priority: 0,
                                        targets: Vec::new(),
                                    });
                                    let (p_title, p_summary) =
                                        match eng.store.node_get(&pid).ok().flatten() {
                                            Some(pnode) => {
                                                let t = pnode
                                                    .body
                                                    .get("title")
                                                    .and_then(Value::as_str)
                                                    .unwrap_or(&pid)
                                                    .to_string();
                                                let rule = pnode
                                                    .body
                                                    .get("rule")
                                                    .and_then(Value::as_str)
                                                    .unwrap_or("cluster");
                                                let count = pnode
                                                    .body
                                                    .get("member_ids")
                                                    .and_then(Value::as_array)
                                                    .map(|a| a.len())
                                                    .unwrap_or(0);
                                                (t, Some(format!("rule={rule} members={count}")))
                                            }
                                            None => (pid.clone(), None),
                                        };
                                    let sig = proposal_pulse_signal(
                                        &pid,
                                        &p_title,
                                        p_summary.as_deref(),
                                        now_ms,
                                    );
                                    emit.push(EmitMsg {
                                        kind: EVENT_PULSE_SIGNAL.to_string(),
                                        payload: sig.payload,
                                        parts: Vec::new(),
                                        priority: 0,
                                        targets: Vec::new(),
                                    });
                                }
                            }
                        }
                        if flags.freshness_enabled {
                            let fr = fresh_e.read().unwrap_or_else(|e| e.into_inner()).clone();
                            let evs = fr
                                .sweep_with_now(eng.store.as_ref(), now_unix_ms())
                                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                            for fev in evs {
                                emit.push(EmitMsg {
                                    kind: fev.kind,
                                    payload: fev.payload,
                                    parts: Vec::new(),
                                    priority: 0,
                                    targets: Vec::new(),
                                });
                            }
                        }
                        Ok(EventHandleResult {
                            emit,
                            ..Default::default()
                        })
                    })
                    .await
                    .map_err(|e| {
                        RpcError::new(
                            RpcErrorCode::InternalError,
                            format!("tasks worker join: {e}"),
                        )
                    })?;
                }

                if ev.kind == PULSE_COLLECT_TASKS {
                    if !(flags.tasks_enabled && flags.pulse_enabled) {
                        return Ok(EventHandleResult::default());
                    }
                    return tokio::task::spawn_blocking(move || {
                        let store_hint = pulse_store_hint(&ev.payload)
                            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                        let scope = turn_store_scope_from_trusted(&trusted)
                            .map_err(host_store_err_to_rpc)?;
                        let has_trusted_stores =
                            parse_trusted_stores_map(Some(&trusted), scope.is_some())
                                .map_err(host_store_err_to_rpc)?
                                .is_some();
                        let eng = if scope.is_none() && !has_trusted_stores && store_hint.is_none()
                        {
                            match slot_e.try_get_or_open() {
                                Ok(Some(e)) => e,
                                Ok(None) => return Ok(EventHandleResult::default()),
                                Err(e) if e.starts_with(PERMISSION_DENIED_PREFIX) => {
                                    return Err(host_store_err_to_rpc(e));
                                }
                                Err(e) => {
                                    return Err(RpcError::new(RpcErrorCode::InternalError, e));
                                }
                            }
                        } else {
                            let mut ctx = Context::new();
                            ctx.set_trusted_map(Arc::new(trusted));
                            let inp = Input::new(
                                PULSE_COLLECT_TASKS,
                                Event::new(ev.kind.clone(), ev.payload.clone()),
                                ev.turn,
                            )
                            .with_ctx(Arc::new(ctx));
                            let (e, _) = slot_e
                                .engine_for_turn(store_hint, Some(&inp), StoreAccessKind::Read)
                                .map_err(host_store_err_to_rpc)?;
                            e
                        };
                        let resp = collect_tasks_for_pulse(eng.store.as_ref(), &ev.payload, now_unix_ms())
                            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                        Ok(EventHandleResult {
                            emit: vec![EmitMsg {
                                kind: EVENT_PULSE_COLLECTED.to_string(),
                                payload: resp,
                                parts: Vec::new(),
                                priority: 0,
                                targets: Vec::new(),
                            }],
                            ..Default::default()
                        })
                    })
                    .await
                    .map_err(|e| {
                        RpcError::new(
                            RpcErrorCode::InternalError,
                            format!("tasks worker join: {e}"),
                        )
                    })?;
                }

                Ok(EventHandleResult::default())
            }
        })
}

pub fn plugin_builder() -> PluginBuilder {
    build_plugin_from_slot(TaskStoreSlot::default())
}

pub fn tasks_plugin_methods() -> Vec<MethodSpec> {
    let contracts = core_contract_methods();
    let mut specs: Vec<MethodSpec> = [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_CONFIG_RELOAD,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        METHOD_EVENT_HANDLE,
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
    specs.push(MethodSpec::rpc::<TaskMigrateReq, TaskMigrateResp>(
        METHOD_TASKS_MIGRATE,
    ));
    specs.sort_by(|a, b| a.method.cmp(&b.method));
    specs
}

fn absolutize_bin_path(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        std::env::current_dir().map(|d| d.join(&path)).unwrap_or(path)
    }
}

fn check_bin_in_dir(dir: &Path, bin_name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    if Path::new(bin_name).extension().is_none() {
        let exe = dir.join(format!("{bin_name}.exe"));
        if exe.is_file() {
            return Some(absolutize_bin_path(exe));
        }
    }
    let cand = dir.join(bin_name);
    cand.is_file().then(|| absolutize_bin_path(cand))
}

fn find_tasks_bin_with<F>(mut get_env: F, current_exe: Option<&Path>) -> Option<PathBuf>
where
    F: FnMut(&str) -> Option<OsString>,
{
    if let Some(raw) = get_env("IMP_TASKS_BIN").and_then(|v| v.into_string().ok()) {
        let p = PathBuf::from(raw.trim());
        if p.is_file() {
            return Some(absolutize_bin_path(p));
        }
    }
    if let Some(raw) = get_env("CARGO_BIN_EXE_impromptu-tasks").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(raw);
        if p.is_file() {
            return Some(absolutize_bin_path(p));
        }
    }
    if let Some(dir) = get_env(PLUGIN_BIN_DIR_ENV).filter(|v| !v.is_empty()) {
        if let Some(p) = check_bin_in_dir(Path::new(&dir), TASKS_BIN_NAME) {
            return Some(p);
        }
    }
    let exe_dir = current_exe.and_then(Path::parent);
    let deps_parent = exe_dir
        .filter(|d| d.file_name().is_some_and(|n| n == "deps"))
        .and_then(Path::parent);
    for dir in [exe_dir, deps_parent].into_iter().flatten() {
        if let Some(p) = check_bin_in_dir(dir, TASKS_BIN_NAME) {
            return Some(p);
        }
    }
    if let Some(tdir) = get_env("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        for profile in ["debug", "release"] {
            if let Some(p) = check_bin_in_dir(&Path::new(&tdir).join(profile), TASKS_BIN_NAME) {
                return Some(p);
            }
        }
    }
    for key in ["TEST_BINARY", "CARGO_MANIFEST_DIR"] {
        if let Some(val) = get_env(key).filter(|v| !v.is_empty()) {
            let mut cur = Path::new(&val);
            for _ in 0..5 {
                let Some(dir) = cur.parent() else { break };
                for profile in ["target/debug", "target/release"] {
                    if let Some(p) = check_bin_in_dir(&dir.join(profile), TASKS_BIN_NAME) {
                        return Some(p);
                    }
                }
                cur = dir;
            }
        }
    }
    if let Some(srcdir) = get_env("TEST_SRCDIR").filter(|v| !v.is_empty()) {
        let base = match get_env("TEST_WORKSPACE").filter(|v| !v.is_empty()) {
            Some(w) => Path::new(&srcdir).join(w),
            None => PathBuf::from(&srcdir),
        };
        let mut seeds = Vec::new();
        if let Some(exe) = current_exe {
            seeds.push(exe.to_path_buf());
        }
        if let Some(tb) = get_env("TEST_BINARY").filter(|v| !v.is_empty()) {
            let p = Path::new(&tb);
            seeds.push(if p.is_absolute() { p.to_path_buf() } else { base.join(p) });
        }
        let mut roots = Vec::new();
        for seed in seeds {
            for anc in seed.ancestors() {
                if !anc.starts_with(&base) || anc == base {
                    continue;
                }
                let direct = anc.join("packages");
                if direct.is_dir() && !roots.contains(&direct) {
                    roots.push(direct);
                }
                if let Ok(subs) = std::fs::read_dir(anc) {
                    for sub in subs.flatten() {
                        let nested = sub.path().join("packages");
                        if nested.is_dir() && !roots.contains(&nested) {
                            roots.push(nested);
                        }
                    }
                }
            }
        }
        for root in roots {
            if let Some(p) = check_bin_in_dir(&root, TASKS_BIN_NAME) {
                return Some(p);
            }
            if let Ok(rd) = std::fs::read_dir(root) {
                for ent in rd.flatten() {
                    if ent.path().is_dir() {
                        if let Some(p) = check_bin_in_dir(&ent.path(), TASKS_BIN_NAME) {
                            return Some(p);
                        }
                    }
                }
            }
        }
    }
    None
}

pub fn find_tasks_bin() -> Option<PathBuf> {
    let cur = std::env::current_exe().ok();
    find_tasks_bin_with(|k| std::env::var_os(k), cur.as_deref())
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
    build_plugin_from_slot(TaskStoreSlot::with_env(env))
        .serve_io(reader, writer)
        .await
}

/// Runs the `tasks` JSON-RPC plugin over `(reader, writer)` with a host-injected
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
    build_plugin_from_slot(TaskStoreSlot::with_env(env).with_store_host(host))
        .serve_io(reader, writer)
        .await
}

pub async fn run_stdio_plugin() -> Result<(), String> {
    let _ = CORE_PLUGIN_RPC_VERSION;
    plugin_builder().serve_stdio().await
}

/// Runs the `tasks` JSON-RPC stdio server with a host-injected [`PluginStoreHost`].
pub async fn run_stdio_plugin_with_host(host: Arc<dyn PluginStoreHost>) -> Result<(), String> {
    let _ = CORE_PLUGIN_RPC_VERSION;
    build_plugin_from_slot(TaskStoreSlot::default().with_store_host(host))
        .serve_stdio()
        .await
}

fn load_config_json(path: &Path) -> Result<Value, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Value::Object(serde_json::Map::new()));
        }
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    let fmt = ConfigFormat::from_path(path);
    parse_config_str(Some(fmt.as_str()), &raw).map_err(|e| {
        if let Some(rest) = e.strip_prefix("invalid JSON5: ") {
            format!("invalid JSON5 in {}: {rest}", path.display())
        } else if let Some(rest) = e.strip_prefix("invalid TOML: ") {
            format!("invalid TOML in {}: {rest}", path.display())
        } else if e == "config root must be a table/object" {
            format!("config root in {} must be a table/object", path.display())
        } else {
            format!("invalid config in {}: {e}", path.display())
        }
    })
}

fn os_config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        std::env::home_dir()
            .filter(|h| !h.as_os_str().is_empty())
            .map(|h| h.join("Library/Application Support"))
    }
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        std::env::home_dir()
            .filter(|h| !h.as_os_str().is_empty())
            .map(|h| h.join(".config"))
    }
}

fn default_config_path_with(
    xdg_config_home: Option<&OsStr>,
    os_config: Option<PathBuf>,
) -> PathBuf {
    xdg_config_home
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or(os_config)
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("impromptu/config.toml")
}

fn resolve_config_path_with(
    explicit: Option<&Path>,
    xdg_config_home: Option<&OsStr>,
    os_config: Option<PathBuf>,
) -> Option<PathBuf> {
    explicit.map(Path::to_path_buf).or_else(|| {
        Some(default_config_path_with(xdg_config_home, os_config)).filter(|p| p.exists())
    })
}

fn resolve_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(path.to_path_buf());
    }
    resolve_config_path_with(
        None,
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        os_config_dir(),
    )
}

fn config_has_multi_user_tenancy(cfg_path: Option<&Path>) -> Result<bool, String> {
    let Some(path) = cfg_path.filter(|p| p.exists()) else {
        return Ok(false);
    };
    let root = load_config_json(path)?;
    let entry = resolve_named_plugin_group(
        root.as_object(),
        "store",
        "rbac",
        true,
        None,
        None,
    )?;
    Ok(entry
        .config
        .pointer("/tenancy/mode")
        .and_then(Value::as_str)
        .is_some_and(|m| m.trim().eq_ignore_ascii_case("multi_user")))
}

fn read_identity_principal(cfg_path: Option<&Path>) -> Result<Option<String>, String> {
    let Some(path) = cfg_path.filter(|p| p.is_file()) else {
        return Ok(None);
    };
    let root = load_config_json(path)?;
    let Some(ident) = root.get("identity").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let obj = ident.as_object().ok_or_else(|| {
        format!("invalid [identity] section in {}: expected table", path.display())
    })?;
    let Some(raw) = obj.get("principal").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let s = raw.as_str().ok_or_else(|| {
        format!("invalid [identity].principal in {}: expected string", path.display())
    })?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(format!(
            "invalid [identity].principal in {}: must not be empty",
            path.display()
        ));
    }
    Ok(Some(trimmed.to_string()))
}

/// Validates `impromptu-tasks migrate` flags, config, and multi-user principal requirements, then
/// fails closed because standalone `impromptu-tasks` has no direct Store opener (call
/// [`run_migrate_cli_with_host`] or invoke `tasks/migrate` / `task_migrate` through a host).
pub fn run_migrate_cli(args: &[String]) -> Result<String, String> {
    run_migrate_cli_inner(args, None)
}

/// Runs `impromptu-tasks migrate` against a Store target opened via `host` (defaults to
/// `--dry-run`; pass `--apply` to mutate) and returns pretty-printed JSON [`TaskMigrateResp`].
pub fn run_migrate_cli_with_host(
    args: &[String],
    host: &dyn PluginStoreHost,
) -> Result<String, String> {
    run_migrate_cli_inner(args, Some(host))
}

fn run_migrate_cli_inner(
    args: &[String],
    host: Option<&dyn PluginStoreHost>,
) -> Result<String, String> {
    let mut store_target: Option<String> = None;
    let mut config_path: Option<PathBuf> = None;
    let mut principal_arg: Option<String> = None;
    let mut dry_run = true;
    let mut backfill_prose_origins = false;
    let mut preserve_legacy_change_fields = false;
    let mut i = 0usize;
    let next_val = |args: &[String], idx: &mut usize, flag: &str| -> Result<String, String> {
        *idx += 1;
        args.get(*idx)
            .cloned()
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| format!("{flag} requires a non-empty value"))
    };
    while i < args.len() {
        match args[i].as_str() {
            "--store" => store_target = Some(next_val(args, &mut i, "--store")?),
            "--config" => config_path = Some(PathBuf::from(next_val(args, &mut i, "--config")?)),
            "--principal" => principal_arg = Some(next_val(args, &mut i, "--principal")?),
            "--apply" => dry_run = false,
            "--dry-run" => dry_run = true,
            "--backfill-prose-origins" => backfill_prose_origins = true,
            "--preserve-legacy-change-fields" => preserve_legacy_change_fields = true,
            "-h" | "--help" => {
                return Ok(
                    "Usage: impromptu-tasks migrate [--store <PATH>] [--config <PATH>] \
                     [--principal <ID>] [--dry-run|--apply] [--backfill-prose-origins] \
                     [--preserve-legacy-change-fields]"
                        .to_string(),
                );
            }
            other => return Err(format!("unknown migrate flag '{other}' (try --help)")),
        }
        i += 1;
    }
    let cfg_path = resolve_config_path(config_path.as_deref());
    let target =
        store_target.unwrap_or_else(|| default_store_db_path().to_string_lossy().into_owned());
    let identity_principal = read_identity_principal(cfg_path.as_deref())?;
    let is_cfg_multi_user = config_has_multi_user_tenancy(cfg_path.as_deref())?;
    let explicit_principal = principal_arg.or(identity_principal);
    if is_cfg_multi_user {
        let Some(ref raw_p) = explicit_principal else {
            return Err(
                "permission denied: --principal (or [identity].principal in config.toml) is \
                 required for shared/multi-user task migrations"
                    .into(),
            );
        };
        validate_multi_user_principal("principal", raw_p).map_err(|e| e.to_string())?;
        let _ = Caller::from_external(raw_p)?;
    }
    let Some(host) = host else {
        return Err(
            "standalone impromptu-tasks migrate requires a host-injected PluginStoreHost; \
             invoke tasks/migrate RPC or task_migrate through a host"
                .into(),
        );
    };
    let parsed_target = parse_host_target(Some(&target), cfg_path.as_deref())?;
    let store = host
        .open_from_config(&parsed_target, cfg_path.as_deref())
        .map_err(|e| redact_uri_passwords_in_text(&e))?;
    let is_shared = is_cfg_multi_user || is_effective_multi_user_backend(store.as_ref())?;
    let principal = match explicit_principal {
        Some(p) => p,
        None if is_shared => {
            return Err(
                "permission denied: --principal (or [identity].principal in config.toml) is \
                 required for shared/multi-user task migrations"
                    .into(),
            );
        }
        None => DEFAULT_HUMAN_PRINCIPAL.to_string(),
    };
    if is_shared {
        validate_multi_user_principal("principal", &principal).map_err(|e| e.to_string())?;
    }
    let caller = Caller::from_external(&principal)?;
    let resp = TaskMigrator::migrate(
        store.as_ref(),
        &caller,
        TaskMigrateReq {
            store: None,
            dry_run: Some(dry_run),
            backfill_prose_origins: Some(backfill_prose_origins),
            preserve_legacy_change_fields: Some(preserve_legacy_change_fields),
        },
    )?;
    serde_json::to_string_pretty(&resp).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_config_io_preserves_format_empty_and_error_parity() {
        let tmp = tempfile::tempdir().unwrap();

        let missing = tmp.path().join("missing.toml");
        assert_eq!(load_config_json(&missing).unwrap(), json!({}));
        assert!(!config_has_multi_user_tenancy(Some(&missing)).unwrap());

        let empty_json = tmp.path().join("empty.json");
        std::fs::write(&empty_json, "  \n\t ").unwrap();
        assert_eq!(load_config_json(&empty_json).unwrap(), json!({}));
        assert!(!config_has_multi_user_tenancy(Some(&empty_json)).unwrap());

        let jsonc = tmp.path().join("config.jsonc");
        std::fs::write(
            &jsonc,
            "// multi-user config\n{\n  \"plugins\": { \"rbac\": { \"tenancy\": { \"mode\": \"multi_user\", }, } },\n}\n",
        )
        .unwrap();
        assert!(config_has_multi_user_tenancy(Some(&jsonc)).unwrap());

        let non_obj = tmp.path().join("array.json");
        std::fs::write(&non_obj, "[1, 2, 3]").unwrap();
        let err = load_config_json(&non_obj).unwrap_err();
        assert!(
            err.contains("config root in") && err.contains("must be a table/object"),
            "{err}"
        );

        let bad_toml = tmp.path().join("bad.toml");
        std::fs::write(&bad_toml, "[plugins\nbroken =").unwrap();
        let err = load_config_json(&bad_toml).unwrap_err();
        assert!(err.starts_with("invalid TOML in "), "{err}");

        let bad_jsonc = tmp.path().join("bad.jsonc");
        std::fs::write(&bad_jsonc, "{ unclosed").unwrap();
        let err = load_config_json(&bad_jsonc).unwrap_err();
        assert!(err.starts_with("invalid JSON5 in "), "{err}");

        let dir_err = load_config_json(tmp.path()).unwrap_err();
        assert!(dir_err.starts_with("failed to read "), "{dir_err}");
    }

    #[test]
    fn local_resolve_config_path_honors_explicit_xdg_and_os_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let explicit = tmp.path().join("explicit_missing.toml");
        assert_eq!(
            resolve_config_path_with(Some(&explicit), None, None),
            Some(explicit)
        );

        let xdg = tmp.path().join("xdg");
        let os_cfg = tmp.path().join("os_cfg");
        assert_eq!(
            default_config_path_with(Some(xdg.as_os_str()), Some(os_cfg.clone())),
            xdg.join("impromptu/config.toml")
        );
        assert_eq!(
            default_config_path_with(Some(OsStr::new("")), Some(os_cfg.clone())),
            os_cfg.join("impromptu/config.toml")
        );
        assert_eq!(
            default_config_path_with(None, None),
            PathBuf::from(".config/impromptu/config.toml")
        );

        assert_eq!(
            resolve_config_path_with(None, Some(xdg.as_os_str()), Some(os_cfg.clone())),
            None
        );
        let os_file = os_cfg.join("impromptu/config.toml");
        std::fs::create_dir_all(os_file.parent().unwrap()).unwrap();
        std::fs::write(&os_file, "").unwrap();
        assert_eq!(
            resolve_config_path_with(None, Some(OsStr::new("")), Some(os_cfg.clone())),
            Some(os_file)
        );
        let xdg_file = xdg.join("impromptu/config.toml");
        std::fs::create_dir_all(xdg_file.parent().unwrap()).unwrap();
        std::fs::write(&xdg_file, "").unwrap();
        assert_eq!(
            resolve_config_path_with(None, Some(xdg.as_os_str()), Some(os_cfg)),
            Some(xdg_file)
        );
    }

    #[test]
    fn local_find_tasks_bin_covers_env_precedence_deps_and_runfiles() {
        let tmp = tempfile::tempdir().unwrap();
        let touch = |p: &Path| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"bin").unwrap();
        };

        let explicit = tmp.path().join("override/custom-tasks");
        let cargo_bin = tmp.path().join("cargo/impromptu-tasks");
        let plugin_dir = tmp.path().join("plugin_bins");
        let plugin_bin = plugin_dir.join(TASKS_BIN_NAME);
        touch(&explicit);
        touch(&cargo_bin);
        touch(&plugin_bin);

        // Explicit trimmed IMP_TASKS_BIN wins over CARGO_BIN_EXE and PLUGIN_BIN_DIR_ENV.
        let mut env = BTreeMap::from([
            ("IMP_TASKS_BIN", format!("  {}  ", explicit.display())),
            (
                "CARGO_BIN_EXE_impromptu-tasks",
                cargo_bin.display().to_string(),
            ),
            (PLUGIN_BIN_DIR_ENV, plugin_dir.display().to_string()),
        ]);
        assert_eq!(
            find_tasks_bin_with(|k| env.get(k).map(OsString::from), None),
            Some(explicit)
        );

        // Directory or missing IMP_TASKS_BIN falls through to CARGO_BIN_EXE, then PLUGIN_BIN_DIR_ENV.
        env.insert("IMP_TASKS_BIN", tmp.path().display().to_string());
        assert_eq!(
            find_tasks_bin_with(|k| env.get(k).map(OsString::from), None),
            Some(cargo_bin)
        );
        env.remove("CARGO_BIN_EXE_impromptu-tasks");
        assert_eq!(
            find_tasks_bin_with(|k| env.get(k).map(OsString::from), None),
            Some(plugin_bin)
        );

        // `target/debug/deps/<test>` resolves sibling parent `target/debug/impromptu-tasks`.
        let dbg_bin = tmp.path().join("target/debug").join(TASKS_BIN_NAME);
        let test_exe = tmp.path().join("target/debug/deps/oop_parity_test");
        touch(&dbg_bin);
        touch(&test_exe);
        assert_eq!(find_tasks_bin_with(|_| None, Some(&test_exe)), Some(dbg_bin));

        // TEST_SRCDIR + TEST_WORKSPACE runfiles discovery finds `packages/tasks/impromptu-tasks`
        // from a cross-package test binary (without short-circuiting on `exe_dir`).
        let runfiles = tmp.path().join("runfiles");
        let ws_root = runfiles.join("_main/sub/repo");
        let rf_bin = ws_root.join("packages/tasks").join(TASKS_BIN_NAME);
        let rf_other_exe = ws_root.join("imp/integration_test");
        touch(&rf_bin);
        let rf_env = BTreeMap::from([
            ("TEST_SRCDIR", runfiles.display().to_string()),
            ("TEST_WORKSPACE", "_main".to_string()),
            ("TEST_BINARY", "sub/repo/imp/integration_test".to_string()),
        ]);
        assert_eq!(
            find_tasks_bin_with(|k| rf_env.get(k).map(OsString::from), None),
            Some(rf_bin.clone())
        );
        assert_eq!(
            find_tasks_bin_with(|k| rf_env.get(k).map(OsString::from), Some(&rf_other_exe)),
            Some(rf_bin)
        );
    }
}
