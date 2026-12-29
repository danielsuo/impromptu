//! In-process [`Diff`] capability plugin, [`DiffStoreSlot`], `diff_*` tools, `diff/*` RPCs, and
//! `PluginBuilder`-backed `impromptu-diff` OOP server (zero boilerplate `src/rpc.rs`).

use crate::engine::{DiffEngine, DiffError};
use crate::refs::{snapshot_node_id, ChangeRef, ChangeScheme};
use crate::types::{
    ChangeSnapshot, ChangeTour, DiffAddressedReq, DiffAddressedResp, DiffCaptureReq,
    DiffCaptureResp, DiffConfig, DiffFileReq, DiffIngestReviewReq, DiffIngestReviewResp,
    DiffIngestSnapshotReq, DiffIngestSnapshotResp, DiffListReq, DiffListResp, DiffProgressReq,
    DiffProgressView, DiffReanchorReq, DiffReanchorResp, DiffReplyReq, DiffReplyResp,
    DiffResolveReq, DiffResolveResp, DiffReviewReq, DiffReviewResp, DiffSnapshotReq,
    DiffSubmitReviewReq, DiffSubmitReviewResp, DiffTourReq, FileDiff, DIFF_BIN_NAME,
    METHOD_DIFF_ADDRESSED, METHOD_DIFF_CAPTURE, METHOD_DIFF_FILE,
    METHOD_DIFF_INGEST_REVIEW, METHOD_DIFF_INGEST_SNAPSHOT, METHOD_DIFF_LIST, METHOD_DIFF_PROGRESS,
    METHOD_DIFF_REANCHOR, METHOD_DIFF_REPLY, METHOD_DIFF_RESOLVE, METHOD_DIFF_REVIEW,
    METHOD_DIFF_SNAPSHOT, METHOD_DIFF_SUBMIT_REVIEW, METHOD_DIFF_TOUR, PLUGIN_NAME, PLUGIN_VERSION,
    TOOL_DIFF_ADDRESSED, TOOL_DIFF_CAPTURE, TOOL_DIFF_FILE, TOOL_DIFF_INGEST_REVIEW,
    TOOL_DIFF_INGEST_SNAPSHOT, TOOL_DIFF_LIST, TOOL_DIFF_PROGRESS, TOOL_DIFF_REPLY,
    TOOL_DIFF_RESOLVE, TOOL_DIFF_REVIEW, TOOL_DIFF_SNAPSHOT, TOOL_DIFF_SUBMIT_REVIEW,
    TOOL_DIFF_TOUR,
};
use crate::local_io::find_builtin_plugin_bin;
use impromptu_core::config::resolve_path;
use impromptu_core::pkg::runtime::{lookup_config_value, parse_config_str, ConfigFormat};
use impromptu_core::plugin::{
    core_contract_methods, Capability, ConfigReloadParams, ConfigReloadResult, GroupConfigEntry,
    HelloParams, PluginBuilder, PluginPeerSlot, ToolCallEnvelope, ToolCallResult, ToolDecl,
    CORE_PLUGIN_RPC_VERSION, METHOD_CONFIG_RELOAD, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{
    find_contract_method, MethodSpec, RpcError, RpcErrorCode, RPC_CANCEL_METHOD,
    RPC_METHODS_METHOD,
};
use impromptu_core::state::{
    is_direct_store_target_syntax, is_human_principal, is_memory_target, is_noop_target,
    is_remote_store_target, is_valid_store_uid, opt_trimmed, parse_store_uri_scheme,
    parse_trusted_stores_map, redact_store_uri, redact_uri_passwords_in_text,
    store_targets_match_with, turn_store_scope_from_trusted, validate_store_identifier,
    verify_pinned_store_uid_backend, BridgeStoreBackend, Caller, PluginStoreHost,
    ResolvedTurnChoice, StoreAccessKind, StoreAccessMode, StoreBackend, StoreBackendExt,
    StoreTarget, TurnRouteRequest, DEFAULT_STORE_ALIAS, PERMISSION_DENIED_PREFIX, STORE_SOCKET_ENV,
    TRUSTED_TURN_STORE,
};
use impromptu_core::tool::trust::TRUSTED_STORES_KEY;
use impromptu_core::tool::{
    classify_turn_store_trust, tool_decl_from_func, ContextToolExt, DoorClass, FuncToolExt,
    OutputTurnExt, TurnStoreTrust,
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

pub const DIFF_CONSUMED_EVENTS: &[&str] = &[];
const STORE_BRIDGE_TIMEOUT: Duration = Duration::from_secs(30);
const BRIDGE_CALLER_PRINCIPAL: &str = "agent:plugin.diff";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffGroupFlags {
    pub diff_enabled: bool,
}

impl Default for DiffGroupFlags {
    fn default() -> Self {
        Self { diff_enabled: true }
    }
}

pub fn resolve_group_flags(groups: &BTreeMap<String, GroupConfigEntry>) -> DiffGroupFlags {
    if groups.is_empty() {
        return DiffGroupFlags::default();
    }
    let diff_enabled = groups.get(PLUGIN_NAME).is_none_or(|g| g.enabled);
    DiffGroupFlags { diff_enabled }
}

#[derive(Clone, Default)]
struct PendingStoreSpec {
    preconfigured: bool,
    opened_read_only: bool,
    target: Option<StoreTarget>,
    target_is_noop: bool,
    bridge_can_read: bool,
    bridge_can_write: bool,
    cfg_path: Option<PathBuf>,
    config: DiffConfig,
    caller: Caller,
}

impl PendingStoreSpec {
    fn same_store_key(&self, other: &Self) -> bool {
        self.target == other.target
            && self.target_is_noop == other.target_is_noop
            && self.cfg_path == other.cfg_path
            && self.config.store_id == other.config.store_id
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

fn bridge_cap_deny(cap: Capability) -> String {
    format!("{PERMISSION_DENIED_PREFIX}diff Store bridge requires capability '{}'", cap.as_str())
}

fn explicit_store_requires_host(raw: &str) -> String {
    format!(
        "{PERMISSION_DENIED_PREFIX}explicit store '{}' requires a host-injected PluginStoreHost",
        redact_uri_passwords_in_text(raw)
    )
}

/// Rejects explicit delegated `trusted["caller"]` / `trusted["principal"]` identities in
/// standalone bridged mode so a requested caller (e.g. `human:alice`) is never silently
/// attributed to `agent:plugin.diff` or forwarded across the Store bridge.
fn reject_bridged_delegated_caller(
    trusted: Option<&BTreeMap<String, Value>>,
) -> Result<(), String> {
    let Some(map) = trusted else {
        return Ok(());
    };
    for key in ["caller", "principal"] {
        let Some(val) = map.get(key) else {
            continue;
        };
        if val.is_null() {
            continue;
        }
        let Some(raw) = val.as_str() else {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}trusted '{key}' must be a string"
            ));
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == BRIDGE_CALLER_PRINCIPAL {
            continue;
        }
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}delegated caller '{}' requires a host-injected PluginStoreHost",
            redact_uri_passwords_in_text(trimmed)
        ));
    }
    Ok(())
}

/// Lazy/preconfigured Store + [`DiffEngine`] handle shared across in-process tools and OOP RPCs.
#[derive(Clone, Default)]
pub struct DiffStoreSlot {
    inner: Arc<Mutex<(Option<Arc<DiffEngine>>, PendingStoreSpec)>>,
    store_socket: Option<PathBuf>,
    env: BTreeMap<String, String>,
    store_host: Option<Arc<dyn PluginStoreHost>>,
    peer_slot: Option<PluginPeerSlot>,
}

impl DiffStoreSlot {
    pub fn with_store(store: Arc<dyn StoreBackend>, caller: Caller, config: DiffConfig) -> Self {
        Self::with_engine(Arc::new(DiffEngine::new(store)), caller, config)
    }

    pub fn with_engine(engine: Arc<DiffEngine>, caller: Caller, config: DiffConfig) -> Self {
        Self {
            inner: Arc::new(Mutex::new((
                Some(engine),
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
                std::env::var(key).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
            })
    }

    pub fn is_preconfigured(&self) -> bool {
        lock_or_recover(&self.inner).1.preconfigured
    }

    pub fn current_config_and_caller(&self) -> (DiffConfig, Caller) {
        self.current_config_and_caller_for(false)
    }

    fn current_config_and_caller_for(&self, bridged: bool) -> (DiffConfig, Caller) {
        let g = lock_or_recover(&self.inner);
        let caller = if bridged {
            Caller::raw(BRIDGE_CALLER_PRINCIPAL)
        } else {
            g.1.caller.clone()
        };
        (g.1.config.clone(), caller)
    }

    pub fn configure_from_hello(
        &self,
        params: &HelloParams,
        diff_enabled: bool,
    ) -> Result<(), String> {
        let cfg = if diff_enabled {
            let raw_cfg = params
                .group_configs
                .get(PLUGIN_NAME)
                .map(|g| &g.config)
                .filter(|v| !v.is_null() && !v.as_object().is_some_and(|m| m.is_empty()))
                .unwrap_or(&params.config);
            DiffConfig::from_value(raw_cfg)?
        } else {
            DiffConfig::default()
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
            .map(StoreTarget::parse)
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
        g.0 = None;
        g.1.opened_read_only = false;
        g.1.target = target;
        g.1.target_is_noop = target_is_noop;
        g.1.bridge_can_read = bridge_can_read;
        g.1.bridge_can_write = bridge_can_write;
        g.1.cfg_path = cfg_path;
        g.1.config = cfg;
        g.1.caller = caller;
        Ok(())
    }

    pub fn reload_config(
        &self,
        config: &Value,
        group_cfg: Option<&Value>,
        diff_enabled: bool,
    ) -> Result<(), String> {
        if !diff_enabled {
            return Ok(());
        }
        let raw = group_cfg
            .filter(|v| !v.is_null() && !v.as_object().is_some_and(|m| m.is_empty()))
            .unwrap_or(config);
        let next_cfg = DiffConfig::from_value(raw)?;
        let mut g = lock_or_recover(&self.inner);
        let store_changed = next_cfg.store_id != g.1.config.store_id;
        g.1.config = next_cfg;
        if store_changed && !g.1.preconfigured {
            g.0 = None;
            g.1.opened_read_only = false;
        }
        Ok(())
    }

    fn socket_override(&self) -> Option<PathBuf> {
        self.store_socket
            .clone()
            .or_else(|| self.env_var(STORE_SOCKET_ENV).map(PathBuf::from))
    }

    pub fn try_get_or_open(&self) -> Result<Option<Arc<DiffEngine>>, String> {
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
            host,
            spec.cfg_path.as_deref(),
            spec.target.as_ref(),
            spec.preconfigured,
        )? {
            HostStoreTarget::Primary(m) | HostStoreTarget::Open(_, m) => m,
        };
        let Some((eng, _)) =
            self.try_get_or_open_inner(host, StoreAccessKind::Read, meta.read_only, true)?
        else {
            return Ok(None);
        };
        verify_pinned_uids(&meta.pinned_uids, eng.store.as_ref())?;
        Ok(Some(eng))
    }

    fn try_get_or_open_inner(
        &self,
        host: Option<&dyn PluginStoreHost>,
        access: StoreAccessKind,
        open_ro: bool,
        cache_ro: bool,
    ) -> Result<Option<(Arc<DiffEngine>, bool)>, String> {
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
        let allow_cache = !open_ro || cache_ro;
        if let Some(host) = host {
            let uses_slot_host = self.store_host.is_some();
            if uses_slot_host && (open_ro || !spec.opened_read_only) {
                if let Some(eng) = cached {
                    return Ok(Some((eng, false)));
                }
            }
            let socket_override = self.socket_override();
            let (backend, opened_ro) = open_host_store(
                host,
                target,
                open_ro,
                &spec,
                socket_override.as_deref(),
                DEFAULT_STORE_ALIAS,
                "diff store open",
            )?;
            let eng = Arc::new(DiffEngine::new(backend));
            if uses_slot_host && allow_cache {
                let mut g = lock_or_recover(&self.inner);
                if !g.1.preconfigured && g.1.same_store_key(&spec) {
                    if let Some(existing) =
                        g.0.as_ref().filter(|_| open_ro || !g.1.opened_read_only)
                    {
                        return Ok(Some((Arc::clone(existing), false)));
                    }
                    g.0 = Some(Arc::clone(&eng));
                    g.1.opened_read_only = opened_ro;
                }
            }
            return Ok(Some((eng, false)));
        }

        if spec.target_is_noop {
            return Ok(None);
        }
        match access {
            StoreAccessKind::Read if !spec.bridge_can_read => {
                return Err(bridge_cap_deny(Capability::GraphRead));
            }
            StoreAccessKind::Write if !spec.bridge_can_write => {
                return Err(bridge_cap_deny(Capability::GraphWrite));
            }
            StoreAccessKind::Write if !spec.bridge_can_read => {
                return Err(bridge_cap_deny(Capability::GraphRead));
            }
            _ => {}
        }
        if let Some(eng) = cached {
            return Ok(Some((eng, true)));
        }
        let peer_slot =
            self.peer_slot.clone().ok_or_else(|| "diff Store bridge peer unavailable".to_string())?;
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|e| format!("diff Store bridge runtime unavailable: {e}"))?;
        let eng = Arc::new(DiffEngine::new(build_bridge_store_backend(peer_slot, handle)));
        if allow_cache {
            let mut g = lock_or_recover(&self.inner);
            if !g.1.preconfigured && g.1.same_store_key(&spec) {
                if let Some(existing) = g.0.as_ref() {
                    return Ok(Some((Arc::clone(existing), true)));
                }
                g.0 = Some(Arc::clone(&eng));
                g.1.opened_read_only = false;
            }
        }
        Ok(Some((eng, true)))
    }

    fn require_primary(
        &self,
        host: Option<&dyn PluginStoreHost>,
        access: StoreAccessKind,
        open_ro: bool,
        cache_ro: bool,
    ) -> Result<(Arc<DiffEngine>, bool), String> {
        self.try_get_or_open_inner(host, access, open_ro, cache_ro)?.ok_or_else(|| {
            "diff plugin requires a Store target (IMP_STORE_TARGET / host.store_target)".into()
        })
    }

    pub fn engine_for_store(&self, requested_store: Option<&str>) -> Result<Arc<DiffEngine>, String> {
        self.engine_for_host_rpc(requested_store, StoreAccessKind::Write).map(|(eng, _)| eng)
    }

    fn engine_for_host_rpc(
        &self,
        requested_store: Option<&str>,
        access: StoreAccessKind,
    ) -> Result<(Arc<DiffEngine>, bool), String> {
        self.engine_for_host_rpc_guarded(requested_store, access)
            .map(|(eng, bridged, _)| (eng, bridged))
    }

    fn engine_for_host_rpc_guarded(
        &self,
        requested_store: Option<&str>,
        access: StoreAccessKind,
    ) -> Result<(Arc<DiffEngine>, bool, Option<String>), String> {
        self.engine_for_host_rpc_guarded_with_host(
            self.store_host.as_deref(),
            requested_store,
            access,
        )
    }

    fn engine_for_host_rpc_guarded_with_host(
        &self,
        host: Option<&dyn PluginStoreHost>,
        requested_store: Option<&str>,
        access: StoreAccessKind,
    ) -> Result<(Arc<DiffEngine>, bool, Option<String>), String> {
        let spec = lock_or_recover(&self.inner).1.clone();
        let explicit = requested_store.map(str::trim).filter(|s| !s.is_empty());
        if host.is_none() && !spec.preconfigured {
            if let Some(raw) = explicit {
                return Err(explicit_store_requires_host(raw));
            }
            if spec.target_is_noop {
                return Err(
                    "diff plugin requires a Store target (IMP_STORE_TARGET / host.store_target)"
                        .into(),
                );
            }
        }
        let effective = explicit
            .or_else(|| spec.config.store_id.as_deref().map(str::trim).filter(|s| !s.is_empty()));
        let resolved = if explicit.is_none() && spec.preconfigured && spec.cfg_path.is_none() {
            HostStoreTarget::Primary(HostStoreMeta::default())
        } else {
            resolve_host_store_target(
                effective,
                host,
                spec.cfg_path.as_deref(),
                spec.target.as_ref(),
                spec.preconfigured,
            )?
        };
        match resolved {
            HostStoreTarget::Primary(meta) => {
                let mut write_deny = meta
                    .read_only
                    .then(|| ro_deny_msg(meta.alias.as_deref().unwrap_or(DEFAULT_STORE_ALIAS)));
                if access == StoreAccessKind::Write {
                    if let Some(deny) = write_deny {
                        return Err(deny);
                    }
                }
                let (eng, bridged) = self.require_primary(host, access, meta.read_only, true)?;
                if bridged && !spec.bridge_can_write && write_deny.is_none() {
                    write_deny = Some(bridge_cap_deny(Capability::GraphWrite));
                }
                verify_pinned_uids(&meta.pinned_uids, eng.store.as_ref())?;
                Ok((eng, bridged, write_deny))
            }
            HostStoreTarget::Open(target, meta) => {
                let raw = effective.unwrap_or(DEFAULT_STORE_ALIAS);
                let Some(host) = host else {
                    return Err(explicit_store_requires_host(raw));
                };
                let write_deny =
                    meta.read_only.then(|| ro_deny_msg(meta.alias.as_deref().unwrap_or(raw)));
                if access == StoreAccessKind::Write {
                    if let Some(deny) = write_deny {
                        return Err(deny);
                    }
                }
                let socket_override = self.socket_override();
                let redacted_raw = redact_store_uri(raw);
                let alias = meta.alias.as_deref().unwrap_or(&redacted_raw);
                let label = format!("diff store open '{redacted_raw}'");
                let (backend, _) = open_host_store(
                    host,
                    &target,
                    meta.read_only,
                    &spec,
                    socket_override.as_deref(),
                    alias,
                    &label,
                )?;
                verify_pinned_uids(&meta.pinned_uids, backend.as_ref())?;
                Ok((Arc::new(DiffEngine::new(backend)), false, write_deny))
            }
        }
    }

    /// Resolves `(DiffEngine, Caller)` for a tool call under `TurnStoreScope` and per-alias
    /// `trusted["stores"]` / `StoreRouter` bindings without mutating caller `args`.
    pub fn engine_for_turn(
        &self,
        requested_store: Option<&str>,
        inp: Option<&Input>,
        access: StoreAccessKind,
    ) -> Result<(Arc<DiffEngine>, Caller), String> {
        let (eng, caller, _) = self.engine_for_turn_guarded(requested_store, inp, access)?;
        Ok((eng, caller))
    }

    fn engine_for_turn_guarded(
        &self,
        requested_store: Option<&str>,
        inp: Option<&Input>,
        access: StoreAccessKind,
    ) -> Result<(Arc<DiffEngine>, Caller, Option<String>), String> {
        let spec = lock_or_recover(&self.inner).1.clone();
        let ctx = inp.and_then(|i| i.ctx.as_deref());
        let trusted_arc = ctx.map(|c| c.trusted());
        let trusted = trusted_arc.as_deref();
        let ctx_host = if self.store_host.is_none() {
            ctx.and_then(|c| c.extensions.get::<Arc<dyn PluginStoreHost>>())
        } else {
            None
        };
        let Some(host) = self.store_host.as_deref().or_else(|| ctx_host.as_deref().map(Arc::as_ref))
        else {
            if let Some(raw) = requested_store.map(str::trim).filter(|s| !s.is_empty()) {
                return Err(explicit_store_requires_host(raw));
            }
            if trusted.is_some_and(|t| {
                t.contains_key(TRUSTED_TURN_STORE) || t.contains_key(TRUSTED_STORES_KEY)
            }) {
                return Err(format!(
                    "{PERMISSION_DENIED_PREFIX}turn-scoped store routing requires a host-injected PluginStoreHost"
                ));
            }
            if !spec.preconfigured {
                reject_bridged_delegated_caller(trusted)?;
            }
            let (eng, bridged, write_deny) =
                self.engine_for_host_rpc_guarded_with_host(None, None, access)?;
            let caller = if bridged {
                Caller::raw(BRIDGE_CALLER_PRINCIPAL)
            } else {
                spec.caller
            };
            return Ok((eng, caller, write_deny));
        };
        if let Some(raw) = requested_store.map(str::trim).filter(|s| !s.is_empty()) {
            if ctx.is_none_or(|c| !host.has_scoped_router(c))
                && trusted.map(turn_store_scope_from_trusted).transpose()?.flatten().is_none()
                && parse_trusted_stores_map(trusted, false)?.is_none()
            {
                if let Some(caller) =
                    host_ui_direct_caller(raw, inp, trusted, spec.target.as_ref())?
                {
                    let (eng, _, write_deny) =
                        self.engine_for_host_rpc_guarded_with_host(Some(host), Some(raw), access)?;
                    return Ok((eng, caller, write_deny));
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
                // Never cache a transient turn-scoped read-only open across turns.
                let (eng, _) =
                    self.require_primary(Some(host), access, write_deny.is_some(), false)?;
                if let Some(uid) = pinned_uid.as_deref() {
                    verify_pinned_store_uid_backend(&alias, eng.store.as_ref(), uid)
                        .map_err(|e| redact_uri_passwords_in_text(&e))?;
                }
                Ok((eng, caller, write_deny))
            }
            ResolvedTurnChoice::HostDirect { raw, caller } => {
                let (eng, _, write_deny) =
                    self.engine_for_host_rpc_guarded_with_host(Some(host), Some(&raw), access)?;
                Ok((eng, caller, write_deny))
            }
            ResolvedTurnChoice::Opened { backend, caller, write_deny, .. } => {
                Ok((Arc::new(DiffEngine::new(backend)), caller, write_deny))
            }
        }
    }
}

/// Classifies a `diff_*` tool name as read or write, defaulting unknown or mutating tools to
/// [`StoreAccessKind::Write`].
pub fn diff_tool_access_kind(name: &str) -> StoreAccessKind {
    match name {
        TOOL_DIFF_LIST | TOOL_DIFF_SNAPSHOT | TOOL_DIFF_FILE | TOOL_DIFF_REVIEW => {
            StoreAccessKind::from_door(DoorClass::Read)
        }
        _ => StoreAccessKind::Write,
    }
}

fn has_stored_snapshot(
    store: &dyn StoreBackend,
    change_key: &str,
    want_hash: Option<&str>,
    want_rev: Option<&str>,
) -> Result<bool, String> {
    let Some(node) = store.node_get(&snapshot_node_id(change_key))?.filter(|n| !n.deleted) else {
        return Ok(false);
    };
    let has_payload = node.body.get("snapshot").is_some_and(|v| !v.is_null())
        || node.body.get("snapshot_blob").and_then(Value::as_str).is_some();
    if !has_payload {
        return Ok(false);
    }
    let rev_obj = node.body.pointer("/snapshot/rev").or_else(|| node.body.get("rev"));
    if let Some(wh) = want_hash {
        if rev_obj.and_then(|r| r.get("snapshot_hash")).and_then(Value::as_str) != Some(wh) {
            return Ok(false);
        }
    }
    if let Some(wr) = want_rev {
        if rev_obj.and_then(|r| r.get("rev_id")).and_then(Value::as_str) != Some(wr) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn guard_snapshot_read_only(
    store: &dyn StoreBackend,
    req: &DiffSnapshotReq,
    write_deny: Option<String>,
) -> Result<(), String> {
    let Some(deny) = write_deny else {
        return Ok(());
    };
    let Ok(cref) = ChangeRef::parse(&req.change_ref) else {
        return Ok(());
    };
    match cref.scheme {
        ChangeScheme::Patch => {
            if req.patch.is_some()
                || req.base.is_some()
                || !has_stored_snapshot(store, &cref.change_key(), None, req.rev.as_deref())?
            {
                return Err(deny);
            }
        }
        ChangeScheme::Jj
            if req.rev.is_none()
                && (req.base.is_none() || req.base.as_deref() == Some("last_seen")) =>
        {
            return Err(deny);
        }
        _ => {}
    }
    Ok(())
}

fn guard_file_read_only(
    store: &dyn StoreBackend,
    req: &DiffFileReq,
    write_deny: Option<String>,
) -> Result<(), String> {
    let Some(deny) = write_deny else {
        return Ok(());
    };
    let Ok(cref) = ChangeRef::parse(&req.change_ref) else {
        return Ok(());
    };
    if matches!(cref.scheme, ChangeScheme::Patch | ChangeScheme::Jj)
        && !has_stored_snapshot(store, &cref.change_key(), req.snapshot_hash.as_deref(), None)?
    {
        return Err(deny);
    }
    Ok(())
}

/// Defense-in-depth clamp for shared-Store turns: rejects `ChangeScheme::Jj` (and other
/// non-Store-backed schemes) and explicit `repo_root` unless authorized by host
/// `shared_execution = true` or a verified local approval receipt. OOP callers whose host proxy
/// forwards only `turn_store` intentionally fail closed on shared turns; `personal` turns remain
/// unclamped even when `origin_remote = true`.
fn guard_shared_turn_diff_call(
    tool_name: &str,
    change_ref: &str,
    repo_root: Option<&str>,
    inp: &Input,
) -> Result<(), String> {
    let Some(ctx) = inp.ctx.as_deref() else {
        return Ok(());
    };
    let trusted = ctx.trusted();
    let trust = classify_turn_store_trust(&trusted);
    if !trust.is_host_clamped() {
        return Ok(());
    }
    if !matches!(
        tool_name,
        TOOL_DIFF_SNAPSHOT | TOOL_DIFF_FILE | TOOL_DIFF_TOUR | TOOL_DIFF_CAPTURE
    ) {
        return Err(match &trust {
            TurnStoreTrust::Personal { .. } => {
                format!("{PERMISSION_DENIED_PREFIX}shared-store turn blocks tool '{tool_name}'")
            }
            TurnStoreTrust::Shared { origin_alias, .. } => format!(
                "{PERMISSION_DENIED_PREFIX}shared-store turn (origin='{origin_alias}') blocks host-local tool '{tool_name}' without host shared_execution=true or a verified local owner approval receipt"
            ),
            TurnStoreTrust::Malformed { reason } => format!(
                "{PERMISSION_DENIED_PREFIX}shared-store clamp blocked '{tool_name}' ({reason})"
            ),
        });
    }
    if repo_root.is_some_and(|r| !r.trim().is_empty()) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}shared-store turn forbids host-local argument 'repo_root' on '{tool_name}'"
        ));
    }
    let raw_scheme_ok = change_ref.trim().split_once(':').is_some_and(|(scheme, _)| {
        let lc = scheme.to_ascii_lowercase();
        if tool_name == TOOL_DIFF_CAPTURE {
            lc == "patch"
        } else {
            matches!(lc.as_str(), "patch" | "review" | "github" | "forge")
        }
    });
    if !raw_scheme_ok {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}shared-store turn forbids local-VCS or unsupported change_ref scheme on '{tool_name}'"
        ));
    }
    if let Ok(cref) = ChangeRef::parse(change_ref) {
        let allowed = if tool_name == TOOL_DIFF_CAPTURE {
            matches!(cref.scheme, ChangeScheme::Patch)
        } else {
            matches!(
                cref.scheme,
                ChangeScheme::Patch
                    | ChangeScheme::Review(_)
                    | ChangeScheme::Github
                    | ChangeScheme::Forge(_)
            )
        };
        if !allowed {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}shared-store turn forbids local-VCS or unsupported change_ref scheme on '{tool_name}'"
            ));
        }
    }
    Ok(())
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

fn store_targets_match(a: &StoreTarget, b: &StoreTarget) -> bool {
    store_targets_match_with(a, b, |p| std::fs::canonicalize(p).ok())
}

fn verify_pinned_uids(pinned_uids: &[(String, String)], store: &dyn StoreBackend) -> Result<(), String> {
    for (alias, uid) in pinned_uids {
        verify_pinned_store_uid_backend(alias, store, uid)
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
    }
    Ok(())
}

fn open_host_store(
    host: &dyn PluginStoreHost,
    target: &StoreTarget,
    read_only: bool,
    spec: &PendingStoreSpec,
    socket_override: Option<&Path>,
    alias: &str,
    label: &str,
) -> Result<(Arc<dyn StoreBackend>, bool), String> {
    let fmt_err = |e: String| {
        let scrubbed = redact_uri_passwords_in_text(&e);
        if scrubbed.starts_with(PERMISSION_DENIED_PREFIX) {
            scrubbed
        } else {
            format!("{label}: {scrubbed}")
        }
    };
    if read_only {
        let opts = TurnRouteRequest {
            label: PLUGIN_NAME,
            cfg_path: spec.cfg_path.as_deref(),
            primary_target: spec.target.as_ref().or(Some(target)),
            primary_socket: socket_override,
            cfg_store_id: spec.config.store_id.as_deref(),
            preconfigured: spec.preconfigured,
            fallback_caller: &spec.caller,
        };
        let backend = host.open_primary_read_only(alias, target, &opts).map_err(fmt_err)?;
        let opened_ro = !matches!(target, StoreTarget::Uri(_));
        return Ok((backend, opened_ro));
    }
    host.open_from_config_with_socket(target, spec.cfg_path.as_deref(), socket_override)
        .map(|b| (b, false))
        .map_err(fmt_err)
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ConfigStoreSection {
    path: Option<String>,
    backend: Option<String>,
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

/// Loads effective `[store]` / `[store].attachments` / `[[stores]]` / `[stores.<alias>]` entries
/// (including `path`, `mode`, `primary`, and `store_uid` for symlink/direct-path RO and UID
/// pinning) fail-closed with URI password redaction.
fn load_config_attachments(
    host: Option<&dyn PluginStoreHost>,
    cfg_path: Option<&Path>,
    primary_target: Option<&StoreTarget>,
    preconfigured: bool,
) -> Result<Vec<ConfigStoreAttachment>, String> {
    let Some(path) = cfg_path else {
        return Ok(Vec::new());
    };
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(redact_uri_passwords_in_text(&format!(
                "failed to read {}: {e}",
                path.display()
            )));
        }
    };
    let host_modes = if let Some(h) = host.filter(|_| !preconfigured || primary_target.is_some()) {
        Some(
            h.load_store_attachment_modes(Some(path), primary_target)
                .map_err(|e| redact_uri_passwords_in_text(&e))?,
        )
    } else {
        None
    };
    let fmt = ConfigFormat::from_path(path);
    let root = parse_config_str(Some(fmt.as_str()), &raw)
        .map_err(|e| redact_uri_passwords_in_text(&format!("{}: {e}", path.display())))?;
    let mut store_cfg: ConfigStoreSection = match lookup_config_value(&root, "store") {
        None | Some(Value::Null) => ConfigStoreSection::default(),
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
            redact_uri_passwords_in_text(&format!("invalid [store] in {}: {e}", path.display()))
        })?,
    };
    for att in &mut store_cfg.attachments {
        att.alias = validate_store_identifier("store alias", &att.alias)
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
    }
    if let Some(raw_stores) = lookup_config_value(&root, "stores") {
        let extra =
            parse_stores_value(raw_stores).map_err(|e| redact_uri_passwords_in_text(&e))?;
        store_cfg.attachments.extend(extra);
    }
    let mut default_path = opt_trimmed(store_cfg.path.as_deref());
    if store_cfg.attachments.is_empty() {
        if primary_target.is_some() || preconfigured {
            return Ok(Vec::new());
        }
        return Ok(default_path
            .map(|p| ConfigStoreAttachment {
                alias: DEFAULT_STORE_ALIAS.to_string(),
                path: Some(p),
                mode: StoreAccessMode::Rw,
                primary: true,
                store_uid: None,
            })
            .into_iter()
            .collect());
    }
    if default_path.is_none()
        && opt_trimmed(store_cfg.backend.as_deref())
            .is_some_and(|b| !b.eq_ignore_ascii_case("sqlite"))
    {
        let has_prim_or_def = store_cfg
            .attachments
            .iter()
            .any(|a| a.primary || a.alias.eq_ignore_ascii_case(DEFAULT_STORE_ALIAS));
        if let Some(StoreTarget::Uri(raw_u)) = primary_target {
            let matches_att = store_cfg.attachments.iter().any(|a| {
                a.path
                    .as_deref()
                    .is_some_and(|p| redact_store_uri(p.trim()) == redact_store_uri(raw_u))
            });
            if !has_prim_or_def && !matches_att && parse_store_uri_scheme(raw_u).is_some() {
                default_path = Some(raw_u.clone());
            }
        }
    }
    let mut seen = BTreeSet::new();
    let mut out =
        Vec::with_capacity(store_cfg.attachments.len() + usize::from(default_path.is_some()));
    if let Some(p) = default_path {
        seen.insert(DEFAULT_STORE_ALIAS.to_ascii_lowercase());
        out.push(ConfigStoreAttachment {
            alias: DEFAULT_STORE_ALIAS.to_string(),
            path: Some(p),
            mode: StoreAccessMode::Rw,
            primary: false,
            store_uid: None,
        });
    }
    for mut att in store_cfg.attachments {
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
    if out.iter().filter(|a| a.primary).count() > 1 {
        return Err("at most one store attachment may set primary = true".into());
    }
    if let Some(modes) = host_modes {
        for att in &mut out {
            if modes.read_only_aliases.contains(&att.alias) {
                att.mode = StoreAccessMode::Ro;
            }
        }
    }
    Ok(out)
}

#[derive(Default)]
struct HostStoreMeta {
    read_only: bool,
    pinned_uids: Vec<(String, String)>,
    alias: Option<String>,
}

impl HostStoreMeta {
    fn from_matches(matches: &[&ConfigStoreAttachment], primary_alias: Option<&str>) -> Self {
        let is_pri =
            |a: &ConfigStoreAttachment| a.primary || Some(a.alias.as_str()) == primary_alias;
        let read_only = matches.iter().any(|a| a.mode.is_read_only());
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
        Self { read_only, pinned_uids, alias }
    }
}

enum HostStoreTarget {
    Primary(HostStoreMeta),
    Open(StoreTarget, HostStoreMeta),
}

fn parse_host_target(
    raw: Option<&str>,
    primary_att: Option<&ConfigStoreAttachment>,
) -> Result<StoreTarget, String> {
    let candidate = match raw {
        Some(r) => {
            let t = r.trim();
            if t.is_empty() {
                return Err("--store must not be empty".into());
            }
            t.to_string()
        }
        None => primary_att
            .and_then(|a| opt_trimmed(a.path.as_deref()))
            .ok_or_else(|| "no configured Store target path in config.toml".to_string())?,
    };
    let resolved = if is_memory_target(&candidate) {
        "memory".to_string()
    } else if is_remote_store_target(&candidate) {
        candidate
    } else {
        resolve_path(&candidate)
            .map(|pb| pb.to_string_lossy().into_owned())
            .unwrap_or(candidate)
    };
    StoreTarget::parse(&resolved).map_err(|e| redact_uri_passwords_in_text(&e))
}

fn matching_attachments<'a>(
    atts: &'a [ConfigStoreAttachment],
    target: &StoreTarget,
) -> Result<Vec<&'a ConfigStoreAttachment>, String> {
    let mut out = Vec::new();
    for att in atts {
        if let Some(p) = opt_trimmed(att.path.as_deref()) {
            let parsed = parse_host_target(Some(&p), None)?;
            if store_targets_match(&parsed, target) {
                out.push(att);
            }
        }
    }
    Ok(out)
}

fn resolve_host_store_target(
    raw: Option<&str>,
    host: Option<&dyn PluginStoreHost>,
    cfg_path: Option<&Path>,
    primary_target: Option<&StoreTarget>,
    preconfigured: bool,
) -> Result<HostStoreTarget, String> {
    let atts = load_config_attachments(host, cfg_path, primary_target, preconfigured)?;
    let primary_att = atts.iter().find(|a| a.primary).or_else(|| atts.first());
    let primary_alias = primary_att.map(|a| a.alias.as_str());
    let Some(raw) = raw else {
        if atts.is_empty() {
            return Ok(HostStoreTarget::Primary(HostStoreMeta::default()));
        }
        if let Some(pt) = primary_target {
            let hits = matching_attachments(&atts, pt)?;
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
        let target = parse_host_target(att.path.as_deref(), primary_att)?;
        return Ok(HostStoreTarget::Open(
            target,
            HostStoreMeta::from_matches(&[att], primary_alias),
        ));
    }
    if is_direct_store_target_syntax(raw) {
        let target = parse_host_target(Some(raw), primary_att)?;
        let hits = matching_attachments(&atts, &target)?;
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
    Err(format!("unknown store alias '{scrubbed}': configure [stores.{scrubbed}] in config.toml"))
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
        StoreTarget::parse(raw).ok().is_some_and(|parsed| store_targets_match(&parsed, pt))
    });
    if is_human_principal(&raw_caller) || matches_primary {
        return Caller::from_external(&raw_caller).map(Some);
    }
    Ok(None)
}

fn diff_err_to_rpc(err: DiffError) -> RpcError {
    let code = match err {
        DiffError::Invalid(_) => RpcErrorCode::InvalidParams,
        DiffError::NotFound(_) => RpcErrorCode::NotFound,
        DiffError::Forbidden(_) => RpcErrorCode::Forbidden,
        DiffError::Conflict(_) => RpcErrorCode::PreconditionFailed,
        DiffError::Internal(_) => RpcErrorCode::InternalError,
    };
    RpcError::new(code, err.to_string())
}

fn json_output<T: Serialize>(value: &T) -> Result<Output, String> {
    Ok(Output { value: serde_json::to_value(value).map_err(|e| e.to_string())?, ..Default::default() })
}

async fn run_blocking_rpc<T, F>(f: F) -> Result<T, RpcError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, RpcError> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, format!("diff worker join: {e}")))?
}

async fn run_blocking_tool<T, F>(f: F) -> Result<Output, String>
where
    T: Serialize + Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    let resp = tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("diff worker join: {e}"))??;
    json_output(&resp)
}

/// Agent-scoped Diff Mode capability plugin (`pub struct Diff`, bare domain noun per `AGENTS.md`).
#[derive(Clone)]
pub struct Diff {
    slot: DiffStoreSlot,
    enabled: bool,
}

impl Diff {
    pub fn new(store: Arc<dyn StoreBackend>, caller: Caller, config: DiffConfig) -> Self {
        Self { slot: DiffStoreSlot::with_store(store, caller, config), enabled: true }
    }

    pub fn from_engine(engine: Arc<DiffEngine>, caller: Caller, config: DiffConfig) -> Self {
        Self { slot: DiffStoreSlot::with_engine(engine, caller, config), enabled: true }
    }

    pub fn from_slot(slot: DiffStoreSlot) -> Self {
        Self { slot, enabled: true }
    }

    pub fn with_store_host(mut self, host: Arc<dyn PluginStoreHost>) -> Self {
        self.slot = self.slot.with_store_host(host);
        self
    }

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn slot(&self) -> &DiffStoreSlot {
        &self.slot
    }
}

impl Plugin for Diff {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        for tool in build_diff_tools(&self.slot) {
            ctx.tool(tool);
        }
        Ok(())
    }
}

pub fn build_diff_tools(slot: &DiffStoreSlot) -> Vec<Func> {
    let mut tools = Vec::new();

    {
        let s = slot.clone();
        tools.push(
            Func::tool_typed(
                TOOL_DIFF_LIST,
                "List incoming, authored, cc, or recent changes and registered DiffProvider/ReviewProvider capabilities.",
                move |req: DiffListReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            diff_tool_access_kind(TOOL_DIFF_LIST),
                        )?;
                        eng.list(&caller, &req).map_err(String::from)
                    })
                },
            )
            .with_door(DoorClass::Read)
            .with_meta_field("plugin", json!(PLUGIN_NAME)),
        );
    }

    {
        let s = slot.clone();
        tools.push(
            Func::tool_typed(
                TOOL_DIFF_SNAPSHOT,
                "Resolve a normalized ChangeSnapshot manifest, revision list, stack, or interdiff for a ChangeRef.",
                move |req: DiffSnapshotReq, inp: Input| {
                    let s = s.clone();
                    async move {
                        guard_shared_turn_diff_call(
                            TOOL_DIFF_SNAPSHOT,
                            &req.change_ref,
                            req.repo_root.as_deref(),
                            &inp,
                        )?;
                        let access = if req.patch.is_some() {
                            StoreAccessKind::Write
                        } else {
                            diff_tool_access_kind(TOOL_DIFF_SNAPSHOT)
                        };
                        let s_open = s.clone();
                        let req_guard = req.clone();
                        let (eng, caller) = tokio::task::spawn_blocking(move || {
                            let (eng, caller, write_deny) = s_open.engine_for_turn_guarded(
                                req_guard.store.as_deref(),
                                Some(&inp),
                                access,
                            )?;
                            guard_snapshot_read_only(eng.store.as_ref(), &req_guard, write_deny)?;
                            Ok::<_, String>((eng, caller))
                        })
                        .await
                        .map_err(|e| format!("diff worker join: {e}"))??;
                        let (cfg, _) = s.current_config_and_caller();
                        let resp = eng.snapshot(&caller, &cfg, &req).await.map_err(String::from)?;
                        json_output(&resp)
                    }
                },
            )
            .with_door(DoorClass::Read)
            .with_meta_field("plugin", json!(PLUGIN_NAME)),
        );
    }

    {
        let s = slot.clone();
        tools.push(
            Func::tool_typed(
                TOOL_DIFF_INGEST_SNAPSHOT,
                "Cache and project a provider-resolved ChangeSnapshot (and optional FileDiff map) into Store.",
                move |req: DiffIngestSnapshotReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            diff_tool_access_kind(TOOL_DIFF_INGEST_SNAPSHOT),
                        )?;
                        eng.ingest_snapshot(&caller, &req).map_err(String::from)
                    })
                },
            )
            .with_door(DoorClass::TwoWay)
            .with_meta_field("plugin", json!(PLUGIN_NAME)),
        );
    }

    {
        let s = slot.clone();
        tools.push(
            Func::tool_typed(
                TOOL_DIFF_CAPTURE,
                "Pin an immutable local snapshot for a patch: ChangeRef (idempotent on unchanged snapshot_hash).",
                move |req: DiffCaptureReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        guard_shared_turn_diff_call(
                            TOOL_DIFF_CAPTURE,
                            &req.change_ref,
                            None,
                            &inp,
                        )?;
                        let (eng, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            diff_tool_access_kind(TOOL_DIFF_CAPTURE),
                        )?;
                        eng.capture(&caller, &req).map_err(String::from)
                    })
                },
            )
            .with_door(DoorClass::TwoWay)
            .with_meta_field("plugin", json!(PLUGIN_NAME)),
        );
    }

    {
        let s = slot.clone();
        tools.push(
            Func::tool_typed(
                TOOL_DIFF_FILE,
                "Load paginated FileDiff hunks (with bounded lines and intra-line spans) for one path in a snapshot.",
                move |req: DiffFileReq, inp: Input| {
                    let s = s.clone();
                    async move {
                        guard_shared_turn_diff_call(
                            TOOL_DIFF_FILE,
                            &req.change_ref,
                            req.repo_root.as_deref(),
                            &inp,
                        )?;
                        let s_open = s.clone();
                        let req_guard = req.clone();
                        let (eng, caller) = tokio::task::spawn_blocking(move || {
                            let (eng, caller, write_deny) = s_open.engine_for_turn_guarded(
                                req_guard.store.as_deref(),
                                Some(&inp),
                                diff_tool_access_kind(TOOL_DIFF_FILE),
                            )?;
                            guard_file_read_only(eng.store.as_ref(), &req_guard, write_deny)?;
                            Ok::<_, String>((eng, caller))
                        })
                        .await
                        .map_err(|e| format!("diff worker join: {e}"))??;
                        let (cfg, _) = s.current_config_and_caller();
                        let resp = eng.file(&caller, &cfg, &req).await.map_err(String::from)?;
                        json_output(&resp)
                    }
                },
            )
            .with_door(DoorClass::Read)
            .with_meta_field("plugin", json!(PLUGIN_NAME)),
        );
    }

    {
        let s = slot.clone();
        tools.push(
            Func::tool_typed(
                TOOL_DIFF_TOUR,
                "Fetch or build a revision-pinned 100%-coverage ChangeTour (validating any candidate TourDraft fail-closed).",
                move |req: DiffTourReq, inp: Input| {
                    let s = s.clone();
                    async move {
                        guard_shared_turn_diff_call(
                            TOOL_DIFF_TOUR,
                            &req.change_ref,
                            req.repo_root.as_deref(),
                            &inp,
                        )?;
                        let s_open = s.clone();
                        let req_store = req.store.clone();
                        let (eng, caller) = tokio::task::spawn_blocking(move || {
                            s_open.engine_for_turn(
                                req_store.as_deref(),
                                Some(&inp),
                                diff_tool_access_kind(TOOL_DIFF_TOUR),
                            )
                        })
                        .await
                        .map_err(|e| format!("diff worker join: {e}"))??;
                        let (cfg, _) = s.current_config_and_caller();
                        let resp = eng.tour(&caller, &cfg, &req).await.map_err(String::from)?;
                        json_output(&resp)
                    }
                },
            )
            .with_door(DoorClass::TwoWay)
            .with_meta_field("plugin", json!(PLUGIN_NAME)),
        );
    }

    {
        let s = slot.clone();
        tools.push(
            Func::tool_typed(
                TOOL_DIFF_PROGRESS,
                "Update caller-scoped diff_progress (reviewed_hashes and last_seen_rev) with optional CAS.",
                move |req: DiffProgressReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            diff_tool_access_kind(TOOL_DIFF_PROGRESS),
                        )?;
                        eng.progress(&caller, &req).map_err(String::from)
                    })
                },
            )
            .with_door(DoorClass::TwoWay)
            .with_meta_field("plugin", json!(PLUGIN_NAME)),
        );
    }

    {
        let s = slot.clone();
        tools.push(
            Func::tool_typed(
                TOOL_DIFF_REVIEW,
                "Read diff_review roster/checks/verdicts, re-anchored diff_comment threads, and reviewed progress.",
                move |req: DiffReviewReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            diff_tool_access_kind(TOOL_DIFF_REVIEW),
                        )?;
                        eng.review(&caller, &req).map_err(String::from)
                    })
                },
            )
            .with_door(DoorClass::Read)
            .with_meta_field("plugin", json!(PLUGIN_NAME)),
        );
    }

    {
        let s = slot.clone();
        tools.push(
            Func::tool_typed(
                TOOL_DIFF_INGEST_REVIEW,
                "Idempotently ingest a normalized ReviewSyncDelta into diff_review and diff_comment nodes without overwriting local overlays.",
                move |req: DiffIngestReviewReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            diff_tool_access_kind(TOOL_DIFF_INGEST_REVIEW),
                        )?;
                        eng.ingest_review(&caller, &req).map_err(String::from)
                    })
                },
            )
            .with_door(DoorClass::TwoWay)
            .with_meta_field("plugin", json!(PLUGIN_NAME)),
        );
    }

    {
        let s = slot.clone();
        tools.push(
            Func::tool_typed(
                TOOL_DIFF_SUBMIT_REVIEW,
                "Idempotently publish local review comments and atomically spawn derived_from tasks (human-gated, never publishes externally).",
                move |req: DiffSubmitReviewReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            diff_tool_access_kind(TOOL_DIFF_SUBMIT_REVIEW),
                        )?;
                        let (cfg, _) = s.current_config_and_caller();
                        eng.submit_review(&caller, &cfg, &req).map_err(String::from)
                    })
                },
            )
            .with_door(DoorClass::TwoWay)
            .with_meta_field("plugin", json!(PLUGIN_NAME)),
        );
    }

    {
        let s = slot.clone();
        tools.push(
            Func::tool_typed(
                TOOL_DIFF_REPLY,
                "Create or CAS-update a local_draft or local_only reply on a diff_comment thread (optionally reopening).",
                move |req: DiffReplyReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            diff_tool_access_kind(TOOL_DIFF_REPLY),
                        )?;
                        eng.reply(&caller, &req).map_err(String::from)
                    })
                },
            )
            .with_door(DoorClass::TwoWay)
            .with_meta_field("plugin", json!(PLUGIN_NAME)),
        );
    }

    {
        let s = slot.clone();
        tools.push(
            Func::tool_typed(
                TOOL_DIFF_ADDRESSED,
                "Record a verified resolution_ref on a diff_comment and stage a local_draft reply on external threads.",
                move |req: DiffAddressedReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            diff_tool_access_kind(TOOL_DIFF_ADDRESSED),
                        )?;
                        eng.mark_addressed(&caller, &req).map_err(String::from)
                    })
                },
            )
            .with_door(DoorClass::TwoWay)
            .with_meta_field("plugin", json!(PLUGIN_NAME)),
        );
    }

    {
        let s = slot.clone();
        tools.push(
            Func::tool_typed(
                TOOL_DIFF_RESOLVE,
                "Transition a diff_comment thread between resolved and open with CAS (enforcing non-human self-resolve veto).",
                move |req: DiffResolveReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let (eng, caller) = s.engine_for_turn(
                            req.store.as_deref(),
                            Some(&inp),
                            diff_tool_access_kind(TOOL_DIFF_RESOLVE),
                        )?;
                        eng.resolve(&caller, &req).map_err(String::from)
                    })
                },
            )
            .with_door(DoorClass::TwoWay)
            .with_meta_field("plugin", json!(PLUGIN_NAME)),
        );
    }

    tools
}

async fn invoke_diff_tool(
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
    Ok(ToolCallResult { text, parts, state_patch: out.state_patch })
}

pub fn build_plugin_from_slot(mut slot: DiffStoreSlot) -> PluginBuilder {
    let peer_slot = PluginPeerSlot::default();
    slot.peer_slot = Some(peer_slot.clone());
    let flags_state = Arc::new(Mutex::new(DiffGroupFlags::default()));

    let tool_funcs = build_diff_tools(&slot);
    let reload_tools: Vec<ToolDecl> =
        tool_funcs.iter().map(|f| tool_decl_from_func(f, None)).collect();
    let tool_map: Arc<BTreeMap<String, Func>> =
        Arc::new(tool_funcs.into_iter().map(|f| (f.name.clone(), f)).collect());
    let peer_tool = peer_slot.clone();

    let s_list = slot.clone();
    let s_snap = slot.clone();
    let s_ingest_snap = slot.clone();
    let s_cap = slot.clone();
    let s_file = slot.clone();
    let s_tour = slot.clone();
    let s_prog = slot.clone();
    let s_rev = slot.clone();
    let s_reanchor = slot.clone();
    let s_ingest_rev = slot.clone();
    let s_submit = slot.clone();
    let s_reply = slot.clone();
    let s_addr = slot.clone();
    let s_resolve = slot.clone();

    let s_hello = slot.clone();
    let flags_hello = Arc::clone(&flags_state);

    let s_reload = slot;
    let flags_reload = Arc::clone(&flags_state);

    PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .with_slot(peer_slot)
        .config::<DiffConfig>()
        .tool_decls_extend(reload_tools.clone())
        .on_tool_call(move |env, cancel| {
            let func = tool_map.get(&env.name).cloned();
            invoke_diff_tool(func, env, peer_tool.clone(), cancel)
        })
        .rpc_method(METHOD_DIFF_LIST, move |req: DiffListReq| {
            let s = s_list.clone();
            run_blocking_rpc(move || {
                let (eng, bridged) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Read)
                    .map_err(host_store_err_to_rpc)?;
                let (_cfg, caller) = s.current_config_and_caller_for(bridged);
                eng.list(&caller, &req).map_err(diff_err_to_rpc)
            })
        })
        .rpc_method(METHOD_DIFF_SNAPSHOT, move |req: DiffSnapshotReq| {
            let s = s_snap.clone();
            async move {
                let access = if req.patch.is_some() {
                    StoreAccessKind::Write
                } else {
                    StoreAccessKind::Read
                };
                let s_open = s.clone();
                let req_guard = req.clone();
                let (eng, bridged) = run_blocking_rpc(move || {
                    let (eng, bridged, write_deny) = s_open
                        .engine_for_host_rpc_guarded(req_guard.store.as_deref(), access)
                        .map_err(host_store_err_to_rpc)?;
                    guard_snapshot_read_only(eng.store.as_ref(), &req_guard, write_deny)
                        .map_err(host_store_err_to_rpc)?;
                    Ok((eng, bridged))
                })
                .await?;
                let (cfg, caller) = s.current_config_and_caller_for(bridged);
                eng.snapshot(&caller, &cfg, &req).await.map_err(diff_err_to_rpc)
            }
        })
        .rpc_method(METHOD_DIFF_INGEST_SNAPSHOT, move |req: DiffIngestSnapshotReq| {
            let s = s_ingest_snap.clone();
            run_blocking_rpc(move || {
                let (eng, bridged) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                let (_cfg, caller) = s.current_config_and_caller_for(bridged);
                eng.ingest_snapshot(&caller, &req).map_err(diff_err_to_rpc)
            })
        })
        .rpc_method(METHOD_DIFF_CAPTURE, move |req: DiffCaptureReq| {
            let s = s_cap.clone();
            run_blocking_rpc(move || {
                let (eng, bridged) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                let (_cfg, caller) = s.current_config_and_caller_for(bridged);
                eng.capture(&caller, &req).map_err(diff_err_to_rpc)
            })
        })
        .rpc_method(METHOD_DIFF_FILE, move |req: DiffFileReq| {
            let s = s_file.clone();
            async move {
                let s_open = s.clone();
                let req_guard = req.clone();
                let (eng, bridged) = run_blocking_rpc(move || {
                    let (eng, bridged, write_deny) = s_open
                        .engine_for_host_rpc_guarded(
                            req_guard.store.as_deref(),
                            StoreAccessKind::Read,
                        )
                        .map_err(host_store_err_to_rpc)?;
                    guard_file_read_only(eng.store.as_ref(), &req_guard, write_deny)
                        .map_err(host_store_err_to_rpc)?;
                    Ok((eng, bridged))
                })
                .await?;
                let (cfg, caller) = s.current_config_and_caller_for(bridged);
                eng.file(&caller, &cfg, &req).await.map_err(diff_err_to_rpc)
            }
        })
        .rpc_method(METHOD_DIFF_TOUR, move |req: DiffTourReq| {
            let s = s_tour.clone();
            async move {
                let s_open = s.clone();
                let req_store = req.store.clone();
                let (eng, bridged) = run_blocking_rpc(move || {
                    s_open
                        .engine_for_host_rpc(req_store.as_deref(), StoreAccessKind::Write)
                        .map_err(host_store_err_to_rpc)
                })
                .await?;
                let (cfg, caller) = s.current_config_and_caller_for(bridged);
                eng.tour(&caller, &cfg, &req).await.map_err(diff_err_to_rpc)
            }
        })
        .rpc_method(METHOD_DIFF_PROGRESS, move |req: DiffProgressReq| {
            let s = s_prog.clone();
            run_blocking_rpc(move || {
                let (eng, bridged) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                let (_cfg, caller) = s.current_config_and_caller_for(bridged);
                eng.progress(&caller, &req).map_err(diff_err_to_rpc)
            })
        })
        .rpc_method(METHOD_DIFF_REVIEW, move |req: DiffReviewReq| {
            let s = s_rev.clone();
            run_blocking_rpc(move || {
                let (eng, bridged) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Read)
                    .map_err(host_store_err_to_rpc)?;
                let (_cfg, caller) = s.current_config_and_caller_for(bridged);
                eng.review(&caller, &req).map_err(diff_err_to_rpc)
            })
        })
        .rpc_method(METHOD_DIFF_REANCHOR, move |req: DiffReanchorReq| {
            let s = s_reanchor.clone();
            async move {
                let s_open = s.clone();
                let req_store = req.store.clone();
                let (eng, bridged) = run_blocking_rpc(move || {
                    s_open
                        .engine_for_host_rpc(req_store.as_deref(), StoreAccessKind::Write)
                        .map_err(host_store_err_to_rpc)
                })
                .await?;
                let (cfg, caller) = s.current_config_and_caller_for(bridged);
                eng.reanchor(&caller, &cfg, &req).await.map_err(diff_err_to_rpc)
            }
        })
        .rpc_method(METHOD_DIFF_INGEST_REVIEW, move |req: DiffIngestReviewReq| {
            let s = s_ingest_rev.clone();
            run_blocking_rpc(move || {
                let (eng, bridged) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                let (_cfg, caller) = s.current_config_and_caller_for(bridged);
                eng.ingest_review(&caller, &req).map_err(diff_err_to_rpc)
            })
        })
        .rpc_method(METHOD_DIFF_SUBMIT_REVIEW, move |req: DiffSubmitReviewReq| {
            let s = s_submit.clone();
            run_blocking_rpc(move || {
                let (eng, bridged) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                let (cfg, caller) = s.current_config_and_caller_for(bridged);
                eng.submit_review(&caller, &cfg, &req).map_err(diff_err_to_rpc)
            })
        })
        .rpc_method(METHOD_DIFF_REPLY, move |req: DiffReplyReq| {
            let s = s_reply.clone();
            run_blocking_rpc(move || {
                let (eng, bridged) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                let (_cfg, caller) = s.current_config_and_caller_for(bridged);
                eng.reply(&caller, &req).map_err(diff_err_to_rpc)
            })
        })
        .rpc_method(METHOD_DIFF_ADDRESSED, move |req: DiffAddressedReq| {
            let s = s_addr.clone();
            run_blocking_rpc(move || {
                let (eng, bridged) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                let (_cfg, caller) = s.current_config_and_caller_for(bridged);
                eng.mark_addressed(&caller, &req).map_err(diff_err_to_rpc)
            })
        })
        .rpc_method(METHOD_DIFF_RESOLVE, move |req: DiffResolveReq| {
            let s = s_resolve.clone();
            run_blocking_rpc(move || {
                let (eng, bridged) = s
                    .engine_for_host_rpc(req.store.as_deref(), StoreAccessKind::Write)
                    .map_err(host_store_err_to_rpc)?;
                let (_cfg, caller) = s.current_config_and_caller_for(bridged);
                eng.resolve(&caller, &req).map_err(diff_err_to_rpc)
            })
        })
        .on_hello(move |params, reply, _| {
            let flags = resolve_group_flags(&params.group_configs);
            *lock_or_recover(&flags_hello) = flags;
            reply.events.clear();
            if !s_hello.is_preconfigured() {
                s_hello
                    .configure_from_hello(&params, flags.diff_enabled)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            }
            if !flags.diff_enabled {
                reply.tools.clear();
            }
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let s = s_reload.clone();
            let flags_r = Arc::clone(&flags_reload);
            let reload_tools = reload_tools.clone();
            async move {
                let flags = if params.group_configs.is_empty() {
                    *lock_or_recover(&flags_r)
                } else {
                    resolve_group_flags(&params.group_configs)
                };
                let group_cfg = params.group_configs.get(PLUGIN_NAME).map(|g| &g.config);
                s.reload_config(&params.config, group_cfg, flags.diff_enabled)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                *lock_or_recover(&flags_r) = flags;
                let active_groups =
                    if flags.diff_enabled { vec![PLUGIN_NAME.to_string()] } else { Vec::new() };
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups,
                    tools: if flags.diff_enabled { reload_tools } else { Vec::new() },
                    events: Vec::new(),
                })
            }
        })
}

pub fn plugin_builder() -> PluginBuilder {
    build_plugin_from_slot(DiffStoreSlot::default())
}

pub fn diff_plugin_methods() -> Vec<MethodSpec> {
    let catalog = core_contract_methods();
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
        find_contract_method(&catalog, m)
            .cloned()
            .unwrap_or_else(|| panic!("missing contract method spec: {m}"))
    })
    .collect();
    specs.extend([
        MethodSpec::rpc::<DiffListReq, DiffListResp>(METHOD_DIFF_LIST),
        MethodSpec::rpc::<DiffSnapshotReq, ChangeSnapshot>(METHOD_DIFF_SNAPSHOT),
        MethodSpec::rpc::<DiffIngestSnapshotReq, DiffIngestSnapshotResp>(
            METHOD_DIFF_INGEST_SNAPSHOT,
        ),
        MethodSpec::rpc::<DiffCaptureReq, DiffCaptureResp>(METHOD_DIFF_CAPTURE),
        MethodSpec::rpc::<DiffFileReq, FileDiff>(METHOD_DIFF_FILE),
        MethodSpec::rpc::<DiffTourReq, ChangeTour>(METHOD_DIFF_TOUR),
        MethodSpec::rpc::<DiffProgressReq, DiffProgressView>(METHOD_DIFF_PROGRESS),
        MethodSpec::rpc::<DiffReviewReq, DiffReviewResp>(METHOD_DIFF_REVIEW),
        MethodSpec::rpc::<DiffReanchorReq, DiffReanchorResp>(METHOD_DIFF_REANCHOR),
        MethodSpec::rpc::<DiffIngestReviewReq, DiffIngestReviewResp>(METHOD_DIFF_INGEST_REVIEW),
        MethodSpec::rpc::<DiffSubmitReviewReq, DiffSubmitReviewResp>(METHOD_DIFF_SUBMIT_REVIEW),
        MethodSpec::rpc::<DiffReplyReq, DiffReplyResp>(METHOD_DIFF_REPLY),
        MethodSpec::rpc::<DiffAddressedReq, DiffAddressedResp>(METHOD_DIFF_ADDRESSED),
        MethodSpec::rpc::<DiffResolveReq, DiffResolveResp>(METHOD_DIFF_RESOLVE),
    ]);
    specs.sort_by(|a, b| a.method.cmp(&b.method));
    specs
}

pub fn find_diff_bin() -> Option<PathBuf> {
    find_builtin_plugin_bin("IMP_DIFF_BIN", Some("CARGO_BIN_EXE_impromptu-diff"), DIFF_BIN_NAME)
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
    build_plugin_from_slot(DiffStoreSlot::with_env(env)).serve_io(reader, writer).await
}

/// Serves the `diff` JSON-RPC plugin over `(reader, writer)` with a host-injected
/// [`PluginStoreHost`] for in-process Store opening, `IMP_STORE_SOCKET`, read-only opens,
/// multi-store `turn_store` routing, and resolved handshake/delegated principals.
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
    build_plugin_from_slot(DiffStoreSlot::with_env(env).with_store_host(host))
        .serve_io(reader, writer)
        .await
}

pub async fn run_stdio_plugin() -> Result<(), String> {
    let _ = CORE_PLUGIN_RPC_VERSION;
    plugin_builder().serve_stdio().await
}

/// Serves the `diff` JSON-RPC plugin over stdio with a host-injected [`PluginStoreHost`].
pub async fn run_stdio_plugin_with_host(host: Arc<dyn PluginStoreHost>) -> Result<(), String> {
    let _ = CORE_PLUGIN_RPC_VERSION;
    build_plugin_from_slot(DiffStoreSlot::default().with_store_host(host))
        .serve_stdio()
        .await
}
