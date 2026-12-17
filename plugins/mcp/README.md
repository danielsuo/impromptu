# `impromptu_mcp` (`plugins/mcp/`)

Stateless, OSS-pure Model Context Protocol (MCP) client plugin (`impromptu-mcp`)
supporting local `stdio` servers and remote Streamable-HTTP (`application/json`
and `text/event-stream` SSE) servers.

## Architecture

- **`src/config.rs`**: Parses `[plugins.mcp]` server entries (`command`, `cwd`,
  `env`, `clear_env`, `url`, `headers`, timeouts, `max_output_bytes`,
  `max_subscriptions_per_server`, `McpReconnectConfig`, and
  `allow_insecure_http = false` loopback TLS enforcement).
- **`src/protocol.rs`**: Standard MCP JSON-RPC 2.0 (`2024-11-05`) schema types
  for `initialize`, `tools/*`, `prompts/*`, `resources/*` (including
  `resources/subscribe` & `resources/unsubscribe`), and notifications.
- **`src/guard.rs`**: Automatic UTF-8-safe output-size truncation
  (`max_output_bytes`, default 32 KiB), `isError` mapping, and secret redaction.
- **`src/transport.rs`**: Bounded `stdio` process-group transport via
  `impromptu_core::process::ChildProcessGroup` plus `reqwest` Streamable-HTTP
  transport with `Mcp-Session-Id` persistence, SSE response parsing, and
  unexpected-drop detection (`McpTransportDrop`).
- **`src/manager.rs` & `src/plugin.rs`**: `McpManager` + `PluginBuilder` runtime
  exposing namespaced `mcp.<server>.<tool>` tools in `HelloReply.tools`,
  `mcp_servers` / `mcp_refresh` / `mcp_list_resources` / `mcp_read_resource` /
  `mcp_subscribe` / `mcp_unsubscribe` / `mcp_list_prompts` / `mcp_get_prompt`
  tools, `mcp.*` notification events, and bounded exponential-backoff reconnect
  with automatic session re-init and active subscription re-registration.

## Configuration Example (`config.toml`)

```toml
[plugins.mcp]
max_output_bytes = 32768

[plugins.mcp.servers.fs]
command = ["npx", "-y", "@modelcontextprotocol/server-filesystem", "/workspace"]

[plugins.mcp.servers.remote]
url = "https://mcp.example.com/mcp"
headers = { Authorization = "env:MCP_API_TOKEN" }
```
