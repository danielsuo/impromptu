//! Turn-domain [`RuntimeBridge`] implementation, `tools/{list,call}` reverse-RPC registrar,
//! and [`ExecPlugins`] / [`OopPluginHandle`] wrappers that always attach [`TurnRuntimeBridge`].

use super::rpc::{validate_hello_methods, ToolCallParams, ToolsListParams, ToolsListResult};
use super::runtime::{
    extend_state_array, inject_bundled_skills, register_callback, register_lazy_skill_hook,
    register_tool_proxy, ContextToolBridge, PluginProxy,
};
use crate::{install_host_hooks, ContextTurnExt, TurnState};
use impromptu_core::emit::EmitRouter;
use impromptu_core::plugin::{
    Capability, HostBridges, HostRpcRegistrar, ModelDecl, PluginChildHandle, PluginReloadHandle,
    PluginSpec, PluginStoreBridge, PreparedSpec, RuntimeBridge, METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{MethodSpec, RpcError, RpcErrorCode, RpcRegistry};
use impromptu_core::{Context, Plugin};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Registers the host-side `tools/list` and `tools/call` reverse-RPC handlers gated by
/// [`Capability::ToolsInvoke`] and rejecting recursive self-invocation.
fn register_tool_bridge_ops(
    reg: &mut RpcRegistry,
    spec: &PluginSpec,
    tool_bridge: Option<Arc<ContextToolBridge>>,
) -> Result<(), String> {
    if spec.allowed.allows(Capability::ToolsInvoke) {
        if let Some(ref bridge) = tool_bridge {
            bridge.register_plugin_tools(&spec.name, spec.tools.iter().map(|t| t.name.clone()));
        }
    }
    let spec_tl = spec.clone();
    let tb_list = tool_bridge.clone();
    reg.register_rpc(METHOD_TOOLS_LIST, move |_params: ToolsListParams| {
        let spec_t = spec_tl.clone();
        let tb = tb_list.clone();
        async move {
            if !spec_t.allowed.allows(Capability::ToolsInvoke) {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!("plugin '{}' lacks capability 'tools.invoke'", spec_t.name),
                ));
            }
            let Some(bridge) = tb else {
                return Err(RpcError::new(
                    RpcErrorCode::InternalError,
                    "tools/list bridge unavailable",
                ));
            };
            let mut res: ToolsListResult = bridge.list_tools(&spec_t.name).await?;
            res.tools.retain(|d| !spec_t.tools.iter().any(|own| own.name == d.name));
            Ok(res)
        }
    })?;

    let spec_tc = spec.clone();
    let tb_call = tool_bridge;
    reg.register_rpc(METHOD_TOOLS_CALL, move |params: ToolCallParams| {
        let spec_t = spec_tc.clone();
        let tb = tb_call.clone();
        async move {
            if !spec_t.allowed.allows(Capability::ToolsInvoke) {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!("plugin '{}' lacks capability 'tools.invoke'", spec_t.name),
                ));
            }
            let tname = params.name.trim();
            if tname.is_empty() {
                return Err(RpcError::new(RpcErrorCode::InvalidParams, "missing tool 'name'"));
            }
            if spec_t.tools.iter().any(|own| own.name == tname) {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!(
                        "plugin '{}' cannot recursively invoke its own tool '{tname}'",
                        spec_t.name
                    ),
                ));
            }
            let Some(bridge) = tb else {
                return Err(RpcError::new(
                    RpcErrorCode::InternalError,
                    "tools/call bridge unavailable",
                ));
            };
            bridge.call_tool(&spec_t.name, params).await
        }
    })
}

/// Builds a [`HostRpcRegistrar`] attaching the `tools/{list,call}` reverse-RPC handlers.
pub(crate) fn turn_host_rpc_registrar(tool_bridge: Option<Arc<ContextToolBridge>>) -> HostRpcRegistrar {
    Arc::new(move |reg, spec| register_tool_bridge_ops(reg, spec, tool_bridge.clone()))
}

/// Builds [`HostBridges`] wired with the turn-domain `tools/{list,call}` registrar (returning
/// capability/availability errors when no active turn `Context` tool bridge is attached) and
/// full [`validate_hello_methods`] contract checking (including `model/complete` and `prompt`).
pub fn turn_host_bridges(
    store: Option<Arc<dyn PluginStoreBridge>>,
    emit_router: Option<Arc<EmitRouter>>,
) -> HostBridges {
    HostBridges {
        store,
        emit_router,
        extra_rpcs: Some(turn_host_rpc_registrar(None)),
        validate_hello: Some(Arc::new(validate_hello_methods)),
    }
}

/// Turn-domain [`RuntimeBridge`] connecting `impromptu_core::plugin::ExecPlugins` to
/// [`install_host_hooks`], `ContextTurnExt` trusted spawn metadata, `tools/{list,call}`,
/// tool/callback proxies, lazy skill hooks, and [`validate_hello_methods`].
#[derive(Default)]
pub struct TurnRuntimeBridge {
    tool_bridge: Arc<ContextToolBridge>,
}

impl TurnRuntimeBridge {
    pub fn new() -> Self {
        Self::default()
    }
}

impl RuntimeBridge for TurnRuntimeBridge {
    fn install_hooks(&self, ctx: &mut Context) {
        install_host_hooks(ctx);
    }

    fn is_subagent(&self, ctx: &Context) -> bool {
        ctx.trusted().contains_key("spawn_id")
    }

    fn spawn_id(&self, ctx: &Context) -> Option<String> {
        ctx.trusted().get("spawn_id").and_then(Value::as_str).map(str::to_string)
    }

    fn is_oneshot_spawn(&self, ctx: &Context) -> bool {
        ctx.trusted().get("spawn_scope").is_some_and(|v| !v.is_null())
    }

    fn persist_oop_plugins(&self, ctx: &Context) -> bool {
        ctx.trusted().get("persist_oop_plugins").and_then(Value::as_bool) == Some(true)
    }

    fn parse_turn_state(&self, value: &Value) -> Result<Value, String> {
        let parsed: TurnState =
            serde_json::from_value(value.clone()).map_err(|e| format!("invalid turn state: {e}"))?;
        serde_json::to_value(parsed).map_err(|e| format!("serialize turn state: {e}"))
    }

    fn host_rpc_registrar(&self) -> Option<HostRpcRegistrar> {
        Some(turn_host_rpc_registrar(Some(self.tool_bridge.clone())))
    }

    fn block_self_tools(&self, names: &[String]) {
        // `core` reports names without the owning plugin; keep them blocked fail-closed until
        // `register_tool_bridge_ops` or `install_prepared_plugin` attributes their owner.
        self.tool_bridge.block_tools(names.iter().cloned());
    }

    fn validate_hello_methods(&self, plugin: &str, methods: &[MethodSpec]) -> Result<(), String> {
        validate_hello_methods(plugin, methods)
    }

    fn install_prepared_plugin(&self, ctx: &mut Context, p: &mut PreparedSpec) {
        inject_bundled_skills(ctx, &p.skill_paths, &p.skills);
        register_lazy_skill_hook(ctx, p);

        let tb = if p.spec.allowed.allows(Capability::ToolsInvoke) {
            self.tool_bridge.register_plugin_tools(
                &p.spec.name,
                p.spec.tools.iter().chain(p.tools.iter()).map(|t| t.name.clone()),
            );
            Some(self.tool_bridge.clone())
        } else {
            None
        };
        let mut denied = Vec::new();
        for t in &p.tools {
            if let Err(e) = register_tool_proxy(ctx, p, t, tb.clone()) {
                denied.push(e);
            }
        }
        p.denied.extend(denied);
        for cb in p.callbacks.iter().chain(p.reloadable_callbacks.iter()) {
            register_callback(ctx, p, cb);
        }
    }

    fn extend_state_array(&self, ctx: &mut Context, key: &str, items: &[Value]) {
        let _ = extend_state_array(ctx, key, items);
    }
}

/// Turn-wired [`impromptu_core::plugin::ExecPlugins`] runner. Every constructor unconditionally
/// attaches a fresh [`TurnRuntimeBridge`].
pub struct ExecPlugins(impromptu_core::plugin::ExecPlugins);

impl Default for ExecPlugins {
    fn default() -> Self {
        Self::from_specs(Vec::new())
    }
}

impl Deref for ExecPlugins {
    type Target = impromptu_core::plugin::ExecPlugins;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for ExecPlugins {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl ExecPlugins {
    pub fn from_specs(specs: Vec<PluginSpec>) -> Self {
        Self(impromptu_core::plugin::ExecPlugins::new(specs, Arc::new(TurnRuntimeBridge::new())))
    }

    pub fn load_from_config(cfg_path: Option<&Path>) -> Result<Self, String> {
        impromptu_core::plugin::ExecPlugins::load_from_config(
            cfg_path,
            Arc::new(TurnRuntimeBridge::new()),
        )
        .map(Self)
    }

    pub fn load_with_roots(cfg_path: Option<&Path>, roots: &[PathBuf]) -> Result<Self, String> {
        impromptu_core::plugin::ExecPlugins::load_with_roots(
            cfg_path,
            roots,
            Arc::new(TurnRuntimeBridge::new()),
        )
        .map(Self)
    }

    pub fn from_store_config_with_roots(
        cfg_path: Option<&Path>,
        roots: &[PathBuf],
    ) -> Result<Self, String> {
        impromptu_core::plugin::ExecPlugins::from_store_config_with_roots(
            cfg_path,
            roots,
            Arc::new(TurnRuntimeBridge::new()),
        )
        .map(Self)
    }

    pub fn with_agent_id(self, id: impl Into<String>) -> Self {
        Self(self.0.with_agent_id(id))
    }

    pub fn with_extra_env(self, extra_env: BTreeMap<String, String>) -> Self {
        Self(self.0.with_extra_env(extra_env))
    }

    pub fn with_store_bridge(self, bridge: Arc<dyn PluginStoreBridge>) -> Self {
        Self(self.0.with_store_bridge(bridge))
    }

    pub fn with_replay_rerun(self, rerun_plugin: Option<String>) -> Self {
        Self(self.0.with_replay_rerun(rerun_plugin))
    }

    pub fn with_subagent(self, is_subagent: bool) -> Self {
        Self(self.0.with_subagent(is_subagent))
    }

    pub fn with_known_event_producers(
        self,
        producers: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self(self.0.with_known_event_producers(producers))
    }

    pub fn with_ambient_specs(self, specs: impl IntoIterator<Item = PluginSpec>) -> Self {
        Self(self.0.with_ambient_specs(specs))
    }

    pub fn with_skip_spawn(self, skip: bool) -> Self {
        Self(self.0.with_skip_spawn(skip))
    }

    pub fn with_reload_handle(self, handle: PluginReloadHandle) -> Self {
        Self(self.0.with_reload_handle(handle))
    }

    pub fn plugin_proxy(&self, plugin: &str) -> Option<PluginProxy> {
        self.0.with_prepared(plugin, PluginProxy::from_prepared).flatten()
    }

    pub fn register(self, ctx: &mut Context) {
        self.0.register(ctx);
    }
}

impl Plugin for ExecPlugins {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        <impromptu_core::plugin::ExecPlugins as Plugin>::register(&self.0, ctx)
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

    pub async fn model_handle_for(
        &self,
        model_ref: &str,
    ) -> Result<(String, ModelDecl, Arc<PluginChildHandle>), String> {
        let mut guard = self.inner.lock().await;
        let oop = self.ensure_prepared(&mut guard).await?;
        oop.model_handle_for(model_ref).ok_or_else(|| {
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
