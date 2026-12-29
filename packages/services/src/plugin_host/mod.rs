//! Level-triggered [`PluginHost`] reconciler, continuous `EmitInbox` drain, backoff recovery,
//! graceful process-group teardown, and advisory host lock.

mod lifecycle;
mod types;

pub use types::{
    compute_spawn_hash, compute_spec_hash, DesiredPluginEntry, DesiredPluginSource, EmitSink,
    PluginHostConfig, PluginRunState, PluginRuntimeStatus,
};

use crate::local_io::plugin_fs::{
    apply_host_config_and_groups_with_overlay, dispatch_validated_emit_targets,
    load_spec_from_path, load_spec_from_path_with_overlay, merge_dynamic_config_schema,
    merge_json_schema_properties, validate_emit_msg, validate_widget_action_target,
};
// ABI-pinned supervisor substrate coupled to `impromptu_core::plugin::HostBridges`.
use impromptu_core::plugin::{
    send_widget_action, EmitInbox, PluginChildHandle, PreparedSpec,
};
use impromptu_core::plugin::{
    CallbackDecl, CallbackMode, Capability, CommandDescriptor, ConfigReloadParams, EventParams,
    HostContext, ObjectDescriptor, PluginSpec, PluginStoreBridge, ToolDecl, ToolsListResult,
    WidgetActionError, WidgetActionResult, DEFAULT_CALLBACK_TIMEOUT_MS, METHOD_EVENT_HANDLE,
    METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{MethodSpec, RPC_METHODS_METHOD};
use impromptu_core::{lock_or_recover, matches_event_pattern, Context, Event, Func, Output, Plugin};
use impromptu_core::state::{
    check_turn_store_access, is_human_principal, is_memory_target, is_remote_store_target,
    normalize_store_arg, redact_store_uri, redact_uri_passwords_in_text,
    turn_store_scope_from_trusted, validate_store_identifier, StoreAccessKind, StoreAccessMode,
    StoreBackend, TRUSTED_TURN_STORE,
};
use impromptu_core::tool::{current_tool_auth_context, ContextToolExt, DoorClass};
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{watch, Mutex as AsyncMutex, Notify};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

struct ActivePlugin {
    prepared: PreparedSpec,
    spawn_hash: u64,
    spec_hash: u64,
    started_at_ms: i64,
    started_instant: Instant,
    drain_stop: CancellationToken,
    drain_task: Option<JoinHandle<()>>,
    exit_watch_task: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct BackoffState {
    restarts: u32,
    next_retry_at: Option<Instant>,
    latched_error: bool,
    spec_hash: u64,
}

#[derive(Default)]
struct HostState {
    statuses: BTreeMap<String, PluginRuntimeStatus>,
    active: BTreeMap<String, ActivePlugin>,
    backoff: BTreeMap<String, BackoffState>,
    pending_restarts: BTreeSet<String>,
    lock_guard: Option<Flock<File>>,
    lock_held_by_other: bool,
    reconciled_once: bool,
}

#[derive(Clone)]
pub struct PluginHostSetup {
    pub secret_store: Arc<crate::secrets::SecretStore>,
    pub probe: Arc<dyn crate::plugin_setup::SetupProbe>,
    pub executor: Arc<dyn crate::plugin_setup::RecipeExecutor>,
    pub inbox_store: Option<Arc<dyn StoreBackend>>,
}

impl PluginHostSetup {
    pub fn system(
        secret_store: Arc<crate::secrets::SecretStore>,
        inbox_store: Option<Arc<dyn StoreBackend>>,
    ) -> Self {
        Self {
            secret_store,
            probe: Arc::new(crate::plugin_setup::HostSetupProbe::default()),
            executor: Arc::new(crate::plugin_setup::HostRecipeExecutor),
            inbox_store,
        }
    }

    pub(super) fn caller(&self) -> impromptu_core::state::Caller {
        impromptu_core::state::Caller::new("plugin-host")
    }

    /// Computes a non-secret fingerprint digest over the plugin's declared `[setup.secrets]`
    /// availability, backend (keychain/vault/env), and `fingerprint_sha256_8` so rotating,
    /// overriding, revoking, or deleting a secret restarts its live runtime cleanly.
    pub(super) fn secret_metadata_hash(&self, spec: &PluginSpec) -> u64 {
        let Some(ref setup) = spec.setup else {
            return 0;
        };
        if setup.secrets.is_empty() {
            return 0;
        }
        self.secret_store.plugin_secret_digest(&spec.name, setup)
    }
}

pub type PluginNotifyHandler = Arc<
    dyn Fn(String, serde_json::Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

pub type PluginHostRpcHandler = Arc<
    dyn Fn(
            String,
            serde_json::Value,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<serde_json::Value, String>> + Send>,
        > + Send
        + Sync,
>;

/// Host-bound per-alias Store attachment metadata forwarded selectively on [`PluginHost::call_rpc`]
/// (scoped strictly to `turn_store.allowed_read ∪ allowed_write` when `turn_store` is present).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct PluginHostStoreBinding {
    pub target: String,
    pub socket: Option<String>,
    pub auth_token: Option<String>,
    pub principal: Option<String>,
    pub role: Option<String>,
    pub primary: bool,
    pub mode: StoreAccessMode,
    pub remote: bool,
    pub store_uid: Option<String>,
    pub scope: Option<String>,
}

impl std::fmt::Debug for PluginHostStoreBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginHostStoreBinding")
            .field("target", &redact_store_uri(&self.target))
            .field("socket", &self.socket)
            .field("auth_token", &self.auth_token.as_ref().map(|_| "<redacted>"))
            .field("principal", &self.principal)
            .field("role", &self.role)
            .field("primary", &self.primary)
            .field("mode", &self.mode)
            .field("remote", &self.remote)
            .field("store_uid", &self.store_uid)
            .field("scope", &self.scope)
            .finish()
    }
}

impl PluginHostStoreBinding {
    fn to_trusted_value(&self) -> serde_json::Value {
        let mut m = serde_json::Map::new();
        m.insert("path".into(), serde_json::Value::String(self.target.clone()));
        m.insert("primary".into(), serde_json::Value::Bool(self.primary));
        m.insert("mode".into(), serde_json::Value::String(self.mode.as_str().to_string()));
        m.insert("remote".into(), serde_json::Value::Bool(self.remote));
        for (k, v) in [
            ("socket", self.socket.as_deref()),
            ("auth_token", self.auth_token.as_deref()),
            ("principal", self.principal.as_deref()),
            ("role", self.role.as_deref()),
            ("store_uid", self.store_uid.as_deref()),
            ("scope", self.scope.as_deref()),
        ] {
            if let Some(s) = v.map(str::trim).filter(|s| !s.is_empty()) {
                m.insert(k.into(), serde_json::Value::String(s.to_string()));
            }
        }
        serde_json::Value::Object(m)
    }
}

#[derive(Clone)]
pub struct PluginHost(Arc<PluginHostInner>);

struct PluginHostInner {
    config: PluginHostConfig,
    desired: Arc<dyn DesiredPluginSource>,
    emit_sink: Arc<dyn EmitSink>,
    store_bridge: Option<Arc<dyn PluginStoreBridge>>,
    store_bindings: Mutex<BTreeMap<String, PluginHostStoreBinding>>,
    setup: std::sync::OnceLock<PluginHostSetup>,
    versions: std::sync::OnceLock<crate::auto_update::PluginVersionRegistry>,
    notify_handlers: Mutex<BTreeMap<String, PluginNotifyHandler>>,
    host_rpc_handlers: Mutex<BTreeMap<String, PluginHostRpcHandler>>,
    reconcile_gate: AsyncMutex<()>,
    shutdown_cancel: CancellationToken,
    state: Mutex<HostState>,
    wake: Arc<Notify>,
    status_tx: watch::Sender<u64>,
}


fn try_acquire_host_lock(path: &Path) -> Result<Option<Flock<File>>, String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create lock dir {}: {e}", parent.display()))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(path)
        .map_err(|e| format!("open plugin host lock {}: {e}", path.display()))?;
    match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
        Ok(mut flock) => {
            let _ = flock.set_len(0);
            let _ = flock.seek(SeekFrom::Start(0));
            let _ = writeln!(flock, "{}", std::process::id());
            let _ = flock.sync_data();
            Ok(Some(flock))
        }
        Err((_, Errno::EWOULDBLOCK)) => Ok(None),
        Err((_, err)) => Err(format!(
            "acquire plugin host lock {}: {err}",
            path.display()
        )),
    }
}

impl PluginHost {
    pub fn new(
        config: PluginHostConfig,
        desired: Arc<dyn DesiredPluginSource>,
        emit_sink: Arc<dyn EmitSink>,
        store_bridge: Option<Arc<dyn PluginStoreBridge>>,
    ) -> Self {
        let (status_tx, _) = watch::channel(0u64);
        let host = Self(Arc::new(PluginHostInner {
            config,
            desired,
            emit_sink,
            store_bridge,
            store_bindings: Mutex::new(BTreeMap::new()),
            setup: std::sync::OnceLock::new(),
            versions: std::sync::OnceLock::new(),
            notify_handlers: Mutex::new(BTreeMap::new()),
            host_rpc_handlers: Mutex::new(BTreeMap::new()),
            reconcile_gate: AsyncMutex::new(()),
            shutdown_cancel: CancellationToken::new(),
            state: Mutex::new(HostState::default()),
            wake: Arc::new(Notify::new()),
            status_tx,
        }));
        host.install_version_handlers();
        host
    }

    fn install_version_handlers(&self) {
        let rpc_inner = Arc::downgrade(&self.0);
        self.register_host_rpc_handler(
            crate::auto_update::METHOD_HOST_PLUGIN_VERSION,
            Arc::new(move |caller_plugin, params| {
                let inner = rpc_inner.upgrade();
                Box::pin(async move {
                    let Some(inner) = inner else {
                        return Err("plugin host is shutting down".into());
                    };
                    let host = PluginHost(inner);
                    let changed = host
                        .versions()
                        .register_runtime_json(&caller_plugin, params)?;
                    if changed {
                        host.bump_status_gen();
                    }
                    Ok(serde_json::json!({ "ok": true, "changed": changed }))
                })
            }),
        );
        let notify_inner = Arc::downgrade(&self.0);
        self.register_notify_handler(
            crate::auto_update::NOTIFY_PLUGIN_VERSION,
            Arc::new(move |caller_plugin, params| {
                let inner = notify_inner.upgrade();
                Box::pin(async move {
                    let Some(inner) = inner else {
                        return;
                    };
                    let host = PluginHost(inner);
                    match host.versions().register_runtime_json(&caller_plugin, params) {
                        Ok(true) => host.bump_status_gen(),
                        Ok(false) => {}
                        Err(err) => {
                            eprintln!(
                                "[plugin:{caller_plugin}] ignored invalid {} payload: {}",
                                crate::auto_update::NOTIFY_PLUGIN_VERSION,
                                impromptu_core::redact::redact_secrets(&err)
                            );
                        }
                    }
                })
            }),
        );
    }

    pub(super) fn bump_status_gen(&self) {
        let next_gen = self.0.status_tx.borrow().wrapping_add(1);
        let _ = self.0.status_tx.send(next_gen);
    }

    /// Attaches a shared [`crate::auto_update::PluginVersionRegistry`] before starting plugins.
    pub fn attach_versions(&self, registry: crate::auto_update::PluginVersionRegistry) {
        let _ = self.0.versions.set(registry);
    }

    /// Returns this host's [`crate::auto_update::PluginVersionRegistry`].
    pub fn versions(&self) -> &crate::auto_update::PluginVersionRegistry {
        self.0
            .versions
            .get_or_init(crate::auto_update::PluginVersionRegistry::new)
    }

    /// Attaches platform-wide `[setup]` readiness evaluation, `SecretStore` scoped per-child
    /// env injection, and 1:1 auto-clearing Store `Inbox` sync to this host.
    pub fn attach_setup(&self, setup: PluginHostSetup) {
        let _ = setup.secret_store.warm_redaction_registry();
        let _ = self.0.setup.set(setup);
    }

    /// Returns the attached [`PluginHostSetup`] runtime, if configured.
    pub fn setup_runtime(&self) -> Option<&PluginHostSetup> {
        self.0.setup.get()
    }

    /// Registers a reverse JSON-RPC notification handler invoked when a hosted plugin sends
    /// `method` (without an `id`) to the host.
    pub fn register_notify_handler(
        &self,
        method: impl Into<String>,
        handler: PluginNotifyHandler,
    ) {
        lock_or_recover(&self.0.notify_handlers).insert(method.into(), handler);
    }

    pub fn register_host_rpc_handler(
        &self,
        method: impl Into<String>,
        handler: PluginHostRpcHandler,
    ) {
        lock_or_recover(&self.0.host_rpc_handlers).insert(method.into(), handler);
    }

    /// Returns all non-removed `(PluginSpec, enabled)` pairs with overlaid host config applied,
    /// suitable for `GET /api/plugins/setup` and `imp plugin setup` / `imp doctor`.
    pub fn setup_entries(&self) -> Vec<(PluginSpec, bool)> {
        let Ok(entries) = self.0.desired.list_desired() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.into_iter().filter(|e| !e.removed) {
            if let Ok(mut spec) = load_spec_from_path_with_overlay(
                &entry.path,
                self.0.config.cfg_path.as_deref(),
                self.0.config.user_cfg_path.as_deref(),
                entry.source == "builtin",
            ) {
                let manifest_default_enabled = spec.default_enabled;
                if entry.enabled && spec.groups.is_empty() && spec.default_enabled == Some(false) {
                    spec.default_enabled = Some(true);
                }
                let host_ctx = HostContext {
                    config_path: self.0.config.cfg_path.clone(),
                    principal: spec
                        .host
                        .principal
                        .clone()
                        .or_else(|| self.0.config.principal.clone()),
                    ..spec.host.clone()
                };
                apply_host_config_and_groups_with_overlay(
                    std::slice::from_mut(&mut spec),
                    &host_ctx,
                    self.0.config.user_cfg_path.as_deref(),
                    &self.0.config.plugin_configs,
                    &self.0.config.group_configs,
                );
                let enabled = entry.enabled && spec.has_any_enabled_group();
                spec.default_enabled = manifest_default_enabled;
                out.push((spec, enabled));
            }
        }
        out
    }

    pub fn notify_reconcile(&self) {
        self.0.wake.notify_one();
    }

    /// Auto-migrates `[[tables]]` declarations for all active desired plugins onto `bridge`.
    pub fn attach_store(&self, bridge: &dyn PluginStoreBridge) -> Result<(), String> {
        let mut owners: BTreeMap<String, String> = BTreeMap::new();
        for entry in self.0.desired.list_desired()? {
            if entry.removed || !entry.enabled {
                continue;
            }
            let spec = load_spec_from_path_with_overlay(
                &entry.path,
                self.0.config.cfg_path.as_deref(),
                self.0.config.user_cfg_path.as_deref(),
                entry.source == "builtin",
            )?;
            if spec.name != entry.name {
                return Err(format!(
                    "plugin manifest name '{}' does not match registry name '{}'",
                    spec.name, entry.name
                ));
            }
            if !spec.tables.is_empty()
                && ((self.0.config.cfg_path.is_none() && self.0.config.user_cfg_path.is_none())
                    || spec.allowed.allows(Capability::Tables))
            {
                for t in &spec.tables {
                    if let Some(prev) = owners.insert(t.name.clone(), spec.name.clone()) {
                        if prev != spec.name {
                            return Err(format!(
                                "table '{}' is owned by both '{}' and '{}'",
                                t.name, prev, spec.name
                            ));
                        }
                    }
                }
                bridge.ensure_tables(&spec.name, &spec.tables)?;
            }
        }
        Ok(())
    }

    pub fn wake_handle(&self) -> Arc<Notify> {
        self.0.wake.clone()
    }

    pub fn subscribe_status(&self) -> watch::Receiver<u64> {
        self.0.status_tx.subscribe()
    }

    pub fn statuses(&self) -> BTreeMap<String, PluginRuntimeStatus> {
        lock_or_recover(&self.0.state).statuses.clone()
    }

    /// Returns plugin-contributed Settings config schemas captured during `plugin/hello`.
    pub fn config_schemas(&self) -> Vec<(String, serde_json::Value)> {
        lock_or_recover(&self.0.state)
            .active
            .values()
            .filter_map(|p| {
                p.prepared
                    .spec
                    .config_schema
                    .clone()
                    .map(|s| (p.prepared.spec.name.clone(), s))
            })
            .collect()
    }

    /// Returns all discovered and running [`PluginSpec`]s for `SettingsCatalog` rollup,
    /// preserving manifest `[config_schema]`/`[groups.config_schema]` metadata (even for currently
    /// disabled plugins) while folding in any dynamic `HelloReply.config_schema` properties.
    pub fn catalog_specs(&self) -> Vec<PluginSpec> {
        let mut by_name: BTreeMap<String, PluginSpec> = BTreeMap::new();
        if let Ok(entries) = self.0.desired.list_desired() {
            for entry in entries.into_iter().filter(|e| !e.removed) {
                if let Ok(spec) = load_spec_from_path(&entry.path, None) {
                    by_name.insert(spec.name.clone(), spec);
                }
            }
        }
        let guard = lock_or_recover(&self.0.state);
        for active in guard.active.values() {
            let live = &active.prepared.spec;
            match by_name.get_mut(&live.name) {
                None => {
                    by_name.insert(live.name.clone(), live.clone());
                }
                Some(existing) => {
                    if let Some(ref dyn_schema) = live.config_schema {
                        merge_dynamic_config_schema(existing, dyn_schema);
                    }
                    for lg in &live.groups {
                        if let Some(ref gschema) = lg.config_schema {
                            if let Some(eg) = existing.groups.iter_mut().find(|g| g.name == lg.name)
                            {
                                match eg.config_schema.as_mut() {
                                    None => eg.config_schema = Some(gschema.clone()),
                                    Some(ms) => {
                                        merge_dynamic_group_props(ms, gschema);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        by_name.into_values().collect()
    }

    /// Returns live command descriptors from running plugins (`plugin.toml` + `plugin/hello`).
    pub fn command_descriptors(&self) -> Vec<CommandDescriptor> {
        lock_or_recover(&self.0.state)
            .active
            .values()
            .flat_map(|p| p.prepared.commands.iter().cloned())
            .collect()
    }

    /// Returns live omnibox object descriptors from running plugins (`plugin.toml` + `plugin/hello`).
    pub fn object_descriptors(&self) -> Vec<ObjectDescriptor> {
        lock_or_recover(&self.0.state)
            .active
            .values()
            .flat_map(|p| p.prepared.objects.iter().cloned())
            .collect()
    }

    pub fn status(&self, name: &str) -> Option<PluginRuntimeStatus> {
        lock_or_recover(&self.0.state).statuses.get(name).cloned()
    }

    pub fn lock_held(&self) -> bool {
        lock_or_recover(&self.0.state).lock_held_by_other
    }

    pub fn owns_lock(&self) -> bool {
        let g = lock_or_recover(&self.0.state);
        self.0.config.lock_path.is_none() || g.lock_guard.is_some()
    }

    pub fn restart_plugin(&self, name: &str) {
        {
            let mut g = lock_or_recover(&self.0.state);
            g.backoff.remove(name);
            g.pending_restarts.insert(name.to_string());
        }
        self.notify_reconcile();
    }

}

fn skip_host_lifecycle(trusted: &std::collections::BTreeMap<String, serde_json::Value>) -> bool {
    trusted.contains_key("spawn_id") || trusted.get("spawn_scope").is_some_and(|v| !v.is_null())
}

impl Plugin for PluginHost {
    fn name(&self) -> &str {
        "plugin_host"
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if ctx.extensions.contains::<PluginHost>() {
            return Err("plugin_host already registered on this Context".into());
        }
        ctx.register_ext_merger::<impromptu_core::agent::TurnDirective>(
            impromptu_core::agent::TurnDirective::merge,
        );
        if !ctx
            .extensions
            .contains::<Arc<dyn impromptu_core::agent::TurnToolAuthorizer>>()
        {
            let auth: Arc<dyn impromptu_core::agent::TurnToolAuthorizer> =
                Arc::new(impromptu_core::agent::DefaultTurnTaintAuthorizer);
            ctx.extensions.insert(auth);
        }
        impromptu_core::agent::model::ensure_tool_call_auth_gate(ctx);
        let host = self.clone();
        ctx.extensions.insert(host.clone());
        let src_host = host.clone();
        ctx.source_with_ctx(move |ac, _, stop| {
            let host = src_host.clone();
            let skip = skip_host_lifecycle(&ac.trusted());
            async move {
                if !skip {
                    host.run_loop(stop).await;
                }
            }
        });
        ctx.func(
            Func::on("plugin_host.shutdown", ["app.shutdown"], move |inp, _| {
                let host = host.clone();
                async move {
                    if inp.ctx().is_some_and(|c| {
                        let t = c.trusted();
                        skip_host_lifecycle(&t)
                            || t.get("persist_oop_plugins").and_then(serde_json::Value::as_bool)
                                == Some(true)
                    }) {
                        return Ok(Output::default());
                    }
                    host.shutdown().await;
                    Ok(Output::default())
                }
            })
            .with_priority(i32::MAX),
        );
        Ok(())
    }
}

impl PluginHost {
    pub fn spawn_loop(self: &Arc<Self>, stop: CancellationToken) -> JoinHandle<()> {
        let host = Arc::clone(self);
        tokio::spawn(async move { host.run(stop).await })
    }

    pub async fn run(&self, stop: CancellationToken) {
        self.run_loop(stop).await;
        self.shutdown().await;
    }

    async fn run_loop(&self, stop: CancellationToken) {
        if stop.is_cancelled() {
            return;
        }
        if let Err(err) = self.reconcile_once_with_cancel(Some(&stop)).await {
            eprintln!("[plugin-host] reconcile error: {err}");
        }
        loop {
            if stop.is_cancelled() {
                break;
            }
            let sleep_dur = self.next_wake_delay();
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = self.0.wake.notified() => {}
                _ = tokio::time::sleep(sleep_dur) => {}
            }
            if stop.is_cancelled() {
                break;
            }
            if let Err(err) = self.reconcile_once_with_cancel(Some(&stop)).await {
                eprintln!("[plugin-host] reconcile error: {err}");
            }
        }
    }

    fn next_wake_delay(&self) -> Duration {
        let now = Instant::now();
        let g = lock_or_recover(&self.0.state);
        let earliest = g.backoff.values().filter_map(|b| b.next_retry_at).min();
        match earliest {
            Some(at) if at <= now => Duration::from_millis(5),
            Some(at) => (at - now).min(self.0.config.tick_interval),
            None => self.0.config.tick_interval,
        }
    }

    fn ensure_host_lock(&self) -> Result<bool, String> {
        let Some(ref lock_path) = self.0.config.lock_path else {
            return Ok(true);
        };
        if lock_or_recover(&self.0.state).lock_guard.is_some() {
            return Ok(true);
        }
        match try_acquire_host_lock(lock_path)? {
            Some(flock) => {
                let mut g = lock_or_recover(&self.0.state);
                g.lock_guard = Some(flock);
                g.lock_held_by_other = false;
                Ok(true)
            }
            None => {
                lock_or_recover(&self.0.state).lock_held_by_other = true;
                Ok(false)
            }
        }
    }

    pub async fn reconcile_once(&self) -> Result<(), String> {
        self.reconcile_once_with_cancel(None).await
    }

    pub async fn reconcile_once_with_cancel(
        &self,
        cancel: Option<&CancellationToken>,
    ) -> Result<(), String> {
        // Combine any caller-supplied token with `shutdown_cancel` so `PluginHost::shutdown()`
        // always unblocks an in-flight `reconcile_once()` (`cancel = None`) without waiting on
        // slow probes/spawns while still leaving `reconciled_once` intact.
        let combined = match cancel {
            Some(tok) => {
                if tok.is_cancelled() || self.0.shutdown_cancel.is_cancelled() {
                    return Ok(());
                }
                let child = self.0.shutdown_cancel.child_token();
                let caller = tok.clone();
                let relay = child.clone();
                let forward = tokio::spawn(async move {
                    tokio::select! {
                        _ = caller.cancelled() => relay.cancel(),
                        _ = relay.cancelled() => {}
                    }
                });
                (child, Some(forward))
            }
            None => {
                if self.0.shutdown_cancel.is_cancelled() {
                    return Ok(());
                }
                (self.0.shutdown_cancel.clone(), None)
            }
        };
        struct CancelRelayGuard(Option<JoinHandle<()>>);
        impl Drop for CancelRelayGuard {
            fn drop(&mut self) {
                if let Some(h) = self.0.take() {
                    h.abort();
                }
            }
        }
        let _relay_guard = CancelRelayGuard(combined.1);
        let eff_cancel = &combined.0;
        if eff_cancel.is_cancelled() {
            return Ok(());
        }
        let _gate = tokio::select! {
            biased;
            _ = eff_cancel.cancelled() => return Ok(()),
            g = self.0.reconcile_gate.lock() => g,
        };
        if eff_cancel.is_cancelled() {
            return Ok(());
        }
        let lock_owned = self.ensure_host_lock()?;
        let entries = self.0.desired.list_desired()?;
        let live_names: BTreeSet<String> = entries
            .iter()
            .filter(|e| !e.removed)
            .map(|e| e.name.clone())
            .collect();

        let mut desired_enabled: BTreeMap<String, (PluginSpec, u64)> = BTreeMap::new();
        let mut load_errors: BTreeMap<String, String> = BTreeMap::new();
        let mut disabled_names = Vec::new();

        for entry in &entries {
            if entry.removed || !entry.enabled {
                disabled_names.push(entry.name.clone());
                continue;
            }
            match load_spec_from_path_with_overlay(
                &entry.path,
                self.0.config.cfg_path.as_deref(),
                self.0.config.user_cfg_path.as_deref(),
                entry.source == "builtin",
            ) {
                Ok(spec) if spec.name != entry.name => {
                    load_errors.insert(
                        entry.name.clone(),
                        format!(
                            "plugin manifest name '{}' does not match registry name '{}'",
                            spec.name, entry.name
                        ),
                    );
                }
                Ok(mut spec) => {
                    if !spec.is_agent_oop_eligible() {
                        continue;
                    }
                    if let Some(ref bridge) = self.0.store_bridge {
                        if !spec.tables.is_empty()
                            && ((self.0.config.cfg_path.is_none()
                                && self.0.config.user_cfg_path.is_none())
                                || spec.allowed.allows(Capability::Tables))
                        {
                            if let Err(err) = bridge.ensure_tables(&spec.name, &spec.tables) {
                                load_errors.insert(entry.name.clone(), err);
                                continue;
                            }
                        }
                    }
                    // `entry.enabled` reflects an explicitly enabled Store `PluginRecord`
                    // (including unsplit `default_enabled = false` manifests toggled on in UI);
                    // evaluate config against default `true` so parameter-only `[plugins.<name>]`
                    // tables keep the plugin and its capabilities enabled while explicit config
                    // disables still turn it off.
                    if spec.groups.is_empty() && spec.default_enabled == Some(false) {
                        spec.default_enabled = Some(true);
                    }
                    let store_target = spec.host.store_target.clone().or_else(|| {
                        self.0
                            .config
                            .extra_env
                            .get("IMP_STORE_TARGET")
                            .or_else(|| self.0.config.extra_env.get("IMP_STORE_PATH"))
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                    });
                    let host_ctx = HostContext {
                        config_path: self.0.config.cfg_path.clone(),
                        store_target,
                        principal: spec
                            .host
                            .principal
                            .clone()
                            .or_else(|| self.0.config.principal.clone()),
                        ..spec.host.clone()
                    };
                    apply_host_config_and_groups_with_overlay(
                        std::slice::from_mut(&mut spec),
                        &host_ctx,
                        self.0.config.user_cfg_path.as_deref(),
                        &self.0.config.plugin_configs,
                        &self.0.config.group_configs,
                    );
                    if let Some(err) = spec.group_config_error.clone() {
                        load_errors.insert(entry.name.clone(), err);
                        continue;
                    }
                    if !spec.has_any_enabled_group() {
                        disabled_names.push(entry.name.clone());
                        continue;
                    }
                    let mut hash = compute_spec_hash(&spec, &self.0.config.extra_env);
                    if let Some(setup_rt) = self.0.setup.get() {
                        hash ^= setup_rt.secret_metadata_hash(&spec);
                    }
                    desired_enabled.insert(entry.name.clone(), (spec, hash));
                }
                Err(err) => {
                    load_errors.insert(entry.name.clone(), err);
                }
            }
        }

        if !lock_owned {
            lock_or_recover(&self.0.state).pending_restarts.clear();
            self.publish_disabled_and_errors(&disabled_names, &live_names, &load_errors, true);
            for (name, (_, hash)) in &desired_enabled {
                self.publish_status(PluginRuntimeStatus::stopped(name, *hash, true));
            }
            self.clear_removed_statuses(&live_names);
            return Ok(());
        }

        let pending_restarts = {
            let mut g = lock_or_recover(&self.0.state);
            for name in &disabled_names {
                g.backoff.remove(name);
                g.pending_restarts.remove(name);
            }
            std::mem::take(&mut g.pending_restarts)
        };

        self.stop_stale_and_reap_crashed(&desired_enabled, &load_errors, &pending_restarts)
            .await;
        self.clear_removed_statuses(&live_names);
        self.publish_disabled_and_errors(&disabled_names, &live_names, &load_errors, false);
        let mut cleared_versions = false;
        for name in &disabled_names {
            cleared_versions |= self.versions().clear_runtime(name);
        }
        if cleared_versions {
            self.bump_status_gen();
        }
        if let Some(setup_rt) = self.0.setup.get() {
            if let Some(ref st) = setup_rt.inbox_store {
                let caller = setup_rt.caller();
                for name in &disabled_names {
                    let _ = crate::plugin_setup::resolve_plugin_setup_inbox(
                        st.as_ref(),
                        name,
                        &caller,
                    );
                }
            }
        }

        for (name, (spec, spec_hash)) in desired_enabled {
            if eff_cancel.is_cancelled() {
                return Ok(());
            }
            if !lock_or_recover(&self.0.state).active.contains_key(&name) {
                self.maybe_start_plugin(spec, spec_hash, Some(eff_cancel)).await;
            }
        }
        if eff_cancel.is_cancelled() {
            return Ok(());
        }
        lock_or_recover(&self.0.state).reconciled_once = true;
        Ok(())
    }

    pub async fn dispatch_widget_action(
        &self,
        plugin: &str,
        widget_kind: &str,
        action: &str,
        payload: serde_json::Value,
    ) -> Result<WidgetActionResult, WidgetActionError> {
        let snap = || {
            lock_or_recover(&self.0.state).active.get(plugin).map(|a| {
                (
                    a.prepared.spec.clone(),
                    a.prepared.widgets.clone(),
                    a.prepared.handle.clone(),
                    a.prepared.inbox.clone(),
                )
            })
        };
        let mut active_snap = snap();
        if active_snap
            .as_ref()
            .is_none_or(|(_, _, h, _)| h.as_ref().is_some_and(|x| !x.is_alive()))
        {
            if let Err(err) = self.reconcile_once().await {
                return Err(WidgetActionError::Upstream(err));
            }
            active_snap = snap();
        }
        let (spec, widgets, handle, inbox) = match active_snap {
            Some(v) => v,
            None => {
                let g = lock_or_recover(&self.0.state);
                if g.lock_held_by_other {
                    return Err(WidgetActionError::Upstream(format!(
                        "plugin '{plugin}' is hosted by another instance"
                    )));
                }
                if let Some(st) = g.statuses.get(plugin) {
                    if st.state == PluginRunState::Error {
                        return Err(WidgetActionError::Upstream(
                            st.last_error
                                .clone()
                                .unwrap_or_else(|| format!("plugin '{plugin}' failed to start")),
                        ));
                    }
                }
                return Err(WidgetActionError::NotFound(format!(
                    "plugin '{plugin}' not found or disabled"
                )));
            }
        };
        validate_widget_action_target(
            &spec,
            &widgets,
            widget_kind,
            self.0.config.cfg_path.is_some() || self.0.config.user_cfg_path.is_some(),
        )?;
        let handle = handle.filter(|h| h.is_alive()).ok_or_else(|| {
            WidgetActionError::Upstream(format!("plugin '{plugin}' process is not running"))
        })?;
        send_widget_action(&handle, &spec, &inbox, widget_kind, action, payload).await
    }

    /// Replaces the authoritative host-bound per-alias `(target, auth_token, principal)` Store
    /// bindings enforced and selectively forwarded by [`Self::call_rpc`].
    pub fn set_store_bindings(
        &self,
        bindings: BTreeMap<String, PluginHostStoreBinding>,
    ) -> Result<(), String> {
        let mut clean = BTreeMap::new();
        for (alias, binding) in bindings {
            let valid = validate_store_identifier("store alias", &alias).map_err(|_| {
                let scrubbed = redact_uri_passwords_in_text(&alias);
                format!("permission denied: invalid store alias '{scrubbed}'")
            })?;
            if alias != valid {
                return Err(format!("permission denied: invalid store alias '{alias}'"));
            }
            if binding.target.trim().is_empty() {
                return Err(format!(
                    "permission denied: store '{valid}' binding requires a non-empty target"
                ));
            }
            clean.insert(valid, binding);
        }
        *lock_or_recover(&self.0.store_bindings) = clean;
        Ok(())
    }

    fn configured_store_target(&self) -> Option<String> {
        self.0
            .config
            .extra_env
            .get("IMP_STORE_TARGET")
            .or_else(|| self.0.config.extra_env.get("IMP_STORE_PATH"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn active_handle(&self, plugin: &str) -> Option<Arc<PluginChildHandle>> {
        lock_or_recover(&self.0.state)
            .active
            .get(plugin)
            .and_then(|a| a.prepared.handle.clone())
            .filter(|h| h.is_alive())
    }

    fn active_rpc_target(
        &self,
        plugin: &str,
        tool_name: Option<&str>,
    ) -> Option<(Arc<PluginChildHandle>, Option<StoreAccessKind>, Option<String>)> {
        let g = lock_or_recover(&self.0.state);
        let active = g.active.get(plugin)?;
        let handle = active.prepared.handle.clone().filter(|h| h.is_alive())?;
        let access = tool_name.and_then(|name| {
            active
                .prepared
                .tools
                .iter()
                .chain(active.prepared.spec.tools.iter())
                .find(|t| t.name == name)
                .map(|t| {
                    StoreAccessKind::from_door(
                        DoorClass::from_slug(t.effective_door_slug()).unwrap_or_default(),
                    )
                })
        });
        let target = active
            .prepared
            .spec
            .host
            .store_target
            .clone()
            .or_else(|| self.configured_store_target());
        Some((handle, access, target))
    }

    fn prepare_scoped_rpc_params(
        &self,
        method: &str,
        mut params: serde_json::Value,
        tool_access: Option<StoreAccessKind>,
        host_store_target: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        use crate::services::{parse_trusted_stores_map, primary_path_matches, TRUSTED_STORES_KEY};
        use serde_json::{Map, Value};

        let is_tool_call = method == METHOD_TOOLS_CALL;
        let is_event_handle = method == METHOD_EVENT_HANDLE;
        if !is_tool_call && !is_event_handle {
            return Ok(params);
        }
        let Some(obj) = params.as_object_mut() else {
            return Ok(params);
        };
        let has_trusted_key = obj.get("trusted").is_some_and(|v| !v.is_null());
        let envelope_id_key = if is_tool_call { "name" } else { "kind" };
        let well_formed_envelope = obj
            .get(envelope_id_key)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        let active_turn_store = current_tool_auth_context().and_then(|c| {
            c.trusted().get(TRUSTED_TURN_STORE).filter(|v| !v.is_null()).cloned()
        });

        let mut trusted_map: BTreeMap<String, Value> = match obj.get("trusted") {
            None | Some(Value::Null) => BTreeMap::new(),
            Some(Value::Object(m)) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            Some(_) => return Err("permission denied: malformed trusted envelope".into()),
        };
        let caller_requested_stores = trusted_map.contains_key(TRUSTED_STORES_KEY);
        let mut inherited_turn_store = false;
        if let Some(ts) = active_turn_store {
            match trusted_map.get(TRUSTED_TURN_STORE) {
                Some(existing) if !existing.is_null() => {
                    if existing != &ts {
                        return Err(
                            "permission denied: trusted turn_store does not match active turn scope"
                                .into(),
                        );
                    }
                }
                _ => {
                    trusted_map.insert(TRUSTED_TURN_STORE.to_string(), ts);
                    inherited_turn_store = true;
                }
            }
        }

        let scope = turn_store_scope_from_trusted(&trusted_map)?;
        let caller_stores = parse_trusted_stores_map(Some(&trusted_map))?.cloned();
        let host_bindings = lock_or_recover(&self.0.store_bindings).clone();
        let has_host_bindings = !host_bindings.is_empty();
        let effective_stores: Option<Map<String, Value>> = if has_host_bindings {
            Some(
                host_bindings
                    .iter()
                    .map(|(k, v)| (k.clone(), v.to_trusted_value()))
                    .collect(),
            )
        } else {
            caller_stores
        };
        if let Some(ref stores) = effective_stores {
            trusted_map.insert(TRUSTED_STORES_KEY.to_string(), Value::Object(stores.clone()));
        }

        if let (Some(ref sc), Some(ref stores)) = (&scope, &effective_stores) {
            if !stores.contains_key(&sc.origin_alias) {
                return Err(format!("permission denied: unknown store '{}'", sc.origin_alias));
            }
        }

        let mut explicit_alias: Option<String> = None;
        if is_tool_call {
            if let Some(Value::String(raw_store)) = obj.get("args").and_then(|a| a.get("store")) {
                let access = tool_access.unwrap_or(StoreAccessKind::Write);
                if scope.is_some() || effective_stores.is_some() {
                    let alias = normalize_store_arg(raw_store)?;
                    if let Some(ref stores) = effective_stores {
                        if !stores.contains_key(alias) {
                            return Err(format!("permission denied: unknown store '{alias}'"));
                        }
                    }
                    check_turn_store_access(
                        alias,
                        scope.as_ref(),
                        Some(&trusted_map),
                        false,
                        access,
                    )?;
                    explicit_alias = Some(alias.to_string());
                } else {
                    let opt_field = |k: &str| {
                        trusted_map
                            .get(k)
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    };
                    let caller = opt_field("caller");
                    let principal = opt_field("principal");
                    let is_human_relay = match (caller, principal) {
                        (Some(c), Some(p)) => is_human_principal(c) && is_human_principal(p),
                        (Some(c), None) | (None, Some(c)) => is_human_principal(c),
                        (None, None) => self
                            .0
                            .config
                            .principal
                            .as_deref()
                            .is_some_and(is_human_principal),
                    };
                    let matches_host = host_store_target.is_some_and(|ht| {
                        ht.trim() == raw_store.trim()
                            || (!is_remote_store_target(raw_store)
                                && !is_memory_target(raw_store)
                                && primary_path_matches(Some(Path::new(ht)), raw_store))
                    });
                    if !is_human_relay && !matches_host {
                        normalize_store_arg(raw_store)?;
                    }
                }
            }
        }

        let mut write_trusted = inherited_turn_store;
        if let Some(ref stores) = effective_stores {
            let allow_host_inject = well_formed_envelope
                && (scope.is_some()
                    || (has_trusted_key && (explicit_alias.is_some() || caller_requested_stores)));
            if has_host_bindings && !allow_host_inject {
                trusted_map.remove(TRUSTED_STORES_KEY);
                if caller_requested_stores {
                    write_trusted = true;
                }
            } else if let Some(ref sc) = scope {
                let filtered: Map<String, Value> = stores
                    .iter()
                    .filter(|(alias, _)| {
                        sc.allowed_read.iter().any(|a| a == *alias)
                            || sc.allowed_write.iter().any(|a| a == *alias)
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                trusted_map.insert(TRUSTED_STORES_KEY.to_string(), Value::Object(filtered));
                write_trusted = true;
            } else if has_host_bindings {
                let primary_alias = stores
                    .iter()
                    .find(|(_, v)| v.get("primary").and_then(Value::as_bool) == Some(true))
                    .or_else(|| stores.iter().next())
                    .map(|(k, _)| k.as_str());
                let keep = explicit_alias.as_deref().or(primary_alias);
                let filtered: Map<String, Value> = stores
                    .iter()
                    .filter(|(alias, _)| keep == Some(alias.as_str()))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                trusted_map.insert(TRUSTED_STORES_KEY.to_string(), Value::Object(filtered));
                write_trusted = true;
            }
        }
        if write_trusted {
            let out: Map<String, Value> = trusted_map.into_iter().collect();
            obj.insert("trusted".to_string(), Value::Object(out));
        }
        Ok(params)
    }

    pub async fn call_rpc(
        &self,
        plugin: &str,
        method: &str,
        params: serde_json::Value,
        timeout: Option<Duration>,
    ) -> Result<serde_json::Value, String> {
        let tool_name = (method == METHOD_TOOLS_CALL)
            .then(|| params.get("name").and_then(serde_json::Value::as_str));
        let tool_name = tool_name.flatten();
        let mut target = self.active_rpc_target(plugin, tool_name);
        if target.is_none() {
            Box::pin(self.reconcile_once()).await?;
            target = self.active_rpc_target(plugin, tool_name);
        }
        let (handle, tool_access, host_store_target) =
            target.ok_or_else(|| format!("plugin '{plugin}' is not running"))?;
        let params =
            self.prepare_scoped_rpc_params(method, params, tool_access, host_store_target.as_deref())?;
        handle.call_raw(method, params, timeout).await
    }

    /// Fans a stateless event `kind` out to every active plugin declaring a matching callback,
    /// with one-hop relay for capability-validated direct callback emits (e.g. discovery deltas).
    /// Out-of-band `host/emit` notifications remain owned by each plugin's `EmitInbox` drain task.
    pub async fn broadcast_event(
        &self,
        kind: &str,
        payload: serde_json::Value,
        cancel: Option<&CancellationToken>,
    ) -> usize {
        let kind = kind.trim();
        if kind.is_empty() {
            return 0;
        }
        let needs_cold_reconcile = {
            let g = lock_or_recover(&self.0.state);
            !g.reconciled_once && !g.lock_held_by_other
        };
        if needs_cold_reconcile && self.matching_event_targets(kind).is_empty() {
            let _ = self.reconcile_once_with_cancel(cancel).await;
        }
        let (delivered, emitted) = self.fanout_event_once(kind, &payload, true, cancel).await;
        for ev in emitted {
            if ev.kind != kind {
                let _ = self.fanout_event_once(&ev.kind, &ev.payload, false, cancel).await;
            }
        }
        delivered
    }

    fn matching_event_targets(
        &self,
        kind: &str,
    ) -> Vec<(PluginSpec, CallbackDecl, Arc<PluginChildHandle>, EmitInbox)> {
        let g = lock_or_recover(&self.0.state);
        g.active
            .values()
            .filter_map(|a| {
                let h = a.prepared.handle.as_ref().filter(|x| x.is_alive())?.clone();
                let cb = a
                    .prepared
                    .callbacks
                    .iter()
                    .find(|c| c.command.is_none() && c.pattern == kind)
                    .or_else(|| {
                        a.prepared.callbacks.iter().find(|c| {
                            c.command.is_none() && matches_event_pattern(&c.pattern, kind)
                        })
                    })?
                    .clone();
                Some((a.prepared.spec.clone(), cb, h, a.prepared.inbox.clone()))
            })
            .collect()
    }

    async fn fanout_event_once(
        &self,
        kind: &str,
        payload: &serde_json::Value,
        relay_local: bool,
        cancel: Option<&CancellationToken>,
    ) -> (usize, Vec<Event>) {
        let targets = self.matching_event_targets(kind);
        let mut emitted = Vec::new();
        let mut delivered = 0usize;
        for (spec, cb, handle, inbox) in targets {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                break;
            }
            let params = EventParams {
                kind: kind.to_string(),
                turn: 0,
                payload: payload.clone(),
                state: None,
                state_meta: None,
            };
            let timeout =
                Duration::from_millis(cb.timeout_ms.unwrap_or(DEFAULT_CALLBACK_TIMEOUT_MS).max(1));
            let direct = match cb.mode {
                CallbackMode::Observe => {
                    handle.send_observe(params, cancel).await;
                    delivered += 1;
                    Vec::new()
                }
                CallbackMode::Blocking | CallbackMode::Async => {
                    match handle.request_event(params, timeout, cancel).await {
                        Ok(res) => {
                            delivered += 1;
                            res.emit
                        }
                        Err(_) => Vec::new(),
                    }
                }
            };
            if direct.is_empty() {
                continue;
            }
            let router = inbox.emit_router();
            for msg in direct {
                match validate_emit_msg(&spec.allowed, &spec.emit_allow, msg) {
                    Ok((ev, msg_targets)) => {
                        if let Err(err) = dispatch_validated_emit_targets(
                            ev,
                            &msg_targets,
                            router.as_ref(),
                            |local| {
                                if relay_local {
                                    emitted.push(local);
                                }
                            },
                        )
                        .await
                        {
                            eprintln!("[plugin:{}] broadcast emit ignored: {err}", spec.name);
                        }
                    }
                    Err(err) => {
                        eprintln!("[plugin:{}] broadcast emit rejected: {err}", spec.name);
                    }
                }
            }
        }
        (delivered, emitted)
    }

    async fn call_if_running<T>(
        &self,
        plugin: &str,
        method: &str,
        params: serde_json::Value,
        timeout: Option<Duration>,
        parse: impl FnOnce(serde_json::Value) -> Result<T, serde_json::Error>,
    ) -> Option<Result<T, String>> {
        let handle = self.active_handle(plugin)?;
        let res = handle.call_raw(method, params, timeout).await.and_then(|raw| {
            parse(raw).map_err(|e| format!("plugin '{plugin}' invalid {method} reply: {e}"))
        });
        Some(res)
    }

    /// Queries the live `rpc/methods` [`MethodSpec`] list of an already-running
    /// plugin subprocess without spawning stopped plugins.
    pub async fn list_methods_if_running(
        &self,
        plugin: &str,
        timeout: Option<Duration>,
    ) -> Option<Result<Vec<MethodSpec>, String>> {
        self.call_if_running(
            plugin,
            RPC_METHODS_METHOD,
            serde_json::Value::Null,
            timeout,
            serde_json::from_value,
        )
        .await
    }

    /// Queries the live `tools/list` declarations of an already-running plugin subprocess
    /// without spawning stopped plugins.
    pub async fn list_tools_if_running(
        &self,
        plugin: &str,
        timeout: Option<Duration>,
    ) -> Option<Result<Vec<ToolDecl>, String>> {
        self.call_if_running(
            plugin,
            METHOD_TOOLS_LIST,
            serde_json::json!({}),
            timeout,
            |raw| serde_json::from_value::<ToolsListResult>(raw).map(|r| r.tools),
        )
        .await
    }

    /// Watches `cfg_path` and desired `plugin.toml` manifests via [`ConfigWatch`], calling
    /// [`Self::notify_reconcile`] whenever a manifest or config file changes on disk.
    pub fn spawn_config_watch(
        self: &Arc<Self>,
        poll_interval: Duration,
        stop: CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        use crate::local_io::watch::{combine_stat_keys, ConfigWatch, WatchEvent};
        use std::sync::atomic::{AtomicU64, Ordering};

        let host = Arc::clone(self);
        let host_stat = Arc::clone(self);
        let cfg_p = crate::local_io::config::resolve_config_path(self.0.config.cfg_path.as_deref());
        let user_cfg_p = self
            .0
            .config
            .user_cfg_path
            .clone()
            .filter(|u| cfg_p.as_ref() != Some(u));
        let seq = Arc::new(AtomicU64::new(0));
        let seq_load = Arc::clone(&seq);
        let host_ev = Arc::clone(self);
        let cw = ConfigWatch::new(
            0u64,
            move || {
                let mut paths = Vec::new();
                if let Some(ref p) = cfg_p {
                    paths.push(p.clone());
                }
                if let Some(ref u) = user_cfg_p {
                    paths.push(u.clone());
                }
                if let Some(setup_rt) = host_stat.0.setup.get() {
                    paths.push(setup_rt.secret_store.meta_path());
                }
                if let Ok(entries) = host_stat.0.desired.list_desired() {
                    for e in entries {
                        let manifest = if e.path.is_dir() {
                            e.path.join("plugin.toml")
                        } else {
                            e.path
                        };
                        paths.push(manifest);
                    }
                }
                combine_stat_keys(&paths)
            },
            move || Ok(seq_load.fetch_add(1, Ordering::AcqRel) + 1),
        )
        .with_debounce(Duration::from_millis(25))
        .with_on_event(move |ev| match ev {
            WatchEvent::Reloaded(&seq) => {
                debug_assert!(seq > 0);
                host_ev.notify_reconcile();
            }
            WatchEvent::Missing => host_ev.notify_reconcile(),
            WatchEvent::Error(err) => debug_assert!(!err.is_empty()),
        });
        // Prime initial baseline synchronously so changes before the first poll tick still fire.
        let _ = cw.refresh_now();
        let step = poll_interval.max(Duration::from_millis(25));
        tokio::spawn(async move {
            let _keep_host = host;
            let mut ticker = tokio::time::interval(step);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = ticker.tick() => {
                        let _ = cw.get();
                    }
                }
            }
        })
    }

    pub async fn shutdown(&self) {
        self.0.shutdown_cancel.cancel();
        let _gate = self.0.reconcile_gate.lock().await;
        let active_names: Vec<String> = lock_or_recover(&self.0.state)
            .active
            .keys()
            .cloned()
            .collect();
        let (grace, term) = (self.0.config.shutdown_grace, self.0.config.term_grace);
        let mut set = tokio::task::JoinSet::new();
        let mut stopped = Vec::with_capacity(active_names.len());
        for name in active_names {
            if let Some((act, emit_sink)) = self.begin_stop_active_plugin(&name) {
                stopped.push(name.clone());
                set.spawn(async move {
                    lifecycle::finish_stop_taken_plugin(
                        &name,
                        act,
                        "shutdown",
                        grace,
                        term,
                        emit_sink.as_ref(),
                    )
                    .await;
                });
            }
        }
        while set.join_next().await.is_some() {}
        for name in stopped {
            self.publish_status(PluginRuntimeStatus::stopped(&name, 0, false));
        }
        let mut g = lock_or_recover(&self.0.state);
        g.lock_guard.take();
        g.lock_held_by_other = false;
    }
}

fn merge_dynamic_group_props(manifest: &mut serde_json::Value, dynamic: &serde_json::Value) {
    merge_json_schema_properties(manifest, dynamic);
}

#[cfg(test)]
mod version_handler_tests {
    use super::*;
    use crate::auto_update::{
        PluginVersionRegistry, VersionUpdateState, METHOD_HOST_PLUGIN_VERSION,
        NOTIFY_PLUGIN_VERSION,
    };
    use serde_json::json;

    struct EmptySource;
    impl DesiredPluginSource for EmptySource {
        fn list_desired(&self) -> Result<Vec<DesiredPluginEntry>, String> {
            Ok(Vec::new())
        }
        fn ensure_tables(&self, _spec: &PluginSpec) -> Result<(), String> {
            Ok(())
        }
    }

    struct NoopSink;
    impl EmitSink for NoopSink {
        fn emit_plugin_event(&self, _plugin: &str, _event: Event) -> Result<(), String> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn host_version_rpc_and_notify_bind_caller_and_fail_closed() {
        let host = PluginHost::new(
            PluginHostConfig::default(),
            Arc::new(EmptySource),
            Arc::new(NoopSink),
            None,
        );
        let shared = PluginVersionRegistry::new();
        host.attach_versions(shared.clone());
        let rx = host.subscribe_status();
        let gen0 = *rx.borrow();

        let rpc = lock_or_recover(&host.0.host_rpc_handlers)
            .get(METHOD_HOST_PLUGIN_VERSION)
            .cloned()
            .expect("host/plugin_version registered");
        let notify = lock_or_recover(&host.0.notify_handlers)
            .get(NOTIFY_PLUGIN_VERSION)
            .cloned()
            .expect("plugin.version registered");

        // Spoofing another plugin name is rejected fail-closed.
        assert!(rpc("alpha".into(), json!({ "plugin": "beta", "installed_version": "9.0.0" }))
            .await
            .is_err());
        assert!(shared.snapshot().is_empty());

        let ok = rpc(
            "alpha".into(),
            json!({
                "installed_version": "1.0.0",
                "available_version": "1.1.0",
                "status": "update_available",
                "summary": "Patch at /var/secret/dir"
            }),
        )
        .await
        .unwrap();
        assert_eq!(ok, json!({ "ok": true, "changed": true }));
        let gen1 = *rx.borrow();
        assert_ne!(gen1, gen0);
        let snap = shared.snapshot();
        assert_eq!(snap["alpha"].status, VersionUpdateState::UpdateAvailable);
        assert_eq!(snap["alpha"].summary.as_deref(), Some("Patch at [path]"));

        // Malformed notification leaves prior valid entry untouched and does not bump status.
        notify("alpha".into(), json!({ "status": "update_available" })).await;
        assert_eq!(*rx.borrow(), gen1);
        assert_eq!(shared.snapshot()["alpha"].available_version.as_deref(), Some("1.1.0"));

        // Valid notification updates in place; removing status clears ephemeral runtime entry.
        notify("alpha".into(), json!({ "installed_version": "1.1.0", "status": "up_to_date" })).await;
        assert_ne!(*rx.borrow(), gen1);
        assert_eq!(shared.snapshot()["alpha"].status, VersionUpdateState::UpToDate);

        host.publish_status(PluginRuntimeStatus::stopped("alpha", 1, false));
        host.clear_removed_statuses(&BTreeSet::new());
        assert!(!shared.snapshot().contains_key("alpha"));
    }
}

#[cfg(test)]
mod setup_offload_and_cancel_tests {
    use super::*;
    use crate::inbox::{INBOX_KIND_SETUP_REQUIRED, INBOX_NODE_KIND};
    use crate::plugin_setup::{
        AuthProbeOutcome, BinaryProbeOutcome, HostRecipeExecutor, SetupProbe,
    };
    use crate::secrets::SecretStore;
    use impromptu_core::plugin::manifest::{SetupAuthDecl, SetupBinaryDecl};
    use impromptu_core::state::NodeQuery;
    use impromptu_store::in_memory_store;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use tokio::sync::Notify;

    struct StaticSource(Vec<DesiredPluginEntry>);
    impl DesiredPluginSource for StaticSource {
        fn list_desired(&self) -> Result<Vec<DesiredPluginEntry>, String> {
            Ok(self.0.clone())
        }
        fn ensure_tables(&self, _spec: &PluginSpec) -> Result<(), String> {
            Ok(())
        }
    }

    #[derive(Default)]
    struct RecordingSink {
        statuses: Mutex<Vec<(String, PluginRunState)>>,
    }

    impl RecordingSink {
        fn snapshot(&self) -> Vec<(String, PluginRunState)> {
            lock_or_recover(&self.statuses).clone()
        }
    }

    impl EmitSink for RecordingSink {
        fn emit_plugin_event(&self, _plugin: &str, _event: Event) -> Result<(), String> {
            Ok(())
        }
        fn emit_status(&self, status: &PluginRuntimeStatus) -> Result<(), String> {
            lock_or_recover(&self.statuses).push((status.name.clone(), status.state));
            Ok(())
        }
    }

    fn write_static_plugin(dir: &Path, name: &str, setup_toml: &str) -> DesiredPluginEntry {
        let pdir = dir.join(name);
        std::fs::create_dir_all(&pdir).expect("mkdir plugin");
        std::fs::write(
            pdir.join("plugin.toml"),
            format!("name = \"{name}\"\nversion = \"0.1.0\"\n{setup_toml}\n"),
        )
        .expect("write plugin.toml");
        DesiredPluginEntry {
            name: name.to_string(),
            path: pdir,
            enabled: true,
            removed: false,
            source: "user".to_string(),
        }
    }

    fn make_setup(
        state_dir: &Path,
        probe: Arc<dyn SetupProbe>,
        inbox_store: Option<Arc<impromptu_store::Store>>,
    ) -> PluginHostSetup {
        PluginHostSetup {
            secret_store: Arc::new(
                SecretStore::vault_only(state_dir.to_path_buf()).with_env_fallback(false),
            ),
            probe,
            executor: Arc::new(HostRecipeExecutor),
            inbox_store: inbox_store.map(|s| s as Arc<dyn StoreBackend>),
        }
    }

    struct ScriptedProbe {
        block_on_binary: Option<String>,
        entered: Arc<Notify>,
        release: Mutex<Option<mpsc::Receiver<()>>>,
        missing_binary: Option<String>,
        panic_binary: Option<String>,
        probed: Mutex<Vec<String>>,
    }

    impl SetupProbe for ScriptedProbe {
        fn has_binary(&self, binary: &str) -> bool {
            self.missing_binary.as_deref() != Some(binary)
        }

        fn probe_binary(
            &self,
            decl: &SetupBinaryDecl,
            _override_path: Option<&str>,
        ) -> BinaryProbeOutcome {
            let bin = decl.effective_binary().to_string();
            lock_or_recover(&self.probed).push(bin.clone());
            if self.panic_binary.as_deref() == Some(bin.as_str()) {
                panic!("simulated setup probe panic for {bin}");
            }
            if self.block_on_binary.as_deref() == Some(bin.as_str()) {
                self.entered.notify_waiters();
                if let Some(rx) = lock_or_recover(&self.release).take() {
                    let _ = rx.recv_timeout(Duration::from_millis(600));
                }
            }
            if self.missing_binary.as_deref() == Some(bin.as_str()) {
                return BinaryProbeOutcome::Missing;
            }
            BinaryProbeOutcome::Found {
                path: format!("/usr/bin/{bin}"),
                version_output: format!("{bin} 1.0.0"),
            }
        }

        fn probe_auth(&self, _plugin: &str, _decl: &SetupAuthDecl) -> AuthProbeOutcome {
            AuthProbeOutcome::Unauthenticated { detail: Some("login required".into()) }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn setup_probe_offloads_off_tokio_worker_and_handles_error_defer_and_join_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let inbox = Arc::new(in_memory_store());
        let entered = Arc::new(Notify::new());
        let (release_tx, release_rx) = mpsc::channel();
        let probe = Arc::new(ScriptedProbe {
            block_on_binary: Some("alpha-bin".into()),
            entered: Arc::clone(&entered),
            release: Mutex::new(Some(release_rx)),
            missing_binary: Some("beta-bin".into()),
            panic_binary: Some("delta-bin".into()),
            probed: Mutex::new(Vec::new()),
        });
        let entries = vec![
            write_static_plugin(
                dir.path(),
                "alpha",
                "[setup]\n[[setup.requires_binaries]]\nname = \"Alpha\"\nbinary = \"alpha-bin\"",
            ),
            write_static_plugin(
                dir.path(),
                "beta",
                "[setup]\n[[setup.requires_binaries]]\nname = \"Beta\"\nbinary = \"beta-bin\"",
            ),
            write_static_plugin(
                dir.path(),
                "gamma",
                "[setup.auth]\nlabel = \"Gamma\"\nprobe_rpc = \"agent_runtime/auth_status\"",
            ),
            write_static_plugin(
                dir.path(),
                "delta",
                "[setup]\n[[setup.requires_binaries]]\nname = \"Delta\"\nbinary = \"delta-bin\"",
            ),
        ];
        let host = PluginHost::new(
            PluginHostConfig::default(),
            Arc::new(StaticSource(entries)),
            Arc::new(RecordingSink::default()),
            None,
        );
        host.attach_setup(make_setup(
            &dir.path().join("state"),
            probe,
            Some(Arc::clone(&inbox)),
        ));

        let ticks = Arc::new(AtomicUsize::new(0));
        let ticks_bg = Arc::clone(&ticks);
        let entered_bg = Arc::clone(&entered);
        let sibling = tokio::spawn(async move {
            entered_bg.notified().await;
            for _ in 0..3 {
                tokio::time::sleep(Duration::from_millis(15)).await;
                ticks_bg.fetch_add(1, Ordering::SeqCst);
            }
            let _ = release_tx.send(());
        });

        host.reconcile_once().await.expect("reconcile_once");
        sibling.await.expect("sibling task");

        assert!(
            ticks.load(Ordering::SeqCst) >= 3,
            "sibling async timer must tick while setup probe blocks off-executor"
        );
        let statuses = host.statuses();
        assert_eq!(statuses["alpha"].state, PluginRunState::Running);
        assert_eq!(statuses["beta"].state, PluginRunState::Error);
        assert!(
            statuses["beta"]
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("[setup:needs_binary]")),
            "unexpected beta error: {:?}",
            statuses["beta"].last_error
        );
        assert_eq!(
            statuses["gamma"].state,
            PluginRunState::Running,
            "probe_rpc-only auth must still defer and start"
        );
        assert_eq!(statuses["delta"].state, PluginRunState::Error);
        assert!(
            statuses["delta"]
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("[setup:error]")),
            "panicking spawn_blocking probe must fail closed: {:?}",
            statuses["delta"].last_error
        );
        assert!(!lock_or_recover(&host.0.state).active.contains_key("beta"));
        assert!(!lock_or_recover(&host.0.state).active.contains_key("delta"));
        assert!(lock_or_recover(&host.0.state).reconciled_once);

        let inbox_nodes = inbox
            .node_query(NodeQuery {
                tags: vec![INBOX_NODE_KIND.into()],
                ..NodeQuery::default()
            })
            .expect("query setup inbox");
        let synced_plugins: BTreeSet<String> = inbox_nodes
            .iter()
            .filter(|n| {
                n.body.get("inbox_kind").and_then(serde_json::Value::as_str)
                    == Some(INBOX_KIND_SETUP_REQUIRED)
            })
            .filter_map(|n| {
                n.tags
                    .iter()
                    .find_map(|t| t.strip_prefix("setup_plugin:").map(str::to_string))
            })
            .collect();
        assert!(synced_plugins.contains("beta"), "beta inbox missing: {synced_plugins:?}");
        assert!(synced_plugins.contains("gamma"), "gamma inbox missing: {synced_plugins:?}");
        assert!(!synced_plugins.contains("alpha"), "ready alpha should not open inbox card");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn reconcile_honors_stop_before_during_and_between_plugins() {
        let dir = tempfile::tempdir().expect("tempdir");
        let make_entries = |sub: &str| {
            let root = dir.path().join(sub);
            vec![
                write_static_plugin(
                    &root,
                    "a",
                    "[setup]\n[[setup.requires_binaries]]\nname = \"A\"\nbinary = \"bin-a\"",
                ),
                write_static_plugin(
                    &root,
                    "b",
                    "[setup]\n[[setup.requires_binaries]]\nname = \"B\"\nbinary = \"bin-b\"",
                ),
                write_static_plugin(
                    &root,
                    "c",
                    "[setup]\n[[setup.requires_binaries]]\nname = \"C\"\nbinary = \"bin-c\"",
                ),
            ]
        };

        // (i) Cancelling `stop` before `run()` starts spawns 0 plugins.
        let sink_pre = Arc::new(RecordingSink::default());
        let probe_pre = Arc::new(ScriptedProbe {
            block_on_binary: None,
            entered: Arc::new(Notify::new()),
            release: Mutex::new(None),
            missing_binary: None,
            panic_binary: None,
            probed: Mutex::new(Vec::new()),
        });
        let host_pre = PluginHost::new(
            PluginHostConfig::default(),
            Arc::new(StaticSource(make_entries("pre"))),
            sink_pre.clone(),
            None,
        );
        host_pre.attach_setup(make_setup(&dir.path().join("state-pre"), probe_pre.clone(), None));
        let stop_pre = CancellationToken::new();
        stop_pre.cancel();
        host_pre.run(stop_pre).await;
        assert!(sink_pre.snapshot().is_empty(), "pre-cancelled run must emit no plugin starts");
        assert!(lock_or_recover(&probe_pre.probed).is_empty());
        assert!(!lock_or_recover(&host_pre.0.state).reconciled_once);

        // (ii) Cancelling `stop` while `b` is blocked in SetupProbe returns promptly, never
        // publishes `Starting` for `b` or `c`, leaves `reconciled_once == false`, and shuts down `a`.
        let sink_mid = Arc::new(RecordingSink::default());
        let b_entered = Arc::new(Notify::new());
        let (b_release_tx, b_release_rx) = mpsc::channel();
        let probe_mid = Arc::new(ScriptedProbe {
            block_on_binary: Some("bin-b".into()),
            entered: Arc::clone(&b_entered),
            release: Mutex::new(Some(b_release_rx)),
            missing_binary: None,
            panic_binary: None,
            probed: Mutex::new(Vec::new()),
        });
        let host_mid = Arc::new(PluginHost::new(
            PluginHostConfig::default(),
            Arc::new(StaticSource(make_entries("mid"))),
            sink_mid.clone(),
            None,
        ));
        host_mid.attach_setup(make_setup(&dir.path().join("state-mid"), probe_mid.clone(), None));
        let stop_mid = CancellationToken::new();
        let run_host = Arc::clone(&host_mid);
        let run_stop = stop_mid.clone();
        let run_task = tokio::spawn(async move {
            run_host.run(run_stop).await;
        });

        tokio::time::timeout(Duration::from_secs(2), b_entered.notified())
            .await
            .expect("b probe entered");
        assert!(lock_or_recover(&host_mid.0.state).active.contains_key("a"));
        stop_mid.cancel();
        tokio::time::timeout(Duration::from_millis(250), run_task)
            .await
            .expect("run() must exit promptly without waiting for b's blocked setup probe")
            .expect("run task join");
        let _ = b_release_tx.send(());

        let events = sink_mid.snapshot();
        assert!(
            !events.iter().any(|(n, _)| n == "b" || n == "c"),
            "cancelled reconcile must never publish Starting/Running for b or c: {events:?}"
        );
        assert!(
            !lock_or_recover(&probe_mid.probed).iter().any(|b| b == "bin-c"),
            "plugin c must never be probed after cancellation"
        );
        assert!(!lock_or_recover(&host_mid.0.state).reconciled_once);
        assert!(lock_or_recover(&host_mid.0.state).active.is_empty());
        let a_states: Vec<PluginRunState> =
            events.iter().filter(|(n, _)| n == "a").map(|(_, s)| *s).collect();
        assert_eq!(
            a_states,
            vec![
                PluginRunState::Starting,
                PluginRunState::Running,
                PluginRunState::Stopping,
                PluginRunState::Stopped,
            ]
        );

        // (iii) `reconcile_once()` (`cancel = None`) starts all 3 and sets `reconciled_once = true`,
        // and a subsequent cancelled `reconcile_once_with_cancel` preserves `reconciled_once = true`.
        let host_full = PluginHost::new(
            PluginHostConfig::default(),
            Arc::new(StaticSource(make_entries("full"))),
            Arc::new(RecordingSink::default()),
            None,
        );
        let probe_full = Arc::new(ScriptedProbe {
            block_on_binary: None,
            entered: Arc::new(Notify::new()),
            release: Mutex::new(None),
            missing_binary: None,
            panic_binary: None,
            probed: Mutex::new(Vec::new()),
        });
        host_full.attach_setup(make_setup(&dir.path().join("state-full"), probe_full, None));
        host_full.reconcile_once().await.expect("full reconcile_once");
        assert!(lock_or_recover(&host_full.0.state).reconciled_once);
        for name in ["a", "b", "c"] {
            assert_eq!(host_full.statuses()[name].state, PluginRunState::Running);
        }
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        host_full
            .reconcile_once_with_cancel(Some(&cancelled))
            .await
            .expect("cancelled reconcile_once_with_cancel");
        assert!(lock_or_recover(&host_full.0.state).reconciled_once);

        // (iv) `PluginHost::shutdown()` cancels an in-flight uncancelled `reconcile_once()`
        // (`cancel = None`) blocked inside `SetupProbe`, releases `reconcile_gate` promptly,
        // stops already-started plugin `a`, and never starts `b` or `c`.
        let sink_shut = Arc::new(RecordingSink::default());
        let b_shut_entered = Arc::new(Notify::new());
        let (b_shut_tx, b_shut_rx) = mpsc::channel();
        let probe_shut = Arc::new(ScriptedProbe {
            block_on_binary: Some("bin-b".into()),
            entered: Arc::clone(&b_shut_entered),
            release: Mutex::new(Some(b_shut_rx)),
            missing_binary: None,
            panic_binary: None,
            probed: Mutex::new(Vec::new()),
        });
        let host_shut = Arc::new(PluginHost::new(
            PluginHostConfig::default(),
            Arc::new(StaticSource(make_entries("shut"))),
            sink_shut.clone(),
            None,
        ));
        host_shut.attach_setup(make_setup(&dir.path().join("state-shut"), probe_shut.clone(), None));
        let rec_host = Arc::clone(&host_shut);
        let rec_task = tokio::spawn(async move { rec_host.reconcile_once().await });

        tokio::time::timeout(Duration::from_secs(2), b_shut_entered.notified())
            .await
            .expect("b probe entered during reconcile_once");
        assert!(lock_or_recover(&host_shut.0.state).active.contains_key("a"));

        tokio::time::timeout(Duration::from_millis(500), host_shut.shutdown())
            .await
            .expect("PluginHost::shutdown must cancel in-flight reconcile_once without stalling");
        tokio::time::timeout(Duration::from_millis(250), rec_task)
            .await
            .expect("in-flight reconcile_once must finish promptly on shutdown")
            .expect("join reconcile_once")
            .expect("reconcile_once Ok");
        let _ = b_shut_tx.send(());

        assert!(lock_or_recover(&host_shut.0.state).active.is_empty());
        assert!(!lock_or_recover(&host_shut.0.state).reconciled_once);
        let shut_events = sink_shut.snapshot();
        assert!(
            !shut_events.iter().any(|(n, _)| n == "b" || n == "c"),
            "shutdown-cancelled reconcile_once must not start b or c: {shut_events:?}"
        );
        assert!(
            !lock_or_recover(&probe_shut.probed).iter().any(|b| b == "bin-c"),
            "plugin c must never be probed after shutdown"
        );
    }
}
