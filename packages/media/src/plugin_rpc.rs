//! Standalone `impromptu-media` plugin server (`impromptu_core::plugin::PluginBuilder`) hosting
//! the `media_*` tools, `media/*` (and legacy `flywheel/media_*`) JSON-RPC endpoints, and opt-in
//! background feed poller lifecycle with zero `impromptu_turn` or `impromptu_flywheel` dependency.

use crate::config::MediaConfig;
use crate::pipeline::{
    MediaFeedbackReq, MediaIngestReport, MediaIngestReq, MediaPollReport, MediaPollReq,
    MediaPromoteReport, MediaPromoteReq, MediaStatusReport,
};
use crate::store::{now_epoch_ms, MediaCalibrationRecord};
use crate::{
    build_live_pipeline, register_media_schemas_on_store, spawn_media_poller_loop,
    MEDIA_GROUP_NAME, METHOD_FLYWHEEL_MEDIA_FEEDBACK, METHOD_FLYWHEEL_MEDIA_INGEST,
    METHOD_FLYWHEEL_MEDIA_POLL, METHOD_FLYWHEEL_MEDIA_PROMOTE, METHOD_FLYWHEEL_MEDIA_STATUS,
    METHOD_MEDIA_FEEDBACK, METHOD_MEDIA_INGEST, METHOD_MEDIA_POLL, METHOD_MEDIA_PROMOTE,
    METHOD_MEDIA_STATUS, TOOL_MEDIA_FEEDBACK, TOOL_MEDIA_INGEST, TOOL_MEDIA_POLL,
    TOOL_MEDIA_STATUS,
};
use impromptu_core::plugin::{
    ConfigReloadParams, ConfigReloadResult, GroupConfigEntry, HelloParams, PluginBuilder,
    PluginPeerSlot, ToolCallEnvelope, ToolCallResult, ToolDecl, CORE_PLUGIN_RPC_VERSION,
};
use impromptu_core::rpc::{MethodSpec, RpcError, RpcErrorCode};
use impromptu_core::state::DEFAULT_HUMAN_PRINCIPAL;
use impromptu_core::tool::{
    tool_decl_from_func, ContextToolExt, DoorClass, FuncToolExt, OutputTurnExt,
};
use impromptu_core::{lock_or_recover, Context, Event, Func, Input, Output, StateFn};
use impromptu_store::{
    is_noop_target, parse_store_uri_scheme, resolve_shared_store_socket_path, Caller,
    RpcStoreOpener, Store, StoreBackendKind, StoreOpener, StoreTarget, OMITTED_ACTOR,
    STORE_BACKEND_ENV_TARGET, STORE_PRINCIPAL, STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::sync::{CancellationToken, DropGuard};

pub const MEDIA_PACKAGE_TOML: &str = include_str!("../package.toml");
pub const MEDIA_PLUGIN_TOML: &str = include_str!("../agent/media/plugin.toml");
pub const PLUGIN_NAME: &str = "media";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;

const LEGACY_PURE_STORE_ENV: &str = "IMP_FLYWHEEL_PURE_STORE";
const STORE_PATH_ENV: &str = "IMP_STORE_PATH";

/// Effective runtime configuration for an `impromptu-media` plugin instance.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaRuntimeConfig {
    pub media: MediaConfig,
    pub workspace_root: Option<PathBuf>,
    pub pure_store: bool,
    pub instance_owner_principal: Option<String>,
}

impl MediaRuntimeConfig {
    /// Resolves the repository root passed to [`build_live_pipeline`] for public brief assembly.
    pub fn resolve_repo_root(&self) -> Option<PathBuf> {
        let brief_root = self.media.brief.repo_root.trim();
        if !brief_root.is_empty() && brief_root != "." {
            return Some(PathBuf::from(brief_root));
        }
        self.workspace_root.clone()
    }

    /// Parses runtime configuration from `HelloParams.config` / `ConfigReloadParams.config`
    /// merged with optional `group_configs["media"]`, honoring both flat `MediaConfig` payloads
    /// and `{ "media": { ... }, "pure_store": ..., "repo_root": ... }` envelopes.
    pub fn from_rpc_config(
        config: &Value,
        group_configs: &BTreeMap<String, GroupConfigEntry>,
        pure_store_env: Option<&str>,
        fallback_cwd: Option<&Path>,
    ) -> Result<Self, String> {
        let mut pure_store = false;
        let mut workspace_root: Option<PathBuf> = None;
        let mut instance_owner_principal: Option<String> = None;
        let mut base_media = json!({});

        if let Some(obj) = config.as_object() {
            if let Some(ps) = obj.get("pure_store") {
                pure_store = ps
                    .as_bool()
                    .ok_or_else(|| "invalid pure_store: expected boolean".to_string())?;
            }
            if let Some(rr_val) = obj.get("repo_root").filter(|v| !v.is_null()) {
                let raw = rr_val
                    .as_str()
                    .ok_or_else(|| "invalid repo_root: expected string".to_string())?;
                if let Some(rr) = opt_trimmed(Some(raw)) {
                    workspace_root = Some(PathBuf::from(rr));
                }
            } else if let Some(ws_val) = obj.get("workspace").filter(|v| !v.is_null()) {
                let ws_obj = ws_val
                    .as_object()
                    .ok_or_else(|| "invalid workspace: expected object".to_string())?;
                if let Some(root_val) = ws_obj.get("root").filter(|v| !v.is_null()) {
                    let raw = root_val
                        .as_str()
                        .ok_or_else(|| "invalid workspace.root: expected string".to_string())?;
                    if let Some(wr) = opt_trimmed(Some(raw)) {
                        workspace_root = Some(PathBuf::from(wr));
                    }
                }
            }
            if let Some(owner_val) = obj.get("instance_owner_principal").filter(|v| !v.is_null()) {
                let raw = owner_val.as_str().ok_or_else(|| {
                    "invalid instance_owner_principal: expected string".to_string()
                })?;
                if let Some(owner) = opt_trimmed(Some(raw)) {
                    instance_owner_principal = Some(owner);
                }
            }
            if let Some(media_val) = obj.get("media") {
                base_media = media_val.clone();
            } else {
                let mut stripped = obj.clone();
                stripped.remove("pure_store");
                stripped.remove("repo_root");
                stripped.remove("workspace");
                stripped.remove("instance_owner_principal");
                base_media = Value::Object(stripped);
            }
        } else if !config.is_null() {
            return Err("invalid media config: expected JSON object".to_string());
        }

        if let Some(raw_env) = pure_store_env {
            pure_store = parse_bool_env(LEGACY_PURE_STORE_ENV, raw_env)?;
        }
        if workspace_root.is_none() {
            if let Some(cwd) = fallback_cwd {
                if !cwd.as_os_str().is_empty() {
                    workspace_root = Some(cwd.to_path_buf());
                }
            }
        }

        let media = if let Some(entry) = group_configs.get(MEDIA_GROUP_NAME) {
            if entry.config.is_null()
                || entry
                    .config
                    .as_object()
                    .is_some_and(serde_json::Map::is_empty)
            {
                MediaConfig::from_merged_layers(&[&base_media])?
            } else {
                MediaConfig::from_merged_layers(&[&base_media, &entry.config])?
            }
        } else {
            MediaConfig::from_merged_layers(&[&base_media])?
        };

        Ok(Self {
            media,
            workspace_root,
            pure_store,
            instance_owner_principal,
        })
    }
}

fn opt_trimmed(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn parse_bool_env(key: &str, raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => Err(format!(
            "invalid {key}='{other}': expected 1/0/true/false/yes/no/on/off"
        )),
    }
}

fn target_backend_kind(target: &StoreTarget) -> Option<StoreBackendKind> {
    match target {
        StoreTarget::Memory => Some(StoreBackendKind::Sqlite),
        StoreTarget::Sqlite(p) => {
            (!is_noop_target(&p.to_string_lossy())).then_some(StoreBackendKind::Sqlite)
        }
        StoreTarget::Uri(u) => parse_store_uri_scheme(u).and_then(|(scheme, _)| {
            let s = scheme.to_ascii_lowercase();
            if s == "noop" {
                return None;
            }
            let kind = match StoreBackendKind::parse(&s) {
                Ok(StoreBackendKind::Memory) => StoreBackendKind::Sqlite,
                Ok(k) => k,
                Err(_) => StoreBackendKind::Plugin(s),
            };
            Some(kind)
        }),
    }
}

fn socket_matches_target(
    socket_backend_raw: Option<&str>,
    target: &StoreTarget,
) -> bool {
    let Some(want) = target_backend_kind(target) else {
        return false;
    };
    match socket_backend_raw.and_then(|s| opt_trimmed(Some(s))) {
        Some(raw) => StoreBackendKind::parse(&raw).is_ok_and(|have| have == want),
        None => want == StoreBackendKind::Sqlite,
    }
}

#[derive(Clone, Debug)]
struct PendingMediaStore {
    preconfigured: bool,
    is_store_host: bool,
    target: Option<StoreTarget>,
    cfg_path: Option<PathBuf>,
    config: MediaRuntimeConfig,
    caller: Caller,
}

impl Default for PendingMediaStore {
    fn default() -> Self {
        Self {
            preconfigured: false,
            is_store_host: false,
            target: None,
            cfg_path: None,
            config: MediaRuntimeConfig::default(),
            caller: Caller::raw(format!("agent:{PLUGIN_NAME}")),
        }
    }
}

/// Thread-safe lazy `Store` + configuration slot for `impromptu-media`.
#[derive(Clone)]
pub struct MediaStoreSlot {
    inner: Arc<Mutex<(Option<Store>, PendingMediaStore)>>,
    store_socket: Option<PathBuf>,
    env: BTreeMap<String, String>,
}

impl MediaStoreSlot {
    /// Creates a pre-opened slot backed by `store`, `caller`, and `config`.
    pub fn with_store(store: Store, caller: Caller, config: MediaRuntimeConfig) -> Self {
        Self {
            inner: Arc::new(Mutex::new((
                Some(store),
                PendingMediaStore {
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

    /// Creates a lazy slot resolving Store socket/path configuration from `env` and `HelloParams`.
    pub fn with_env(env: &BTreeMap<String, String>) -> Self {
        let store_socket = env
            .get(STORE_SOCKET_ENV)
            .and_then(|s| opt_trimmed(Some(s)))
            .map(PathBuf::from);
        Self {
            inner: Arc::new(Mutex::new((None, PendingMediaStore::default()))),
            store_socket,
            env: env.clone(),
        }
    }

    pub(crate) fn env_var(&self, key: &str) -> Option<String> {
        match self.env.get(key) {
            Some(v) => opt_trimmed(Some(v)),
            None => std::env::var(key).ok().and_then(|v| opt_trimmed(Some(&v))),
        }
    }

    pub fn is_store_host(&self) -> bool {
        lock_or_recover(&self.inner).1.is_store_host
    }

    pub fn set_store_host(&self, is_store_host: bool) {
        lock_or_recover(&self.inner).1.is_store_host = is_store_host;
    }

    pub fn current_config_and_caller(&self) -> (MediaRuntimeConfig, Caller) {
        let g = lock_or_recover(&self.inner);
        (g.1.config.clone(), g.1.caller.clone())
    }

    pub fn update_config(&self, cfg: MediaRuntimeConfig) {
        let mut g = lock_or_recover(&self.inner);
        g.1.config = cfg;
    }

    pub fn configure_from_hello(
        &self,
        params: &HelloParams,
        cfg: MediaRuntimeConfig,
    ) -> Result<(), String> {
        if lock_or_recover(&self.inner).1.preconfigured {
            self.update_config(cfg);
            return Ok(());
        }
        let principal_raw = opt_trimmed(params.host.principal.as_deref());
        let is_store_host = principal_raw
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case(STORE_PRINCIPAL));
        let caller = if is_store_host {
            match cfg.instance_owner_principal.as_deref() {
                Some(owner) => Caller::from_external(owner)?,
                None => Caller::from_external(DEFAULT_HUMAN_PRINCIPAL)?,
            }
        } else {
            match principal_raw.as_deref() {
                Some(raw) => Caller::from_external(raw)?,
                None => Caller::agent(PLUGIN_NAME)?,
            }
        };

        let cfg_path = params
            .host
            .config_path
            .clone()
            .filter(|p| !p.as_os_str().is_empty());
        let raw_target = opt_trimmed(params.host.store_target.as_deref())
            .or_else(|| self.env_var(STORE_BACKEND_ENV_TARGET))
            .or_else(|| self.env_var(STORE_PATH_ENV))
            .or_else(|| {
                params
                    .host
                    .state_dir
                    .as_ref()
                    .filter(|d| !d.as_os_str().is_empty())
                    .map(|d| d.join("store.db").to_string_lossy().into_owned())
            });
        let target = match raw_target {
            Some(raw) if raw.eq_ignore_ascii_case(":memory:") => Some(StoreTarget::Memory),
            Some(raw) => Some(StoreTarget::parse(&raw)?),
            None => None,
        };

        let mut g = lock_or_recover(&self.inner);
        if g.1.target != target {
            g.0 = None;
        }
        g.1.is_store_host = is_store_host;
        g.1.target = target;
        g.1.cfg_path = cfg_path;
        g.1.config = cfg;
        g.1.caller = caller;
        Ok(())
    }

    fn resolve_caller_for_store(spec: &PendingMediaStore, store: &Store) -> Result<Caller, String> {
        if spec.is_store_host {
            if let Some(owner) = spec.config.instance_owner_principal.as_deref() {
                return Caller::from_external(owner);
            }
            if let Some(sole) =
                impromptu_core::state::inspect_sovereign_roster(store.backend().as_ref())?
                    .sole_active_owner()
            {
                return Caller::from_external(sole);
            }
            return Ok(Caller::raw(OMITTED_ACTOR));
        }
        Ok(spec.caller.clone())
    }

    pub fn get_or_open(&self) -> Result<(Store, MediaRuntimeConfig, Caller), String> {
        let existing = {
            let g = lock_or_recover(&self.inner);
            g.0.clone().map(|st| (st, g.1.clone()))
        };
        if let Some((store, spec)) = existing {
            let caller = Self::resolve_caller_for_store(&spec, &store)?;
            return Ok((store, spec.config, caller));
        }

        let spec = lock_or_recover(&self.inner).1.clone();
        let mut opener = RpcStoreOpener::from_config_path(spec.cfg_path.as_deref())?;
        let sock_from_slot = self
            .store_socket
            .clone()
            .or_else(|| self.env_var(STORE_SOCKET_ENV).map(PathBuf::from));
        let sock_backend = match self.env.get(STORE_SOCKET_BACKEND_ENV) {
            Some(raw) => opt_trimmed(Some(raw)),
            None => self.env_var(STORE_SOCKET_BACKEND_ENV),
        };

        let store = match &spec.target {
            Some(target) => {
                if spec.is_store_host {
                    if let StoreTarget::Sqlite(p) = target {
                        if !is_noop_target(&p.to_string_lossy()) {
                            let shared = resolve_shared_store_socket_path(p);
                            if shared.exists() {
                                opener = opener.with_store_socket(shared);
                            }
                        }
                    }
                } else if let Some(sock) = sock_from_slot {
                    if socket_matches_target(sock_backend.as_deref(), target) {
                        opener = opener.with_store_socket(sock);
                    }
                }
                opener.open(target)?
            }
            None => {
                let Some(sock) = sock_from_slot else {
                    return Err(
                        "media: no Store target configured (pass host.store_target, IMP_STORE_PATH, or IMP_STORE_SOCKET)"
                            .to_string(),
                    );
                };
                let fallback = StoreTarget::Sqlite(PathBuf::from("store.db"));
                opener.with_store_socket(sock).open(&fallback)?
            }
        };

        register_media_schemas_on_store(&store)?;
        let caller = Self::resolve_caller_for_store(&spec, &store)?;
        let mut g = lock_or_recover(&self.inner);
        if g.0.is_none() {
            g.0 = Some(store.clone());
        }
        Ok((store, spec.config, caller))
    }
}

fn group_enabled(groups: &BTreeMap<String, GroupConfigEntry>) -> bool {
    groups
        .get(MEDIA_GROUP_NAME)
        .map(|g| g.enabled)
        .unwrap_or(true)
}

/// Starts or stops the background media poller loop based on store-host ownership, `pure_store`,
/// group enablement, `cfg.media.enabled`, configured feeds, and plugin shutdown state.
pub fn sync_media_poller_lifecycle(
    poller_stop: &Arc<Mutex<Option<DropGuard>>>,
    slot: &MediaStoreSlot,
    peer: &PluginPeerSlot,
    media_enabled: bool,
    force_stop: bool,
) {
    let (cfg, _caller) = slot.current_config_and_caller();
    let should_run = !force_stop
        && !cfg.pure_store
        && slot.is_store_host()
        && media_enabled
        && cfg.media.enabled
        && !cfg.media.feeds.is_empty();
    let mut guard = lock_or_recover(poller_stop);
    *guard = None;
    if should_run {
        let Ok((store, cfg, caller)) = slot.get_or_open() else {
            return;
        };
        let token = CancellationToken::new();
        let drop_guard = token.clone().drop_guard();
        let repo_root = cfg.resolve_repo_root();
        spawn_media_poller_loop(store, caller, cfg.media, repo_root, peer.clone(), token);
        *guard = Some(drop_guard);
    }
}

fn build_poll_tool(
    slot: &MediaStoreSlot,
    peer: &PluginPeerSlot,
    enabled: &Arc<Mutex<bool>>,
) -> Func {
    let slot = slot.clone();
    let peer = peer.clone();
    let enabled = Arc::clone(enabled);
    Func::tool_typed_with_door(
        TOOL_MEDIA_POLL,
        "Run one public-only media poll + distillation + GitHub issue filing pass across enabled feeds.",
        DoorClass::TwoWay,
        move |req: MediaPollReq, _inp: Input| {
            let slot = slot.clone();
            let peer = peer.clone();
            let enabled = Arc::clone(&enabled);
            async move {
                if !*lock_or_recover(&enabled) {
                    return Err("media group is disabled".to_string());
                }
                let (store, cfg, caller) = slot.get_or_open()?;
                let repo_root = cfg.resolve_repo_root();
                let pipeline = build_live_pipeline(store, caller, cfg.media, repo_root, peer)?;
                let report = pipeline.poll_once(&req, now_epoch_ms()).await?;
                Ok(Output {
                    value: serde_json::to_value(&report)
                        .map_err(|e| format!("encode media poll report: {e}"))?,
                    ..Output::default()
                })
            }
        },
    )
}

fn build_ingest_tool(
    slot: &MediaStoreSlot,
    peer: &PluginPeerSlot,
    enabled: &Arc<Mutex<bool>>,
) -> Func {
    let slot = slot.clone();
    let peer = peer.clone();
    let enabled = Arc::clone(enabled);
    Func::tool_typed_with_door(
        TOOL_MEDIA_INGEST,
        "Fetch, sanitize, cluster, and distill an external engineering URL into a public-safe manual-triage GitHub issue or dry-run Store proposal.",
        DoorClass::OneWay,
        move |req: MediaIngestReq, _inp: Input| {
            let slot = slot.clone();
            let peer = peer.clone();
            let enabled = Arc::clone(&enabled);
            async move {
                if !*lock_or_recover(&enabled) {
                    return Err("media group is disabled".to_string());
                }
                let (store, cfg, caller) = slot.get_or_open()?;
                let repo_root = cfg.resolve_repo_root();
                let pipeline = build_live_pipeline(store, caller, cfg.media, repo_root, peer)?;
                let report = pipeline.ingest_manual(&req, now_epoch_ms()).await?;
                Ok(Output {
                    value: serde_json::to_value(&report)
                        .map_err(|e| format!("encode media ingest report: {e}"))?,
                    ..Output::default()
                })
            }
        },
    )
}

fn build_status_tool(
    slot: &MediaStoreSlot,
    peer: &PluginPeerSlot,
    enabled: &Arc<Mutex<bool>>,
) -> Func {
    let slot = slot.clone();
    let peer = peer.clone();
    let enabled = Arc::clone(enabled);
    Func::tool_typed_with_door(
        TOOL_MEDIA_STATUS,
        "Inspect media feed cursors, daily CAS budget usage, open triage backlog, and calibration metrics.",
        DoorClass::Read,
        move |_req: Value, _inp: Input| {
            let slot = slot.clone();
            let peer = peer.clone();
            let enabled = Arc::clone(&enabled);
            async move {
                if !*lock_or_recover(&enabled) {
                    return Err("media group is disabled".to_string());
                }
                let (store, cfg, caller) = slot.get_or_open()?;
                let repo_root = cfg.resolve_repo_root();
                let pipeline = build_live_pipeline(store, caller, cfg.media, repo_root, peer)?;
                let report = pipeline.status_report(now_epoch_ms())?;
                Ok(Output {
                    value: serde_json::to_value(&report)
                        .map_err(|e| format!("encode media status report: {e}"))?,
                    ..Output::default()
                })
            }
        },
    )
}

fn build_feedback_tool(
    slot: &MediaStoreSlot,
    peer: &PluginPeerSlot,
    enabled: &Arc<Mutex<bool>>,
) -> Func {
    let slot = slot.clone();
    let peer = peer.clone();
    let enabled = Arc::clone(enabled);
    Func::tool_typed_with_door(
        TOOL_MEDIA_FEEDBACK,
        "Record human triage feedback (accepted|landed|rejected|deferred) for a media proposal and update calibration (privileged callers only).",
        DoorClass::TwoWay,
        move |req: MediaFeedbackReq, _inp: Input| {
            let slot = slot.clone();
            let peer = peer.clone();
            let enabled = Arc::clone(&enabled);
            async move {
                if !*lock_or_recover(&enabled) {
                    return Err("media group is disabled".to_string());
                }
                let (store, cfg, caller) = slot.get_or_open()?;
                let repo_root = cfg.resolve_repo_root();
                let pipeline = build_live_pipeline(store, caller, cfg.media, repo_root, peer)?;
                let cal = pipeline.record_feedback(&req).await?;
                Ok(Output {
                    value: serde_json::to_value(&cal)
                        .map_err(|e| format!("encode media calibration: {e}"))?,
                    ..Output::default()
                })
            }
        },
    )
}

async fn handle_poll_rpc(
    slot: MediaStoreSlot,
    peer: PluginPeerSlot,
    enabled: Arc<Mutex<bool>>,
    req: MediaPollReq,
) -> Result<MediaPollReport, RpcError> {
    if !*lock_or_recover(&enabled) {
        return Err(RpcError::new(
            RpcErrorCode::InvalidRequest,
            "media group is disabled",
        ));
    }
    let (store, cfg, caller) = slot
        .get_or_open()
        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
    let repo_root = cfg.resolve_repo_root();
    let pipeline = build_live_pipeline(store, caller, cfg.media, repo_root, peer)
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
    pipeline
        .poll_once(&req, now_epoch_ms())
        .await
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
}

async fn handle_ingest_rpc(
    slot: MediaStoreSlot,
    peer: PluginPeerSlot,
    enabled: Arc<Mutex<bool>>,
    req: MediaIngestReq,
) -> Result<MediaIngestReport, RpcError> {
    if !*lock_or_recover(&enabled) {
        return Err(RpcError::new(
            RpcErrorCode::InvalidRequest,
            "media group is disabled",
        ));
    }
    let (store, cfg, caller) = slot
        .get_or_open()
        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
    let repo_root = cfg.resolve_repo_root();
    let pipeline = build_live_pipeline(store, caller, cfg.media, repo_root, peer)
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
    pipeline
        .ingest_manual(&req, now_epoch_ms())
        .await
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
}

async fn handle_status_rpc(
    slot: MediaStoreSlot,
    peer: PluginPeerSlot,
    enabled: Arc<Mutex<bool>>,
) -> Result<MediaStatusReport, RpcError> {
    if !*lock_or_recover(&enabled) {
        return Err(RpcError::new(
            RpcErrorCode::InvalidRequest,
            "media group is disabled",
        ));
    }
    let (store, cfg, caller) = slot
        .get_or_open()
        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
    let repo_root = cfg.resolve_repo_root();
    let pipeline = build_live_pipeline(store, caller, cfg.media, repo_root, peer)
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
    pipeline
        .status_report(now_epoch_ms())
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
}

async fn handle_feedback_rpc(
    slot: MediaStoreSlot,
    peer: PluginPeerSlot,
    enabled: Arc<Mutex<bool>>,
    req: MediaFeedbackReq,
) -> Result<MediaCalibrationRecord, RpcError> {
    if !*lock_or_recover(&enabled) {
        return Err(RpcError::new(
            RpcErrorCode::InvalidRequest,
            "media group is disabled",
        ));
    }
    let (store, cfg, caller) = slot
        .get_or_open()
        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
    let repo_root = cfg.resolve_repo_root();
    let pipeline = build_live_pipeline(store, caller, cfg.media, repo_root, peer)
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
    pipeline
        .record_feedback(&req)
        .await
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
}

async fn handle_promote_rpc(
    slot: MediaStoreSlot,
    peer: PluginPeerSlot,
    enabled: Arc<Mutex<bool>>,
    req: MediaPromoteReq,
) -> Result<MediaPromoteReport, RpcError> {
    if !*lock_or_recover(&enabled) {
        return Err(RpcError::new(
            RpcErrorCode::InvalidRequest,
            "media group is disabled",
        ));
    }
    let (store, cfg, caller) = slot
        .get_or_open()
        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
    let repo_root = cfg.resolve_repo_root();
    let pipeline = build_live_pipeline(store, caller, cfg.media, repo_root, peer)
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
    pipeline
        .promote_proposal(&req, now_epoch_ms())
        .await
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
}

/// Returns the custom `media/*` [`MethodSpec`] declarations owned by `packages/media`.
pub fn media_contract_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<MediaPollReq, MediaPollReport>(METHOD_MEDIA_POLL),
        MethodSpec::rpc::<MediaIngestReq, MediaIngestReport>(METHOD_MEDIA_INGEST),
        MethodSpec::rpc::<Value, MediaStatusReport>(METHOD_MEDIA_STATUS),
        MethodSpec::rpc::<MediaFeedbackReq, MediaCalibrationRecord>(METHOD_MEDIA_FEEDBACK),
        MethodSpec::rpc::<MediaPromoteReq, MediaPromoteReport>(METHOD_MEDIA_PROMOTE),
    ]
}

/// Returns the full [`MethodSpec`] catalog exposed by `impromptu-media`.
pub fn media_plugin_methods() -> Result<Vec<MethodSpec>, String> {
    build_media_plugin().method_specs()
}

/// Builds a standalone `impromptu-media` [`PluginBuilder`] with default process environment.
pub fn build_media_plugin() -> PluginBuilder {
    build_media_plugin_with_env(&BTreeMap::new())
}

/// Builds a standalone `impromptu-media` [`PluginBuilder`] using explicit `env` overrides.
pub fn build_media_plugin_with_env(env: &BTreeMap<String, String>) -> PluginBuilder {
    build_media_plugin_from_slot(MediaStoreSlot::with_env(env))
}

/// Builds a standalone `impromptu-media` [`PluginBuilder`] wired to a pre-opened [`Store`].
pub fn build_media_plugin_with_store(
    store: Store,
    caller: Caller,
    config: MediaRuntimeConfig,
) -> PluginBuilder {
    build_media_plugin_from_slot(MediaStoreSlot::with_store(store, caller, config))
}

fn build_media_plugin_from_slot(slot: MediaStoreSlot) -> PluginBuilder {
    let peer_slot = PluginPeerSlot::new();
    let enabled_slot = Arc::new(Mutex::new(true));
    let poller_stop: Arc<Mutex<Option<DropGuard>>> = Arc::new(Mutex::new(None));

    let poll_tool = build_poll_tool(&slot, &peer_slot, &enabled_slot);
    let ingest_tool = build_ingest_tool(&slot, &peer_slot, &enabled_slot);
    let status_tool = build_status_tool(&slot, &peer_slot, &enabled_slot);
    let feedback_tool = build_feedback_tool(&slot, &peer_slot, &enabled_slot);
    let all_tools: Vec<ToolDecl> = vec![
        tool_decl_from_func(&poll_tool, None),
        tool_decl_from_func(&ingest_tool, None),
        tool_decl_from_func(&status_tool, None),
        tool_decl_from_func(&feedback_tool, None),
    ];
    let reload_tools = all_tools.clone();
    let tool_map: Arc<BTreeMap<String, Func>> = Arc::new(BTreeMap::from([
        (TOOL_MEDIA_POLL.to_string(), poll_tool),
        (TOOL_MEDIA_INGEST.to_string(), ingest_tool),
        (TOOL_MEDIA_STATUS.to_string(), status_tool),
        (TOOL_MEDIA_FEEDBACK.to_string(), feedback_tool),
    ]));
    let peer_for_tools = peer_slot.clone();

    let slot_hello = slot.clone();
    let enabled_hello = Arc::clone(&enabled_slot);
    let poller_hello = Arc::clone(&poller_stop);

    let slot_reload = slot.clone();
    let peer_reload = peer_slot.clone();
    let enabled_reload = Arc::clone(&enabled_slot);
    let poller_reload = Arc::clone(&poller_stop);
    let last_cwd: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let cwd_hello = Arc::clone(&last_cwd);
    let cwd_reload = Arc::clone(&last_cwd);

    // Ensure background poller drops automatically when the plugin session shuts down.
    let stop_watch = peer_slot.stop.clone();
    let poller_shutdown = Arc::clone(&poller_stop);

    let mut builder = PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .with_slot(peer_slot.clone())
        .config::<MediaConfig>()
        .tool_decls_extend(all_tools)
        .on_tool_call(move |params: ToolCallEnvelope, cancel: CancellationToken| {
            let tool_map = Arc::clone(&tool_map);
            let slot_tool = peer_for_tools.clone();
            async move {
                let Some(func) = tool_map.get(&params.name).cloned() else {
                    return Err(RpcError::new(
                        RpcErrorCode::MethodNotFound,
                        format!("{PLUGIN_NAME}: unknown tool '{}'", params.name),
                    ));
                };
                let mut inp = Input::new(
                    params.name,
                    Event::new("tool.call", params.args),
                    params.turn,
                );
                let mut ctx = Context::default();
                ctx.cancel = cancel;
                if !params.trusted.is_empty() {
                    ctx.set_trusted_map(Arc::new(params.trusted));
                }
                inp = inp.with_ctx(Arc::new(ctx));
                let state_fn: StateFn = Arc::new(move |key: String| {
                    let slot_tool = slot_tool.clone();
                    Box::pin(async move {
                        slot_tool.state_get(key).await.map_err(|e| e.message)
                    })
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
        })
        .on_hello(move |params, reply, peer| {
            let pure_env = slot_hello.env_var(LEGACY_PURE_STORE_ENV);
            let cfg = MediaRuntimeConfig::from_rpc_config(
                &params.config,
                &params.group_configs,
                pure_env.as_deref(),
                params.host.cwd.as_deref(),
            )
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            *lock_or_recover(&cwd_hello) = params.host.cwd.clone();
            let is_enabled = group_enabled(&params.group_configs);
            *lock_or_recover(&enabled_hello) = is_enabled;
            slot_hello
                .configure_from_hello(&params, cfg)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            if !is_enabled {
                reply.tools.clear();
            }
            let stop = stop_watch.clone();
            let poller_drop = Arc::clone(&poller_shutdown);
            tokio::spawn(async move {
                stop.cancelled().await;
                *lock_or_recover(&poller_drop) = None;
            });
            sync_media_poller_lifecycle(&poller_hello, &slot_hello, peer, is_enabled, false);
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let slot = slot_reload.clone();
            let peer = peer_reload.clone();
            let enabled = Arc::clone(&enabled_reload);
            let poller = Arc::clone(&poller_reload);
            let cwd = lock_or_recover(&cwd_reload).clone();
            let tools = reload_tools.clone();
            async move {
                let pure_env = slot.env_var(LEGACY_PURE_STORE_ENV);
                let cfg = MediaRuntimeConfig::from_rpc_config(
                    &params.config,
                    &params.group_configs,
                    pure_env.as_deref(),
                    cwd.as_deref(),
                )
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let is_enabled = group_enabled(&params.group_configs);
                *lock_or_recover(&enabled) = is_enabled;
                slot.update_config(cfg);
                sync_media_poller_lifecycle(&poller, &slot, &peer, is_enabled, false);
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups: if is_enabled {
                        vec![MEDIA_GROUP_NAME.to_string()]
                    } else {
                        Vec::new()
                    },
                    tools: if is_enabled { tools } else { Vec::new() },
                    events: Vec::new(),
                })
            }
        });

    for method in [METHOD_MEDIA_POLL, METHOD_FLYWHEEL_MEDIA_POLL] {
        let s = slot.clone();
        let p = peer_slot.clone();
        let e = Arc::clone(&enabled_slot);
        builder = builder.rpc_method(method, move |req: MediaPollReq| {
            handle_poll_rpc(s.clone(), p.clone(), Arc::clone(&e), req)
        });
    }
    for method in [METHOD_MEDIA_INGEST, METHOD_FLYWHEEL_MEDIA_INGEST] {
        let s = slot.clone();
        let p = peer_slot.clone();
        let e = Arc::clone(&enabled_slot);
        builder = builder.rpc_method(method, move |req: MediaIngestReq| {
            handle_ingest_rpc(s.clone(), p.clone(), Arc::clone(&e), req)
        });
    }
    for method in [METHOD_MEDIA_STATUS, METHOD_FLYWHEEL_MEDIA_STATUS] {
        let s = slot.clone();
        let p = peer_slot.clone();
        let e = Arc::clone(&enabled_slot);
        builder = builder.rpc_method(method, move |_req: Value| {
            handle_status_rpc(s.clone(), p.clone(), Arc::clone(&e))
        });
    }
    for method in [METHOD_MEDIA_FEEDBACK, METHOD_FLYWHEEL_MEDIA_FEEDBACK] {
        let s = slot.clone();
        let p = peer_slot.clone();
        let e = Arc::clone(&enabled_slot);
        builder = builder.rpc_method(method, move |req: MediaFeedbackReq| {
            handle_feedback_rpc(s.clone(), p.clone(), Arc::clone(&e), req)
        });
    }
    for method in [METHOD_MEDIA_PROMOTE, METHOD_FLYWHEEL_MEDIA_PROMOTE] {
        let s = slot.clone();
        let p = peer_slot.clone();
        let e = Arc::clone(&enabled_slot);
        builder = builder.rpc_method(method, move |req: MediaPromoteReq| {
            handle_promote_rpc(s.clone(), p.clone(), Arc::clone(&e), req)
        });
    }

    builder
}

/// Serves `impromptu-media` over an arbitrary async reader/writer pair (in-process duplex or tests).
pub async fn run_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    build_media_plugin().serve_io(reader, writer).await
}

/// Serves `impromptu-media` over an async reader/writer pair with explicit per-launch `env`.
pub async fn run_plugin_io_with_env<R, W>(
    reader: R,
    writer: W,
    env: &BTreeMap<String, String>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    build_media_plugin_with_env(env)
        .serve_io(reader, writer)
        .await
}

/// Serves `impromptu-media` over process stdio (`cmd = ["impromptu-media"]`).
pub async fn run_stdio_plugin() -> Result<(), String> {
    build_media_plugin().serve_stdio().await
}
