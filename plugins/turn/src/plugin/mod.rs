//! Turn-domain plugin runtime adapter, typed [`PluginBuilder`], [`ExecPlugins`],
//! `model/complete` RPC contracts, and tool/callback/stream proxies atop
//! [`impromptu_core::plugin`].

pub mod bridge;
pub mod builder;
mod emit;
pub mod model;
pub mod rpc;
pub mod runtime;

pub use impromptu_core::contracts;
pub use impromptu_core::plugin::{
    discovery, inproc, lifecycle, manifest, peer, protocol, supervisor, validate,
};

pub mod exec {
    pub use super::bridge::{ExecPlugins, OopPluginHandle};
    pub use super::runtime::PluginProxy;
    pub use impromptu_core::plugin::exec::{
        apply_host_and_config, apply_host_config_and_groups,
        apply_host_config_and_groups_with_overlay, filter_spec, is_store_backend_plugin,
        load_plugins_from_config, load_plugins_from_roots, load_store_plugins_with_disabled,
        merge_dynamic_config_schema, merge_json_schema_properties, plugin_roots_from_config,
        resolve_layout_descriptor, resolve_theme_descriptor, resolve_widget_descriptor,
        send_widget_action, spawn_register_and_filter, validate_widget_action_target,
        InstalledPluginSpecs, LiveGroupConfigs, PluginReloadHandle, PreparedSpec,
    };
}

// Re-export the LLM-free substrate; explicit items below shadow the few turn-typed wrappers.
pub use impromptu_core::plugin::*;

pub use crate::DoorClass;
pub use bridge::{
    turn_host_bridges, ExecPlugins, OopPluginHandle, TurnRuntimeBridge,
};
pub use builder::{tool_decl_from_func, PluginBuilder, PluginEmitter, PluginMetadata};
pub use model::ActiveModelSlot;
pub use rpc::{
    all_contract_methods, check_schema_compatible, contract_method_spec, find_contract_method,
    host_methods, model_error_to_rpc, parse_agent_state, plugin_methods, rpc_error_to_model,
    schema_matches_contract, validate_hello_methods, validate_hello_methods_against,
    EventHandleResult, ModelCompleteParams, ModelCompleteResult, ModelErrorKind, ModelRpcError,
    PromptParams, SchemaDir, ToolCallResult, METHOD_MODEL_COMPLETE, METHOD_PROMPT,
};
pub use runtime::{build_callback_event_params, drain_model_stream, PluginProxy, StateDeltaCursor};

use crate::schema_for;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, Semaphore};

/// Runs a blocking check (such as filesystem policy inspection) on a detached OS thread bounded by
/// `permits` and a single wall-clock `timeout` covering both permit acquisition and execution.
///
/// Unlike `tokio::task::spawn_blocking`, a thread wedged in an uninterruptible syscall (e.g. a
/// hung FUSE mount) neither stalls Tokio worker threads nor hangs `Runtime::drop` on shutdown. The
/// permit remains held until the OS thread exits so a wedged mount cannot leak unbounded threads,
/// and every timeout, spawn failure, or panic returns a fail-closed error.
pub async fn run_bounded_blocking<T, F>(
    label: &'static str,
    permits: &Arc<Semaphore>,
    timeout: Duration,
    f: F,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let deadline = tokio::time::Instant::now() + timeout;
    let permit = match tokio::time::timeout_at(deadline, Arc::clone(permits).acquire_owned()).await
    {
        Ok(Ok(permit)) => permit,
        Ok(Err(_)) => {
            return Err(format!("{label}: policy-check limiter closed; refusing fail-closed"));
        }
        Err(_) => {
            return Err(format!(
                "{label}: policy-check queue saturated after {}ms (filesystem may be unresponsive); refusing fail-closed",
                timeout.as_millis()
            ));
        }
    };
    let (tx, rx) = oneshot::channel();
    std::thread::Builder::new()
        .name(format!("imp-{label}"))
        .spawn(move || {
            let _permit = permit;
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            let _ = tx.send(res);
        })
        .map_err(|e| {
            format!("{label}: failed to spawn policy-check thread ({e}); refusing fail-closed")
        })?;
    match tokio::time::timeout_at(deadline, rx).await {
        Ok(Ok(Ok(val))) => Ok(val),
        Ok(Ok(Err(_))) => Err(format!("{label}: policy check panicked; refusing fail-closed")),
        Ok(Err(_)) => {
            Err(format!("{label}: policy check exited without result; refusing fail-closed"))
        }
        Err(_) => Err(format!(
            "{label}: policy check exceeded {}ms budget (filesystem may be unresponsive); refusing fail-closed",
            timeout.as_millis()
        )),
    }
}

/// Turn-domain extension resolving a canonical [`ToolDecl`]'s door slug to [`DoorClass`].
pub trait ToolDeclTurnExt {
    fn effective_door(&self) -> DoorClass;
}

impl ToolDeclTurnExt for ToolDecl {
    fn effective_door(&self) -> DoorClass {
        DoorClass::from_slug(self.effective_door_slug()).unwrap_or_default()
    }
}

/// Canonical JSON Schema for external plugin manifests, `core::rpc` contract methods, and capabilities.
pub fn protocol_schema() -> Value {
    json!({
        "rpc_version": CORE_PLUGIN_RPC_VERSION,
        "manifest": schema_for::<PluginManifest>(),
        "rpc_methods": all_contract_methods(),
        "capability": schema_for::<Capability>(),
    })
}
