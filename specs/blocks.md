---
title: Unified Blocks, Paradigms & Interactive UI
status: review
summary: Peer-actor blocks, negotiated UI paradigms, widgets, and UX backlog.
updated: 2026-12-30
---

# Unified Blocks, Paradigms & Interactive UI

> **Architecture note (2026-12-30):** Following the Option B cutover
> ([`service-topology.md`](service-topology.md)), `clients/web/src/` is now a stateless
> static PWA host (`clients/web/src/static_host.rs`, `ui_plugin_dep_count = 0`) and
> Store HTTP/SSE lives in `state/http/src/` (wired by
> `imp/src/store_server.rs`); all LOC caps/ratchets (including
> `ui_domain_api_loc`) are removed. Citations below to
> `clients/web/src/{server,sse,api*,mvp_*,*_rpc}.rs` reflect the pre-cutover snapshot.

Clean-room architecture, protocol, security, and UX specification unifying
Impromptu's glanceable widgets, Workbench panes, inline chat embeds, MCP Apps,
and headless watcher/aggregator objects into one **Block** model — with **zero
edits or new primitives in `core/` or `imp/`**. This specification absorbs and
supersedes the earlier standalone widgets and interactive UI draft, retaining
the Product Bar, the four-state widget trust loop, and the full human-gated UX
backlog.

Status: **Review** — design specification awaiting review and sign-off on the
open decisions in §10.1. All new `TypedNode`s, `TypedEdge`s, RPC methods, HTTP
routes, manifest tables, and tools marked below are **proposed**; no runtime
code ships with this spec.

Pair with `clients/web/SPEC.md`, [`workbench.md`](workbench.md),
[`ui-roadmap.md`](ui-roadmap.md), [`visual-style.md`](visual-style.md),
[`store.md`](store.md), [`agent-types.md`](agent-types.md),
[`concentric-trust-rings.md`](concentric-trust-rings.md),
[`tool-access.md`](tool-access.md), [`trust.md`](trust.md),
[`reliability.md`](reliability.md), [`offline.md`](offline.md),
[`mobile-native.md`](mobile-native.md),
[`app-host-contract.md`](app-host-contract.md),
[`self-hosting-tiers.md`](self-hosting-tiers.md),
[`diff-mode.md`](diff-mode.md), and [`evals.md`](evals.md).

--------------------------------------------------------------------------------

## 1. Thesis, Product Bar & Non-Goals

### 1.1 Executive Summary

1.  **The human is a peer actor, and the UI is the human's bidirectional API.**
    In Impromptu, `human:<id>` and `agent:<id>` are already peer principals on
    one event, RPC, and `Store` graph. They share one coordination mechanism and
    differ in **native transducer** (JSON-RPC/tool schemas vs. visual, spatial,
    touch, keyboard, voice, and semantic-text surfaces) and in **deliberately
    asymmetric authority and provenance** (`TenancyMode`, `PrincipalRole`,
    `InstructionProvenance`, the Tier 3 owner-only ceiling, and `isTrusted`
    human input). Different humans — and one human across devices, roles,
    modalities, and offline states — expose different APIs. The UI a human
    mounts is not merely output *to* that human; it defines that human's
    callable, schema-typed, privacy- and attention-gated API *to* agents
    (`ActorInterface`, §4.4).
2.  **One microkernel substrate, not two.** Impromptu eliminated the monolithic
    agent harness via `imp = core + plugins`: an LLM-free six-primitive kernel,
    one typed wire (`core::rpc` v1), and one domain-free `Store`. Even `Turn` is
    a `Plugin` plus `RunDriver` (`packages/turn/src/lib.rs`). The UI layer
    already ships a domain-free rendering engine
    (`ui/theme -> ui/core -> ui/components`), yet its workbench plane remains
    hardcoded and client-centric (`packages/workbench/ui/shell.ts`). Blocks
    apply
    the exact same microkernel pattern to the UI plane without inventing a
    second runtime or giving first-party blocks private APIs.
3.  **What a Block is (and how it absorbs widgets).** A **Block** is a durable,
    instance-addressed, capability-bounded reactive object — and shared,
    stateful actor transducer — contributed by a `Plugin` (or a zero-code
    declarative spec bundle). Its identity and canonical state live in `Store`
    as a `TypedNode`, its behavior speaks `core::rpc` v1 and typed `Event`s, it
    serves `0..M` agents headlessly with **`0` open UI clients**, and it
    attaches to **`0..N` simultaneous per-human `ViewAttachment`s** via
    bilaterally negotiated UI paradigms. A **widget** is simply a Block in a
    compact or glanceable placement (`inline`, `sm`/`md`/`lg`, `glance`)
    speaking `imp.view@1` with a 1-source default, 0-token Store/SSE refresh,
    and the four-state trust loop (§3.4, §6.2).
4.  **Four architectural pillars.** *(a)* **Bilateral negotiated paradigms**
    (§3): six-axis interaction protocols filtered fail-closed by the server and
    negotiated independently per `ViewAttachment` with `HumanSurfaceProfile` and
    `RendererProfile`. *(b)* **Four typed, host-mediated surfaces** (§4):
    `block <-> host`, `block <-> client`, `block <-> block`, and
    `block <-> agent` / `agent <-> human`. *(c)* **Clean identity, state, and
    lifecycle** (§5): four-level identity, four-way state separation,
    `owns_trigger` cron reaping, non-blanking double-buffered reload with
    last-known-good (LKG) recovery, and personal/shared revisioned workbenches.
    *(d)* **Trust, doors, and offline continuity** (§6): strict two-tier browser
    isolation mapped to concentric trust rings, three-variant `DoorClass`,
    capability-widening diffs, `ProofReceipt`, `imp-ui-v2` IndexedDB (IDB)
    read-through, causal outbox, and fail-closed `E_OFFLINE_ONE_WAY`.
5.  **Zero `core/` or `imp/` edits and strict budget discipline.** Every runtime
    mechanism composes existing `core/` and `state/store/` seams (§2.4).
    Updating `imp ui` CLI scaffolding after retiring `/widget_frame` is the sole
    optional follow-up, isolated to a separate owner-approved PR/CL
    (`IMPROMPTU_OWNER_APPROVED_CORE=1`). Because at audit `@imp/core` had `39 B`
    of gzip headroom, `state.js` had `17 B`, and `clients/web/dist/llms.txt` had `206 B`
    (§2.6), block orchestration lives in `packages/services/`, `clients/web/src/`, and
    `packages/workbench/ui/`, and live discovery uses authenticated endpoints
    instead of inflating `clients/web/dist/llms.txt`.

### 1.2 Product Bar (Revealed Preferences)

Every user-facing surface across `imp/`, `clients/web/`, and plugin-contributed Blocks is
held to three non-negotiable product standards:

1.  **Fast:** Everything must be fast — low-latency responses, instant local/UI
    feedback, sub-second reloads, and zero sluggish paths.
2.  **Favorite UI Feature & Polish (must include `pet UI`):** Looks great
    everywhere with crisp visual craft (typography, spacing, cohesive themes,
    smooth transitions) and signature, genuinely delightful UI interactions —
    with **`pet UI`** shipped as a flagship favorite UI feature
    (`swarm.agents_pet` in `packages/swarm/ui/agents_pet.{ts,css}` and
    `packages/swarm/plugin.toml`, succeeding retired `ui/widgets/pet/`; see
    [`workbench.md`](workbench.md) §5.5).
3.  **Intuitive & Unambiguous Feedback:** Zero hunting for controls and zero
    wondering how an action works or whether it succeeded — clear affordances,
    predictable navigation, and immediate, unmistakable state confirmation.

### 1.3 Non-Goals & Scope Boundaries

-   **No new `core/` primitives or second scripting VM:** No embedded Lua/Wasm
    UI host, no Web Worker virtual-DOM polyfill, and no new `core/` domain
    types.
-   **No terminal-grid-first UI or single-owner resize/theme:** Semantic,
    independently reflowing paradigms are primary; lease-based geometry applies
    only to stateful POSIX PTY streams (`imp.stream.pty@1`, M4).
-   **No middle "granted same-origin" browser tier:** Browser execution stays
    strictly two-tier (`first-party` vs. `sandboxed`, `clients/web/SPEC.md`).
-   **No nested window managers or direct peer sockets:** Blocks never embed
    internal split-pane managers, never nest `<imp-frame>` inside `<imp-frame>`,
    and never open direct sockets to clients or sibling blocks.
-   **No proprietary dependencies or third-party app storefront:** All wire
    contracts derive from Impromptu's existing primitives and open standards
    (§2.5). Mobile companions stay free of central plugin catalogs
    ([`mobile-native.md`](mobile-native.md)).
-   **No flattening of human authority or privacy:** Peer-actor symmetry never
    grants agents Tier 3 authority, never lets one human impersonate another,
    and never exposes raw assistive-technology (AT) or disability diagnostics.

--------------------------------------------------------------------------------

## 2. Actor Symmetry, Kernel Isomorphism & Baseline

### 2.1 Foundational Axiom: Human as Peer Actor & UI as Bidirectional API

Impromptu does not split into an "agent world" with a bolted-on GUI viewer. It
runs **one** coordination graph populated by `N` human actors (`human:<id>`) and
`M` software actors (`agent:<id>`). Just as an external daemon joins via
`actor-v1` ([`agent-types.md`](agent-types.md) §2.2) and an LLM joins through
`Turn` + `Model` (`model/complete`, `tools/*`), a human joins as a
**zero-supervision external actor** whose native transducer is their set of
attached UI surfaces plus their durable `Inbox` when detached. A **Block** sits
symmetrically between them, projecting one canonical `Store` state into each
actor's negotiated paradigm and accepting typed intents back.

```text
agent:worker-1 <-- tools/*, core::rpc, StoreEvent --+
agent:reviewer <-- (agent://<id>, headless)         |-> [ BlockInstance ]
                                                    |   (Store TypedNode)
human:alice    <-- imp.module@1 / pty (desktop)  ---+   + Host (core/, RBAC,
human:bob      <-- imp.view@1 (mobile touch)     ---+     EmitRouter, Inbox,
human:carol    <-- imp.markdown@1 + voice (AT)   ---+     ToolPolicy,
               (human://<id>, ui://human:<id>,            AttentionCap)
                ActorInterface: durable Inbox + live surfaces)
```

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Actor Dimension | Software Actor (`agent:<id>`) | Human Actor (`human:<id>`) | Symmetry / Boundary |
|---|---|---|---|
| **Identity & graph node** | `Handle::Agent`, `Actor` node `agent:<id>` (`packages/swarm/src/actors.rs`), `ActorHandleKind::Agent` (`state/store/src/orm.rs`) | `Handle::Human`, `Actor` node `human:<id>`, `ActorHandleKind::Human`, `is_actor_principal` (`state/store/src/backend.rs`) | **Symmetric** (same `Node` and edge kinds). |
| **Logical address & endpoint** | `agent://<id>` (`AGENT_SCHEME`, `packages/swarm/src/spawn/mod.rs`) -> `inproc://`, `proc://`, `stdio://`, `unix://`, `http(s)://` | `human://<id>` (`HUMAN_SCHEME`, `packages/swarm/src/actor_bridge/{mod,relay}.rs`) & `ui://human:<id>` (`ui_emit_func`, `clients/web/src/lib.rs`) -> `ActorBody.endpoints` | **Symmetric** over `EmitRouter`. |
| **Native transducer** | `Model` (`model/complete`), JSON-Schema `tools/*`, `actor-v1` NDJSON/HTTP | Negotiated UI paradigms (visual/spatial, touch, keyboard, ARIA/AT, `Speech2Text`/`TranscribeBackend`, `ImpHost`, OS widgets) | **Dual** (both speak bilateral contracts). |
| **Outbound API** *(actor acts)* | `block_call`, `Store` commits, `emit`, `store_reply` | `CommandSpec` / `dispatch()`, `blocks/call`, `OutboxEntry`, `store_reply`, `isTrusted` confirms, `Inbox` replies | **Symmetric** typed intents via `DoorClass`. |
| **Inbound API** *(others call actor)* | `agent_send`, `steer`, `Event`, `rpc/methods` | `ActorInterface`: typed `ui/prompt` / `get_input`, `BlockKind.affordances[]`, `OneWay`/AoD gates, `digest`, `human://<id>` | **Symmetric** — the mounted UI is the human's callable API (§4.4). |
| **Discovery descriptor** | `rpc/methods`, `tools/list`, `ActorBody.spec`, `tool_search` | Host-derived `GET /api/actors/{principal}/interface` (durable `Inbox` + live `ViewAttachment`s, filtered by RBAC & `privacy_policy`) | **Dual** (never exposed pre-auth). |
| **Async wait, park & wake** | `waiting:agent:<id>`, `turn.parked` / `TurnParkedPayload` (`packages/turn/src/contract.rs`), `store/watch` | `waiting:human:<id>` (`wait.opened`/`wait.resolved`, `packages/swarm/src/waiting.rs`), `Inbox` + SSE + E2EE/`wake` push ([`mobile-native.md`](mobile-native.md)) | **Symmetric** (`0`-token caller park). |
| **Liveness & scarce budget** | `heartbeat_ms`, `offline`; token/model quota and rate limits | Principal-keyed `PresenceLease` (coarse `active \| idle \| away \| offline \| dnd`); **human attention** (`AttentionCap`, `packages/swarm/src/attention_cap.rs`, `interrupt_class`) | **Dual** (attention is budgeted, not free). |
| **Authority, provenance & consent** | `PrincipalRole::Agent`; `InstructionProvenance::UntrustedData` when initiating; no Tier 3; cannot forge `isTrusted` | `TenancyMode::{SingleUser,MultiUser}`, `Owner` -> `Directive`, `Member` -> `Request`, unknown/`Guest` -> `UntrustedData` (`packages/services/src/rbac.rs`); Tier 3 owner-only; `isTrusted` + `350 ms`; `E_HUMAN_ACTIVE` | **Deliberately asymmetric** (human vs. agent *and* human vs. human). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Three governing rules follow from this axiom:

1.  **Symmetric mechanism, asymmetric authority:** Sharing one `Block`, `Event`,
    `Store`, and `waiting:*` substrate removes special-case "UI-only" plumbing
    without ever flattening trust. An agent cannot exercise Tier 3 authority,
    edit a human's `HumanSurfaceProfile`, or answer a human's prompt via
    `ui.act`. Equally, in `MultiUser` mode, `human:bob` (`Member`, `Request`)
    cannot silently resolve `human:alice`'s (`Owner`, `Directive`) approval.
2.  **No monolithic "the human" or "the UI":** Every human-facing seam is
    parameterized by `(principal, attachment)`, never a global singleton user.
    Different humans — and one human moving between desktop, phone, voice, a
    `ReadOnly` tablet, and offline — negotiate distinct APIs via
    `HumanSurfaceProfile` + `RendererProfile` (§3.2–§3.3).
3.  **Bidirectional, capability-negotiated human calls:** Agents neither assume
    every human speaks only free text nor assume a desktop canvas is open. They
    discover and call the typed affordances a human's UI actually exposes, with
    deterministic fallback or async `Inbox` parking when a surface is absent,
    incapable, or busy (§4.4).

### 2.2 UI ↔ Six-Primitive Kernel Isomorphism

Both the agentic layer and the UI block layer instantiate one microkernel: a
small, domain-free host multiplexing self-describing, replaceable plugins over
typed events, typed RPC, and durable shared state, with zero private APIs for
first-party units.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Kernel / Substrate Primitive | UI Block Layer Counterpart | Relationship |
|---|---|---|
| **`Context`** (`core/src/lib.rs`: `funcs`, `sources`, `extensions`, `cancel`, `seq`, `state_fn`/`state_put`, `emit_router`) | **Server:** `EntityScope::Store` host context + per-`BlockInstance` scope (`instance_id`, `params`, `state`, `cancel`). **Client:** `BlockContext` extending `WidgetContext` (`clients/web/core/widgets.ts`). | **Isomorphic.** `Context::install` atomic rollback mirrors atomic block mount; `CancellationToken` mirrors `AbortSignal`. |
| **`Event`** (`core/src/types.rs`: `kind`, `payload`, `priority`, `meta`) | `block.created`, `block.selection_changed`, `block.catalog_changed`, `block.error`, `input.requested`, `StoreEvent` (`state/store/src/backend.rs`), and client `imp-*` `CustomEvent`s / `UiPatch`es. | **Same type** on server; projected over SSE and `MessageChannel` to clients. |
| **`Func`** (`core/src/lib.rs`: `Input -> Output { value, emit, state_patch }`) | **Server:** block methods, `blocks/open_probe`, policy hooks (`store.commit.before`, `ToolPolicy`), `block_*` tools. **Client:** `CommandSpec` (`clients/web/core/dispatch.ts`) & `DeclarativeCommand` (`clients/web/core/mount.ts`). | **Isomorphic.** C0-atomic write-before-emit (`dispatch_event_with`, `core/src/kernel.rs`) mirrors `Store` CAS commit before SSE emit and `UiPatch` `doc.commit`. |
| **`Source`** (`core/src/lib.rs`: `EventQueue` + `CancellationToken`) | `StoreWatcher` / SSE subscriptions, `packages/fs` `fs.changed`, `CronTriggerNode` pollers, `PluginBuilder::source` (`core/src/plugin/builder.rs`), and client DOM/pointer/keyboard/gesture listeners. | **Same primitive** on server; bound to `BlockInstance` lifecycle (auto-sleep unviewed, auto-reap on close). |
| **`emit`** (`core/src/emit.rs`: `EmitRouter` / `SchemeRouter<Func>`, `DEFAULT_MAX_EVENT_DEPTH = 16`) | Outbound routing to `block://<instance_id>`, `agent://<principal>`, `human://<id>`, `store://`, `ui://<target>` / `ui://human:<id>`, plus `blocks/request_open` and client `dispatch()`. | **Same primitive.** `block://` registers on `EmitRouter` without touching `core/` and avoids colliding with MCP Apps `ui://` resource URIs. |
| **`Plugin`** (`core/src/lib.rs`) + `[[groups]]` (`PluginGroupKind`, `core/src/contracts.rs`) | Block **provider** (`plugin.toml` + `[[ui.blocks]]`). One plugin contributes `0..N` `BlockKind`s alongside `[[tools]]` and `[[skills]]`; capability and policy groups stay decoupled. | **Identical unit.** A Block is a *contribution* of a `Plugin` (or zero-code `local` bundle), never a sibling of `Plugin`. |
| **`RunDriver`** (`core/src/lib.rs`; `Turn` in `packages/turn/src/lib.rs`) | `BlockHost` / `Workbench` (and client `createState` + `clients/web/core/queue.ts` rAF loop). | **Structural dual.** Neither belongs in `core/`. |
| **`Model` / `model/complete` + `tools/*`** (`packages/turn/src/turn/model.rs`) | **UI Paradigm** (`imp.module@1`, `imp.frame@1`, `mcp.app@2026-01-26`, `imp.doc@1`, `imp.view@1`, `imp.markdown@1`, `imp.stream.{pty,bytes}@1`). | **Structural dual.** Bilateral versioned contract; `core::rpc` + JSON Schema is the "zeroth" (headless) paradigm for agents. |
| **`Actor` & `waiting:<target>`** (`actors.rs`, `waiting.rs`, `contract.rs`) | `human:<id>` + `HumanSurfaceProfile` + host-derived `ActorInterface` (dual of `rpc/methods` / `tools/list`); `waiting:human:<id>` paired with `Inbox` and `turn.parked`. | **Same actor graph.** Zero new actor primitive. |
| **`core::rpc` v1** (`core/src/rpc/{mod,schema}.rs`, `InprocFactory`, `HostRpcRegistrar`) | `blocks/*` control plane (1P in-proc and 3P out-of-process share one wire), `blocks/render` streaming (`done: false`), reverse RPCs (`blocks/state_patch`, `blocks/request_open`, `ui/prompt`), `rpc/methods`, `rpc/cancel`. | **Same protocol**, reusing `MethodSpec`, `validate_json_schema`, and `check_schema_compatible`. |
| **Typed `Store`** (`state/store/`, [`store.md`](store.md)) | `block`, `workbench`, and `actor_profile` `TypedNode`s; `placed_in`, `opened_from`, `owns_trigger`, `follows_selection`, `aggregates`, `derived_from` `TypedEdge`s; CAS `version`; `op_dedupe`; `ProtectedWrites`; `*scratch*`. | **Same substrate.** Zero new domain files in `state/store/src/`. |
| **`Tape`** (`packages/tape/`) | Execution traces, `block.error` / friction telemetry, repair-turn diagnostics, and replay — never mixed into `block.state` or chat nodes ([`app-host-contract.md`](app-host-contract.md) §4). | **Same separation.** |
| **`core::stack`** (`[[stack]]`, `core/src/stack.rs`) | Layered `base -> org -> user` block manifests, layouts, themes, and opener overrides delivered server-side with zero mobile app rebuild ([`mobile-native.md`](mobile-native.md)). | **Same mechanism.** |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 2.3 Six Distinct Human-Facing Transducer Concerns

Just as tokenization, compaction, and retry/backoff are the physics of
LLM-facing transducers (kept in `packages/{turn,compaction,models}/`, never in
`core/`), six concerns are the physics of **human-facing transducers**. They
belong strictly in `clients/web/`, `packages/workbench/`, and `clients/mobile/`:

1.  **Spatial composition & responsive layout:** Bounded 2D + z-order splits,
    tabs, drawers, `nav-stack`, anchored/free floats (`MAX_FREE_FLOATS = 3`),
    `safeWorkRect` / `--imp-inset-kb`, `sm`/`md`/`lg` slots,
    `PerTierLayoutDeltas`, and zero-reparent DOM preservation (`moveBefore` /
    `withReparentGuard` + CSS-grid parking so `<imp-frame>` iframes never reload
    across breakpoints; [`workbench.md`](workbench.md)).
2.  **Multi-human, multi-client view fan-out:** A `core::Context` runs a
    single-lane loop, whereas one `BlockInstance` fans out to `0..N` concurrent
    `ViewAttachment`s, each holding its own `principal`, `PrincipalRole`,
    `DeviceScope`, `HumanSurfaceProfile`, negotiated paradigm, viewport,
    `ResolvedTheme` (`scheme`, `contrast`, `density`, `textScale`,
    `motionScale`, `reducedMotion`, `forcedColors`), text direction, scroll
    anchor, and active tab.
3.  **Frame-budgeted & binary streams:** `core::Event` and `StoreEvent` are
    discrete JSON (and `StoreEvent` is durably logged). UI needs `16.6 ms` (60
    fps) `P0/P1/P2` rAF scheduling (`clients/web/core/queue.ts`), glitch-free push-pull
    signals (`clients/web/core/reactive.ts`), double-buffered atomic commits
    (`doc.commit`), decimation/coalescing, and — for terminals or `> 2 MiB`
    payloads — backpressured raw binary streams with byte-lag cutoffs outside
    NDJSON `StoreEvent`s and `/api/events` SSE.
4.  **Human input, focus, gesture, IME & accessibility:** The 7-layer
    `FocusLayer` stack
    (`base | pane | float | popover | drawer | modal | confirm`,
    `clients/web/core/focus.ts`), `CloseWatcher`, RTL roving focus, `F6`/`Escape` iframe
    escape, IME/`229` composition, swipe-back arbitration, `isTrusted` +
    `350 ms` `<imp-confirm-gate>` anti-clickjacking, `E_HUMAN_ACTIVE`
    (`3,000 ms`) human-priority lock + `Mod+Period` agent stop, `expectEpoch`
    TOCTOU guards, semantic DOM/ARIA/VoiceOver/AT-SPI, `>= 44 px` coarse
    targets, and WCAG 2.2 AA/AAA + APCA + CVD contrast.
5.  **Optimistic offline state & three-stratum reconciliation:** Disconnected
    clients render immediately from
    `remote@last_seq | pending | local.{transient,persisted,url}`
    (`clients/web/core/state.ts`), cold-boot via `/sw.js` or iOS `WKWebView`
    `.returnCacheDataDontLoad`, persist a causal `OutboxEntry` DAG in
    `imp-ui-v2` IDB, run 3-way disjoint auto-rebase, surface `Needs review`
    conflicts, and reject `one_way` ops with `E_OFFLINE_ONE_WAY`.
6.  **Browser-origin, OS-container & perceptual trust boundaries:** In addition
    to OS processes and `ToolPolicy`, UI blocks isolate across browser origins
    (same-origin vs. opaque `origin: null` `sandbox allow-scripts`, HTTP-header
    CSP, `CORP`/`CORS`, private `MessageChannel`), mobile Zone A/B
    (`WKWebsiteDataStore(forIdentifier:)`, main-frame-only `ImpHost`, App Store
    2.5.2 / 4.7), OS lock-screen redaction, and anti-fatigue legibility
    (`ProofReceipt`, 1-source badges, inline `Tap again to confirm`).

### 2.4 Proof of Zero `core/` or `imp/` Edits

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| `core/` or `imp/` Seam | Observed Constraint | Zero-Edit Resolution |
|---|---|---|
| `PluginManifest` (`core/src/plugin/manifest.rs`) | Uses `#[serde(default)]` without `deny_unknown_fields`. | Parse `[[ui.blocks]]` and `[[ui.openers]]` in `packages/services/` + `clients/web/src/` with strict `deny_unknown_fields` on those sub-structs, mirroring `[[ui.attachment_sources]]` (`clients/web/src/api_attachments.rs`). |
| `PluginManifest.contracts` (`core/src/plugin/manifest_parse.rs`) | Rejects any entry where `*ver != CORE_PLUGIN_RPC_VERSION` (`1`). | **Never** place paradigm versions in top-level `contracts`; version paradigms (`min_version`/`max_version`) inside `[[ui.blocks.representations]]` and `blocks/catalog`. |
| `Capability` (`core/src/plugin/protocol.rs`) | Closed enum containing `Capability::Widgets` (`"widgets"`), no `"blocks"`. | Gate out-of-process block registration on `Capability::Widgets` (plus `EventsEmit`, `Tables`, `ToolsInvoke` as needed); enforce fine-grained `CapabilityManifest` rules in `packages/services/` + `clients/web/src/`. |
| `EntityScope` (`core/src/contracts.rs`) | Closed enum `{ Agent, Store }`. | Attach server-resident block providers at `EntityScope::Store` (outliving any single turn); attach agent-facing `block_*` tools and `block://` emit routing at `EntityScope::Agent`. |
| `is_reserved_core_table` (`core/src/plugin/validate.rs`) | Reserves `windows`, `panes`, `oop_widgets`, `oop_layouts`, `plugins` (not `blocks`). | Store `block`, `workbench`, and `actor_profile` as `TypedNode`s in `nodes` (already reserved, indexed, CAS-versioned, `PatchNode`-capable, `GraphSchemaRegistry`-validated, and IDB-synced). |
| `PluginBuilder` / `PluginChildHandle` / `HostRpcRegistrar` (`core/src/plugin/{builder,supervisor}.rs`) | Already exposes `rpc_{method,stream_method,notify_method}`, `request_stream`, and `HostBridges.extra_rpcs`. | Wrap `request_stream` in `PluginHost::call_rpc_stream` and register `blocks/state_patch`, `blocks/request_open`, and `ui/prompt` in `packages/services/src/plugin_host/lifecycle.rs`. |
| `validate_hello_methods_against` (`core/src/rpc/schema.rs`) | Checks `HelloReply.methods` via `check_schema_compatible(base, cur, dir)` (note argument ordering). | Reuse `MethodSpec` and `validate_json_schema` directly; pin `check_schema_compatible` parameter-order directionality in unit tests for block-method evolution. |
| `imp/src/cli/ui*` (`ui.rs`, `ui/check.rs`, `ui/init.rs`, `imp/tests/cli_ui_test.rs`) | References `/widget_frame` and `window.IMP_WIDGET` in `imp ui schema`/`check`/`init-widget`. | Runtime `/widget_frame` removal in `clients/web/` needs `0` `imp/` edits. Updating CLI schema/check/scaffolding (or adding `imp ui block`) is a **separate, optional** owner-approved PR/CL (`IMPROMPTU_OWNER_APPROVED_CORE=1`). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 2.5 Open-Standard & Prior-Art Grounding

Every mechanism in §§3–6 derives strictly from Impromptu's own contracts and
open standards, open-source systems, or published literature:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Open Standard / System | Adopted Mechanism | Deliberately Skipped |
|---|---|---|
| **MCP Apps (SEP-1865, `2026-01-26`)** | `io.modelcontextprotocol/ui`, `text/html;profile=mcp-app`, `ui/initialize` -> `ui/notifications/initialized` ordering, `visibility` scoping, `ui/update-model-context` vs. `ui/message`, bilateral `displayModes`, `ui/resource-teardown`. | Mandatory 2-origin proxy in M1–M3 (single opaque iframe with `connect-src 'none'` fits loopback/LAN; optional in M4, OD-7). |
| **MCP-UI** | Five-verb action taxonomy (`tool`, `prompt`, `link`, `notify`, `intent`) mapped onto commands, `ui/prompt`, gated `open-link`, and openers. | Legacy `postMessage(..., '*')` and `externalUrl` iframes. |
| **W3C WebMCP (WebML CG-DRAFT)** | `window.toolManager` / `document.modelContext` split, `AbortSignal`, `readOnlyHint`/`untrustedContentHint`/`consequentialHint`, 3-gate cross-origin opt-in (`allow="tools"`, `exposedTo`, `fromOrigins`). | Relying on WebMCP alone for `0`-tab server-resident blocks. |
| **A2UI v1.0 (Apache-2.0)** | Macro/inference -> transport split (mirrors `ViewSpec -> UiDocument`), preference-ordered `catalogId` negotiation, separated data model; optional `a2ui@1` adapter in M4. | Replacing `ViewSpec`/`UiDocument` (lacks `Store` `QuerySpec`, `DoorClass`, `unit`/`explain`). |
| **Shopify Remote DOM** | Principle that host-owned component rendering beats raw HTML for theming and accessibility. | Extra Web Worker DOM-polyfill runtime (`imp.doc@1` + `imp.frame@1` cover both poles). |
| **Plan 9 `acme(4)` & `plumber(4)`** | Same-substrate UI (`core::rpc` + `Store`), decoupled opener rules, lazy launch with hold-until-ready delivery, explicit unhandled error. | Untyped text-only byte files. |
| **GNU Emacs (buffers/modes/frames/server)** | `BlockInstance` (buffer, `0`-window detached) / `ViewAttachment` (window) / `Workbench` (frame) / `Client` (terminal); simultaneous GUI + TTY; 1 `BlockKind` + `N` `[[groups]]` and `Func` hooks. | Single-threaded shared-memory image without isolation. |
| **Self / Smalltalk Morphic (UIST '95)** | Reified inspectable structure (`UiDocument`, `drivable`), reified layout (`LayoutDocument`), live editing (`ui_construct`, `[Fix with Impromptu]`), calm motion. | Shared mutable object image with no sandbox boundary. |
| **VS Code Custom Editors & Webviews** | 1-model / `N`-view lifecycle, `default`/`option` opener priority, lazy activation, host-owned undo/redo (`doors.ts`), serialized state over unbounded keep-alive. | Extension-authored `<meta>` CSP and untyped `postMessage`. |
| **Jupyter MIME Bundles, Comms & Widgets** | Multi-representation offers, non-persisted `transient` metadata, model/view split, out-of-JSON binary channel, immediate close on unknown target. | Fire-and-forget-only comms, volatile kernel-only state, client-installed JS extension coupling. |
| **Phoenix LiveView** | Fast initial snapshot followed by live diff attachment (`boot_snapshot` + SSE/`UiPatch`); unified event/params/server-info lifecycle. | Online-only per-connection process and HTML-only coupling. |
| **Wayland + RFC 9110 §12 + XDG MIME 1.0.1** | RFC 9110 §12.2 reactive offers, `wl_registry::bind` `min(offer.max, client.max)` clamping, `global_remove` invalidation, double-buffered `commit`, brokered `data_source`/`data_offer` DnD, focus gating, layered MIME defaults. | OS-level compositor coupling or raw fd passing to browsers. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 2.6 Verified Baseline, Budgets & Gaps (`G1`–`G11`)

**Reusable baseline already in tree:**

-   **Offline M1 & typed `Store`:** `imp-ui-v2` IDB with
    `formatIdbName(principalHash, storeId, instanceId)` (`clients/web/core/idb.ts`),
    `packages/workbench/ui/offline_cache.ts` (`purgeInstance`,
    `purgeServiceWorkerCaches`), `createIdbStorage` / `createLeaderLock` /
    `registerServiceWorker` wired in `packages/workbench/ui/shell.ts`, and
    static
    `GET /shell.html` (`clients/web/src/asset_pack.rs`, `clients/web/src/server.rs`,
    `clients/web/src/auth.rs`). Offline M2's `OutboxAction` / `MergePolicy`
    ([`offline.md`](offline.md)) are **not yet landed** in `clients/web/core/`.
    `NodeKind`, `EdgeKind`, `TypedNode`, `TypedEdge`, `VersionedNode<T>`, and
    O(1) `GraphSchemaRegistry` inside `ProtectedWrites` are landed
    ([`store.md`](store.md)).
-   **Services, prompts, cron & MCP:** `PluginHost` supervision
    (`PluginRunState`, `compute_spawn_hash`, `BackoffState`, `call_rpc`,
    `subscribe_status` in `packages/services/src/plugin_host/`),
    `METHOD_UI_PROMPT = "ui/prompt"` (`packages/services/src/input_bridge.rs`),
    `Inbox` (`packages/services/src/inbox.rs`), `DEFAULT_MAX_BLOB_BYTES = 2 MiB`
    (`packages/services/src/blobs.rs`), `CronTriggerNode` with
    `store_set_trigger_status` and `store_delete_trigger`
    (`packages/automations/src/trigger.rs`), and MCP
    `resources/{list,read,subscribe,unsubscribe}` (`packages/mcp/src/`).
-   **UI engine & server seams:** `54` Light-DOM `<imp-*>` components (`59`
    `.ts` files and `54` paired `.css` files in `clients/web/components/`), `44`
    `--imp-*` OKLCH tokens across `4` themes, `6` plugins with `clients/web/`
    (`flywheel`, `models`, `speech2text`, `swarm`, `tasks`, `workbench`),
    `packages/workbench/ui/*.ts` at `25,967` LOC (`shell.ts` = `9,330` LOC),
    `clients/web/src/ui_construct.rs` and `clients/web/src/surface_verify.rs`,
    `clients/web/src/api_attachments.rs` (`[[ui.attachment_sources]]` pattern),
    `blob:`-free `/api/frame` + `/api/frame/{cap}` (`clients/web/src/frame.rs`; note
    `PendingFrame` is currently **origin-bound, not principal-bound**),
    `clients/web/core/{layout,focus,mount,doors,dispatch,drivable,widgets}.ts`,
    `clients/web/core/webmcp/{registry,browser,server}.ts`, and iOS Zone A/B isolation
    (`clients/mobile/ios/App/InstanceViewManager.swift`,
    `clients/mobile/ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift`).
-   **Baseline drift notes:** `DoorClass` lives in
    `packages/turn/src/turn/model.rs` (`core/` holds only `VALID_DOOR_SLUGS` in
    `core/src/plugin/protocol.rs`); `enum TrustRing` is not yet defined in Rust
    source (`0` matches across `core/`, `packages/`, `clients/web/src/`); and legacy
    `ui/tmux/`, `clients/web/src/api_windows.rs`, `clients/web/core/view_spec.ts`, and
    `clients/web/core/selection_bus` were deleted and are banned from recreation by
    `tools/verify/doctor.sh`.

**Measured static size budgets** (enforced by `tools/verify/doctor.sh` using
`tools/verify/_js_minify.py` + `gzip -9`, `mtime=0`):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Artifact | Measured Size | Budget Cap | Headroom | Enforcement / Note |
|---|---:|---:|---:|---|
| `@imp/core` (29 modules, joint stripped-gz; 25 at audit) | `114,988 B` (`110,553 B` at audit) | `126,976 B` (`110,592 B` at audit) | **`1,748 B`** (`39 B` at audit) | `CORE_TOTAL_BUDGET_GZ = 124 KiB` (raised from `108 KiB` to `114 KiB` in [`offline.md`](offline.md) M2.1, `118 KiB` for `SharedWorker` read coalescing / SSE `chrome_summary` / plugin `sync` redaction, and `122 KiB` for shared `@imp/core/commands`; excludes `sw.js`, `plot_math.js`, `transports/memory.js`). |
| `clients/web/core/dist/state.js` (stripped-gz) | `12,271 B` | `12,288 B` | **`17 B`** | `CORE_MODULE_BUDGET_GZ = 12 KiB` (also caps each component `.js`/`.css`). |
| Other key `@imp/core` modules (stripped-gz) | `mount.js` `8,793 B`, `idb.js` `6,774 B`, `layout.js` `6,770 B`, `webmcp/registry.js` `5,417 B`, `dispatch.js` `4,365 B`, `transports/frame.js` `3,583 B`, `widgets.js` `3,286 B`, `doors.js` `2,755 B`, `drivable.js` `2,474 B` | `12,288 B` each | `3,495`–`9,814 B` | Collapsing duplicate `transports/frame.ts` envelope reclaims joint headroom (OD-2). |
| `clients/web/dist/llms.txt` | `16,178 B` | `16,384 B` | **`206 B`** | `16 KiB` cap (`clients/web/scripts/gen_cem.ts`); keep live block catalog out of static `llms.txt`. |
| `clients/web/dist/custom-elements.json` | `406,824 B` | Deterministic CEM 2.1.0 | — | 1:1 parity with `54` `<imp-*>` components; `PACKED_BOOT_MAX_GZ` / `SHELL_BOOT_MAX_GZ` = `30 KiB`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Eleven verified gaps (`G1`–`G11`) resolved by this spec:**

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| ID | Severity | Gap / Drift | Evidence | Closed In |
|---|---|---|---|---|
| **G1** | **P0 (Security)** | **Main-frame `import()` ignores plugin trust ring.** `discover_mvp_plugin_bundles` loads enabled non-builtin disk plugins; `is_verified_plugin_dir` checks only non-symlink dir, `plugin.toml` name, and `!disabled` (not `is_builtin`, `Capability::Widgets`, or `grant_manifest`). `serialize_mvp_plugins_json` omits `is_builtin`. `shell.ts` executes same-origin `import(entry.entryUrl)` and passes `v2Widgets` configured with `allowFirstParty: true`. | `clients/web/src/asset_pack.rs`; `packages/workbench/ui/shell.ts` (vs. `clients/web/SPEC.md`, [`concentric-trust-rings.md`](concentric-trust-rings.md) §2). | M1 |
| **G2** | **P0 (Wiring)** | **Split & orphaned declarative IRs.** `ui_construct` validates 12-atom `ViewSpec`, writes `<ui_dir>/widgets/<id>.view.json`, stores `ui_construction`, and emits SSE `ui_construct`, yet the only frontend reference excludes `'ui_construction'` from chat. `mount.ts` renders `UiDocument`, which `ui_construct` never emits. `DeclarativeCommand.op` accepts only a single `CommitOp` (cannot call a block method). `surface_verify.rs` enforces no 1-source cap, still allows `@imp/sdk`, and hints `'bad'` tone. | `clients/web/src/ui_construct.rs`; `clients/web/src/sse.rs`; `packages/swarm/ui/graph.ts`; `clients/web/core/mount.ts`; `clients/web/src/surface_verify.rs`. | M1 |
| **G3** | **P0 (Wiring)** | **Incompatible `<imp-frame>` wire envelopes & partial MCP Apps.** `transports/frame.ts` speaks `{ p: 'imp-frame-v1', t }` (`0` callers of `attachFrameHost`), `frame.rs` keeps `port2` inside a closure exposing `window.impFrame`, and `<imp-frame>` accepts only `{ v: 1, type }` or `jsonrpc: '2.0'` (quarantining the former as `bad_envelope`). `frame.state` lacks `probeOp`/`sub`/`unsub`. Bootstrap forwards only `F6`/`Shift+F6`/`Escape` (not `Mod+Shift+p`/`Mod+Shift+f`). `_mcpInit` flips on `ui/initialize` before `ui/notifications/initialized`; `ui/message` is a no-op; `ui/update-model-context`, `ui/open-link`, `ui/request-display-mode`, `ui/resource-teardown`, `tool-input*`, `tool-result`, and `tool-cancelled` are absent. | `clients/web/core/transports/frame.ts`; `clients/web/src/frame.rs`; `clients/web/components/frame.ts`. | M1 / M3 |
| **G4** | **P0 (Wiring)** | **Unserved sandboxed frame asset prefixes & legacy `/widget_frame`.** `validate_cap_prefix` expects `/plugin-assets/<plugin>/<sha16>/<cap>/` or `/user-assets/<sha16>/<cap>/`, yet `handle_immutable_plugin_asset` has no `<cap>` segment, sits behind `auth_middleware`, sets `CORP: same-origin` with no CORS header (blocking opaque `origin: null` iframes), and `/user-assets/` has `0` routes. `shell.ts` omits `frameFactory` (throwing `E_NO_FRAME_HOST`), and legacy auth-exempt `/widget_frame` remains with `blob:`/`'unsafe-inline'`, no `sandbox`/`worker-src`/`frame-src`/`object-src`, `postMessage(..., '*')`, and `IMP_WIDGET.confirmOneWay`. | `clients/web/src/frame.rs`; `clients/web/src/asset_pack.rs`; `clients/web/src/server.rs`; `clients/web/src/auth.rs`; `clients/web/src/sse.rs`; `packages/workbench/ui/shell.ts`; `clients/web/core/widgets.ts`. | M1 |
| **G5** | **P0 (Arch)** | **Hardcoded 6-view singleton shell & `default.layout.json` drift.** `shell.ts` hardcodes `WorkbenchViewId` (mirrored in `WorkbenchView` and `plugin.toml`), `VIEW_WIDGET_OWNERS` (7 widgets), `KEEP_INACTIVE_FILTER_WIDGETS`, `VALID_AGENT_STATUS_FILTERS`, imperative slots, `pluginPriority`, and `paneId = slot:${kind}`. `default.layout.json` uses keys (`document`, `ratios`, `minSizesPx`, `primaryChildId`, `persistKey`, `chrome`, `surface`, `bind`, `when: { "$ne": ... }`) incompatible with `layout.ts`'s strict keys and `mount.ts`'s `{ $fn, args }`. | `packages/workbench/ui/shell.ts`; `packages/workbench/src/lib.rs`; `packages/workbench/plugin.toml`; `packages/workbench/ui/layouts/default.layout.json`; `clients/web/core/layout.ts`. | M2 |
| **G6** | **P1 (Arch)** | **Three divergent `plugin.toml` widget schemas (ignored by `asset_pack.rs`).** *(a)* Legacy `[[widgets]]` (`0` production `plugin.toml` users), *(b)* `[ui] widgets = [...]` string array (5 plugins), *(c)* `[[ui.widgets]]` table array (`swarm`). `asset_pack.rs` parses none of them. | `core/src/plugin/protocol.rs`; `packages/{workbench,flywheel,models,speech2text,tasks,swarm}/plugin.toml`; `clients/web/src/asset_pack.rs`. | M1 |
| **G7** | **P1 (Arch)** | **Tab-bound UI-drive vs. untyped, dot-rejecting widget actions.** `api_ui_drive.rs` returns `503 E_NO_UI_CLIENT` without a live tab and caps `MAX_UI_DRIVE_BODY_BYTES` at `64 KiB` vs. `MAX_REPLY_BYTES` (`256 KiB`). `webmcp/` and `ImpHost` are unwired in `shell.ts`. `POST /api/plugins/widgets/{plugin}/{kind}/action` has no `instance_id`, untyped `payload`, calls `is_valid_plugin_ident(&kind)` (rejecting `.`, hence every `<plugin>.<name>` kind), and passes `ToolPolicy::default()` instead of configured role policy. `PluginHost` omits `call_rpc_stream` and does not attach `ui/prompt` in `HostBridges`. | `clients/web/src/api_ui_drive.rs`; `clients/web/core/webmcp/server.ts`; `clients/web/src/api_ops.rs`; `core/src/plugin/validate.rs`; `packages/services/src/plugin_host/{mod,lifecycle}.rs`. | M3 |
| **G8** | **P1 (State)** | **Kind-scoped `local()` collision, blanking `wipe()`, and narrow `plugin_status`.** `wrapCapabilityState` namespaces `local()` by `widget:${req.kind}` (not instance ID), so two instances collide; `widgets.ts` calls `wipe()` on error and *before* `await boot()` on `reload()`. `shell.ts` handles SSE `plugin_status` only to refresh attachment sources. `guardState` requires `rd(['*'])` for `node()`/`edges()`, which `widgets.ts` bans for all `sandboxed` widgets. | `clients/web/core/widgets.ts`; `clients/web/core/mount.ts`; `packages/workbench/ui/shell.ts`. | M2 |
| **G9** | **P1 (Types)** | **Five `DoorClass` definitions & `ui://` overload.** `turn::DoorClass` (3, `snake_case`), `surface_verify::DoorClass` (2, `snake_case`), `surface_verify::UiDoorClass` (3, `kebab-case`), `UiConstructDoor` (2, `snake_case`), and `clients/web/core/doors.ts` (3, `kebab-case`). Also `ui://` is overloaded between `EmitRouter` and MCP Apps resource URIs. | `packages/turn/src/turn/model.rs`; `clients/web/src/surface_verify.rs`; `clients/web/src/ui_construct.rs`; `clients/web/core/doors.ts`; `clients/web/src/lib.rs`; `clients/web/components/frame.ts`. | M1 / M3 |
| **G10** | **P1 (Budget)** | **Near-zero gzip & `llms.txt` headroom; `0` WebSocket transport.** At audit, `@imp/core` had `39 B` left, `state.js` had `17 B` left, `clients/web/dist/llms.txt` had `206 B` left, and `WebSocketUpgrade` had `0` hits in `clients/web/src/`. | `tools/verify/doctor.sh`; `clients/web/scripts/gen_cem.ts`; `clients/web/src/`. | M1–M4 |
| **G11** | **P1 (Security / Multi-Human)** | **Single-human prompt, inbox, UI-drive & presence seams.** *(a)* `InputRequest` and `UiPromptRequest` (`deny_unknown_fields`) lack recipient/affordance fields; `request_prompt_via_inbox` hardcodes `handles: ["role:human", "agent:{eff_principal}"]`. *(b)* `handle_post_inbox_respond` omits `HeaderMap` and hardcodes `human_caller()` (`DEFAULT_HUMAN_PRINCIPAL`) without checking recipient/role eligibility (incl. `tool_access_request`); `handle_get_inbox` also omits `HeaderMap`. *(c)* `api_ui_drive.rs` records `TabEntry.principal` and checks attach/remove/reply, yet `UiTabInfo` omits `principal`, `live_tabs()`/`get_clients` returns all tabs, and `dispatch()`/`select_tab()` can auto-select another human's sole visible tab. *(d)* `PresenceLease` and `handle_post_presence` omit `HeaderMap`, `principal`, and surface/paradigm metadata. *(e)* `ActorBody` has no typed surface profile, and `DeviceScope` is binary (`Owner \| ReadOnly`). | `packages/services/src/{input,input_bridge}.rs`; `clients/web/src/api_inbox.rs`; `state/store/src/store.rs`; `clients/web/src/api_ui_drive.rs`; `clients/web/src/api_presence.rs`; `packages/swarm/src/actors.rs`; `clients/web/src/device_auth.rs`. | M3 *(M1 if `MultiUser` early)* |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 3. Bilateral Paradigms, Per-Human APIs & `ViewSpec` Unification

### 3.1 Six-Axis Paradigm Contract & Registry

A **UI paradigm** is a bilateral interaction protocol, not a static file format.
Identified by `<namespace>.<name>@<major>` (or date-pinned external spec
version) with an additive monotonic integer `version` inside the major ID and
optional named `features[]`, every paradigm binds producer and renderer across
**six axes**: *(1)* downstream representation/delta grammar, *(2)* upstream
input/action grammar, *(3)* geometry and theme ownership, *(4)* execution and
trust boundary, *(5)* transport and framing, and *(6)* offline and accessibility
semantics.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Paradigm ID | Downstream / Upstream Grammar | Geometry & Theme Owner | Allowed Rings / Browser Tier | Transport & Framing | Offline (Cold / Mounted) | Accessibility & Phase |
|---|---|---|---|---|---|---|
| `imp.module@1` | ES2022 `BlockFactory(root, ctx)` over `@imp/{theme,core,components}` ↔ `BlockContext` (`dispatch`, `call`, `state`, `open`) | **Client** (independent reflow & `ResolvedTheme`) | **Ring 1a/1b only** (`first-party`) | Precached `/plugin-assets/<p>/<sha16>/` + Store/SSE | **Interactive** (if precached) / **Interactive** | Full Light-DOM ARIA · **M1** |
| `imp.frame@1` | Sandboxed HTML/ESM (`window.impFrame` + unified `FrameBridgeMsg`) ↔ private `MessageChannel` | **Client** (width/theme pushed; height `[48, max]` or `'fill'`) | Ring 1, 2, 3a (`sandboxed`; never untrusted 3b) | `POST /api/frame` -> `/api/frame/{cap}` + `MessageChannel` | **Online-only** (cold)\* / **Snapshot or cached** (mounted) | Iframe DOM + `F6`/`Esc` escape · **M1** |
| `mcp.app@2026-01-26` | SEP-1865 `text/html;profile=mcp-app` ↔ JSON-RPC 2.0 (`clients/web/*`, `tools/call`) | **Client** (`hostContext` + `size-changed` + `displayMode`) | Ring 1, 2, 3a (`sandboxed`) | `/api/frame/{cap}` (`mcp-apps` CSP) + `MessageChannel` | **Online-only** (cold)\* / **Cached** (mounted) | Iframe DOM + `F6`/`Esc` escape · **M1/M3** |
| `imp.doc@1` | `UiDocument` + 10-op `UiPatch` (`doc.commit`) ↔ `ActionBinding` -> `DeclarativeCommand` (`op` or `call`) | **Client** (independent reflow & 44 tokens) | All rings incl. 3b & tainted (`sandboxed`, 0 JS) | Store/SSE or `blocks/render` `core::rpc` stream | **Interactive** (Store/queueable) / **Interactive** | Full Light-DOM ARIA · **M1** |
| `imp.view@1` | Closed-atom portable `ViewSpec` (12 + 4 micro-atoms, `sm`/`md`/`lg`) ↔ typed `ViewActionSpec` | **Client** (web lowers to `imp.doc@1`; native on WidgetKit/Glance/TUI) | All rings incl. 3b & tainted (`sandboxed`, 0 JS) | Store/SSE (0-token default) or `blocks/render` | **Interactive** (or **Snapshot** on OS widget) | Full semantic DOM / native OS a11y · **M1/M3** |
| `imp.markdown@1` | Sanitized GFM (`<imp-markdown>`, `isSafeUrl`) + optional summary ↔ link/opener clicks only | **Client** (independent reflow) | All rings incl. 3b & tainted (`sandboxed`, 0 JS) | Store/SSE or `blocks/render` | **Snapshot** / **Snapshot** | Full semantic text/ARIA · **M3** |
| `imp.stream.pty@1` | ANSI/VT cell stream ↔ keystrokes, resize, flow control | **Shared lease** (revocable `geometry_owner`) | Ring 1, 2 (explicit host-granted stream cap), 3a | Ticketed WebSocket (outside SSE) | **Online-only** / **Frozen LKG buffer** | Terminal-limited (PTY only) · **M4 (on demand)** |
| `imp.stream.bytes@1` | Ranged/chunked binary bytes ↔ range seeks, flow control | **Client** | Ring 1, 2 (explicit stream cap), 3a | Ticketed WebSocket / chunked HTTP (outside SSE) | **Online-only** / **Frozen LKG buffer** | Renderer-defined · **M4 (on demand)** |
| `a2ui@1` *(optional)* | A2UI v1.0 6-msg / 4-event envelope + `catalogId` | **Client** (mapped to `@imp/components`) | Ring 1, 2, 3a, 3b (`sandboxed`, 0 JS) | `blocks/render` stream / SSE | **Snapshot** / **Interactive** | Semantic host components · **M4 (optional)** |
| *(headless `[]`)* | `representations = []`; speaks only `blocks/call` + `Event`s + `Store` | N/A | All rings (per `ToolPolicy`) | `core::rpc` v1 / HTTP | Server-side only | N/A (agent/aggregator) · **M2** |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

*\*Why `imp.frame@1` and `mcp.app@2026-01-26` are cold `online_only`:*
`POST /api/frame` mints a single-use, nonced HTTP-header CSP document, and
[`offline.md`](offline.md) forbids caching `/api/*` in the Service Worker.
Advertising `["imp.frame@1", "imp.view@1", "imp.markdown@1"]` lets a block open
richly online and degrade cleanly when cold-opened offline without weakening CSP
via `srcdoc` or `blob:`.

### 3.2 `RepresentationOffer`, `RendererProfile` & `HumanSurfaceProfile`

Negotiation separates three inputs: *what the producer offers*
(`RepresentationOffer[]`, ordered richest-first on `BlockKind`), *which surface
is attached right now* (ephemeral `RendererProfile`), and *who is interacting*
(durable, Store-backed `HumanSurfaceProfile`, `NodeKind = "actor_profile"`,
keyed by `human:<id>`; see OD-10) — all bounded by *what the server permits*
(trust rings, RBAC, `DeviceScope`, and `config.toml` ceilings).

```ts
export type DisplayMode =
  | 'pane' | 'inline' | 'float' | 'drawer'
  | 'fullscreen' | 'pip' | 'chrome' | 'glance';
export type SizeSlot = 'sm' | 'md' | 'lg';
export type OfflineMode = 'interactive' | 'snapshot' | 'online_only';
export type Modality =
  | 'keyboard' | 'pointer' | 'coarse_touch' | 'voice' | 'semantic_text';
export type PrivacyTier = 'none' | 'coarse' | 'shared_blocks' | 'full';
export type InterruptClass = 'passive' | 'parkable' | 'urgent';

export interface RepresentationOffer {
  paradigm: string;                 // e.g. 'imp.view@1', 'mcp.app@2026-01-26'
  min_version: number;              // additive integer >= 1
  max_version: number;              // >= min_version
  required_features?: string[];
  optional_features?: string[];
  catalog_ids?: string[];           // preference-ordered (e.g. a2ui@1)
  display_modes?: DisplayMode[];
  size_slots?: SizeSlot[];
  offline: OfflineMode;
  entry?: string;                   // imp.module@1 / imp.frame@1
  spec_ref?: string;                // imp.view@1 / imp.doc@1 / imp.markdown@1
  resource_uri?: string;            // mcp.app@2026-01-26 (ui://...)
}

export interface SupportedParadigm {
  paradigm: string;
  min_version: number;
  max_version: number;
  features: string[];
  catalog_ids?: string[];           // client preference order
}

export interface RendererProfile {  // ephemeral, per ViewAttachment
  principal: `human:${string}`;
  supported: SupportedParadigm[];
  modalities: Modality[];           // functional only; zero AT fingerprinting
  surface: 'web' | 'mobile_webview' | 'os_widget' | 'tui' | 'cli' | 'voice';
  connectivity: 'live' | 'reconnecting' | 'offline';
  displayMode: DisplayMode;
  sizeSlot?: SizeSlot;
  tainted: boolean;
  userOverride?: string;            // explicit per-attachment/block paradigm
}

export interface HumanSurfaceProfile { // Store TypedNode: actor_profile
  principal: `human:${string}`;
  paradigm_prefs: string[];            // global ordered preference
  per_kind_prefs: Record<string, string[]>;
  exclude_paradigms: string[];
  prefer_semantic_text: boolean;       // functional preference, not AT label
  opener_overrides: Record<string, string>; // matcher key -> BlockKind
  default_workbench_id?: string;
  attention_policy: {
    dnd?: boolean;
    max_interrupt_class?: InterruptClass;
    max_urgent_per_hour?: number;
    quiet_hours?: { start: string; end: string; tz: string };
  };
  privacy_policy: {
    own_turn_default: PrivacyTier;     // default: 'shared_blocks'
    other_actors_default: PrivacyTier; // default: 'coarse' in MultiUser
  };
}
```

**AT-neutrality invariant:** `HumanSurfaceProfile` and `RendererProfile` carry
**functional** presentation and modality preferences only
(`prefer_semantic_text`, `voice`, `coarse_touch`, `exclude_paradigms`). They
MUST NEVER store, infer, or advertise screen-reader product names, OS
accessibility-API flags, or raw medical/disability diagnostics.

### 3.3 Two-Stage Negotiation, Hysteresis & Multi-Client Reflow

Negotiation combines RFC 9110 §12.2 reactive offers, Wayland `wl_registry::bind`
version clamping, and MCP Apps / A2UI capability intersection. It runs per
`ViewAttachment(principal, client_id, pane_id, block_id)`, never once per
`BlockInstance`.

1.  **Stage A — Server-side fail-closed filter (per
    `(plugin, principal, device)`):** Before advertising a `BlockKind`, strip
    every offer disallowed by the plugin's immutable `TrustRing`,
    `grant_manifest`, or operator ceiling (`imp.module@1` is stripped outside
    Ring 1a/1b; `imp.frame@1`, `mcp.app@2026-01-26`, and `imp.stream.*@1` are
    stripped for untrusted Ring 3b). Simultaneously scope advertised offers,
    methods, and affordances by the attaching actor's `PrincipalRole`,
    `TenancyMode`, `DeviceScope` (`Owner | ReadOnly`, `clients/web/src/device_auth.rs`),
    and channel ACL (stripping `Owner`-only approval affordances for
    `Member`/`Guest` and mutating actions for `ReadOnly` devices). A client can
    never negotiate above this list.
2.  **Stage B — Per-`ViewAttachment` selection:** Merge `RendererProfile` with
    `HumanSurfaceProfile` and keep offers satisfying all predicates:
    -   `paradigm` appears in `supported` (**skip unknown paradigms** for
        forward compatibility) and is absent from `exclude_paradigms`.
    -   `max(offer.min_version, sup.min_version) <= min(offer.max_version,
        sup.max_version)`.
    -   `offer.required_features ⊆ sup.features`; if `offer.catalog_ids` is
        non-empty, its intersection with `sup.catalog_ids` is non-empty (pick
        the client's first matching catalog).
    -   `displayMode` and (when applicable) `sizeSlot` are compatible.
    -   If `tainted` and policy forbids untrusted script, skip `imp.frame@1` and
        `mcp.app@2026-01-26` (zero-capability inline chat HTML previews are
        handled separately in §6.1).
    -   If `connectivity === 'offline'` on a **cold mount**, require
        `offline !== 'online_only'` (and for `imp.module@1`, require the asset
        in the active `ui_version` precache).
    -   If `prefer_semantic_text` is `true`, drop `imp.stream.pty@1` and opaque
        `imp.frame@1` whenever at least one of `imp.view@1`, `imp.doc@1`, or
        `imp.markdown@1` survives.
3.  **Selection & binding:** Pick the first surviving offer in strict
    precedence: *(1)* `userOverride` -> *(2)*
    `HumanSurfaceProfile.per_kind_prefs[kind]` -> *(3)*
    `HumanSurfaceProfile.paradigm_prefs` -> *(4)* producer offer order
    (preferring `offline === 'interactive'` over `'snapshot'` when
    cold-offline). Bind `version = min(offer.max_version, sup.max_version)` and
    `active_features = offer.optional_features ∩ sup.features`.
4.  **Empty-set fallback (never blank):** If zero offers survive, render
    `<imp-state-card>` (`clients/web/components/state_card.ts`, whose `StateCardKind` is
    `'empty' | 'error' | 'offline'`): `kind="offline"` when cold-offline
    filtering removed the last offer, or `kind="empty"` with an explicit
    unsupported-paradigm title and required paradigm name otherwise.
5.  **Dynamic re-negotiation & sticky hysteresis:**
    -   *Immediate (fail-closed):* trust revocation, plugin disable, or taint
        latch invalidating the active paradigm.
    -   *On ready (double-buffered):* plugin reload/upgrade advancing catalog
        `generation` (a live block may gain or switch paradigms without losing
        its pane) or an explicit user toggle (e.g., "View as Markdown").
    -   *Sticky across disconnects:* never tear down an already-mounted
        `imp.frame@1` or `imp.module@1` during `reconnectMaskMs` (`2,000 ms`,
        [`offline.md`](offline.md)) or on `live -> offline`. Freeze/badge it
        `stale-offline` and degrade only on the next cold mount or explicit
        reload.
6.  **Simultaneous reflow & revocable PTY lease:** Every non-PTY paradigm
    reflows and themes independently per `ViewAttachment` with zero single-owner
    geometry. Only `imp.stream.pty@1` (where a POSIX PTY has one `TIOCSWINSZ`
    grid) holds an explicit, revocable `geometry_owner: attachment_id` lease.
    Non-owning attachments render read-only, scaled, or scrolled and reclaim
    ownership only on an explicit human gesture (never on passive attach), gated
    by `PrincipalRole` and `DeviceScope` (a `ReadOnly` viewer or unauthorized
    role can never seize `geometry_owner`).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Actor & Context | Role / Scope / Provenance | Negotiated Paradigm & Layout | Effective Outbound / Inbound API on One `BlockInstance` |
|---|---|---|---|
| `human:alice` (desktop) | `Owner` · `DeviceScope::Owner` · `Directive` | `imp.module@1` (`lg`, dense split, keyboard; `imp.stream.pty@1` for shells) | Full edit/split/opener bindings; exposes live `annotate_region`, `review_diff`, `approve` (incl. Tier 3), `selection[human:alice]`. |
| `human:alice` (phone / offline / widget) | `Owner` · `ReadOnly` or `glance` (or offline) | `imp.view@1` (`sm` card or `glance` redacted; `imp.markdown@1` fallback) | Read-only (or offline-queued `two_way` on `Owner` phone); `approve` hidden on `ReadOnly`/offline; live canvas calls park or degrade to `form`. |
| `human:bob` (mobile touch) | `Member` · `Request` (`MultiUser`) | `imp.view@1` (`sm`, dark, `nav-stack`, `>= 44 px` touch, own workbench) | Role-scoped comment/review/request actions; exposes `pick_rows`, `review_diff` (fallback `form`); **cannot** expose or resolve `Owner`-only gates. |
| `human:carol` (semantic-text / voice / CLI) | `Admin` · `Request` (or `Owner` if listed) | `imp.view@1` or `imp.markdown@1` (`prefer_semantic_text`) + `Speech2Text` | Semantic ARIA/text + voice-dictated replies; skips opaque `imp.frame@1`/PTY; exposes `markdown_prompt`, `form`, `review` (no canvas-only calls). |
| `agent:worker-1` (headless) | `Agent` · `UntrustedData` (clamped by `TrustedContext`) | *(none / `0` UI)* — `blocks/call` + `StoreEvent`s | Calls `visibility ∋ "model"` methods via `block_call`; reads authorized `selection[principal]`; calls humans via `ActorInterface` (§4.4). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 3.4 Widgets as Glanceable Blocks & `ViewSpec -> UiDocument` Lowering

Widgets preserve all four core design choices inside the unified Block model:

1.  **`ViewSpec` (`imp.view@1`) as canonical portable widget IR:** Constrained
    declarative JSON verified by `clients/web/src/surface_verify.rs`
    (`MAX_VIEW_SPEC_BYTES = 32 KiB`, `MAX_VIEW_ATOMS = 64`,
    `MAX_VIEW_DEPTH = 5`, mandatory `unit`/`explain`/`empty_label`, raw-hex
    rejection, zero `eval`/`innerHTML`) keeps LLM-generated widgets visually
    consistent and enables 1:1 native rendering on iOS `WidgetKit`/SwiftUI and
    Android Glance where embedded web views are disallowed. Genuinely custom
    interactive tool UIs use sandboxed `imp.frame@1` or `mcp.app@2026-01-26`
    (retiring legacy `/widget_frame`, §9.1).
2.  **Store-canonical state:** Never keep counters, checklists, or streak inputs
    solely in volatile client/widget storage where sign-out, account switches,
    or permission edits wipe user data. `Store` is canonical; any client or OS
    widget cache is a read-through snapshot plus offline optimistic queue (§5.2,
    §6.3).
3.  **Zero-token default refresh + lifecycle-bound background tasks:** Refresh
    `imp.view@1` widgets via deterministic `StoreReadFilter` / `/api/events` SSE
    updates (`0` LLM tokens) by default. Gate optional agent or
    `packages/automations/`
    refreshes behind explicit per-block token/run budgets and auto-reap owned
    `CronTriggerNode`s on delete via `owns_trigger` (§5.3).
4.  **1-source-per-widget discipline & promotion ladder:** Cap direct
    `imp.view@1` bindings at `sources.len() <= 1` by default (requiring an
    explicit headless/scheduled aggregator block for multi-source fan-in;
    `imp.doc@1` retains `mount.ts`'s `<= 12` widget-mode queries; see OD-8) so
    capability badges stay legible. Keep the promotion ladder unmistakable:
    *Ephemeral chat preview (`preview`/`constructing`) -> Verified `ViewSpec`
    artifact (`ui_construct` -> `widgets/<id>.view.json` / `spec_ref`) -> Pinned
    `BlockInstance` in a saved `workbench` pane* (replacing retired
    `POST /api/windows`).

**Size slots & starter gallery (Slice 1, M3):** `imp.view@1` adds explicit
responsive size-slot layouts — `sm` (1 hero + action), `md` (2-column split
card), and `lg` (dense detail) — plus a starter template gallery (named
`BlockKind` presets, §5.1) alongside natural-language prompting
(`"Tell Impromptu what to change"`).

**Single browser renderer (OD-1):** Rather than resurrecting deleted
`clients/web/core/view_spec.ts` (banned by `tools/verify/doctor.sh`), `clients/web/src/` compiles
verified `ViewSpec -> UiDocument` **in Rust** (`0` added `@imp/core` bytes).
`clients/web/core/mount.ts` remains the sole web declarative renderer (enforcing `MODES`
caps: `inline` `32 KiB / 64 nodes / depth 8 / 4 queries`, `widget`
`96 KiB / 256 / 12 / 12`, `layout` `256 KiB / 1024 / 16 / 24`), and
`ui_construct` stages (`shell -> skeleton -> controls -> live`) emit `UiPatch`
batches ending in `doc.commit`. Non-web targets (`WidgetKit`, `Glance`, TUI,
`imp.markdown@1`) consume `imp.view@1` directly.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| `ViewAtom` / Source (`clients/web/src/surface_verify.rs`) | Lowered `UiDocument` (`<imp-*>`) Target | Lowering Rule / Constraint |
|---|---|---|
| `List` | `<imp-list>` + `<imp-row>` | Direct; `select_as` binds to `block.selection` or `local` scope. |
| `Feed` | `<imp-feed>` + `<imp-message>` | Direct; preserves `empty_label` and `select_as`. |
| `Table` | `<imp-table>` | Direct; `select_as` binds to `block.selection` or `local` scope. |
| `Board` | `<imp-grid>` + `<imp-section>` + `<imp-list>` (`<imp-stack>` in `inline` mode) | No `<imp-board>` shipped yet; `mount.ts` forbids `<imp-grid>` in `inline` mode; `move_action` lowers to row/menu `DeclarativeCommand`. |
| `Kv` | `<imp-section>` + `<imp-grid>` + `<imp-row>` (`<imp-stack>` in `inline` mode) | Direct (no `<imp-kv>` shipped yet); respects `inline` `<imp-grid>` forbid rule. |
| `Sparkline` | `<imp-sparkline>` | Preserve `unit` + `explain` tooltip/caption; map legacy `'bad'` tone -> `'danger'`. |
| `Chart` | `<imp-plot>` | Preserve `unit` + `explain` tooltip/caption; map legacy `'bad'` tone -> `'danger'`. |
| `FilterBar` | `<imp-filter-box>` + `<imp-select>` / `<imp-chip>` | Uses `clients/web/components/filter_box.ts` + `TwoWayBinding`. |
| `MetricChip` | `<imp-kpi>` (or `<imp-chip>` in compact `sm`) | `mount.ts` `BindingFn` has `count` (not `sum`/`avg`/`min`/`max`/`pct`); compute non-`count` aggregates in Rust/query. |
| `Text` | `<imp-markdown>` / `<imp-callout>` | Direct; maps `Heading`/`Body`/`Muted`/`Banner` variants. |
| `Button` | `<imp-button>` | `Button.action_id` -> `on: { "imp-action": { command } }`. |
| `ConfirmGate` | **`<imp-button>` + `DeclarativeCommand { door: "one-way", confirm }`** | **Critical:** `mount.ts` forbids `<imp-confirm-gate>` in all three `MODES` (`E_DISALLOWED_TAG`). Always routes through the host's sealed `<imp-confirm-gate>`. |
| *Slice 1 (M3):* `countdown` | `<imp-kpi>` + live target timer | Tactile live target timer; add lazy component only if needed (`<= 12 KiB` gz). |
| *Slice 1 (M3):* `progress_grid` | `<imp-grid>` + `<imp-meter>` (`<imp-stack>` in `inline` mode) | Dot-matrix / streak heatmap; honors `inline` forbid list and `<= 12 KiB` gz cap. |
| *Slice 1 (M3):* `counter_tile` | `<imp-kpi>` + `<imp-button>` (`↩`) | Split counter with built-in `two_way` `↩` Undo. |
| *Slice 1 (M3):* `checklist` | `<imp-list>` + `<imp-checkbox>` | Inset interactive check rows backed by canonical `Store` state. |
| *Sources:* `StoreReadFilter` (`read` / `RpcSourceSpec`) | `read` -> `UiDocument.queries`; `rpc` -> `blocks/render` or `blocks/call` | `mount.ts` has no `RpcSourceSpec` poller; serve `rpc` sources via server-side `blocks/render` or a watcher/aggregator block. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 4. Four Typed, Host-Mediated Communication Surfaces

Every boundary is typed, capability-gated, and host-mediated. No client opens a
raw socket to a plugin process, and no block holds a direct handle to a sibling.

```text
[agent:<id> / CLI] --(4a) block_* tools, block://, /api/blocks/*--+
                   --(4b) api_ui_drive / WebMCP (principal+tab)-+ |
                   --(4c) ActorInterface, human://, ui/prompt-+ | |
                                                              v v v
[human:<id> ViewAttachment 0..N] <--(2) HTTP+SSE / Frame--> [ Host ]
 (per-human paradigm + Inbox;           / Ticketed Stream     |  ^  (3) openers,
  module|frame|mcp|doc|view|md|stream)                        |  |  selection,
                                                         (1) core::rpc v1  DnD
                                                              v  |
                         [Plugin (in-proc/subprocess) | DeclarativeBlockRuntime]
```

### 4.1 Boundary 1: `block <-> host` (`core::rpc` v1)

In-process 1P (`InprocFactory`) and out-of-process 3P plugins speak the exact
same
`core::rpc` v1 contract. Zero-code declarative blocks (`imp.view@1`,
`imp.doc@1`, `imp.markdown@1`) require **no** plugin process: a host-resident
`DeclarativeBlockRuntime` serves them directly from `Store` + `surface_verify`.
Static declarations live in `[[ui.blocks]]` and `[[ui.openers]]` inside
`plugin.toml` (parsed strictly outside `core/`; full example in §7.1).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Direction & Method | Mode | Request -> Response | Notes |
|---|---|---|---|
| Host -> `blocks/catalog` | Unary (opt.) | `{}` -> `{ kinds: BlockKind[] }` | Dynamic descriptors complementing static `[[ui.blocks]]`; clamped to manifest capability ceiling. |
| Host -> `blocks/create` | Unary | `{ instance_id, kind, params, caller_meta, client_op_id }` -> `{ state, title?, selection?, receipt? }` | Fresh instance creation; validated against `params_schema`. |
| Host -> `blocks/restore` | Unary | `{ instance_id, kind, params, state, state_version }` -> `{ ok, state_patch?, migrated_version? }` | Post-restart or `params`-update rehydration; never conflated with `create`. |
| Host -> `blocks/call` | Unary / stream | `{ instance_id, kind, method, args, caller_meta, client_op_id?, expected_version? }` -> `{ value, state_patch?, undo_hint?, receipt? }` | Validated against kind's `MethodSpec` via `validate_json_schema`; streams use `done: false`. |
| Host -> `blocks/render` | Unary / stream | `{ instance_id, kind, paradigm, version, active_features, size_slot?, catalog_id?, since_seq? }` -> snapshot or `UiPatch[]` | Dynamic `imp.{view,doc,markdown}@1` / `a2ui@1`; patch streams terminate in `doc.commit`. |
| Host -> `blocks/open_probe` | Unary | `{ kind, items, target_index, existing_instance_id? }` -> `{ decision: "accept" \| "decline" \| "refuse", params?, reuse_instance_id?, reason? }` | Side-effect-free trial before placing a pane (§4.3). |
| Host -> `blocks/checkpoint` | Unary | `{ instance_ids }` -> `{ patches }` | Bounded within `shutdown_grace` before restart or stop. |
| Host -> `blocks/close` | Unary | `{ instance_id, phase: "suspend" \| "resume" \| "destroy", reason }` -> `{ ok }` | Maps to `soft_closed`, undo restore, and final reap. |
| Host -> `blocks/stream_open` | Unary (M4) | `{ instance_id, paradigm, version, mode }` -> host-local stream handle | Never exposed directly to any client; brokered via stream ticket (§4.2). |
| Block -> `blocks/state_patch` | Reverse RPC | `{ instance_id, expected_version, patch }` -> `{ version, seq }` | CAS RFC 7396 patch strictly on the plugin's *own* instance (`state`, `selection`, `label`, `receipt`, monotone-up `tainted`); else `RpcErrorCode::Forbidden`. |
| Block -> `blocks/request_open` | Reverse RPC | `OpenIntent` -> `{ instance_id?, decision }` | Submits a decoupled open intent (§4.3). |
| Block -> `ui/prompt` | Reverse RPC | Extended `UiPromptRequest` -> `UiPromptResponse` | Reuses `packages/services/src/input_bridge.rs`; adds optional `instance_id`, `target` (`human:<id>` \| `role:<r>`), `affordance`, `fallback`, `requires_paradigm`, `interrupt_class`; pairs with `waiting:<target>`; returns authenticated `responder_principal` + `provenance`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Existing `plugin/hello`, `config/reload`, `event/handle`, `event/observe`,
`plugin/shutdown`, `rpc/methods`, `rpc/cancel`, `event/emit` (validated against
`event_schemas` + `emit_allow` + `Capability::EventsEmit`), `store/table_*`
(ACL-checked), and `tools/{list,call}` (`Capability::ToolsInvoke`) continue
unchanged.

**Three-lane ordering (no head-of-line blocking):** *(a)* per-instance and
per-workbench serialized FIFO for state-mutating calls, layout edits, and
ordered input; *(b)* bounded concurrent lane for `read` calls and
`blocks/render` streams; *(c)* non-blocking control/reply lane for `rpc/cancel`,
`ui/prompt` responses, `drive_reply`, and `plugin/shutdown`.

### 4.2 Boundary 2: `block <-> client` (Per-`ViewAttachment`)

-   **HTTP control plane (all authenticated):**
    -   `GET /api/blocks/catalog` (`generation` + `ETag`, Stage-A filtered) and
        `GET /api/blocks/llms.txt` (sanitized Markdown summary).
    -   `GET|POST /api/blocks`, `GET|PATCH|DELETE /api/blocks/{id}`,
        `POST /api/blocks/{id}/restore` (undo soft-close),
        `POST /api/blocks/{id}/call` (replaces dot-rejecting
        `/api/plugins/widgets/{plugin}/{kind}/action`; supports `client_op_id` +
        `op_dedupe`), `GET /api/blocks/{id}/render`, and
        `POST /api/blocks/open`.
    -   `GET|PATCH /api/workbenches/{id}` (CAS on `Node.version`; supports
        atomic multi-block create + place).
    -   `GET /api/actors/{principal}/interface` (caller-filtered
        `ActorInterface`, §4.4).
-   **SSE `/api/events`:** Reuse `store_event` (for `block`, `workbench`, and
    `actor_profile` deltas), `plugin_status` (enriched with `next_retry_at_ms`,
    `latched_error`, and split `host_message`/`plugin_detail`),
    `frontend_reload`, and `ui_drive_req`, plus `block_catalog`
    (`{ generation }`) and `block_patch` (ephemeral streaming `UiPatch` batches
    carrying `ui_construct` stages and dynamic renders).
-   **`imp.module@1` bridge:** `BlockContext` extends `WidgetContext` with
    `instanceId`, `kind`, `availability`, `selection` (read/set),
    `call(method, args, opts?)`, and `open(intent)`. `state.local` is scoped to
    `block:${instanceId}` (closing G8).
-   **`imp.doc@1` / `imp.view@1` bridge:** `mountDocument` + `applyPatch`
    (`clients/web/core/mount.ts`), extending `DeclarativeCommand.op` from `CommitOp` to
    `CommitOp | { call: { method: string; args?: Record<string, JsonValue |
    BindingExpr> } }` gated by `plugin.action:<kind>.<method>`, plus an `open`
    action binding.
-   **Unified `imp.frame@1` bridge & cap-scoped assets (closing G3, G4):**
    -   Collapse `clients/web/core/transports/frame.ts` (`{ p: 'imp-frame-v1', t }`) and
        `clients/web/components/frame.ts` (`FrameBridgeMsg` `{ v: 1, type }`) onto one
        `{ v: 1, type }` `MessageChannel` envelope (wrapping `window.impFrame`
        and deleting the dead duplicate envelope to reclaim `@imp/core` bytes).
    -   Add `probeOp` and capability-filtered `sub`/`unsub` to `frame.state`,
        plus `frame.open`, `frame.selection`, `host.params`,
        `host.availability`, and `Mod+Shift+p`/`Mod+Shift+f` chord forwarding in
        `clients/web/src/frame.rs` (retiring the bespoke `escapeToken` wrapper in
        `packages/swarm/ui/message_body.ts`). Keep `frame.confirm` strictly
        forbidden (quarantined as `forbidden_confirm`).
    -   Serve immutable capability-scoped assets at
        `/plugin-assets/<plugin>/<sha16>/<cap>/<rel...>` and
        `/user-assets/<sha16>/<cap>/<rel...>`, gated by a `FrameRegistry`-minted
        128-bit `<cap>` (mounted outside `auth_middleware`, emitting
        `Access-Control-Allow-Origin: *` and
        `Cross-Origin-Resource-Policy: cross-origin` *only* for that
        single-frame `<cap>` prefix, plus strict MIME and
        `X-Content-Type-Options: nosniff`). Keep authenticated
        `/plugin-assets/<plugin>/<sha16>/` at `CORP: same-origin`, and bind
        `PendingFrame` to the minting `principal` alongside `origin` for audit
        and revocation.
-   **`mcp.app@2026-01-26` (SEP-1865 lifecycle):** JSON-RPC 2.0 on
    `<imp-frame>`. Flip `_mcpInit` **only** upon receiving
    `ui/notifications/initialized` (zero host messages beforehand). Wire
    `ui/notifications/{tool-input-partial,tool-input,tool-result}`,
    `ui/notifications/{tool-cancelled,size-changed,host-context-changed}`,
    `ui/resource-teardown`, `ui/request-display-mode` (intersected with host
    `availableDisplayModes`), `ui/open-link` (routed through `isSafeUrl` +
    opener/confirm gate), `ui/update-model-context` (deferred, deduped,
    untrusted-tagged), and `ui/message` (door-gated, never a silent no-op).
-   **Principal-bound stream tickets (`imp.stream.*@1`, M4):**
    `POST /api/blocks/{id}/stream-ticket` mints a single-use, short-TTL
    (`<= 30 s`), 128-bit CSPRNG ticket bound to
    `(principal, origin, instance_id, paradigm, subprotocol)`, redeemed on a
    dedicated WebSocket or chunked-HTTP endpoint with subprotocol pinning,
    replay rejection, and a hard per-connection byte-lag cutoff
    (close-and-resync rather than silent drop).

### 4.3 Boundary 3: `block <-> block` (Host-Brokered Composition)

1.  **Decoupled openers (`[[ui.openers]]`):**
    -   Plugins declare `{ kind, match: { mimes?, node_kinds?, tags?, schemes?
        }, priority: "default" | "option", many?: bool, reuse?: "new" |
        "focus_existing", placement?: "split_auto" | "tab" | "drawer" | "float"
        | "inline" | "detached" }`.
    -   The server determines MIME from stored blob/file bytes + extension
        (caller-supplied MIME is only a hint). `http:`/`https:` always traverse
        an explicit external-link safety gate and never auto-open in an iframe.
    -   **Resolution order:** explicit `with` (if allowed) -> per-human
        `HumanSurfaceProfile.opener_overrides` (bounded by operator trust/ring
        ceilings) -> operator `config.toml` `[ui.openers]` override -> matcher
        specificity (exact `node_kind`/scheme/MIME > `type/*` > `*/*`) ->
        `priority` (`default` > `option`) -> trust ring (Ring 1 before Ring 2/3
        unless user opted in) -> lexical `kind`.
    -   **Trial-before-place:** The host invokes `blocks/open_probe` on
        candidates in order (lazily launching a stopped plugin and holding the
        intent until ready). `accept` creates or focuses the block, places it,
        and records an `opened_from` `TypedEdge`; `decline` advances to the next
        candidate; `refuse` halts immediately with an explicit error (no silent
        fallback on policy refusal); zero matches returns `E_NO_OPENER`. Nothing
        flashes in the workbench until accepted. First migration target: replace
        `swarm.feed`'s bespoke `aux://` reader dialog
        (`packages/swarm/ui/message_body.ts`) with a `knowledge.viewer` opener.
2.  **Two-tier selection & shared context (zero `Store` spam):**
    -   *Committed semantic selection:* bounded (`<= 4 KiB` per principal)
        `SelectionRef[]` (`{ ref, kind, mime?, label?, range? }`), updated on
        explicit/debounced selection via `blocks/state_patch` (or `PatchNode`)
        and emitting `block.selection_changed`. Keyed by `principal`
        (`selection[human:<id>]`, privacy-filtered per `privacy_policy`) so
        concurrent humans and agents never clobber one another (default lookup:
        `initiating_principal`, else `last_active` in `SingleUser`; OD-4).
        Agents read it with `0` open tabs; sibling blocks subscribe via `Store`
        or a `follows_selection` `TypedEdge`.
    -   *Ephemeral hover/brush/caret:* strictly client-local reactive signals
        (e.g., `<imp-plot syncKey>`), `0` server writes.
    -   *Model-context hints:* `ui/update-model-context` (and
        `BlockContext.setModelContext`) stores a bounded, deduped, deferred
        summary attached only on the next user-initiated turn — never starting
        an autonomous turn, and stamped `untrusted` whenever the source is Ring
        2, Ring 3b, or `tainted`.
3.  **Semantic, realm-aware drag/drop & clipboard:**
    -   Blocks declare `drags: bool` and `accepts: string[]` (MIME types and
        `NodeKind`s). Offers carry semantic `item_id` / `Handle` / `blob_id`
        references, never pixel or cell `(x, y)` coordinates.
    -   The host mints an opaque, gesture-gated, single-drop `TransferOffer`
        listing offered types; the target picks one mutually supported type.
        Source capability tokens are **never** forwarded to the target.
    -   Local filesystem paths transfer **only** when source and target share a
        verified server-assigned `fs_realm_id` and the target already holds
        matching `fs` capability; otherwise the host relays bytes via
        content-addressed `blob_id` (`<= 2 MiB`) or M4 `imp.stream.bytes@1`. On
        mobile, `crossInstanceHandleForbidden` (`BridgeEnvelope.swift`) remains
        absolute; cross-instance transfers require a gesture-gated Zone A broker
        (`ImpHost` share).
4.  **Three composition modes (no nested window managers):**
    -   *Macro (spatial):* host-owned workbench tree.
    -   *Micro (dataflow):* shared `Store` graph + `TypedEdge`s (`opened_from`,
        `follows_selection`, `aggregates`, `owns_trigger`, `derived_from`).
        Multi-source dashboards compose via an explicit headless aggregator
        block (or scheduled `cron` writer) feeding 1-source glanceable blocks.
    -   *Inline embed -> pin:* Omni-Chat embeds a `block_id` (or ephemeral
        `imp.view@1` preview) with 1-tap `[Allow & Pin]` promoting it to a
        workbench pane. Nested `<imp-frame>` stays forbidden (`frame-src 'none'`
        in `clients/web/src/frame.rs`).

### 4.4 Boundary 4: `block <-> agent` & `agent <-> human` (`ActorInterface`)

Boundary 4 separates **three** non-overlapping surfaces: calling a *block* (4a),
driving a *specific open tab* (4b), and calling a *human actor* through the API
their UI exposes (4c).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Dimension | (4a) Headless Block Methods | (4b) Client-Local UI Actions | (4c) Human-Actor API (`ActorInterface`) |
|---|---|---|---|
| **Requires live tab?** | **No** (`0` clients, detached, or remote). | **Yes** (`503 E_NO_UI_CLIENT` / `409 E_AMBIGUOUS_CLIENT`). | **No for durable affordances** (parks in `Inbox` + `waiting:human:<id>`); **yes only for `async_mode: "live_only"`** (else degrades/parks). |
| **Examples** | `get_selection`, `set_filter`, `open_path`, `toggle_item`, `increment`, `export_csv`, `refresh`. | `focus`, `scroll_to`, `layout.zoom`, local drawer/theme, `ui.inspect`, `ui.act`, guest-frame tools (`pane_<fid>_<name>`). | `prompt`/`form`/`pick`, `approve`/`door_gate`, `review_diff`, `annotate_region`, `rank_options`, `digest`, plus coarse `presence`/`focused_block_id`/`selection[principal]`. |
| **Addressing & scope** | Bound to **`BlockKind`** (never whole plugin; zero `not_supported` stubs), invoked with `instance_id`. | Bound to **`(principal, tab_id, pane_id, ref/key/itemKey)`** with `expectEpoch` TOCTOU guard (`clients/web/core/drivable.ts`). | Bound to **`human:<id>`** (or `role:<r>`), optionally anchored to `block_id`; resolved across that human's authorized `ViewAttachment`s + `Inbox`. |
| **Transport & auth** | `block_*` meta-tools, `POST /api/blocks/{id}/call`, `EmitRouter` `block://<id>`, `blocks/call`; `TrustedContext` + role `ToolPolicy` + `op_dedupe`. | `api_ui_drive.rs` (`x-imp-turn-token`, constant-time `reply_nonce`, **principal-scoped**) + `clients/web/core/webmcp/` (`<= 32` tools, `E_HUMAN_ACTIVE`, `Mod+Period` stop). | `get_input` / `ui/prompt` -> Store `Inbox` (`input.requested` ↔ `input.responded`), `human://<id>` / `ui://human:<id>`, `GET /api/actors/{principal}/interface`; RBAC + `privacy_policy` + `AttentionCap` + `isTrusted` reply. |
| **Visibility & palette** | `visibility: ("model" \| "app" \| "user")[]` (default `["model", "app"]`); fixed-arg `commands[]` project into `/` omnibox & keymaps. | `CommandSpec.expose: { omnibox?, webmcp?: 'direct' \| 'inspect' \| 'never' }`. | `BlockKind.affordances[]` intersected with `PrincipalRole`, `DeviceScope`, and `privacy_policy`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**`ActorInterface` schema (host-derived, read-only, caller-filtered):** The host
synthesizes `ActorInterface` for each `human:<id>`; neither a plugin nor an
agent may self-assert it. It layers *durable* affordances (always reachable at
`0` surfaces: baseline `Inbox` `input_request`, `review_request`, `digest`, plus
`tool_access_request` / `elevation_request` / `one_way` approval gates **only**
when the human's `PrincipalRole` and `TenancyMode` can authorize them,
`human://<id>` notifications, and `async_mode: "inbox"` block affordances) with
*live* attached-surface affordances and privacy-gated signals:

```ts
export interface HumanAffordance {
  name: string;                        // e.g. 'annotate_region', 'review_diff'
  description: string;                 // host-sanitized (no links/bidi/ctrl)
  block_kind?: string;
  block_id?: string;
  input_schema: JsonSchema;
  output_schema: JsonSchema;
  required_paradigms?: string[];
  required_modalities?: Modality[];
  fallback: 'form' | 'markdown_prompt' | 'park_until_capable' | 'unavailable';
  async_mode: 'inbox' | 'live_only';
  min_role?: 'guest' | 'member' | 'admin' | 'owner';
  interrupt_class: InterruptClass;
}

export interface ActorInterface {
  principal: `human:${string}`;
  role: 'guest' | 'member' | 'admin' | 'owner';
  durable_affordances: HumanAffordance[];
  live?: {                             // omitted when privacy_policy === 'none'
    presence: 'active' | 'idle' | 'away' | 'offline' | 'dnd';
    attention_headroom?: { parkable_ok: boolean; urgent_remaining: number };
    paradigms?: Array<{ paradigm: string; version: number }>;
    modalities?: Modality[];           // functional only; zero AT diagnostics
    accept_media?: string[];
    affordances?: HumanAffordance[];
    focused_block_id?: string;         // only shared/authorized blocks
    selections?: Record<string, SelectionRef[]>; // block_id -> own selection
  };
}
```

**Five-step lifecycle for calling a human (async, capability-negotiated RPC):**

1.  *Discover (optional):* Read `GET /api/actors/{principal}/interface` (or call
    directly with `fallback`) to pick the richest affordance `human:<id>`
    actually exposes (e.g., `annotate_region` on a desktop vs.
    `form`/`markdown_prompt` on a semantic-text/voice surface).
2.  *Gate:* Verify caller `TrustedContext` + RBAC (permitted to address
    `target`), `min_role` (refuse routing an `Owner`-only gate to a
    `Member`/`Guest`), taint (frame untrusted payloads visually as data; block
    prompt-injected approval spoofing), and `AttentionCap` +
    `HumanSurfaceProfile.attention_policy` (`passive` updates silently;
    `parkable` queues in the Inbox badge without interrupting typing; `urgent`
    interrupts/pushes are rate-limited like a `one_way` notification).
3.  *Negotiate & route:* If an attached surface satisfies `required_paradigms`,
    `required_modalities`, and `DeviceScope`, render the live block affordance
    (parking quietly while `isHumanActive()` is true, `clients/web/core/dispatch.ts`).
    Otherwise apply `fallback`: degrade to `imp.view@1` `form` or
    `imp.markdown@1` `markdown_prompt`, hold in `Inbox` tagged
    `requires_paradigm` (`park_until_capable`) until a capable surface attaches,
    or return `E_AFFORDANCE_UNAVAILABLE`. At `0` attached surfaces, persist to
    `Inbox`, emit `input.requested` on `human://<id>`, optionally send an
    E2EE/zero-content `wake` push ([`mobile-native.md`](mobile-native.md)), and
    atomically set `waiting:human:<id>` (`wait.opened`).
4.  *Zero-token park:* The calling agent suspends via `turn.parked`
    (`TurnParkedPayload.wake_on`) or `wait` on `input.responded` /
    `wait.resolved` — zero polling and zero burned tokens.
5.  *Target-scoped first-answer-wins resolution:* Across `human:<id>`'s own
    eligible devices (or any eligible member when `target = "role:<r>"`), the
    first verified human reply (`isTrusted` + `350 ms` guard on `one_way`;
    **never** invocable via `ui.act`) is validated against `output_schema`,
    committed via CAS under the **authenticated responder's `Caller`**, stamped
    with `{ responder_principal, provenance }`, clears `waiting:human:<id>`
    (`wait.resolved`), and dismisses across all other devices.

**Constant-size (`O(1)`) agent tool surface:** Avoid flooding prompts with
`N_instances × M_methods` or `N_humans × K_affordances` tools. Expose **5 core
block meta-tools** — `block_list`, `block_inspect`, `block_call` (enforcing the
target method's effective `DoorClass`, `capabilities`, `visibility ∋ "model"`,
and taint clamp — never bypassing `ToolPolicy`), `block_open`, and `block_close`
— alongside `ui_construct`, extended `get_input`/`ui/prompt` + `agent_send`
(`human://<id>`), and **1** read-only `actor_interface` tool (or
`block_inspect(actor=...)`; OD-9). Agents can `wait` on `StoreEvent`s targeting
`node:<block_id>` or `human:<id>` at `0` tokens and emit to
`block://<instance_id>` on `EmitRouter` (avoiding MCP Apps `ui://` collision).

**Four-tier schema discovery:**

1.  *Pre-auth (`/.well-known/impromptu`, `/api/hello`):* Add only `"blocks.v1"`
    to `DISCOVERY_CAPABILITIES` and `DISCOVERY_CAPABILITIES_DEVICE_AUTH`
    (`clients/web/src/server.rs`) — **zero** plugin, block, or human-actor inventory.
2.  *Static UI authoring (`GET /custom-elements.json`, `GET /llms.txt`):* Leave
    deterministic CEM 2.1.0 and `clients/web/dist/llms.txt` (`<= 16 KiB`) untouched.
3.  *Live authenticated catalog & actor interfaces (`GET /api/blocks/catalog`,
    `GET /api/blocks/llms.txt`, `GET /api/actors/{principal}/interface`):*
    `generation`-versioned, `ETag`-cached, filtered by role/trust/`visibility`
    and `privacy_policy`, stripping control/bidi chars, Markdown links, and URLs
    from plugin-authored descriptions (matching `sanitizeToolDescription` in
    `clients/web/core/webmcp/registry.ts`).
4.  *Introspection & Store:* `rpc/methods`, `imp inspect`, and optional
    read-only `tool:<name>`-style Store projection
    ([`tool-access.md`](tool-access.md)).

**WebMCP & UI-drive alignment (G7, G11):** Wire `createWebMcpRegistry`,
`attachServerWebMcp`, and `attachBrowserWebMcp` into `shell.ts`; align
`MAX_UI_DRIVE_BODY_BYTES` (`64 KiB`, `clients/web/src/api_ui_drive.rs`) with
`MAX_REPLY_BYTES` (`256 KiB`, `clients/web/core/webmcp/server.ts`); scope `TurnGrant`,
`UiTabInfo`, `live_tabs()`, `select_tab()`, and `dispatch()` by authorized
`principal`; and update `clients/web/core/webmcp/browser.ts` for the W3C WebMCP CG-DRAFT
(`window.toolManager.registerTool`, `document.modelContext.getTools`,
`ToolExecuteCallbackOptions.signal`, and `untrustedContentHint` /
`consequentialHint` alongside `readOnlyHint`, keeping feature detection for
`requestUserInteraction`).

--------------------------------------------------------------------------------

## 5. Identity, State Strata, Lifecycle, LKG & Workbenches

### 5.1 Four-Level Identity & `Store` Graph Schema

1.  **`Plugin` (provider):** e.g., `swarm`, `tasks`, `fs`, `knowledge`, or
    `local` (`RESERVED_LOCAL_PLUGIN_NAME`, `core/src/plugin/validate.rs`) for
    user/agent-authored declarative bundles. Owns process lifecycle,
    `TrustRing`, `[capabilities]`, and `[[groups]]`.
2.  **`BlockKind` (`<plugin>.<name>`):** Matches `WidgetManifest.kind`
    (`^[a-z][a-z0-9_-]{0,31}\.[a-z][a-z0-9_-]{0,47}$`, `clients/web/core/widgets.ts`).
    Owns `params_schema`, `state_schema`, `representations[]`, `methods{}`,
    `events{}`, `commands[]`, `affordances[]`, `openers[]`, `drags`,
    `accepts[]`, `capabilities`, `cardinality` (`multi` [default] | `singleton`
    | `singleton_per_target`), and `keep_alive_detached` (default `false`).
    Starter-gallery templates are named `presets` (default `params` + `spec`),
    not a separate method-owning layer.
3.  **`BlockInstance` (`blk_<uuidv7>`, or `blk_sys_<slug>` for seeded
    defaults):** `TypedNode` (`NodeKind = "block"`) in `Store`, excluded from
    chat posts alongside `workbench` and `actor_profile` in
    `EXCLUDED_CHAT_POST_TAGS` (`packages/swarm/ui/graph.ts`).
4.  **`ViewAttachment` (`(principal, client_id, pane_id, block_id)`):**
    Ephemeral, principal-bound binding of a pane, inline chat slot, float,
    voice/CLI session, or OS widget to a `BlockInstance`. Holds authenticated
    `principal` (`human:<id>`), `device_scope`, negotiated
    `(paradigm, version, active_features)`, `display_mode`, `size_slot`, scroll,
    and focus. One `BlockInstance` supports `0`, `1`, or `N` simultaneous
    `ViewAttachment`s.

```ts
export interface BlockInstanceBody {   // TypedNode: NodeKind = 'block'
  kind: string;                        // '<plugin>.<name>'
  plugin: string;
  label?: string;
  lifecycle: 'preview' | 'constructing' | 'active' | 'soft_closed' | 'closed';
  placement: 'placed' | 'detached';
  params: JsonObject;                  // validated by params_schema
  state: JsonObject;                   // validated by state_schema
  selection?: Record<string, SelectionRef[]>; // keyed by principal (<= 4 KiB)
  spec_ref?: string;                   // declarative/agent-authored bundle ref
  prev_spec_ref?: string;              // retained for 1-tap [Revert] / [Undo]
  staged_spec_ref?: string;            // held pending widening-diff review
  ring: '1a' | '1b' | '2' | '3a' | '3b'; // server-assigned, ProtectedWrites
  trust: 'first-party' | 'sandboxed';  // server-assigned, ProtectedWrites
  granted_manifest: CapabilityManifest; // human/server-only, ProtectedWrites
  tainted: boolean;                    // monotone-up for non-human callers
  receipt?: ProofReceipt;
  soft_close_expires_ms?: number;
}
```

Registered `GraphSchemaRegistry` `TypedEdge`s (all matching
`GRAPH_KIND_PATTERN`, [`store.md`](store.md) §1): `placed_in`
(`block -> workbench`), `opened_from` (`block -> block | message | node`),
`owns_trigger` (`block -> cron_trigger`), `follows_selection`
(`block -> block`), `aggregates` (`block -> block | node`), and `derived_from`
(`block -> message | node`).

### 5.2 Four-Way State Separation

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Stratum | Examples | Storage Location | Durability & Mutation |
|---|---|---|---|
| **1. `params`** *(options)* | Target `path`, `thread_id`, `task_id`, `store_id`, `query` preset, `source` binding | `BlockInstance.body.params` (validated by `params_schema`) | Durable; set at `blocks/create`, updated only via explicit `PATCH /api/blocks/{id}` (re-validated, applied via `blocks/restore` or kind method). Distinct from view-local URL filters. |
| **2. `state`** *(canonical)* | Counters, checklists, streaks, active folder, committed `selection`, `ProofReceipt` | `BlockInstance.body.state` (validated by `state_schema`); **domain entities stay in their own `Store` nodes/tables** | Durable across reload, restart, sign-out, permission edits, and devices; mutated via CAS `CommitOp::PatchNode` (RFC 7396). |
| **3. `local.persisted`** *(device)* | Unsent drafts, scroll anchors, collapsed disclosures, `PerTierLayoutDeltas`, user paradigm override | `imp-ui-v2` IDB partitioned by `(instance_id, principalHash, storeId)`, keyed `block:${instanceId}:${k}` | Per-device; wiped on sign-out/disconnect (`purgeInstance`). Eliminates `widget:${req.kind}` cross-instance collision (G8). |
| **4. `cache` / `local.transient`** *(ephemeral)* | Server: parsed indexes, open fds, cursors. Client: hover/brush, IME, spring state, virtualizer window | Process RAM / client `local('transient', ...)` | Discarded on restart/eviction; never written to `Store` or IDB. Execution traces stay in `Tape`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

*Orthogonal actor-scoped stratum:* `HumanSurfaceProfile` lives in `Store` as an
`actor_profile` `TypedNode` keyed by `human:<id>` — outside any single
`BlockInstance` and outside device-local IDB — so a human's personal API travels
across their devices without polluting shared `BlockInstance.state`.

### 5.3 Lifecycle, `owns_trigger` Reaping, Availability & Non-Blanking LKG

```text
preview / constructing (shell -> skeleton -> controls -> live)
      |  [Allow & Pin] (or direct create for already-granted kind)
      v
    active  (placement: detached <--> placed;
      |      auto-sleep pollers when 0 attachments && !keep_alive_detached)
      |  close (undoable_ttl_ms, default 30_000, capped <= 300_000)
      v
  soft_closed --[restore / undo before expiry]--> active
      |  TTL expiry or force-destroy
      v
    closed  (blocks/close(destroy) + auto-reap owns_trigger CronTriggerNodes)
```

-   **Lifecycle-bound background tasks:** Every block-owned `CronTriggerNode` is
    linked by an `owns_trigger` `TypedEdge` (`block -> cron_trigger`). On
    `soft_closed`, the host pauses it via `store_set_trigger_status`
    (`packages/automations/src/trigger.rs`); on `restore`, it resumes; on
    `closed`, a
    `store.commit.after` reaper deletes it via `store_delete_trigger` so
    orphaned jobs never burn quota silently. Enforce explicit per-block
    token/run/CPU/timeout budgets and auto-sleep unviewed watchers when
    `attachments == 0 && !keep_alive_detached`.
-   **Orthogonal `availability` (never destroys the pane):** Projected from
    `PluginHost`'s `PluginRunState` and
    `BackoffState.{next_retry_at, latched_error}`: `{ status: "ready" |
    "starting" | "degraded" | "unavailable" | "disabled", reason, retry_at_ms?,
    reload_pending, host_message, plugin_detail? }`. `host_message` is strictly
    server-authored (never embeds plugin text); `plugin_detail` is sanitized,
    single-line, `<= 256 B`, and rendered as untrusted text. During `starting`,
    bounded RPCs wait briefly up to timeout; during `unavailable`/`disabled`,
    calls fail fast with `E_BLOCK_UNAVAILABLE`.
-   **Double-buffered reload & LKG recovery (closing G8):**
    -   *Server:* If `compute_spawn_hash` matches, reload in place via
        `config/reload`; otherwise run `blocks/checkpoint` -> restart ->
        `blocks/restore` -> emit `plugin_status` +
        `block_catalog { generation }`. Watch/hash transitive plugin files, not
        only `plugin.toml` or the entry file.
    -   *Client:* Never call `wipe()` before `boot()`. Mount the candidate into
        a hidden sibling container and swap **only** once ready. On schema,
        render, source, crash, CSP violation, or `unavailable` errors, keep the
        **LKG** DOM/Store snapshot visible (marked `inert` while its backend is
        down; never blank and never fake-fresh) plus a crisp status banner,
        `[Retry]`, `[Revert to previous version]` (restoring `prev_spec_ref`),
        and 1-tap `[Fix with Impromptu]` (seeding a targeted repair turn with
        `surface_verify` / `block.error` / `block.csp_violation` JSON,
        superseding `widget.error` / `widget.csp_violation`), logging structured
        friction events into reliability counters
        (`packages/insights/src/friction.rs`).
    -   *Memory bound:* Cap live parked background views (`maxKeepAlive: 6`,
        matching `default.layout.json`). CSS-grid park active `<imp-frame>`s
        across resizes, and evict LRU hidden frames cleanly after
        `ui/resource-teardown`, restoring from `Store` + `local.persisted`.

### 5.4 Personal & Shared Revisioned Workbenches & Forward Compatibility

-   **Structure-only `workbench` `TypedNode`:** Stores `id`, `title`,
    `scope: "personal" | "shared"` (default `"personal"`, OD-10), `owner`
    (`human:<id>` for personal; shared/role-scoped for collaborative),
    `spaces[]` (dynamic tabs/views replacing closed `WorkbenchViewId`, seeded
    with the existing 6 default spaces: `chat`, `tasks`, `flywheel`, `quota`,
    `agents`, `settings`), `layout: LayoutDocument` (reconciled with
    `clients/web/core/layout.ts`, adding `blockId` to `LayoutNodeProps` so `<imp-pane>`
    binds an instance, not merely a kind), and `soft_closed[]` (extending
    `ClosedPaneEntry`, `MAX_CLOSED_PANES = 10`). `Store`'s CAS `Node.version`
    **is** the monotonic revision (no second counter).
-   **Atomic multi-block placement:** Probe/create out-of-process instances
    first; commit
    all `block` nodes, `placed_in` `TypedEdge`s, and the `workbench` `PatchNode`
    (`Precondition::NodeVersion`) in one `Store` transaction. On any failure,
    call `blocks/close(destroy)` on every already-started instance.
-   **Per-human & per-device independence:** `human:alice` and `human:bob` may
    each place the *same* `BlockInstance` into their own `personal` workbench or
    attach to one `shared` workbench. Each `(principal, device)` keeps its
    active `space`/view in `local.url` and its `PerTierLayoutDeltas`
    (`wide | medium | compact | mobile`) in `local.persisted`, so collapsing a
    split or minimizing a float on mobile never mutates desktop or another
    human's layout.
-   **Calm chrome invariants ([`workbench.md`](workbench.md)):** Preserve
    eyes-top/hands-bottom icon-only chrome, `chrome: "none"` on bars,
    `chrome: "quiet"` on content panes (`0` permanent titlebars),
    `MAX_TOP_STATUS_SLOTS = 2`, `MAX_FREE_FLOATS = 3`, `MAX_LAYOUT_DEPTH = 16`,
    and the strict two-shortcut default (`Mod+Shift+f`, `Mod+Shift+p`).
-   **Asymmetric forward compatibility:** Client-read catalog and workbench
    enums declare explicit unknown-value fallbacks (unknown `paradigm` -> skip;
    unknown `placement` -> `detached`; unknown `availability.status` ->
    `unavailable`; unknown `priority` -> `option`; unknown `split.mode` ->
    `tabs`; unknown `accepts` entry -> skip). Untrusted security/input contracts
    (`BlockManifest`, `CapabilityManifest`, `ViewSpec`, `UiDocument`,
    `FrameMintRequest`, `UiPromptRequest`) keep strict `deny_unknown_fields`.

--------------------------------------------------------------------------------

## 6. Trust Rings, Multi-Human Isolation, Doors, Offline & Mobile

### 6.1 Trust Ring × Browser Tier × Paradigm Matrix & Boundary Fixes

[`concentric-trust-rings.md`](concentric-trust-rings.md) §2 maps onto
`WidgetTrust`'s strict **two-tier** browser origin model (`clients/web/core/widgets.ts`).
`TrustRing` is assigned solely by the server from `BundleCatalog` /
`StackProvenance`, never self-asserted by a manifest:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Ring | Provenance | Browser `WidgetTrust` | Allowed Paradigms | Default Capabilities & Isolation |
|---|---|---|---|---|
| **Ring 0** | `core/`, `clients/web/{theme,core,components}`, `clients/web/src/` host | TCB | Mechanism only (no domain blocks) | Frozen substrate; owns `sealConfirmHandler`, CSP, `FrameRegistry`, `ProtectedWrites`. |
| **Ring 1a / 1b** | Compiled-in OSS `packages/*` & distro 1P (`is_builtin && !cmd_overridden`) | `first-party` | All (`imp.module@1`, `frame`, `mcp.app`, `doc`, `view`, `markdown`, `stream.*`) | `grant_manifest = true` only from compiled bundle; reserved namespace (anti-shadowing unless Ring 3a `replace = true`); main-frame `ImpHost` in Zone B. |
| **Ring 2** | External 3P out-of-process `plugin.toml`, MCP servers / MCP Apps | `sandboxed` | `imp.frame@1`, `mcp.app@2026-01-26`, `imp.doc@1`, `imp.view@1`, `imp.markdown@1`, `stream.*` *(explicit host-granted stream cap)* — **no `imp.module@1`** | `grant_manifest = false`, `allow_in_subagent = false`; browser `sandboxed` manifests forbid `agent.spawn`, `shell`, and wildcard `reads`/`writes`/`plugin.action:*`; **no `ImpHost`**. |
| **Ring 3a** | Operator `~/.config/impromptu/` & human-pinned `ui_construct` blocks | `sandboxed` *(OD-5)* | `imp.frame@1`, `mcp.app@2026-01-26`, `imp.doc@1`, `imp.view@1`, `imp.markdown@1`, `stream.*` *(explicit host-granted stream cap)* — **no `imp.module@1`** | Explicit per-block `granted_manifest` approved via `[Allow & Pin]` or `config.toml`; **no `ImpHost`**. |
| **Ring 3b** | Untrusted repo-local `.impromptu/` & unpinned/tainted block previews | `sandboxed` + `tainted: true` | **Declarative only:** `imp.view@1`, `imp.doc@1`, `imp.markdown@1` *(+ optional M4 `a2ui@1`)* | Clamped to `DoorClass::Read` (`clampTaintedManifest`); executable `cmd` and `imp.frame@1` disabled until explicit `trust.json` or human `[Allow & Pin]`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

(*Note on inline chat HTML:* existing `<html-inline>` / `<html-widget>` message
embeds in `packages/swarm/ui/message_body.ts` are host-wrapped, zero-capability
`<imp-frame>` previews with `display_mode = "inline"`, `capabilities: []`,
`connect-src 'none'`, and `tainted: true`; they are distinct from Ring 3b block
manifests, which remain strictly declarative-only until trusted.)

**Seven mandatory boundary invariants:**

1.  **No non-1P main-frame `import()` (G1):** Emit server-assigned `trust` and
    `ring` on `/api/mvp/plugins`; omit main-frame `entryUrl` whenever
    `trust !== 'first-party'` (serving declarative `[[ui.blocks]]` descriptors
    instead); enforce `allowFirstParty: false` for all non-1P registrations; and
    require `Capability::Widgets` for out-of-process block exposure.
2.  **Cap-scoped sandboxed frame assets (G4):** Serve opaque-origin frame assets
    solely through the single-frame `<cap>` routes defined in §4.2, leaving
    authenticated `/plugin-assets/<plugin>/<sha16>/` at `CORP: same-origin`.
3.  **Anti-self-escalation (`ProtectedWrites`):** Reject non-human `Caller`
    writes (`node_put`, `PatchNode`, `AddTags`) that alter
    `BlockInstance.{granted_manifest, trust, ring}`, flip
    `tainted: true -> false`, promote `preview -> active` when permissions
    widen, or modify reserved `risk:*`/`door:*`/`role:*`/`tier:*`/`override:*`
    tags ([`tool-access.md`](tool-access.md)).
4.  **Scoped `guardState` (G8):** Permit sandboxed `state.node(id)` and
    `state.edges(id)` when the manifest explicitly holds `node:<id>` or a
    verified `kind:<k>` scope instead of requiring `'*'`, keeping `'*'` and `:*`
    forbidden for `sandboxed`.
5.  **Role `ToolPolicy` & primary-store pinning (G7):** Replace
    `ToolPolicy::default()` in `clients/web/src/api_ops.rs` with the caller's configured
    role `ToolPolicy`, preserving primary-`auth_store` pinning so a secondary
    store cannot grant itself authority over host-global plugins.
6.  **WebMCP & SEP-1865 iframe hardening:** Never set `allow="tools"` on
    `<imp-frame>` (add `tools=()` to `PERMISSIONS_POLICY` in `clients/web/src/frame.rs`
    once standardized); route guest tools strictly through host-sanitized
    `frame.tools` (`doorFloor`, `MAX_FRAME_TOOLS = 16`,
    `MAX_FRAME_DIRECT_TOOLS = 8`). Impromptu's single-iframe
    `sandbox allow-scripts` (no `allow-same-origin`) + `connect-src 'none'` +
    single-use `/api/frame/{cap}` yields an opaque `null` origin without a
    second DNS origin on self-hosted loopback/LAN; any future `mcp.app`
    requesting `ui.csp.connectDomains` or `allow-same-origin` requires an opt-in
    separate-origin sandbox proxy (OD-7).
7.  **Multi-human isolation, privacy & anti-spoofing (G11):**
    -   *`Inbox` (`clients/web/src/api_inbox.rs`):* Accept `HeaderMap` on
        `handle_get_inbox` and `handle_post_inbox_respond`, resolve the
        authenticated human `Caller` (removing hardcoded `human_caller()`),
        filter `GET` by recipient/role, verify `target` + `min_role` +
        `TenancyMode` + `DeviceScope` on respond, and stamp
        `{ responder_principal, provenance }`.
    -   *`api_ui_drive.rs`:* Bind `TurnGrant` to `initiating_principal` (or
        explicit `allowed_human_targets`), filter `live_tabs()`, `get_clients`,
        `select_tab()`, and `dispatch()` strictly to authorized principals
        (never auto-selecting another human's tab), and guarantee `ui.act` can
        never submit an `Inbox` response or forge `isTrusted`.
    -   *Presence (`clients/web/src/api_presence.rs`):* Key `PresenceLease` by
        authenticated `(principal, client_id)` and expose only coarse presence.
    -   *`ActorInterface` & `HumanSurfaceProfile`:* Derive `ActorInterface`
        strictly on the host (Ring 2/3b blocks can never declare `approve` or
        Tier 3 authority). Enforce `ProtectedWrites` so only `human:<id>` (or an
        `Owner` for ceiling enforcement) — never an agent or peer non-owner —
        can mutate `human:<id>`'s `HumanSurfaceProfile`. Gate reads behind
        `privacy_policy` (`none | coarse | shared_blocks | full`): never expose
        raw AT/disability identifiers, unsent `local.persisted` drafts,
        private-workbench block titles, raw idle/keystroke telemetry, or an
        unauthorized human's `selection`.

### 6.2 Doors, Four-State Trust Loop, Anti-Fatigue Updates & `ProofReceipt`

-   **Three-variant `DoorClass` + Tier 3 ceiling
    ([`tool-access.md`](tool-access.md) §2):** Keep `Read` (Tier 0), `TwoWay`
    (Tier 1, optimistic + `↩` Undo; `HUMAN_UNDO_LIMIT = 50`,
    `AGENT_BATCH_LIMIT = 32`), `OneWay` (Tier 2, confirmation / scoped
    `ToolGrant` + TTL / opt-in `AutoMode` judge), and the non-delegable **Tier
    3** owner-only ceiling (never auto-approved, never in `AutoMode`, never
    grantable via Access-on-Demand). Collapse the five duplicate door enums onto
    `impromptu_turn::DoorClass` on Rust/RPC/HTTP with `kebab-case` mapped at the
    TypeScript boundary (G9, OD-6).
-   **`OneWay-lite` & `"prompt-user"` as metadata (zero `core/` change):** Add
    `confirm_style?: "sheet" | "inline_double_tap"` and `prompt_lock?: bool` on
    block methods and actions. `inline_double_tap` (compact inline
    `Tap again to confirm` pill) is permitted **only** for human `isTrusted`
    input on untainted, non-external, non-`prompt_lock` `one_way` actions;
    agent, frame, Ring 2, and external calls always open the full
    `<imp-confirm-gate>` preview sheet (or `Inbox` prompt). `prompt_lock: true`
    forbids `ToolGrant`, session-grant, reviewer-sub-agent, and `AutoMode`
    bypass (paired with the human-gated `trust.json` UX item in §10.2).
-   **Four-state widget/block trust loop (coordinated with
    [`trust.md`](trust.md) §4, Slices 2–3):**
    1.  *Create in sandbox (zero blast radius):* Prompt or pick a starter preset
        -> verify `ViewSpec` via `surface_verify.rs` -> render a live sandboxed
        preview card with a plain-English capability manifest (`Reads`,
        `Writes`, `Refresh cost`, e.g.,
        `Reads: 1 source · Writes: None · Refresh: Store/SSE (0 tokens)`) and
        `[Allow & Pin]`.
    2.  *Daily use (glanceable doors + Store-canonical undo):* Instant `TwoWay`
        taps with inline `↩` Undo, compact inline `Tap again to confirm` pills
        for `inline_double_tap` `OneWay` actions, full `<imp-confirm-gate>`
        preview sheets for external `OneWay` actions, and a subtle footer
        `ProofReceipt`.
    3.  *Iterating & scaling trust (anti-fatigue updates):*
        `is_capability_widening(prev, next)` returns `true` iff `next` adds any
        capability, `reads`/`writes` scope, data source, site/connector,
        higher-trust paradigm, higher `door`, or new/increased `cron`/LLM
        refresh budget. When `false`, auto-apply style/layout refinements
        silently with `Updated · [Undo]` (retaining `prev_spec_ref`). When
        `true`, hold the candidate in `staged_spec_ref` and show an explicit
        human-only `Update · Review permission` badge. After clean repeated use,
        Impromptu may offer a bounded scheduled refresh (e.g.,
        `budget: <= 5k tokens/day`), auto-reaped on delete.
    4.  *Catch loudly & self-repair:* Keep LKG visible + crisp banner + 1-tap
        `[Fix with Impromptu]` + `[Revert to previous version]`, logging
        friction events into reliability counters and evals (§5.3).
-   **`ProofReceipt` footer:** Render a compact receipt
    (`Updated Xm ago · Store sync (0 tokens) · ✓ verified`) via `<imp-badge>`
    and expandable key-value rows (`<imp-section>`/`<imp-row>`), exposing
    `checks_run`, `checks_skipped`, `exit_codes`, `door_class`, `touched_paths`,
    `undo_ref`, `tape_seq_range` ([`trust.md`](trust.md) §5), plus `store_seq`,
    source provenance, and refresh cost.
-   **Target-scoped, parkable first-answer-wins prompts:** `ui/prompt` and
    pending `OneWay` gates persist as `Store` `Inbox` nodes addressed to
    `human:<id>` or `role:<r>` and paired with `waiting:<target>`. Only eligible
    connected surfaces (matching recipient, `>= min_role`, and
    `DeviceScope::Owner`) render them, budgeted by `AttentionCap` and
    `interrupt_class`, parking quietly into the Inbox badge while
    `isHumanActive()` is true so typing is never interrupted. The first verified
    `isTrusted` (+ `350 ms`) CAS response wins, stamps
    `{ responder_principal, provenance }`, clears `waiting:<target>`, and
    dismisses all other devices.

### 6.3 Offline Read-Through, Causal Outbox & Mobile Delivery Path

-   **Read-through cache ([`offline.md`](offline.md)):** `block`, `workbench`,
    and `actor_profile` `TypedNode`s plus `snap:blocks_catalog` live in
    `imp-ui-v2` IDB partitioned by `(instance_id, principalHash, storeId)`
    (inside per-`pairing_id` `WKWebsiteDataStore(forIdentifier:)` / Android
    `Profile`), hydrating from the `<= 512 KiB` CRC32 `boot_snapshot` +
    `records` + `pages` (`packages/workbench/ui/offline_cache.ts`). Views never
    blank on disconnect; uncached blocks render
    `<imp-state-card kind="offline">`; staleness anchors to `sync.lastSyncedAt`.
-   **Causal write queue:**
    -   *Store-backed `two_way` mutations* (`PatchNode` on `block.state`,
        `workbench` edits) use `OutboxEntry` (`ops`, `preconditions`,
        `dependsOn`, 3-way disjoint auto-rebase up to 2 tries, `Needs review`
        conflict UI, `acked`-until-`ackSeq` hold).
    -   *Server-resident `two_way` block methods* explicitly declaring
        `offline = "queueable"` and `idempotent = true` ride
        [`offline.md`](offline.md) M2's `OutboxAction` (`kind: "block.call"`,
        `payload: { instanceId, method, args }`,
        `mergePolicy: "cas" | "additive" | "monotonic"`, `coalesceKey`,
        `blobRefs`, `dependsOn`), with `ops` serving strictly as the local
        optimistic projection. The server executes under `reserve_op` +
        `InflightOpGuard` + `GET /api/ops/{client_op_id}` with a 6-day resend
        margin inside the 7-day `OP_DEDUPE_TTL_MS`
        (`state/store/src/backend.rs`).
-   **Fail-closed offline gating (`E_OFFLINE_ONE_WAY`):** While
    `phase !== 'live'`, every `one_way` method, `offline = "online_only"`
    method, `imp.stream.*@1`, cold `POST /api/frame`, `blocks/open` requiring an
    uncached server probe, and all Tier 3 / admin / plugin-lifecycle operations
    are disabled in UI (`"Unavailable offline"`) and rejected at dispatch with
    `E_OFFLINE_ONE_WAY` ([`offline.md`](offline.md) §6.1).
-   **Sign-out wipe:** Sign-out or disconnect atomically executes
    `purgeInstance`, `purgeServiceWorkerCaches`, and
    `WKWebsiteDataStore.remove(forIdentifier:)`.
-   **Two-step mobile delivery path (Slice 3,
    [`mobile-native.md`](mobile-native.md)):** Built atop existing PWA support
    (`apple-mobile-web-app-capable`, `/manifest.webmanifest`): *(a)* mobile PWA
    widget deck + OS Shortcuts deep-links (`?block=<id>` / `?space=<id>`,
    superseding legacy `?window=...`); *(b)* thin native iOS `WidgetKit` +
    `AppIntents` and Android Glance shells rendering cached `imp.view@1` JSON
    natively with per-atom `privacy: "public" | "redact_locked"` lock-screen
    redaction and `AppIntents` for `two_way` actions.

--------------------------------------------------------------------------------

## 7. Authoring, Manifests & Craft Bar

### 7.1 Canonical `[[ui.blocks]]` & `[[ui.openers]]` Manifest

A single `[[ui.blocks]]` table array replaces the three divergent widget
manifest shapes (G6). It is parsed outside `core/` with strict
`deny_unknown_fields`, leaving top-level `contracts` pinned to `1` (§2.4).
`[[stack]]` overlays (`base -> org -> user`) layer block manifests, presets,
layouts, themes, and opener overrides server-side.

```toml
# Inside plugin.toml (parsed by packages/services/ + clients/web/src/, not core/).
[[ui.blocks]]
kind = "knowledge.viewer"
title = "Knowledge Viewer"
cardinality = "multi"               # multi | singleton | singleton_per_target
keep_alive_detached = false
drags = true
accepts = ["text/markdown", "knowledge"]

[ui.blocks.capabilities]
capabilities = ["state.read", "ui.select", "plugin.action:knowledge.viewer.pin"]
reads = ["kind:knowledge"]
writes = []

[[ui.blocks.representations]]
paradigm = "imp.frame@1"
min_version = 1
max_version = 1
display_modes = ["pane", "drawer", "float", "fullscreen"]
offline = "online_only"
entry = "ui/dist/viewer.js"

[[ui.blocks.representations]]
paradigm = "imp.markdown@1"
min_version = 1
max_version = 1
display_modes = ["pane", "inline", "drawer"]
offline = "snapshot"

[[ui.blocks.methods]]
name = "pin"
door = "two_way"
visibility = ["model", "app", "user"]
idempotent = true
offline = "queueable"

[[ui.blocks.affordances]]
name = "review_section"
description = "Ask the human to comment on or accept a document section."
required_paradigms = ["imp.frame@1"]
fallback = "markdown_prompt"
async_mode = "inbox"
min_role = "member"
interrupt_class = "parkable"

[[ui.openers]]
kind = "knowledge.viewer"
priority = "default"                # default | option
reuse = "focus_existing"            # new | focus_existing
placement = "split_auto"
[ui.openers.match]
schemes = ["aux"]
node_kinds = ["knowledge"]
```

### 7.2 Mapping Existing Widget Tiers & Manifest Seams

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Legacy / Current Seam | Unified Blocks Equivalent | Action |
|---|---|---|
| Tier 1: `.tmux`/`.json` layouts, `[windows].paths`, `POST /api/windows` ([`app-host-contract.md`](app-host-contract.md) §5) | `workbench` `TypedNode` + `LayoutDocument` (`clients/web/core/layout.ts`) + `GET\|PATCH /api/workbenches/{id}` | Reconcile `default.layout.json`; update `app-host-contract.md` in M1/M2. |
| Tier 2: `ViewSpec` + `ui_construct` + `*.view.json` (`clients/web/src/{surface_verify,ui_construct,standalone_assets}.rs`) | `imp.view@1` (lowered to `imp.doc@1` on web) + `BlockInstance` (`constructing -> active`) | Keep `ui_construct`; wire live frontend mount via `mount.ts`. |
| v2 `WidgetMode = 'spec'` (`UiDocument`, `clients/web/core/widgets.ts`) | `imp.doc@1` paradigm | Keep single browser renderer `clients/web/core/mount.ts`. |
| Tier 3 `mode = "iframe"` (`/widget_frame`, `IMP_WIDGET`) | `imp.frame@1` (`<imp-frame>` + `/api/frame/{cap}`) or `mcp.app@2026-01-26` | **Retire `/widget_frame`** (§9.1). |
| Tier 3 / v2 `mode = "module"` | `imp.module@1` (Ring 1a/1b `first-party` only) | Enforce `trust === 'first-party'` gate (close G1). |
| `[[widgets]]` (`core`), `[ui].widgets` (`string[]`), `[[ui.widgets]]` (table[]) | Single `[[ui.blocks]]` table array in `plugin.toml` | Migrate 6 1P plugins; adapt legacy `[[widgets]]` read-only as `sandboxed` `imp.frame@1`/`imp.view@1` (no `core/` edit). |
| `[[ui.chrome]]` & `[[ui.attachment_sources]]` | Keep `[[ui.chrome]]` (`display_mode = "chrome"` blocks such as `models.quota_pill`, `swarm.agents_pet`); keep `[[ui.attachment_sources]]` as-is | Avoid gratuitous churn; `[[ui.openers]]` mirrors `[[ui.attachment_sources]]`. |
| Inline chat `<html-inline>` / `<html-widget>` (`packages/swarm/ui/message_body.ts`) | `imp.frame@1` (`display_mode = "inline"`, `capabilities: []`, `tainted: true`) | Reuse unified `<imp-frame>` + chord forwarding. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 7.3 Authoring & Craft Floor

Generated and plugin-authored Blocks stay inside `@imp/{theme,core,components}`
and closed `imp.view@1` atoms (never ad-hoc markup or hardcoded hex colors),
anchored to [`visual-style.md`](visual-style.md) and `clients/web/skills/` (`ui-craft`,
`ui-widgets`, `ui-interactions`, `ui-animations`, `web-ui-design`). Every Block
covers loading, empty, error, stale, and overflow states, honors
`prefers-reduced-motion`, resizes cleanly across `sm`/`md`/`lg` and panes,
preserves keyboard/focus/ARIA semantics, and pairs actions with `TwoWay` undo or
`OneWay` confirmation. The full human-gated design items for vibe-authored live
dashboards and high-craft generation loops remain tracked in §10.2.

--------------------------------------------------------------------------------

## 8. Must-Handle Edge Cases & Verification Oracles

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| # | Edge Case | Required Behavior | Verification Oracle |
|---:|---|---|---|
| 1 | **Plugin upgrade changes `representations[]` mid-session** | Active `imp.frame@1` block reloads with `["imp.doc@1", "imp.markdown@1"]` -> re-negotiate on `block_catalog { generation }`, double-buffer swap, preserve `block_id`, `state`, and pane slot. | `0` pane close, `0` blank frame, `0` state loss across reload. |
| 2 | **Transient disconnect vs. cold offline mount of `imp.frame@1`** | `live -> offline` keeps mounted frame alive with `stale-offline` badge; cold `F5` offline selects `imp.view@1`/`imp.markdown@1` (or `<imp-state-card kind="offline">`). | Offline browser test: `0` `POST /api/frame` requests while offline; `one_way` returns `E_OFFLINE_ONE_WAY`. |
| 3 | **Opener `decline` vs. `refuse` vs. crash** | Candidate 1 `decline` -> try candidate 2; `refuse` -> halt with explicit error (no fallback); timeout/crash -> no orphan `block` node or empty pane. | `workbench.version` unchanged and `0` orphan nodes on refusal/crash. |
| 4 | **Atomic multi-block create partial failure** | 3-block dashboard where block #3's `blocks/create` fails -> blocks #1–#2 receive `blocks/close(destroy)`. | `0` `block` nodes, `0` `placed_in` edges, and `0` leaked plugin instances. |
| 5 | **Concurrent CAS, soft-close & prompt race** | `blocks/call` while `soft_closed` -> reject `E_BLOCK_SUSPENDED` (until `restore`); two devices answering one `ui/prompt` -> one CAS commit wins, second gets `409` and dismisses. | Exactly 1 `input.responded` event; second device clears prompt cleanly. |
| 6 | **Taint latch mid-call & `ConfirmGate` spoofing** | Raw `<imp-confirm-gate>` in `UiDocument` is rejected (`E_DISALLOWED_TAG`); `frame.confirm` quarantines frame (`forbidden_confirm`); `tainted` latching mid-turn blocks non-`read` `block_call` and `frame.dispatch`. | Unit + frame-bridge tests verify rejection/quarantine and zero side effects. |
| 7 | **Secondary-store escalation & `node_put` widening** | `blocks/call` targeting store B checks `tool_grants` on primary `auth_store`; agent `PatchNode` on `granted_manifest`, `trust`, `ring`, or `tainted: false` fails. | `PermissionDenied` / `403`; primary `auth_store` remains sole authority. |
| 8 | **Offline `block.call` replay after disable or TTL** | Disabled plugin marks `OutboxEntry` `failed` without dropping; `not_found` probe past the 6-day margin transitions to `unknown` (`Needs review`). | Entry preserved; `0` duplicate executions past 6 days. |
| 9 | **Cross-human prompt/approval & `api_ui_drive` isolation (G11)** | Prompt for `human:alice` rejects `human:bob` (`403`) and cannot be answered via `ui.act`; `Member` reply to `role:human` is stamped `Request` and rejected `403` on `Owner`-only `OneWay`/Tier 3 gates; `TurnGrant` scoped to `human:alice` returns `503 E_NO_UI_CLIENT` instead of picking `human:bob`'s sole visible tab. | `MultiUser` integration test: `0` cross-principal reads/writes and exact `responder_principal`. |
| 10 | **Heterogeneous human API fallback, collaboration & privacy** | Calling `annotate_region` on `human:carol` (semantic-text/voice or `0` surfaces) degrades to `fallback` or parks in `Inbox` with `requires_paradigm` + `waiting:human:carol` (`wait.opened` -> `wait.resolved`); `ActorInterface` omits raw AT flags, drafts, and private titles; concurrent `human:alice` & `human:bob` keep distinct paradigms, layouts, and `selection[principal]`. | Schema/redaction check + 2-principal concurrency test. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 9. Migration, `/widget_frame` Retirement & `M1`–`M4` Milestones

### 9.1 `<imp-frame>` Consolidation & `/widget_frame` Retirement Checklist

1.  **Unify & wire `<imp-frame>` first:** Close `G3` (single `{ v: 1, type }`
    envelope across `clients/web/core/transports/frame.ts`, `clients/web/components/frame.ts`,
    `clients/web/src/frame.rs`), close `G4` (cap-scoped CORS
    `/plugin-assets/<plugin>/<sha16>/<cap>/` and `/user-assets/<sha16>/<cap>/`),
    wire `frameFactory` (plus `transport` and `webmcp` on `frameBridge`) in
    `packages/workbench/ui/shell.ts`, and update `clients/web/src/widget_sandbox.d.ts`
    and
    `clients/web/src/surface_verify.rs` (drop `@imp/sdk`; target `window.impFrame`
    instead of `window.IMP_WIDGET`).
2.  **Delete `/widget_frame` route & HTML:** Remove `WIDGET_FRAME_CSP_TEMPLATE`,
    `build_widget_frame_csp`, `WIDGET_FRAME_HTML`, `handle_widget_frame`, and
    `widget_frame_importmap_omits_imp_client` (`clients/web/src/sse.rs`); remove its
    route and import (`clients/web/src/server.rs`) and auth exemption (`clients/web/src/auth.rs`);
    split/migrate `clients/web/tests/view_spec_and_widget_frame_test.rs` (retain
    `ViewSpec` tests, replace `/widget_frame` checks with `<imp-frame>` parity);
    update `clients/web/tests/health_probes_test.rs`, `clients/web/Cargo.toml` (and matching
    package build targets), and `tools/verify/test.sh`; and add a retired-route
    guard in `tools/verify/doctor.sh`.
3.  **Intentionally KEEP fail-closed deny-list entries:** Retain `/widget_frame`
    in `clients/mobile/ios/Sources/ImpromptuIOSCore/ServerURL.swift`,
    `clients/mobile/ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift`, and
    `clients/web/core/sw.ts` (`DENY_RE`) so mobile clients and the Service Worker stay
    fail-closed when paired with older servers.
4.  **Update docs & skills (in the M1 retirement change):** `ARCHITECTURE.md`,
    `README.md`, `clients/web/README.md`,
    `specs/{app-host-contract,concentric-trust-rings,mobile-native}.md`,
    `specs/{offline,self-hosting-tiers,architecture-roadmap}.md`,
    `specs/{agent-types,user-docs,visual-style}.md`,
    `clients/web/skills/{construct-view,design-ui}/SKILL.md`,
    `skills/{hacking-impromptu,create-package}/SKILL.md`, `skills/README.md`,
    `packages/flywheel/skills/flywheel/references/ui-architecture.md`, and
    `packages/flywheel/skills/flywheel/references/ui-feature-map.md`.
5.  **Separate owner-approved `imp/` PR/CL**
    (`IMPROMPTU_OWNER_APPROVED_CORE=1`): Update `imp/src/cli/ui.rs`,
    `imp/src/cli/ui/check.rs`, `imp/src/cli/ui/init.rs`, and
    `imp/tests/cli_ui_test.rs` from `/widget_frame` + `window.IMP_WIDGET` to
    `/api/frame` + `window.impFrame` + `[[ui.blocks]]`.

### 9.2 Ordered Milestones (`M1`–`M4`) & Budget Discipline

Every milestone holds `CORE_TOTAL_BUDGET_GZ = 124 KiB` (`@imp/core`),
`CORE_MODULE_BUDGET_GZ = 12 KiB` (notably `state.js` and every component
`.js`/`.css`), and `clients/web/dist/llms.txt <= 16 KiB` by placing orchestration in
`packages/services/`, `clients/web/src/`, and `packages/workbench/ui/` (mirroring
`offline_cache.ts`) and reclaiming bytes from `transports/frame.ts` (`3,583 B`)
before considering any explicit budget bump (OD-2). If `TenancyMode::MultiUser`
is enabled before M3, pull **G11** (`M3(h)` isolation fixes) forward into M1.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Milestone | Priority | Core Deliverables (File-Disjoint Slices) | `core/` / `imp/` | Key Exit Oracle |
|---|---|---|---|---|
| **M1 — Subtract, Harden & Unify Seam** | **P0** | *(a)* Close G1 (`trust`/`ring` in `/api/mvp/plugins`, block non-1P main-frame `import()`). *(b)* Close `G3`/`G4` (single `FrameBridgeMsg` envelope, cap-scoped CORS frame asset routes, wire `frameFactory` + `frameBridge.transport`). *(c)* Rust `ViewSpec -> UiDocument` compiler + live `ui_construct` mount + `DeclarativeCommand.call` (G2). *(d)* `[[ui.blocks]]` parser + migrate 6 1P manifests (G6) + normalize `DoorClass` (G9). *(e)* Retire `/widget_frame` (§9.1). | `0` *(+ optional separate `imp/` CLI PR/CL)* | Non-1P plugin cannot run main-frame JS; `ui_construct` mounts live & survives `F5`; `mode: 'frame'` mounts via `<imp-frame>` (`0` `E_NO_FRAME_HOST`, `0` `bad_envelope`); `GET /widget_frame` -> `404`; `@imp/core <= 118 KiB` gz, `state.js <= 12 KiB` gz, `doctor.sh --strict` exit `0`. |
| **M2 — Multi-Instance Workbench & LKG** | **P0** | *(a)* `block` & `workbench` (`scope: personal \| shared`, `owner`) `TypedNode`s + `TypedEdge`s in `GraphSchemaRegistry` + `ViewAttachment(principal, client_id, pane_id, block_id)` + `ProtectedWrites` anti-self-escalation. *(b)* Reconcile `default.layout.json` with `layout.ts` (`blockId`); replace `WorkbenchViewId` / `VIEW_WIDGET_OWNERS` / `slot:${kind}` with dynamic multi-instance host + `PerTierLayoutDeltas` + `block:${instanceId}` `local` + scoped `guardState` (G5, G8). *(c)* Detached blocks, atomic multi-block create, soft-close undo, `owns_trigger` cron pause/reap. *(d)* Double-buffered reload, LKG + `availability` (split error text), `[Revert]` & `[Fix with Impromptu]`. | `0` | Two instances of one `BlockKind` have isolated `state`/`local`; phone collapse leaves desktop unchanged; plugin restart keeps pane visible with LKG (`0` blanking) & restores; soft-close undo revives block, expiry deletes `CronTriggerNode`; agent `node_put` widening `granted_manifest` returns `403`; budgets green. |
| **M3 — Paradigms, Headless API, Openers, Trust Loop & Per-Human API** | **P1** | *(a)* Ordered `representations[]` negotiation + hysteresis + cold-offline fallback + `"blocks.v1"` in `/.well-known/impromptu` & `/api/hello`. *(b)* `blocks/*` `core::rpc` + `PluginHost::call_rpc_stream` + `HostRpcRegistrar` (`blocks/state_patch`, `blocks/request_open`, `ui/prompt`). *(c)* `POST /api/blocks/{id}/call` (role `ToolPolicy`, primary `auth_store`, `op_dedupe`, `OutboxAction` `block.call` paired with [`offline.md`](offline.md) M2). *(d)* `GET /api/blocks/{catalog,llms.txt}` + 5 `block_*` meta-tools + `block://` `EmitRouter`. *(e)* Wire WebMCP (align `64/256 KiB` & CG-DRAFT) + complete SEP-1865 lifecycle (G3, G7). *(f)* `[[ui.openers]]` (migrate `aux://`) + principal-keyed `selection`. *(g)* Slice 1 (4 micro-atoms, `sm`/`md`/`lg`, starter gallery) & Slice 2 (`[Allow & Pin]`, widening diff, `inline_double_tap`, `ProofReceipt`). *(h)* Close G11: authenticated `Caller` + `target`/`min_role` in `api_inbox.rs`, extended `UiPromptRequest` + `waiting:human:<id>`, principal-scoped `api_ui_drive.rs` & `api_presence.rs`, `HumanSurfaceProfile`, `BlockKind.affordances[]`, `GET /api/actors/{principal}/interface` (+ `actor_interface`). | `0` | `block_call` succeeds with `0` open tabs and honors `visibility`/`DoorClass`/taint; one `BlockInstance` renders `imp.module@1` on desktop + `imp.view@1` offline/mobile simultaneously; `aux://` opens via `[[ui.openers]]` with decline-before-place; non-widening edit auto-applies w/ `[Undo]`, widening edit prompts; `human:bob` gets `403` on `human:alice`'s prompt; `api_ui_drive` never lists/drives an unauthorized human's tab; `ActorInterface` degrades/parks at `0` surfaces; `clients/web/dist/llms.txt <= 16 KiB` & `@imp/core`/`state.js` caps green. |
| **M4 — Transfer, Prompts, Streams & Native** | **P2** *(on demand)* | *(a)* Semantic `TransferOffer` DnD (`fs_realm_id`, `ImpHost` share preserving `crossInstanceHandleForbidden`). *(b)* Multi-device first-answer-wins parkable `ui/prompt` & `OneWay` UX + `park_until_capable` + `AttentionCap` `interrupt_class` budgets + `Speech2Text` voice modality + `DeviceScope` ↔ `PrincipalRole` refinement. *(c)* Vibe-authored dashboard + watcher bundles (auto-sleep, budgets, aggregator blocks). *(d)* Ticketed `imp.stream.pty@1` (revocable `geometry_owner` lease) & `imp.stream.bytes@1`. *(e)* PWA widget deck + `?block=`/`?space=` deep-links + native `WidgetKit`+`AppIntents` / Android Glance (lock-screen redaction). *(f)* Optional `a2ui@1` adapter & optional 2-origin SEP-1865 sandbox proxy. | `0` | Cross-block drop never leaks source cap or cross-realm path; answering `ui/prompt` on device A atomically dismisses device B; stream ticket rejects wrong principal/subprotocol/replay and cuts off lagging consumer; `WidgetKit` redacts `redact_locked` atoms; budgets green. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 10. Open Decisions & Deferred Interactive UX Backlog

### 10.1 Open Decisions (`OD-1`–`OD-10`)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| ID | Decision | Options | Recommended Default |
|---|---|---|---|
| **OD-1** | **`ViewSpec` vs. `UiDocument` canonical IR** | (A) Keep `imp.view@1`, lower in Rust to `imp.doc@1` (1 web renderer `mount.ts`). (B) Delete `ViewSpec`; use a `UiDocument` portable subset. (C) Adopt A2UI v1.0 as canonical IR. | **(A).** Keeps `unit`/`explain`/`empty_label` & native `WidgetKit`/TUI portability, adds `0` `@imp/core` bytes, keeps 1 web renderer; optional `a2ui@1` in M4. |
| **OD-2** | **`@imp/core` `118 KiB` gzip budget** | (A) Keep orchestration in `packages/workbench/ui/` + `clients/web/src/` and reclaim bytes by collapsing `transports/frame.ts` (`3,583 B`). (B) Raise `CORE_TOTAL_BUDGET_GZ` in `clients/web/SPEC.md` + `doctor.sh`. | **(A) first.** Raise the budget explicitly only if `DeclarativeCommand.call` + `blockId` + `OutboxAction` still exceed `118 KiB` after deduplication. |
| **OD-3** | **`BlockHost` Rust crate placement** | (A) Headless core in `packages/services/` + thin HTTP/SSE/compiler in `clients/web/src/`. (B) New `packages/blocks/` crate. (C) All in `clients/web/src/`. | **(A)** (or (B) if `packages/services/` grows too large). Keeps headless `blocks/*` callable with `0` HTTP UI server running; avoid (C). |
| **OD-4** | **Committed `selection` keying & default lookup** | (A) Single shared slot *(rejected by multi-human axiom)*. (B) Map keyed by `principal`, defaulting to `initiating_principal` (else `last_active` in `SingleUser`) + optional `client_id` sub-key. (C) Require explicit `principal` on every read. | **(B).** Zero-friction in `SingleUser`, no cross-human clobbering in `MultiUser`, always filtered by `privacy_policy`. |
| **OD-5** | **Ring 3a (operator) `imp.module@1`** | (A) Strictly forbid `imp.module@1` outside compiled Ring 1. (B) Allow Tier 3 owner-only `allow_same_origin_module = true` in `config.toml`. | **(A).** Preserves the strict 2-tier browser-origin boundary and keeps `ImpHost` isolated; revisit (B) only on a proven `<imp-frame>` ceiling. |
| **OD-6** | **Canonical `DoorClass` wire spelling** | (A) `snake_case` (`read \| two_way \| one_way`) on Rust/`core::rpc`/HTTP, `kebab-case` in TS mapped at boundary. (B) Migrate TS to `snake_case` or RPC to `kebab-case`. | **(A)** with one Rust enum (`impromptu_turn::DoorClass`, deleting `surface_verify::DoorClass` and `UiConstructDoor`) and strict boundary mapping. |
| **OD-7** | **Taint scope & SEP-1865 sandbox proxy** | (A) Whole-tab WebMCP taint clamp + per-block server taint + single opaque `<imp-frame>` (`connect-src 'none'`). (B) Per-block browser taint + mandatory 2-origin proxy. | **(A)** for M1–M3 (fail-closed, zero extra DNS origin); add optional 2-origin proxy in M4 only if `ui.csp.connectDomains` is needed. |
| **OD-8** | **1-source cap & non-block UX backlog home** | (A) Strict `sources.len() <= 1` on `imp.view@1` (aggregator for fan-in); `<= 12` queries on `imp.doc@1`. (B) Soft warning badge for `> 1` source. Backlog: retain in §10.2 vs. split later to `workbench.md`/`ui-roadmap.md`. | **(A)** for `imp.view@1`; retain all non-block UX items in §10.2 now (zero dropped items), optionally relocating composer/shell items later. |
| **OD-9** | **`ActorInterface` discovery & human-call tools** | (A) `GET /api/actors/{principal}/interface` + 1 read-only `actor_interface` tool (or `block_inspect(actor=...)`), reusing extended `get_input`/`ui/prompt` + `human://<id>`. (B) Dynamic `human_<id>_<affordance>` tools. (C) Separate `human_call` pipeline. | **(A).** Keeps tool surfaces `O(1)` and reuses `Inbox`, `ui/prompt`, `waiting:human:<id>`, and `turn.parked` without duplication. |
| **OD-10** | **`HumanSurfaceProfile` storage, privacy & workbench scope** | (A) Dedicated `actor_profile` `TypedNode` (`GraphSchemaRegistry` + `ProtectedWrites`), `privacy_policy` defaulting to `shared_blocks` (own turn) / `coarse` (others in `MultiUser`), `workbench.scope = "personal"` default (opt-in `"shared"`). (B) Inline in `ActorBody.meta` + single shared workbench + `full` visibility. | **(A).** Keeps `Actor` reads slim, enforces schema/write isolation and AT-neutral privacy, and feels seamless in `SingleUser` while scaling to `N` humans. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 10.2 Deferred UX Backlog (`Deferred` / `Requires human thinking`)

*Human-gated and deferred for dedicated UI/UX design review — includes UI-first
workflows and interactive features requiring coordinated backend changes. All
items below are held to the **Product Bar** (§1.2: **Fast**, **Favorite UI
Feature & Polish**, **Intuitive & Unambiguous Feedback**). Each item notes what
the Block / `ActorInterface` model already subsumes versus what remains
deferred.*

-   **`[P0]` Untangling personal UI/harness workflows from released OSS
    components** *(Partially enabled by Blocks; packaging deferred)*: Cleanly
    separate personal day-to-day UI layouts, harness presets, and workflow
    defaults from the general-purpose open-source distribution. `[[stack]]`
    `base -> org -> user` overlays (§2.2, §7.1), personal `workbench` nodes, and
    `HumanSurfaceProfile` provide the mechanism; auditing and splitting existing
    defaults remains deferred.
-   **`[P0]` Editable mid-turn submit queue (`SubmitQueue`)** *(Deferred —
    non-block composer UX)*: Ref-counted queued prompt chips supporting
    `Unsubmit` (atomically popping a queued prompt and its attachments back into
    the editor) and `ForceSubmit` (`Ctrl+Enter` stream preemption, tool-boundary
    draining, and turn coalescing preserving thought-signature boundaries).
-   **`[P0]` Interactive `"prompt-user"` checkpoints & repo `trust.json`
    confirmation UX** *(Contract partially subsumed by §6.1–§6.2; UX & final
    enum choice deferred; Sources: OpenAI Codex `decision = "prompt-user"`; Pi
    `trust.json`; paired with [`trust.md`](trust.md))*: Non-bypassable human
    confirmation prompts for `OneWay` actions that session grants or reviewer
    sub-agents may never auto-approve, paired with interactive repo trust
    prompts (`trust.json`) separating declarative `AGENTS.md` guidance from
    executable project plugins, MCP servers, skills, and prompt overrides —
    deciding whether to keep `DoorClass::OneWay` minimal and enforce prompt
    locks (`prompt_lock`, §6.2) purely in `packages/services/` and `clients/web/` (zero
    `core/` change) or model an explicit `OneWayMode` *(backend `prefix_rule`,
    static capability audits, and sink permits live in [`trust.md`](trust.md))*.
-   **`[P1]` Closed-loop multimodal UI self-testing & deterministic UI replay**
    *(Deferred — testing/eval harness)*: In-loop inline `capture_screenshot`
    tool attachment for headless UI runs, deterministic `--record` /
    `--ui_trace` / `--snapshot_path` pixel regression replay, and zero-copy
    shared-memory (`memfd` / `SCM_RIGHTS`) sandboxed GUI remoting.
-   **`[P1]` Vibe-authored live dashboards paired with watchers & data sources
    (`clients/web/`, `packages/automations/`)** *(Substrate subsumed by Blocks
    §§4.3, 5.3,
    M4(c);
    authoring UX deferred)*: Let users spin up a custom, live-updating dashboard
    from natural language — e.g., tracking long-running multi-stage experiment
    or benchmark runs, build/test sweeps, or ongoing project metrics — together
    with the background watchers, pollers, or subscriptions that keep it fresh
    automatically, eliminating repeated status prompts and hand-maintained docs
    or tables (building on the `Store`-canonical, zero-token refresh, and
    1-source-per-widget rules in §3.4, and complementing ongoing/one-off
    experiment design in [`evals.md`](evals.md) without duplicating it):
    -   *Co-authored declarative bundle:* Define how to author, preview, and
        version the UI view (`imp.view@1` via `ui_construct` or a sandboxed
        `imp.frame@1` block, replacing legacy `/widget_frame`) alongside its
        backing data-source and watcher/aggregator spec as one portable bundle —
        covering schema evolution, diff/rollback, and explicit fan-in
        aggregators for multi-source dashboards so capability badges stay
        legible.
    -   *Data-source & freshness contracts:* Standardize pull and push bindings
        (`Store` / `/api/events` SSE subscriptions, file/log watchers,
        deterministic commands, and budgeted `packages/automations/` pollers or
        `Source`
        listeners) with explicit cadence, coalescing/backpressure, LKG
        snapshots, visible staleness and error badges, last-updated timestamps,
        and source provenance (reusing `ProofReceipt` and §5.3 error recovery).
    -   *Lifecycle & safety:* Set capability boundaries for sandboxed read-only
        vs. scoped watchers (manifest review and permission-widening gates
        paired with [`trust.md`](trust.md), plus per-watcher CPU, timeout, and
        token/run budgets), auto-sleep when unviewed, auto-GC/reaping via
        `owns_trigger` when a dashboard or block is deleted, and persistence of
        bundle config and canonical `Store` state across reloads and restarts.
    -   *Workbench composability & cross-linking:* Mount live dashboards into
        `workbench` panes and saved spaces (replacing retired `.tmux` layouts
        and `/api/windows`), wire shared selection/filtering via principal-keyed
        `selection` and `follows_selection` edges (replacing retired
        `clients/web/core/selection_bus/`), and deep-link rows, cells, and charts back to
        underlying artifacts, logs, runs, and threads without duplicating the
        Unified Health Window below.
-   **`[P1]` High-craft component & widget generation (`clients/web/`, `clients/web/skills/`)**
    *(Floor set in §7.3; exemplar gallery & eval loop deferred)*: Design how to
    reliably vibe-author components and blocks that look, feel, and behave like
    native first-party surfaces — closing the gap between structurally valid
    output and the **Product Bar** across both `imp.view@1` presets and
    sandboxed `imp.frame@1` embeds (anchored to
    [`visual-style.md`](visual-style.md)):
    -   *Design-system, token & primitive guardrails:* Keep generation inside
        composable `@imp/{theme,core,components}` modules (succeeding the legacy
        `@imp/tokens.css`, `@imp/motion`, `@imp/store`, `@imp/doors` split) and
        closed `imp.view@1` atoms instead of ad-hoc markup or hardcoded colors —
        deciding when to extend shared primitives versus dropping down to
        `imp.frame@1`, and which visual rules (light/dark contrast, spacing,
        typography, radii, density) belong as static checks in
        `clients/web/src/surface_verify.rs`.
    -   *Interaction, motion & accessibility ergonomics:* Establish a default
        behavioral floor covering loading, empty, error, stale, and overflow
        states; restrained motion transitions (`clients/web/core/motion.ts`) honoring
        `prefers-reduced-motion`; responsive pane and `sm`/`md`/`lg` resizing
        without clipping or layout shift; keyboard navigation, focus management,
        and ARIA/screen-reader semantics; and unambiguous feedback with `TwoWay`
        undo or `OneWay` confirmation via `clients/web/core/doors.ts`.
    -   *Curated exemplars & anti-slop taste criteria:* Pair the
        [`visual-style.md`](visual-style.md) rubric and `clients/web/skills/`
        (`ui-craft`, `ui-widgets`, `ui-interactions`, `ui-animations`,
        `web-ui-design`) with a compact gallery of gold-standard reference
        widgets (targeting `pet UI`-grade polish), concrete anti-slop checks
        (cluttered chrome, weak hierarchy, generic card sprawl, missing units or
        `tabular-nums`, silent actions), and a promotion path turning strong
        one-off widgets into reusable `@imp/components` or starter presets.
    -   *Closed-loop visual & behavioral verification:* Combine fast
        deterministic gates (`surface_verify`, DOM/layout overflow, token and
        contrast audits, and scripted interaction/state-transition probes) with
        the closed-loop multimodal UI self-testing item above (rendered
        screenshots across light/dark themes and pane sizes) and bounded
        inspect-and-repair loops before pinning — tracking quality and
        undo/repair rates as repeatable evals (paired with
        [`evals.md`](evals.md) and §5.3 friction counters).
-   **`[P2]` Unified Health Window (machines, agents, endpoints & swarm
    productivity)** *(Deferred — candidate saved multi-block `workbench`
    space)*: Explore a dedicated health space in `clients/web/` surfacing live status
    across four operational dimensions without duplicating existing surfaces:
    connected machines (host reachability, resource headroom, and active worker
    counts), agents (live, stalled, or parked states, active turn step, and
    error/retry counters), model endpoints (usage, quota headroom, `QuotaGuard`
    marks, error/429 rates, and failover health), and swarm productivity
    analytics (throughput, review rounds, turnaround latency, token/cost
    efficiency, and stall/idle ratios).
-   **`[P2]` Exploratory UI & collaboration DSLs** *(Deferred — candidate future
    paradigms)*: Sandboxed declarative vector drawing DSL (capped call/loop
    budgets with interactive pan/zoom) and a revision-pinned Markdown document
    review/suggestions protocol (coordinate with
    [`diff-mode.md`](diff-mode.md)).
-   **`[P2]` Parkable declarative modals, static-HTML & spatial artifact
    commentary, chat outline rail & FTS5 session switcher** *(Parkable modals
    subsumed by `ActorInterface` / `ui/prompt` + `isHumanActive()` in §§4.4,
    6.2, M4(b); spatial commentary maps to future `BlockKind.affordances[]`;
    remaining items deferred; Sources: Rust TUI/swarm harness; Conductor)*:
    Pure-data declarative modal specs (`open_modal` tabs, pickers, forms, and
    diff previews) rendering across TUI and web with zero shell exec that park
    quietly into an inbox queue while the user is typing and survive reloads;
    inline Q&A and versioned-edit overlays on static exported HTML reports
    paired with click-to-comment spatial annotations on rendered HTML artifacts
    and direct in-diff editing/line-range comments dispatched into the next turn
    (aux pane / [`diff-mode.md`](diff-mode.md)); a clickable right-edge chat
    outline rail with reverse-lazy transcript loading; and a `Ctrl+X`
    cross-project SQLite FTS5 session switcher plus `/try k` parallel
    multi-model race, compare, and pick.
-   **`[P2]` Evaluate lightweight UI component library (`clients/web/components/`)**
    *(Deferred — subject to zero-dep `clients/web/` gate)*: Evaluate adopting a small Web
    Components helper such as `lit` for `clients/web/components/` if reactive state
    complexity outgrows zero-dep custom elements, keeping single-binary embedded
    serving, zero mandatory Node build steps, and the current zero-3P-dependency
    `clients/web/` invariant (`clients/web/SPEC.md`, [`ui-roadmap.md`](ui-roadmap.md)) explicitly
    weighed before any change.
-   **`[P2]` User-configurable top bar** *(Deferred — subject to calm-chrome
    invariant)*: Allow users to show/hide, reorder, and pin custom quick-jump
    shortcuts and controls in the top header bar, reconciling with
    `MAX_TOP_STATUS_SLOTS = 2` and the passive top-strip contract in
    [`workbench.md`](workbench.md).
