//! Stateless, OSS-pure Model Context Protocol (MCP) client plugin (`impromptu_mcp`).

pub mod config;
pub mod guard;
pub mod manager;
pub mod plugin;
pub mod protocol;
mod reconnect;
pub mod transport;

pub use config::{
    compute_backoff_delay_ms, validate_resource_uri, McpConfig, McpInlineImageLimits,
    McpReconnectConfig, McpServerConfig, McpTransportKind,
};
pub use guard::{
    format_prompt_result, format_resource_output, format_resource_result, format_tool_output,
    format_tool_result, truncate_utf8, McpFormattedOutput,
};
pub use manager::{McpManager, McpServerSnapshot};
pub use plugin::{
    build_mcp_plugin, mcp_host_methods, mcp_plugin_methods, methods, notification_event_kind,
    run_mcp_plugin_io, run_mcp_stdio_plugin, McpGetPromptArgs, McpListArgs, McpNotificationPayload,
    McpReadResourceArgs, McpRefreshArgs, McpResourceSubResult, McpServersArgs,
    McpSubscribeResourceArgs, EVENT_MCP_NOTIFICATION, EVENT_MCP_PROMPTS_CHANGED,
    EVENT_MCP_RESOURCES_CHANGED, EVENT_MCP_RESOURCE_UPDATED, EVENT_MCP_TOOLS_CHANGED,
    MCP_EMITTED_EVENTS, MCP_PLUGIN_TOML, MCP_TOOL_NAMES, RPC_VERSION, TOOL_MCP_GET_PROMPT,
    TOOL_MCP_LIST_PROMPTS, TOOL_MCP_LIST_RESOURCES, TOOL_MCP_READ_RESOURCE, TOOL_MCP_REFRESH,
    TOOL_MCP_SERVERS, TOOL_MCP_SUBSCRIBE, TOOL_MCP_UNSUBSCRIBE,
};
pub use transport::{McpNotification, McpTransportDrop};
