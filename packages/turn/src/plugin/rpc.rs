//! Turn-domain plugin RPC payloads (`ToolCallResult`, `EventHandleResult`, `model/complete`,
//! `prompt`), `parse_agent_state`, and the combined contract `MethodSpec` catalog.

use crate::TurnState;
pub use impromptu_core::agent::model::{
    host_methods, model_error_to_rpc, plugin_methods, rpc_error_to_model, validate_hello_methods,
    EventHandleResult, ModelCompleteParams, ModelCompleteResult, ModelErrorKind, ModelRpcError,
    PromptParams, ToolCallResult, METHOD_MODEL_COMPLETE, METHOD_PROMPT,
};
pub use impromptu_core::plugin::lifecycle::{
    ConfigReloadParams, ConfigReloadResult, EventParams, GroupConfigEntry, HelloParams, HelloReply,
    HostContext, PingResult, ShutdownParams, StateGetParams, StateGetResult, StateMeta,
    ToolCallParams, ToolsListParams, ToolsListResult,
};
use impromptu_core::plugin::EmitMsg;
pub use impromptu_core::plugin::{
    validate_hello_surface_methods, validate_rpc_version, PluginPeerSlot, CORE_PLUGIN_RPC_VERSION,
    METHOD_AGENT_PING, METHOD_CONFIG_RELOAD, METHOD_EVENT_EMIT, METHOD_EVENT_HANDLE,
    METHOD_EVENT_OBSERVE, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_STATE_GET,
    METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
pub use impromptu_core::rpc::{
    check_schema_compatible, find_contract_method, schema_matches_contract,
    validate_hello_methods_against, SchemaDir,
};
use impromptu_core::rpc::{MethodSpec, RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Parses `--config <path>` or `--config=<path>` from CLI arguments.
pub fn parse_config_cli_arg<I>(args: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = String>,
{
    let mut take_next = false;
    for arg in args.into_iter().skip(1) {
        if take_next {
            return Some(PathBuf::from(arg));
        }
        if arg == "--config" {
            take_next = true;
        } else if let Some(rest) = arg.strip_prefix("--config=").filter(|s| !s.is_empty()) {
            return Some(PathBuf::from(rest));
        }
    }
    None
}

pub(crate) fn register_plugin_lifecycle<F>(
    registry: &mut RpcRegistry,
    plugin_name: &'static str,
    plugin_version: Option<&'static str>,
    shutdown: CancellationToken,
    on_hello: F,
) -> Result<(), String>
where
    F: Fn(HelloParams, &mut HelloReply) -> Result<(), RpcError> + Send + Sync + 'static,
{
    let on_hello = Arc::new(on_hello);
    registry.register_rpc(METHOD_PLUGIN_HELLO, move |params: HelloParams| {
        let on_hello = on_hello.clone();
        async move {
            validate_rpc_version(plugin_name, params.rpc_version)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            let mut reply = HelloReply {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                name: Some(plugin_name.to_string()),
                version: plugin_version.map(str::to_string),
                ..Default::default()
            };
            on_hello(params, &mut reply)?;
            Ok(reply)
        }
    })?;
    registry.register_notify(METHOD_PLUGIN_SHUTDOWN, move |_params: ShutdownParams| {
        let shutdown = shutdown.clone();
        async move {
            shutdown.cancel();
            Ok(())
        }
    })?;
    Ok(())
}

pub(crate) async fn emit_event_msg(peer: &RpcPeer, msg: EmitMsg) {
    if let Ok(v) = serde_json::to_value(msg) {
        let _ = peer.notify(METHOD_EVENT_EMIT, v).await;
    }
}

/// Parses required [`TurnState`] from an `event/handle` payload (`include_state = true`).
pub fn parse_agent_state(
    plugin_name: &str,
    kind: &str,
    state: Option<Value>,
) -> Result<TurnState, RpcError> {
    let raw = state.ok_or_else(|| {
        RpcError::new(
            RpcErrorCode::InvalidParams,
            format!(
                "{plugin_name} '{kind}' callback requires include_state = true (missing state)"
            ),
        )
    })?;
    serde_json::from_value::<TurnState>(raw).map_err(|e| {
        RpcError::new(
            RpcErrorCode::InvalidParams,
            format!("{plugin_name} '{kind}' callback received invalid agent State: {e}"),
        )
    })
}

/// Returns the deduplicated catalog of core + turn/model plugin + host [`MethodSpec`]s.
pub fn all_contract_methods() -> Vec<MethodSpec> {
    let mut out = plugin_methods();
    out.extend(host_methods());
    out
}

pub fn contract_method_spec(method: &str) -> Option<MethodSpec> {
    let all = all_contract_methods();
    find_contract_method(&all, method).cloned()
}
