# Impromptu Core (`core/` — `impromptu_core`)

**Reliable systems from unreliable parts**

`impromptu_core` (under `core/src/`, event microkernel + promoted substrate and
pure zero-I/O slot ABI contracts) is the single-lane Tokio event microkernel
built around **flat event primitives** (`Context`, `Event`, `Func`, `Source`,
`EventQueue`, `Plugin`, `StateFn`/`StatePutFn`, `Extensions`), C0-atomic
single-event dispatch (`ctx.on` and `Output.state_patch` write-before-emit), a
pluggable `RunDriver` seam, domain-free substrate modules (`child`, `config`,
`contracts`, `plugin`, `redact`, `rpc`, `stack`, `watch`), and pure zero-I/O
contract modules (`agent`, `pkg`, `protocol`, `state`, `tool`).

`core/` contains **zero** SQL/storage-engine implementations, domain policy,
UI, or vendor-specific code, zero sibling crate dependencies, and **zero** test
doubles in production code. `core::Plugin` (`name` + fallible
`register(&self, &mut Context) -> Result<(), String>`) and transactional
`Context::install` (stamping `Func.meta["plugin"]`) provide the minimal plugin
registration seam, `Context::extensions` (`Extensions` + `ExtMergeFn`) holds
typed copy-on-write runtime capabilities and extension hooks, `ForkHook`
customizes `Context::fork`, and `core::emit` hosts pure `Func`-backed outbound
event routing (`EmitRouter`, `SchemeRouter`, `EmitStatus`, `EmitReceipt`,
`EmitAttachGuard`). Pure ABI traits and wire types for single-agent execution,
tools (`DoorClass`, `ToolSpec`, `ToolAuthorizer`), six-primitive `Store`
contracts, `Protocol`, and six-slot packages live in `core::{agent, tool,
state, protocol, pkg}` so `packages/*` stay decoupled; the turn loop and
`Turn` runtime live in `packages/turn/` (`impromptu_turn`), `Store` backends
live in `packages/store/` (`impromptu_store`), and `PluginHost`/settings/policy
services live in `packages/services/` (`impromptu_services`).

-   **Batteries-included open-source plugins (`packages/`)**: See
    `../packages/README.md` (`Shell`, `Fs`, `Cron`, `NetEvents`,
    `CompactionRuntime`, `LoopBreaker`, `Skills`, `Store`, `Console`,
    `Telemetry`, `Tape`, `Models`, `Turn`).
-   **Agent composition runtime & thin CLI (`imp/`)**: See
    `../imp/README.md` (`impromptu` + `imp` binary).
-   **Workflows above `core/`**: See `../specs/workflows.md`.

## Design Principles: Recursion, Symmetry, Primitives & Composition

Recursion, symmetry, primitives, and composition are core guiding concepts for
Impromptu. Keep `Context`'s primitive surface area minimal (`Event`, `Func`,
`Source`, `EventQueue`, `Plugin`, `StateFn`), avoid unnecessary abstractions,
indirection, or closures, compose capabilities via `Plugin` (`Context::install`)
or plain `register(&mut Context)` helpers and `impromptu_core::plugin`
`plugin.toml` plugins, and prefer self-similar, composable primitives rather
than special-cased hierarchies or asymmetrical ad-hoc protocols.

## Source Layout

-   `src/lib.rs`: crate root containing `Func` (`(Input, Option<StateFn>) ->
    BoxFut<Result<Output, String>>`, `Func::new`, `Func::on`), `StateFn` /
    `StatePutFn` (`state_get`, `state_get_typed`), `Plugin` (`name`, fallible
    `register`), `RunDriver`, `ForkHook`, `Extensions` (typed copy-on-write
    `TypeId` map + `ExtMergeFn`), zero-arg `Context::new()` (with public fields
    `funcs`, `event_queue`, `extensions`, `deadline`, `cancel`,
    `max_event_depth`, `seq`, `shutting_down`, plus transactional
    `Context::install`, `Context::with`, `Context::set_run_driver`,
    `Context::fork`, `Context::emit`, `Context::emit_delayed`), `EventQueue`,
    `IMP_VERSION`, and the pure event microkernel `Context::run` (dispatching
    `app.start` / `app.shutdown` and events directly, or delegating to the
    installed `RunDriver` such as `impromptu_turn::Turn`).
-   `src/kernel.rs`: C0-atomic single-event dispatch (`dispatch_event`,
    `dispatch_event_with` with overlay read-your-writes, tombstone deletion,
    write-before-emit, and rollback on error), dynamic `enable_memory_state()` /
    `set_state_io()` / `state_fn()` / `apply_state_patch()` / `apply_output()`,
    `register_ext_merger`, `on_fork`, source lifecycle (`spawn_sources`,
    `shutdown_sources`), queue/preemption (`await_queue_event`,
    `has_pending_event`, `race_preempt`, `PreemptReason`, `Preempted`), and
    optional `TraceFormatter`.
-   `src/emit.rs`: pure `Func`-backed outbound event router (`EmitStatus`,
    `EmitReceipt`, `SchemeRouter<F>`, `EmitRouter`, `EmitAttachGuard`),
    supporting `"self"` `EventQueue` queuing with `max_event_depth` loop guard
    (`0` = unlimited unless explicitly capped via `set_max_depth`), `Func` route
    fan-out, `fork_routes()` isolation, and cancellable `emit_delayed`.
-   `src/types.rs`: pure non-LLM kernel data types (`Event`, `Input`, and
    `Output` with `value: Value`, `emit: Vec<Event>`, single
    `state_patch: BTreeMap<String, Option<Value>>`, and typed `extensions`).
-   `src/config.rs`, `src/child.rs`, `src/contracts.rs`, `src/redact.rs`,
    `src/stack.rs`, `src/watch.rs`, `src/rpc/`: config loading/path resolution,
    process-group supervision, contract metadata, secret redaction, `[[stack]]`
    layer merging, file watching, and JSON-RPC 2.0 transport/schema validation.
-   `src/agent/`, `src/pkg/`, `src/protocol/`, `src/state/`, `src/tool/`: pure
    zero-I/O ABI traits and wire types for single-agent execution (`Agent`,
    `Compactor`, `InboxQueue`, `TurnJournal`, model/usage wire types), six-slot
    `package.toml` / `imp-bundle.toml` manifests and hooks, two-method
    `Protocol` (`bind`, `on`), six-primitive `Store` / `StoreBackend` / ORM /
    policy seams, and tool contracts (`DoorClass`, `ToolSpec`, `ToolAuthorizer`,
    path/lexical guards).
-   `src/plugin/`: LLM-free plugin runtime substrate
    (`IMP_BUILD_REV`/`build_rev` via `format_build_info_json`) — `protocol.rs`
    (DTOs, `ToolDecl` with validated `door` slug, `EmitMsg` with raw JSON
    `parts`), `lifecycle.rs` (`Hello*`, `ConfigReload*`, `ToolsList*`,
    `ToolCall*`, `Event*`, `StateGet*`, `PingResult`, envelopes), `manifest.rs`
    (`PluginManifest<T>`, `PluginSpec<T>`, group config resolution, table/group
    validation), `inproc.rs` (`BuiltinRegistry` duplex factory registry),
    `peer.rs` (`PluginPeerSlot`, `serve_*`), `builder.rs` (generic
    `PluginBuilder`), `supervisor.rs` (command resolution, `EmitInbox`,
    `ActiveStateSlot`, `HostRpcRegistrar`, `PluginChildHandle`), and
    `validate.rs`.
-   `tests/emit_test.rs`: integration tests for `core::emit` (`EmitRouter`,
    `Context::{emit, emit_delayed, fork}`) (`emit_test`).
-   `tests/impromptu_test.rs`: pure microkernel integration test suite covering
    `Context::new()`, dynamic `enable_memory_state()`, `StateFn`/`StatePutFn`,
    C0 overlay & rollback, write-before-emit, `Context::install`, `ForkHook`,
    `ExtMergeFn`, `RunDriver`, `EventQueue`, and `max_event_depth`
    (`core_test`).
