# `impromptu_mcp` (`plugins/mcp/`)

Stateless, OSS-pure Model Context Protocol (MCP) client plugin (`impromptu-mcp`)
supporting local `stdio` servers and remote Streamable-HTTP (`application/json`
and `text/event-stream` SSE) servers.

## Architecture

- **`src/config.rs`**: Parses `[plugins.mcp]` server entries (`command`, `cwd`,
  `env`, `clear_env`, `url`, `headers`, timeouts, `max_output_bytes`,
  `max_inline_images`, `max_inline_image_bytes`, `max_inline_image_total_bytes`
  via `McpInlineImageLimits`, `max_subscriptions_per_server`,
  `McpReconnectConfig`, and `allow_insecure_http = false` loopback TLS
  enforcement).
- **`src/protocol.rs`**: Standard MCP JSON-RPC 2.0 (`2024-11-05`) schema types
  for `initialize`, `tools/*`, `prompts/*`, `resources/*` (including
  `resources/subscribe` & `resources/unsubscribe`), and notifications.
- **`src/guard.rs`**: Secret redaction, automatic UTF-8-safe text truncation
  (`max_output_bytes`, default 32 KiB), `isError` mapping, and fail-closed
  inline raster image pass-through (`format_tool_output` /
  `format_resource_output` returning `McpFormattedOutput` ->
  `OutputTurnExt::with_parts`, plus text-only `format_tool_result` /
  `format_resource_result` wrappers). Only `image/png`, `image/jpeg`,
  `image/webp`, and `image/gif` payloads with canonical RFC 4648 base64
  (ignoring ASCII whitespace), matching magic-byte headers, and sizes within
  the pre-decode per-image (`2 MiB`), per-call (`4 MiB`), and count (`4`) caps
  are attached as `Part::InlineData` (`ToolCallResult.parts`); unsafe,
  corrupt, mismatched, oversized, or `isError` images become compact
  `[image omitted: ...]` placeholders without leaking raw base64.
- **`src/transport.rs`**: Bounded `stdio` process-group transport via
  `impromptu_core::process::ChildProcessGroup` plus `reqwest` Streamable-HTTP
  transport with `Mcp-Session-Id` persistence, SSE response parsing, and
  unexpected-drop detection (`McpTransportDrop`).
- **`src/manager.rs` & `src/plugin.rs`**: `McpManager` + `PluginBuilder` runtime
  exposing namespaced `mcp.<server>.<tool>` tools in `HelloReply.tools`
  (`call_tool_output` / `read_resource_output` forwarding inline image parts,
  alongside text-only `call_tool` / `read_resource`),
  `mcp_servers` / `mcp_refresh` / `mcp_list_resources` / `mcp_read_resource` /
  `mcp_subscribe` / `mcp_unsubscribe` / `mcp_list_prompts` / `mcp_get_prompt`
  tools, `mcp.*` notification events, and bounded exponential-backoff reconnect
  with automatic session re-init and active subscription re-registration.

## Configuration Example (`config.toml`)

```toml
[plugins.mcp]
max_output_bytes = 32768
max_inline_images = 4
max_inline_image_bytes = 2097152
max_inline_image_total_bytes = 4194304

[plugins.mcp.servers.fs]
command = ["npx", "-y", "@modelcontextprotocol/server-filesystem", "/workspace"]

[plugins.mcp.servers.remote]
url = "https://mcp.example.com/mcp"
headers = { Authorization = "env:MCP_API_TOKEN" }
```
