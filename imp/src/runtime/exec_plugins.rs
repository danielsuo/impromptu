//! Host [`ExecPlugins`] and [`RuntimeExecPlugins`] implementation with per-slot
//! reload and shutdown isolation (`specs/packages.md` §§2.1, 3.5, 5.5, 7.3 `W4.1a`).

use impromptu_core::lock_or_recover;
use impromptu_core::pkg::{
    ConfigProvider, ConfigProviderExt, ExecPlugins, ExecPluginsConfig, MountedSlotSpec,
    RuntimeExecPlugins, SlotLifecycleState, SlotRuntimeStatus, TrustRing,
};
use impromptu_core::plugin::exec::{
    apply_host_config_and_groups_with_overlay, ExecPlugins as CoreExecPlugins, PluginReloadHandle,
};
use impromptu_core::plugin::lifecycle::{
    ConfigReloadParams, ConfigReloadResult, GroupConfigEntry,
};
use impromptu_core::plugin::protocol::{LayoutDescriptor, TableDecl, WidgetDescriptor};
use impromptu_core::plugin::supervisor::PluginChildHandle;
use impromptu_core::plugin::{PluginSpec, PluginStoreBridge, RuntimeBridge};
use impromptu_core::{Context, Plugin, RefFut};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type UiDescriptorPair = (Vec<WidgetDescriptor>, Vec<LayoutDescriptor>);
type PluginTables = Vec<(String, Vec<TableDecl>)>;

/// Applies `[packages.<name>]` and `[packages.<name>.slots]` toggles from `config`
/// onto each [`MountedSlotSpec`] that carries a `package_name`.
pub fn filter_mounted_with_config(
    mounted: impl IntoIterator<Item = MountedSlotSpec>,
    config: &dyn ConfigProvider,
) -> Vec<MountedSlotSpec> {
    mounted
        .into_iter()
        .map(|mut slot| {
            if let Some(pkg) = slot.package_name.as_deref() {
                slot.enabled = match slot.slot_addr.as_deref() {
                    Some(addr) => config.effective_slot_enabled(pkg, addr, true, slot.enabled),
                    None => config.package_enabled(pkg).unwrap_or(slot.enabled),
                };
            }
            slot
        })
        .collect()
}

fn check_pinned_groups(spec: &PluginSpec, params: &ConfigReloadParams) -> Result<(), String> {
    for group in &spec.groups {
        if group.pinned && !params.group_enabled(&group.name, group.is_default_enabled()) {
            return Err(format!(
                "plugin '{}' group '{}' is pinned and cannot be disabled",
                spec.name, group.name
            ));
        }
    }
    Ok(())
}

fn compute_reload_params_for_spec(
    spec: &PluginSpec,
    cfg_path: Option<&Path>,
    bootstrap_configs: &BTreeMap<String, Value>,
) -> Result<ConfigReloadParams, String> {
    let mut next_spec = spec.clone();
    let mut host = next_spec.host.clone();
    let overlay_cfg = match (host.config_path.as_deref(), cfg_path) {
        (Some(base), Some(p))
            if base != p && super::fs_io::is_bundle_default_config_path(base, &[]) =>
        {
            Some(p)
        }
        (_, Some(p)) => {
            host.config_path = Some(p.to_path_buf());
            None
        }
        (_, None) => None,
    };
    apply_host_config_and_groups_with_overlay(
        std::slice::from_mut(&mut next_spec),
        &host,
        overlay_cfg,
        bootstrap_configs,
        &BTreeMap::new(),
    );
    if let Some(err) = next_spec.group_config_error {
        return Err(err);
    }
    Ok(ConfigReloadParams {
        config: next_spec.config,
        group_configs: next_spec.group_configs,
    })
}

fn apply_exec_config(mut inner: CoreExecPlugins, config: &ExecPluginsConfig) -> CoreExecPlugins {
    inner = inner
        .with_agent_id(config.agent_id.clone())
        .with_extra_env(config.extra_env.clone())
        .with_skip_spawn(config.skip_spawn)
        .with_subagent(config.is_subagent)
        .with_known_event_producers(config.known_event_producers.clone());
    if config.replay_mode {
        inner = inner.with_replay_rerun(config.replay_rerun.clone());
    }
    inner
}

/// Optional synchronous host callback invoked before dispatching `config/reload`
/// to mounted plugins (executed on a blocking worker thread).
pub type ConfigReloadHook = Arc<dyn Fn(Option<&Path>) -> Result<(), String> + Send + Sync>;

/// Concrete host slot runner implementing [`ExecPlugins`] and [`RuntimeExecPlugins`].
///
/// Captures each slot's [`PluginChildHandle`] during `prepare` (before `register_onto`
/// drains the underlying prepared list) so `shutdown_slot` and `reload_slot` operate on
/// a single slot without disturbing sibling slots. Delegates subprocess/RPC supervision
/// to `impromptu_core::plugin::ExecPlugins` until `W4.1b` moves those modules into
/// `imp/src/runtime/`.
pub struct HostExecPlugins {
    mounted: Vec<MountedSlotSpec>,
    inner: CoreExecPlugins,
    config: ExecPluginsConfig,
    prepared_once: AtomicBool,
    slot_handles: Mutex<BTreeMap<String, Arc<PluginChildHandle>>>,
    slot_states: Mutex<BTreeMap<String, SlotLifecycleState>>,
    cached_schemas: Mutex<Option<Vec<(String, Value)>>>,
    cached_tables: Mutex<Option<PluginTables>>,
    cached_ui: Mutex<Option<UiDescriptorPair>>,
    cached_has_bg_sources: Mutex<Option<bool>>,
    on_config_reload: Option<ConfigReloadHook>,
}

impl HostExecPlugins {
    /// Validates every [`MountedSlotSpec`] fail-closed (including disabled entries),
    /// drops disabled slots, rejects duplicate `slot_name` or `spec.name`, and builds
    /// the host runner.
    pub fn from_mounted(
        mounted: Vec<MountedSlotSpec>,
        config: ExecPluginsConfig,
        bridge: Arc<dyn RuntimeBridge>,
    ) -> Result<Self, String> {
        config.validate()?;
        let mut active = Vec::with_capacity(mounted.len());
        let mut seen_slots = BTreeSet::new();
        let mut seen_specs = BTreeSet::new();
        for slot in mounted {
            slot.validate().map_err(|err| err.to_string())?;
            if !slot.enabled {
                continue;
            }
            if !seen_slots.insert(slot.slot_name.clone()) {
                return Err(format!("duplicate mounted slot_name '{}'", slot.slot_name));
            }
            if !seen_specs.insert(slot.spec.name.clone()) {
                return Err(format!(
                    "duplicate mounted plugin spec name '{}' (slot '{}')",
                    slot.spec.name, slot.slot_name
                ));
            }
            active.push(slot);
        }
        let specs: Vec<PluginSpec> = active.iter().map(|s| s.spec.clone()).collect();
        let slot_states = active
            .iter()
            .map(|s| (s.slot_name.clone(), SlotLifecycleState::Pending))
            .collect();
        let inner = apply_exec_config(CoreExecPlugins::new(specs, bridge), &config);
        Ok(Self {
            mounted: active,
            inner,
            config,
            prepared_once: AtomicBool::new(false),
            slot_handles: Mutex::new(BTreeMap::new()),
            slot_states: Mutex::new(slot_states),
            cached_schemas: Mutex::new(None),
            cached_tables: Mutex::new(None),
            cached_ui: Mutex::new(None),
            cached_has_bg_sources: Mutex::new(None),
            on_config_reload: None,
        })
    }

    /// Builds a runner from raw [`PluginSpec`]s stamped with an explicit server-derived
    /// [`TrustRing`] (never silently defaulting to `Ring1a`, `INV-PKG-10`).
    pub fn from_specs(
        specs: Vec<PluginSpec>,
        trust_ring: TrustRing,
        config: ExecPluginsConfig,
        bridge: Arc<dyn RuntimeBridge>,
    ) -> Result<Self, String> {
        let mounted = specs
            .into_iter()
            .map(|spec| MountedSlotSpec::from_plugin_spec(spec, trust_ring))
            .collect();
        Self::from_mounted(mounted, config, bridge)
    }

    pub fn load_from_config(
        cfg_path: Option<&Path>,
        trust_ring: TrustRing,
        mut config: ExecPluginsConfig,
        bridge: Arc<dyn RuntimeBridge>,
    ) -> Result<Self, String> {
        let loaded = CoreExecPlugins::load_from_config(cfg_path, Arc::clone(&bridge))?;
        if config.config_path.is_none() {
            config.config_path = cfg_path.map(Path::to_path_buf);
        }
        Self::from_specs(loaded.specs().to_vec(), trust_ring, config, bridge)
    }

    pub fn load_with_roots(
        cfg_path: Option<&Path>,
        roots: &[PathBuf],
        trust_ring: TrustRing,
        mut config: ExecPluginsConfig,
        bridge: Arc<dyn RuntimeBridge>,
    ) -> Result<Self, String> {
        let loaded = CoreExecPlugins::load_with_roots(cfg_path, roots, Arc::clone(&bridge))?;
        if config.config_path.is_none() {
            config.config_path = cfg_path.map(Path::to_path_buf);
        }
        Self::from_specs(loaded.specs().to_vec(), trust_ring, config, bridge)
    }

    pub fn from_store_config_with_roots(
        cfg_path: Option<&Path>,
        roots: &[PathBuf],
        trust_ring: TrustRing,
        mut config: ExecPluginsConfig,
        bridge: Arc<dyn RuntimeBridge>,
    ) -> Result<Self, String> {
        let loaded =
            CoreExecPlugins::from_store_config_with_roots(cfg_path, roots, Arc::clone(&bridge))?;
        if config.config_path.is_none() {
            config.config_path = cfg_path.map(Path::to_path_buf);
        }
        Self::from_specs(loaded.specs().to_vec(), trust_ring, config, bridge)
    }

    pub fn with_store_bridge(mut self, bridge: Arc<dyn PluginStoreBridge>) -> Self {
        self.inner = self.inner.with_store_bridge(bridge);
        self
    }

    pub fn with_ambient_specs(mut self, specs: impl IntoIterator<Item = PluginSpec>) -> Self {
        self.inner = self.inner.with_ambient_specs(specs);
        self
    }

    pub fn with_reload_handle(mut self, handle: PluginReloadHandle) -> Self {
        self.inner = self.inner.with_reload_handle(handle);
        self
    }

    pub fn with_on_config_reload(mut self, hook: ConfigReloadHook) -> Self {
        self.on_config_reload = Some(hook);
        self
    }

    pub fn reload_handle(&self) -> PluginReloadHandle {
        self.inner.reload_handle()
    }

    pub fn config(&self) -> &ExecPluginsConfig {
        &self.config
    }

    fn reload_timeout(&self) -> Duration {
        Duration::from_millis(self.config.reload_timeout_ms)
    }

    fn find_slot(&self, slot_name: &str) -> Result<&MountedSlotSpec, String> {
        self.mounted
            .iter()
            .find(|s| s.slot_name == slot_name)
            .ok_or_else(|| format!("unknown slot '{slot_name}'"))
    }

    async fn prepare_inner(&mut self) -> Result<(), String> {
        if self.prepared_once.load(Ordering::Acquire) {
            return Err("HostExecPlugins is already prepared".to_string());
        }
        if let Some(shut) = lock_or_recover(&self.slot_states)
            .iter()
            .find(|(_, st)| **st == SlotLifecycleState::Shutdown)
            .map(|(name, _)| name.clone())
        {
            return Err(format!("cannot prepare after slot '{shut}' was shut down"));
        }
        self.inner.prepare().await?;

        let mut handles = BTreeMap::new();
        for slot in &self.mounted {
            if let Some(handle) = self
                .inner
                .with_prepared(&slot.spec.name, |p| p.handle.clone())
                .flatten()
            {
                handles.insert(slot.slot_name.clone(), handle);
            }
        }
        let schemas = self.inner.plugin_config_schemas();
        let tables = self.inner.declared_tables_by_plugin();
        let ui = (self.inner.widget_descriptors(), self.inner.layout_descriptors());
        let has_bg = self.inner.has_background_sources();

        *lock_or_recover(&self.slot_handles) = handles;
        *lock_or_recover(&self.cached_schemas) = Some(schemas);
        *lock_or_recover(&self.cached_tables) = Some(tables);
        *lock_or_recover(&self.cached_ui) = Some(ui);
        *lock_or_recover(&self.cached_has_bg_sources) = Some(has_bg);
        {
            let mut states = lock_or_recover(&self.slot_states);
            for slot in &self.mounted {
                states.insert(slot.slot_name.clone(), SlotLifecycleState::Prepared);
            }
        }
        self.prepared_once.store(true, Ordering::Release);
        Ok(())
    }

    async fn reload_slot_with_inner(
        &self,
        slot_name: &str,
        params: ConfigReloadParams,
    ) -> Result<ConfigReloadResult, String> {
        let slot = self.find_slot(slot_name)?;
        let state = lock_or_recover(&self.slot_states)
            .get(slot_name)
            .copied()
            .unwrap_or(SlotLifecycleState::Pending);
        if state == SlotLifecycleState::Shutdown {
            return Err(format!("slot '{slot_name}' is shut down"));
        }
        let handle = lock_or_recover(&self.slot_handles)
            .get(slot_name)
            .cloned()
            .ok_or_else(|| format!("slot '{slot_name}' has no active executable process"))?;
        if !handle.is_alive() {
            return Err(format!("slot '{slot_name}' process is no longer alive"));
        }
        if !handle.supports_config_reload() {
            return Err(format!("slot '{slot_name}' does not support config/reload"));
        }
        check_pinned_groups(&slot.spec, &params)?;
        let timeout = self.reload_timeout();
        if state == SlotLifecycleState::Registered {
            self.inner
                .reload_handle()
                .reload_plugin(&slot.spec.name, params, timeout)
                .await
        } else {
            handle.request_config_reload(params, timeout).await
        }
    }

    async fn shutdown_slot_inner(&self, slot_name: &str) -> Result<(), String> {
        let _ = self.find_slot(slot_name)?;
        lock_or_recover(&self.slot_states)
            .insert(slot_name.to_string(), SlotLifecycleState::Shutdown);
        let handle = lock_or_recover(&self.slot_handles).get(slot_name).cloned();
        if let Some(h) = handle {
            h.shutdown().await;
            lock_or_recover(&self.slot_handles).remove(slot_name);
        }
        Ok(())
    }
}

impl Plugin for HostExecPlugins {
    fn name(&self) -> &str {
        "exec_plugins"
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.register_onto(ctx)
    }
}

impl ExecPlugins for HostExecPlugins {
    fn specs(&self) -> &[PluginSpec] {
        self.inner.specs()
    }

    fn register_onto(&self, ctx: &mut Context) -> Result<(), String> {
        <CoreExecPlugins as Plugin>::register(&self.inner, ctx)?;
        let mut states = lock_or_recover(&self.slot_states);
        for slot in &self.mounted {
            let entry = states
                .entry(slot.slot_name.clone())
                .or_insert(SlotLifecycleState::Pending);
            if *entry != SlotLifecycleState::Shutdown {
                *entry = SlotLifecycleState::Registered;
            }
        }
        Ok(())
    }

    fn reload_slot<'a>(&'a self, slot_name: &'a str) -> RefFut<'a, Result<(), String>> {
        Box::pin(async move {
            let slot = self.find_slot(slot_name)?;
            let state = lock_or_recover(&self.slot_states)
                .get(slot_name)
                .copied()
                .unwrap_or(SlotLifecycleState::Pending);
            if state == SlotLifecycleState::Shutdown {
                return Err(format!("slot '{slot_name}' is shut down"));
            }
            let spec = slot.spec.clone();
            let cfg_path = self.config.config_path.clone();
            let bootstrap = self.inner.reload_handle().bootstrap_configs();
            let params = tokio::task::spawn_blocking(move || {
                compute_reload_params_for_spec(&spec, cfg_path.as_deref(), &bootstrap)
            })
            .await
            .map_err(|err| format!("slot '{slot_name}' reload config task failed: {err}"))??;
            let res = self.reload_slot_with_inner(slot_name, params).await?;
            if !res.ok {
                return Err(format!("slot '{slot_name}' rejected config/reload (ok=false)"));
            }
            Ok(())
        })
    }

    fn shutdown_slot<'a>(&'a self, slot_name: &'a str) -> RefFut<'a, Result<(), String>> {
        Box::pin(async move { self.shutdown_slot_inner(slot_name).await })
    }
}

impl RuntimeExecPlugins for HostExecPlugins {
    fn mounted_slots(&self) -> &[MountedSlotSpec] {
        &self.mounted
    }

    fn slot_status(&self, slot_name: &str) -> Option<SlotRuntimeStatus> {
        let slot = self.find_slot(slot_name).ok()?;
        let state = lock_or_recover(&self.slot_states)
            .get(slot_name)
            .copied()
            .unwrap_or(SlotLifecycleState::Pending);
        let handle = lock_or_recover(&self.slot_handles).get(slot_name).cloned();
        let (alive, inproc, pid, supports_config_reload) = match handle {
            Some(h) if state != SlotLifecycleState::Shutdown => {
                (h.is_alive(), Some(h.is_inproc()), h.pid(), h.supports_config_reload())
            }
            _ => (false, None, None, false),
        };
        Some(SlotRuntimeStatus {
            slot_name: slot.slot_name.clone(),
            slot_kind: slot.slot_kind,
            trust_ring: slot.trust_ring,
            state,
            has_cmd: !slot.spec.cmd.is_empty(),
            alive,
            inproc,
            pid,
            supports_config_reload,
        })
    }

    fn plugin_roots(&self) -> Vec<PathBuf> {
        self.inner.plugin_roots()
    }

    fn has_persistent_children(&self) -> bool {
        if self.prepared_once.load(Ordering::Acquire) {
            let states = lock_or_recover(&self.slot_states);
            let handles = lock_or_recover(&self.slot_handles);
            return handles.iter().any(|(name, h)| {
                states.get(name) != Some(&SlotLifecycleState::Shutdown) && h.is_alive()
            });
        }
        let shut_specs: Vec<&str> = {
            let states = lock_or_recover(&self.slot_states);
            self.mounted
                .iter()
                .filter(|s| states.get(&s.slot_name) == Some(&SlotLifecycleState::Shutdown))
                .map(|s| s.spec.name.as_str())
                .collect()
        };
        self.inner.has_persistent_children_except(&shut_specs)
    }

    fn has_background_sources(&self) -> bool {
        lock_or_recover(&self.cached_has_bg_sources)
            .unwrap_or_else(|| self.inner.has_background_sources())
    }

    fn plugin_config_schemas(&self) -> Vec<(String, Value)> {
        lock_or_recover(&self.cached_schemas)
            .clone()
            .unwrap_or_else(|| self.inner.plugin_config_schemas())
    }

    fn declared_tables_by_plugin(&self) -> Vec<(String, Vec<TableDecl>)> {
        lock_or_recover(&self.cached_tables)
            .clone()
            .unwrap_or_else(|| self.inner.declared_tables_by_plugin())
    }

    fn static_ui_descriptors(
        &self,
        enforce_allow: bool,
    ) -> Result<(Vec<WidgetDescriptor>, Vec<LayoutDescriptor>), String> {
        if let Some(cached) = lock_or_recover(&self.cached_ui).clone() {
            return Ok(cached);
        }
        self.inner.static_ui_descriptors(enforce_allow)
    }

    fn prepare(&mut self) -> RefFut<'_, Result<(), String>> {
        Box::pin(async move { self.prepare_inner().await })
    }

    fn reload_slot_with<'a>(
        &'a self,
        slot_name: &'a str,
        params: ConfigReloadParams,
    ) -> RefFut<'a, Result<ConfigReloadResult, String>> {
        Box::pin(async move { self.reload_slot_with_inner(slot_name, params).await })
    }

    fn reload_from_config<'a>(
        &'a self,
        cfg_path: Option<&'a Path>,
        plugin_configs: &'a BTreeMap<String, Value>,
        group_overrides: &'a BTreeMap<String, GroupConfigEntry>,
    ) -> RefFut<'a, Result<Vec<(String, ConfigReloadResult)>, String>> {
        let effective_cfg = cfg_path.or(self.config.config_path.as_deref());
        let timeout = self.reload_timeout();
        let handle = self.inner.reload_handle();
        let hook = self.on_config_reload.clone();
        let hook_cfg = effective_cfg.map(Path::to_path_buf);
        Box::pin(async move {
            if let Some(cb) = hook {
                tokio::task::spawn_blocking(move || cb(hook_cfg.as_deref()))
                    .await
                    .map_err(|e| format!("config reload hook task failed: {e}"))??;
            }
            handle
                .reload_from_config(effective_cfg, plugin_configs, group_overrides, timeout)
                .await
        })
    }

    fn shutdown_all(&self) -> RefFut<'_, ()> {
        Box::pin(async move {
            {
                let mut states = lock_or_recover(&self.slot_states);
                for slot in &self.mounted {
                    states.insert(slot.slot_name.clone(), SlotLifecycleState::Shutdown);
                }
            }
            let handles: Vec<Arc<PluginChildHandle>> = lock_or_recover(&self.slot_handles)
                .values()
                .cloned()
                .collect();
            for h in handles {
                h.shutdown().await;
            }
            self.inner.reload_handle().shutdown_all().await;
            lock_or_recover(&self.slot_handles).clear();
        })
    }
}
