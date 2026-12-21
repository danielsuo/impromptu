//! LLM-free plugin runtime substrate (`RuntimeBridge`, protocol version, and build-info helpers).

pub mod builder;
pub mod discovery;
pub mod exec;
pub mod inproc;
pub mod lifecycle;
pub mod manifest;
mod manifest_parse;
pub mod peer;
mod prepare;
pub mod protocol;
mod reload;
pub mod supervisor;
pub mod validate;

pub use discovery::{
    collect_disabled_group_names, discover_config_and_root_plugins,
    discover_config_and_root_plugins_tolerant, discover_config_root_and_builtin_plugins_tolerant,
    discover_stack_plugins_tolerant, find_builtin_plugin_bin, find_builtin_plugin_dir,
    find_builtin_plugin_dir_in, load_plugins_from_config, load_plugins_from_roots,
    load_spec_from_path, load_spec_from_path_with_default_grant,
    load_spec_from_path_with_overlay, load_specs_from_paths, load_specs_from_paths_tolerant,
    load_stack_provenance_from_config, load_store_plugins_from_config,
    load_store_plugins_with_disabled, parse_plugin_manifest_str, plugin_roots_from_config,
    plugin_spec_from_manifest, plugin_spec_from_manifest_toml, policy_for_plugin,
    resolve_layout_descriptor, resolve_theme_descriptor, resolve_widget_descriptor,
    stack_provenance_map, validate_and_load_plugin_path, PluginDiscoveryIssue,
    PluginDiscoveryReport,
};
pub use exec::{
    apply_host_and_config, apply_host_config_and_groups,
    apply_host_config_and_groups_with_overlay, filter_spec, is_store_backend_plugin,
    merge_dynamic_config_schema, merge_json_schema_properties, send_widget_action,
    spawn_register_and_filter, validate_widget_action_target, ExecPlugins, InstalledPluginSpecs,
    LiveGroupConfigs, PluginReloadHandle, PreparedSpec,
};

pub use builder::{PluginBuilder, PluginEmitter, PluginMetadata};
pub use inproc::{
    has_builtin_plugin, lookup_builtin_for_spec, lookup_builtin_plugin, register_builtin_plugin,
    register_builtin_plugins, registered_builtin_plugins, BuiltinEntry, BuiltinRegistry,
    InprocFactory, InprocLaunch,
};
pub use lifecycle::*;
pub use manifest::*;
pub use peer::{
    emit_event_msg, env_or_process, parse_config_cli_arg, register_plugin_lifecycle,
    serve_plugin_io, serve_stdio_plugin, InprocFuture, InprocReader, InprocWriter, PluginPeerSlot,
    INPROC_DUPLEX_BUFFER_BYTES,
};
pub use protocol::*;
pub use supervisor::{
    build_core_host_registry, build_plugin_command, dispatch_validated_emit_targets,
    is_own_state_key, is_store_graph_query_key, prepare_inproc_spec, register_core_event_emit,
    resolve_bare_plugin_exe, resolve_command_program, run_oneshot_command, validate_emit_allowed,
    validate_emit_msg, validate_state_keys_for_spec, validate_state_keys_scoped, ActiveStateGuard,
    ActiveStateSlot, DeltaCursor, EmitInbox, HelloMethodsValidator, HostBridges, HostRpcRegistrar, PluginChildHandle,
    PLUGIN_BIN_DIR_ENV,
};
pub use validate::*;

use crate::Context;
use serde_json::{json, Value};

/// Current major contract version required across `plugin.toml` manifests and `plugin/hello`.
pub const CORE_PLUGIN_RPC_VERSION: u32 = 1;

/// Validates an integer major `rpc_version` against [`CORE_PLUGIN_RPC_VERSION`].
pub fn validate_rpc_version(plugin: &str, version: u32) -> Result<(), String> {
    if version != CORE_PLUGIN_RPC_VERSION {
        return Err(format!(
            "plugin '{plugin}' declares rpc_version={version}, but host requires rpc_version={CORE_PLUGIN_RPC_VERSION}"
        ));
    }
    Ok(())
}

// ── Core plugin lifecycle / substrate RPC method names ────────────────────────────────────────

pub const METHOD_PLUGIN_HELLO: &str = "plugin/hello";
pub const METHOD_PLUGIN_SHUTDOWN: &str = "plugin/shutdown";
pub const METHOD_CONFIG_RELOAD: &str = "config/reload";
pub const METHOD_TOOLS_LIST: &str = "tools/list";
pub const METHOD_TOOLS_CALL: &str = "tools/call";
pub const METHOD_EVENT_HANDLE: &str = "event/handle";
pub const METHOD_EVENT_OBSERVE: &str = "event/observe";
pub const METHOD_EVENT_EMIT: &str = "event/emit";
pub const METHOD_STATE_GET: &str = "state/get";
pub const METHOD_AGENT_PING: &str = "agent/ping";

/// Runtime adapter seam allowing `core::plugin` to stay free of turn/model/tool domain types.
///
/// Implemented by `plugins/turn` (`bridge.rs` in `CL-2`) to translate `serde_json::Value`
/// callback/state/hook payloads into turn-domain state patches and directives.
pub trait RuntimeBridge: Send + Sync {
    /// Installs domain-level hooks (such as fork hooks and default authorizers) onto `ctx`.
    fn install_hooks(&self, _ctx: &mut Context) {}

    /// Returns `true` when `ctx` belongs to a spawned subagent rather than the root agent.
    fn is_subagent(&self, _ctx: &Context) -> bool {
        false
    }

    /// Returns the subagent spawn identifier associated with `ctx`, if any.
    fn spawn_id(&self, _ctx: &Context) -> Option<String> {
        None
    }

    /// Returns `true` when `ctx` is scoped to a one-shot subagent invocation.
    fn is_oneshot_spawn(&self, _ctx: &Context) -> bool {
        false
    }

    /// Returns `true` when out-of-process plugin children should survive `ctx` shutdown.
    fn persist_oop_plugins(&self, _ctx: &Context) -> bool {
        false
    }

    /// Normalizes or validates a serialized turn-state JSON snapshot.
    fn parse_turn_state(&self, value: &Value) -> Result<Value, String> {
        Ok(value.clone())
    }

    /// Applies a domain callback output payload onto `ctx`.
    fn apply_callback_output(&self, _ctx: &mut Context, _output: &Value) -> Result<(), String> {
        Ok(())
    }

    /// Optional extra host-side reverse-RPC registrar (e.g. `tools/list` and `tools/call`).
    fn host_rpc_registrar(&self) -> Option<HostRpcRegistrar> {
        None
    }

    /// Records tool names owned by a `tools.invoke`-capable plugin to forbid self-recursion.
    fn block_self_tools(&self, _names: &[String]) {}

    /// Validates `HelloReply.methods` against the runtime's contract catalog.
    fn validate_hello_methods(
        &self,
        plugin: &str,
        methods: &[crate::rpc::MethodSpec],
    ) -> Result<(), String> {
        validate_core_hello_methods(plugin, methods)
    }

    /// Installs a single prepared plugin's domain surfaces (tools, callbacks, skills) onto `ctx`.
    fn install_prepared_plugin(&self, _ctx: &mut Context, _prepared: &mut PreparedSpec) {}

    /// Appends serialized entries onto a domain state array key (e.g. `oop.widgets`).
    fn extend_state_array(&self, _ctx: &mut Context, _key: &str, _items: &[Value]) {}
}

/// Returns the LLM-free core lifecycle/event/tool [`crate::rpc::MethodSpec`] contract catalog.
pub fn core_contract_methods() -> Vec<crate::rpc::MethodSpec> {
    use crate::rpc::MethodSpec;
    vec![
        MethodSpec::rpc::<HelloParams, HelloReply>(METHOD_PLUGIN_HELLO),
        MethodSpec::notify::<ShutdownParams>(METHOD_PLUGIN_SHUTDOWN),
        MethodSpec::rpc::<ConfigReloadParams, ConfigReloadResult>(METHOD_CONFIG_RELOAD),
        MethodSpec::rpc::<ToolsListParams, ToolsListResult>(METHOD_TOOLS_LIST),
        MethodSpec::rpc::<ToolCallParams, ToolCallResult>(METHOD_TOOLS_CALL),
        MethodSpec::rpc::<EventParams, EventHandleResult>(METHOD_EVENT_HANDLE),
        MethodSpec::notify::<EventParams>(METHOD_EVENT_OBSERVE),
        MethodSpec::rpc::<(), PingResult>(METHOD_AGENT_PING),
        MethodSpec::rpc::<(), Vec<MethodSpec>>(crate::rpc::RPC_METHODS_METHOD),
        MethodSpec::notify::<crate::rpc::CancelParams>(crate::rpc::RPC_CANCEL_METHOD),
        MethodSpec::notify::<EmitMsg>(METHOD_EVENT_EMIT),
        MethodSpec::rpc::<StateGetParams, StateGetResult>(METHOD_STATE_GET),
    ]
}

/// Validates live `MethodSpec` entries advertised in [`HelloReply::methods`] against
/// [`core_contract_methods`].
pub fn validate_core_hello_methods(
    plugin: &str,
    methods: &[crate::rpc::MethodSpec],
) -> Result<(), String> {
    let contracts = core_contract_methods();
    crate::rpc::validate_hello_methods_against(
        plugin,
        methods,
        &contracts,
        &[METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN],
    )
}

/// Verifies that when a plugin advertises [`HelloReply::methods`], every enabled capability
/// surface has its corresponding typed RPC handler registered.
pub fn validate_hello_surface_methods(
    plugin: &str,
    exposes_tools: bool,
    exposes_blocking_or_async_cb: bool,
    exposes_observe_cb: bool,
    exposes_models: bool,
    methods: &[crate::rpc::MethodSpec],
) -> Result<(), String> {
    if methods.is_empty() {
        return Ok(());
    }
    let has = |m: &str| methods.iter().any(|s| s.method == m);
    let checks = [
        (exposes_tools && (!has(METHOD_TOOLS_LIST) || !has(METHOD_TOOLS_CALL)), "tools", "tools/list or tools/call"),
        (exposes_blocking_or_async_cb && !has(METHOD_EVENT_HANDLE), "blocking/async callbacks", "event/handle"),
        (exposes_observe_cb && !has(METHOD_EVENT_OBSERVE), "observe callbacks", "event/observe"),
        (exposes_models && !has("model/complete"), "models", "model/complete"),
    ];
    for (missing, surface, required) in checks {
        if missing {
            return Err(format!("plugin '{plugin}': exposes {surface} but HelloReply.methods lacks {required}"));
        }
    }
    Ok(())
}

/// Default domain-free [`RuntimeBridge`] for headless non-turn event runtimes.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultRuntimeBridge;

impl RuntimeBridge for DefaultRuntimeBridge {}

/// Format OSS `--build-info` JSON metadata from package, version, and optional CL/SHA stamps.
pub fn format_build_info_json(
    package: &str,
    version: &str,
    cl_raw: Option<&str>,
    sha_raw: Option<&str>,
    exe_path: Option<&str>,
) -> Value {
    let parse_cl = |raw: Option<&str>| -> Option<u64> {
        let s = raw.map(str::trim).filter(|s| !s.is_empty())?;
        let s = s.strip_prefix("cl/").or_else(|| s.strip_prefix('@')).unwrap_or(s);
        (s.len() >= 6 && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<u64>().ok())
            .flatten()
    };
    let current_cl =
        parse_cl(cl_raw).or_else(|| parse_cl(std::env::var("IMP_BUILD_CL").ok().as_deref()));
    let git_sha = sha_raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var("IMP_BUILD_SHA")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });
    json!({
        "package": package,
        "version": version,
        "current_cl": current_cl,
        "git_sha": git_sha,
        "exe_path": exe_path,
    })
}

/// If the first CLI arg is `--build-info`, print JSON metadata and return `true`.
pub fn maybe_handle_build_info_flag(package: &str, version: &str) -> bool {
    if std::env::args_os().nth(1).is_none_or(|a| a != "--build-info") {
        return false;
    }
    let exe = std::env::current_exe().ok().map(|p| p.display().to_string());
    let val = format_build_info_json(
        package,
        version,
        option_env!("IMP_BUILD_CL"),
        option_env!("IMP_BUILD_SHA"),
        exe.as_deref(),
    );
    println!("{val}");
    true
}
