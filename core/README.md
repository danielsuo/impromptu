# Impromptu Core (`core/` — `impromptu_core`)

**Reliable systems from unreliable parts**

`impromptu_core` (under `core/src/`, 4 files and 4 runtime dependencies:
`serde`, `serde_json`, `tokio`, `tokio-util`) is the minimal, pure non-LLM
single-lane Tokio event microkernel built around **flat event primitives**
(`Context`, `Event`, `Func`, `Source`, `EventQueue`, `Plugin`,
`StateFn`/`StatePutFn`, `Extensions`), C0-atomic single-event dispatch (`ctx.on`
and `Output.state_patch` write-before-emit), and a pluggable `RunDriver` seam
(`Context::run(&mut self) -> Result<Output, String>`, running the pure non-turn
event loop directly when `run_driver` is `None` or delegating turn execution to
`impromptu_turn::Turn`).

`core/` contains **zero** LLM/model/tool-policy types, domain plugins,
plugin-host/RPC/config/process/policy machinery, UI, or internal code, and
**zero** test doubles in production code. `core::Plugin` (`name` + fallible
`register(&self, &mut Context) -> Result<(), String>`) and transactional
`Context::install` (stamping `Func.meta["plugin"]`) provide the minimal plugin
registration seam, `Context::extensions` (`Extensions` + `ExtMergeFn`) holds
typed copy-on-write runtime capabilities and extension hooks, `ForkHook`
customizes `Context::fork`, and `core::emit` hosts pure `Func`-backed outbound
event routing (`EmitRouter`, `SchemeRouter`, `EmitStatus`, `EmitReceipt`,
`EmitAttachGuard`). Model/turn/tool/door/session types, out-of-process plugin
supervision, JSON-RPC transport, configuration watching, PGID subprocess
management, mid-turn input handling, and `ToolPolicy` gating live in `host/`
(`impromptu_host`):

-   **Batteries-included open-source plugins (`plugins/`)**: See
    `../plugins/README.md` (`Shell`, `Fs`, `Cron`, `NetEvents`,
    `CompactionRuntime`, `LoopBreaker`, `Skills`, `Store`, `Console`,
    `Telemetry`, `Tape`, `Models`, `Turn`).
-   **Agent composition runtime & thin CLI (`imp/`)**: See
    `../imp/README.md` (`impromptu` + `imp` binary).
-   **Workflows above `core/`**: See `../docs/WORKFLOWS.md`.

## Design Principles: Recursion, Symmetry, Primitives & Composition

Recursion, symmetry, primitives, and composition are core guiding concepts for
Impromptu. Keep `Context`'s primitive surface area minimal (`Event`, `Func`,
`Source`, `EventQueue`, `Plugin`, `StateFn`), avoid unnecessary abstractions,
indirection, or closures, compose capabilities via `Plugin` (`Context::install`)
or plain `register(&mut Context)` helpers and `impromptu_host` `plugin.toml`
plugins, and prefer self-similar, composable primitives rather than
special-cased hierarchies or asymmetrical ad-hoc protocols.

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
-   `tests/emit_test.rs`: integration tests for `core::emit` (`EmitRouter`,
    `Context::{emit, emit_delayed, fork}`) (`emit_test`).
-   `tests/impromptu_test.rs`: pure microkernel integration test suite covering
    `Context::new()`, dynamic `enable_memory_state()`, `StateFn`/`StatePutFn`,
    C0 overlay & rollback, write-before-emit, `Context::install`, `ForkHook`,
    `ExtMergeFn`, `RunDriver`, `EventQueue`, and `max_event_depth`
    (`core_test`).
