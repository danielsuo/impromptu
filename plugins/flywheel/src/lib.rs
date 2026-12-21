//! OSS-pure `flywheel` plugin (`impromptu-flywheel`, in-process + OOP) owning Impromptu's
//! declarative `[flywheel]` config schema, fail-closed `LandingGate` (`store.commit.before`),
//! automatic & on-demand `WorkspaceCleaner` (`store.commit.after` + `flywheel_cleanup` tool +
//! `flywheel/cleanup` RPC), and bundled Impromptu development skills.

pub mod channel;
pub mod cleanup;
pub mod config;
pub mod landing_gate;

pub use channel::{
    build_cleanup_reply_commit, cleanup_reply_message_id, flywheel_channel_node_body,
    flywheel_channel_node_tags, sync_store_channel, task_root_message_id, ChannelPopulator,
    ChannelSyncReport, ChannelSyncReq, CHANNEL_GROUP_NAME, FLYWHEEL_CHANNEL,
    FLYWHEEL_CHANNEL_DESCRIPTION, FLYWHEEL_CHANNEL_LABEL, FLYWHEEL_CHANNEL_NODE_ID,
    FLYWHEEL_CHANNEL_ORDER, FLYWHEEL_CHANNEL_TAG, METHOD_FLYWHEEL_CHANNEL_SYNC,
    TAG_FLYWHEEL_TASK_ROOT, TAG_PLUGIN_CHANNEL,
};

pub use cleanup::{
    run_store_cleanup, CleanupReport, CleanupReq, PreservedEntry, WorkspaceCleaner,
    CLEANUP_GROUP_NAME, EVENT_TRACE_CLEANUP,
};
pub use config::{
    sanitize_slug, CleanupConfig, FlywheelConfig, LandingConfig, PromotionConfig, VerifyConfig,
    WorkspaceFlywheelConfig, WorkspaceMode, DEFAULT_REQUIRED_APPROVALS, DEFAULT_STALE_TTL_SECS,
    DEFAULT_TMP_GRACE_SECS, DEFAULT_TMP_PREFIXES,
};
pub use landing_gate::{LandingGate, EVENT_TRACE_LANDING_BLOCKED, LANDING_GATE_NAME};

use impromptu_core::config::try_load_config_section;
use impromptu_core::plugin::{
    CallbackDecl, CallbackMode, ConfigReloadParams, ConfigReloadResult, EmitMsg, EventParams,
    HelloParams, PluginPeerSlot, StateView, ToolDecl, CORE_PLUGIN_RPC_VERSION,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::{lock_or_recover, BoxFut, Context, Func, Input, Output, Plugin, StateFn};
use impromptu_store::{
    human_caller, resolve_shared_store_socket_path, Caller, RpcStoreOpener, Store, StoreOpener,
    StoreTarget, EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE, STORE_PRINCIPAL,
    STORE_SOCKET_ENV,
};
use impromptu_turn::plugin::{tool_decl_from_func, EventHandleResult, PluginBuilder};
use impromptu_turn::{ContextToolExt, DoorClass, FuncToolExt};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use tokio::io::{AsyncRead, AsyncWrite};

pub const PLUGIN_NAME: &str = "flywheel";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;
pub const FLYWHEEL_PLUGIN_TOML: &str = include_str!("../plugin.toml");
pub const FLYWHEEL_BIN_NAME: &str = "impromptu-flywheel";
pub const METHOD_FLYWHEEL_CLEANUP: &str = "flywheel/cleanup";

/// Agent-scope capability `core::Plugin` exposing `flywheel_cleanup`.
#[derive(Clone)]
pub struct Flywheel {
    pub store: Store,
    pub caller: Caller,
    pub config: FlywheelConfig,
}

impl Flywheel {
    pub fn new(store: Store, caller: Caller, config: FlywheelConfig) -> Self {
        Self { store, caller, config }
    }
}

impl Plugin for Flywheel {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.config.validate()?;
        let slot =
            StoreSlot::with_store(self.store.clone(), self.caller.clone(), self.config.clone());
        ctx.tool(build_cleanup_tool(&slot));
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
struct GroupFlags {
    agent_enabled: bool,
    landing_gate_enabled: bool,
    cleanup_enabled: bool,
    channel_enabled: bool,
    /// True when this plugin instance owns the store-scoped `flywheel_channel` group (as opposed
    /// to an agent-only host whose `group_configs` omits store groups).
    manages_channel: bool,
}

impl Default for GroupFlags {
    fn default() -> Self {
        Self {
            agent_enabled: true,
            landing_gate_enabled: true,
            cleanup_enabled: true,
            channel_enabled: true,
            manages_channel: true,
        }
    }
}

fn resolve_group_flags(
    groups: &BTreeMap<String, impromptu_core::plugin::GroupConfigEntry>,
) -> GroupFlags {
    if groups.is_empty() {
        return GroupFlags::default();
    }
    GroupFlags {
        agent_enabled: groups.get(PLUGIN_NAME).is_some_and(|g| g.enabled),
        landing_gate_enabled: groups.get(LANDING_GATE_NAME).is_some_and(|g| g.enabled),
        cleanup_enabled: groups.get(CLEANUP_GROUP_NAME).is_some_and(|g| g.enabled),
        channel_enabled: groups.get(CHANNEL_GROUP_NAME).is_some_and(|g| g.enabled),
        manages_channel: groups.contains_key(CHANNEL_GROUP_NAME)
            || groups.contains_key(LANDING_GATE_NAME)
            || groups.contains_key(CLEANUP_GROUP_NAME),
    }
}

fn is_privileged_caller(caller: &Caller) -> bool {
    caller.is_human() || caller.is_store()
}

#[derive(Clone, Default)]
struct PendingStoreSpec {
    preconfigured: bool,
    is_store_host: bool,
    target: Option<StoreTarget>,
    cfg_path: Option<PathBuf>,
    config: FlywheelConfig,
    caller: Caller,
}

#[derive(Clone, Default)]
struct StoreSlot {
    inner: Arc<Mutex<(Option<Store>, PendingStoreSpec)>>,
    store_socket: Option<PathBuf>,
    env: BTreeMap<String, String>,
}

impl StoreSlot {
    fn with_store(store: Store, caller: Caller, config: FlywheelConfig) -> Self {
        Self {
            inner: Arc::new(Mutex::new((
                Some(store),
                PendingStoreSpec {
                    preconfigured: true,
                    is_store_host: false,
                    target: None,
                    cfg_path: None,
                    config,
                    caller,
                },
            ))),
            store_socket: None,
            env: BTreeMap::new(),
        }
    }

    fn with_env(env: &BTreeMap<String, String>) -> Self {
        let store_socket = env
            .get(impromptu_store::STORE_SOCKET_ENV)
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        Self {
            inner: Arc::new(Mutex::new((None, PendingStoreSpec::default()))),
            store_socket,
            env: env.clone(),
        }
    }

    fn env_var(&self, key: &str) -> Option<String> {
        self.env
            .get(key)
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .or_else(|| std::env::var(key).ok().filter(|s| !s.trim().is_empty()))
    }

    fn is_preconfigured(&self) -> bool {
        lock_or_recover(&self.inner).1.preconfigured
    }

    fn is_store_host(&self) -> bool {
        lock_or_recover(&self.inner).1.is_store_host
    }

    fn existing_shared_socket(&self, target: &StoreTarget) -> Option<PathBuf> {
        if let Some(ref sock) = self.store_socket {
            return sock.exists().then(|| sock.clone());
        }
        if let Some(raw) = self.env_var(STORE_SOCKET_ENV) {
            let sock = PathBuf::from(raw);
            return sock.exists().then_some(sock);
        }
        match target {
            StoreTarget::Sqlite(p) => {
                let sock = resolve_shared_store_socket_path(p);
                sock.exists().then_some(sock)
            }
            _ => None,
        }
    }

    fn can_backfill_on_hello(&self) -> bool {
        let (has_open, spec) = {
            let g = lock_or_recover(&self.inner);
            (g.0.is_some(), g.1.clone())
        };
        if !is_privileged_caller(&spec.caller) {
            return false;
        }
        if has_open {
            return true;
        }
        let Some(ref target) = spec.target else {
            return false;
        };
        if spec.is_store_host {
            // Only dial back into an already-bound shared Store socket so a store-hosted OOP
            // plugin never recursively spawns a second `impromptu-store` child. (In-process and
            // stdio stores without a shared socket backfill via `ChannelPopulator::on_after`.)
            return self.existing_shared_socket(target).is_some();
        }
        match target {
            StoreTarget::Memory => false,
            StoreTarget::Uri(u) => !u.trim().to_ascii_lowercase().starts_with("memory:"),
            StoreTarget::Sqlite(_) => true,
        }
    }

    fn existing_store(&self) -> Option<Store> {
        lock_or_recover(&self.inner).0.clone()
    }

    fn configure_from_hello(
        &self,
        params: &HelloParams,
        cfg: FlywheelConfig,
    ) -> Result<(), String> {
        let principal_raw = params
            .host
            .principal
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| self.env_var("IMP_PRINCIPAL").map(|s| s.trim().to_string()))
            .or_else(|| {
                let id = params.agent_id.trim();
                (!id.is_empty()).then(|| id.to_string())
            });
        // Store-scoped OOP hosts pass `principal = "store"`. External `store/commit` RPCs
        // unconditionally reject `"store"` even for admin sessions, so use the canonical
        // privileged `human_caller()` (matching `consolidate_main_channel` and UI channel sync;
        // enforced server-side by the RPC session's admin/principal token, never escalating an
        // `agent:*`-bound session).
        let is_store_host =
            principal_raw.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(STORE_PRINCIPAL));
        let caller = if is_store_host {
            human_caller()
        } else {
            match principal_raw.as_deref() {
                Some(raw) => Caller::from_external(raw)?,
                None => Caller::agent(PLUGIN_NAME)?,
            }
        };
        let raw_target = params
            .host
            .store_target
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.env_var("IMP_STORE_TARGET"))
            .or_else(|| self.env_var("IMP_STORE_PATH"));
        let target = raw_target.as_deref().map(StoreTarget::parse).transpose()?;
        let cfg_path = params
            .host
            .config_path
            .clone()
            .or_else(|| self.env_var("IMP_CONFIG_PATH").map(PathBuf::from));
        let mut g = lock_or_recover(&self.inner);
        g.1.is_store_host = is_store_host;
        g.1.target = target;
        g.1.cfg_path = cfg_path;
        g.1.config = cfg;
        g.1.caller = caller;
        Ok(())
    }

    fn update_config(&self, cfg: FlywheelConfig) {
        lock_or_recover(&self.inner).1.config = cfg;
    }

    fn current_config_and_caller(&self) -> (FlywheelConfig, Caller) {
        let g = lock_or_recover(&self.inner);
        (g.1.config.clone(), g.1.caller.clone())
    }

    fn get_or_open(&self) -> Result<Store, String> {
        self.get_or_open_inner(false)
    }

    fn get_or_open_inner(&self, require_shared_socket_for_store_host: bool) -> Result<Store, String> {
        let spec = {
            let g = lock_or_recover(&self.inner);
            if let Some(ref st) = g.0 {
                return Ok(st.clone());
            }
            g.1.clone()
        };
        let target = spec
            .target
            .ok_or_else(|| "flywheel: no Store target configured".to_string())?;
        let mut opener = RpcStoreOpener::from_config_path(spec.cfg_path.as_deref())?;
        if let Some(ref sock) = self.store_socket {
            opener = opener.with_store_socket(sock.clone());
        } else if spec.is_store_host {
            match self.existing_shared_socket(&target) {
                Some(sock) => opener = opener.with_store_socket(sock),
                None if require_shared_socket_for_store_host => {
                    return Err("flywheel: no active shared Store socket for store-host backfill"
                        .to_string());
                }
                None => {}
            }
        }
        let store = opener.open(&target)?;
        let mut g = lock_or_recover(&self.inner);
        g.0 = Some(store.clone());
        Ok(store)
    }
}

fn resolve_flywheel_config(
    cfg_path: Option<&std::path::Path>,
    top_cfg: &Value,
    group_configs: &BTreeMap<String, impromptu_core::plugin::GroupConfigEntry>,
) -> Result<FlywheelConfig, String> {
    let mut layers: Vec<Value> = Vec::new();
    if let Some(path) = cfg_path.filter(|p| p.is_file()) {
        let sec = try_load_config_section::<Value>(path, "flywheel")
            .map_err(|e| format!("invalid [flywheel] config in '{}': {e}", path.display()))?;
        if !sec.is_null() {
            if !sec.is_object() {
                return Err(format!(
                    "invalid [flywheel] config in '{}': expected a table/object",
                    path.display()
                ));
            }
            layers.push(sec);
        }
    }
    if !top_cfg.is_null() {
        if !top_cfg.is_object() {
            return Err("invalid [flywheel] plugin config: expected a table/object".to_string());
        }
        if !top_cfg.as_object().is_some_and(|m| m.is_empty()) {
            layers.push(top_cfg.clone());
        }
    }
    for key in [PLUGIN_NAME, LANDING_GATE_NAME, CLEANUP_GROUP_NAME, CHANNEL_GROUP_NAME] {
        if let Some(entry) = group_configs.get(key) {
            if !entry.config.is_null() {
                if !entry.config.is_object() {
                    return Err(format!("invalid [plugins.{key}] config: expected a table/object"));
                }
                if !entry.config.as_object().is_some_and(|m| m.is_empty()) {
                    layers.push(entry.config.clone());
                }
            }
        }
    }
    let refs: Vec<&Value> = layers.iter().collect();
    FlywheelConfig::from_merged_layers(&refs)
}

fn build_cleanup_tool(slot: &StoreSlot) -> Func {
    let slot_c = slot.clone();
    Func::tool_typed_with_door(
        "flywheel_cleanup",
        "Idempotently reap finished ephemeral task workers, remove verified-clean completed workspaces inside workspace.root, and prune closed-task scratch directories.",
        DoorClass::TwoWay,
        move |req: CleanupReq, _inp: Input| {
            let slot = slot_c.clone();
            async move {
                let store = slot.get_or_open()?;
                let (cfg, caller) = slot.current_config_and_caller();
                let report = run_store_cleanup(&store, &caller, &cfg, &req).await?;
                Ok(Output {
                    value: serde_json::to_value(&report)
                        .map_err(|e| format!("encode cleanup report: {e}"))?,
                    ..Output::default()
                })
            }
        },
    )
}

fn out_to_event_result(out: Output) -> EventHandleResult {
    let emit = out
        .emit
        .into_iter()
        .map(|em| {
            let targets: Vec<String> = em
                .meta
                .get("targets")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            EmitMsg {
                kind: em.kind,
                payload: em.payload,
                parts: Vec::new(),
                priority: em.priority,
                targets,
            }
        })
        .collect();
    EventHandleResult { state_patch: out.state_patch, emit, ..Default::default() }
}

fn build_plugin_from_slot(slot: StoreSlot) -> PluginBuilder {
    let peer_slot = PluginPeerSlot::new();
    let cfg_slot = Arc::new(RwLock::new(FlywheelConfig::default()));
    let flags_slot = Arc::new(Mutex::new(GroupFlags::default()));
    let cfg_path_slot: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));

    let before_cb = CallbackDecl {
        pattern: EVENT_STORE_COMMIT_BEFORE.to_string(),
        mode: CallbackMode::Blocking,
        state: StateView::Full,
        include_state: true,
        ..CallbackDecl::default()
    };
    let after_cb = CallbackDecl {
        pattern: EVENT_STORE_COMMIT_AFTER.to_string(),
        mode: CallbackMode::Blocking,
        state: StateView::Full,
        include_state: true,
        ..CallbackDecl::default()
    };
    let reload_cbs = vec![before_cb.clone(), after_cb.clone()];
    let tool_func = build_cleanup_tool(&slot);
    let reload_tools: Vec<ToolDecl> = vec![tool_decl_from_func(&tool_func, None)];

    let slot_hello = slot.clone();
    let slot_reload = slot.clone();
    let slot_rpc = slot.clone();
    let slot_sync_rpc = slot.clone();
    let cfg_hello = Arc::clone(&cfg_slot);
    let cfg_reload = Arc::clone(&cfg_slot);
    let cfg_ev = Arc::clone(&cfg_slot);
    let flags_hello = Arc::clone(&flags_slot);
    let flags_reload = Arc::clone(&flags_slot);
    let flags_ev = Arc::clone(&flags_slot);
    let flags_sync_rpc = Arc::clone(&flags_slot);
    let path_hello = Arc::clone(&cfg_path_slot);
    let path_reload = Arc::clone(&cfg_path_slot);
    let peer_ev = peer_slot.clone();

    PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .with_slot(peer_slot)
        .config::<FlywheelConfig>()
        .callbacks([before_cb, after_cb])
        .tool_funcs([tool_func])
        .on_hello(move |params, reply, _| {
            let flags = resolve_group_flags(&params.group_configs);
            *lock_or_recover(&flags_hello) = flags;
            reply.events.retain(|cb| match cb.pattern.as_str() {
                EVENT_STORE_COMMIT_BEFORE => flags.landing_gate_enabled,
                EVENT_STORE_COMMIT_AFTER => flags.cleanup_enabled || flags.channel_enabled,
                _ => true,
            });
            if !flags.agent_enabled {
                reply.tools.clear();
            }
            let cfg_path = params
                .host
                .config_path
                .clone()
                .or_else(|| slot_hello.env_var("IMP_CONFIG_PATH").map(PathBuf::from));
            let cfg =
                resolve_flywheel_config(cfg_path.as_deref(), &params.config, &params.group_configs)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            *lock_or_recover(&path_hello) = cfg_path;
            *cfg_hello.write().unwrap_or_else(|e| e.into_inner()) = cfg.clone();
            if slot_hello.is_preconfigured() {
                slot_hello.update_config(cfg);
            } else {
                let should_backfill = flags.channel_enabled && cfg.enabled;
                slot_hello
                    .configure_from_hello(&params, cfg)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                if should_backfill && slot_hello.can_backfill_on_hello() {
                    let slot_bg = slot_hello.clone();
                    let flags_bg = Arc::clone(&flags_hello);
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            tokio::task::yield_now().await;
                            let _ = tokio::task::spawn_blocking(move || {
                                match slot_bg.get_or_open_inner(true) {
                                    Ok(store) => {
                                        let (mut cfg, caller) = slot_bg.current_config_and_caller();
                                        cfg.enabled =
                                            cfg.enabled && lock_or_recover(&flags_bg).channel_enabled;
                                        if let Err(e) = sync_store_channel(
                                            &store,
                                            &caller,
                                            &cfg,
                                            &ChannelSyncReq::default(),
                                        ) {
                                            eprintln!(
                                                "[flywheel] startup channel sync failed: {e}"
                                            );
                                        }
                                    }
                                    Err(e) => {
                                        eprintln!(
                                            "[flywheel] startup channel sync skipped: {e}"
                                        );
                                    }
                                }
                            })
                            .await;
                        });
                    }
                }
            }
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let slot_reload = slot_reload.clone();
            let cfg_reload = Arc::clone(&cfg_reload);
            let flags_reload = Arc::clone(&flags_reload);
            let path_reload = Arc::clone(&path_reload);
            let reload_tools = reload_tools.clone();
            let reload_cbs = reload_cbs.clone();
            async move {
                let flags = if params.group_configs.is_empty() {
                    *lock_or_recover(&flags_reload)
                } else {
                    resolve_group_flags(&params.group_configs)
                };
                let cfg_path = lock_or_recover(&path_reload).clone();
                let cfg = resolve_flywheel_config(
                    cfg_path.as_deref(),
                    &params.config,
                    &params.group_configs,
                )
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                *lock_or_recover(&flags_reload) = flags;
                *cfg_reload.write().unwrap_or_else(|e| e.into_inner()) = cfg.clone();
                slot_reload.update_config(cfg.clone());

                if let Some(store) = slot_reload.existing_store() {
                    let (_, caller) = slot_reload.current_config_and_caller();
                    if is_privileged_caller(&caller)
                        && (flags.manages_channel || slot_reload.is_store_host())
                    {
                        let mut eff_cfg = cfg;
                        eff_cfg.enabled = eff_cfg.enabled && flags.channel_enabled;
                        let _ = tokio::task::spawn_blocking(move || {
                            sync_store_channel(
                                &store,
                                &caller,
                                &eff_cfg,
                                &ChannelSyncReq { metadata_only: true },
                            )
                        })
                        .await
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                    }
                }

                let mut active_groups = Vec::new();
                if flags.agent_enabled {
                    active_groups.push(PLUGIN_NAME.to_string());
                }
                if flags.landing_gate_enabled {
                    active_groups.push(LANDING_GATE_NAME.to_string());
                }
                if flags.cleanup_enabled {
                    active_groups.push(CLEANUP_GROUP_NAME.to_string());
                }
                if flags.channel_enabled {
                    active_groups.push(CHANNEL_GROUP_NAME.to_string());
                }
                let tools = if flags.agent_enabled { reload_tools } else { Vec::new() };
                let events = reload_cbs
                    .into_iter()
                    .filter(|cb| match cb.pattern.as_str() {
                        EVENT_STORE_COMMIT_BEFORE => flags.landing_gate_enabled,
                        EVENT_STORE_COMMIT_AFTER => flags.cleanup_enabled || flags.channel_enabled,
                        _ => true,
                    })
                    .collect();
                Ok(ConfigReloadResult { ok: true, active_groups, tools, events })
            }
        })
        .on_event_handle(move |ev: EventParams| {
            let cfg_ev = Arc::clone(&cfg_ev);
            let flags_ev = Arc::clone(&flags_ev);
            let peer_ev = peer_ev.clone();
            async move {
                let flags = *lock_or_recover(&flags_ev);
                let cfg = cfg_ev.read().unwrap_or_else(|e| e.into_inner()).clone();
                let state_fn: StateFn =
                    Arc::new(move |key: String| -> BoxFut<Result<Option<Value>, String>> {
                        let peer = peer_ev.clone();
                        Box::pin(
                            async move { peer.state_get(&key).await.map_err(|e| e.to_string()) },
                        )
                    });
                match ev.kind.as_str() {
                    EVENT_STORE_COMMIT_BEFORE if flags.landing_gate_enabled => {
                        let out = LandingGate::new(cfg)
                            .on_before(&ev.payload, &state_fn)
                            .await
                            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                        Ok(out_to_event_result(out))
                    }
                    EVENT_STORE_COMMIT_AFTER if flags.channel_enabled || flags.cleanup_enabled => {
                        let mut merged = Output::default();
                        if flags.channel_enabled {
                            let ch_out = ChannelPopulator::new(cfg.clone())
                                .on_after(&ev.payload, &state_fn)
                                .await
                                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                            merged.emit.extend(ch_out.emit);
                        }
                        if flags.cleanup_enabled {
                            let cl_out = WorkspaceCleaner::new(cfg)
                                .on_after(&ev.payload, &state_fn)
                                .await
                                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                            merged.emit.extend(cl_out.emit);
                        }
                        Ok(out_to_event_result(merged))
                    }
                    _ => Ok(EventHandleResult::default()),
                }
            }
        })
        .rpc_method(METHOD_FLYWHEEL_CLEANUP, move |req: CleanupReq| {
            let slot = slot_rpc.clone();
            async move {
                let store = slot
                    .get_or_open()
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (cfg, caller) = slot.current_config_and_caller();
                run_store_cleanup(&store, &caller, &cfg, &req)
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
            }
        })
        .rpc_method(METHOD_FLYWHEEL_CHANNEL_SYNC, move |req: ChannelSyncReq| {
            let slot = slot_sync_rpc.clone();
            let flags_sync = Arc::clone(&flags_sync_rpc);
            async move {
                tokio::task::spawn_blocking(move || {
                    let store = slot
                        .get_or_open()
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                    let (mut cfg, caller) = slot.current_config_and_caller();
                    let flags = *lock_or_recover(&flags_sync);
                    if flags.manages_channel || slot.is_store_host() {
                        cfg.enabled = cfg.enabled && flags.channel_enabled;
                    }
                    sync_store_channel(&store, &caller, &cfg, &req)
                        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
                })
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e.to_string()))?
            }
        })
}

/// Runs the `flywheel` OOP plugin over stdin/stdout JSON-RPC.
pub async fn run_stdio_plugin() -> Result<(), String> {
    build_plugin_from_slot(StoreSlot::default()).serve_stdio().await
}

/// Runs the `flywheel` plugin over an arbitrary in-process duplex stream with per-plugin env.
pub async fn run_plugin_io_with_env<R, W>(
    r: R,
    w: W,
    env: &BTreeMap<String, String>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    build_plugin_from_slot(StoreSlot::with_env(env)).serve_io(r, w).await
}

/// Runs the `flywheel` plugin over an arbitrary stream bound to a pre-opened [`Store`] (for tests).
pub async fn run_plugin_io_with_store<R, W>(
    r: R,
    w: W,
    store: Store,
    caller: Caller,
    config: FlywheelConfig,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    build_plugin_from_slot(StoreSlot::with_store(store, caller, config)).serve_io(r, w).await
}
