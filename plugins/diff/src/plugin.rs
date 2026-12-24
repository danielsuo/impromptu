//! In-process [`Diff`] capability plugin, [`DiffStoreSlot`], `diff_*` tools, `diff/*` RPCs, and
//! `PluginBuilder`-backed `impromptu-diff` OOP server (zero boilerplate `src/rpc.rs`).

use crate::engine::{DiffEngine, DiffError};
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
use impromptu_core::plugin::{
    find_builtin_plugin_bin, ConfigReloadParams, ConfigReloadResult, GroupConfigEntry,
    HelloParams, PluginPeerSlot, ToolDecl, CORE_PLUGIN_RPC_VERSION, METHOD_CONFIG_RELOAD,
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{
    MethodSpec, RpcError, RpcErrorCode, RPC_CANCEL_METHOD, RPC_METHODS_METHOD,
};
use impromptu_core::{lock_or_recover, Context, Func, Input, Output, Plugin};
use impromptu_store::{
    resolve_configured_store_target, Caller, RpcStoreOpener, Store, StoreConfig, StoreOpener,
    StoreTarget, STORE_SOCKET_ENV,
};
use impromptu_turn::plugin::{contract_method_spec, tool_decl_from_func, PluginBuilder};
use impromptu_turn::{ContextToolExt, ContextTurnExt, DoorClass, FuncToolExt};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};

pub const DIFF_CONSUMED_EVENTS: &[&str] = &[];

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
    target: Option<StoreTarget>,
    cfg_path: Option<PathBuf>,
    config: DiffConfig,
    caller: Caller,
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

/// Lazy/preconfigured Store + [`DiffEngine`] handle shared across in-process tools and OOP RPCs.
#[derive(Clone, Default)]
pub struct DiffStoreSlot {
    inner: Arc<Mutex<(Option<Arc<DiffEngine>>, PendingStoreSpec)>>,
    store_socket: Option<PathBuf>,
    env: BTreeMap<String, String>,
}

impl DiffStoreSlot {
    pub fn with_store(store: Arc<Store>, caller: Caller, config: DiffConfig) -> Self {
        Self::with_engine(Arc::new(DiffEngine::new(store)), caller, config)
    }

    pub fn with_engine(engine: Arc<DiffEngine>, caller: Caller, config: DiffConfig) -> Self {
        Self {
            inner: Arc::new(Mutex::new((
                Some(engine),
                PendingStoreSpec {
                    preconfigured: true,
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
        }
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
        let g = lock_or_recover(&self.inner);
        (g.1.config.clone(), g.1.caller.clone())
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
        let target = raw_target.as_deref().map(StoreTarget::parse).transpose()?;
        let cfg_path = params
            .host
            .config_path
            .clone()
            .or_else(|| self.env_var("IMP_CONFIG_PATH").map(PathBuf::from));
        let mut g = lock_or_recover(&self.inner);
        g.0 = None;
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
        }
        Ok(())
    }

    pub fn try_get_or_open(&self) -> Result<Option<Arc<DiffEngine>>, String> {
        let spec = {
            let g = lock_or_recover(&self.inner);
            if let Some(ref eng) = g.0 {
                return Ok(Some(Arc::clone(eng)));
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
        let store = opener.open(target).map_err(|e| format!("diff store open: {e}"))?;
        let eng = Arc::new(DiffEngine::new(Arc::new(store)));
        let mut g = lock_or_recover(&self.inner);
        if let Some(ref existing) = g.0 {
            return Ok(Some(Arc::clone(existing)));
        }
        g.0 = Some(Arc::clone(&eng));
        Ok(Some(eng))
    }

    pub fn engine_for_store(&self, requested_store: Option<&str>) -> Result<Arc<DiffEngine>, String> {
        let (preconfigured, cfg_path, cfg_store_id) = {
            let g = lock_or_recover(&self.inner);
            (g.1.preconfigured, g.1.cfg_path.clone(), g.1.config.store_id.clone())
        };
        let explicit = requested_store.map(str::trim).filter(|s| !s.is_empty());
        let effective =
            explicit.or_else(|| cfg_store_id.as_deref().map(str::trim).filter(|s| !s.is_empty()));
        if let Some(raw) = effective {
            if explicit.is_none() && preconfigured && cfg_path.is_none() {
                return self.try_get_or_open()?.ok_or_else(|| {
                    "diff plugin requires a Store target (IMP_STORE_TARGET / host.store_target)"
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
            let store =
                opener.open(&target).map_err(|e| format!("diff store open '{raw}': {e}"))?;
            return Ok(Arc::new(DiffEngine::new(Arc::new(store))));
        }
        self.try_get_or_open()?.ok_or_else(|| {
            "diff plugin requires a Store target (IMP_STORE_TARGET / host.store_target)".into()
        })
    }
}

fn is_direct_store_target_syntax(raw: &str) -> bool {
    raw.eq_ignore_ascii_case("memory")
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
    Err(format!("unknown store alias '{raw}': configure [stores.{raw}] in config.toml"))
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
    pub fn new(store: Arc<Store>, caller: Caller, config: DiffConfig) -> Self {
        Self { slot: DiffStoreSlot::with_store(store, caller, config), enabled: true }
    }

    pub fn from_engine(engine: Arc<DiffEngine>, caller: Caller, config: DiffConfig) -> Self {
        Self { slot: DiffStoreSlot::with_engine(engine, caller, config), enabled: true }
    }

    pub fn from_slot(slot: DiffStoreSlot) -> Self {
        Self { slot, enabled: true }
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
                    async move {
                        let (_cfg, fb) = s.current_config_and_caller();
                        let caller = resolve_input_caller(&inp, fb)?;
                        run_blocking_tool(move || {
                            let eng = s.engine_for_store(req.store.as_deref())?;
                            eng.list(&caller, &req).map_err(String::from)
                        })
                        .await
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
                TOOL_DIFF_SNAPSHOT,
                "Resolve a normalized ChangeSnapshot manifest, revision list, stack, or interdiff for a ChangeRef.",
                move |req: DiffSnapshotReq, inp: Input| {
                    let s = s.clone();
                    async move {
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (cfg, fb) = s.current_config_and_caller();
                        let caller = resolve_input_caller(&inp, fb)?;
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
                    async move {
                        let (_cfg, fb) = s.current_config_and_caller();
                        let caller = resolve_input_caller(&inp, fb)?;
                        run_blocking_tool(move || {
                            let eng = s.engine_for_store(req.store.as_deref())?;
                            eng.ingest_snapshot(&caller, &req).map_err(String::from)
                        })
                        .await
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
                TOOL_DIFF_CAPTURE,
                "Pin an immutable local snapshot for a patch: ChangeRef (idempotent on unchanged snapshot_hash).",
                move |req: DiffCaptureReq, inp: Input| {
                    let s = s.clone();
                    async move {
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (_cfg, fb) = s.current_config_and_caller();
                        let caller = resolve_input_caller(&inp, fb)?;
                        let resp = eng.capture(&caller, &req).map_err(String::from)?;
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
                TOOL_DIFF_FILE,
                "Load paginated FileDiff hunks (with bounded lines and intra-line spans) for one path in a snapshot.",
                move |req: DiffFileReq, inp: Input| {
                    let s = s.clone();
                    async move {
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (cfg, fb) = s.current_config_and_caller();
                        let caller = resolve_input_caller(&inp, fb)?;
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
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (cfg, fb) = s.current_config_and_caller();
                        let caller = resolve_input_caller(&inp, fb)?;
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
                    async move {
                        let (_cfg, fb) = s.current_config_and_caller();
                        let caller = resolve_input_caller(&inp, fb)?;
                        run_blocking_tool(move || {
                            let eng = s.engine_for_store(req.store.as_deref())?;
                            eng.progress(&caller, &req).map_err(String::from)
                        })
                        .await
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
                TOOL_DIFF_REVIEW,
                "Read diff_review roster/checks/verdicts, re-anchored diff_comment threads, and reviewed progress.",
                move |req: DiffReviewReq, inp: Input| {
                    let s = s.clone();
                    async move {
                        let (_cfg, fb) = s.current_config_and_caller();
                        let caller = resolve_input_caller(&inp, fb)?;
                        run_blocking_tool(move || {
                            let eng = s.engine_for_store(req.store.as_deref())?;
                            eng.review(&caller, &req).map_err(String::from)
                        })
                        .await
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
                TOOL_DIFF_INGEST_REVIEW,
                "Idempotently ingest a normalized ReviewSyncDelta into diff_review and diff_comment nodes without overwriting local overlays.",
                move |req: DiffIngestReviewReq, inp: Input| {
                    let s = s.clone();
                    async move {
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (_cfg, fb) = s.current_config_and_caller();
                        let caller = resolve_input_caller(&inp, fb)?;
                        let resp = eng.ingest_review(&caller, &req).map_err(String::from)?;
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
                TOOL_DIFF_SUBMIT_REVIEW,
                "Idempotently publish local review comments and atomically spawn derived_from tasks (human-gated, never publishes externally).",
                move |req: DiffSubmitReviewReq, inp: Input| {
                    let s = s.clone();
                    async move {
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (cfg, fb) = s.current_config_and_caller();
                        let caller = resolve_input_caller(&inp, fb)?;
                        let resp = eng.submit_review(&caller, &cfg, &req).map_err(String::from)?;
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
                TOOL_DIFF_REPLY,
                "Create or CAS-update a local_draft or local_only reply on a diff_comment thread (optionally reopening).",
                move |req: DiffReplyReq, inp: Input| {
                    let s = s.clone();
                    async move {
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (_cfg, fb) = s.current_config_and_caller();
                        let caller = resolve_input_caller(&inp, fb)?;
                        let resp = eng.reply(&caller, &req).map_err(String::from)?;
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
                TOOL_DIFF_ADDRESSED,
                "Record a verified resolution_ref on a diff_comment and stage a local_draft reply on external threads.",
                move |req: DiffAddressedReq, inp: Input| {
                    let s = s.clone();
                    async move {
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (_cfg, fb) = s.current_config_and_caller();
                        let caller = resolve_input_caller(&inp, fb)?;
                        let resp = eng.mark_addressed(&caller, &req).map_err(String::from)?;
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
                TOOL_DIFF_RESOLVE,
                "Transition a diff_comment thread between resolved and open with CAS (enforcing non-human self-resolve veto).",
                move |req: DiffResolveReq, inp: Input| {
                    let s = s.clone();
                    async move {
                        let eng = s.engine_for_store(req.store.as_deref())?;
                        let (_cfg, fb) = s.current_config_and_caller();
                        let caller = resolve_input_caller(&inp, fb)?;
                        let resp = eng.resolve(&caller, &req).map_err(String::from)?;
                        json_output(&resp)
                    }
                },
            )
            .with_door(DoorClass::TwoWay)
            .with_meta_field("plugin", json!(PLUGIN_NAME)),
        );
    }

    tools
}

pub fn build_plugin_from_slot(slot: DiffStoreSlot) -> PluginBuilder {
    let peer_slot = PluginPeerSlot::default();
    let flags_state = Arc::new(Mutex::new(DiffGroupFlags::default()));

    let tool_funcs = build_diff_tools(&slot);
    let reload_tools: Vec<ToolDecl> =
        tool_funcs.iter().map(|f| tool_decl_from_func(f, None)).collect();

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
        .tool_funcs(tool_funcs)
        .rpc_method(METHOD_DIFF_LIST, move |req: DiffListReq| {
            let s = s_list.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (_cfg, caller) = s.current_config_and_caller();
                eng.list(&caller, &req).map_err(diff_err_to_rpc)
            })
        })
        .rpc_method(METHOD_DIFF_SNAPSHOT, move |req: DiffSnapshotReq| {
            let s = s_snap.clone();
            async move {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (cfg, caller) = s.current_config_and_caller();
                eng.snapshot(&caller, &cfg, &req).await.map_err(diff_err_to_rpc)
            }
        })
        .rpc_method(METHOD_DIFF_INGEST_SNAPSHOT, move |req: DiffIngestSnapshotReq| {
            let s = s_ingest_snap.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (_cfg, caller) = s.current_config_and_caller();
                eng.ingest_snapshot(&caller, &req).map_err(diff_err_to_rpc)
            })
        })
        .rpc_method(METHOD_DIFF_CAPTURE, move |req: DiffCaptureReq| {
            let s = s_cap.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (_cfg, caller) = s.current_config_and_caller();
                eng.capture(&caller, &req).map_err(diff_err_to_rpc)
            })
        })
        .rpc_method(METHOD_DIFF_FILE, move |req: DiffFileReq| {
            let s = s_file.clone();
            async move {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (cfg, caller) = s.current_config_and_caller();
                eng.file(&caller, &cfg, &req).await.map_err(diff_err_to_rpc)
            }
        })
        .rpc_method(METHOD_DIFF_TOUR, move |req: DiffTourReq| {
            let s = s_tour.clone();
            async move {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (cfg, caller) = s.current_config_and_caller();
                eng.tour(&caller, &cfg, &req).await.map_err(diff_err_to_rpc)
            }
        })
        .rpc_method(METHOD_DIFF_PROGRESS, move |req: DiffProgressReq| {
            let s = s_prog.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (_cfg, caller) = s.current_config_and_caller();
                eng.progress(&caller, &req).map_err(diff_err_to_rpc)
            })
        })
        .rpc_method(METHOD_DIFF_REVIEW, move |req: DiffReviewReq| {
            let s = s_rev.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (_cfg, caller) = s.current_config_and_caller();
                eng.review(&caller, &req).map_err(diff_err_to_rpc)
            })
        })
        .rpc_method(METHOD_DIFF_REANCHOR, move |req: DiffReanchorReq| {
            let s = s_reanchor.clone();
            async move {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (cfg, caller) = s.current_config_and_caller();
                eng.reanchor(&caller, &cfg, &req).await.map_err(diff_err_to_rpc)
            }
        })
        .rpc_method(METHOD_DIFF_INGEST_REVIEW, move |req: DiffIngestReviewReq| {
            let s = s_ingest_rev.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (_cfg, caller) = s.current_config_and_caller();
                eng.ingest_review(&caller, &req).map_err(diff_err_to_rpc)
            })
        })
        .rpc_method(METHOD_DIFF_SUBMIT_REVIEW, move |req: DiffSubmitReviewReq| {
            let s = s_submit.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (cfg, caller) = s.current_config_and_caller();
                eng.submit_review(&caller, &cfg, &req).map_err(diff_err_to_rpc)
            })
        })
        .rpc_method(METHOD_DIFF_REPLY, move |req: DiffReplyReq| {
            let s = s_reply.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (_cfg, caller) = s.current_config_and_caller();
                eng.reply(&caller, &req).map_err(diff_err_to_rpc)
            })
        })
        .rpc_method(METHOD_DIFF_ADDRESSED, move |req: DiffAddressedReq| {
            let s = s_addr.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (_cfg, caller) = s.current_config_and_caller();
                eng.mark_addressed(&caller, &req).map_err(diff_err_to_rpc)
            })
        })
        .rpc_method(METHOD_DIFF_RESOLVE, move |req: DiffResolveReq| {
            let s = s_resolve.clone();
            run_blocking_rpc(move || {
                let eng = s
                    .engine_for_store(req.store.as_deref())
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let (_cfg, caller) = s.current_config_and_caller();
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
    .map(|m| contract_method_spec(m).unwrap_or_else(|| panic!("missing contract method spec: {m}")))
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

pub async fn run_stdio_plugin() -> Result<(), String> {
    let _ = CORE_PLUGIN_RPC_VERSION;
    plugin_builder().serve_stdio().await
}
