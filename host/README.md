# Impromptu Host (`host/` — `impromptu_host`)

`impromptu_host` provides out-of-process plugin supervision, JSON-RPC 2.0 / MCP
transport, configuration parsing & watching, process-group isolation, mid-turn
input handling, and `ToolPolicy` enforcement layered cleanly above
`impromptu_core` (`../core/README.md`).

`core/` has zero dependency on `host/`: `install_host_hooks(&mut Context)` wires
`UiRendererHook` and default `ToolAuthorizer` onto `Context::extensions`, and
`ExecPlugins` and `PluginHost` implement `impromptu_core::Plugin`
(`Context::install`).

## Source Layout

-   `src/lib.rs`: `install_host_hooks` and re-exports for `input`, `policy`,
    `ContextPolicyExt`, and `Resources` (`impromptu_core::Extensions` alias in
    `src/resources.rs`).
-   `src/config/`: layered TOML/JSON5 config parsing, duration/path/redaction
    helpers (`resolve.rs`, `redact.rs`), rolled-up `SettingsCatalog` + 6-layer
    provenance (`settings.rs`), comment-preserving sparse `toml_edit` user
    config patching (`patch.rs`), `[store]` backend resolution, asset discovery
    (`assets.rs`), and debounced stat-cached `ConfigWatch<T>` (`watch.rs`).
-   `src/rpc/`: JSON-RPC 2.0 / MCP typed protocol, schema validation, and
    full-duplex `RpcPeer` / `RpcRegistry` (`transport/`).
-   `src/process/`: `process_wrap`-backed PGID child supervision, parent-death
    signaling, and signal shutdown helpers (`mod.rs`, `env_and_tty.rs`).
-   `src/remote.rs`: domain-pure POSIX shell quoting, safe target-token / SSH /
    root validation, `ContainerTarget`/`ContainerBackend`, and `RemoteSshSpec`
    command specification helpers.
-   `src/spill.rs`: private `0o700` spill-directory creation/verification,
    `0o600` spill-file writes, age/count pruning, and UTF-8 line-span/boundary
    helpers.
-   `src/policy/` & `src/policy_resources.rs`: `ToolPolicy` (`impl
    ToolAuthorizer`), `ContextPolicyExt`, role/env ceilings, `DoorClass` /
    taint clamping, and resource-scope access checks (`mod.rs`, `config.rs`,
    `plugin.rs`, `protected.rs`).
-   `src/input.rs`: mid-turn `GetInput` (`get_input` tool, `InputHandler`, and
    terminal/stdin drivers).
-   `src/turn/`: `Model`, `ModelSlot`, `TurnState`, `TurnDirective`, and turn
    wire types (`mod.rs`, `context.rs`, `model.rs`, `state.rs`, `wire.rs`).
-   `src/plugin/`: `plugin.toml` manifests (`manifest/`), wire protocol & JSON
    Schema (`protocol.rs` including `CommandDecl`/`ObjectDecl`), stdio RPC
    helpers (`rpc/`), `PluginBuilder` OOP RPC server helper (`builder/`),
    discovery (`discovery/`), contracts (`contracts/`), inspection
    (`inspect/`), `PluginModel` (`model.rs`), child supervisor (`supervisor/`),
    runtime proxy & `ContextToolBridge` (`runtime/`), `ExecPlugins` (`exec/`),
    and dynamic `PluginHost` (`host/`).
-   `tests/`: `config_test`, `input_policy_test`, `inspect_test`, `plugin_test`,
    `process_test`, and `rpc_test`.

See also `../core/README.md`, `../plugins/README.md`, and `../imp/README.md`.
