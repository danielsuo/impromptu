//! In-process [`Views`] plugin, [`ViewsStoreSlot`], manifest-synced `view_*` tools (with Gemini/
//! OpenAPI-clean JSON Schemas — zero `"const"` or `"oneOf"`), `views/*` `core::rpc` v1 methods,
//! and `PluginBuilder`-backed `impromptu-views` OOP server (`specs/views.md` §§3.1, 6, 9 M1).

use crate::lifecycle::{ViewsEngine, ViewsError};
use crate::model::*;
use crate::validate::validate_standalone_payload;
use impromptu_core::plugin::{
    find_builtin_plugin_bin, ConfigReloadParams, ConfigReloadResult, GroupConfigEntry, HelloParams,
    ToolDecl, METHOD_CONFIG_RELOAD, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{
    MethodSpec, RpcError, RpcErrorCode, RPC_CANCEL_METHOD, RPC_METHODS_METHOD,
};
use impromptu_core::{lock_or_recover, Context, Func, Input, Output, Plugin};
use impromptu_store::{
    is_store_principal, resolve_configured_store_target, Caller, RpcStoreOpener, Store,
    StoreConfig, StoreOpener, StoreTarget, STORE_SOCKET_ENV,
};
use impromptu_turn::plugin::{contract_method_spec, tool_decl_from_func, PluginBuilder};
use impromptu_turn::{ContextToolExt, ContextTurnExt, DoorClass, FuncToolExt, META_TOOL_SCHEMA};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};

pub const VIEWS_CONSUMED_EVENTS: &[&str] = &[];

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

#[derive(Clone, Default)]
struct PendingStoreSpec {
    preconfigured: bool,
    recovered_on_open: bool,
    lifecycle_enabled: bool,
    target: Option<StoreTarget>,
    cfg_path: Option<PathBuf>,
    config: ViewsConfig,
    caller: Caller,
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

fn resolve_input_caller(inp: &Input, fallback: Caller) -> Result<Caller, String> {
    if let Some(ctx) = inp.ctx.as_ref() {
        let trusted = ctx.trusted();
        if let Some(raw) = trusted
            .get("caller")
            .or_else(|| trusted.get("principal"))
            .and_then(Value::as_str)
            .and_then(non_store_principal)
        {
            return Caller::from_external(&raw);
        }
    }
    Ok(fallback)
}

/// Lazy/preconfigured Store + [`ViewsEngine`] slot shared across in-process tools and OOP RPCs.
#[derive(Clone, Default)]
pub struct ViewsStoreSlot {
    inner: Arc<Mutex<(Option<Arc<ViewsEngine>>, PendingStoreSpec)>>,
    open_lock: Arc<Mutex<()>>,
    store_socket: Option<PathBuf>,
    env: BTreeMap<String, String>,
}

impl ViewsStoreSlot {
    pub fn with_store(store: Arc<Store>, caller: Caller, config: ViewsConfig) -> Self {
        Self::with_engine(Arc::new(ViewsEngine::new(store)), caller, config)
    }

    pub fn with_engine(engine: Arc<ViewsEngine>, caller: Caller, config: ViewsConfig) -> Self {
        Self {
            inner: Arc::new(Mutex::new((
                Some(engine),
                PendingStoreSpec {
                    preconfigured: true,
                    recovered_on_open: false,
                    lifecycle_enabled: true,
                    target: None,
                    cfg_path: None,
                    config,
                    caller,
                },
            ))),
            open_lock: Arc::new(Mutex::new(())),
            store_socket: None,
            env: BTreeMap::new(),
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
        }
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
        let target = raw_target.as_deref().map(StoreTarget::parse).transpose()?;
        let cfg_path = params
            .host
            .config_path
            .clone()
            .or_else(|| self.env_var("IMP_CONFIG_PATH").map(PathBuf::from));
        let mut g = lock_or_recover(&self.inner);
        g.0 = None;
        g.1.recovered_on_open = false;
        g.1.lifecycle_enabled = flags.lifecycle_enabled;
        g.1.target = target;
        g.1.cfg_path = cfg_path;
        g.1.config = cfg;
        g.1.caller = caller;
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
        let mut g = lock_or_recover(&self.inner);
        let store_changed = next_cfg.store_id != g.1.config.store_id;
        g.1.config = next_cfg;
        g.1.lifecycle_enabled = flags.lifecycle_enabled;
        if store_changed && !g.1.preconfigured {
            g.0 = None;
            g.1.recovered_on_open = false;
        }
        Ok(())
    }

    fn maybe_run_startup_recovery(&self, eng: &ViewsEngine) {
        let maybe_ctx = {
            let mut g = lock_or_recover(&self.inner);
            if g.1.recovered_on_open || !g.1.lifecycle_enabled {
                None
            } else {
                g.1.recovered_on_open = true;
                let cfg = g.1.config.clone();
                let ui_dir = cfg.effective_ui_dir(g.1.cfg_path.as_deref());
                Some((g.1.caller.clone(), cfg, ui_dir))
            }
        };
        if let Some((caller, cfg, ui_dir)) = maybe_ctx {
            if eng
                .recover(&caller, &cfg, ui_dir.as_deref(), &ViewRecoverReq::default())
                .is_err()
            {
                lock_or_recover(&self.inner).1.recovered_on_open = false;
            }
        }
    }

    pub fn try_get_or_open(&self) -> Result<Option<Arc<ViewsEngine>>, String> {
        if let Some(cloned) = {
            let g = lock_or_recover(&self.inner);
            if g.0.is_none() && g.1.target.is_none() {
                return Ok(None);
            }
            g.0.as_ref().map(Arc::clone)
        } {
            self.maybe_run_startup_recovery(&cloned);
            return Ok(Some(cloned));
        }
        let _open_guard = lock_or_recover(&self.open_lock);
        let spec = {
            let g = lock_or_recover(&self.inner);
            if let Some(ref eng) = g.0 {
                let cloned = Arc::clone(eng);
                drop(g);
                drop(_open_guard);
                self.maybe_run_startup_recovery(&cloned);
                return Ok(Some(cloned));
            }
            if g.1.target.is_none() {
                return Ok(None);
            }
            g.1.clone()
        };
        let Some(ref target) = spec.target else {
            return Ok(None);
        };
        let socket_override = self
            .store_socket
            .clone()
            .or_else(|| self.env_var(STORE_SOCKET_ENV).map(PathBuf::from));
        let opener = RpcStoreOpener::from_config_path(spec.cfg_path.as_deref())?
            .with_optional_store_socket(socket_override.as_deref());
        let store = opener
            .open(target)
            .map_err(|e| format!("views store open: {e}"))?;
        let eng = Arc::new(ViewsEngine::new(Arc::new(store)));
        let active = {
            let mut g = lock_or_recover(&self.inner);
            if let Some(ref existing) = g.0 {
                Arc::clone(existing)
            } else {
                g.0 = Some(Arc::clone(&eng));
                eng
            }
        };
        self.maybe_run_startup_recovery(&active);
        Ok(Some(active))
    }

    pub fn engine_for_store(&self, requested_store: Option<&str>) -> Result<Arc<ViewsEngine>, String> {
        let (preconfigured, cfg_path, cfg_store_id) = {
            let g = lock_or_recover(&self.inner);
            (
                g.1.preconfigured,
                g.1.cfg_path.clone(),
                g.1.config.store_id.clone(),
            )
        };
        let explicit = requested_store.map(str::trim).filter(|s| !s.is_empty());
        let effective =
            explicit.or_else(|| cfg_store_id.as_deref().map(str::trim).filter(|s| !s.is_empty()));
        if let Some(raw) = effective {
            if explicit.is_none() && preconfigured && cfg_path.is_none() {
                return self.try_get_or_open()?.ok_or_else(|| {
                    "views plugin requires a Store target (IMP_STORE_TARGET / host.store_target)"
                        .to_string()
                });
            }
            let target = resolve_store_target(raw, cfg_path.as_deref())?;
            let socket_override = self
                .store_socket
                .clone()
                .or_else(|| self.env_var(STORE_SOCKET_ENV).map(PathBuf::from));
            let opener = RpcStoreOpener::from_config_path(cfg_path.as_deref())?
                .with_optional_store_socket(socket_override.as_deref());
            let store = opener
                .open(&target)
                .map_err(|e| format!("views store open '{raw}': {e}"))?;
            return Ok(Arc::new(ViewsEngine::new(Arc::new(store))));
        }
        self.try_get_or_open()?.ok_or_else(|| {
            "views plugin requires a Store target (IMP_STORE_TARGET / host.store_target)".into()
        })
    }
}

fn is_direct_store_target_syntax(raw: &str) -> bool {
    raw.eq_ignore_ascii_case("memory")
        || raw.eq_ignore_ascii_case(":memory:")
        || raw.contains("://")
        || raw.contains('/')
        || raw.contains('\\')
        || raw.ends_with(".db")
        || raw.ends_with(".sqlite")
}

fn resolve_store_target(raw: &str, cfg_path: Option<&Path>) -> Result<StoreTarget, String> {
    if let Some(cp) = cfg_path.filter(|p| p.exists()) {
        let loaded = StoreConfig::load_from_path(Some(cp))?;
        let atts = loaded.effective_attachments()?;
        if let Some(att) = atts.iter().find(|a| a.alias.eq_ignore_ascii_case(raw)) {
            let resolved = resolve_configured_store_target(att.path.as_deref(), Some(cp))?;
            return StoreTarget::parse(&resolved);
        }
    }
    if is_direct_store_target_syntax(raw) {
        let resolved = resolve_configured_store_target(Some(raw), cfg_path)?;
        return StoreTarget::parse(&resolved);
    }
    Err(format!(
        "unknown store alias '{raw}': configure [stores.{raw}] in config.toml"
    ))
}

fn views_err_to_rpc(err: ViewsError) -> RpcError {
    let code = match err {
        ViewsError::Invalid(_) => RpcErrorCode::InvalidParams,
        ViewsError::NotFound(_) => RpcErrorCode::NotFound,
        ViewsError::Forbidden(_) => RpcErrorCode::Forbidden,
        ViewsError::Conflict(_) => RpcErrorCode::PreconditionFailed,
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
    pub fn new(store: Arc<Store>, caller: Caller, config: ViewsConfig) -> Self {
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
                move |req: ViewClassListReq, _inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let eng = s.engine_for_store(req.store.as_deref())?;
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
                move |req: ViewClassGetReq, _inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (cfg, ui_dir, _) = s.current_context();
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
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (cfg, ui_dir, fb) = s.current_context();
                        let caller = resolve_input_caller(&inp, fb)?;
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
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (cfg, ui_dir, fb) = s.current_context();
                        let caller = resolve_input_caller(&inp, fb)?;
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
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (cfg, ui_dir, fb) = s.current_context();
                        let caller = resolve_input_caller(&inp, fb)?;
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
                move |req: ViewClassDeletePlanReq, _inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (cfg, ui_dir, _) = s.current_context();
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
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (cfg, ui_dir, fb) = s.current_context();
                        let caller = resolve_input_caller(&inp, fb)?;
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
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (cfg, ui_dir, fb) = s.current_context();
                        let caller = resolve_input_caller(&inp, fb)?;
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
                "List placed View Instances filtered by class, workspace, surface, or lifecycle (read-only).",
                move |req: ViewInstanceListReq, _inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let eng = s.engine_for_store(req.store.as_deref())?;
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
                "Instantiate or clone a View Instance on a target workspace/surface with schema-validated param_values and cycle-checked link_bindings.",
                move |req: ViewInstanceCreateReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (_, _, fb) = s.current_context();
                        let caller = resolve_input_caller(&inp, fb)?;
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
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (_, _, fb) = s.current_context();
                        let caller = resolve_input_caller(&inp, fb)?;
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
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (_, _, fb) = s.current_context();
                        let caller = resolve_input_caller(&inp, fb)?;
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
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (cfg, _, fb) = s.current_context();
                        let caller = resolve_input_caller(&inp, fb)?;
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
                move |req: ViewRecordListReq, _inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let eng = s.engine_for_store(req.store.as_deref())?;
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
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (_, _, fb) = s.current_context();
                        let caller = resolve_input_caller(&inp, fb)?;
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
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (_, _, fb) = s.current_context();
                        let caller = resolve_input_caller(&inp, fb)?;
                        json_output(&eng.record_delete(&caller, &req).map_err(String::from)?)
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
                TOOL_VIEW_RECOVER,
                "Idempotently replay incomplete view_deletion_journal entries, reap expired soft_closed instances and expired .trash/ View Class artifacts, and optionally reconcile drifted widgets/<slug>.view.json mirrors.",
                move |req: ViewRecoverReq, inp: Input| {
                    let s = s.clone();
                    run_blocking_tool(move || {
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (cfg, ui_dir, fb) = s.current_context();
                        let caller = resolve_input_caller(&inp, fb)?;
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

pub fn build_plugin_from_slot(slot: ViewsStoreSlot) -> PluginBuilder {
    let tools = build_views_tools(&slot);
    let reload_tools: Vec<ToolDecl> = tools.iter().map(|f| tool_decl_from_func(f, None)).collect();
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
    let s_rec = slot.clone();
    let s_hello = slot.clone();
    let s_reload = slot;

    PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .config::<ViewsConfig>()
        .tool_funcs(tools)
        .rpc_method(METHOD_VIEWS_CLASS_LIST, move |req: ViewClassListReq| {
            let s = s_cl.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                eng.class_list(&req).map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_CLASS_GET, move |req: ViewClassGetReq| {
            let s = s_cg.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (cfg, ui_dir, _) = s.current_context();
                eng.class_get(&cfg, ui_dir.as_deref(), &req)
                    .map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_CLASS_SAVE, move |req: ViewClassSaveReq| {
            let s = s_cs.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (cfg, ui_dir, caller) = s.current_context();
                eng.class_save(&caller, &cfg, ui_dir.as_deref(), &req)
                    .map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_CLASS_FORK, move |req: ViewClassForkReq| {
            let s = s_cf.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (cfg, ui_dir, caller) = s.current_context();
                eng.class_fork(&caller, &cfg, ui_dir.as_deref(), &req)
                    .map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_CLASS_REVERT, move |req: ViewClassRevertReq| {
            let s = s_cr.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (cfg, ui_dir, caller) = s.current_context();
                eng.class_revert(&caller, &cfg, ui_dir.as_deref(), &req)
                    .map_err(views_err_to_rpc)
            })
        })
        .rpc_method(
            METHOD_VIEWS_CLASS_DELETE_PLAN,
            move |req: ViewClassDeletePlanReq| {
                let s = s_cdp.clone();
                run_blocking_rpc(move || {
                    let eng = s
                        .engine_for_store(req.store.as_deref())
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                    let (cfg, ui_dir, _) = s.current_context();
                    eng.class_delete_plan(&cfg, ui_dir.as_deref(), &req)
                        .map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(METHOD_VIEWS_CLASS_DELETE, move |req: ViewClassDeleteReq| {
            let s = s_cd.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (cfg, ui_dir, caller) = s.current_context();
                eng.class_delete(&caller, &cfg, ui_dir.as_deref(), &req)
                    .map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_CLASS_RESTORE, move |req: ViewClassRestoreReq| {
            let s = s_crs.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (cfg, ui_dir, caller) = s.current_context();
                eng.class_restore(&caller, &cfg, ui_dir.as_deref(), &req)
                    .map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_INSTANCE_LIST, move |req: ViewInstanceListReq| {
            let s = s_il.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                eng.instance_list(&req).map_err(views_err_to_rpc)
            })
        })
        .rpc_method(
            METHOD_VIEWS_INSTANCE_CREATE,
            move |req: ViewInstanceCreateReq| {
                let s = s_ic.clone();
                run_blocking_rpc(move || {
                    let eng = s
                        .engine_for_store(req.store.as_deref())
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                    let (_, _, caller) = s.current_context();
                    eng.instance_create(&caller, &req).map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(
            METHOD_VIEWS_INSTANCE_UPDATE,
            move |req: ViewInstanceUpdateReq| {
                let s = s_iu.clone();
                run_blocking_rpc(move || {
                    let eng = s
                        .engine_for_store(req.store.as_deref())
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                    let (_, _, caller) = s.current_context();
                    eng.instance_update(&caller, &req).map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(METHOD_VIEWS_INSTANCE_MOVE, move |req: ViewInstanceMoveReq| {
            let s = s_im.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (_, _, caller) = s.current_context();
                eng.instance_move(&caller, &req).map_err(views_err_to_rpc)
            })
        })
        .rpc_method(
            METHOD_VIEWS_INSTANCE_DELETE,
            move |req: ViewInstanceDeleteReq| {
                let s = s_id.clone();
                run_blocking_rpc(move || {
                    let eng = s
                        .engine_for_store(req.store.as_deref())
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                    let (cfg, _, caller) = s.current_context();
                    eng.instance_delete(&caller, &cfg, &req)
                        .map_err(views_err_to_rpc)
                })
            },
        )
        .rpc_method(METHOD_VIEWS_RECORD_LIST, move |req: ViewRecordListReq| {
            let s = s_rl.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                eng.record_list(&req).map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_RECORD_SAVE, move |req: ViewRecordSaveReq| {
            let s = s_rs.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (_, _, caller) = s.current_context();
                eng.record_save(&caller, &req).map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_RECORD_DELETE, move |req: ViewRecordDeleteReq| {
            let s = s_rd.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (_, _, caller) = s.current_context();
                eng.record_delete(&caller, &req).map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_RECOVER, move |req: ViewRecoverReq| {
            let s = s_rec.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (cfg, ui_dir, caller) = s.current_context();
                eng.recover(&caller, &cfg, ui_dir.as_deref(), &req)
                    .map_err(views_err_to_rpc)
            })
        })
        .rpc_method(METHOD_VIEWS_VALIDATE, move |req: ViewValidateReq| async move {
            Ok(validate_standalone_payload(
                &req.payload,
                req.paradigm,
                req.mode.unwrap_or_default(),
                req.tainted.unwrap_or(false),
            ))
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
            async move {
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
            }
        })
}

pub fn plugin_builder() -> PluginBuilder {
    build_plugin_from_slot(ViewsStoreSlot::default())
}

pub fn views_plugin_methods() -> Vec<MethodSpec> {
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
        contract_method_spec(m).unwrap_or_else(|| panic!("missing contract method spec: {m}"))
    })
    .collect();
    specs.extend([
        MethodSpec::rpc::<ViewClassListReq, ViewClassListResp>(METHOD_VIEWS_CLASS_LIST),
        MethodSpec::rpc::<ViewClassGetReq, ViewClassGetResp>(METHOD_VIEWS_CLASS_GET),
        MethodSpec::rpc::<ViewClassSaveReq, ViewClassSaveResp>(METHOD_VIEWS_CLASS_SAVE),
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
        MethodSpec::rpc::<ViewInstanceMoveReq, ViewInstanceMoveResp>(METHOD_VIEWS_INSTANCE_MOVE),
        MethodSpec::rpc::<ViewInstanceDeleteReq, ViewInstanceDeleteResp>(
            METHOD_VIEWS_INSTANCE_DELETE,
        ),
        MethodSpec::rpc::<ViewRecordListReq, ViewRecordListResp>(METHOD_VIEWS_RECORD_LIST),
        MethodSpec::rpc::<ViewRecordSaveReq, ViewRecordSaveResp>(METHOD_VIEWS_RECORD_SAVE),
        MethodSpec::rpc::<ViewRecordDeleteReq, ViewRecordDeleteResp>(METHOD_VIEWS_RECORD_DELETE),
        MethodSpec::rpc::<ViewRecoverReq, ViewRecoverResp>(METHOD_VIEWS_RECOVER),
        MethodSpec::rpc::<ViewValidateReq, ViewValidationReport>(METHOD_VIEWS_VALIDATE),
    ]);
    specs.sort_by(|a, b| a.method.cmp(&b.method));
    specs
}

pub fn find_views_bin() -> Option<PathBuf> {
    find_builtin_plugin_bin(
        "IMP_VIEWS_BIN",
        Some("CARGO_BIN_EXE_impromptu-views"),
        VIEWS_BIN_NAME,
    )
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

pub async fn run_stdio_plugin() -> Result<(), String> {
    plugin_builder().serve_stdio().await
}
