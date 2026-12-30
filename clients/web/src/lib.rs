//! Stateless, zero-plugin-dependency Impromptu UI crate (`StaticUiHost`, embedded asset packs,
//! `<imp-frame>` sandbox helpers, `[ui]` settings, offline device pairing/QR, `ui://` emit
//! routing, bundled UI skills, and `ui_construct` / `ViewSpec` verification & compilation).

pub mod asset_pack;
mod auth;
mod bundled_skills;
pub mod config;
pub mod device_auth;
pub mod esm_bundle;
pub mod frame;
pub mod logo;
pub mod push;
pub mod rpc;
pub mod settings;
pub mod shortcuts;
pub mod static_host;
pub mod surface_verify;
pub mod tailscale;
pub mod ui_construct;
pub mod view_compiler;

pub use asset_pack::{
    register_embedded_ui_assets, EmbeddedPluginAssetPack, EmbeddedUiAssetBundle,
    UI_ASSETS_ROOT_ENV,
};
pub use auth::validate_auth_dir_outside_stores;
pub use impromptu_core::pkg::runtime::is_loopback_host;
pub use settings::{
    default_auth_dir, normalize_base_path, resolve_ui_auth_token, ui_config_hot_reload,
    validate_cors_origin, validate_funnel_allow_path, validate_instance_name, validate_public_url,
    DevConfig, IpCidr, BUILTIN_MOBILE_CORS_ORIGINS,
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

use impromptu_core::pkg::runtime::opt_trimmed;
use impromptu_core::state::{
    is_noop_target, AttachedBackend, Caller, CommitOp, PluginStoreHost, StoreBackend,
    StoreBackendExt as _, StoreTarget,
};
use impromptu_core::tool::ContextToolExt;
use impromptu_core::{lock_or_recover, Context};
use serde_json::{json, Value};
use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

static RUNTIME_BUILD_VERSION: OnceLock<&'static str> = OnceLock::new();

/// Sets the process build version label reported by `impromptu-ui --build-info` (first call wins).
pub fn set_build_version(version: Option<&'static str>) {
    if let Some(v) = version.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = RUNTIME_BUILD_VERSION.set(v);
    }
}

/// Returns the configured build version label, defaulting to [`impromptu_core::IMP_VERSION`].
pub fn build_version() -> &'static str {
    RUNTIME_BUILD_VERSION.get().copied().unwrap_or(impromptu_core::IMP_VERSION)
}

/// Canonical `core::EmitRouter` scheme owned by `clients/web/` (`ui://<surface-or-human>`).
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

static ATTACHED_BACKEND_RESOLVER: OnceLock<fn(&Context) -> Option<AttachedBackend>> =
    OnceLock::new();

/// Registers the host binary's `Context -> AttachedBackend` projection (for example mapping
/// `impromptu_store::adapter::AttachedStore` without coupling `impromptu_ui` to `impromptu_store`)
/// so forked `inproc://` children always commit `ui://` and `ui_construct` through their own
/// attached store handle and principal.
pub fn register_attached_backend_resolver(resolver: fn(&Context) -> Option<AttachedBackend>) {
    let _ = ATTACHED_BACKEND_RESOLVER.set(resolver);
}

pub(crate) fn resolve_ctx_attached_backend(ctx: &Context) -> Option<AttachedBackend> {
    if let Some(resolver) = ATTACHED_BACKEND_RESOLVER.get() {
        if let Some(att) = resolver(ctx) {
            return Some(att);
        }
    }
    ctx.extensions.get::<AttachedBackend>().map(|a| (*a).clone())
}

/// Builds the `ui://` [`impromptu_core::Func`] handler committing UI notifications into `store`
/// (observable by SSE/Inbox subscribers on `ui:<target>` or `human:<id>` when `ui://human:<id>`).
pub fn ui_emit_func(store: Arc<dyn StoreBackend>) -> impromptu_core::Func {
    impromptu_core::annotate_contract(
        impromptu_core::Func::on(
            "ui.route_ui",
            std::iter::empty::<&str>(),
            move |inp: impromptu_core::Input, _| {
                let store = Arc::clone(&store);
                async move {
                    let target = parse_ui_uri(&inp.name)?;
                    let canonical_uri = format!("{UI_SCHEME}://{target}");
                    // Prefer the calling context's own `AttachedBackend` so forked `inproc://`
                    // children commit as their own principal rather than through the parent handle.
                    let ctx_attached =
                        inp.ctx.as_deref().and_then(resolve_ctx_attached_backend);
                    let eff_store: Arc<dyn StoreBackend> = ctx_attached
                        .as_ref()
                        .map(|a| Arc::clone(&a.backend))
                        .unwrap_or(store);
                    let caller = if let Some(p) = ctx_attached
                        .as_ref()
                        .and_then(|att| opt_trimmed(att.principal.as_deref()))
                    {
                        Caller::new(p)
                    } else if let Some(p) = inp.ctx.as_ref().and_then(|c| {
                        let trusted = c.trusted();
                        trusted
                            .get("spawn_id")
                            .or_else(|| trusted.get("principal"))
                            .and_then(Value::as_str)
                            .and_then(|s| opt_trimmed(Some(s)))
                    }) {
                        Caller::new(p)
                    } else {
                        Caller::default()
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
                    let op = CommitOp::EmitEvent {
                        kind: inp.event.kind,
                        actor: caller.principal.clone(),
                        target: store_target,
                        payload,
                    };
                    tokio::task::spawn_blocking(move || {
                        eff_store.commit_as(&caller, &[], &[op]).map_err(|e| e.to_string())
                    })
                    .await
                    .map_err(|e| format!("ui:// emit task failed: {e}"))??;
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
pub fn register_ui_emit_handler(ctx: &mut Context, store: Arc<dyn StoreBackend>) {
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

fn ui_assets_root_from_env() -> Option<PathBuf> {
    std::env::var(UI_ASSETS_ROOT_ENV)
        .ok()
        .as_deref()
        .and_then(|s| opt_trimmed(Some(s)))
        .map(PathBuf::from)
}

#[derive(Clone)]
struct StoreHostHook(Arc<dyn PluginStoreHost>);

impl fmt::Debug for StoreHostHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StoreHostHook(..)")
    }
}

impl PartialEq for StoreHostHook {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for StoreHostHook {}

/// Host-side UI launch preset consumed by binary `ui_bridge` adapters when starting
/// [`static_host::StaticUiHost`] (with or without a colocated `store_http` server).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub store_path: PathBuf,
    pub bind: String,
    pub port: u16,
    pub allow_remote: bool,
    pub allow_unauthenticated: bool,
    pub frontend_dir: Option<PathBuf>,
    /// Opt-in static-asset overlay root (`IMP_UI_ASSETS_ROOT`).
    pub ui_assets_root: Option<PathBuf>,
    /// Relative plugin container subdirectories searched beneath `ui_assets_root`.
    pub ui_assets_plugin_subdirs: Vec<PathBuf>,
    pub hot_reload: bool,
    pub allow_restart: bool,
    pub construction_mode: bool,
    pub auth_token: Option<String>,
    pub device_auth: bool,
    pub auth_dir: Option<PathBuf>,
    pub instance_name: Option<String>,
    pub base_path: String,
    pub public_url: Option<String>,
    pub trusted_proxies: Vec<IpCidr>,
    pub allow_funnel: bool,
    pub funnel_allow_paths: Vec<String>,
    pub cors_origins: Vec<String>,
    pub push: push::PushConfig,
    pub config_path: Option<PathBuf>,
    pub plugin_roots: Vec<PathBuf>,
    pub builtin_plugin_roots: Vec<PathBuf>,
    pub dev: DevConfig,
    pub(crate) embedded_plugin_assets: Vec<EmbeddedPluginAssetPack>,
    pub(crate) push_transport: Option<push::PushTransportHook>,
    pub(crate) store_socket: Option<PathBuf>,
    store_host: Option<StoreHostHook>,
}

impl ServerConfig {
    pub fn new(store_path: impl Into<PathBuf>) -> Self {
        Self {
            store_path: store_path.into(),
            bind: "127.0.0.1".into(),
            port: 7700,
            allow_remote: false,
            allow_unauthenticated: false,
            frontend_dir: None,
            ui_assets_root: ui_assets_root_from_env(),
            ui_assets_plugin_subdirs: vec![PathBuf::from("packages")],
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
            push: push::PushConfig::default(),
            config_path: None,
            plugin_roots: Vec::new(),
            builtin_plugin_roots: Vec::new(),
            dev: DevConfig::default(),
            embedded_plugin_assets: Vec::new(),
            push_transport: None,
            store_socket: None,
            store_host: None,
        }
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

    /// Returns the embedded first-party plugin UI asset packs attached to this config.
    pub fn embedded_plugin_assets(&self) -> &[EmbeddedPluginAssetPack] {
        &self.embedded_plugin_assets
    }

    pub fn with_ui_assets_root(mut self, root: Option<PathBuf>) -> Self {
        self.ui_assets_root = root;
        self
    }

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

    pub fn with_builtin_plugin_roots(mut self, roots: impl IntoIterator<Item = PathBuf>) -> Self {
        for r in roots {
            if !self.builtin_plugin_roots.contains(&r) {
                self.builtin_plugin_roots.push(r);
            }
        }
        self
    }

    pub fn with_push_transport(mut self, transport: Arc<dyn push::PushHttpsTransport>) -> Self {
        self.push_transport = Some(push::PushTransportHook(transport));
        self
    }

    pub fn push_transport(&self) -> Option<&Arc<dyn push::PushHttpsTransport>> {
        self.push_transport.as_ref().map(|h| &h.0)
    }

    pub fn with_auth_token(mut self, token: impl Into<String>) -> Self {
        self.auth_token = opt_trimmed(Some(&token.into()));
        self
    }

    pub fn with_store_host(mut self, host: Arc<dyn PluginStoreHost>) -> Self {
        self.store_host = Some(StoreHostHook(host));
        self
    }
}

/// Cloneable UI preset carrying [`ServerConfig`], bound-address slot, and auto-start preference.
#[derive(Clone)]
pub struct Ui {
    pub config: ServerConfig,
    pub addr: Arc<Mutex<Option<SocketAddr>>>,
    auto_start: bool,
}

impl Default for Ui {
    fn default() -> Self {
        Self::auto_disabled()
    }
}

impl Ui {
    pub fn new(config: ServerConfig) -> Self {
        Self { config, addr: Arc::new(Mutex::new(None)), auto_start: true }
    }

    pub fn auto_disabled() -> Self {
        Self::with_store("").with_auto_start(false)
    }

    pub fn with_store(store_path: impl Into<PathBuf>) -> Self {
        Self::new(ServerConfig::new(store_path))
    }

    pub fn with_push_transport(mut self, transport: Arc<dyn push::PushHttpsTransport>) -> Self {
        self.config = self.config.with_push_transport(transport);
        self
    }

    pub fn with_store_host(mut self, host: Arc<dyn PluginStoreHost>) -> Self {
        self.config = self.config.with_store_host(host);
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

    /// Returns `true` when this [`Ui`] preset was configured to start automatically.
    pub const fn is_auto_start(&self) -> bool {
        self.auto_start
    }

    /// Registers bundled UI skills, the `ui://` emit handler, and the `ui_construct` tool on an
    /// agent [`Context`], preferring `ctx`'s [`AttachedBackend`] and otherwise opening
    /// `store_path` through an explicitly configured [`PluginStoreHost`].
    pub fn register_agent_ui_context(
        &self,
        store_path: &Path,
        cfg_path: Option<&Path>,
        store_socket: Option<&Path>,
        ctx: &mut Context,
    ) {
        let eff_cfg = self.config.config_path.as_deref().or(cfg_path);
        let sock = store_socket.or(self.config.store_socket.as_deref());
        let backend = resolve_ctx_attached_backend(ctx)
            .map(|a| a.backend)
            .or_else(|| {
                let host = self.config.store_host.as_ref()?;
                let raw = store_path.to_string_lossy();
                if is_noop_target(&raw) {
                    return None;
                }
                let target = StoreTarget::parse(&raw).ok()?;
                host.0.open_from_config_with_socket(&target, eff_cfg, sock).ok()
            });
        self.register_agent_ui_context_with_backend(backend, eff_cfg, ctx);
    }

    /// Registers bundled UI skills, and when `backend` is `Some`, the `ui://` emit handler and
    /// `ui_construct` tool on `ctx`.
    pub fn register_agent_ui_context_with_backend(
        &self,
        backend: Option<Arc<dyn StoreBackend>>,
        cfg_path: Option<&Path>,
        ctx: &mut Context,
    ) {
        Self::register_bundled_skills(ctx);
        let Some(store) = backend else {
            return;
        };
        let eff_cfg = self.config.config_path.as_deref().or(cfg_path);
        register_ui_emit_handler(ctx, Arc::clone(&store));
        ui_construct::register_ui_construct_tool_with_ui_dir(
            ctx,
            store,
            ui_construct::ui_assets_dir_for_config(eff_cfg),
        );
    }

    pub fn register_bundled_skills(ctx: &mut Context) {
        bundled_skills::register_bundled_ui_skills(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ui_uri_validates_boundary() {
        assert_eq!(parse_ui_uri("ui://inbox").unwrap(), "inbox");
        assert_eq!(parse_ui_uri("UI://human:alice/").unwrap(), "human:alice");
        for bad in ["ui", "ui://", "ui:///x", "http://inbox", "ui://a b", "ui://a\nb"] {
            assert!(parse_ui_uri(bad).is_err(), "bad={bad:?}");
        }
    }

    #[tokio::test]
    async fn ui_emit_prefers_child_attached_backend_and_principal() {
        let parent = impromptu_store::in_memory_store();
        let child = impromptu_store::in_memory_store();
        let mut child_ctx = Context::new();
        register_ui_emit_handler(&mut child_ctx, Arc::clone(parent.backend()));
        child_ctx.extensions.insert(
            AttachedBackend::new("default", Arc::clone(child.backend()), true)
                .with_principal(Some("agent:child-1".into())),
        );
        child_ctx
            .emit(impromptu_core::Event::new("notify", json!({"msg": "hi"})), Some(&["ui://human:alice"]))
            .await
            .unwrap();

        assert!(parent.events_since(0, None).unwrap().is_empty());
        let evs = child.events_since(0, None).unwrap();
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].actor, "agent:child-1");
        assert_eq!(evs[0].target, "human:alice");
        assert_eq!(evs[0].payload["ui_uri"], "ui://human:alice");
    }
}
