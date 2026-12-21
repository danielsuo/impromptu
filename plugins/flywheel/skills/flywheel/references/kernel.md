# Kernel, Host, Agent Assembly & Policy Reference

Progressive-disclosure reference for `core/`, `imp/`, `plugins/turn/`,
`plugins/services/`, and decoupled capability-vs-policy `core::Plugin`s (the
former host crate is permanently deleted). Code is the source of truth; every
section is tagged **`[Live at HEAD]`**, **`[In-Flight]`**, or
**`[Queued Target]`** and must be updated in the same change when contracts
move.

--------------------------------------------------------------------------------

## 1. Pure Event Kernel (`core/` — `impromptu_core`) `[Live at HEAD]`

`core/` is a domain-free, non-LLM async event kernel capped at **4 files** and
**`<= 1,050` LOC** (`core/src/lib.rs <= 650` LOC) with only four runtime
dependencies (`serde`, `serde_json`, `tokio`, `tokio-util`):

-   `core/src/lib.rs` — `Context`, `Extensions` (`ExtMergeFn`), `Plugin`,
    `RunDriver`, `ForkHook`, `EventQueue`, `Func`, `StateFn`, `StatePutFn`,
    `state_get`, `state_get_typed`, `matches_event_pattern`, `matches_event`.
-   `core/src/types.rs` — `Event`, `Input`, `Output`.
-   `core/src/kernel.rs` — C0-atomic single-event dispatch (`dispatch_event`,
    `dispatch_event_with`), `StateFn`/`StatePutFn` plumbing, in-memory KV
    (`enable_memory_state`), `PreemptReason` / `Preempted`, `DispatchOutcome`,
    `TraceRecord` / `TraceFormatter`, `shutdown_sources`.
-   `core/src/emit.rs` — `EmitRouter`, `SchemeRouter<F>`, `EmitReceipt`,
    `EmitStatus` (`Queued | Sent | Scheduled`), `DEFAULT_MAX_EVENT_DEPTH = 16`.

Zero `Model`, `Message`, `Part`, `ToolCall`, `ToolResult`, `ModelReply`,
`StreamChunk`, `DoorClass`, `TurnState`, `TurnDirective`, `StatePatch`,
`schemars`, RPC, config, or storage types live in `core/` (enforced by
`verifiers/doctor.sh` and `imp/tests/architecture_test.rs`).

### `Func.on` (`OR` Dispatch) + `Option<StateFn>` Cross-Event Joins `[Live at HEAD]`

Every tool, hook, and rule is a `core::Func` — there are **zero** `Guard`,
`Trigger`, `Rule`, or `RulePack` subsystems:

```rust
pub type StateFn =
    Arc<dyn Fn(String) -> BoxFut<Result<Option<Value>, String>> + Send + Sync>;
pub type StatePutFn =
    Arc<dyn Fn(BTreeMap<String, Option<Value>>) -> BoxFut<Result<(), String>> + Send + Sync>;
pub type FuncFn =
    Arc<dyn Fn(Input, Option<StateFn>) -> BoxFut<Result<Output, String>> + Send + Sync>;
```

-   **Multi-event `OR` subscription**: `Func.on: Vec<String>` fires whenever
    *any* pattern matches `event.kind` (`matches_event`: exact match,
    dot-delimited `<prefix>.*`, or `*` which excludes `trace.*`). Execution
    orders by ascending `Func.priority` (insertion order on ties).
-   **Cross-event joins (`A` and `B` without `C`)**: A single cohesive `Func`
    subscribes to `["a", "b", "c", "cron.tick"]`, branches on `inp.kind()`,
    reads prior state via `state_get` / `state_get_typed(&state, key)`, and
    returns `Output.state_patch` (`Some(val)` upsert, `None` delete; helpers
    `Output::with_state_put` / `Output::with_state_delete`).
-   **Late-bound, Store-free state**: `Context::state_fn()` resolves to `None`
    when stateless, to a Copy-on-Write reader over `Context`'s in-memory KV when
    `enable_memory_state()` is active, or to an external provider installed via
    `set_state_io(StateFn, StatePutFn)` (such as `Store`'s durable
    `scoped_state_fn`, keeping `core/` completely free of `Store`).
-   **C0-atomic single-event dispatch**: `Context::dispatch_event_with` layers a
    read-your-writes overlay over `StateFn`, merges `Output.extensions` via
    registered `ExtMergeFn` mergers (`register_ext_merger`), and buffers all
    `Output.emit` events across matching `Func`s. If any non-`trace.*` `Func`
    returns `Err` (a before-event veto) or `apply_state_patch` fails, staged
    state mutations, extension updates, and buffered emits are all dropped. When
    all `Func`s succeed, `state_patch` flushes strictly **before** `extensions`
    merge and `emit` enqueue (write-before-emit).
-   **`core::Plugin` as the atomic group unit**:
    `Plugin::register(&self, ctx: &mut Context) -> Result<(), String>` runs
    inside `Context::install`, which snapshots `funcs`, `sources`, `fork_hooks`,
    `extensions`, `ext_mergers`, KV/state bindings, `deadline`,
    `max_event_depth`, and `EmitRouter` config — rolling back completely on
    `Err`, stamping `meta["plugin"] = plugin.name()` onto newly registered
    `Func`s, and recording `plugin.name()` in `ctx.installed_plugins()`.
-   **Forking & execution**: `Context::fork()` clones `Context` with a child
    `CancellationToken`, isolated `event_queue`, forked `EmitRouter` routes, and
    runs all registered `ForkHook`s (`on_fork`). `Context::run()` delegates to a
    registered `RunDriver` if present (how `Turn` drives LLM turns) or runs the
    pure kernel loop (`app.start` -> `Source`s -> priority event drain ->
    `app.shutdown`).

--------------------------------------------------------------------------------

## 2. LLM-Free Core Substrate (`core/`) + Turn & Service Contracts (`plugins/turn/`, `plugins/services/`) `[Live at HEAD]`

The former `host/` crate is dissolved into three clean, acyclic layers:

-   **LLM-free substrate in `core/`
    (`core/src/{child,config,contracts,redact,stack,watch}.rs`, `core/src/rpc/`,
    `core/src/plugin/`)**:
    -   `annotate_contract(func, description, emits, state_reads, state_writes,
        requires)` (`core/src/lib.rs`) stamps structured dependency edges
        directly onto `Func.meta` without wrapper types.
    -   `core/src/rpc/` (`RpcPeer`, `RpcRegistry`, `validate_json_schema`),
        `core/src/plugin/` (`PluginManifest`, `PluginSpec`, `BuiltinRegistry`,
        `RuntimeBridge`, `ExecPlugins`, `CORE_PLUGIN_RPC_VERSION = 1`,
        `[[groups]]`, live `config/reload`), `core/src/stack.rs` (unified
        `[[stack]]` labeled directory layers), `core/src/watch.rs`
        (`ConfigWatch<T>`), `core/src/redact.rs`, and `core/src/child.rs`
        (PGID-tracked child-process lifecycle).
-   **Turn, model & tool contracts in `plugins/turn/` (`impromptu_turn`, depends
    strictly on `impromptu_core`)**:
    -   `plugins/turn/src/turn/mod.rs` & `plugins/turn/src/tools.rs`: `Model`
        trait, `ModelSlot` (read per step from `Context.extensions`), `Message`,
        `Part`, `ToolCall`, `ToolResult`, `ModelReply`, `StreamChunk`,
        `DoorClass` (`Read | TwoWay | OneWay`), `TurnState`, `TurnMutation`,
        `TurnDirective`, `StatePatch`, `TrustedConfig`, `SystemPrompt`,
        `TurnForkHook`, `FuncToolExt` / `ContextToolExt`, and `ToolAuthorizer`.
    -   `plugins/turn/src/plugin/`: `TurnRuntimeBridge`, turn-typed
        `ExecPlugins` & `PluginBuilder`, `ActiveModelSlot`, `model/complete` RPC
        schemas (`protocol_schema`, `all_contract_methods`,
        `validate_hello_methods`).
-   **Host lifecycle, policy & settings services in `plugins/services/`
    (`impromptu_services`)**:
    -   `PluginHost` (`plugins/services/src/plugin_host/`), `plugin_config`
        (`plugins/services/src/plugin_config.rs`), `ToolPolicy`
        (`plugins/services/src/policy/mod.rs`), `Rbac`
        (`plugins/services/src/rbac.rs`), `input`
        (`plugins/services/src/input.rs`), `ContractGraph`
        (`plugins/services/src/contracts/`), and `settings_patch`
        (`plugins/services/src/settings_patch.rs`).
    -   Remote/spill/guard shell helpers live in `plugins/shell/src/`.
    -   Group config layering (`core/src/plugin/manifest.rs`):
        -   `scope = "agent"`: `[<group>]` -> `[plugins.<group>]` ->
            `[roles.<role>.plugins.<group>]`.
        -   `scope = "store"`: `[plugins].disabled` -> `[plugins.<group>]` ->
            `[stores.<alias>.plugins.<group>]`.

--------------------------------------------------------------------------------

## 3. Agent & `imp` Assembly (`imp = core + plugins`) `[Live at HEAD]`

`imp/` is a pure composition shell with zero domain logic of its own:

-   `imp/src/bin/imp.rs` (`<= 30` LOC) and `imp/src/lib.rs` (`<= 465` LOC) plus
    `imp/src/{wiring,runner,event_router,default_config,repl,widgets}.rs` and
    `imp/src/cli/` construct a `core::Context`, install `ToolPolicy`, `Turn`
    (`plugins/turn/`), `Spawn` / `SpawnLimits` / `ActorBridge`
    (`plugins/swarm/`), shared headless bootstrap (`plugins/services/`), and
    discovered `ExecPlugins` / `PluginHost` bundles, then call `ctx.run()`.
-   `Turn` (`plugins/turn/src/lib.rs`, `impl core::Plugin`) installs as the
    `Context` `RunDriver` and executes the single-lane LLM loop (`turn.start` ->
    `step.start` -> `model.call` -> `model.thought` / `model.chunk` /
    `model.done` | `model.error` -> `tool.call` / `tool.done` -> `step.done` ->
    `turn.done` | `turn.error`), reading `ctx.model()` (`ModelSlot`) on each
    step.
-   `imp/` links all 19 first-party OSS plugins in `base` strictly through
    `imp/src/builtins.rs` (registered in `core/src/plugin/inproc.rs` and served
    over `tokio::io::duplex` `core::rpc`), keeping `plugins/store` on
    `default = []` (in Cargo `imp/Cargo.toml` enables `impromptu_store`'s
    `sqlite` feature, while non-unifying build graphs pass
    `--cfg=split_store_sqlite` with `impromptu_store_sqlite`; SQLite symbols
    stay isolated to `imp/src/builtins.rs` and `imp store --listen`) and never
    depending directly on `rusqlite`, process-signal `nix`,
    `impromptu_store_proto`, or `impromptu_tags`. External third-party plugins
    and explicit `cmd` overrides in higher `[[stack]]` layers spawn
    out-of-process over stdio `core::rpc`.
-   **Naming discipline**: Never introduce `*Plugin`, `*Tools`, or
    `NativePlugin` struct names, and never place
    `impl Model | Plugin | Func | Source` inside
    `imp/src/{lib,wiring,bin/imp}.rs`. If an assembly need seems to require
    special-case code in `imp/` or `core/`, stop and trigger the Abstraction
    Integrity Gate (`SKILL.md` §1.3).

--------------------------------------------------------------------------------

## 4. Capability vs Policy Separation `[Live at HEAD]`

Capabilities (tools, models, transports, storage, turn mechanics) and policies
(safety guards, retry budgets, quota cooldowns, loop breakers, friction capture,
write authorization) are **separate `core::Plugin`s** inside the owning domain
crate — never bundled together:

Crate               | Capability `Plugin` (`kind = "capability"`)                                                                                                             | Decoupled Default-On Policy `Plugin`(s) (`kind = "policy"`)                                                                     | Scope & Policy Contract
------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------- | -----------------------
`plugins/fs/`       | `Fs` (`fs`: `read_file`, `edit_file`, `glob`, `grep`, `fs_watch`, `fs_unwatch`, `fs_list_watches`; emits `fs.changed`)                                  | `SafeFs` (`safe_fs`, `plugins/fs/src/policy.rs`)                                                                                | `agent` · `on = [tool.call, tool.done]`, r/w `fs.read_set` (path/read-before-edit guards)
`plugins/shell/`    | `Shell` (`shell`: `run_shell_command`, `shell_dry_run`)                                                                                                 | `SafeShell` (`safe_shell`, `plugins/shell/src/policy.rs`) + `LoopBreaker` (`loop_breaker`, `plugins/shell/src/loop_breaker.rs`) | `agent` · `SafeShell` on `tool.call` + supplies `ShellSandbox` only when `safe_shell` is enabled; `LoopBreaker` on `tool.{call,done}`, `step.start`, `turn.{start,done}`, r/w `shell.loop_breaker`, emits `loop_breaker.escalate`
`plugins/net/`      | `Net` (`net`: emits `external`, `net.request.before`)                                                                                                   | `SafeNet` (`safe_net`, `plugins/net/src/policy.rs`)                                                                             | `agent` · `on = [tool.call, net.request.before]` (egress/host guard)
`plugins/models/`   | `Models` (`models`: providers, virtual routing, `advisor`, `catalog.delta` / usage sync) · `Gemini` (`gemini`: `gemini/*` provider + `gemini_discover`) | `QuotaGuard` (`quota_guard`, decoupled in `plugins/models/src/policy.rs`)                                                       | `agent` · `on = [model.call, model.error, model.done, quota.cleared, store.event]`, r/w `quota.mark.*`, `quota.cleared.*`, `quota.budget`, `model_hint`, emits `trace.quota_{cooldown,warning}`
`plugins/turn/`     | `Turn` (`turn`: `RunDriver` step loop)                                                                                                                  | `TurnRetry` (`turn_retry`, `plugins/turn/src/policy.rs`)                                                                        | `agent` · `on = [turn.start, model.error, turn.done, turn.error]`, r/w `turn.error_guard` (transient retry & error cooldown)
`plugins/tape/`     | `Tape` (`tape`: append-only JSONL trajectory, `TraceDb`, replay, `trace/*` RPC)                                                                         | `Lightbulb` (`lightbulb`, `plugins/tape/src/lightbulb.rs`)                                                                      | `agent` · `on = [turn.done, tool.done, turn.error]`, r/w `lightbulb.signals`, emits `trace.idea_proposed`, silent `idea` `Node`s (never mutates prompt/messages)
`plugins/skills/`   | `Skills` (`skills`: `SKILL.md` discovery & `turn.start` delta sync, writes `skills.loaded`)                                                             | `SkillGuards` (`skill_guards`, `plugins/skills/src/guards.rs`)                                                                  | `agent` · `on = [turn.start, tool.call, tool.done]`, reads `skills.loaded`, r/w `skills.guard`
`plugins/services/` | Shared `PluginHost`, `AgentServices` / `StorePluginBridge`, and tool dispatch                                                                           | `ToolPolicy` (`tool_policy`, `plugins/services/src/policy/mod.rs`) · `Rbac` (`rbac`, `plugins/services/src/rbac.rs`)            | `ToolPolicy` (`agent`): `on = [turn.start, tool.call, tool.done]`, `policy.taint` · `Rbac` (`store`): `on = [store.commit.before]`, reads `node:*`
`plugins/store/`    | `Store` (`store`: graph/ORM/CAS, `StateFn`, `store://`, `StoreWatcher`)                                                                                 | `ProtectedWrites` (`protected_writes`, `plugins/store/src/policy.rs`)                                                           | `store` · `on = [store.commit.before]` (priority `-100`), reads `node:*`, `tag_entries:*`
`plugins/swarm/`    | `Spawn` (`spawn`: child lifecycle + `agent://`)                                                                                                         | `SpawnLimits` (`spawn_limits`, `agent`) + 7 Store-scope groups (`references/swarm.md` §4)                                       | `SpawnLimits` (`agent`): `on = [spawn.{before,started,exited}]`, r/w `spawn.counts`, `spawn.restart.*`, emits `trace.spawn_circuit_open`

Additional single-purpose capability plugins (`plugins/compaction/`,
`plugins/cron/`, `plugins/mcp/`, `plugins/telemetry/`) follow the same zero
sibling-import and manifest-capability rules. Out-of-tree adapters decouple
provider capabilities and quota/review policies identically.

**Invariants for every capability/policy pair**:

-   Toggling `[plugins.<policy>] enabled = false` works both in-proc and OOP
    (via `group_configs` and live `config/reload`) while keeping the paired
    capability 100% functional.
-   Policy disable/relaxation is strictly operator- and `human:*`-only: tainted
    turns and non-human actors are rejected, and `ProtectedWrites` guards Store
    registry rows.
-   `imp inspect tool` (`imp/src/cli/inspect.rs`) evaluates policy hooks with
    `dry_run = true` so inspection never writes side-effect nodes.

--------------------------------------------------------------------------------

## 5. In-Flight & Queued Kernel / Host / Turn Contracts

### Unified `ContractGraph` & CLI Group Controls `[In-Flight]`

-   Consolidates plugin and `Func` dependency analysis into one `ContractGraph`
    (`plugins/services/src/contracts/`) partitioned by
    `EntityScope::{Agent, Store}` with explicit `CrossScopeRelay` bridges and a
    single canonical `KERNEL_EVENT_TOPICS` list (`app.start`, `app.shutdown`,
    `shutdown`, `interrupt`, `steer`, `external`, `trace.*`), removing duplicate
    event-producer tables in `core/src/plugin/discovery.rs` and
    `ui/src/plugin_graph.rs`.
-   Adds `imp plugin check --strict [--scope all|agent|store]` and `imp plugin
    toggle <group> --enable|--disable [--scope] [--dry-run] [--cascade]
    [--force] [--json]` enforcing all six contract checks and cascade group
    toggles (detailed in `references/ui.md` §2).

### `Turn` Step Recovery, Hot Model Swap, `ModelRouter`, Shared Quota & `advisor` `[Queued Target]`

All land with **zero `core/` edits**:

-   **Generic `Turn` step decisions (`plugins/turn/`)**: Unify `model.call`,
    `model.error`, `tool.error`, and `turn.error` under
    `StepDecision::{Retry { after_ms }, Park(TurnPark), Fail { reason }}` with
    intact in-memory tape and tool results across retries and parked wakes
    (keeping both `Turn` and leaf `Model` providers completely swap-free; failed
    swaps emit `model.swap.error` and keep a parked turn parked).
-   **Bare-`Model` `model.swap` + additive `ModelRouter`**: Because `Turn` reads
    `ctx.model()` (`ModelSlot` in `Context.extensions`) on every step, a
    `model.swap` `Func` replaces `ModelSlot(new_model)` via `Output.extensions`
    (with an in-proc host handler relaying OOP `model.swap` emits) even with a
    bare `Model` and no router installed. `ModelRouter`
    (`impl impromptu_turn::Model` in `[planned: plugins/models/src/router.rs]`)
    layers additively for quota/cost/task multi-endpoint routing, in-call `429`
    failover, and `CancellationToken` first-token hedging.
-   **`Message.model` signature boundaries**: Stamp `Message.model` on each
    assistant message in `TurnState` / `Tape` so provider serializers handle
    cross-model thought-signature boundaries automatically across bare
    `ModelSlot` swaps, `ModelRouter` failover, `Context::fork`, and `--resume`.
-   **Shared `QuotaGuard` marks**: Extend `QuotaGuard` with cross-agent
    `quota.mark.<sanitized_pool>` proactive parking on `model.call` and jittered
    `quota.cleared` wakeups (paired with `SpareQuota` backlog draining in
    `plugins/swarm/`).
-   **OOP URI emit & reverse model-call bridges + `advisor` / virtual-model
    state**: Add `emit_schemes` + `emit/handle` in `core/src/plugin/` for
    fire-and-forget cross-plugin URI routing, plus capability-gated
    `model/complete` reverse-RPC (`HostProxyModel`) enabling an in-turn
    `advisor` consultation tool (`plugins/models/`) and
    `(session, branch)`-keyed cache-sticky virtual-model state
    (`user | continuation | retry | direct`) persisted via `StateFn` in
    `plugins/tape/` without mutating `ModelSlot`.

### Multi-Event Atomic Batch Dispatch `[Queued Target]` (Design Gated)

-   Single-store multi-op atomicity (`Store::commit` + `store.commit.before`),
    cross-time joins (`Func.on` + `StateFn` + CAS), and C0 single-event rollback
    (`dispatch_event_with`) are already live at `HEAD`.
-   Adding an opt-in bounded `dispatch_batch(&[Event])` over a shared overlay in
    `core/` is human-gated on owner sign-off (do not start autonomously). Either
    way, `core/` only rolls back `state_patch`, `extensions`, and `emit` —
    irreversible external I/O must use the transactional outbox pattern on
    post-commit events with idempotency keys.
