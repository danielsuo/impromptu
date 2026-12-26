use impromptu_turn::ContextTurnExt;
mod agents_rpc;
mod api;
mod api_agents;
mod api_artifacts;
mod api_attachments;
mod api_blobs;
mod api_config;
mod api_feed;
mod api_feedback;
mod api_flywheel_health_hot;
mod api_flywheel_hot;
mod api_friction;
mod api_inbox;
mod api_inspect;
mod api_observatory;
mod api_observatory_usage;
mod api_onboarding;
mod api_ops;
mod plugin_setup_rpc;
mod api_presence;
mod api_reactions;
pub mod api_settings;
mod api_skills;
mod api_tags;
mod api_tasks;
mod api_tasks_view;
mod api_threads;
pub mod api_ui_drive;
pub mod asset_pack;
mod attachments;
mod auth;
mod blobs;
mod brief_rpc;
mod chrome_summary;
pub mod config;
pub mod device_auth;
mod diff_rpc;
mod esm_bundle;
mod feed_cache;
mod flywheel_index;
mod flywheel_rpc;
pub mod frame;
mod hot_reload;
pub mod logo;
mod multistore;
mod mvp_pages;
mod mvp_shortcuts;
mod plugin_graph;
mod plugins;
mod api_boot;
mod boot_seed;
mod rev_table;
pub mod rpc;
mod server;
pub mod services;
pub mod settings;
pub mod shortcuts;
mod sse;
mod standalone_assets;
pub mod surface_verify;
pub mod tailscale;
mod tasks_cache;
mod tasks_pipeline;
pub mod trace_rpc;
pub mod ui_construct;
pub mod upgrade;
pub mod view_compiler;
mod views_rpc;

pub use asset_pack::{
    register_embedded_ui_assets, EmbeddedPluginAssetPack, EmbeddedUiAssetBundle,
    UI_ASSETS_ROOT_ENV,
};
pub use hot_reload::resolve_frontend_dir;
pub use impromptu_core::plugin::plugin_roots_from_config as load_plugin_roots;
pub use services::*;
pub use auth::validate_auth_dir_outside_stores;
pub use settings::{
    default_auth_dir, normalize_base_path, resolve_ui_auth_token, ui_config_hot_reload,
    validate_cors_origin, validate_funnel_allow_path, validate_instance_name, validate_public_url,
    IpCidr, BUILTIN_MOBILE_CORS_ORIGINS,
};
pub use shortcuts::{load_ui_shortcuts, validate_shortcuts, ShortcutsConfig};
pub use ui_construct::{
    apply_ui_construct, apply_ui_construct_with_ui_dir, register_ui_construct_tool,
    register_ui_construct_tool_with_ui_dir, ui_assets_dir_for_config, UiConstructArgs,
    UiConstructStage, UI_CONSTRUCT_EVENT_KIND, UI_CONSTRUCT_NODE_KIND, UI_CONSTRUCT_TOOL_NAME,
};
pub use view_compiler::{
    compile_view_spec, compile_view_spec_json, compile_view_spec_json_with_options,
    compile_view_spec_with_options, compute_metric_agg, document_to_patches,
    transition_document_patches, validate_ui_document, DeclarativeCommand, MountMode, UiDocument,
    UiNode, UiPatch, UiQuerySpec, ViewCompileError, ViewCompileErrorCode, ViewCompileOptions,
};

use hot_reload::{discover_frontend_dir, read_asset};
use impromptu_core::{lock_or_recover, Context};
use impromptu_core::config::{default_config_path, is_child_agent_process, opt_trimmed, resolve_config_path, resolve_path};
use impromptu_services::plugin_host::PluginHost;
use impromptu_models::{list_active_models, model_to_ui_json, pick_default_model};
pub use impromptu_store::{canonical_store_path_str, resolve_ui_discovery_path};
use impromptu_store::{
    resolve_store_db_path, NodeQuery, Store, StoreConfig, DEFAULT_STORE_POLL_MS, STORE_SOCKET_ENV,
};
use impromptu_swarm::{
    actor_to_ui_json, query_conversation, roster_agent_list, ConversationQuery,
    DEFAULT_STALE_AFTER_SECS,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use settings::load_ui_settings as load_ui_toml_config;
use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;
use trace_rpc::{rpc_latest_seq, rpc_since_seq, trace_files_stamp, TraceEntry, TraceFilesStamp};

pub use impromptu_core::config::is_loopback_host;
use server::seed_store_skills_and_blobs;
pub use server::{serve_with_hot_reload, start_server, start_server_with, ServerHandle};

pub const MAX_SKILL_CONTENT_BYTES: usize = 256 * 1024;
/// Canonical `core::EmitRouter` scheme owned by `ui/` (`ui://<surface-or-human>`).
pub const UI_SCHEME: &str = "ui";

/// Parses and validates a `ui://<target>` URI at the `EmitRouter` boundary, rejecting bare `"ui"`,
/// empty targets (`"ui://"`), and whitespace/control characters.
pub fn parse_ui_uri(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(format!("invalid ui:// target '{trimmed}': missing '://'"));
    };
    if !scheme.eq_ignore_ascii_case(UI_SCHEME) {
        return Err(format!("invalid ui:// target '{trimmed}': expected scheme '{UI_SCHEME}'"));
    }
    let target = rest.trim_end_matches('/');
    if target.is_empty()
        || target.starts_with('/')
        || target.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(format!(
            "invalid ui:// target '{trimmed}': surface or human target must be non-empty"
        ));
    }
    Ok(target.to_string())
}

/// Builds the `ui://` [`impromptu_core::Func`] handler committing UI notifications into `store`
/// (observable by SSE/Inbox subscribers on `ui:<target>` or `human:<id>` when `ui://human:<id>`).
pub fn ui_emit_func(store: Arc<Store>) -> impromptu_core::Func {
    impromptu_core::annotate_contract(
        impromptu_core::Func::on(
            "ui.route_ui",
            std::iter::empty::<&str>(),
            move |inp: impromptu_core::Input, _| {
                let store = Arc::clone(&store);
                async move {
                    let target = parse_ui_uri(&inp.name)?;
                    let canonical_uri = format!("{UI_SCHEME}://{target}");
                    // Prefer the calling context's own `AttachedStore` so forked `inproc://`
                    // children (including `state_mode = "rpc"` child-HMAC clients) commit as their
                    // own principal rather than through the parent-captured `Store` handle.
                    let ctx_attached = inp
                        .ctx
                        .as_ref()
                        .and_then(|c| c.extensions.get::<impromptu_store::AttachedStore>());
                    let eff_store: Store = ctx_attached
                        .as_ref()
                        .map(|a| a.store.clone())
                        .unwrap_or_else(|| (*store).clone());
                    let caller = if let Some(ref att) = ctx_attached {
                        if eff_store.has_explicit_caller() {
                            eff_store.default_caller().clone()
                        } else if let Some(p) =
                            att.principal.as_deref().and_then(|s| opt_trimmed(Some(s)))
                        {
                            impromptu_store::Caller::new(&p)
                        } else {
                            eff_store.default_caller().clone()
                        }
                    } else if let Some(p) = inp.ctx.as_ref().and_then(|c| {
                        let trusted = c.trusted();
                        trusted
                            .get("spawn_id")
                            .or_else(|| trusted.get("principal"))
                            .and_then(Value::as_str)
                            .and_then(|s| opt_trimmed(Some(s)))
                    }) {
                        impromptu_store::Caller::new(&p)
                    } else {
                        eff_store.default_caller().clone()
                    };
                    let store_target = if let Some(h) =
                        target.strip_prefix("human:").or_else(|| target.strip_prefix("human/"))
                    {
                        if h.is_empty() {
                            return Err(format!(
                                "invalid ui:// target '{}': missing human id",
                                inp.name
                            ));
                        }
                        format!("human:{h}")
                    } else {
                        format!("ui:{target}")
                    };
                    let mut payload = match inp.event.payload {
                        Value::Object(m) => Value::Object(m),
                        Value::Null => json!({}),
                        other => json!({ "value": other }),
                    };
                    if let Some(obj) = payload.as_object_mut() {
                        obj.entry("ui_uri".to_string()).or_insert_with(|| json!(canonical_uri));
                    }
                    let op = impromptu_store::CommitOp::EmitEvent {
                        kind: inp.event.kind,
                        actor: caller.principal.clone(),
                        target: store_target,
                        payload,
                    };
                    eff_store
                        .commit_async_as(&caller, &[], &[op])
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok(impromptu_core::Output::default())
                }
            },
        ),
        "Deliver an event to a UI surface or human inbox via ui://<target>.",
        &[],
        &[],
        &[],
        &[],
    )
}

/// Registers the `ui://` scheme handler and Agent-scope contract metadata onto `ctx`.
pub fn register_ui_emit_handler(ctx: &mut Context, store: Arc<Store>) {
    use impromptu_core::contracts::{ContextContractExt, EntityScope, PluginContractMeta};
    ctx.declare_plugin_contract(
        PluginContractMeta::new(UI_SCHEME, EntityScope::Agent)
            .kind(impromptu_core::contracts::PluginGroupKind::Capability)
            .binary("impromptu-ui")
            .description(
                "Out-of-process UI surface routing (ui:// notifications and ui_construct).",
            )
            .emit_schemes(&[UI_SCHEME]),
    );
    ctx.emit_handler(UI_SCHEME, ui_emit_func(store));
}

/// Metadata written atomically to `<store_path>.ui.json` for symmetric peer discovery.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UiPeerDescriptor {
    pub pid: u32,
    pub url: String,
    pub bind: String,
    pub port: u16,
    pub store_path: String,
    pub store_socket: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UiModelCatalog {
    pub models: Vec<Value>,
    pub default_model: Option<String>,
}

type ModelCatalogFn = dyn Fn(&Path, i64) -> Result<UiModelCatalog, String> + Send + Sync;

#[derive(Clone)]
pub(crate) struct ModelCatalogHook(pub Arc<ModelCatalogFn>);

impl std::fmt::Debug for ModelCatalogHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ModelCatalogHook(..)")
    }
}

impl PartialEq for ModelCatalogHook {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for ModelCatalogHook {}

#[derive(Clone)]
pub(crate) struct UpdateCheckerHook(pub Arc<dyn upgrade::UpstreamUpdateChecker>);

impl std::fmt::Debug for UpdateCheckerHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UpdateCheckerHook(..)")
    }
}

impl PartialEq for UpdateCheckerHook {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for UpdateCheckerHook {}

#[derive(Clone, Debug)]
pub(crate) struct PluginVersionsHook(pub upgrade::PluginVersionRegistry);

impl PartialEq for PluginVersionsHook {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

impl Eq for PluginVersionsHook {}

#[derive(Clone)]
pub(crate) struct TranscribeBackendHook(pub Arc<dyn impromptu_speech2text::TranscribeBackend>);

impl std::fmt::Debug for TranscribeBackendHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TranscribeBackendHook(..)")
    }
}

impl PartialEq for TranscribeBackendHook {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for TranscribeBackendHook {}

type PreopenedStoreParts = (Store, PathBuf, Arc<impromptu_store::RpcStoreOpener>);

#[derive(Clone)]
pub(crate) struct PreopenedStoreHook(pub Arc<std::sync::Mutex<Option<PreopenedStoreParts>>>);

impl PreopenedStoreHook {
    pub(crate) fn new(
        store: Store,
        path: PathBuf,
        opener: Arc<impromptu_store::RpcStoreOpener>,
    ) -> Self {
        Self(Arc::new(std::sync::Mutex::new(Some((store, path, opener)))))
    }

    pub(crate) fn take_for(&self, expected_path: &Path) -> Option<PreopenedStoreParts> {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let matches = guard.as_ref().is_some_and(|(_, p, _)| p == expected_path);
        if matches {
            guard.take()
        } else {
            None
        }
    }

    pub(crate) fn peek_for(&self, expected_path: &Path) -> Option<Store> {
        let guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().and_then(|(s, p, _)| (p == expected_path).then(|| s.clone()))
    }

    pub(crate) fn opener(&self) -> Option<Arc<impromptu_store::RpcStoreOpener>> {
        let guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|(_, _, opener)| Arc::clone(opener))
    }
}

/// Resolves and opens the [`Store`] backing `ui_construct` for any [`StoreTarget`]
/// (local SQLite path, `memory`, `noop`, or `<scheme>://...` URI), reusing a matching
/// preopened store handle or configured [`impromptu_store::RpcStoreOpener`] before falling
/// back to [`impromptu_store::open_store_target`].
fn open_ui_construct_store(
    target_path: &Path,
    cfg_path: Option<&Path>,
    preopened: Option<&PreopenedStoreHook>,
    store_socket: Option<&Path>,
) -> Result<Store, String> {
    use impromptu_store::StoreOpener as _;
    if let Some(store) = preopened.and_then(|p| p.peek_for(target_path)) {
        return Ok(store);
    }
    let raw = target_path.to_string_lossy();
    if impromptu_store::rpc_backend::is_noop_target(&raw) {
        return Ok(Store::noop());
    }
    let target = impromptu_store::StoreTarget::parse(&raw)?;
    if let Some(opener) = preopened.and_then(|p| p.opener()) {
        return opener.open(&target);
    }
    if let Some(sock) = store_socket {
        return impromptu_store::RpcStoreOpener::from_config_path(cfg_path)?
            .with_store_socket(sock)
            .open(&target);
    }
    let store = impromptu_store::open_store_target(&raw, cfg_path)?;
    attach_sqlite_rbac(&store, &target, cfg_path)?;
    Ok(store)
}

pub(crate) fn attach_sqlite_rbac(
    store: &Store,
    target: &impromptu_store::StoreTarget,
    cfg_path: Option<&Path>,
) -> Result<(), String> {
    if matches!(target, impromptu_store::StoreTarget::Sqlite(_)) && store.hooks().is_some() {
        let rbac = impromptu_services::Rbac::from_config_path(cfg_path)?;
        store.mutate_hook_context(|hctx| {
            if !hctx.funcs.iter().any(|f| f.name == impromptu_services::RBAC_PLUGIN_NAME) {
                impromptu_core::Plugin::register(&rbac, hctx)?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

impl std::fmt::Debug for PreopenedStoreHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PreopenedStoreHook(..)")
    }
}

impl PartialEq for PreopenedStoreHook {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for PreopenedStoreHook {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub store_path: PathBuf,
    pub(crate) stores: Vec<(String, PathBuf)>,
    pub bind: String,
    pub port: u16,
    pub allow_remote: bool,
    pub allow_unauthenticated: bool,
    pub poll_ms: u64,
    pub stale_after_secs: u64,
    pub frontend_dir: Option<PathBuf>,
    /// Opt-in static-asset overlay root (`IMP_UI_ASSETS_ROOT`). When set, serves confined,
    /// allowlisted `ui/` and `<plugin_subdir>/<plugin>/{ui,assets}/` files directly from disk
    /// (falling back to compiled-in embedded assets when absent, and never auto-discovering cwd).
    pub ui_assets_root: Option<PathBuf>,
    /// Relative plugin container subdirectories searched beneath `ui_assets_root` (defaults to
    /// `["plugins"]`; host bundles may append additional relative dirs).
    pub ui_assets_plugin_subdirs: Vec<PathBuf>,
    pub hot_reload: bool,
    pub allow_restart: bool,
    pub construction_mode: bool,
    pub auth_token: Option<String>,
    /// Enable persistent per-device pairing, rotating Bearer tokens, and `imp_ui_session` cookie
    /// bridging backed by `<auth_dir>/devices.db` (always requires a persistent `0700` `auth_dir`
    /// outside every mounted `store.db` parent tree; conflicts with `allow_unauthenticated`).
    pub device_auth: bool,
    /// Dedicated `0700` directory outside every mounted `store.db` parent tree holding
    /// `instance_id` and `devices.db`. Defaults to
    /// `${XDG_CONFIG_HOME:-~/.config}/impromptu/auth` when `None`.
    pub auth_dir: Option<PathBuf>,
    /// Optional human-readable instance label surfaced as `display_name` in discovery (`null` when
    /// unset so hostnames are never leaked).
    pub instance_name: Option<String>,
    /// Normalized URL subpath prefix (`""` for root, or `"/imp"` with no trailing slash).
    pub base_path: String,
    /// Optional canonical externally reachable `http(s)://` base URL.
    pub public_url: Option<String>,
    /// Immediate peer IPv4/IPv6 CIDR blocks trusted to supply `X-Forwarded-*` and proxy user
    /// headers (default empty: ignore/strip all forwarded headers).
    pub trusted_proxies: Vec<IpCidr>,
    /// Permit requests carrying `Tailscale-Funnel-Request` strictly on normalized prefixes in
    /// [`Self::funnel_allow_paths`] (default `false`: reject all Funnel requests with `403`).
    pub allow_funnel: bool,
    /// Normalized `/` path prefixes matched on segment boundaries when [`Self::allow_funnel`] is
    /// `true` (never allows `/` or `/api/auth/*`).
    pub funnel_allow_paths: Vec<String>,
    /// Additional explicit `<scheme>://<host>[:<port>]` origins permitted for strict Bearer-only
    /// CORS on `/api/*` and `/.well-known/impromptu` (alongside [`BUILTIN_MOBILE_CORS_ORIGINS`]).
    pub cors_origins: Vec<String>,
    pub config_path: Option<PathBuf>,
    pub plugin_roots: Vec<PathBuf>,
    pub builtin_plugin_roots: Vec<PathBuf>,
    pub(crate) embedded_plugin_assets: Vec<EmbeddedPluginAssetPack>,
    pub upgrade: upgrade::UpgradeConfig,
    pub dev: upgrade::DevConfig,
    pub diagnostics: Vec<StartupDiagnostic>,
    pub(crate) model_catalog: Option<ModelCatalogHook>,
    pub(crate) update_checker: Option<UpdateCheckerHook>,
    pub(crate) plugin_versions: Option<PluginVersionsHook>,
    pub(crate) transcribe_backend: Option<TranscribeBackendHook>,
    pub(crate) caches: Option<UiCachesHook>,
    pub(crate) preopened: Option<PreopenedStoreHook>,
    pub(crate) store_socket: Option<PathBuf>,
    pub(crate) reexec_args: Option<Vec<String>>,
    pub(crate) human_user: Option<String>,
    pub(crate) user_config_path: Option<PathBuf>,
    pub(crate) bundle_config_path: Option<PathBuf>,
    pub(crate) active_role: Option<String>,
    pub(crate) cli_overrides: Vec<api_settings::SettingsOverride>,
    pub(crate) env_overrides: Vec<api_settings::SettingsOverride>,
    pub(crate) plugin_reload: Option<api_settings::PluginReloadHook>,
    pub(crate) plugin_setup: Option<plugin_setup_rpc::PluginSetupHook>,
    pub(crate) tailscale_bin: Option<PathBuf>,
}

impl ServerConfig {
    pub fn new(store_path: impl Into<PathBuf>) -> Self {
        Self {
            store_path: store_path.into(),
            stores: Vec::new(),
            bind: "127.0.0.1".into(),
            port: 7700,
            allow_remote: false,
            allow_unauthenticated: false,
            poll_ms: DEFAULT_STORE_POLL_MS,
            stale_after_secs: DEFAULT_STALE_AFTER_SECS,
            frontend_dir: None,
            ui_assets_root: ui_assets_root_from_env(),
            ui_assets_plugin_subdirs: vec![PathBuf::from("plugins")],
            hot_reload: true,
            allow_restart: true,
            construction_mode: true,
            auth_token: None,
            device_auth: false,
            auth_dir: None,
            instance_name: None,
            base_path: String::new(),
            public_url: None,
            trusted_proxies: Vec::new(),
            allow_funnel: false,
            funnel_allow_paths: Vec::new(),
            cors_origins: Vec::new(),
            config_path: None,
            plugin_roots: Vec::new(),
            builtin_plugin_roots: Vec::new(),
            embedded_plugin_assets: Vec::new(),
            upgrade: upgrade::UpgradeConfig::default(),
            dev: upgrade::DevConfig::default(),
            diagnostics: Vec::new(),
            model_catalog: None,
            update_checker: None,
            plugin_versions: None,
            transcribe_backend: None,
            caches: None,
            preopened: None,
            store_socket: None,
            reexec_args: None,
            human_user: None,
            user_config_path: None,
            bundle_config_path: None,
            active_role: None,
            cli_overrides: Vec::new(),
            env_overrides: Vec::new(),
            plugin_reload: None,
            plugin_setup: None,
            tailscale_bin: None,
        }
    }

    /// Overrides the `tailscale` executable invoked by read-only `GET /api/auth/remote-access`
    /// (defaults to `tailscale` on `PATH`; used for hermetic tests and custom CLI paths).
    pub fn with_tailscale_bin(mut self, path: impl Into<PathBuf>) -> Self {
        self.tailscale_bin = Some(path.into());
        self
    }

    pub fn with_plugin_setup(
        mut self,
        setup: impromptu_services::plugin_host::PluginHostSetup,
    ) -> Self {
        self.plugin_setup = Some(plugin_setup_rpc::PluginSetupHook(Arc::new(setup)));
        self
    }

    pub fn with_config_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.config_path = Some(path.into());
        self
    }

    pub fn with_embedded_plugin_assets(
        mut self,
        packs: impl IntoIterator<Item = EmbeddedPluginAssetPack>,
    ) -> Self {
        self.embedded_plugin_assets = packs.into_iter().collect();
        self
    }

    /// Overrides the opt-in static-asset overlay root (`None` disables the overlay and keeps the
    /// default `frontend_dir` / embedded asset behavior).
    pub fn with_ui_assets_root(mut self, root: Option<PathBuf>) -> Self {
        self.ui_assets_root = root.filter(|p| !p.as_os_str().is_empty());
        self
    }

    /// Replaces the relative plugin container subdirectories searched beneath `ui_assets_root`.
    pub fn with_ui_assets_plugin_subdirs(
        mut self,
        subdirs: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        let mut out = Vec::new();
        for s in subdirs {
            if !s.as_os_str().is_empty() && !out.contains(&s) {
                out.push(s);
            }
        }
        if !out.is_empty() {
            self.ui_assets_plugin_subdirs = out;
        }
        self
    }

    pub(crate) fn ui_asset_overlay(&self) -> asset_pack::UiAssetOverlay {
        asset_pack::UiAssetOverlay::from_config(self)
    }

    /// Sets the explicit user `config.toml` write target (distinct from any auto-generated
    /// `state_dir()/*.default.toml` bundle default).
    pub fn with_user_config_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.user_config_path = Some(path.into());
        self
    }

    /// Attaches a read-only Layer-1 bundle default config file (e.g. `state_dir()/imp.default.toml`).
    pub fn with_bundle_config_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.bundle_config_path = Some(path.into());
        self
    }

    /// Sets the active agent role name used to resolve Layer-3 `[roles.<role>]` provenance overlays.
    pub fn with_active_role(mut self, role: impl Into<String>) -> Self {
        let s: String = role.into();
        self.active_role = opt_trimmed(Some(s.as_str()));
        self
    }

    /// Records an active Layer-5 CLI flag override (e.g. `("ui.port", json!(7799), "--ui-port")`),
    /// marking `path` locked against `PATCH /api/settings` `op: "set"` mutations.
    pub fn with_cli_override(
        mut self,
        path: impl Into<String>,
        value: Value,
        label: impl Into<String>,
    ) -> Self {
        self.record_cli_override(path, value, label);
        self
    }

    pub(crate) fn record_cli_override(
        &mut self,
        path: impl Into<String>,
        value: Value,
        label: impl Into<String>,
    ) {
        let path = path.into();
        let label = label.into();
        self.cli_overrides.retain(|o| o.path != path);
        self.cli_overrides.push(api_settings::SettingsOverride { path, value, label });
    }

    /// Records an active Layer-4 environment override (layered alongside live process env vars),
    /// marking `path` locked against `PATCH /api/settings` `op: "set"` mutations.
    pub fn with_env_override(
        mut self,
        path: impl Into<String>,
        value: Value,
        label: impl Into<String>,
    ) -> Self {
        let path = path.into();
        let label = label.into();
        self.env_overrides.retain(|o| o.path != path);
        self.env_overrides.push(api_settings::SettingsOverride { path, value, label });
        self
    }

    /// Attaches an in-process agent [`impromptu_core::plugin::PluginReloadHandle`] so
    /// `PATCH /api/settings` delivers live `config/reload` RPCs to agent-scope plugins as well as
    /// UI/Store-scope plugins supervised by [`impromptu_services::plugin_host::PluginHost`].
    pub fn with_plugin_reload_handle(
        mut self,
        handle: impromptu_core::plugin::PluginReloadHandle,
    ) -> Self {
        self.plugin_reload = Some(api_settings::PluginReloadHook(handle));
        self
    }

    pub fn with_builtin_plugin_roots(mut self, roots: impl IntoIterator<Item = PathBuf>) -> Self {
        for r in roots {
            if !self.builtin_plugin_roots.contains(&r) {
                self.builtin_plugin_roots.push(r);
            }
        }
        self
    }

    pub fn with_store(mut self, store_id: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        self.stores.push((store_id.into(), path.into()));
        self
    }

    pub fn with_model_catalog(
        mut self,
        f: impl Fn(&Path, i64) -> Result<UiModelCatalog, String> + Send + Sync + 'static,
    ) -> Self {
        self.model_catalog = Some(ModelCatalogHook(Arc::new(f)));
        self
    }

    pub fn with_upgrade_config(mut self, upgrade: upgrade::UpgradeConfig) -> Self {
        self.upgrade = upgrade;
        self
    }

    pub fn with_update_checker(mut self, checker: Arc<dyn upgrade::UpstreamUpdateChecker>) -> Self {
        self.update_checker = Some(UpdateCheckerHook(checker));
        self
    }

    pub fn with_plugin_versions(mut self, registry: upgrade::PluginVersionRegistry) -> Self {
        self.plugin_versions = Some(PluginVersionsHook(registry));
        self
    }

    pub fn with_transcribe_backend(
        mut self,
        backend: Arc<dyn impromptu_speech2text::TranscribeBackend>,
    ) -> Self {
        self.transcribe_backend = Some(TranscribeBackendHook(backend));
        self
    }

    pub fn with_auth_token(mut self, token: impl Into<String>) -> Self {
        let s: String = token.into();
        self.auth_token = opt_trimmed(Some(s.as_str()));
        self
    }

    pub fn with_human_user(mut self, user: impl Into<String>) -> Self {
        let s: String = user.into();
        self.human_user = opt_trimmed(Some(s.as_str()));
        self
    }

    /// Attaches a preopened [`Store`] handle and [`impromptu_store::RpcStoreOpener`] for
    /// `path` (SQLite path or `<scheme>://...` URI) so both `ui_construct` and `start_server`
    /// reuse the handle without re-opening or assuming a local SQLite file.
    pub fn with_preopened_store(
        mut self,
        store: Store,
        path: PathBuf,
        opener: Arc<impromptu_store::RpcStoreOpener>,
    ) -> Self {
        self.preopened = Some(PreopenedStoreHook::new(store, path, opener));
        self
    }
}

fn ui_assets_root_from_env() -> Option<PathBuf> {
    let raw = std::env::var(UI_ASSETS_ROOT_ENV).ok()?;
    let trimmed = opt_trimmed(Some(raw.as_str()))?;
    Some(resolve_path(&trimmed).unwrap_or_else(|| PathBuf::from(trimmed)))
}

pub(crate) fn is_generic_human_handle(handle: &str) -> bool {
    matches!(handle, "" | "human" | "owner" | "local" | "user" | "you")
}

pub(crate) fn sanitize_human_user(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    for forbidden in ["agent:", "role:", "system:", "store:", "node:"] {
        if lower.starts_with(forbidden) {
            return None;
        }
    }
    let without_prefix = lower.strip_prefix("human:").unwrap_or(&lower).trim().trim_start_matches('@');
    let local_part = without_prefix.split('@').next().unwrap_or("");
    let clean: String = local_part
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(64)
        .collect();
    (!clean.is_empty()).then_some(clean)
}

pub(crate) fn resolve_human_user_with_env(
    cfg: &ServerConfig,
    user_env: Option<&str>,
    logname_env: Option<&str>,
) -> String {
    cfg.human_user
        .as_deref()
        .and_then(sanitize_human_user)
        .or_else(|| user_env.and_then(sanitize_human_user))
        .or_else(|| logname_env.and_then(sanitize_human_user))
        .unwrap_or_else(|| "user".to_string())
}

pub(crate) fn resolve_human_user(cfg: &ServerConfig) -> String {
    let config_user = if cfg.human_user.is_none() {
        load_ui_toml_config(cfg.config_path.as_deref())
            .ok()
            .and_then(|c| c.core.user_name)
            .and_then(|u| sanitize_human_user(&u))
    } else {
        None
    };
    let user_env = std::env::var("USER").ok();
    let logname_env = std::env::var("LOGNAME").ok();
    if let Some(u) = cfg.human_user.as_deref().and_then(sanitize_human_user).or(config_user) {
        return u;
    }
    resolve_human_user_with_env(cfg, user_env.as_deref(), logname_env.as_deref())
}

pub(crate) fn resolve_request_human_user_with_source(
    cfg: &ServerConfig,
    headers: &axum::http::HeaderMap,
) -> (String, bool) {
    if let Some(u) = auth::extract_request_human_user(headers) {
        (u, true)
    } else {
        (resolve_human_user(cfg), false)
    }
}

pub(crate) fn resolve_request_human_user(
    cfg: &ServerConfig,
    headers: &axum::http::HeaderMap,
) -> String {
    resolve_request_human_user_with_source(cfg, headers).0
}

pub(crate) fn viewer_json(user_name: &str) -> serde_json::Value {
    serde_json::json!({
        "user_name": user_name,
        "principal": format!("human:{user_name}"),
    })
}

pub trait UiServeArgsExt {
    fn into_server_and_watch(
        self,
        store_path: PathBuf,
    ) -> Result<(ServerConfig, Option<PathBuf>), String>;
}

impl UiServeArgsExt for UiServeArgs {
    fn into_server_and_watch(
        self,
        store_path: PathBuf,
    ) -> Result<(ServerConfig, Option<PathBuf>), String> {
        let mut cfg = ServerConfig::new(store_path);
        cfg.bind = self.bind;
        cfg.port = self.port;
        cfg.allow_remote = self.allow_remote;
        cfg.allow_unauthenticated = self.no_auth;
        cfg.stale_after_secs = self.stale_secs;
        let effective_hot_reload = !self.no_hot_reload;
        cfg.hot_reload = effective_hot_reload;
        cfg.auth_token = resolve_ui_auth_token(self.auth_token.as_deref(), None)?;
        if let Some(raw) = self.reexec_args_json {
            cfg.reexec_args = Some(
                serde_json::from_str::<Vec<String>>(&raw)
                    .map_err(|e| format!("invalid --reexec-args-json: {e}"))?,
            );
        }
        let watch = if effective_hot_reload {
            if cfg.ui_assets_root.is_none() {
                cfg.frontend_dir = discover_frontend_dir();
            }
            Some(resolve_watch_exe(self.watch_exe)?)
        } else {
            None
        };
        Ok((cfg, watch))
    }
}

fn resolve_watch_exe(watch_exe: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(p) = watch_exe {
        return Ok(p);
    }
    std::env::current_exe().map_err(|_| "cannot resolve current_exe".to_string())
}

#[derive(Default)]
struct UiCliOverrideMask {
    bind_is_default: bool,
    port_is_default: bool,
    stale_is_default: bool,
    allow_remote: bool,
    no_auth: bool,
    hot_reload: bool,
    no_hot_reload: bool,
}

fn apply_ui_toml_to_server_config(
    cfg: &mut ServerConfig,
    ui_toml: &settings::UiTomlConfig,
    cfg_p: Option<&Path>,
    cli: UiCliOverrideMask,
) -> Result<(), String> {
    let c = &ui_toml.core;
    if cli.bind_is_default {
        if let Some(b) = c.bind.as_deref().and_then(|s| opt_trimmed(Some(s))) {
            cfg.bind = b;
        }
    }
    if cli.port_is_default {
        if let Some(p) = c.port {
            cfg.port = p;
        }
    }
    if !cli.allow_remote && c.allow_remote == Some(true) {
        cfg.allow_remote = true;
    }
    if !cli.no_auth && c.allow_unauthenticated == Some(true) {
        cfg.allow_unauthenticated = true;
    }
    if cli.stale_is_default {
        if let Some(s) = c.stale_after_secs {
            cfg.stale_after_secs = s.max(1);
        }
    }
    if let Some(pm) = c.poll_ms {
        cfg.poll_ms = pm.max(10);
    }
    if cli.hot_reload {
        cfg.hot_reload = true;
    } else if cli.no_hot_reload {
        cfg.hot_reload = false;
    } else if let Some(hr) = c.hot_reload {
        cfg.hot_reload = hr;
    }
    if let Some(ar) = c.allow_restart {
        cfg.allow_restart = ar;
    }
    if let Some(cm) = c.construction_mode {
        cfg.construction_mode = cm;
    }
    if let Some(raw_fe) = c.frontend_dir.as_deref().and_then(|s| opt_trimmed(Some(s))) {
        cfg.frontend_dir = Some(resolve_frontend_dir(&raw_fe)?);
    } else if cfg.hot_reload && cfg.frontend_dir.is_none() && cfg.ui_assets_root.is_none() {
        cfg.frontend_dir = discover_frontend_dir();
    } else if !cfg.hot_reload || cfg.ui_assets_root.is_some() {
        cfg.frontend_dir = None;
    }
    if cfg.human_user.is_none() {
        if let Some(u) = c.user_name.as_deref().and_then(|s| opt_trimmed(Some(s))) {
            cfg.human_user = Some(u);
        }
    }
    if cfg.auth_token.is_none() {
        cfg.auth_token = resolve_ui_auth_token(None, cfg_p)?;
    }
    if !cfg.device_auth && c.device_auth == Some(true) {
        cfg.device_auth = true;
    }
    if cfg.auth_dir.is_none() {
        if let Some(ref raw_dir) = c.auth_dir {
            let resolved = raw_dir
                .to_str()
                .and_then(resolve_path)
                .unwrap_or_else(|| raw_dir.clone());
            cfg.auth_dir = Some(resolved);
        }
    }
    if cfg.instance_name.is_none() {
        cfg.instance_name = c.instance_name.clone();
    }
    if cfg.base_path.is_empty() && !c.base_path.is_empty() {
        cfg.base_path = c.base_path.clone();
    }
    if cfg.public_url.is_none() {
        cfg.public_url = c.public_url.clone();
    }
    if cfg.trusted_proxies.is_empty() && !c.trusted_proxies.is_empty() {
        cfg.trusted_proxies = c.trusted_proxies.clone();
    }
    if !cfg.allow_funnel && c.allow_funnel == Some(true) {
        cfg.allow_funnel = true;
    }
    if cfg.funnel_allow_paths.is_empty() && !c.funnel_allow_paths.is_empty() {
        cfg.funnel_allow_paths = c.funnel_allow_paths.clone();
    }
    if cfg.cors_origins.is_empty() && !c.cors_origins.is_empty() {
        cfg.cors_origins = c.cors_origins.clone();
    }
    Ok(())
}

#[derive(Clone)]
pub struct Ui {
    pub config: ServerConfig,
    pub addr: Arc<Mutex<Option<SocketAddr>>>,
    auto_start: bool,
    allow_in_child: bool,
}

impl Default for Ui {
    fn default() -> Self {
        Self::auto_disabled()
    }
}

impl Ui {
    pub fn new(config: ServerConfig) -> Self {
        Self { config, addr: Arc::new(Mutex::new(None)), auto_start: true, allow_in_child: false }
    }
    pub fn auto_disabled() -> Self {
        Self::with_store("").with_auto_start(false)
    }
    pub fn with_store(store_path: impl Into<PathBuf>) -> Self {
        Self::new(ServerConfig::new(store_path))
    }
    pub fn with_model_catalog(
        mut self,
        f: impl Fn(&Path, i64) -> Result<UiModelCatalog, String> + Send + Sync + 'static,
    ) -> Self {
        self.config = self.config.with_model_catalog(f);
        self
    }
    pub fn with_upgrade_config(mut self, upgrade: upgrade::UpgradeConfig) -> Self {
        self.config = self.config.with_upgrade_config(upgrade);
        self
    }
    pub fn with_update_checker(mut self, checker: Arc<dyn upgrade::UpstreamUpdateChecker>) -> Self {
        self.config = self.config.with_update_checker(checker);
        self
    }
    pub fn with_plugin_versions(mut self, registry: upgrade::PluginVersionRegistry) -> Self {
        self.config = self.config.with_plugin_versions(registry);
        self
    }
    pub fn with_transcribe_backend(
        mut self,
        backend: Arc<dyn impromptu_speech2text::TranscribeBackend>,
    ) -> Self {
        self.config = self.config.with_transcribe_backend(backend);
        self
    }
    pub fn with_auto_start(mut self, auto_start: bool) -> Self {
        self.auto_start = auto_start;
        self
    }
    pub fn with_config_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.config = self.config.with_config_path(path);
        self
    }
    pub fn with_builtin_plugin_roots(mut self, roots: impl IntoIterator<Item = PathBuf>) -> Self {
        self.config = self.config.with_builtin_plugin_roots(roots);
        self
    }
    pub fn with_embedded_plugin_assets(
        mut self,
        packs: impl IntoIterator<Item = EmbeddedPluginAssetPack>,
    ) -> Self {
        self.config = self.config.with_embedded_plugin_assets(packs);
        self
    }

    pub fn with_ui_assets_plugin_subdirs(
        mut self,
        subdirs: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        self.config = self.config.with_ui_assets_plugin_subdirs(subdirs);
        self
    }
    pub fn with_addr_slot(mut self, addr: Arc<Mutex<Option<SocketAddr>>>) -> Self {
        self.addr = addr;
        self
    }
    pub fn addr(&self) -> Option<SocketAddr> {
        *lock_or_recover(&self.addr)
    }
    pub fn url(&self) -> Option<String> {
        self.addr().map(|a| format!("http://{a}"))
    }
    async fn start_with(&self, stop: &CancellationToken) -> Result<ServerHandle, String> {
        let h = start_server_with(self.config.clone(), stop.child_token()).await?;
        *lock_or_recover(&self.addr) = Some(h.addr());
        Ok(h)
    }
    pub(crate) fn build_cli_server_config(
        store_path: PathBuf,
        cfg_p: Option<&Path>,
        ui_args: UiServeArgs,
        preset_upgrade: Option<upgrade::UpgradeConfig>,
    ) -> Result<(ServerConfig, Option<PathBuf>), String> {
        let mask = UiCliOverrideMask {
            bind_is_default: ui_args.bind == "127.0.0.1",
            port_is_default: ui_args.port == 7700,
            stale_is_default: ui_args.stale_secs == DEFAULT_STALE_AFTER_SECS,
            allow_remote: ui_args.allow_remote,
            no_auth: ui_args.no_auth,
            hot_reload: ui_args.hot_reload,
            no_hot_reload: ui_args.no_hot_reload,
        };
        let has_cli_auth_token =
            ui_args.auth_token.as_deref().and_then(|s| opt_trimmed(Some(s))).is_some();
        let watch_override = ui_args.watch_exe.clone();
        let (mut cfg, mut watch) = ui_args.into_server_and_watch(store_path)?;
        if !mask.bind_is_default {
            let b = cfg.bind.clone();
            cfg.record_cli_override("ui.bind", json!(b), "--bind");
        }
        if !mask.port_is_default {
            let p = cfg.port;
            cfg.record_cli_override("ui.port", json!(p), "--port");
        }
        if mask.allow_remote {
            cfg.record_cli_override("ui.allow_remote", json!(true), "--allow-remote");
        }
        if mask.no_auth {
            cfg.record_cli_override("ui.allow_unauthenticated", json!(true), "--no-auth");
        }
        if has_cli_auth_token {
            if let Some(tok) = cfg.auth_token.clone() {
                cfg.record_cli_override("ui.auth_token", json!(tok), "--auth-token");
            }
        }
        if !mask.stale_is_default {
            let st = cfg.stale_after_secs;
            cfg.record_cli_override("ui.stale_after_secs", json!(st), "--stale-secs");
        }
        if mask.hot_reload {
            cfg.record_cli_override("ui.hot_reload", json!(true), "--hot-reload");
        } else if mask.no_hot_reload {
            cfg.record_cli_override("ui.hot_reload", json!(false), "--no-hot-reload");
        }
        cfg.config_path = cfg_p
            .and_then(|p| resolve_config_path(Some(p)).or_else(|| Some(p.to_path_buf())))
            .or_else(|| resolve_config_path(None))
            .or_else(|| Some(default_config_path()));
        let ui_toml = load_ui_toml_config(cfg_p)?;
        apply_ui_toml_to_server_config(&mut cfg, &ui_toml, cfg_p, mask)?;
        if !cfg.hot_reload {
            watch = None;
        } else if watch.is_none() {
            watch = Some(resolve_watch_exe(watch_override)?);
        }
        cfg.plugin_roots = load_plugin_roots(cfg_p)?;
        if let Some(resolved_cfg) = resolve_config_path(cfg_p) {
            let sc = StoreConfig::load_from_path(Some(&resolved_cfg))?;
            for att in sc.attachments {
                if let Some(p) = att.path.as_deref().and_then(resolve_path) {
                    cfg = cfg.with_store(att.alias, p);
                }
            }
        }
        cfg.upgrade = match (resolve_config_path(cfg_p), preset_upgrade) {
            (Some(_), _) => upgrade::ui_upgrade_config(cfg_p)?,
            (None, Some(u)) => u,
            (None, None) => upgrade::UpgradeConfig::default(),
        };
        Ok((cfg, watch))
    }
    pub(crate) fn prepare_cli_server_config(
        store_arg: Option<&Path>,
        cfg_p: Option<&Path>,
        ui_args: UiServeArgs,
        preset: Option<Ui>,
        allow_daemon: bool,
    ) -> Result<(ServerConfig, Option<PathBuf>), String> {
        let (
            default_store,
            preset_stores,
            preset_builtin_roots,
            preset_embedded_assets,
            preset_ui_assets_root,
            preset_ui_assets_plugin_subdirs,
            model_catalog,
            update_checker,
            plugin_versions,
            transcribe_backend,
            preset_upgrade,
            preset_config_path,
        ) = match preset {
            Some(u) => (
                Some(u.config.store_path).filter(|p| !p.as_os_str().is_empty()),
                u.config.stores,
                u.config.builtin_plugin_roots,
                u.config.embedded_plugin_assets,
                u.config.ui_assets_root,
                u.config.ui_assets_plugin_subdirs,
                u.config.model_catalog,
                u.config.update_checker,
                u.config.plugin_versions,
                u.config.transcribe_backend,
                Some(u.config.upgrade),
                u.config.config_path,
            ),
            None => (
                None,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                None,
                Vec::new(),
                None,
                None,
                None,
                None,
                None,
                None,
            ),
        };
        let effective_cfg = cfg_p.or(preset_config_path.as_deref());
        let resolved_cfg = resolve_config_path(effective_cfg);
        let has_cfg_store = if let Some(ref p) = resolved_cfg {
            !StoreConfig::load_from_path(Some(p))?.effective_attachments()?.is_empty()
        } else {
            false
        };
        let effective_store_override = store_arg
            .map(Path::to_path_buf)
            .or_else(|| (!has_cfg_store).then_some(default_store).flatten());
        let services = AgentServices::init(AgentServicesInitOpts {
            cfg_path: effective_cfg.map(Path::to_path_buf),
            store_override: effective_store_override,
            open_store: true,
            open_default_store: true,
            ensure_daemon: allow_daemon && std::env::var_os(STORE_SOCKET_ENV).is_none(),
            table_initializers: vec![impromptu_skills::ensure_skill_tables],
            strict_plugins: false,
            plugin_roots: load_plugin_roots(effective_cfg).unwrap_or_default(),
            builtin_plugin_roots: preset_builtin_roots.clone(),
            ..Default::default()
        })?;
        let sp = services.store_path.clone().unwrap_or_else(|| resolve_store_db_path(None));
        let (mut cfg, watch) =
            Self::build_cli_server_config(sp.clone(), effective_cfg, ui_args, preset_upgrade)?;
        if let Some(cli_store) = store_arg {
            cfg.record_cli_override(
                "store.path",
                json!(impromptu_store::redact_store_path(cli_store)),
                "--store",
            );
        }
        cfg.diagnostics = config::redact_diagnostics(AgentServices::merge_diagnostics(
            &cfg.diagnostics,
            services.diagnostics,
        ));
        if let (Some(store), Some(primary_path), Some(opener)) =
            (services.store, services.store_path, services.store_opener)
        {
            if primary_path == sp {
                seed_store_skills_and_blobs(&store, effective_cfg)?;
                cfg.preopened = Some(PreopenedStoreHook::new(store, primary_path, opener));
                if cfg.store_socket.is_none() {
                    cfg.store_socket = services.store_socket;
                }
            }
        }
        if cfg_p.is_none() && preset_config_path.is_some() {
            cfg.config_path = preset_config_path;
        }
        for (sid, spath) in preset_stores {
            if !cfg.stores.iter().any(|(id, _)| id == &sid) {
                cfg.stores.push((sid, spath));
            }
        }
        if cfg.ui_assets_root.is_none() && preset_ui_assets_root.is_some() {
            cfg.ui_assets_root = preset_ui_assets_root;
        }
        cfg = cfg
            .with_builtin_plugin_roots(preset_builtin_roots)
            .with_embedded_plugin_assets(preset_embedded_assets)
            .with_ui_assets_plugin_subdirs(preset_ui_assets_plugin_subdirs);
        cfg.model_catalog = model_catalog;
        cfg.update_checker = update_checker;
        cfg.plugin_versions = plugin_versions;
        cfg.transcribe_backend = transcribe_backend;
        Ok((cfg, watch))
    }

    pub async fn run_subcommand(
        store_arg: Option<&Path>,
        cfg_p: Option<&Path>,
        has_br: bool,
        ui_args: UiServeArgs,
        preset: Option<Ui>,
    ) -> Result<(), String> {
        if has_br {
            return Err("--resume/--fork cannot be combined with ui".into());
        }
        let (cfg, watch) =
            Self::prepare_cli_server_config(store_arg, cfg_p, ui_args, preset, true)?;
        for d in cfg.diagnostics.iter().filter(|d| d.severity != DiagnosticSeverity::Info) {
            eprintln!(
                "[ui:diag] {}",
                impromptu_store::redact_uri_passwords_in_text(
                    &AgentServices::format_diagnostic_line(d)
                )
            );
        }
        serve_with_hot_reload(cfg, watch).await
    }
    pub async fn wire(
        preset: Option<Ui>,
        enabled: bool,
        ui_port: Option<u16>,
        store_arg: Option<&Path>,
        resolved_store: Option<&Path>,
        as_source: bool,
        ctx: &mut Context,
    ) -> Result<(bool, Option<ServerHandle>), String> {
        let cfg_p = impromptu_core::config::config_path(&ctx.trusted());
        let resolve_sp = || -> Result<(PathBuf, Vec<StartupDiagnostic>), String> {
            if let Some(p) = resolved_store {
                return Ok((p.to_path_buf(), Vec::new()));
            }
            let services = AgentServices::init(AgentServicesInitOpts {
                cfg_path: cfg_p.clone(),
                store_override: store_arg.map(Path::to_path_buf),
                open_store: false,
                open_default_store: true,
                strict_plugins: false,
                ..Default::default()
            })?;
            Ok((
                services.store_path.unwrap_or_else(|| resolve_store_db_path(None)),
                services.diagnostics,
            ))
        };
        // Register bundled UI skills and the `ui_construct` tool on agent processes
        // sharing a Store (even in child swarm agents or when `[ui].enabled = false` because
        // `impromptu-ui` runs as a separate server), without eagerly creating a default
        // `store.db` on storeless CLI runs.
        let attached_store = resolved_store.or(store_arg);
        let mut opened_construct_store: Option<(PathBuf, Arc<Store>)> = None;
        if let Some(sp) = attached_store {
            Self::register_bundled_skills(ctx);
            let preopened = preset.as_ref().and_then(|u| u.config.preopened.as_ref());
            let preset_sock = preset.as_ref().and_then(|u| u.config.store_socket.as_deref());
            let eff_cfg =
                preset.as_ref().and_then(|u| u.config.config_path.as_deref()).or(cfg_p.as_deref());
            if let Ok(store) = open_ui_construct_store(sp, eff_cfg, preopened, preset_sock) {
                let store = Arc::new(store);
                opened_construct_store = Some((sp.to_path_buf(), Arc::clone(&store)));
                register_ui_emit_handler(ctx, Arc::clone(&store));
                ui_construct::register_ui_construct_tool_with_ui_dir(
                    ctx,
                    store,
                    ui_construct::ui_assets_dir_for_config(eff_cfg),
                );
            }
        }
        if is_child_agent_process(&ctx.trusted()) && ui_port.is_none() {
            return Ok((false, None));
        }
        let ui_toml = load_ui_toml_config(cfg_p.as_deref())?;
        let effective_enabled = enabled || ui_toml.core.enabled;
        let preset_is_none = preset.is_none();
        let (mut ui, preset_auto_start) = match preset {
            Some(mut u) if u.auto_start || effective_enabled || ui_port.is_some() => {
                let was_auto = u.auto_start;
                if !was_auto {
                    let (sp, diags) = resolve_sp()?;
                    u.config.store_path = sp;
                    u.config.diagnostics = config::redact_diagnostics(
                        AgentServices::merge_diagnostics(&u.config.diagnostics, diags),
                    );
                }
                (u, was_auto)
            }
            _ if effective_enabled || ui_port.is_some() => {
                let (sp, diags) = resolve_sp()?;
                let mut c = ServerConfig::new(sp);
                c.diagnostics = config::redact_diagnostics(diags);
                (Ui::new(c), false)
            }
            _ => return Ok((false, None)),
        };
        if !preset_auto_start {
            if preset_is_none {
                ui.config.upgrade = upgrade::ui_upgrade_config(cfg_p.as_deref())?;
            }
            apply_ui_toml_to_server_config(
                &mut ui.config,
                &ui_toml,
                cfg_p.as_deref(),
                UiCliOverrideMask {
                    bind_is_default: true,
                    port_is_default: true,
                    stale_is_default: true,
                    ..Default::default()
                },
            )?;
            if ui.config.plugin_roots.is_empty() {
                ui.config.plugin_roots = load_plugin_roots(cfg_p.as_deref())?;
            }
        }
        if let Some(ext_ov) =
            ctx.extensions.get::<impromptu_services::settings::CliSettingsOverrides>()
        {
            for (path, val, flag) in &ext_ov.0 {
                ui.config.record_cli_override(path.clone(), val.clone(), flag.clone());
            }
        }
        if let Some(p) = ui_port {
            ui.allow_in_child = true;
            ui.config.port = p;
            ui.config.record_cli_override("ui.port", json!(p), "--ui-port");
        }
        if enabled && !ui_toml.core.enabled {
            ui.config.record_cli_override("ui.enabled", json!(true), "--ui");
        }
        if let Some(cli_store) = store_arg {
            ui.config.record_cli_override(
                "store.path",
                json!(impromptu_store::redact_store_path(cli_store)),
                "--store",
            );
        }
        if ui.config.active_role.is_none() {
            if let Some(r) =
                ctx.trusted().get("role").and_then(Value::as_str).and_then(|s| opt_trimmed(Some(s)))
            {
                ui.config.active_role = Some(r);
            }
        }
        if ui.config.plugin_reload.is_none() {
            if let Some(reload) = ctx.extensions.get::<impromptu_core::plugin::PluginReloadHandle>()
            {
                ui.config.plugin_reload = Some(api_settings::PluginReloadHook((*reload).clone()));
            }
        }
        if ui.config.config_path.is_none() {
            ui.config.config_path = cfg_p.clone().or_else(|| resolve_config_path(None));
        }
        attach_config_stores(&mut ui.config, cfg_p.as_deref())?;
        if attached_store.is_none() {
            Self::register_bundled_skills(ctx);
            if !ui.config.store_path.as_os_str().is_empty() {
                let eff_cfg = ui.config.config_path.as_deref().or(cfg_p.as_deref());
                if let Ok(store) = open_ui_construct_store(
                    &ui.config.store_path,
                    eff_cfg,
                    ui.config.preopened.as_ref(),
                    ui.config.store_socket.as_deref(),
                ) {
                    let store = Arc::new(store);
                    opened_construct_store =
                        Some((ui.config.store_path.clone(), Arc::clone(&store)));
                    register_ui_emit_handler(ctx, Arc::clone(&store));
                    ui_construct::register_ui_construct_tool_with_ui_dir(
                        ctx,
                        store,
                        ui_construct::ui_assets_dir_for_config(eff_cfg),
                    );
                }
            }
        }
        if ui.config.preopened.is_none() {
            if let Some((sp_open, store_ref)) =
                opened_construct_store.filter(|(p, _)| p == &ui.config.store_path)
            {
                if init_ui_store(&store_ref).is_ok()
                    && impromptu_skills::ensure_skill_tables(&store_ref).is_ok()
                {
                    if let Ok(base) = impromptu_store::RpcStoreOpener::from_config_path(
                        ui.config.config_path.as_deref(),
                    ) {
                        let opener = Arc::new(
                            base.with_optional_store_socket(ui.config.store_socket.as_deref()),
                        );
                        ui.config.preopened =
                            Some(PreopenedStoreHook::new((*store_ref).clone(), sp_open, opener));
                    }
                }
            }
        }
        if as_source {
            ui.attach_source(ctx);
            return Ok((true, None));
        }
        Ok((false, Some(ui.start_with(&ctx.cancel).await?)))
    }
    pub fn register_bundled_skills(ctx: &mut Context) {
        api_skills::register_bundled_ui_skills(ctx);
    }
    fn attach_source(&self, ctx: &mut Context) {
        let ui = self.clone();
        ctx.source_with_ctx(move |ac, _sink, stop| {
            let allow = ui.allow_in_child || !is_child_agent_process(&ac.trusted());
            let mut ui = ui.clone();
            async move {
                if !allow {
                    return;
                }
                loop {
                    let mut h = match ui.start_with(&stop).await {
                        Ok(h) => h,
                        Err(e) => {
                            eprintln!("[ui] failed to start server: {e}");
                            break;
                        }
                    };
                    tokio::select! {
                        _ = stop.cancelled() => {
                            h.shutdown().await;
                            break;
                        }
                        _ = h.wait_stopped() => {}
                    }
                    if stop.is_cancelled() || h.take_restart_target().is_none() {
                        h.shutdown().await;
                        break;
                    }
                    if ui.config.port == 0 {
                        ui.config.port = h.addr().port();
                    }
                    h.shutdown().await;
                    if let Some(cfg_path) = ui.config.config_path.clone() {
                        if let Ok(upg) = upgrade::ui_upgrade_config(Some(&cfg_path)) {
                            ui.config.upgrade = upg;
                        }
                        if let Ok(roots) = load_plugin_roots(Some(&cfg_path)) {
                            ui.config.plugin_roots = roots;
                        }
                        if let Ok(ui_toml) = load_ui_toml_config(Some(&cfg_path)) {
                            if let Some(hr) = ui_toml.core.hot_reload {
                                ui.config.hot_reload = hr;
                            }
                            if let Some(ar) = ui_toml.core.allow_restart {
                                ui.config.allow_restart = ar;
                            }
                            if let Some(cm) = ui_toml.core.construction_mode {
                                ui.config.construction_mode = cm;
                            }
                        }
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        });
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiServeArgs {
    pub bind: String,
    pub port: u16,
    pub allow_remote: bool,
    pub no_auth: bool,
    pub auth_token: Option<String>,
    pub stale_secs: u64,
    pub hot_reload: bool,
    pub no_hot_reload: bool,
    pub watch_exe: Option<PathBuf>,
    pub reexec_args_json: Option<String>,
}

impl Default for UiServeArgs {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1".into(),
            port: 7700,
            allow_remote: false,
            no_auth: false,
            auth_token: None,
            stale_secs: DEFAULT_STALE_AFTER_SECS,
            hot_reload: false,
            no_hot_reload: false,
            watch_exe: None,
            reexec_args_json: None,
        }
    }
}

/// Options forwarded from agent CLI flags into [`Ui::wire_with_opts`].
#[derive(Debug, Clone, Default)]
pub struct UiWireOpts<'a> {
    pub ui: bool,
    pub ui_port: Option<u16>,
    pub store: Option<&'a Path>,
    pub store_socket: Option<&'a Path>,
    pub builtin_plugin_roots: &'a [PathBuf],
}

impl Ui {
    pub async fn wire_with_opts(
        &self,
        opts: UiWireOpts<'_>,
        resolved_store: Option<&Path>,
        idle: bool,
        ctx: &mut Context,
    ) -> Result<(bool, Option<ServerHandle>), String> {
        let mut ui = self.clone();
        if let Some(sock) = opts.store_socket {
            ui.config.store_socket = Some(sock.to_path_buf());
        }
        if !opts.builtin_plugin_roots.is_empty() {
            ui = ui.with_builtin_plugin_roots(opts.builtin_plugin_roots.iter().cloned());
        }
        Ui::wire(Some(ui), opts.ui, opts.ui_port, opts.store, resolved_store, idle, ctx).await
    }
}

fn attach_config_stores(cfg: &mut ServerConfig, cfg_p: Option<&Path>) -> Result<(), String> {
    if cfg.config_path.is_none() {
        cfg.config_path = cfg_p
            .and_then(|p| resolve_config_path(Some(p)).or_else(|| Some(p.to_path_buf())))
            .or_else(|| resolve_config_path(None))
            .or_else(|| Some(default_config_path()));
    }
    if let Some(resolved_cfg) = resolve_config_path(cfg_p) {
        let sc = StoreConfig::load_from_path(Some(&resolved_cfg))?;
        for att in sc.attachments {
            if let Some(p) = att.path.as_deref().and_then(resolve_path) {
                if !cfg.stores.iter().any(|(id, _)| id == &att.alias) {
                    cfg.stores.push((att.alias, p));
                }
            }
        }
    }
    Ok(())
}

pub(crate) struct TraceCursor {
    last_seq: i64,
    stamp: TraceFilesStamp,
    initialized: bool,
}

pub(crate) async fn init_trace_cursor(host: &PluginHost, store_path: &Path) -> TraceCursor {
    let stamp = trace_files_stamp(store_path);
    match rpc_latest_seq(host, store_path).await {
        Some(seq) => TraceCursor { last_seq: seq, stamp, initialized: true },
        None => TraceCursor { last_seq: 0, stamp, initialized: false },
    }
}

pub(crate) async fn poll_trace_cursor(
    host: &PluginHost,
    store_path: &Path,
    cur: &mut TraceCursor,
) -> Vec<TraceEntry> {
    let next_stamp = trace_files_stamp(store_path);
    if next_stamp.0.is_none() {
        cur.initialized = false;
        cur.stamp = next_stamp;
        return Vec::new();
    }
    let db_replaced = cur.stamp.0.map(|s| (s.dev, s.ino)) != next_stamp.0.map(|s| (s.dev, s.ino));
    if cur.initialized && !db_replaced && next_stamp == cur.stamp {
        return Vec::new();
    }
    if db_replaced {
        if let Some(head) = rpc_latest_seq(host, store_path).await {
            if head < cur.last_seq {
                cur.last_seq = 0;
            }
        }
    }
    let mut out = Vec::new();
    loop {
        let Some(batch) = rpc_since_seq(host, store_path, cur.last_seq, None, 200, false).await
        else {
            return out;
        };
        if batch.is_empty() {
            break;
        }
        let full = batch.len() == 200;
        if let Some(last) = batch.last() {
            cur.last_seq = cur.last_seq.max(last.seq);
        }
        out.extend(batch);
        if !full || out.len() >= 2000 {
            break;
        }
    }
    cur.initialized = true;
    cur.stamp = next_stamp;
    out
}

fn discover_store_paths(sp: &Path) -> Vec<String> {
    let (def, mut out) = (
        resolve_store_db_path(None),
        BTreeSet::from([impromptu_store::redact_store_path(sp)]),
    );
    let sp_parent = (!impromptu_store::is_remote_store_target(&sp.to_string_lossy()))
        .then(|| sp.parent())
        .flatten();
    for d in [sp_parent, def.parent()].into_iter().flatten().filter(|p| !p.as_os_str().is_empty())
    {
        for p in std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()) {
            let hid = p.file_name().and_then(|s| s.to_str()).is_some_and(|n| n.starts_with('.'));
            let db =
                matches!(p.extension().and_then(|e| e.to_str()), Some("db" | "sqlite" | "sqlite3"));
            if p.is_file() && !hid && db {
                out.insert(p.display().to_string());
            }
        }
    }
    out.into_iter().collect()
}

pub(crate) fn resolve_ui_preferred_default_model(cfg: &ServerConfig) -> Result<Option<String>, String> {
    let Some(cp) = cfg.config_path.as_deref().filter(|p| p.exists()) else {
        return Ok(None);
    };
    let root: Value = impromptu_core::config::try_load_config(cp)?;
    Ok(opt_trimmed(root.get("models").and_then(|m| m.get("default")).and_then(Value::as_str))
        .or_else(|| {
            opt_trimmed(root.get("swarm").and_then(|s| s.get("model")).and_then(Value::as_str))
        }))
}

pub(crate) fn load_ui_models_from_store(
    cfg: &ServerConfig,
    store: &Store,
    now_ms: i64,
) -> Result<UiModelCatalog, String> {
    let rows = list_active_models(store, now_ms)?;
    if rows.is_empty() {
        return Ok(UiModelCatalog::default());
    }
    let preferred = resolve_ui_preferred_default_model(cfg)?.unwrap_or_default();
    let default_model = pick_default_model(&rows, &preferred, now_ms);
    let models = rows.iter().map(|r| model_to_ui_json(r, now_ms)).collect();
    Ok(UiModelCatalog { models, default_model })
}

pub(crate) fn load_ui_models(
    cfg: &ServerConfig,
    store: &Store,
    store_path: &Path,
    now_ms: i64,
) -> Result<UiModelCatalog, String> {
    let cat = load_ui_models_from_store(cfg, store, now_ms)?;
    if !cat.models.is_empty() {
        return Ok(cat);
    }
    match &cfg.model_catalog {
        Some(hook) => (hook.0)(store_path, now_ms),
        None => Ok(UiModelCatalog::default()),
    }
}

pub(crate) fn init_ui_store(store: &Store) -> Result<(), String> {
    AgentServices::ensure_store_tables(store)?;
    let _ = impromptu_swarm::ensure_read_marker_table(store);
    AgentServices::cleanup_legacy_nodes(store)?;
    let _ = impromptu_services::blobs::migrate_legacy_blobs_to_files(
        store,
        &impromptu_store::human_caller(),
    )
    .map_err(|e| eprintln!("warning: legacy blob migration skipped: {e}"));
    let _ = impromptu_swarm::consolidate_main_channel(store)
        .map_err(|e| eprintln!("warning: main channel consolidation skipped: {e}"));
    api_skills::seed_bundled_ui_skills(store)?;
    Ok(())
}

/// Tag applied to internal `StateFn` key-value nodes in `impromptu_store`; excluded from
/// `/api/state`'s `nodes` list alongside `blob_ref`.
pub(crate) const INTERNAL_STATE_NODE_TAG: &str = "state";

pub(crate) fn state_excluded_node_tags() -> Vec<String> {
    vec![
        impromptu_services::blobs::BLOB_REF_TAG.into(),
        INTERNAL_STATE_NODE_TAG.into(),
        impromptu_swarm::TAG_SWARM_WAKE.into(),
        "ui_tmux_state".into(),
    ]
}

pub(crate) fn effective_construction_mode(cfg: &ServerConfig) -> bool {
    if let Some(ref cache) = cfg.caches {
        return cache.0.cached_construction_mode(cfg);
    }
    settings::load_ui_settings(cfg.config_path.as_deref())
        .ok()
        .and_then(|s| s.core.construction_mode)
        .unwrap_or(cfg.construction_mode)
}

pub(crate) struct CollectedUiState {
    pub store_path: String,
    pub value: Value,
    pub catalog: Arc<services::CatalogSnapshot>,
    pub observatory: Arc<services::ObservatoryCacheEntry>,
}

pub(crate) fn collect_ui_state_json(
    store: &Store,
    store_path: &Path,
    cfg: &ServerConfig,
    now_ms: i64,
) -> Result<(String, Value), String> {
    let head_seq = store.head_seq()?;
    let construction_mode = effective_construction_mode(cfg);
    let out = collect_ui_state_json_with_context(
        store,
        store_path,
        cfg,
        now_ms,
        head_seq,
        construction_mode,
    )?;
    Ok((out.store_path, out.value))
}

pub(crate) fn collect_ui_state_json_with_context(
    store: &Store,
    store_path: &Path,
    cfg: &ServerConfig,
    now_ms: i64,
    head_seq: u64,
    construction_mode: bool,
) -> Result<CollectedUiState, String> {
    let agent_entries: Vec<(bool, i64, String, Value)> =
        roster_agent_list(store, cfg.stale_after_secs, now_ms)?
            .iter()
            .map(|row| actor_to_ui_json(row, cfg.stale_after_secs, now_ms))
            .collect();
    let live_agents = agent_entries.iter().filter(|a| a.0).count();
    let agents: Vec<Value> = agent_entries.into_iter().map(|a| a.3).collect();
    let since = head_seq.saturating_sub(200);
    let sp = impromptu_store::redact_store_path(store_path);
    let obs = api_observatory::get_or_refresh_observatory_snapshot_swr_at(
        cfg,
        store,
        store_path,
        Some(&agents),
        head_seq,
        now_ms,
    )?;
    let cat = services::get_or_refresh_catalog_swr_at(cfg, store, store_path, head_seq)?;
    let tags_snap = services::get_or_refresh_tags_snapshot_at(cfg, store, store_path, head_seq)?;
    let conversation =
        query_conversation(store, ConversationQuery { limit: Some(200), ..Default::default() })
            .map_err(|e| e.to_string())?;
    let raw_nodes = store.node_query(NodeQuery {
        exclude_tags: state_excluded_node_tags(),
        limit: Some(500),
        ..Default::default()
    })?;
    let hit_node_limit = raw_nodes.len() >= 500;
    let ui_constructions = if !hit_node_limit {
        raw_nodes
            .iter()
            .filter(|n| n.has_tag(ui_construct::UI_CONSTRUCT_NODE_KIND))
            .take(50)
            .cloned()
            .collect()
    } else {
        store.node_query(NodeQuery {
            tags: vec![ui_construct::UI_CONSTRUCT_NODE_KIND.into()],
            limit: Some(50),
            ..Default::default()
        })?
    };
    let nodes = raw_nodes;
    let events: Vec<_> = store.events_since(since, Some(200))?;
    let disabled: Vec<&str> = cat.disabled_plugins.iter().map(String::as_str).collect();
    let user_name = resolve_human_user(cfg);
    let mut val = json!({
        "store_path": sp,
        "available_stores": &cat.available_stores,
        "swarm_online": live_agents > 0,
        "live_agents": live_agents,
        "stale_after_secs": cfg.stale_after_secs,
        "server_now_ms": now_ms,
        "agents": agents,
        "nodes": nodes,
        "ui_constructions": ui_constructions,
        "edges": store.edge_list(None, None)?,
        "events": events,
        "conversation": conversation,
        "ui_version": &cat.ui_version,
        "hot_reload": cfg.hot_reload,
        "allow_restart": cfg.allow_restart,
        "construction_mode": construction_mode,
        "shortcuts": &cat.shortcuts,
        "commands": &cat.commands,
        "feedback": &cat.feedback,
        "models": &obs.slim_models,
        "default_model": &obs.default_model,
        "quota_profiles": &obs.slim_quota_profiles,
        "switch_plan": api_observatory::build_switch_plan(&agents, &obs.models, &obs.profile_rows, now_ms),
        "usage_summary": &obs.usage_summary,
        "slot_rollups": &obs.slim_slot_rollups,
        "endpoint_rollups": &obs.endpoint_rollups,
        "mine_usage_summary": &obs.mine_usage_summary,
        "skills": &cat.skills,
        "role_skills": &cat.role_skills,
        "agent_skills": &cat.agent_skills,
        "skill_paths": &cat.skill_paths,
        "plugins": &cat.plugins,
        "diagnostics": &cat.diagnostics,
        "tags": tags_snap.tags,
        "node_tags": tags_snap.node_tags,
        "plugin_widgets": &cat.plugin_widgets,
        "plugin_layouts": &cat.plugin_layouts,
        "plugin_objects": &cat.plugin_objects,
        "oop_widgets": &cat.plugin_widgets,
        "oop_layouts": &cat.plugin_layouts,
    });
    if let Some(obj) = val.as_object_mut() {
        obj.insert("ui_build_id".into(), json!(&cat.ui_build_id));
        obj.insert("human_user".into(), json!(&user_name));
        obj.insert("user_name".into(), json!(&user_name));
        obj.insert("viewer".into(), viewer_json(&user_name));
        obj.insert("disabled_plugins".into(), json!(disabled));
    }
    impromptu_store::redact_json_uri_passwords_in_place(&mut val);
    Ok(CollectedUiState { store_path: sp, value: val, catalog: cat, observatory: obs })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_test_common::EnvGuard;

    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[test]
    fn attach_config_stores_loads_toml_attachments() {
        let dir = tempfile::tempdir().unwrap();
        let db1 = dir.path().join("main.db");
        let db2 = dir.path().join("extra.db");
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            format!(
                "[store]\npath = \"{}\"\n\n[[stores]]\nalias = \"extra\"\npath = \"{}\"\n",
                db1.display(),
                db2.display()
            ),
        )
        .unwrap();
        let mut cfg = ServerConfig::new(&db1);
        attach_config_stores(&mut cfg, Some(&cfg_path)).unwrap();
        assert_eq!(cfg.stores, vec![("extra".to_string(), db2)]);
    }

    #[test]
    fn prepare_cli_server_config_honors_preset_default_store_and_config_path() {
        let dir = tempfile::tempdir().unwrap();
        let preset_db = dir.path().join("preset.db");
        let skill_dir = dir.path().join("preset_skills");
        std::fs::create_dir_all(&skill_dir).unwrap();
        let preset_cfg = dir.path().join("preset_config.toml");
        std::fs::write(&preset_cfg, format!("[skills]\npaths = [\"{}\"]\n", skill_dir.display()))
            .unwrap();

        let preset = Ui::with_store(&preset_db).with_config_path(&preset_cfg);
        let ui_args = UiServeArgs { no_hot_reload: true, ..Default::default() };
        let (cfg, watch) =
            Ui::prepare_cli_server_config(None, None, ui_args, Some(preset), false).unwrap();
        assert!(watch.is_none());
        assert_eq!(cfg.store_path, preset_db);
        assert_eq!(cfg.config_path.as_deref(), Some(preset_cfg.as_path()));
        let (pre_store, pre_path, _) =
            cfg.preopened.as_ref().and_then(|h| h.take_for(&preset_db)).expect("preopened store");
        assert_eq!(pre_path, preset_db);
        let seeded = impromptu_skills::list_skill_paths(&pre_store).unwrap();
        assert!(
            seeded.iter().any(|sp| sp.path == skill_dir.display().to_string()),
            "expected preset_config_path skill seeding on preset store: {seeded:?}"
        );
    }

    #[tokio::test]
    async fn ui_wire_guards_child_processes_unless_ui_port_specified() {
        let _lock = ENV_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("child_guard.db");
        let _ = impromptu_store::open_store_path(&db).unwrap();

        {
            let _env = EnvGuard::set(&[("IMP_PARENT_AGENT_ID", None), ("IMP_SPAWN_DEPTH", None)]);
            let mut ctx = Context::default();
            ctx.set_trusted("spawn_id", json!("s1"));
            assert!(matches!(
                Ui::wire(None, true, None, None, Some(&db), false, &mut ctx).await,
                Ok((false, None))
            ));
            assert!(matches!(
                Ui::wire(None, true, None, None, Some(&db), true, &mut ctx).await,
                Ok((false, None))
            ));
        }

        {
            let _env =
                EnvGuard::set(&[("IMP_PARENT_AGENT_ID", Some("lead")), ("IMP_SPAWN_DEPTH", None)]);
            let mut ctx = Context::default();
            assert!(matches!(
                Ui::wire(None, true, None, None, Some(&db), false, &mut ctx).await,
                Ok((false, None))
            ));
            assert!(matches!(
                Ui::wire(None, true, None, None, Some(&db), true, &mut ctx).await,
                Ok((false, None))
            ));

            // Explicit ui_port overrides child guard in both direct and as_source modes.
            let (bg, srv) =
                Ui::wire(None, true, Some(0), None, Some(&db), false, &mut ctx).await.unwrap();
            assert!(!bg);
            assert!(ctx.plugin_state_get("skills.bundled").is_some());
            srv.unwrap().shutdown().await;

            let mut src_ctx = Context::default();
            let preset = Ui::with_store(&db).with_auto_start(false);
            let slot = preset.addr.clone();
            let (bg, srv) =
                Ui::wire(Some(preset), true, Some(0), None, Some(&db), true, &mut src_ctx)
                    .await
                    .unwrap();
            assert!(bg && srv.is_none());
            let cancel = src_ctx.cancel.clone();
            let task = tokio::spawn(async move { src_ctx.run().await });
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
            while lock_or_recover(&slot).is_none() && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            assert!(lock_or_recover(&slot).is_some(), "explicit ui_port did not bind in as_source");
            cancel.cancel();
            let _ = task.await;
        }

        {
            let _env =
                EnvGuard::set(&[("IMP_PARENT_AGENT_ID", None), ("IMP_SPAWN_DEPTH", Some("1"))]);
            let mut ctx = Context::default();
            assert!(matches!(
                Ui::wire(None, true, None, None, Some(&db), false, &mut ctx).await,
                Ok((false, None))
            ));
            let mut cfg = ServerConfig::new(&db);
            cfg.port = 0;
            let ui = Ui::new(cfg);
            let mut reg_ctx = Context::default();
            ui.attach_source(&mut reg_ctx);
            let cancel = reg_ctx.cancel.clone();
            let task = tokio::spawn(async move { reg_ctx.run().await });
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            assert!(
                ui.addr().is_none(),
                "direct Ui::attach_source must skip start in child process"
            );
            cancel.cancel();
            let _ = task.await;
        }
    }

    #[test]
    fn collect_ui_state_json_excludes_internal_state_node() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state_filter.db");
        let store = impromptu_store::open_store_path(&db).unwrap();
        store
            .commit(
                &[],
                &[impromptu_store::CommitOp::PutNode {
                    id: Some("metric-0".into()),
                    tags: vec!["metric".into()],
                    owner: "bench".into(),
                    body: json!({ "label": "alpha", "latency_ms": 42 }),
                }],
            )
            .unwrap();
        let cfg = ServerConfig::new(&db);

        let (_, before) = collect_ui_state_json(&store, &db, &cfg, 1_000).unwrap();
        let before_ids: Vec<&str> =
            before["nodes"].as_array().unwrap().iter().filter_map(|n| n["id"].as_str()).collect();
        assert_eq!(before_ids, vec!["metric-0"]);

        // Internal `state` nodes must never leak into `/api/state` `nodes`, `tags`, or `node_tags`.
        store
            .node_put(
                &impromptu_store::Caller::new("lead"),
                impromptu_store::NodePutReq {
                    id: Some("state:agent:lead:kv".into()),
                    tags: vec![INTERNAL_STATE_NODE_TAG.into()],
                    body: json!({ "k": 1 }),
                    expected_version: None,
                },
            )
            .unwrap();
        // Projected `swarm_wake` state nodes carry an extra tag for SSE queries; neither the node
        // nor its secondary tag may leak into `/api/state` (including on a standalone `swarm_wake`
        // node without `state`).
        store
            .node_put(
                &impromptu_store::Caller::new("lead"),
                impromptu_store::NodePutReq {
                    id: Some("state:agent:lead:swarm.attention.wake".into()),
                    tags: vec![
                        INTERNAL_STATE_NODE_TAG.into(),
                        impromptu_swarm::TAG_SWARM_WAKE.into(),
                    ],
                    body: json!({ "target": "agent:lead", "wakes": [] }),
                    expected_version: None,
                },
            )
            .unwrap();
        store
            .node_put(
                &impromptu_store::Caller::new("lead"),
                impromptu_store::NodePutReq {
                    id: Some("wake-only-0".into()),
                    tags: vec![impromptu_swarm::TAG_SWARM_WAKE.into()],
                    body: json!({ "target": "agent:lead", "wakes": [] }),
                    expected_version: None,
                },
            )
            .unwrap();

        let (_, after) = collect_ui_state_json(&store, &db, &cfg, 2_000).unwrap();
        let after_ids: Vec<&str> =
            after["nodes"].as_array().unwrap().iter().filter_map(|n| n["id"].as_str()).collect();
        assert_eq!(
            after_ids,
            vec!["metric-0"],
            "internal state node must never leak into /api/state nodes"
        );
        let after_tags: Vec<&str> =
            after["tags"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        assert!(
            !after_tags.contains(&INTERNAL_STATE_NODE_TAG)
                && !after_tags.contains(&impromptu_swarm::TAG_SWARM_WAKE),
            "internal state/swarm_wake tag must never leak into /api/state tags: {after_tags:?}"
        );
        assert!(
            after["node_tags"].as_array().unwrap().iter().all(|nt| {
                nt["node_id"].as_str() != Some("state:agent:lead:kv")
                    && nt["node_id"].as_str() != Some("state:agent:lead:swarm.attention.wake")
                    && nt["node_id"].as_str() != Some("wake-only-0")
                    && nt["tag"].as_str() != Some(INTERNAL_STATE_NODE_TAG)
                    && nt["tag"].as_str() != Some(impromptu_swarm::TAG_SWARM_WAKE)
            }),
            "internal state node must never leak into /api/state node_tags: {:?}",
            after["node_tags"]
        );
    }

    #[tokio::test]
    async fn ui_emit_func_uses_forked_child_hmac_rpc_attached_store_not_parent_store() {
        use impromptu_core::rpc::RpcError;
        use impromptu_store::{
            build_store_registry_with_auth, mint_store_auth_token, Caller, OpenedStore,
            RpcStoreBackend, StoreOpenParams, StoreServerAuth, StoreServerOpener,
        };
        use impromptu_swarm::{ActorBridge, ActorBridgeConfig, AgentSpawnArgs, Spawn, SpawnConfig};

        struct SharedBackingOpener(Store);
        impl StoreServerOpener for SharedBackingOpener {
            fn open(&self, _: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
                Ok(OpenedStore {
                    backend: Arc::clone(self.0.backend()),
                    backend_name: "inproc-rpc".into(),
                    path: None,
                    shared_hooks: self.0.hooks().cloned(),
                })
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let backing = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
        impromptu_swarm::configure_swarm_store(&backing);
        // Bind parent `ui_emit_func` to a REAL HMAC-authenticated `RpcStoreBackend` locked to
        // `agent:lead` (which rejects any foreign principal); an `inproc://` child running under
        // `state_mode = "rpc"` must commit `ui://` events strictly via its own child-HMAC
        // `AttachedStore` (`agent:ui_rpc_child`), never through the parent's `Rpc` handle.
        let secret = [0x77u8; 32];
        let scope = "ui-hmac-scope";
        let lead_tok = mint_store_auth_token(&secret, Some(scope), "agent:lead").unwrap();
        let opener: Arc<dyn StoreServerOpener> = Arc::new(SharedBackingOpener(backing.clone()));
        let mut auth =
            StoreServerAuth::with_secret(secret, Some(scope.into())).with_primary_target(":inproc:");
        if let Some(hooks) = backing.hooks() {
            auth = auth.with_preinstalled_hooks(Arc::clone(hooks));
        }
        let lead_rpc = tokio::task::spawn_blocking(move || {
            RpcStoreBackend::connect_in_process_registry_with_token(
                move |shutdown| {
                    build_store_registry_with_auth(
                        "ui-lead-rpc",
                        Some("0.1.0"),
                        opener,
                        auth,
                        shutdown,
                    )
                },
                Some(lead_tok),
                StoreOpenParams { target: ":inproc:".into(), ..Default::default() },
            )
            .map(|b| Store::from_backend(Arc::new(b)).with_caller(Caller::raw("agent:lead")))
        })
        .await
        .unwrap()
        .unwrap();
        // Sanity: `lead_rpc` rejects committing as `agent:ui_rpc_child` directly.
        assert!(lead_rpc
            .emit_event(&Caller::new("ui_rpc_child"), "ui.toast", "ui:panel", None)
            .is_err());
        let lead_store = Arc::new(lead_rpc);
        let mut parent = impromptu_core::Context::default();
        register_ui_emit_handler(&mut parent, Arc::clone(&lead_store));

        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_c = Arc::clone(&done);
        parent.on("emit_ui", ["agent.message"], move |inp, _| {
            let done_c = Arc::clone(&done_c);
            async move {
                let c = inp.ctx.as_ref().expect("ctx");
                c.emit(
                    impromptu_core::Event::new("ui.toast", serde_json::json!({ "msg": "hi" })),
                    Some(&["ui://panel"]),
                )
                .await?;
                done_c.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(impromptu_core::Output::default())
            }
        });
        let spawn = Spawn::new(SpawnConfig {
            self_principal: "lead".into(),
            is_lead: true,
            cwd: tmp.path().to_path_buf(),
            ..SpawnConfig::default()
        });
        let sh = spawn.handle();
        parent.install(&spawn).unwrap();
        let mut ab_cfg = ActorBridgeConfig::new(backing.clone(), sh.clone());
        ab_cfg.store_secret = Some(secret.to_vec());
        ab_cfg.auth_scope = Some(scope.into());
        parent.install(&ActorBridge::new(ab_cfg)).unwrap();
        sh.sync_context(&parent);

        sh.tool_spawn_with_ctx(
            AgentSpawnArgs {
                target: Some("inproc://ui_rpc_child?state_mode=rpc".into()),
                role: Some("worker".into()),
                prompt: Some("toast".into()),
                keep_alive: Some(false),
                ..Default::default()
            },
            Some(&parent),
        )
        .await
        .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        while !done.load(std::sync::atomic::Ordering::SeqCst) {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for ui:// emit");
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        let evs: Vec<_> = backing
            .events_since(0, Some(200))
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "ui.toast" && e.target == "ui:panel")
            .collect();
        assert_eq!(evs.len(), 1, "{evs:?}");
        assert_eq!(evs[0].actor, "agent:ui_rpc_child", "ui:// spoofed parent: {:?}", evs[0]);
    }

    #[test]
    fn load_ui_models_prefers_configured_models_default_over_unthrottled_alphabetical() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("ui_models_default.db");
        let store = impromptu_store::open_store_path(&db).unwrap();
        let caller = impromptu_store::Caller::new("test");
        impromptu_models::ensure_model_tables(&store).unwrap();
        let now = 1_750_000_000_000_i64;
        impromptu_models::upsert_models_for_provider(
            &store,
            &caller,
            "acme",
            &[
                impromptu_models::Model {
                    id: "alpha-free".into(),
                    provider: "acme".into(),
                    tier: "unthrottled".into(),
                    status: "live".into(),
                    available: true,
                    no_limit: true,
                    metering: Some("NO_LIMIT".into()),
                    bucket_id: Some("internal".into()),
                    ttl_ms: Some(86_400_000),
                    ..Default::default()
                },
                impromptu_models::Model {
                    id: "zeta-primary".into(),
                    provider: "acme".into(),
                    tier: "usable".into(),
                    status: "live".into(),
                    available: true,
                    no_limit: false,
                    metering: Some("REQ".into()),
                    bucket_id: Some("shared".into()),
                    ttl_ms: Some(86_400_000),
                    ..Default::default()
                },
            ],
            now,
        )
        .unwrap();

        let cfg_p = dir.path().join("live_swarm.toml");
        std::fs::write(&cfg_p, "[models]\ndefault = \"zeta-primary\"\n").unwrap();
        let cfg = ServerConfig::new(&db).with_config_path(&cfg_p);
        let cat = load_ui_models(&cfg, &store, &db, now).unwrap();
        assert_eq!(cat.default_model.as_deref(), Some("zeta-primary"));

        // Without [models].default in config, unthrottled fallback still wins.
        let cfg_no_pref = ServerConfig::new(&db);
        let cat_no_pref = load_ui_models(&cfg_no_pref, &store, &db, now).unwrap();
        assert_eq!(cat_no_pref.default_model.as_deref(), Some("alpha-free"));
    }

    #[test]
    fn human_user_resolution_sanitizes_overrides_and_falls_back_cleanly() {
        // Sanitization: strips human:, strips @domain, trims, lowercases, drops unsafe chars,
        // and rejects non-human principal prefixes.
        assert_eq!(sanitize_human_user("jdoe").as_deref(), Some("jdoe"));
        assert_eq!(sanitize_human_user("  Jdoe@example.com ").as_deref(), Some("jdoe"));
        assert_eq!(sanitize_human_user("human:Alice.Smith@corp.test").as_deref(), Some("alice.smith"));
        assert_eq!(sanitize_human_user("@bob_1-2").as_deref(), Some("bob_1-2"));
        assert_eq!(sanitize_human_user("jdoe<script>").as_deref(), Some("jdoescript"));
        assert_eq!(sanitize_human_user("agent:worker1"), None);
        assert_eq!(sanitize_human_user("role:lead"), None);
        assert_eq!(sanitize_human_user("system:bot"), None);
        assert_eq!(sanitize_human_user("store:main"), None);
        assert_eq!(sanitize_human_user("   "), None);
        assert_eq!(sanitize_human_user("!!!"), None);

        // Env / config precedence: cfg.human_user -> $USER -> $LOGNAME -> "user".
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("u.db");
        let cfg = ServerConfig::new(&db);
        assert_eq!(resolve_human_user_with_env(&cfg, Some("jdoe"), Some("logbob")), "jdoe");
        assert_eq!(resolve_human_user_with_env(&cfg, Some(""), Some("logbob")), "logbob");
        assert_eq!(resolve_human_user_with_env(&cfg, None, None), "user");
        assert_eq!(resolve_human_user_with_env(&cfg, Some("   "), Some("!!!")), "user");

        let cfg_with_user = ServerConfig::new(&db).with_human_user("configured-user");
        assert_eq!(
            resolve_human_user_with_env(&cfg_with_user, Some("jdoe"), Some("logbob")),
            "configured-user"
        );

        // Authenticated/proxy request headers override configured user and OS $USER;
        // generic placeholders and non-human principals do not override.
        let mut hdrs = axum::http::HeaderMap::new();
        hdrs.insert("x-forwarded-user", "  Jdoe@example.com  ".parse().unwrap());
        let (u, from_hdr) = resolve_request_human_user_with_source(&cfg_with_user, &hdrs);
        assert_eq!(u, "jdoe");
        assert!(from_hdr);

        let mut generic_hdrs = axum::http::HeaderMap::new();
        generic_hdrs.insert("x-forwarded-user", "human".parse().unwrap());
        generic_hdrs.insert("x-impromptu-principal", "agent:worker1".parse().unwrap());
        let (u2, from_hdr2) = resolve_request_human_user_with_source(&cfg_with_user, &generic_hdrs);
        assert_eq!(u2, "configured-user");
        assert!(!from_hdr2);
    }
}
