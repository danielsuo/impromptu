# Kernel, Host, Agent Assembly & Policy Reference

Progressive-disclosure reference for `core/`, `imp/`, `packages/turn/`,
`packages/services/`, and decoupled capability-vs-policy `core::Plugin`s (the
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
`tools/verify/doctor.sh` and `imp/tests/architecture_test.rs`).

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

## 2. LLM-Free Core Substrate (`core/`) + Turn & Service Contracts (`packages/turn/`, `packages/services/`) `[Live at HEAD]`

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
-   **Turn, model & tool contracts in `packages/turn/` (`impromptu_turn`, depends
    strictly on `impromptu_core`)**:
    -   `packages/turn/src/turn/mod.rs` & `packages/turn/src/tools.rs`: `Model`
        trait, `ModelSlot` (read per step from `Context.extensions`), `Message`,
        `Part`, `ToolCall`, `ToolResult`, `ModelReply`, `StreamChunk`,
        `DoorClass` (`Read | TwoWay | OneWay`), `TurnState`, `TurnMutation`,
        `TurnDirective`, `StatePatch`, `TrustedConfig`, `SystemPrompt`,
        `TurnForkHook`, `FuncToolExt` / `ContextToolExt`, and `ToolAuthorizer`.
    -   `packages/turn/src/plugin/`: `TurnRuntimeBridge`, turn-typed
        `ExecPlugins` & `PluginBuilder`, `ActiveModelSlot`, `model/complete` RPC
        schemas (`protocol_schema`, `all_contract_methods`,
        `validate_hello_methods`).
-   **Host lifecycle, policy & settings services in `packages/services/`
    (`impromptu_services`)**:
    -   `PluginHost` (`packages/services/src/plugin_host/`), `plugin_config`
        (`packages/services/src/plugin_config.rs`), `ToolPolicy`
        (`packages/services/src/policy/mod.rs`), `Rbac`
        (`packages/services/src/rbac.rs`), `input`
        (`packages/services/src/input.rs`), `ContractGraph`
        (`packages/services/src/contracts/`), and `settings_patch`
        (`packages/services/src/settings_patch.rs`).
    -   Remote/spill/guard shell helpers live in `packages/shell/src/`.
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
    (`packages/turn/`), `Spawn` / `SpawnLimits` / `ActorBridge`
    (`packages/swarm/`), shared headless bootstrap (`packages/services/`), and
    discovered `ExecPlugins` / `PluginHost` bundles, then call `ctx.run()`.
-   `Turn` (`packages/turn/src/lib.rs`, `impl core::Plugin`) installs as the
    `Context` `RunDriver` and executes the single-lane LLM loop (`turn.start` ->
    `step.start` -> `model.call` -> `model.thought` / `model.chunk` /
    `model.done` | `model.error` -> `tool.call` / `tool.done` -> `step.done` ->
    `turn.done` | `turn.error`), reading `ctx.model()` (`ModelSlot`) on each
    step.
-   `imp/` links all 19 first-party OSS plugins in `base` strictly through
    `imp/src/builtins.rs` (registered in `core/src/plugin/inproc.rs` and served
    over `tokio::io::duplex` `core::rpc`), keeping `packages/store` on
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

Crate | Capability `Plugin` (`kind = "capability"`) | Decoupled Default-On Policy `Plugin`(s) (`kind = "policy"`) | Scope & Policy Contract
--- | --- | --- | ---
`packages/fs/` | `Fs` (`fs`: `read_file`, `edit_file`, `glob`, `grep`, `fs_watch`, `fs_unwatch`, `fs_list_watches`; emits `fs.changed`) | `SafeFs` (`safe_fs`, `packages/fs/src/policy.rs`) | `agent` · `on = [tool.call, tool.done]`, r/w `fs.read_set` (path/read-before-edit guards)
`packages/shell/` | `Shell` (`shell`: `run_shell_command`, `shell_dry_run`) | `SafeShell` (`safe_shell`, `packages/shell/src/policy.rs`) + `LoopBreaker` (`loop_breaker`, `packages/shell/src/loop_breaker.rs`) | `agent` · `SafeShell` on `tool.call` + `ShellSandbox` when enabled; `LoopBreaker` on `tool.{call,done}`, `step.start`, `turn.{start,done}`, r/w `shell.loop_breaker`, emits `loop_breaker.escalate`
`packages/net/` | `Net` (`net`: emits `external`, `net.request.before`) | `SafeNet` (`safe_net`, `packages/net/src/policy.rs`) | `agent` · `on = [tool.call, net.request.before]` (egress/host guard)
`packages/models/` | `Models` (`models`: providers, virtual routing, `advisor`, `catalog.delta` / usage sync) · `Gemini` (`gemini`: `gemini/*` + `gemini_discover`) | `QuotaGuard` (`quota_guard`, `packages/models/src/policy.rs`) | `agent` · `on = [model.call, model.error, model.done, quota.cleared, store.event]`, r/w `quota.mark.*`, `quota.cleared.*`, `quota.budget`, `model_hint`, emits `trace.quota_{cooldown,warning}`
`packages/turn/` | `Turn` (`turn`: `RunDriver` step loop) | `TurnRetry` (`turn_retry`, `packages/turn/src/policy.rs`) | `agent` · `on = [turn.start, model.error, turn.done, turn.error]`, r/w `turn.error_guard`
`packages/tape/` | `Tape` (`tape`: JSONL trajectory, opt-in `TraceDb`, replay, `tape/*` RPC) | `Lightbulb` (`lightbulb`, `packages/insights/src/lightbulb.rs`) | `agent` · `on = [turn.done, tool.done, turn.error]`, r/w `lightbulb.signals`, emits `insights.idea_proposed`, silent `idea` `Node`s (never mutates prompt/messages)
`packages/skills/` | `Skills` (`skills`: `SKILL.md` discovery & `turn.start` delta sync, `skills.loaded`) | `SkillGuards` (`skill_guards`, `packages/skills/src/guards.rs`) | `agent` · `on = [turn.start, tool.call, tool.done]`, reads `skills.loaded`, r/w `skills.guard`
`packages/services/` | Shared `PluginHost`, `AgentServices` / `StorePluginBridge`, tool dispatch | `ToolPolicy` (`tool_policy`, `packages/services/src/policy/mod.rs`) · `Rbac` (`rbac`, `packages/services/src/rbac.rs`) | `ToolPolicy` (`agent`): `on = [turn.start, tool.call, tool.done]`, `policy.taint` · `Rbac` (`store`): `on = [store.commit.before]`, reads `node:*`, `table:*`
`packages/store/` | `Store` (`store`: graph/ORM/CAS, `StateFn`, `store://`, `StoreWatcher`) | `ProtectedWrites` (`protected_writes`, `packages/store/src/policy.rs`) | `store` · `on = [store.commit.before]` (priority `-100`), reads `node:*`, `tag_entries:*`, `table:*`
`packages/swarm/` | `Spawn` (`spawn`: child lifecycle + `agent://`) | `SpawnLimits` (`spawn_limits`, `agent`) + 7 Store-scope groups (`references/swarm.md` §4) | `SpawnLimits` (`agent`): `on = [spawn.{before,started,exited}]`, r/w `spawn.counts`, `spawn.restart.*`, emits `trace.spawn_circuit_open`

Additional single-purpose capability plugins (`packages/compaction/`,
`packages/cron/`, `packages/mcp/`, `packages/telemetry/`) follow the same zero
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
    (`packages/services/src/contracts/`) partitioned by
    `EntityScope::{Agent, Store}` with explicit `CrossScopeRelay` bridges and a
    single canonical `KERNEL_EVENT_TOPICS` list (`app.start`, `app.shutdown`,
    `shutdown`, `interrupt`, `steer`, `external`, `trace.*`), removing duplicate
    event-producer tables in `core/src/plugin/discovery.rs` and
    `packages/services/src/contracts/`.
-   Adds `imp plugin check --strict [--scope all|agent|store]` and `imp plugin
    toggle <group> --enable|--disable [--scope] [--dry-run] [--cascade]
    [--force] [--json]` enforcing all six contract checks and cascade group
    toggles (detailed in `references/ui.md` §2).

### `Turn` Step Recovery, Hot Model Swap, `ModelRouter`, Shared Quota & `advisor` `[Queued Target]`

All land with **zero `core/` edits**:

-   **Generic `Turn` step decisions (`packages/turn/`)**: Unify `model.call`,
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
    (`impl impromptu_turn::Model` in `[planned: packages/models/src/router.rs]`)
    layers additively for quota/cost/task multi-endpoint routing, in-call `429`
    failover, and `CancellationToken` first-token hedging.
-   **`Message.model` signature boundaries**: Stamp `Message.model` on each
    assistant message in `TurnState` / `Tape` so provider serializers handle
    cross-model thought-signature boundaries automatically across bare
    `ModelSlot` swaps, `ModelRouter` failover, `Context::fork`, and `--resume`.
-   **Shared `QuotaGuard` marks**: Extend `QuotaGuard` with cross-agent
    `quota.mark.<sanitized_pool>` proactive parking on `model.call` and jittered
    `quota.cleared` wakeups (paired with `SpareQuota` backlog draining in
    `packages/swarm/`).
-   **OOP URI emit & reverse model-call bridges + `advisor` / virtual-model
    state**: Add `emit_schemes` + `emit/handle` in `core/src/plugin/` for
    fire-and-forget cross-plugin URI routing, plus capability-gated
    `model/complete` reverse-RPC (`HostProxyModel`) enabling an in-turn
    `advisor` consultation tool (`packages/models/`) and
    `(session, branch)`-keyed cache-sticky virtual-model state
    (`user | continuation | retry | direct`) persisted via `StateFn` in
    `packages/tape/` without mutating `ModelSlot`.

### Multi-Event Atomic Batch Dispatch `[Queued Target]` (Design Gated)

-   Single-store multi-op atomicity (`Store::commit` + `store.commit.before`),
    cross-time joins (`Func.on` + `StateFn` + CAS), and C0 single-event rollback
    (`dispatch_event_with`) are already live at `HEAD`.
-   Adding an opt-in bounded `dispatch_batch(&[Event])` over a shared overlay in
    `core/` is human-gated on owner sign-off (do not start autonomously). Either
    way, `core/` only rolls back `state_patch`, `extensions`, and `emit` —
    irreversible external I/O must use the transactional outbox pattern on
    post-commit events with idempotency keys.

--------------------------------------------------------------------------------

## 6. Hidden-Coupling Prevention & Anti-Coupling Contract `[Live at HEAD]`

A 0-cycle Cargo/build DAG and zero sibling imports only stop *compile-time*
coupling. Because `Store` (`Node`, `Edge`, `StoreEvent`), `Event`, `StateFn`,
TOML config, environment variables, filesystems, and DOM events carry untyped
strings, plugins can still couple silently across crates, languages, and
downstream `[[stack]]` layers. Whenever a change crosses a plugin or layer
boundary, apply this contract alongside
[`../../../../../skills/references/principles/boundary-discipline.md`](../../../../../skills/references/principles/boundary-discipline.md),
[`../../../../../skills/references/principles/type-system-discipline.md`](../../../../../skills/references/principles/type-system-discipline.md),
and
[`../../../../../skills/references/principles/encode-lessons-in-structure.md`](../../../../../skills/references/principles/encode-lessons-in-structure.md).

### 6.1 Intentional Substrate Seams vs. Accidental Hidden Coupling

-   **Intentional domain-free seams (keep):** `core/`'s six primitives
    (`Context`, `Event`, `Func`, `Source`, `emit`, `Plugin`), `core::rpc` +
    `HelloParams`, `Store`'s generic `Node`/`Edge`/`StoreEvent` + CAS +
    `store.commit.{before,after,apply}` + `StateFn` (`state:<actor>:<key>`),
    `packages/turn/`'s `Model`/`DoorClass`/tool contracts, `clients/web/core/`
    (`@imp/core`) and `clients/web/components/` (`@imp/components`) public component
    events, declared `plugin.toml` `[[groups]]` contracts checked by
    `ContractGraph` (`packages/services/src/contracts/`), and optional open-ended
    hook conventions paired with a single typed contract (such as
    `packages/tasks/src/engine/freshness.rs` declared in
    `packages/tasks/plugin.toml`).
-   **Accidental hidden coupling (reject and root out):** Two or more plugins or
    layers agreeing on an unchecked string literal, tag prefix, JSON `body` key,
    private `StateFn` key, edge kind, event topic, error-message wording, TOML
    section, env var, file/DB path, role name, DOM `CustomEvent`, or execution
    order with no single authoritative owner, compile-time type, commit-time
    validator, or manifest check.

### 6.2 Hidden-Coupling Taxonomy & Canonical Replacements

Class | Failure Mode to Spot | Canonical Replacement
--- | --- | ---
**1. Shared Store tags & bare-tag collisions** | Multiple crates/TS formatting/parsing the same prefix (`status:*`, `channel:*`, `role:*`, `priority:*`, `wl:*`, `kind:*`, `fork_of:*`, `ephemeral_for:*`, `visibility:*`, `provenance:*`, `kb:*`, `source:*`, `waiting:*`), overloading prefixes, colliding bare tags, or copied denylists. | One owning plugin defines the sole typed parser/formatter + `store.commit.before` validation; use positive canonical tags, never copied denylists.
**2. Cross-plugin `body`, `StateFn` & direct writes** | Reading/patching sibling `body["..."]` keys, `_`-prefixed sentinels, `state:<actor>:<key>` IDs, or `StateFn` keys; minting/mutating sibling nodes (`task`, `actor`, `channel`, `artifact`) via raw `CommitOp::PutNode`/`PatchNode`. | Keep `body` and `StateFn` private; call owner tools/RPCs or invert via domain events (`A` emits -> owner `B` writes). Inherit fork state via `Context` `ForkHook` or manifest metadata.
**3. Undeclared contracts & error prose** | Missing `plugin.toml`; drifted `EmitEvent`/`on`/`emit_allow`/`state_reads`/`state_writes`/`tables`/`isolated_edge_kinds`; `is_graph_state_key` (`node:*`, `table:*`) blind spots; parallel edge aliases (`reply_to` vs `replies_to`); error-prose matching. | Keep `plugin.toml` + `annotate_contract` synced with `ContractGraph` (`packages/services/src/contracts/`). Canonicalize one edge kind per relation; match typed error variants/codes.
**4. Sibling config, env vars, paths & raw SQLite** | Reading `[<other_plugin>]` TOML; new `IMP_*`/`IMPROMPTU_*`/`SWARM_*` env vars; hardcoded sibling DBs (`telemetry.db`), paths, or `/proc` env inspection; raw SQLite on `store.db` (`node_tag_index`). | Read only own `[<plugin>]`/`[plugins.<group>]` or host `HelloParams` / `Context` extensions; use `Store` APIs / `store/*` RPC.
**5. Magic IDs & duplicated cross-layer protocols** | Branching on hardcoded role/principal/channel/view strings (`lead`, `worker-*`, `reviewer`, `host_lead`, `human:owner`, `role:human`, `?view=...`); duplicated `#[serde(deny_unknown_fields)]` structs, constants, TTLs, or parsers across Rust/TS/downstream; untyped DOM `CustomEvent`s; constructed `/api/` strings evading `doctor.sh` `#10e`. | Branch on typed lifecycle/capability fields. Project typed fields from `clients/web/src/` (importing owning crate) instead of re-parsing in TS; put shared UI events in `@imp/core`; share OSS schemas/constants with downstream.
**6. Temporal, priority & migration coupling** | Magic `i32` hook priorities (`i32::MAX - 1`); computing future `node.version` increments across commits; order-dependent startup migrations; lazy `ensure_table` races. | Use named priority bands or causal event chaining; replace version math with owner event metadata; make migrations idempotent and register tables at init.

### 6.3 Lifecycle Checklist (Prevent & Root Out)

-   **Planning (`<= 3`-bullet plan):** For any shared state, tag, edge, event,
    config key, or UI field, name its **single owning plugin** and the
    cross-boundary mechanism (direct typed import along the DAG, event/`Func`
    inversion, `plugin.toml` contract, or typed `clients/web/src/` projection). Confirm
    the non-owning plugin still works cleanly when the owner is disabled.
-   **Implementation (prevent + boy-scout root-out):** Never add a new reader or
    writer to an existing unchecked string convention. When touching an already
    coupled seam, collapse it to the single owner in the same change if small
    and in-scope; otherwise keep the change clean and flag a concrete,
    single-concern follow-up decoupling slice in your handoff (never mask it
    with a fallback chain of alias keys or a constructed literal).
-   **30-second self-diff audit:** Before `status:in_review`, scan every added
    line of your diff for:
    1.  New raw `prefix:*` tags, bare entity tags, or `body["..."]` /
        `body.get(...)` / `body.pointer(...)` keys owned by another plugin.
    2.  Raw `CommitOp` writes targeting a sibling's node type, or new
        `state:<actor>:` / sibling `StateFn` reads.
    3.  New `EmitEvent` kinds, `on` patterns, edge kinds, or tables absent from
        `plugin.toml` (or missing `plugin.toml` on a new plugin).
    4.  New `[<other_plugin>]` config reads, `IMP_*`/`IMPROMPTU_*`/`SWARM_*` env
        vars, hardcoded sibling paths/DB files, raw SQL, or error-string
        comparisons.
    5.  Duplicated Rust/TS/downstream structs, constants, TTLs, exclusion lists,
        hardcoded role/principal/channel/view strings, untyped `CustomEvent`
        names, or split `/api/...` route literals.
    6.  New magic `i32` hook priorities, `node.version` arithmetic, or
        order-sensitive startup migrations.
-   **`1/1` review:** Reject (`verdict = "changes"`, P1 boundary/gate defect)
    any diff that introduces a new unchecked cross-plugin state write,
    duplicated tag/wire/ACL parser, sibling config/`body`/`StateFn`/SQLite peek,
    undeclared cross-plugin event/table/state key, or static-check evasion. Do
    not block on untouched pre-existing coupling — approve with a non-blocking
    note naming the follow-up decoupling slice unless the diff widens it.
-   **`2x` shift-left verification:** Whenever reviewers catch the same hidden
    coupling class twice, encode a deterministic check in
    `tools/verify/doctor.sh`,
    `ContractGraph` (`packages/services/src/contracts/`), a `store.commit.before`
    validator, or `clients/web/tests/invariants.test.ts` (for example, static
    manifest-vs-source parity, expanded env-var ratchets, or forbidden
    constructed `/api/` strings).

### 6.4 Queued Structural Enforcement `[Queued Target]`

-   **Manifest tag & edge ownership:** Extend `plugin.toml` and `ContractGraph`
    with `owns_tags` / `reads_tags` (and `owns_edges` / `reads_edges` plus
    source-verified `emits`/`tables` parity and a single Rust-backed checker
    shared by `imp inspect` and `tools/verify/doctor.sh`), closing the
    `is_graph_state_key` blind spot for `node:*` and `table:*` reads.
-   **Single-owner `waiting:*` & domain-free `core/`/`store/`:** Keep
    `waiting:*` solely owned by `packages/swarm/` (typed target +
    `store.commit.before` validation, fed by sibling events), and move remaining
    plugin-specific table/tag/config defaults out of `core/` and
    `packages/store/` into owning plugin registrations.
