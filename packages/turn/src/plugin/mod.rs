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
pub use impromptu_core::plugin::{inproc, lifecycle, manifest, protocol, validate};

// Re-export the pure LLM-free plugin contracts and `PluginPeerSlot`; explicit items below shadow
// the few turn-typed wrappers (e.g. `EventHandleResult`, `ToolCallResult`).
pub use impromptu_core::plugin::inproc::*;
pub use impromptu_core::plugin::lifecycle::*;
pub use impromptu_core::plugin::manifest::*;
pub use impromptu_core::plugin::protocol::*;
pub use impromptu_core::plugin::validate::*;
pub use impromptu_core::plugin::{
    core_contract_methods, parse_plugin_manifest_str, plugin_spec_from_manifest,
    plugin_spec_from_manifest_toml, validate_core_hello_methods, validate_hello_surface_methods,
    validate_rpc_version, DefaultRuntimeBridge, PluginPeerSlot, RuntimeBridge,
    CORE_PLUGIN_RPC_VERSION, METHOD_AGENT_PING, METHOD_CONFIG_RELOAD, METHOD_EVENT_EMIT,
    METHOD_EVENT_HANDLE, METHOD_EVENT_OBSERVE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    METHOD_STATE_GET, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};

pub use crate::DoorClass;
pub use bridge::{
    turn_host_bridges, ExecPlugins, OopPluginHandle, TurnRuntimeBridge,
};
pub use builder::{tool_decl_from_func, PluginBuilder, PluginEmitter, PluginMetadata};
pub use model::ActiveModelSlot;
pub use rpc::{
    all_contract_methods, check_schema_compatible, contract_method_spec, find_contract_method,
    host_methods, model_error_to_rpc, parse_agent_state, parse_config_cli_arg, plugin_methods,
    rpc_error_to_model, schema_matches_contract, validate_hello_methods,
    validate_hello_methods_against, EventHandleResult, ModelCompleteParams, ModelCompleteResult,
    ModelErrorKind, ModelRpcError, PromptParams, SchemaDir, ToolCallResult, METHOD_MODEL_COMPLETE,
    METHOD_PROMPT,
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
