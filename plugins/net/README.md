# `impromptu_net` (`plugins/net/`)

Non-native `impromptu-net` ingress plugin (`plugin.toml` over
`impromptu_core::rpc`) plus `core::emit` `Func`-backed `unix://` and
`http(s)://` event routing and bearer-token-gated `/events` listeners.

## Capability

-   **Manifest (`plugin.toml`):** `name = "net"`, `cmd = ["impromptu-net"]`,
    `handshake = true`, `emits = ["external"]`, `[[sources]]` (`listener`),
    `[capabilities] allow = ["events.emit"]`.
-   **Config (`[net-events]` / `[net_events]`):** `unix_listen`, `http_listen`,
    `bearer_token`, `outbound_bearer_token`, `emit_tool`, `timeout_secs`,
    `stall_threshold_ms`, `reconcile_interval_ms`, `fallback_cache_cap` (loaded
    via `impromptu_core::config`).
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
paths = ["./plugins/net"]

[plugins.net]
allow = ["events.emit"]

[net-events]
http_listen = "127.0.0.1:8080"
bearer_token = "secret"
```

## Build & Test

-   Library target: `:impromptu_net` (depends only on `:impromptu_core`,
    `impromptu_core::config`, `serde_json`, `tokio`, `tokio_util`)
-   Binary target: `:impromptu-net` (`src/bin/net.rs`)
-   **Multi-Host Placement & Workspace Guard Locks (`src/placement.rs`):**
    `HostPool`, `HostEndpoint`, `HostRoutingPolicy` (`tag_preferred_hosts`,
    `when_preferred_unavailable: Refuse | LeastLoaded`, `stale_window_secs`),
    deterministic `select_host_target` with credential redaction
    (`redact_target_string`), TTL-bounded `WorkspaceLeaseLock` /
    `WorkspaceLockTable` (with lexical + local symlink path normalization),
    and RAII `PlacementRegistry` / `place_and_emit` integration with
    `core::emit::EmitRouter`. Exposed via OOP RPCs `net/host_heartbeat`,
    `net/placement_policy`, `net/placement_snapshot`, `net/place_emit`,
    `net/workspace_lock`, and `net/workspace_unlock`.
-   **Behavioral & `ExecPlugins` E2E tests**: `:net_test` (`tests/net_test.rs` +
    `tests/placement_test.rs`)
