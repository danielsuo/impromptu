use super::prepare::apply_host_config_and_groups_with_overlay;
use super::ExecPlugins;
use super::super::model::PluginModel;
use super::super::rpc;
use super::super::runtime::PluginProxy;
use super::super::supervisor::{EmitInbox, PluginChildHandle};
use super::super::{
    Capability, PluginSpec, WidgetActionError, WidgetActionResult, WidgetDescriptor,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const WIDGET_ACTION_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) type LiveGroupConfigs =
    Arc<std::sync::Mutex<BTreeMap<String, rpc::GroupConfigEntry>>>;

#[derive(Clone)]
pub(crate) struct LivePluginSlot {
    pub(crate) spec: PluginSpec,
    pub(crate) handle: Arc<PluginChildHandle>,
    pub(crate) live_config: Arc<std::sync::Mutex<Value>>,
    pub(crate) live_groups: LiveGroupConfigs,
}

impl LivePluginSlot {
    async fn apply_reload(
        &self,
        params: rpc::ConfigReloadParams,
        timeout: Duration,
    ) -> Result<rpc::ConfigReloadResult, String> {
        let res = self.handle.request_config_reload(params.clone(), timeout).await?;
        *crate::lock_or_recover(&self.live_config) = params.config;
        *crate::lock_or_recover(&self.live_groups) = params.group_configs;
        Ok(res)
    }
}

/// Snapshot registry of live [`ExecPlugins`] specs attached to a [`crate::Context`], allowing
/// forked `inproc://` children to launch isolated per-child instances (e.g. `tape`) without
/// mutating the parent's [`PluginReloadHandle`] or sharing parent-scoped state.
#[derive(Clone, Default)]
pub struct InstalledPluginSpecs {
    slots: BTreeMap<String, LivePluginSlot>,
}

impl InstalledPluginSpecs {
    pub(super) fn insert_slot(&mut self, slot: LivePluginSlot) {
        self.slots.insert(slot.spec.name.clone(), slot);
    }

    /// Returns a snapshot of `plugin`'s [`PluginSpec`] reflecting its latest live config and
    /// group configs, if an active handle for `plugin` is installed on the context.
    pub fn spec_snapshot(&self, plugin: &str) -> Option<PluginSpec> {
        let slot = self.slots.get(plugin)?;
        let mut spec = slot.spec.clone();
        spec.config = crate::lock_or_recover(&slot.live_config).clone();
        spec.group_configs = crate::lock_or_recover(&slot.live_groups).clone();
        Some(spec)
    }
}

/// Trusted operator-only controller for live in-place `config/reload` on running [`ExecPlugins`]
/// children (including multi-group `[[groups]]` policy toggles with zero child restart).
#[derive(Clone, Default)]
pub struct PluginReloadHandle {
    pub(super) slots: Arc<std::sync::Mutex<Vec<LivePluginSlot>>>,
    pub(super) bootstrap_configs: Arc<std::sync::Mutex<BTreeMap<String, Value>>>,
}

impl PluginReloadHandle {
    /// Records trusted CLI/bootstrap per-plugin config overlays (for example `--timeout`,
    /// `--bashrc`, `--skills` -> `skills.skills_cli`, tape/telemetry startup flags) so subsequent
    /// [`Self::reload_from_config`] calls never lose bootstrap overrides or trigger spurious reloads.
    pub fn set_bootstrap_configs(&self, configs: BTreeMap<String, Value>) {
        *crate::lock_or_recover(&self.bootstrap_configs) = configs;
    }

    /// Returns a snapshot of the registered trusted bootstrap per-plugin config overlays.
    pub fn bootstrap_configs(&self) -> BTreeMap<String, Value> {
        crate::lock_or_recover(&self.bootstrap_configs).clone()
    }

    /// Returns the number of live plugin slots currently registered on this handle.
    pub fn live_plugin_count(&self) -> usize {
        crate::lock_or_recover(&self.slots)
            .iter()
            .filter(|s| s.handle.is_alive())
            .count()
    }

    /// Gracefully shuts down all live plugin handles registered through this [`ExecPlugins`].
    pub async fn shutdown_all(&self) {
        let handles: Vec<Arc<PluginChildHandle>> = crate::lock_or_recover(&self.slots)
            .iter()
            .map(|s| Arc::clone(&s.handle))
            .collect();
        for h in handles {
            h.shutdown().await;
        }
    }

    pub fn pid(&self, plugin: &str) -> Option<u32> {
        crate::lock_or_recover(&self.slots)
            .iter()
            .find(|s| s.spec.name == plugin && s.handle.is_alive())
            .and_then(|s| s.handle.pid())
    }

    pub fn group_configs(
        &self,
        plugin: &str,
    ) -> Option<BTreeMap<String, rpc::GroupConfigEntry>> {
        crate::lock_or_recover(&self.slots)
            .iter()
            .find(|s| s.spec.name == plugin)
            .map(|s| crate::lock_or_recover(&s.live_groups).clone())
    }

    /// Reloads a single running plugin in-place via `config/reload` after enforcing pinned-group
    /// invariants. Never reads untrusted turn state.
    pub async fn reload_plugin(
        &self,
        plugin: &str,
        params: rpc::ConfigReloadParams,
        timeout: Duration,
    ) -> Result<rpc::ConfigReloadResult, String> {
        let slot = crate::lock_or_recover(&self.slots)
            .iter()
            .find(|s| s.spec.name == plugin)
            .cloned()
            .ok_or_else(|| format!("plugin '{plugin}' is not active"))?;
        for g in &slot.spec.groups {
            if g.pinned && !params.group_enabled(&g.name, g.is_default_enabled()) {
                return Err(format!(
                    "plugin '{}' group '{}' is pinned and cannot be disabled",
                    slot.spec.name, g.name
                ));
            }
        }
        slot.apply_reload(params, timeout).await
    }

    /// Re-reads operator `config.toml` (overlaid with trusted `plugin_configs` / `group_overrides`)
    /// and delivers live `config/reload` to every running child whose `config` or `group_configs`
    /// changed without restarting the process.
    pub async fn reload_from_config(
        &self,
        cfg_path: Option<&Path>,
        plugin_configs: &BTreeMap<String, Value>,
        group_overrides: &BTreeMap<String, rpc::GroupConfigEntry>,
        timeout: Duration,
    ) -> Result<Vec<(String, rpc::ConfigReloadResult)>, String> {
        let mut effective_plugin_configs = self.bootstrap_configs();
        for (name, extra) in plugin_configs {
            match (effective_plugin_configs.get_mut(name), extra) {
                (Some(Value::Object(dst)), Value::Object(src)) => {
                    for (k, v) in src {
                        dst.insert(k.clone(), v.clone());
                    }
                }
                _ => {
                    effective_plugin_configs.insert(name.clone(), extra.clone());
                }
            }
        }
        let slots = crate::lock_or_recover(&self.slots).clone();
        let mut updates = Vec::new();
        for slot in slots {
            if !slot.handle.is_alive() || !slot.handle.supports_config_reload() {
                continue;
            }
            let mut next_spec = slot.spec.clone();
            let mut host = next_spec.host.clone();
            // When the child booted from an auto-generated bundle default (`*.default.toml`) and
            // `cfg_path` points to a distinct user `config.toml`, keep the bundle default as base
            // and overlay `cfg_path` on top so bundle defaults (and `grant_manifest = true`) stay
            // intact when the user overrides or unsets a single key.
            let overlay_cfg = match (host.config_path.as_deref(), cfg_path) {
                (Some(base), Some(p))
                    if base != p && crate::config::is_bundle_default_config_path(base, &[]) =>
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
                &effective_plugin_configs,
                group_overrides,
            );
            if let Some(err) = next_spec.group_config_error {
                return Err(err);
            }
            let changed = *crate::lock_or_recover(&slot.live_config) != next_spec.config
                || *crate::lock_or_recover(&slot.live_groups) != next_spec.group_configs;
            if changed {
                updates.push((
                    slot,
                    rpc::ConfigReloadParams {
                        config: next_spec.config,
                        group_configs: next_spec.group_configs,
                    },
                ));
            }
        }
        let mut applied = Vec::with_capacity(updates.len());
        for (slot, params) in updates {
            let res = slot.apply_reload(params, timeout).await?;
            applied.push((slot.spec.name.clone(), res));
        }
        Ok(applied)
    }
}

/// Lazy-prepared, lock-free handle for an external [`ExecPlugins`] `[[models]]` / `[[tools]]`
/// plugin subprocess.
#[derive(Clone)]
pub struct OopPluginHandle {
    spec: PluginSpec,
    extra_env: BTreeMap<String, String>,
    inner: Arc<tokio::sync::Mutex<Option<ExecPlugins>>>,
}

impl OopPluginHandle {
    pub fn new(spec: PluginSpec) -> Self {
        Self { spec, extra_env: BTreeMap::new(), inner: Arc::new(tokio::sync::Mutex::new(None)) }
    }

    pub fn with_extra_env(mut self, extra_env: BTreeMap<String, String>) -> Self {
        self.extra_env = extra_env;
        self
    }

    pub fn spec(&self) -> &PluginSpec {
        &self.spec
    }

    async fn ensure_prepared<'a>(
        &self,
        guard: &'a mut tokio::sync::MutexGuard<'_, Option<ExecPlugins>>,
    ) -> Result<&'a ExecPlugins, String> {
        if guard.is_none() {
            let mut oop = ExecPlugins::from_specs(vec![self.spec.clone()])
                .with_extra_env(self.extra_env.clone());
            oop.prepare().await?;
            **guard = Some(oop);
        }
        guard.as_ref().ok_or_else(|| format!("plugin '{}' failed to prepare", self.spec.name))
    }

    pub async fn prepare(&self) -> Result<(), String> {
        let mut guard = self.inner.lock().await;
        let _ = self.ensure_prepared(&mut guard).await?;
        Ok(())
    }

    pub async fn model_for(&self, model_ref: &str) -> Result<PluginModel, String> {
        let mut guard = self.inner.lock().await;
        let oop = self.ensure_prepared(&mut guard).await?;
        oop.model_for(model_ref).ok_or_else(|| {
            format!("plugin '{}' has no model matching '{model_ref}'", self.spec.name)
        })
    }

    pub async fn proxy(&self) -> Result<PluginProxy, String> {
        let mut guard = self.inner.lock().await;
        let oop = self.ensure_prepared(&mut guard).await?;
        oop.plugin_proxy(&self.spec.name)
            .ok_or_else(|| format!("plugin '{}' process is not running", self.spec.name))
    }

    pub async fn shutdown(&self) {
        let mut guard = self.inner.lock().await;
        if let Some(mut oop) = guard.take() {
            oop.shutdown().await;
        }
    }
}

pub(crate) fn validate_widget_action_target(
    spec: &PluginSpec,
    extra_widgets: &[WidgetDescriptor],
    widget_kind: &str,
    enforce_allow: bool,
) -> Result<(), WidgetActionError> {
    let plugin = &spec.name;
    if enforce_allow && !spec.allowed.allows(Capability::Widgets) {
        return Err(WidgetActionError::Forbidden(format!(
            "capability 'widgets' is not granted for plugin '{plugin}'"
        )));
    }
    let has_widget = spec.widgets.iter().any(|w| w.kind == widget_kind)
        || extra_widgets.iter().any(|w| w.kind == widget_kind);
    if !has_widget {
        return Err(WidgetActionError::NotFound(format!(
            "widget '{plugin}:{widget_kind}' not found"
        )));
    }
    if spec.cmd.is_empty() {
        return Err(WidgetActionError::BadRequest(format!(
            "plugin '{plugin}' has no cmd to handle widget_action"
        )));
    }
    Ok(())
}

pub(crate) async fn send_widget_action(
    handle: &PluginChildHandle,
    spec: &PluginSpec,
    inbox: &EmitInbox,
    widget_kind: &str,
    action: &str,
    payload: Value,
) -> Result<WidgetActionResult, WidgetActionError> {
    let mut res = handle
        .request_widget_action(widget_kind, action, payload, WIDGET_ACTION_TIMEOUT)
        .await?;
    let mut out_emit = inbox.drain_pending();
    for ev in res.emit.drain(..) {
        if !spec.allowed.allows(Capability::EventsEmit) {
            return Err(WidgetActionError::Forbidden("capability 'events.emit' is not granted".into()));
        }
        if !spec.emit_allow.is_empty()
            && !spec.emit_allow.iter().any(|k| {
                k == "*"
                    || k == &ev.kind
                    || (k.ends_with(".*") && ev.kind.starts_with(&k[..k.len() - 1]))
            })
        {
            return Err(WidgetActionError::Forbidden(format!(
                "emit event kind '{}' is not in emit_allow",
                ev.kind
            )));
        }
        out_emit.push(ev);
    }
    res.emit = out_emit;
    Ok(res)
}
