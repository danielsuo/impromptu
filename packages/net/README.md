# `impromptu_net` (`packages/net/`)

Non-native `impromptu-net` ingress plugin (`plugin.toml` over
`impromptu_core::rpc`) plus `core::emit` `Func`-backed `unix://` and
`http(s)://` event routing and bearer-token-gated `/events` listeners.

## Capability

-   **Manifest (`plugin.toml`):** `name = "net"`, `cmd = ["impromptu-net"]`,
    `handshake = true`, `emits = ["external"]`, `[[sources]]` (`listener`),
    `[capabilities] allow = ["events.emit"]`.
-   **Config (`[net-events]` / `[net_events]`):** `unix_listen`, `http_listen`,
    `bearer_token`, `outbound_bearer_token`, `emit_tool`, `timeout_secs`,
    `stall_threshold_ms`, `reconcile_interval_ms`, `fallback_cache_cap` (parsed
    via `impromptu_core::pkg::runtime`).
-   **Outbound routes (`register_emit_handlers` / `wire_client`):** Registers
    `unix`, `http`, and `https` `Func` handlers onto `Context::on_emit(...)`
    (`core::emit::EmitRouter`), plus `emit_event`.
-   **Inbound listeners & watchdog (`src/server.rs`, `src/watchdog.rs`):**
    `impromptu-net` (`src/bin/net.rs`) binds `POST /events` and Unix socket
    ingress via `server::start_listeners`, tracks per-source heartbeat/cursor
    staleness (`SourceWatchdog`), buffers undeliverable events in a bounded
    deduped FIFO cache (`BoundedFallbackCache`), and exposes `net/watchdog`,
    `net/reconcile`, and `net/heartbeat` RPCs.

## Usage

```toml
[plugins]
paths = ["./packages/net"]

[plugins.net]
allow = ["events.emit"]

[net-events]
http_listen = "127.0.0.1:8080"
bearer_token = "secret"
```

## Build & Test

-   Library target: `:impromptu_net` (depends only on `:impromptu_core` among
    workspace crates, plus `axum`, `dirs`, `reqwest`, `schemars`, `serde`,
    `serde_json`, `shellexpand`, `subtle`, `tokio`, `tokio_util`)
-   Binary target: `:impromptu-net` (`src/bin/net.rs`)
-   **Workspace Lease Locks (`src/workspace_lock.rs`):** TTL-bounded
    `WorkspaceLeaseLock` / `WorkspaceLockTable` (with lexical + local symlink
    path normalization), exposed via out-of-process RPCs `net/workspace_lock`
    and
    `net/workspace_unlock`.
-   **Behavioral & `ExecPlugins` E2E tests**: `:net_test` (`tests/net_test.rs`)
