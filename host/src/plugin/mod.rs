//! External `plugin.toml` manifest, discovery, capability, wire protocol, supervision, and host runtime.

pub mod builder;
pub mod catalog_rpc;
pub mod contracts;
pub mod discovery;
pub mod exec;
pub mod host;
pub mod inproc;
pub mod manifest;
pub mod model;
pub mod protocol;
pub mod rpc;
pub mod runtime;
pub mod supervisor;

pub use crate::DoorClass;
pub use builder::{tool_decl_from_func, PluginBuilder, PluginEmitter, PluginMetadata};
pub use catalog_rpc::*;
pub use contracts::{
    detect_undeclared_emits_in_callback, detect_undeclared_emits_in_callback_scoped,
    event_pattern_matches, ContextContractExt, DisabledPluginGroups, EntityScope, FuncContract,
    FuncContractExt, PluginContractMeta, KERNEL_EVENT_TOPICS, TRACE_CONTRACT_UNDECLARED_EMIT,
};
pub use discovery::{
    collect_disabled_group_names, discover_config_and_root_plugins,
    discover_config_and_root_plugins_tolerant, discover_config_root_and_builtin_plugins_tolerant,
    find_builtin_plugin_bin, find_builtin_plugin_dir, find_builtin_plugin_dir_in,
    load_plugins_from_config, load_plugins_from_roots, load_store_plugins_from_config,
    load_store_plugins_with_disabled, load_spec_from_path,
    load_spec_from_path_with_default_grant, load_specs_from_paths,
    load_specs_from_paths_tolerant, parse_plugin_manifest_str, plugin_roots_from_config,
    plugin_spec_from_manifest, plugin_spec_from_manifest_toml, policy_for_plugin,
    resolve_layout_descriptor, resolve_theme_descriptor, resolve_widget_descriptor,
    validate_and_load_plugin_path, PluginDiscoveryIssue, PluginDiscoveryReport,
};
pub use exec::{
    apply_host_and_config, apply_host_config_and_groups,
    apply_host_config_and_groups_with_overlay, is_store_backend_plugin,
    merge_dynamic_config_schema, ExecPlugins, InstalledPluginSpecs, OopPluginHandle,
    PluginReloadHandle,
};
pub use host::{
    compute_spawn_hash, compute_spec_hash, DesiredPluginEntry, DesiredPluginSource, EmitSink,
    PluginHost, PluginHostConfig, PluginRunState, PluginRuntimeStatus,
};
pub use inproc::{
    env_or_process, has_builtin_plugin, lookup_builtin_for_spec, lookup_builtin_plugin,
    register_builtin_plugin, register_builtin_plugins, registered_builtin_plugins, BuiltinEntry,
    BuiltinRegistry, InprocFactory, InprocFuture, InprocLaunch, InprocReader, InprocWriter,
    INPROC_DUPLEX_BUFFER_BYTES,
};
pub use manifest::*;
pub use model::{ActiveModelSlot, OopModelRouter, PluginModel};
pub use protocol::*;
pub use rpc::*;
pub use runtime::{
    build_callback_event_params, drain_model_stream, PluginProxy, StateDeltaCursor,
};
pub use supervisor::resolve_bare_plugin_exe;

use crate::schema_for;
use serde_json::{json, Value};

/// Canonical JSON Schema for external plugin manifests, `core::rpc` contract methods, and capabilities.
pub fn protocol_schema() -> Value {
    json!({
        "rpc_version": CORE_PLUGIN_RPC_VERSION,
        "manifest": schema_for::<PluginManifest>(),
        "rpc_methods": all_contract_methods(),
        "capability": schema_for::<Capability>(),
    })
}

/// Format OSS `--build-info` JSON metadata from package, version, and optional CL/SHA stamps.
pub fn format_build_info_json(
    package: &str,
    version: &str,
    cl_raw: Option<&str>,
    sha_raw: Option<&str>,
    exe_path: Option<&str>,
) -> serde_json::Value {
    let parse_cl = |raw: Option<&str>| -> Option<u64> {
        let s = raw.map(str::trim).filter(|s| !s.is_empty())?;
        let s = s.strip_prefix("cl/").or_else(|| s.strip_prefix('@')).unwrap_or(s);
        (s.len() >= 6 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse::<u64>().ok()).flatten()
    };
    let current_cl = parse_cl(cl_raw).or_else(|| parse_cl(std::env::var("IMP_BUILD_CL").ok().as_deref()));
    let git_sha = sha_raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| std::env::var("IMP_BUILD_SHA").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()));
    serde_json::json!({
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
