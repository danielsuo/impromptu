//! External `plugin.toml` discovery, subprocess supervision, and [`ExecPlugins`].

pub use super::discovery::{
    load_plugins_from_config, load_plugins_from_roots, load_store_plugins_with_disabled,
    plugin_roots_from_config, resolve_layout_descriptor, resolve_theme_descriptor,
    resolve_widget_descriptor,
};
use super::discovery::{
    load_plugins_with_disabled, load_policies_from_config, normalize_store_scope_spec,
    parse_plugins_from_roots_with_policies,
};
use super::lifecycle as rpc;
pub(crate) use super::prepare::merge_config_overlay;
pub use super::prepare::{
    apply_host_and_config, apply_host_config_and_groups,
    apply_host_config_and_groups_with_overlay, filter_spec, is_store_backend_plugin,
    merge_dynamic_config_schema, merge_json_schema_properties, spawn_register_and_filter,
};
use super::prepare::{prepare_single_spec, validate_exec_specs};
use super::protocol;
use super::reload::LivePluginSlot;
pub use super::reload::{
    send_widget_action, validate_widget_action_target, InstalledPluginSpecs, LiveGroupConfigs,
    PluginReloadHandle,
};
use super::supervisor::{EmitInbox, HostBridges, PluginChildHandle};
use super::{
    resolve_command_descriptor, resolve_object_descriptor, CallbackDecl, CallbackMode, Capability,
    CommandDescriptor, LayoutDescriptor, ModelDecl, ObjectDescriptor, PluginSpec,
    PluginStoreBridge, RuntimeBridge, SkillDecl, TableDecl, ToolDecl, WidgetActionError,
    WidgetActionResult, WidgetDescriptor,
};
use crate::{Context, Func, Output};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;

const OOP_WIDGETS_KEY: &str = "oop.widgets";
const OOP_LAYOUTS_KEY: &str = "oop.layouts";
const OOP_PLUGINS_KEY: &str = "oop.plugins";

pub(super) fn matches_rerun_target(rerun: Option<&str>, plugin_name: &str) -> bool {
    let Some(target) = rerun.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let prefixed = format!("oop.{plugin_name}");
    target == plugin_name || target == prefixed || target.starts_with(&format!("{prefixed}."))
}

/// Capability-filtered, optionally spawned plugin entry ready to install onto a [`Context`].
pub struct PreparedSpec {
    pub spec: PluginSpec,
    pub handle: Option<Arc<PluginChildHandle>>,
    pub inbox: EmitInbox,
    pub live_groups: LiveGroupConfigs,
    pub tools: Vec<ToolDecl>,
    pub callbacks: Vec<CallbackDecl>,
    pub reloadable_callbacks: Vec<CallbackDecl>,
    pub skill_paths: Vec<PathBuf>,
    pub skills: Vec<SkillDecl>,
    pub widgets: Vec<WidgetDescriptor>,
    pub commands: Vec<CommandDescriptor>,
    pub objects: Vec<ObjectDescriptor>,
    pub layouts: Vec<LayoutDescriptor>,
    pub tables: Vec<TableDecl>,
    pub models: Vec<ModelDecl>,
    pub denied: Vec<String>,
}

pub struct ExecPlugins {
    specs: Vec<PluginSpec>,
    prepared: std::sync::Mutex<Vec<PreparedSpec>>,
    reload_handle: PluginReloadHandle,
    agent_id: String,
    extra_env: BTreeMap<String, String>,
    store_bridge: Option<Arc<dyn PluginStoreBridge>>,
    bridge: Arc<dyn RuntimeBridge>,
    replay_mode: bool,
    replay_rerun: Option<String>,
    skip_spawn: bool,
    is_subagent: bool,
    known_event_producers: Vec<String>,
    ambient_specs: Vec<PluginSpec>,
    installed: std::sync::atomic::AtomicBool,
}

fn merge_extra_env(spec: &mut PluginSpec, extra_env: &BTreeMap<String, String>) {
    for (k, v) in extra_env {
        spec.env.insert(k.clone(), v.clone());
    }
}

impl ExecPlugins {
    /// Constructs an [`ExecPlugins`] runner bound to an explicit [`RuntimeBridge`] so callers
    /// cannot silently fall back to a no-op domain adapter.
    pub fn new(specs: Vec<PluginSpec>, bridge: Arc<dyn RuntimeBridge>) -> Self {
        Self {
            specs,
            prepared: std::sync::Mutex::new(Vec::new()),
            reload_handle: PluginReloadHandle::default(),
            agent_id: "agent".into(),
            extra_env: BTreeMap::new(),
            store_bridge: None,
            bridge,
            replay_mode: false,
            replay_rerun: None,
            skip_spawn: false,
            is_subagent: false,
            known_event_producers: Vec::new(),
            ambient_specs: Vec::new(),
            installed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn specs(&self) -> &[PluginSpec] {
        &self.specs
    }

    pub fn plugin_roots(&self) -> Vec<PathBuf> {
        self.specs.iter().map(|s| s.root_dir.clone()).collect()
    }

    pub fn load_from_config(
        cfg_path: Option<&Path>,
        bridge: Arc<dyn RuntimeBridge>,
    ) -> Result<Self, String> {
        Ok(Self::new(load_plugins_from_config(cfg_path)?, bridge))
    }

    fn load_scoped_with_roots(
        cfg_path: Option<&Path>,
        roots: &[PathBuf],
        store_scope: bool,
        bridge: Arc<dyn RuntimeBridge>,
    ) -> Result<Self, String> {
        let resolved = crate::config::resolve_config_path(cfg_path);
        let (mut specs, _) = if store_scope {
            load_store_plugins_with_disabled(resolved.as_deref())?
        } else {
            match cfg_path {
                Some(p) => load_plugins_with_disabled(Some(p))?,
                None => (Vec::new(), BTreeSet::new()),
            }
        };
        let policies = load_policies_from_config(resolved.as_deref())?;
        let root_val = resolved
            .as_deref()
            .filter(|p| p.exists())
            .map(crate::config::load_config_json)
            .transpose()?;
        let root_obj = root_val.as_ref().and_then(serde_json::Value::as_object);
        let mut seen_names: BTreeSet<String> = specs.iter().map(|s| s.name.clone()).collect();
        let mut seen_roots: BTreeSet<PathBuf> =
            specs.iter().filter_map(|s| std::fs::canonicalize(&s.root_dir).ok()).collect();
        for mut spec in parse_plugins_from_roots_with_policies(roots, &policies)? {
            if store_scope {
                if !spec.is_store_oop_eligible() || is_store_backend_plugin(&spec.name) {
                    continue;
                }
                normalize_store_scope_spec(&mut spec);
            } else if !spec.is_agent_oop_eligible() {
                continue;
            }
            let canon =
                std::fs::canonicalize(&spec.root_dir).unwrap_or_else(|_| spec.root_dir.clone());
            if !super::manifest::is_spec_enabled_in_config(&spec, root_obj, None, None)
                || seen_roots.contains(&canon)
            {
                continue;
            }
            if seen_names.contains(&spec.name) {
                // Prefer an on-disk `roots` manifest (which carries `root_dir` for skills/assets
                // or a custom `cmd`) over a `BuiltinRegistry`-synthesized empty-`root_dir` fallback.
                if let Some(slot) = specs
                    .iter_mut()
                    .find(|s| s.name == spec.name && s.root_dir.as_os_str().is_empty())
                {
                    let host = slot.host.clone();
                    apply_host_and_config(
                        std::slice::from_mut(&mut spec),
                        &host,
                        &std::collections::BTreeMap::new(),
                    );
                    if let Some(err) = spec.group_config_error.clone() {
                        return Err(err);
                    }
                    seen_roots.insert(canon);
                    *slot = spec;
                }
                continue;
            }
            seen_names.insert(spec.name.clone());
            seen_roots.insert(canon);
            specs.push(spec);
        }
        Ok(Self::new(specs, bridge))
    }

    pub fn load_with_roots(
        cfg_path: Option<&Path>,
        roots: &[PathBuf],
        bridge: Arc<dyn RuntimeBridge>,
    ) -> Result<Self, String> {
        Self::load_scoped_with_roots(cfg_path, roots, false, bridge)
    }

    pub fn from_store_config_with_roots(
        cfg_path: Option<&Path>,
        roots: &[PathBuf],
        bridge: Arc<dyn RuntimeBridge>,
    ) -> Result<Self, String> {
        Self::load_scoped_with_roots(cfg_path, roots, true, bridge)
    }

    fn host_bridges(&self) -> HostBridges {
        let bridge = self.bridge.clone();
        HostBridges {
            store: self.store_bridge.clone(),
            emit_router: None,
            extra_rpcs: self.bridge.host_rpc_registrar(),
            validate_hello: Some(Arc::new(move |plugin, methods| {
                bridge.validate_hello_methods(plugin, methods)
            })),
        }
    }

    pub fn static_ui_descriptors(
        &self,
        enforce_allow: bool,
    ) -> Result<(Vec<WidgetDescriptor>, Vec<LayoutDescriptor>), String> {
        if !crate::lock_or_recover(&self.prepared).is_empty() {
            return Ok((self.widget_descriptors(), self.layout_descriptors()));
        }
        let (mut widgets, mut layouts) = (Vec::new(), Vec::new());
        for s in &self.specs {
            if !enforce_allow || s.allowed.allows(Capability::Widgets) {
                for w in &s.widgets {
                    widgets.push(resolve_widget_descriptor(&s.name, &s.root_dir, w)?);
                }
            }
            if !enforce_allow || s.allowed.allows(Capability::Layouts) {
                for l in &s.layouts {
                    layouts.push(resolve_layout_descriptor(&s.name, &s.root_dir, l)?);
                }
            }
        }
        Ok((widgets, layouts))
    }

    pub fn static_theme_descriptors(
        &self,
        enforce_allow: bool,
    ) -> Result<Vec<protocol::ThemeDescriptor>, String> {
        let mut themes = Vec::new();
        for s in &self.specs {
            if !enforce_allow || s.allowed.allows(Capability::Themes) {
                for t in &s.themes {
                    themes.push(resolve_theme_descriptor(&s.name, &s.root_dir, t)?);
                }
            }
        }
        Ok(themes)
    }

    pub fn with_agent_id(mut self, id: impl Into<String>) -> Self {
        self.agent_id = id.into();
        self
    }

    pub fn apply_host_context(&mut self, host: &rpc::HostContext) {
        apply_host_and_config(&mut self.specs, host, &BTreeMap::new());
    }

    pub fn with_extra_env(mut self, extra_env: BTreeMap<String, String>) -> Self {
        self.extra_env = extra_env;
        self
    }

    pub fn with_store_bridge(mut self, bridge: Arc<dyn PluginStoreBridge>) -> Self {
        self.store_bridge = Some(bridge);
        self
    }

    pub fn with_replay_rerun(mut self, rerun_plugin: Option<String>) -> Self {
        self.replay_mode = true;
        self.replay_rerun = rerun_plugin;
        self
    }

    pub fn with_subagent(mut self, is_subagent: bool) -> Self {
        self.is_subagent = is_subagent;
        self
    }

    pub fn with_known_event_producers(
        mut self,
        producers: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.known_event_producers.extend(producers.into_iter().map(Into::into));
        self
    }

    /// Registers in-process `PluginSpec` contracts already present on the host
    /// `Context` (for example in-process `turn` or `store`) so OOP contract validation
    /// resolves their `requires`, event producers, and state keys without spawning them.
    pub fn with_ambient_specs(mut self, specs: impl IntoIterator<Item = PluginSpec>) -> Self {
        self.ambient_specs.extend(specs);
        self
    }

    pub fn with_skip_spawn(mut self, skip: bool) -> Self {
        self.skip_spawn = skip;
        self
    }

    pub fn has_persistent_children(&self) -> bool {
        self.has_persistent_children_except(&[])
    }

    pub fn has_persistent_children_except(&self, skip: &[&str]) -> bool {
        if !crate::lock_or_recover(&self.prepared).is_empty() {
            return crate::lock_or_recover(&self.prepared)
                .iter()
                .any(|p| p.handle.is_some() && !skip.iter().any(|s| *s == p.spec.name));
        }
        self.specs.iter().any(|s| {
            !s.cmd.is_empty()
                && s.has_any_enabled_group()
                && !skip.iter().any(|sk| *sk == s.name)
                && !self.skip_spawn
                && (!self.is_subagent || s.allow_in_subagent)
                && (!self.replay_mode
                    || matches_rerun_target(self.replay_rerun.as_deref(), &s.name))
        })
    }

    /// Returns true if any active plugin reports a background source via
    /// `HelloReply.has_background_source`.
    pub fn has_background_sources(&self) -> bool {
        if !crate::lock_or_recover(&self.prepared).is_empty() {
            return crate::lock_or_recover(&self.prepared).iter().any(|p| {
                (!self.is_subagent || p.spec.allow_in_subagent) && p.spec.has_background_source
            });
        }
        self.specs.iter().any(|s| {
            (!self.is_subagent || s.allow_in_subagent) && s.has_background_source
        })
    }

    /// Returns plugin-contributed Settings config schemas received during `plugin/hello`.
    pub fn plugin_config_schemas(&self) -> Vec<(String, serde_json::Value)> {
        crate::lock_or_recover(&self.prepared)
            .iter()
            .filter_map(|p| p.spec.config_schema.clone().map(|s| (p.spec.name.clone(), s)))
            .collect()
    }

    pub fn declared_tables_by_plugin(&self) -> Vec<(String, Vec<TableDecl>)> {
        if !crate::lock_or_recover(&self.prepared).is_empty() {
            return crate::lock_or_recover(&self.prepared)
                .iter()
                .filter(|p| !p.tables.is_empty())
                .map(|p| (p.spec.name.clone(), p.tables.clone()))
                .collect();
        }
        self.specs
            .iter()
            .filter(|s| {
                (!self.is_subagent || s.allow_in_subagent)
                    && s.allowed.allows(Capability::Tables)
                    && !s.tables.is_empty()
            })
            .map(|s| (s.name.clone(), s.tables.clone()))
            .collect()
    }

    pub fn widget_descriptors(&self) -> Vec<WidgetDescriptor> {
        crate::lock_or_recover(&self.prepared).iter().flat_map(|p| p.widgets.iter().cloned()).collect()
    }

    pub fn command_descriptors(&self) -> Vec<CommandDescriptor> {
        crate::lock_or_recover(&self.prepared).iter().flat_map(|p| p.commands.iter().cloned()).collect()
    }

    pub fn static_command_descriptors(
        &self,
        enforce_allow: bool,
    ) -> Result<Vec<CommandDescriptor>, String> {
        if !crate::lock_or_recover(&self.prepared).is_empty() {
            return Ok(self.command_descriptors());
        }
        let mut out = Vec::new();
        for s in &self.specs {
            if !enforce_allow || s.allows_omnibox() {
                for c in &s.commands {
                    out.push(resolve_command_descriptor(&s.name, c)?);
                }
            }
        }
        Ok(out)
    }

    pub fn object_descriptors(&self) -> Vec<ObjectDescriptor> {
        crate::lock_or_recover(&self.prepared).iter().flat_map(|p| p.objects.iter().cloned()).collect()
    }

    pub fn static_object_descriptors(
        &self,
        enforce_allow: bool,
    ) -> Result<Vec<ObjectDescriptor>, String> {
        if !crate::lock_or_recover(&self.prepared).is_empty() {
            return Ok(self.object_descriptors());
        }
        let mut out = Vec::new();
        for s in &self.specs {
            if !enforce_allow || s.allows_omnibox() {
                for o in &s.objects {
                    out.push(resolve_object_descriptor(&s.name, o)?);
                }
            }
        }
        Ok(out)
    }

    pub fn layout_descriptors(&self) -> Vec<LayoutDescriptor> {
        crate::lock_or_recover(&self.prepared).iter().flat_map(|p| p.layouts.iter().cloned()).collect()
    }

    pub fn model_decls(&self) -> Vec<(String, ModelDecl)> {
        crate::lock_or_recover(&self.prepared)
            .iter()
            .flat_map(|p| p.models.iter().cloned().map(|m| (p.spec.name.clone(), m)))
            .collect()
    }

    pub fn model_handles(
        &self,
    ) -> Vec<(String, ModelDecl, Arc<PluginChildHandle>)> {
        let mut out = Vec::new();
        for p in &*crate::lock_or_recover(&self.prepared) {
            let Some(handle) = p.handle.as_ref() else { continue };
            for decl in &p.models {
                out.push((p.spec.name.clone(), decl.clone(), handle.clone()));
            }
        }
        out
    }

    pub fn model_handle_for(
        &self,
        model_ref: &str,
    ) -> Option<(String, ModelDecl, Arc<PluginChildHandle>)>
    {
        let trimmed = model_ref.trim();
        if trimmed.is_empty() {
            return None;
        }
        let find_by = |pred: &dyn Fn(&ModelDecl) -> bool| {
            for p in &*crate::lock_or_recover(&self.prepared) {
                let Some(handle) = p.handle.as_ref() else { continue };
                if let Some(decl) = p.models.iter().find(|d| pred(d)) {
                    return Some((p.spec.name.clone(), decl.clone(), handle.clone()));
                }
            }
            None
        };
        let scheme = match (trimmed.find('/'), trimmed.find(':')) {
            (Some(s), Some(c)) if c < s => Some(&trimmed[..c]),
            (Some(s), _) => Some(&trimmed[..s]),
            (None, Some(c)) => Some(&trimmed[..c]),
            (None, None) => None,
        };
        find_by(&|d| d.models.iter().any(|m| m == trimmed) || d.name == trimmed)
            .or_else(|| find_by(&|d| scheme.is_some_and(|sc| d.schemes.iter().any(|ds| ds == sc))))
    }

    pub(super) fn validated_enabled_specs(&self, is_subagent: bool) -> Result<Vec<PluginSpec>, String> {
        let enabled: Vec<PluginSpec> = self
            .specs
            .iter()
            .filter(|s| !is_subagent || s.allow_in_subagent)
            .cloned()
            .collect();
        let mut contract_specs = enabled.clone();
        for amb in &self.ambient_specs {
            if !contract_specs.iter().any(|s| s.name == amb.name) {
                contract_specs.push(amb.clone());
            }
        }
        validate_exec_specs(&contract_specs, false)?;
        Ok(enabled)
    }

    pub async fn prepare(&mut self) -> Result<(), String> {
        if self.installed.load(std::sync::atomic::Ordering::Acquire) {
            return Err("ExecPlugins already registered on a Context".into());
        }
        crate::lock_or_recover(&self.prepared).clear();
        let enabled_specs = self.validated_enabled_specs(self.is_subagent)?;
        let bridges = self.host_bridges();
        let mut join_set = tokio::task::JoinSet::new();
        for (idx, mut spec) in enabled_specs.into_iter().enumerate() {
            if spec.allowed.allows(Capability::ToolsInvoke) {
                let own: Vec<String> = spec.tools.iter().map(|t| t.name.clone()).collect();
                self.bridge.block_self_tools(&own);
            }
            merge_extra_env(&mut spec, &self.extra_env);
            let agent_id = self.agent_id.clone();
            let bridges = bridges.clone();
            let skip_spawn = self.skip_spawn;
            let replay_mode = self.replay_mode;
            let replay_rerun = self.replay_rerun.clone();
            join_set.spawn(async move {
                let res = prepare_single_spec(
                    spec,
                    &agent_id,
                    bridges,
                    skip_spawn,
                    replay_mode,
                    replay_rerun.as_deref(),
                )
                .await;
                (idx, res)
            });
        }
        let mut results: Vec<(usize, PreparedSpec)> = Vec::new();
        let mut first_err: Option<String> = None;
        while let Some(joined) = join_set.join_next().await {
            match joined {
                Ok((idx, Ok(prep))) => results.push((idx, prep)),
                Ok((_, Err(e))) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(format!("plugin prepare task failed: {e}"));
                    }
                }
            }
        }
        if let Some(err) = first_err {
            for (_, prep) in results {
                if let Some(h) = prep.handle {
                    h.shutdown().await;
                }
            }
            return Err(err);
        }
        results.sort_by_key(|(idx, _)| *idx);
        {
            let mut prepared = crate::lock_or_recover(&self.prepared);
            for (_, prep) in results {
                if prep.spec.allowed.allows(Capability::ToolsInvoke) {
                    let own: Vec<String> = prep.tools.iter().map(|t| t.name.clone()).collect();
                    self.bridge.block_self_tools(&own);
                }
                prepared.push(prep);
            }
        }
        let post_specs: Vec<PluginSpec> =
            crate::lock_or_recover(&self.prepared).iter().map(|p| p.spec.clone()).collect();
        if let Err(err) = validate_exec_specs(&post_specs, true) {
            self.shutdown().await;
            return Err(err);
        }
        Ok(())
    }

    pub async fn dispatch_widget_action(
        &mut self,
        plugin: &str,
        widget_kind: &str,
        action: &str,
        payload: Value,
    ) -> Result<WidgetActionResult, WidgetActionError> {
        let spec = self
            .specs
            .iter()
            .find(|s| s.name == plugin && (!self.is_subagent || s.allow_in_subagent))
            .cloned()
            .ok_or_else(|| WidgetActionError::NotFound(format!("plugin '{plugin}' not found")))?;
        let (prep_idx, extra_widgets, need_spawn) = {
            let prepared = crate::lock_or_recover(&self.prepared);
            let idx = prepared.iter().position(|p| p.spec.name == plugin);
            let extra = idx.map_or(Vec::new(), |i| prepared[i].widgets.clone());
            let spawn = idx.is_none_or(|i| !prepared[i].handle.as_ref().is_some_and(|h| h.is_alive()));
            (idx, extra, spawn)
        };
        validate_widget_action_target(&spec, &extra_widgets, widget_kind, true)?;
        if need_spawn {
            let mut spawn_spec = spec.clone();
            merge_extra_env(&mut spawn_spec, &self.extra_env);
            let bridges = self.host_bridges();
            let prep = prepare_single_spec(
                spawn_spec,
                &self.agent_id,
                bridges,
                false,
                false,
                None,
            )
            .await
            .map_err(WidgetActionError::Upstream)?;
            let mut prepared = crate::lock_or_recover(&self.prepared);
            match prep_idx {
                Some(i) => prepared[i] = prep,
                None => prepared.push(prep),
            }
        }
        let (handle, inbox) = {
            let prepared = crate::lock_or_recover(&self.prepared);
            let p = prepared.iter().find(|p| p.spec.name == plugin).ok_or_else(|| {
                WidgetActionError::Upstream(format!("plugin '{plugin}' failed to prepare"))
            })?;
            let handle = p.handle.clone().ok_or_else(|| {
                WidgetActionError::Upstream(format!("plugin '{plugin}' process is not running"))
            })?;
            (handle, p.inbox.clone())
        };
        send_widget_action(&handle, &spec, &inbox, widget_kind, action, payload).await
    }

    /// Invokes `f` on the prepared entry for `plugin`, if currently prepared.
    pub fn with_prepared<R>(&self, plugin: &str, f: impl FnOnce(&PreparedSpec) -> R) -> Option<R> {
        crate::lock_or_recover(&self.prepared)
            .iter()
            .find(|p| p.spec.name == plugin)
            .map(f)
    }

    /// Returns the OS child PID of a prepared plugin, or `None` if it is running in-process or
    /// has no active RPC handle.
    pub fn plugin_pid(&self, plugin: &str) -> Option<u32> {
        crate::lock_or_recover(&self.prepared)
            .iter()
            .find(|p| p.spec.name == plugin)
            .and_then(|p| p.handle.as_ref())
            .and_then(|h| h.pid())
    }

    /// Returns `Some(true)` when a prepared plugin is served in-process, `Some(false)` when it is
    /// backed by an external child process, or `None` if no active handle exists for `plugin`.
    pub fn is_plugin_inproc(&self, plugin: &str) -> Option<bool> {
        crate::lock_or_recover(&self.prepared)
            .iter()
            .find(|p| p.spec.name == plugin)
            .and_then(|p| p.handle.as_ref())
            .map(|h| h.is_inproc())
    }

    /// Returns a cloneable trusted operator-only handle for live `config/reload` without
    /// restarting persistent multi-group plugin children (remains attached after `register`).
    pub fn reload_handle(&self) -> PluginReloadHandle {
        self.reload_handle.clone()
    }

    /// Binds a pre-registered [`PluginReloadHandle`] so consumers wired earlier in host bootstrap
    /// (such as the embedded UI server) share the live slot table once [`Self::prepare`] and
    /// `Context::install` complete.
    pub fn with_reload_handle(mut self, handle: PluginReloadHandle) -> Self {
        self.reload_handle = handle;
        self
    }

    pub async fn shutdown(&mut self) {
        let taken = std::mem::take(&mut *crate::lock_or_recover(&self.prepared));
        for p in taken {
            if let Some(h) = p.handle {
                h.shutdown().await;
            }
        }
    }
}

impl crate::Plugin for ExecPlugins {
    fn name(&self) -> &str {
        "exec_plugins"
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if self.installed.swap(true, Ordering::AcqRel) {
            return Err("ExecPlugins already registered on a Context".into());
        }
        self.register_inner(ctx)
    }
}

fn install_oop_reap_hook(
    ctx: &mut Context,
    bridge: Arc<dyn RuntimeBridge>,
    active_handles: Vec<Arc<PluginChildHandle>>,
) {
    if active_handles.is_empty() {
        return;
    }
    let owner_spawn_id = bridge.spawn_id(ctx);
    let handles = Arc::new(active_handles);
    ctx.func(
        Func::on("oop.reap", ["app.shutdown"], move |inp, _| {
            let handles = handles.clone();
            let owner_spawn_id = owner_spawn_id.clone();
            let bridge = bridge.clone();
            async move {
                if inp.ctx().is_some_and(|c| {
                    let foreign_spawn = match owner_spawn_id.as_deref() {
                        None => bridge.is_subagent(c),
                        Some(owner) => bridge.spawn_id(c).as_deref() != Some(owner),
                    };
                    foreign_spawn || bridge.persist_oop_plugins(c) || bridge.is_oneshot_spawn(c)
                }) {
                    return Ok(Output::default());
                }
                for h in handles.iter() {
                    h.shutdown().await;
                }
                Ok(Output::default())
            }
        })
        .with_priority(i32::MAX),
    );
}

impl ExecPlugins {
    pub fn register(self, ctx: &mut Context) {
        if self.installed.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Err(e) = self.register_inner(ctx) {
            ctx.on("oop.config_error", ["turn.start"], move |_, _| {
                let e = e.clone();
                async move { Err(e) }
            });
        }
    }

    fn take_or_filter_specs(&self, is_subagent: bool) -> Result<Vec<PreparedSpec>, String> {
        let taken = std::mem::take(&mut *crate::lock_or_recover(&self.prepared));
        if !taken.is_empty() {
            return Ok(taken);
        }
        self.validated_enabled_specs(is_subagent)?
            .into_iter()
            .map(|mut s| {
                merge_extra_env(&mut s, &self.extra_env);
                filter_spec(s, None, EmitInbox::default(), self.store_bridge.as_deref(), true)
            })
            .collect()
    }

    fn register_inner(&self, ctx: &mut Context) -> Result<(), String> {
        let is_subagent = self.is_subagent || self.bridge.is_subagent(ctx);
        let prepared = self.take_or_filter_specs(is_subagent)?;

        self.bridge.install_hooks(ctx);
        let (mut active_handles, mut all_widgets, mut all_layouts, mut plugin_summaries) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());

        for mut p in prepared {
            if is_subagent && !p.spec.allow_in_subagent {
                continue;
            }
            self.bridge.install_prepared_plugin(ctx, &mut p);
            let allow_sub = p.spec.allow_in_subagent;
            let has_child = p.handle.is_some();
            let keep_source_open = has_child
                && p.spec.allowed.allows(Capability::EventsEmit)
                && (p.spec.emit_allow.is_empty()
                    || p.spec.emit_allow.iter().any(|k| k != "io.stdout"));
            if let Some(h) = p.handle.clone() {
                crate::lock_or_recover(&self.reload_handle.slots).push(LivePluginSlot {
                    spec: p.spec.clone(),
                    handle: h.clone(),
                    live_config: Arc::new(std::sync::Mutex::new(p.spec.config.clone())),
                    live_groups: p.live_groups.clone(),
                });
                active_handles.push(h);
            }
            if has_child || p.callbacks.iter().any(|c| c.mode == CallbackMode::Async) {
                p.inbox.set_router(ctx.emit_router().clone());
                let inbox = p.inbox.clone();
                let bridge = self.bridge.clone();
                ctx.source_with_ctx(move |ac, sink, stop| {
                    let inbox = inbox.clone();
                    let router = ac.emit_router().clone();
                    let ok = allow_sub || !bridge.is_subagent(ac);
                    let oneshot_spawn = bridge.is_oneshot_spawn(ac);
                    async move {
                        if !ok {
                            return;
                        }
                        inbox.attach_with_router(sink, router);
                        if keep_source_open && !oneshot_spawn {
                            stop.cancelled().await;
                        }
                    }
                });
            }
            plugin_summaries.push(json!({
                "name": p.spec.name,
                "version": p.spec.version,
                "granted": p.spec.allowed.as_strings(),
                "denied": p.denied,
                "tools": p.tools.iter().map(|t| &t.name).collect::<Vec<_>>(),
                "callbacks": p.callbacks.len(),
                "skills": p.skills.len() + p.skill_paths.len(),
                "widgets": p.widgets.len(),
                "layouts": p.layouts.len(),
                "tables": p.tables.iter().map(|t| &t.name).collect::<Vec<_>>(),
                "models": p.models.iter().map(|m| &m.name).collect::<Vec<_>>(),
                "child_active": has_child,
            }));
            for w in p.widgets {
                if let Ok(v) = serde_json::to_value(w) {
                    all_widgets.push(v);
                }
            }
            for l in p.layouts {
                if let Ok(v) = serde_json::to_value(l) {
                    all_layouts.push(v);
                }
            }
        }

        if !active_handles.is_empty() {
            let mut installed = ctx
                .extensions
                .get::<InstalledPluginSpecs>()
                .map(|s| (*s).clone())
                .unwrap_or_default();
            for slot in crate::lock_or_recover(&self.reload_handle.slots).iter() {
                installed.insert_slot(slot.clone());
            }
            ctx.extensions.insert(installed);
        }
        self.bridge.extend_state_array(ctx, OOP_WIDGETS_KEY, &all_widgets);
        self.bridge.extend_state_array(ctx, OOP_LAYOUTS_KEY, &all_layouts);
        self.bridge.extend_state_array(ctx, OOP_PLUGINS_KEY, &plugin_summaries);
        install_oop_reap_hook(ctx, self.bridge.clone(), active_handles);
        Ok(())
    }
}
