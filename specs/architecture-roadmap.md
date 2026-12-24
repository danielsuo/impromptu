---
title: Core Architecture, Runtime & Harness Evolution
status: active
summary: Approved runtime architecture queue and human-gated harness backlog.
updated: 2026-12-22
---

# Core Architecture, Runtime & Harness Evolution

Architectural boundaries, approved/queued runtime designs, atomic transaction
models, and cross-harness runtime ideas across `core/`, `host/`, `plugins/*`,
`imp/`, and `ui/`.

--------------------------------------------------------------------------------

## Architectural Scope & Design Boundary

**`impromptu/` separates a minimal non-LLM event kernel, host contracts,
composable plugins, a thin CLI, and an out-of-process UI/eval plane across six
top-level workspace directories (`core/`, `host/`, `plugins/`, `imp/`, `ui/`,
and `eval/`):**

-   `core/`: Pure, non-LLM async event kernel (`impromptu_core`: `lib.rs`,
    `kernel.rs`, `types.rs`, `emit.rs`) with only six primitives — `Context`
    (typed copy-on-write `Extensions`, `RunDriver`, `ForkHook`, `StateFn` /
    `StatePutFn`), `Event` (`EventQueue`), `Func` (`Input`, `Output`, `FuncFn`
    with `on` `OR` pattern dispatch and deterministic priority ordering),
    `Source`, `emit` (`EmitRouter`, `SchemeRouter`, `EmitStatus`,
    `EmitReceipt`), and fallible `Plugin`. Zero `Model` / `Message` / `Tool` /
    `DoorClass` types, RPC transport, config loader, subprocess wrapper,
    workflow engine, or UI.
-   `host/`: Shared agent host and plugin substrate (`impromptu_host`) owning
    turn/model/tool contracts (`Model`, `ModelSlot`, `Message`, `TurnDirective`,
    `InputHandler`, `Resources`), JSON-RPC 2.0 + MCP wire and additive v1 schema
    lock (`core::rpc`, `core/tests/rpc_schema_v1.json`), layered config loading,
    secret redaction, and `ConfigWatch` (`host::config`), PGID-tracked
    subprocess isolation (`host::process`), `plugin.toml` out-of-process
    discovery, supervision, inline hot-reload, and `RuntimeInspection`
    (`PluginHost`, `PluginBuilder`, `Inproc`, `ExecPlugins` in `host::plugin`),
    and fail-closed `DoorClass` / `ToolPolicy` / `ToolAuthorizer` with resource
    scoping and untrusted-input taint clamping (`host::policy`,
    `policy_resources`).
-   `plugins/<name>/`: Self-contained `impromptu_<name>` open-source plugin
    crates (`compaction`, `cron`, `fs`, `gemini`, `mcp`, `models`, `net`,
    `services`, `shell`, `skills`, `store`, `swarm`, `tape`, `telemetry`, `turn`
    in `plugins/README.md`) exposing plain domain `core::Plugin` structs (zero
    `*Plugin` wrapper structs, zero cross-plugin imports outside helper leaves,
    and zero boilerplate `src/rpc.rs` outside `store`) alongside `plugin.toml`
    out-of-process binaries over `host::rpc`. `Turn` (`plugins/turn/`) executes
    the LLM step loop via `core::RunDriver`.
-   `plugins/store/`: Unified coordination graph and generic ORM `Store`
    (`impl core::Plugin`; tag-native `Node.tags` replacing `Node.kind` and
    absorbing the retired `plugins/tags/` crate, directed `Edge`s, append-only
    `StoreEvent`s, content-addressed blobs, and plugin-owned typed tables via
    `TableSchema` / `StoreRecord`) behind `StoreBackend` (`MemoryBackend`,
    `NoopBackend`, OOP `RpcStoreOpener` / HMAC-authenticated `SharedStoreServer`
    in standalone `impromptu-store`, and opt-in `sqlite` feature gating
    `rusqlite` and `clap` so `default = []` stays zero-SQLite). Provides typed
    `Handle::{Human, Agent, Role, Node}`, atomic `Precondition` / `CommitOp`
    CAS, scoped `StateFn` / `StatePutFn` and `store://` adapters,
    `store.commit.before` / `store.commit.after` hook pipeline with
    `ProtectedWrites` (running identically in-process and in OOP store daemons
    via `ExecPlugins`), handle/tag-filtered push pubsub, scratch commit
    simulation, multi-store `StoreAdapter` / `AttachedStore` / `StoreSlot`,
    `StoreRouter`, and `StoreWatcher` — converging to a strictly domain-free
    substrate as remaining domain helpers relocate to owning plugins.
-   `plugins/swarm/`: Store-free agent spawning (`Spawn`, `SpawnLimits`, PGID
    `process` lifecycle, rolling `agent_reload`, and `turn.error` /
    `loop_breaker.escalate` escalation; `default = []`, zero `rusqlite`) plus
    opt-in `store`-feature symmetric `N`-human + `M`-agent Store coordination
    (`ActorBridge`, `ActorLiveness`, `TaskDag`, `PathLocks`, `ReviewGate`,
    `PoolCaps`, `WakeRouter`, `AttentionCap`, `Swarm` bundle, and OOP
    `impromptu-swarm`), absorbing multi-agent supervision and lifecycle rules
    out of `imp/`.
-   `imp/`: Thin open-source `imp` CLI binary and runtime composer (`impromptu`)
    assembling `core/` + `host/` + `plugins/*` (`run`, `emit`, `serve`, `repl`,
    `ui`, `plugin`, `inspect`, `upgrade`, unified `AgentServices::init`, and
    detached `impromptu-store` / `impromptu-ui` peer daemon helpers — zero
    `rusqlite`, `nix`, embedded supervisor/lifecycle, or UI crate dependency).
-   `ui/` & `ui/tmux/`: Standalone, out-of-process HTTP + SSE Store and Agent
    inspector (`impromptu-ui`: `@imp/*` SDK, zero-dep `<imp-*>` Web Components,
    `ui/layouts/*.tmux` presets and floating widgets, Store-persisted
    `TmuxState`, `SharedWorker` SSE mux, Aux Pane, unified `Inbox`, Runtime
    Inspector, Onboarding, proactive learning, `pet UI`, Command Palette with
    LLM fallback, `[[themes]]` plugins, Selection Bus, strict-CSP `<imp-frame>`
    (`/api/frame/{cap}`) with capability-gated `window.impFrame` (`dispatch` /
    `state`), remote `--auth-token` gating, opt-in hot reload, 1-click `[dev]`
    rebuild, `[upgrade]` / `UpstreamUpdateChecker`, live `TraceDb` SSE turn
    deltas, and separated `Conversation` vs. `Tape` views) above minimal
    domain-free `ui/tmux/` (`EventQueue`, zero `core/` coupling).
-   `eval/`: Generic isolated `tasks × candidates × trials` sparse-grid runner
    (`impromptu_eval` + `eval`). *(Downstream adapters live outside the OSS
    workspace and are tracked separately.)*

-   **No embedded workflow engine or UI inside `core/`**: There is no built-in
    `workflow/` crate, workflow DSL, `workflow` CLI, or UI inside `core/`.
    Workflows sit outside `impromptu/` as plain code or scripts (wrapped in
    skills) composing `imp run` / `Spawn` and `Store` (see
    `specs/workflows.md`), and `ui/` / `ui/tmux/` sit out-of-process as
    symmetric peers alongside `imp` and `impromptu-store`.

-   **Strict OSS purity**: Nothing under `core/`, `host/`, `imp/`, `plugins/`,
    `ui/`, `eval/`, `skills/`, or `specs/` may reference downstream tools,
    private hosts, proprietary RPCs, non-OSS paths, or private symbols
    (`verifiers/doctor.sh` and `verifiers/pre_push_audit.sh` enforce zero
    leakage).

### Core Philosophies: Recursion, Symmetry, Primitives & Composition

Keep `core/` limited to six orthogonal primitives (`Context`, `Event`, `Func`,
`Source`, `emit`, `Plugin`) and compose capabilities and policies via plain
domain `Plugin`s and `Func` rules (no `*Plugin` wrappers and no parallel rule,
guard, or trigger subsystem) rather than bloated mega-agents or special-case
hierarchies:

-   **Recursion**: Top-level `imp run`, spawned subagents (`Spawn`), and remote
    endpoints all execute the same `Context` + `RunDriver` (`Turn`) loop (and
    warm `Context::fork` via `ForkHook`), propagating `trace_id`, deadlines,
    `EmitRouter` routes, and `CancellationToken` with bounded spawn, event, and
    commit depth.
-   **Symmetry**: `EmitRouter` exposes uniform local and remote URI dispatch;
    humans (`human:<id>`) and agents (`agent:<id>`) participate as symmetric
    actors on `Store`; `Plugin`s run identically in-process and out-of-process
    over `host::rpc` (and `Store` commit hooks run identically in-process and in
    standalone `impromptu-store`); and multi-agent swarms emerge symmetrically
    from `Context` + `Store` + `Spawn` with no privileged orchestrator object.

--------------------------------------------------------------------------------

## Approved & Queued Architecture

*Owner-approved runtime architectures queued for implementation (zero policy
leaks into `core/`; capabilities and policies stay decoupled in owning crates).*

1.  **General `Turn` step recovery, `ModelSlot` / `ModelRouter` hot-swap, shared
    `QuotaGuard` marks & spare-quota scheduling (`plugins/turn/`,
    `plugins/models/`, `plugins/gemini/`, `plugins/swarm/`, `host/`)**:
    -   Unify `model.call`, `model.error`, `tool.error`, and `turn.error` in
        `plugins/turn/` under three generic step directives —
        `Retry { after_ms }`, `Park { reason, wake_on, wake_after_ms }`, and
        `Fail` — keeping `core/` untouched and `Turn` swap-free while keeping
        in-memory tape and tool results intact across retries and parked wakes
        (`Park` resumes directly into retrying the suspended step with zero
        duplicate user turns).
    -   Because `Turn` reads `ctx.model()` (`ModelSlot` in `Context.extensions`)
        on every step, a `model.swap` `Func` swaps `ModelSlot(new_model)` via
        `Output.extensions` (persisting session model metadata via `StateFn` and
        waking parked turns) even with a bare `Model` and no router required.
    -   Layer `ModelRouter` (`impl host::Model` in `plugins/models/`) as a
        purely additive combinator for multi-endpoint routing across quota,
        cost, and task policies, in-call `429` failover without pausing `Turn`
        unless all eligible tiers fail, and hedged stream racing via
        `CancellationToken` (while leaf `Model` providers stay stateless
        transports).
    -   Stamp `Message.model` on each assistant turn in `TurnState` / `Tape` so
        provider wire serializers automatically handle cross-model
        thought-signature boundaries on `msg.model != self.id` across
        bare-`Model` `ModelSlot` swaps, `ModelRouter` failover, `Context::fork`,
        and session reloads.
    -   Have `QuotaGuard` (`impl core::Plugin` on `model.{call,error,done}` in
        `plugins/models/`) own shared `quota.mark.*` state in `StateFn` /
        `Store`, budget/usage caps, proactive pre-call `Park` when sibling
        agents mark a pool throttled, post-error `Retry` / `Park` directives,
        and jittered `quota.cleared` recovery; add spare-quota backlog
        scheduling near quota reset windows in `plugins/swarm/`.
2.  **URI-inferred `EmitRouter` actor topology, configurable warm `inproc://`
    forks, ephemeral `Store` & domain-free `plugins/store/` (`core::emit`,
    `plugins/swarm/`, `plugins/store/`, `plugins/net/`, `plugins/tape/`,
    `host/`, `ui/`)**:
    -   Collapse `ActorEndpoint` (`plugins/swarm/src/actors.rs`) and `SpawnMode`
        (`plugins/swarm/src/spawn.rs`) enums into plain URI strings
        (`inproc://`, `proc://`, `stdio://`, `unix://`, `http(s)://`, `ui://`,
        `store://`, `agent://`). Owning plugins register scheme handlers on
        `core::EmitRouter` (`plugins/net/` for `http(s)://`, `plugins/swarm/`
        for `inproc://`, `proc://`, `stdio://`, `unix://`, and `agent://`,
        `plugins/store/` for `store://`, and `ui/` for `ui://`), while `Spawn`
        executes spawnable schemes (`inproc://`, `proc://`) without mode enums
        and external actors join the same `Store` with zero local process
        supervision.
    -   Make `inproc://` actor options explicitly specifiable per spawn with
        sensible defaults: `lifetime` (`parent_scoped` via child
        `CancellationToken` default | `detached`), `fork_mode` (`warm` via
        `Context::fork` and `ForkHook` default | `cold`), `state_mode`
        (`shared_inproc` `Arc<Store>` / `Model` / quota state default | `rpc`),
        `workspace` (`inherit` default | `worktree` / `clone`), and
        `role`-scoped tool stripping.
    -   Default to a zero-setup ephemeral `Store` (`:memory:` or auto-temp
        `store.db`) when unconfigured, and ignore `@mention` tokens inside
        Markdown code blocks in `WakeRouter`.
    -   Relocate remaining domain modules and defaults out of `plugins/store/`
        (actors, conversation and steer helpers, dependency-cycle and readiness
        rules, external source connectors, UI widget and plugin-registry
        schemas, node/tag dedup merges, and domain-specific `ProtectedWrites` /
        spawn-role defaults) into owning crates (`plugins/swarm/`,
        `plugins/tape/`, `host/`, `ui/`, and out-of-tree adapter plugins) so
        `Store` stays strictly domain-free (`Node`, `Edge`, `StoreEvent`,
        `Precondition` / `CommitOp` CAS, `StateFn`, `StoreWatcher`, generic ORM
        tables, and generic principal/HMAC/ACL enforcement).
3.  **Standalone non-prescriptive `plugins/workspace/` (`plugins/workspace/`,
    `plugins/swarm/`)**:
    -   Create `plugins/workspace/` (`Workspace` implementing `core::Plugin`)
        with a pluggable `WorkspaceBackend` trait (`GitWorktree` and `TempDir`
        in-tree, with additional VCS backends supplied by out-of-tree plugins)
        and generic workspace lifecycle tools (`create` / `fork`, `list`,
        `diff`, `sync`, `merge`, and `gc` refusing dirty deletion unless
        `force: true`).
    -   Decouple workspace management from `Spawn` so single-agent, CLI, and
        multi-agent runs invoke it on equal footing and `plugins/swarm/` calls
        `WorkspaceBackend` optionally — with zero prescriptive auto-isolation or
        forced merge rules (the model/agent chooses whether to inherit `cwd`,
        fork a workspace, sync, or merge).
4.  **In-turn `advisor` consultation tool & branch-local cache-sticky
    virtual-model state (`plugins/models/`, `plugins/tape/`)**:
    -   Add a mid-turn `advisor` consultation tool enabling a fast/cheap
        executor model to query a stronger advisor model with current
        `TurnState` message and tool context without mutating `ModelSlot` or
        losing turn-loop state.
    -   Layer branch-local virtual-model router state onto `ModelRouter` with
        `(session, branch)`-keyed `StateFn` persistence in `plugins/tape/` /
        `Store`, separating logical model selection on the session tape from
        per-message physical dispatch using cache-sticky routing reasons (`user`
        | `continuation` | `retry` | `direct`) that survive `Context::fork`
        (`/fork`) and `--resume`, with zero `core/` changes.

--------------------------------------------------------------------------------

## Requires Human Thinking (Runtime, Packaging & Harness Ideas)

*Human-gated — do not start automatically without owner direction.*

### Runtime, Unbundling & Packaging

-   **`[P1]` Zero-downtime runtime live-swap**: `--standby` boot, health probe,
    `lameduck` inbox cursor flush, atomic routing-version flip with
    auto-rollback, in-flight turn drain, and in-place `execv` self-replacement.
-   **`[P1]` Remaining OOP compile-time plugin unbundling (`imp/`, `ui/`)**:
    `imp/` and `ui/` are already free of `rusqlite` (`impromptu_store` with
    `default = []`) and `imp/` has dropped compile-time `telemetry`, `tape`,
    `net`, and `models` dependencies; decide how far to unbundle remaining
    direct plugin dependencies (`impromptu_services`, `impromptu_store`,
    `impromptu_swarm`, and `impromptu_turn` in `imp/`, plus `models`,
    `services`, `skills`, `store`, and `telemetry` in `ui/`) onto pure
    `[plugins]` `host::rpc` configuration (including streaming `store/watch` and
    `impromptu-turn`).
-   **`[P2]` Automated release-channel packaging (`imp/`, `plugins/services/`,
    `ui/`)**: Package versioned prebuilt release artifacts and channel manifests
    to feed the shipped `[upgrade]` / `AutoUpdateRunner` pipeline.
-   **`[P2]` Content-addressed CoW workspaces, `snapshot_session` transcript
    rewind/branching & VFS read-set build caching**: Instant file and transcript
    branching/rewind (`branch` / `diff` / `sync`) plus automatic VFS-traced
    incremental builds caching object artifacts in content-addressed storage
    without manual build-file edits.
-   **`[P2]` Single-source schema IDL & cross-peer trace federation**: One
    schema definition reflecting into binary/wire RPCs, WAL/snapshot storage,
    and LLM tool declarations, paired with federated cross-peer trace inspection
    (`All|Agents|Process|LLM`).

### Open Abstraction-Tension Forks (Runtime & Steering)

-   **`[P1]` Ephemeral progress activities vs. append-only `Store` log**
    *(Source: Linear `ephemeral: true` `AgentActivity`)*: Auto-replacing live
    `thought` and `action` progress items keep timelines uncluttered, but
    mutating or deleting them fights `Store`'s append-only `events` sequence
    log. Decide whether to keep `Store` strictly durable and emit ephemeral
    progress only as transient `core::Event`s streamed over SSE (never persisted
    to `Store`), or model replaceable ephemeral records in `Store`.
-   **`[P1]` Zero-LLM procedural graph localization & hidden `<system-reminder>`
    steering** *(Sources: Rust swarm harness procedural workflow graphs; Mastra
    `<system-reminder>` and `errorProcessors`)*: Matching called tool names
    against a `(procedure, Next|Requires|Alternative|Loop, procedure)` graph
    with `done_when` postconditions injects only the active node and 1-hop
    guidance with zero extra LLM call, while persisted-but-hidden
    (KV-cache-stable) or single-turn `transient: true` `<system-reminder>`
    injections and pipeline `errorProcessors` steer budgets and provider-error
    recovery without polluting visible transcripts. Decide whether to implement
    these strictly via `state_patch` / `TurnDirective` in `plugins/skills/` and
    `plugins/turn/` `Func`s, or avoid automatic mid-turn prompt injection in
    favor of explicit skill loading.

### Atomic Multi-Event Transactions

-   **`[P0]` Atomic multi-event transactions across `core/` and `Store`**:
    `Store::commit` runs `Precondition`s and multi-op `CommitOp` batches
    atomically with `store.commit.before` read-recording / write-overlay
    `StateFn` checks and post-commit `store.commit.after` replay
    (`plugins/store/src/hooks.rs`), whereas `core/` pops one `Event` at a time
    from `EventQueue` (`BTreeMap` priority/sequence order) and
    `Context::dispatch_event` eagerly calls `apply_output` after each matching
    `Func` — allowing partial single-event mutation if a later `Func` errors,
    interleaving across separate queued events, and no multi-event rollback:
    -   *Case A — Shared durable multi-mutation (`Store::commit`)*: Shipped in
        `plugins/store/src/hooks.rs` (atomic CAS `Precondition`s, multi-op
        `CommitOp`s, `store.commit.before` read-recorded CAS checks and folded
        `state_patch` writes, and monotonic post-commit `store.commit.after`
        outbox with `store.commit.apply` follow-up commits).
    -   *Case B — Temporal cross-event correlation (`A` then `B`, optionally
        without `C`)*: Hold no open locks across arrivals and keep CEP
        `AND`/`NOT` combinators out of `core/`; one stateful `Func` subscribing
        (`OR`) to the relevant events plus `cron.tick` stages correlation state
        with an `expires_at_ms` TTL via `StateFn`, clears staged state on `C` or
        TTL expiry, and atomically clears staged state plus emits on completion
        (guarded by version CAS for at-most-once firing).
    -   *Case C — Co-emitted back-to-back batch (`[e1, e2, ...]`, all-or-nothing
        in `core/`)*: Compare **`C0`** (single-event overlay `StateFn`, additive
        extension merge, and buffered `emit` across all matching `Func`s on one
        event with a single `state_put` flush on all-`Ok`, using composite
        domain `Event`s for multi-step units; zero new types) against **`C1`**
        (opt-in bounded `dispatch_batch(&[Event])` +
        `Output::with_emit_batch(Vec<Event>)` running un-interleaved over a
        shared overlay and flushing merged `state_patch` via one `state_put` /
        `Store::commit` iff all `Func`s succeed, discarding all buffered deltas
        on any `Func`, `state_put`, or cancel error so independent plugins
        compose unchanged), rejecting ordering-only enqueue without rollback and
        two-phase/compensating rollback closures on `Func`. Enforce a hard
        **transactional outbox boundary**: `core/` only rolls back buffered
        state, extensions, and emits (never external filesystem, HTTP, or
        subprocess I/O), rejects direct external `emit` mid-batch under `C1` in
        favor of `Output.emit`, and defers irreversible `OneWay` actions to
        post-commit / `.after` events with idempotency keys and explicit domain
        compensation where required.
    -   *Open design questions*: (1) Land `C0` single-event atomic overlay first
        to close partial-dispatch mutations on mid-event `Func` failure? (2)
        Ship `C0` + Case B patterns first and keep `C1` parked until a
        non-`Store` multi-plugin atomic batch requires it, or add opt-in `C1`
        (`dispatch_batch` + `with_emit_batch`) to `core/` immediately? (3) If
        `C1` lands, return `Err(BatchError { index, event_kind, func, reason })`
        from `dispatch_batch` and emit `trace.batch_aborted` outside the
        rolled-back overlay when a queued batch aborts?

### Cross-Harness Research Ideas

-   **`[P1]` Deterministic compaction `Receipts`, non-destructive skeleton
    compaction & staged memory/prompt consolidation** *(Sources: Rust swarm
    harness; OpenAI Codex `memories`; Claude Code `/doctor prompt-audit`)*:
    Insert non-destructive compaction boundary turns that preserve genuine
    user-typed prompts (distinguished from synthetic user-role injections),
    explicit notes, and active todos while keeping pre-boundary turns searchable
    and rewindable, paired with deterministic regex-extracted `Receipts` tables
    (change, issue, test-run, artifact, commit-hash, UUID, and file-path IDs) so
    LLM summaries never mangle exact references; combine with transactional
    `/dream` offline trajectory mining into a staging directory (`diff` /
    `accept` / `discard`), git-diff-driven Phase-2 memory consolidation that
    audits workspace deltas instead of full blobs, automated prompt/skill audits
    flagging stale or contradicting instructions, and 3-way hash drift tracking
    on forked skills (`plugins/compaction/`, `plugins/skills/`).
-   **`[P1]` Adaptive `auto:N` tool-schema deferral, batch/denial lifecycle
    hooks & turn critical-path probes** *(Sources: Claude Code tool search and
    hooks; Pi BM25 `searchTools`; Rust swarm harness; OpenAI Codex
    `MilestoneWatches`)*: Defer non-core MCP and plugin tool schemas behind
    on-demand search (e.g., BM25 lookup with `alwaysLoad` pins) once tool
    definitions exceed a configurable `auto:N` context-budget threshold
    (`plugins/mcp/`, `plugins/turn/`); explore subcommand-filtered lifecycle
    hooks (`if` matchers, `PostToolBatch` running once after a parallel tool
    batch, `PermissionDenied` with `retry: true`, `PreSkillShellCommand`, and
    `FileChanged`), bounded-parallel read-tool waves with grace-period
    cancellation polling, and lock-free `MilestoneWatches` cutoffs measuring
    exact time-to-first-text and tool dispatch.
-   **`[P1]` Derived session states, symmetric typed signals & atomic plan
    updates** *(Sources: Linear Agent API; Claude Code cross-session idle watch;
    Mastra durable streams)*: Derive visible session states (`pending`,
    `active`, `error`, `awaitingInput`, `complete`, `stale` with initial-ack and
    recoverable-stale SLAs) directly from an immutable semantic activity log
    instead of mutable comments or manual status toggles; support symmetric
    typed signals (`stop` immediate zero-side-effect halt with closing
    response/error, ephemeral user-targeted `auth` prompts auto-dismissed on
    resume, and structured `select` prompts that always allow free-text
    override), whole-array atomic `plan` replacement with ranked repository
    suggestions, one-shot cross-session idle/exit watches, and run-scoped
    numbered stream-chunk replay for reconnecting clients.
-   **`[P2]` Dual-view structured tool outputs** *(Source: Pi)*: Return typed
    structured envelopes (`output`, `truncated`, `full_output_path`,
    `exit_code`, `wall_time_seconds`) to runtime callers, verifiers, and
    renderers alongside compact model-facing text — keeping context lean without
    reintroducing an embedded code-mode scripting VM.
-   **`[P2]` Workspace `Spotlight` hot-swap, per-workspace port blocks &
    selective worktree seeding** *(Sources: Conductor; Claude Code
    `WorktreeCreate` / `WorktreeRemove` and `.worktreeinclude`)*: Optional
    extensions atop `plugins/workspace/`: checkpointed one-way worktree-to-root
    `Spotlight` syncing so heavy singletons (build daemons, container stacks,
    single-port databases, hot-reload dev servers) stay warm in the repo root
    across parallel agent worktrees, deterministic per-workspace port-range
    blocks with exclusive forwarding toggles, stacked-PR tracking with
    auto-recovery when lower rungs merge, and declarative `WorktreeCreate` /
    `WorktreeRemove` hooks plus `.worktreeinclude` selective cache/config
    seeding.

*(Verification-chain and trust-focused cross-harness items live in
[`trust.md`](trust.md); benchmark/eval items live in [`evals.md`](evals.md).)*
