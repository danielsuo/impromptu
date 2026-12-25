//! `impromptu-mcp` `core::rpc` contract, `MethodSpec` catalog, and [`PluginBuilder`] wiring.

use crate::config::McpConfig;
use crate::manager::McpManager;
use crate::transport::McpNotification;
use impromptu_core::plugin::{
    EmitMsg,
    CORE_PLUGIN_RPC_VERSION,
    METHOD_EVENT_EMIT,
    METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_turn::plugin::{contract_method_spec, DoorClass, PluginBuilder, PluginEmitter};
use impromptu_core::rpc::{MethodSpec, RPC_CANCEL_METHOD, RPC_METHODS_METHOD};
use impromptu_core::{Func, Output};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const MCP_PLUGIN_TOML: &str = include_str!("../plugin.toml");
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;

pub const EVENT_MCP_TOOLS_CHANGED: &str = "mcp.tools_changed";
pub const EVENT_MCP_RESOURCES_CHANGED: &str = "mcp.resources_changed";
pub const EVENT_MCP_PROMPTS_CHANGED: &str = "mcp.prompts_changed";
pub const EVENT_MCP_RESOURCE_UPDATED: &str = "mcp.resource_updated";
pub const EVENT_MCP_NOTIFICATION: &str = "mcp.notification";

pub const MCP_EMITTED_EVENTS: &[&str] = &[
    EVENT_MCP_TOOLS_CHANGED,
    EVENT_MCP_RESOURCES_CHANGED,
    EVENT_MCP_PROMPTS_CHANGED,
    EVENT_MCP_RESOURCE_UPDATED,
    EVENT_MCP_NOTIFICATION,
];

pub const TOOL_MCP_SERVERS: &str = "mcp_servers";
pub const TOOL_MCP_REFRESH: &str = "mcp_refresh";
pub const TOOL_MCP_LIST_RESOURCES: &str = "mcp_list_resources";
pub const TOOL_MCP_READ_RESOURCE: &str = "mcp_read_resource";
pub const TOOL_MCP_SUBSCRIBE: &str = "mcp_subscribe";
pub const TOOL_MCP_UNSUBSCRIBE: &str = "mcp_unsubscribe";
pub const TOOL_MCP_LIST_PROMPTS: &str = "mcp_list_prompts";
pub const TOOL_MCP_GET_PROMPT: &str = "mcp_get_prompt";

pub const MCP_TOOL_NAMES: &[&str] = &[
    TOOL_MCP_SERVERS,
    TOOL_MCP_REFRESH,
    TOOL_MCP_LIST_RESOURCES,
    TOOL_MCP_READ_RESOURCE,
    TOOL_MCP_SUBSCRIBE,
    TOOL_MCP_UNSUBSCRIBE,
    TOOL_MCP_LIST_PROMPTS,
    TOOL_MCP_GET_PROMPT,
];

fn deserialize_object_or_null<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + for<'a> Deserialize<'a>,
{
    let val = Value::deserialize(deserializer)?;
    if val.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(val).map_err(serde::de::Error::custom)
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(default)]
pub struct McpServersArgs {}

impl<'de> Deserialize<'de> for McpServersArgs {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Raw {}
        let _: Raw = deserialize_object_or_null(deserializer)?;
        Ok(Self {})
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(default)]
pub struct McpRefreshArgs {
    pub server: Option<String>,
}

impl<'de> Deserialize<'de> for McpRefreshArgs {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Raw {
            server: Option<String>,
        }
        let raw: Raw = deserialize_object_or_null(deserializer)?;
        Ok(Self { server: raw.server })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpListArgs {
    #[schemars(length(min = 1))]
    pub server: String,
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpReadResourceArgs {
    #[schemars(length(min = 1))]
    pub server: String,
    #[schemars(length(min = 1))]
    pub uri: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpSubscribeResourceArgs {
    #[schemars(length(min = 1))]
    pub server: String,
    #[schemars(length(min = 1))]
    pub uri: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct McpGetPromptArgs {
    #[schemars(length(min = 1))]
    pub server: String,
    #[schemars(length(min = 1))]
    pub name: String,
    #[serde(default)]
    pub arguments: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpNotificationPayload {
    pub server: String,
    pub method: String,
    pub params: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct McpResourceSubResult {
    pub server: String,
    pub uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscribed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsubscribed: Option<bool>,
    pub subscribed_resources: Vec<String>,
}

/// Returns the collected [`MethodSpec`] catalog exposed by `impromptu-mcp` over `core::rpc`.
pub fn mcp_plugin_methods() -> Vec<MethodSpec> {
    [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        RPC_METHODS_METHOD,
        RPC_CANCEL_METHOD,
    ]
    .into_iter()
    .filter_map(contract_method_spec)
    .collect()
}

/// Returns the host-bound [`MethodSpec`] catalog invoked by `impromptu-mcp`.
pub fn mcp_host_methods() -> Vec<MethodSpec> {
    [METHOD_EVENT_EMIT]
        .into_iter()
        .filter_map(contract_method_spec)
        .collect()
}

/// Returns the deduplicated [`MethodSpec`] contract catalog for `impromptu-mcp`.
pub fn methods() -> Vec<MethodSpec> {
    let mut out = mcp_plugin_methods();
    for spec in mcp_host_methods() {
        if !out.iter().any(|existing| existing.method == spec.method) {
            out.push(spec);
        }
    }
    out
}

pub fn notification_event_kind(method: &str) -> &'static str {
    match method {
        "notifications/tools/list_changed" => EVENT_MCP_TOOLS_CHANGED,
        "notifications/resources/list_changed" => EVENT_MCP_RESOURCES_CHANGED,
        "notifications/prompts/list_changed" => EVENT_MCP_PROMPTS_CHANGED,
        "notifications/resources/updated" => EVENT_MCP_RESOURCE_UPDATED,
        _ => EVENT_MCP_NOTIFICATION,
    }
}

async fn emit_mcp_notification(emitter: &PluginEmitter, note: McpNotification) {
    let kind = notification_event_kind(&note.method).to_string();
    let payload = serde_json::to_value(McpNotificationPayload {
        server: note.server,
        method: note.method,
        params: note.params.unwrap_or(Value::Null),
    })
    .unwrap_or(Value::Null);
    let _ = emitter
        .emit(EmitMsg {
            kind,
            payload,
            parts: Vec::new(),
            priority: 0,
            ..Default::default()
        })
        .await;
}

fn register_server_and_prompt_tools(
    builder: PluginBuilder,
    manager: &Arc<McpManager>,
) -> PluginBuilder {
    let (mgr_servers, mgr_refresh, mgr_list_prompts, mgr_get_prompt) = (
        Arc::clone(manager),
        Arc::clone(manager),
        Arc::clone(manager),
        Arc::clone(manager),
    );
    builder
        .tool_typed(
            TOOL_MCP_SERVERS,
            "List configured MCP servers, connection status, discovered tools, and redacted errors.",
            DoorClass::Read,
            move |_args: McpServersArgs, _inp| {
                let mgr = Arc::clone(&mgr_servers);
                async move {
                    let text = serde_json::to_string_pretty(&mgr.snapshots().await)
                        .map_err(|e| e.to_string())?;
                    Ok(Output::text(text))
                }
            },
        )
        .tool_typed(
            TOOL_MCP_REFRESH,
            "Reconnect and refresh tools/list from one or all configured MCP servers.",
            DoorClass::TwoWay,
            move |args: McpRefreshArgs, _inp| {
                let mgr = Arc::clone(&mgr_refresh);
                async move {
                    let snaps = Box::pin(mgr.refresh(args.server.as_deref())).await?;
                    let text = serde_json::to_string_pretty(&snaps).map_err(|e| e.to_string())?;
                    let mut out = Output::text(text);
                    out.emit.push(impromptu_core::Event::new(
                        EVENT_MCP_TOOLS_CHANGED,
                        json!({ "server": args.server }),
                    ));
                    Ok(out)
                }
            },
        )
        .tool_typed(
            TOOL_MCP_LIST_PROMPTS,
            "List prompts exposed by a connected MCP server.",
            DoorClass::Read,
            move |args: McpListArgs, _inp| {
                let mgr = Arc::clone(&mgr_list_prompts);
                async move {
                    let rows = mgr.list_prompts(&args.server, args.cursor.as_deref()).await?;
                    Ok(Output::text(
                        serde_json::to_string_pretty(&rows).map_err(|e| e.to_string())?,
                    ))
                }
            },
        )
        .tool_typed(
            TOOL_MCP_GET_PROMPT,
            "Fetch and render a named prompt from a connected MCP server.",
            DoorClass::Read,
            move |args: McpGetPromptArgs, _inp| {
                let mgr = Arc::clone(&mgr_get_prompt);
                async move {
                    Ok(Output::text(
                        mgr.get_prompt(&args.server, &args.name, args.arguments).await?,
                    ))
                }
            },
        )
}

fn register_resource_tools(builder: PluginBuilder, manager: &Arc<McpManager>) -> PluginBuilder {
    let (mgr_list_res, mgr_read_res, mgr_sub_res, mgr_unsub_res) = (
        Arc::clone(manager),
        Arc::clone(manager),
        Arc::clone(manager),
        Arc::clone(manager),
    );
    builder
        .tool_typed(
            TOOL_MCP_LIST_RESOURCES,
            "List resources exposed by a connected MCP server.",
            DoorClass::Read,
            move |args: McpListArgs, _inp| {
                let mgr = Arc::clone(&mgr_list_res);
                async move {
                    let rows = mgr.list_resources(&args.server, args.cursor.as_deref()).await?;
                    Ok(Output::text(
                        serde_json::to_string_pretty(&rows).map_err(|e| e.to_string())?,
                    ))
                }
            },
        )
        .tool_typed(
            TOOL_MCP_READ_RESOURCE,
            "Read a resource URI from a connected MCP server with automatic output-size guards.",
            DoorClass::Read,
            move |args: McpReadResourceArgs, _inp| {
                let mgr = Arc::clone(&mgr_read_res);
                async move {
                    Ok(mgr
                        .read_resource_output(&args.server, &args.uri)
                        .await?
                        .into_output())
                }
            },
        )
        .tool_typed(
            TOOL_MCP_SUBSCRIBE,
            "Subscribe to resource update notifications (resources/subscribe) for a URI on a connected MCP server.",
            DoorClass::TwoWay,
            move |args: McpSubscribeResourceArgs, _inp| {
                let mgr = Arc::clone(&mgr_sub_res);
                async move {
                    let uris = mgr.subscribe_resource(&args.server, &args.uri).await?;
                    Ok(Output::text(
                        serde_json::to_string_pretty(&McpResourceSubResult {
                            server: args.server,
                            uri: args.uri.trim().to_string(),
                            subscribed: Some(true),
                            unsubscribed: None,
                            subscribed_resources: uris,
                        })
                        .map_err(|e| e.to_string())?,
                    ))
                }
            },
        )
        .tool_typed(
            TOOL_MCP_UNSUBSCRIBE,
            "Unsubscribe from resource update notifications (resources/unsubscribe) for a URI on a connected MCP server.",
            DoorClass::TwoWay,
            move |args: McpSubscribeResourceArgs, _inp| {
                let mgr = Arc::clone(&mgr_unsub_res);
                async move {
                    let uris = mgr.unsubscribe_resource(&args.server, &args.uri).await?;
                    Ok(Output::text(
                        serde_json::to_string_pretty(&McpResourceSubResult {
                            server: args.server,
                            uri: args.uri.trim().to_string(),
                            subscribed: None,
                            unsubscribed: Some(true),
                            subscribed_resources: uris,
                        })
                        .map_err(|e| e.to_string())?,
                    ))
                }
            },
        )
}

fn resolve_dynamic_mcp_tool(manager: &Arc<McpManager>, tool_name: &str) -> Option<Func> {
    if !tool_name.starts_with("mcp.") {
        return None;
    }
    let door = manager.tool_door(tool_name)?;
    let mgr_call = Arc::clone(manager);
    let name_owned = tool_name.to_string();
    Some(impromptu_turn::FuncToolExt::with_door(
        <Func as impromptu_turn::FuncToolExt>::tool(
            json!({
                "name": name_owned,
                "description": "MCP remote server tool",
                "parameters": { "type": "object", "properties": {} }
            }),
            move |inp| {
                let mgr = Arc::clone(&mgr_call);
                let tool = name_owned.clone();
                async move {
                    Ok(mgr
                        .call_tool_output(&tool, inp.event.payload)
                        .await?
                        .into_output())
                }
            },
        ),
        door,
    ))
}

async fn run_mcp_notification_source(
    mgr: Arc<McpManager>,
    emitter: PluginEmitter,
    stop: CancellationToken,
) {
    let Some(mut rx) = mgr.take_notification_rx() else {
        stop.cancelled().await;
        mgr.shutdown().await;
        return;
    };
    loop {
        tokio::select! {
            _ = stop.cancelled() => {
                mgr.shutdown().await;
                break;
            }
            maybe = rx.recv() => {
                match maybe {
                    Some(note) => emit_mcp_notification(&emitter, note).await,
                    None => break,
                }
            }
        }
    }
}

pub fn build_mcp_plugin(manager: Arc<McpManager>) -> PluginBuilder {
    let mgr_hello = Arc::clone(&manager);
    let mgr_dyn = Arc::clone(&manager);
    let mgr_src = Arc::clone(&manager);

    let builder = PluginBuilder::new("mcp")
        .version(env!("CARGO_PKG_VERSION"))
        .on_hello(move |params, reply, _slot| {
            let cfg = McpConfig::from_plugin_value(&params.config).map_err(|message| {
                impromptu_core::rpc::RpcError { code: -32602, message, data: None }
            })?;
            let decls = if cfg.connect_on_hello && !cfg.servers.is_empty() {
                mgr_hello.connect_all_sync(cfg)
            } else {
                mgr_hello.store_config_only_sync(cfg);
                Vec::new()
            };
            for decl in decls {
                if !reply.tools.iter().any(|t| t.name == decl.name) {
                    reply.tools.push(decl);
                }
            }
            Ok(())
        });
    let builder = register_server_and_prompt_tools(builder, &manager);
    let builder = register_resource_tools(builder, &manager);
    builder
        .dynamic_tool_resolver(move |tool_name| resolve_dynamic_mcp_tool(&mgr_dyn, tool_name))
        .source(move |_host, emitter, stop| {
            run_mcp_notification_source(Arc::clone(&mgr_src), emitter, stop)
        })
}

pub async fn run_mcp_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let manager = McpManager::new()?;
    let res = build_mcp_plugin(Arc::clone(&manager)).serve_io(reader, writer).await;
    manager.shutdown().await;
    res
}

pub async fn run_mcp_stdio_plugin() -> Result<(), String> {
    run_mcp_plugin_io(tokio::io::stdin(), tokio::io::stdout()).await
}
