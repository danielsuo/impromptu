# `packages/codemode/` (`impromptu_codemode`)

Opt-in, open-source Code Mode plugin (`#![forbid(unsafe_code)]`) for progressive
tool discovery and single-turn multi-tool composition inside a bounded
`boa_engine` JavaScript sandbox.

Runs over `core::rpc` (`impromptu-codemode` NDJSON binary and
`run_stdio_plugin_with_io` in-process duplex server, `rpc_version = 1`,
`handshake = true`, live `config/reload`) backed by `Capability::ToolsInvoke`.

## Tools

-   **`tool_search` (`door = "read"`)**: Queries the active session's authorized
    tool registry (excluding `tool_search` and `tool_execute`) with
    deterministic ranking and pagination. Supports `query` (keyword tokens),
    `name_pattern` (glob), `names`, `doors`, `max_door`, `tags` (all),
    `any_tags` (any), `has_param`, `predicate` (bounded read-only JS boolean
    expression over `tool` with zero host bindings), `include_schema` (default
    `true`), `limit` (`1..=100`, default `20`), and `offset`.
    -   *Tag sources*: `impromptu_core`'s `ToolDecl` does not yet carry a
        dedicated `tags` field, so out-of-process `tools/list` extracts tags
        from
        `parameters["x-tags"]` and `parameters["tags"]` (`descriptor_from_func`
        also collects `Func::meta["tags"]`, `tool_schema["tags"]`, and
        `Func::meta["plugin"]`).
-   **`tool_execute` (`door = "two_way"`)**: Runs a short synchronous JavaScript
    snippet (final expression or top-level `return`) on a dedicated OS thread
    with zero ambient filesystem, network, process, timer, or console access.
    Exposes **only** two non-writable, non-configurable global host bindings:
    -   `search(filter?)` — accepts no args, a query string, or a
        `ToolSearchArgs` object, returning `ToolSearchResult`.
    -   `call(tool_name, args?)` — dispatches through the normal tool bus and
        returns the parsed JSON value when the tool outputs valid JSON, or the
        raw UTF-8 string otherwise. Catchable tool failures throw an `Error`
        carrying `.code`, `.tool`, and `.message`.

    -   When executed with a host-authoritative `CallContext` and `AgentInvoker`
        (`CallableExecutor`, `run_tool_execute_with_callable`, or
        out-of-process
        `Context::trusted()["call_context"]`; see `specs/automations.md`), the
        sandbox also exposes a frozen `await agent.invoke(spec)` binding (plus a
        read-only `input` global for `Callable::Program`) backed by a bounded
        FIFO Promise microtask executor, strict `remaining_depth` decrement,
        `allowed_tools` subset enforcement (default-deny `[]`), linear
        `ScopeBudget` split/settle, and `core::rpc` JSON Schema validation.
        Direct `call("agent.invoke", ...)` is rejected with `recursive_call`.

## Security & Sandbox Bounds

-   **No permission bypass**: Every `call(tool_name, args)` routes over
    `core::rpc` (`PeerToolClient` gated by `Capability::ToolsInvoke`) to the
    host tool bus (`Context::invoke_tool_checked`), enforcing `ToolAuthorizer` /
    RBAC, `DoorClass` / `one_way` gates, blocking `tool.call` hooks, `tool.done`
    hooks, audit `trace.tool` events, and immediate monotonic `tainted` /
    `plugin_state` / emitted-event flushing even if the script later throws or
    times out.
-   **No recursion**: `call("tool_execute", ...)` and `call("tool_search", ...)`
    are rejected before dispatch with structured `code = "recursive_call"`.
-   **Deterministic isolation**: `FixedClock(0)`, UTC timezone offset `0`,
    `IdleModuleLoader` (no module loading), `can_block(false)`, `eval` and
    `new Function` disabled via `HostHooks::ensure_can_compile_strings`, and
    `Math.random` disabled.
-   **Uncatchable budget caps**: Loop iterations, recursion depth, VM stack
    size, `max_calls`, `max_searches`, `max_memory_bytes`, `timeout_ms`, and
    cancellation raise `boa_engine` `RuntimeLimit` errors that JS `try/catch`
    cannot swallow. Per-call `timeout_ms`, `max_calls`, and `max_output_bytes`
    arguments may only tighten operator `CodeModeConfig` caps, never widen them.
-   **Memory cap scope**: `max_memory_bytes` bounds `ArrayBuffer` and
    `SharedArrayBuffer` allocations (`HostHooks::max_buffer_size`),
    `String.prototype.{repeat,padStart,padEnd}`, `Array.prototype.{fill,join}`,
    and cumulative host-bridge argument/response bytes. Because `boa_engine`
    `0.21` uses the process global allocator without a per-context GC heap
    ceiling, apply OS-level cgroup/memory limits to the out-of-process
    `impromptu-codemode`
    process when running fully untrusted code.
-   **Bounded output**: Final JSON responses are deterministically truncated on
    UTF-8 boundaries to stay strictly `<= max_output_bytes` (including envelope
    and JSON escaping overhead) with `truncated: true` and `truncation`
    (`original_bytes`, `returned_bytes`, `omitted_bytes`, `max_output_bytes`).

## Opt-In Configuration

`plugin.toml` sets `default_enabled = false`. Enable explicitly in
`config.toml`:

```toml
[plugins.codemode]
enabled = true

[codemode]
timeout_ms = 10000
max_calls = 32
max_searches = 32
max_loop_iterations = 50000
max_recursion_depth = 64
max_stack_size = 4096
max_memory_bytes = 16777216
max_output_bytes = 16384
max_code_bytes = 65536
```
