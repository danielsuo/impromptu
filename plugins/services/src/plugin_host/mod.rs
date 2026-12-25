//! Level-triggered [`PluginHost`] reconciler, continuous `EmitInbox` drain, backoff recovery,
//! graceful process-group teardown, and advisory host lock.

mod lifecycle;
mod types;

pub use types::{
    compute_spawn_hash, compute_spec_hash, DesiredPluginEntry, DesiredPluginSource, EmitSink,
    PluginHostConfig, PluginRunState, PluginRuntimeStatus,
};

use impromptu_core::plugin::discovery::{load_spec_from_path, load_spec_from_path_with_overlay};
use impromptu_core::plugin::exec::{
    apply_host_config_and_groups_with_overlay, merge_dynamic_config_schema,
    merge_json_schema_properties, send_widget_action, validate_widget_action_target, PreparedSpec,
};
use impromptu_core::plugin::supervisor::{
    dispatch_validated_emit_targets, validate_emit_msg, EmitInbox, PluginChildHandle,
};
use impromptu_core::plugin::{
    CallbackDecl, CallbackMode, Capability, CommandDescriptor, ConfigReloadParams, EventParams,
    HostContext, ObjectDescriptor, PluginSpec, PluginStoreBridge, ToolDecl, ToolsListResult,
    WidgetActionError, WidgetActionResult, DEFAULT_CALLBACK_TIMEOUT_MS, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{MethodSpec, RPC_METHODS_METHOD};
use impromptu_core::{lock_or_recover, matches_event_pattern, Context, Event, Func, Output, Plugin};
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
    pub inbox_store: Option<Arc<impromptu_store::Store>>,
}

impl PluginHostSetup {
    pub fn system(
        secret_store: Arc<crate::secrets::SecretStore>,
        inbox_store: Option<Arc<impromptu_store::Store>>,
    ) -> Self {
        Self {
            secret_store,
            probe: Arc::new(crate::plugin_setup::HostSetupProbe::default()),
            executor: Arc::new(crate::plugin_setup::HostRecipeExecutor),
            inbox_store,
        }
    }

    pub(super) fn caller(&self) -> impromptu_store::Caller {
        impromptu_store::Caller::new("plugin-host")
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

#[derive(Clone)]
pub struct PluginHost(Arc<PluginHostInner>);

struct PluginHostInner {
    config: PluginHostConfig,
    desired: Arc<dyn DesiredPluginSource>,
    emit_sink: Arc<dyn EmitSink>,
    store_bridge: Option<Arc<dyn PluginStoreBridge>>,
    setup: std::sync::OnceLock<PluginHostSetup>,
    versions: std::sync::OnceLock<crate::auto_update::PluginVersionRegistry>,
    notify_handlers: Mutex<BTreeMap<String, PluginNotifyHandler>>,
    host_rpc_handlers: Mutex<BTreeMap<String, PluginHostRpcHandler>>,
    reconcile_gate: AsyncMutex<()>,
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
            setup: std::sync::OnceLock::new(),
            versions: std::sync::OnceLock::new(),
            notify_handlers: Mutex::new(BTreeMap::new()),
            host_rpc_handlers: Mutex::new(BTreeMap::new()),
            reconcile_gate: AsyncMutex::new(()),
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
        use impromptu_turn::ContextTurnExt;
        if ctx.extensions.contains::<PluginHost>() {
            return Err("plugin_host already registered on this Context".into());
        }
        impromptu_turn::install_host_hooks(ctx);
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
        if let Err(err) = self.reconcile_once().await {
            eprintln!("[plugin-host] reconcile error: {err}");
        }
        loop {
            let sleep_dur = self.next_wake_delay();
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = self.0.wake.notified() => {}
                _ = tokio::time::sleep(sleep_dur) => {}
            }
            if stop.is_cancelled() {
                break;
            }
            if let Err(err) = self.reconcile_once().await {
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
        let _gate = self.0.reconcile_gate.lock().await;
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
            if !lock_or_recover(&self.0.state).active.contains_key(&name) {
                self.maybe_start_plugin(spec, spec_hash).await;
            }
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

    fn active_handle(&self, plugin: &str) -> Option<Arc<PluginChildHandle>> {
        lock_or_recover(&self.0.state)
            .active
            .get(plugin)
            .and_then(|a| a.prepared.handle.clone())
            .filter(|h| h.is_alive())
    }

    pub async fn call_rpc(
        &self,
        plugin: &str,
        method: &str,
        params: serde_json::Value,
        timeout: Option<Duration>,
    ) -> Result<serde_json::Value, String> {
        let mut handle = self.active_handle(plugin);
        if handle.is_none() {
            self.reconcile_once().await?;
            handle = self.active_handle(plugin);
        }
        let handle = handle.ok_or_else(|| format!("plugin '{plugin}' is not running"))?;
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
            let _ = self.reconcile_once().await;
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
        use impromptu_core::watch::{combine_stat_keys, ConfigWatch, WatchEvent};
        use std::sync::atomic::{AtomicU64, Ordering};

        let host = Arc::clone(self);
        let host_stat = Arc::clone(self);
        let cfg_p = impromptu_core::config::resolve_config_path(self.0.config.cfg_path.as_deref());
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
        .with_on_event(move |ev| {
            if matches!(ev, WatchEvent::Reloaded(_) | WatchEvent::Missing) {
                host_ev.notify_reconcile();
            }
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
