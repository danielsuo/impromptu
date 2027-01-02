---
title: Core vs. Packages Architecture and Six-Slot Package Specification
status: active
summary: Five-directory depth-1 star layout, six-slot package.toml and imp-bundle.toml format, slot isolation, imp pkg DX, and W0-W5 unbundling.
updated: 2026-12-30
---

<!-- disableFinding(LINE_OVER_80) -->
<!-- disableFinding(SNIPPET_EM_DASH) -->

# Core vs. Packages Architecture and Six-Slot Package Specification

> **Current status (2026-12-30):** The `plugins/` → `packages/` move has landed
> (34 `plugin.toml` crates, including `automations` promoted with a v2
> `package.toml`, plus 4 standalone v2 `package.toml` packages: `cos`, `imp`,
> `insights`, and `media`), alongside `core/src/pkg/`, `imp/src/pkg/`,
> `l2_sibling_dep_edges = 0`, `ui_plugin_dep_count = 0`, and standalone
> `clients/mobile/push-relay/`. The 10-command `imp` CLI grammar (`Lifecycle`,
> `Services`, `Configure`) superseded the earlier alias plan in §5.1: top-level
> `imp install`, `imp uninstall`, `imp store`, `imp plugin`, `imp init`, and
> `imp doctor` are removed (`imp inspect` remains a hidden diagnostic command)
> in favor of `imp up`, `imp down`, `imp status --check`, `imp upgrade`,
> `imp state`, `imp ui`, `imp agent`, `imp pair`, `imp secret`, and `imp pkg`
> (`codegen`, `pack`, `install`, `uninstall`, `list`, `enable`, `disable`,
> `init`, `setup`, `test`, `schema`, `check`, `sync-manifest`, `compat`). All
> LOC caps and ratchets (including the `core/src/` LOC ceiling and
> `ui_domain_api_loc` in §7.4) are removed; structural dependency and boundary
> invariants remain enforced. Pre-migration `[HEAD]` audit tables, `plugins/*`
> paths, and `clients/web/src/{server,sse,api*,mvp_*}.rs` citations below are preserved
> as the 2026-12-27 baseline snapshot.

This specification defines Impromptu's **Core vs. Packages** architecture: both
the **runtime side** (manifest parsing, validation, single-directory atomic
install and uninstall, declarative contract resolution, six-slot isolation,
sandboxing, and UI/schema mounting) and the **authoring side** (`imp install`,
`imp uninstall`, `imp pkg` developer workflow, deterministic TypeScript `.d.ts`
codegen, lockfile digest pinning, and scaffolding migration). It also specifies
the complete, rollback-safe `W0`–`W5` migration that unbundles Impromptu's 34
existing open-source `plugins/*` crates into a **five-directory, depth-1 star
repository root** — `core/` (strictly pure traits and wire types), `imp/`
(every `imp` process *is* an agent, plus the thin CLI and package runtime),
`ui/` (bare host shell, no `workbench`), `skills/` (literal universal
`SKILL.md` files), and `packages/` (all equal-peer implementations, defaults and
optional features alike) — without a big-bang rewrite.

Everything in this specification preserves Impromptu's Option B pure
6-primitive `Store` (`Node`, `Edge`, `Event`, `Table`, `Lease`, `Blob`) and its
declarative `policy:*` engine defined in
[`service-topology.md`](./service-topology.md) and [`store.md`](./store.md). It
adds zero domain plugins, zero `--dialect` flags, and zero server-side domain
projections to `imp state` (compatibility alias `imp store`). It intentionally
replaces the legacy mixed `16,850` L `core/src/` rule (`16,847` L at `[HEAD]`)
with a **pure-traits-and-wire-types-only** `core/` ceiling (zero I/O, zero heavy
dependencies; migrating existing OS/process/disk I/O out of `core/` into `imp/`)
and adds **zero new external Cargo dependencies**.

**Status:** Active rollout (`packages/`, `core/src/pkg/`, `imp/src/pkg/`, and
`imp pkg` shipped; remaining `[planned]` items stay tracked below; see the
2026-12-30 status note above for superseded CLI aliases and removed LOC caps). \
**Conventions:** `MUST`, `MUST NOT`, `SHOULD`, and `MAY` denote normative
requirement levels (RFC 2119). `[HEAD]` marks types, constants, files, routes,
and behaviors verified in the current open-source repository (2026-12-27
snapshot); `[planned]` marks additions or relocations proposed by this
specification or by its companion specifications. Existing code is cited by
file path and symbol name rather than volatile line numbers. All timestamps are
UTC Unix epoch milliseconds (`i64`) unless a cited `[HEAD]` symbol specifies
seconds. Line-of-code (LOC) counts report raw newline counts of non-test source
files (excluding `tests/`, `dist/`, `node_modules/`, `*_test.rs`, `*_tests.rs`,
`tests.rs`, `*.test.ts`, and `*.spec.ts`, and including inline `#[cfg(test)]`
blocks, matching `imp/tests/architecture_test.rs` and
`plugins/services/src/contracts/arch_gates.rs` `[HEAD]`).

Pair with [`agentic-calculus.md`](./agentic-calculus.md),
[`work-calculus.md`](./work-calculus.md),
[`service-topology.md`](./service-topology.md), [`store.md`](./store.md),
[`concentric-trust-rings.md`](./concentric-trust-rings.md),
[`tool-access.md`](./tool-access.md), [`blocks.md`](./blocks.md),
[`views.md`](./views.md), [`plugin-setup.md`](./plugin-setup.md),
[`agent-runtimes.md`](./agent-runtimes.md),
[`mobile-native.md`](./mobile-native.md), [`workbench.md`](./workbench.md),
[`offline.md`](./offline.md), [`visual-style.md`](./visual-style.md), and
[`workflows.md`](./workflows.md).

### Core Terminology (Defined on First Use)

<!-- mdformat off(reason: standard GFM table rendering) -->

| Term | Definition | Disambiguation / Avoid |
|---|---|---|
| **Package** | The sole unit of feature distribution, installation, and uninstallation: one self-contained directory containing `package.toml` and any non-empty subset of the six capability slots. | Replaces the overloaded term "plugin" for user-facing features. A package is **not** a single Rust crate, OS process, or capability set. |
| **Slot** | One of six strict, non-overlapping, singular runtime capability seams inside a package: `ui`, `protocol`, `tool`, `skill`, `state`, or `agent` (`state`, `agent`, `protocol`, `tool` map to `core/src/*`; `ui` and `skill` manifest structs live in `core::pkg` while `ui/` and `skills/` stay 100% outside `core/`). Each slot mounts independently into its own trust and execution boundary. | Distinct from `PluginGroupKind` (`Capability`, `Policy`, `Adapter`, `Observer`) in `core/src/contracts.rs` `[HEAD]`, which classifies `[[groups]]` inside a single `plugin.toml`. (Top-level repo `skills/` stays plural because it holds literal `SKILL.md` files.) |
| **Sub-manifest (`plugin.toml`)** | An existing `core::plugin` manifest (`PluginManifest` in `core/src/plugin/manifest.rs` `[HEAD]`) scoped to **one** slot contribution inside a package (at most one `cmd` and one narrow `[capabilities]` envelope). | Reused as the single-slot executable contract (no third manifest format). A package never shares one `plugin.toml` across two executable slots. |
| **Sealed bundle (`imp-bundle.toml`)** | The deterministic archive envelope produced by `imp pkg pack` `[planned]` carrying `schema_version = 2`, `kind = "package"`, metadata, and a complete SHA-256 `[[files]]` inventory (including `package.toml`). | Distinct from the authored `package.toml` (which holds no per-file hashes so authors do not churn digests on every edit). |
| **Participant (Agent, Human, State)** | One of three kinds of participants on one transactional-outbox event fabric: **Agents** (`trait Agent`, every `imp` process *is* an agent, addressed by protocol-scoped `AgentId`), **Humans** (via `ui/`), and trusted deterministic **State** (`Store` as the TCB: ACID, `policy:*`, durability). | Use `AgentId` and `trait Agent` everywhere (never `ActorId` or `trait Actor`). Operationally, human UI assets and sandboxes live in `ui/`, separate from `agent`. |
| **Protocol (`trait Protocol`)** | A swappable, two-method, `Store`-free real-code contract in `core::protocol`: `fn bind(&self) -> Binding` and `fn on(&self, event: &Event) -> Vec<Action>` (no JSON protocol DSL). `namespace` comes from `package.toml`. | Durable protocols (like `packages/swarm`) inject a `Store` client at construction time, never in the trait signature. Zero-code sprints use `MarkdownProtocol` over a plain `PROTOCOL.md`. |
| **Compactor** | A generic, trigger-driven, budgeted, lineage-preserving projection over a span of records: declares both *when* to run (`triggers` + `should_run`) and *how* to compress (`compact`). | Not restricted to `turn` or chat messages; unifies intra-agent tape compaction, inter-agent Rosetta KB consolidation, and human UI digests. |
| **Acting according to (vs. bound by)** | Agents and humans *act according to* protocols (shared `PROTOCOL.md` conventions, typed move tools, and event routing). Only hard physics at the `Store` and harness boundary (`policy:*`, RBAC, IFC taint, budgets, proofs, `ToolAuthorizer`) *bind* them. | Do not treat prompt prose, `PROTOCOL.md`, `SKILL.md`, or a UI check as a security boundary. |
| **Declarative dependency (`[requires]`)** | A versioned requirement in `package.toml` on a `contract`, `protocol`, or `schema` identifier (e.g., `contract:diff_provider@1`), satisfied at install/mount time by any compatible provider package over `Store` or `core::rpc`. | Allowed and first-class. Strictly distinct from direct Cargo, build-graph, or TypeScript source imports between sibling packages, which are **forbidden**. |
| **Overlay-free vs. overlay-bearing protocol** | **Overlay-free (default):** a `PROTOCOL.md` and/or real-code `trait Protocol` implementation with zero `policy:*` mutation (archives an immutable, un-interpreted `ac.protocol` `ProtocolSnapshot`, [`agentic-calculus.md`](./agentic-calculus.md) §4.2). **Overlay-bearing (optional, Rung 3):** additionally supplies a namespace-scoped, narrowing-only `policy:*` overlay requiring authenticated `Owner` approval on install and uninstall (`FB-3`). | Neither uses a JSON state-machine DSL; both work on today's `Store` once `FB-3` lands. |
| **Zero-package boot** | Compiling `imp` + `core/` + `clients/web/` with **zero** `packages/*` crates linked or installed (including `workbench` absent) and booting `imp ui` (empty authenticated host shell) + `imp pkg`/`install`/`uninstall`/`status`/`inspect`, paired with a **minimal-default boot** (`packages/{store,agent,swarm}`, still no `workbench`) running `imp state` + `imp agent` (Swarm of 1 = Solo). | Enforced mechanically in CI as Guardrail 3 (§2.9, item 3). |

<!-- mdformat on -->

--------------------------------------------------------------------------------

## 1. Problem, Thesis, Goals, Non-Goals & Core-vs-Packages Philosophy

### 1.1 Problem Statement: One Word Conflating Six Units

At `[HEAD]`, Impromptu has 34 open-source plugin directories under `plugins/*`
(`623` non-test Rust files / `721,110` L; `117` non-test TypeScript files /
`225,678` L) plus 6 non-plugin Cargo workspace members (`core`, `imp`,
`imp/tests/common`, `eval`, `ui`, `clients/web/embedded_assets`; `194` files /
`210,035` L) and 2 standalone Cargo crates (`clients/mobile/rust`, `clients/mobile/push-relay`;
`18` files / `7,786` L). The core defect is not that features ship a protocol
and a UI together. The defect is that one word — `plugin` — conflates **six**
unrelated units into a single artifact:

1.  An installable directory on disk.
2.  A Rust Cargo crate in the compile graph.
3.  A single OS subprocess (`cmd`) and one flat `[capabilities]` envelope
    (`PluginManifest` in `core/src/plugin/manifest.rs` `[HEAD]`).
4.  Compiled-in `Store` graph schemas (`register_*_graph_schemas` calls).
5.  Lifecycle and commit hooks (`turn.*`, `step.*`, `store.commit.*`).
6.  Frontend assets baked into Rust binaries via `include_str!` and
    `include_bytes!`.

That conflation mixes domain-free substrate (`store`, `turn`, `compaction`,
`tape`, `fs`, `shell`) and optional domain features (`swarm`, `flywheel`,
`workbench`, `github`, `computer`, `claude`, `codex`) inside one flat
`plugins/` directory. Five empirical failures are measurable directly at
`[HEAD]`:

<!-- mdformat off(reason: standard GFM table rendering) -->

| # | Measured Defect at `[HEAD]` | Exact Evidence | Operational Cost |
|---:|---|---|---|
| **P1** | **Inverted foundation (`store -> turn`)** | `31/33` other OSS plugins depend on `impromptu_turn` directly and `33/33` (`100%`) transitively because `plugins/store` imports 7 non-LLM top-level `impromptu_turn::*` paths (10 leaf symbols) across 7 files (`tools.rs`, `hooks.rs`, `rpc.rs`, `rpc_server.rs`, `adapter.rs`, `watcher.rs`, `store.rs`). Meanwhile `core/src/plugin/builder.rs` (`PluginBuilder`, `535` L) has `0` production callers in `plugins/`, while 5 plugins (`acp`, `claude`, `codex`, `speech2text`, `workbench`) import `impromptu_turn` solely for `PluginBuilder::new`. | `imp state` (`imp store`), `postgres_store`, `store_http`, `git`, and `workspace` cannot compile without the LLM turn-loop crate. |
| **P2** | **Fat-L1 substrate loophole** | `L1_SUBSTRATE_CRATES` (`plugins/services/src/contracts/arch.rs`) marks `impromptu_models` and `impromptu_agents` as free-to-import substrates, masking fan-out behind `l2_sibling_dep_edges = 6` (`tools/verify/arch_ratchet.toml`). `7/10` dependents of `impromptu_agents` (`computer`, `diff`, `flywheel`, `services`, `skills`, `swarm`, `tasks`) pull in `25,688` L + `axum` + `mcp_tools_lead.rs` + `impromptu_models` + `17` embedded UI assets solely for `CommandHandler` and/or `AfterCommitHandler`. | Forces the inverted `ModelsCommandHandler` adapter (`plugins/agents/src/session_commands.rs`) and bloats every coordinator rebuild. |
| **P3** | **Five mixed-bag monoliths (`47.2%` of OSS plugin Rust)** | `agents` (`25,688` L), `services` (`75,210` L), `swarm` (`127,464` L), `flywheel` (`92,913` L), and `tape` (`18,770` L) total `340,045 / 721,110` L (`47.2%`). `tape` is the only plugin forcing `impromptu_store` `features = ["sqlite"]` + `rusqlite`. `services` acts as a reincarnated host crate spanning RBAC, UI block validation, blobs, auto-update, approvals, and architecture gates. | Unrelated features cannot be disabled, uninstalled, or sandboxed independently; `flywheel` opens Tape's `traces.db` directly via `rusqlite` and duplicates GitHub REST calls to dodge G1. |
| **P4** | **UI baking, adapter drift & `clients/web/src/` blind spot** | Cross-plugin TS imports are already `0`, yet 10 Rust crates bake UI via `143` `include_str!`/`include_bytes!` calls (`workbench` `32`, `swarm` `47`, `models` `13`, `diff` `12`, `views` `12`, `flywheel` `8`, `tasks` `8`, `agents` `4`, `speech2text` `4`, `computer` `3`). `27/28` `[[ui.blocks]]` use same-origin `imp.module@1` (only `computer.watch` uses `imp.frame@1`; only `flywheel.dashboard` also offers `imp.view@1`). `8/28` declare `reads: ['*']`. `8/10` plugin UIs duplicate Direct-Store adapters (causing two live `cmd-${clientOpId}` drift bugs in `plugins/tasks/ui/index.ts`). `clients/web/src/` holds `24,960` L of G10-counted `api_*.rs` plus `34,497` L across 20 uncounted domain/RPC/cache files (`59,457` L combined). | Editing a UI view recompiles a Rust coordinator; `StaticUiHost` lacks a `mvp_plugins.json` producer; `workbench` cannot be cleanly uninstalled; drifted adapters silently break `agent_command` execution. |
| **P5** | **Scattered v1 installs & `core/` headroom ceiling** | `collect_bundle_asset_moves` (`imp/src/cli/plugin_share/install.rs`) scatters v1 bundle files across 6 sibling folders (`skills`, `layouts`, `themes`, `widgets`, `shared_sessions/<name>`, `shared_configs/<name>`) under `$XDG_DATA_HOME/impromptu/` plus `plugins/<name>/`. Meanwhile `core/src/` sits at `16,847 / 16,850` L (`3` L headroom, `imp/tests/architecture_test.rs`) because `8,102` L of OS/process/disk I/O and supervisor code (`child.rs`, `watch.rs`, `stack.rs`, `config.rs`, `plugin/{discovery,exec,peer,prepare,reload,supervisor}.rs`, `rpc/transport/*`) shares the crate with pure wire types. | Uninstall cannot be a single atomic directory delete, and `core/` cannot serve as a clean pure-traits hub until I/O moves out to `imp/`. |

<!-- mdformat on -->

### 1.2 Core Thesis: Three Participants, Equal-Peer Packages, Six Isolated Slots

> **Separate the unit of *packaging* (one self-contained folder, installed and
> uninstalled atomically) from the unit of *compile and runtime coupling* (six
> narrow, isolated capability slots on a depth-1 star over pure `core/`).**

Everything in Impromptu reduces to **three kinds of participants on one
transactional-outbox event fabric** (matching
[`agentic-calculus.md`](./agentic-calculus.md) §4.5), connected by **Protocols**
and **Tools**:

1.  **Agents** — *autonomous decision-makers*: every `imp` process *is* an agent
    hosting a `trait Agent` implementation (native `packages/agent` or external
    `packages/{claude,codex,acp}`), addressed by protocol-scoped `AgentId`.
2.  **Humans** — *human decision-makers*: operating the bare `ui/` host shell
    and mounted package views (so human-in-the-loop is a `yield` awaiting a
    verified `human:*` principal, with `policy:*` enforcing `MPA`, `endorse`,
    and `declassify`).
3.  **State** — *trusted deterministic participant (the TCB)*: `Store`, frozen
    at 6 primitives (`Node`, `Edge`, `Event`, `Table`, `Lease`, `Blob`) plus
    `policy:*`, `state/events`, and HTTP `302` for `> 16 MiB` external blobs.
    Conceptually (in Actor-model terms) State accepts `read`/`commit` messages
    and emits events; practically it stays distinct as the TCB for (a) ACID
    atomicity + transactional outbox, (b) authoritative enforcement of
    `policy:*`, RBAC, leases, and unforgeable stamps, and (c) deterministic
    durability.

Participants are connected by **Protocols** (two-method real-code `trait
Protocol { bind, on }` + plain `PROTOCOL.md` that agents *act according to*,
while only `Store` `policy:*` and harness physics *bind* them) and **Tools**
(pure typed `input -> output` actuators, oracles, edge adapters, and optional
read-only outside-knowledge retrieval such as `packages/rag`). Protocols and
domain state engines (such as POSIX trees in
[`work-calculus.md`](./work-calculus.md)) compose orthogonally, giving `N + M`
reuse instead of an `N * M` explosion.

Operationally, a package exposes any non-empty subset of **six strict,
non-overlapping, singular capability slots** — `ui`, `protocol`, `tool`, `skill`,
`state`, and `agent` (`ui` is
split from `agent` for CSP/origin-sandbox, asset-hash, and hot-reload isolation;
`skill` is split from `protocol` to separate single-agent `SKILL.md` craft
playbooks from shared multi-turn/multi-agent coordination; `agent` is strictly
singular for the single-agent seam):

<!-- mdformat off(reason: standard GFM table rendering) -->

| Slot | Participant / Seam | Calculus Role | What Belongs Here | What MUST NOT Live Here |
|---|---|---|---|---|
| **`ui/`** | Human lens | `infer` (human) / `project` | Static `[[ui.blocks]]`, `[[ui.pages]]`, `[[ui.views]]`, `[[ui.commands]]`, `[[ui.shortcuts]]`, `[ui.attachment_sources]`, `imp.view@1` specs, `imp.frame@1` JS/CSS, 1P `imp.module@1` assets, layouts, themes, generated `.d.ts`. | Any `cmd` subprocess, Rust coordinator imports, `include_str!` inside coordinator crates, bespoke `/api/<domain>/*` server routes, `turn.*` or `store.*` hooks. |
| **`protocol/`** | Protocol | `scope` / `coordinate` | Plain `PROTOCOL.md` (`pinned_instructions`, archived as immutable `ac.protocol` snapshot), optional real-code `trait Protocol { bind, on }` implementation (compiled-in Rust or out-of-process `core::rpc` coordinator outside `imp state`), and optional namespace-scoped narrowing-only `policy:*` overlay (`Owner`-only). | Custom JSON state-machine DSLs, `turn.*`, `step.*`, `model.*`, or `store.commit.before` hooks (physics live in `policy:*`), OS agent-process spawning, embedded UI assets, raw SQLite reads into another package's DB, direct HTTP/CDP scraping. |
| **`tool/`** | Tool | `actuate` | Pure typed `input -> output` `core::rpc` actuators, oracles, external edge adapters, and optional read-only outside-knowledge indexers (e.g., `packages/rag`) with explicit `DoorClass` (`read`, `two_way`, `one_way`) and optional `[setup]`. | Protocol state machines, `turn.*`/`step.*` message-rewriting hooks, `models` declarations, UI assets, direct imports of sibling packages. |
| **`skill/`** | Advisory aid | Advisory prompt craft | Declarative `SKILL.md` playbooks, local Markdown references, and read-only templates (described by `core::pkg::SkillMeta`). | Executable `cmd` daemons, `policy:*` rules, normative security gates, hidden `turn.*` hooks, secrets, or `Store` schema writes. |
| **`state/`** | State | `Value` / `Record` / `transform` | `StoreBackend` implementations (`store = 1`), HTTP/SSE `Store` server, domain state/artifact engines (`diff_provider = 1`, `workspace = 1`, `artifact_engine = 1`: hash, diff, join, materialize), and declarative domain JSON schemas. | LLM `Turn`/`Model` dependencies, `--dialect` flags or domain protocols inside `imp state`, UI assets, `turn.*` hooks. |
| **`agent/`** | Agent (singular) | `infer` / single-agent | Native and external/peer `trait Agent` runtimes (`agent_runtime = 1`), model providers (`model_provider = 1`), model routers, swappable `Compactor` algorithms (`compactor = 1`), single-agent tool-dispatch sandboxes, and agent-lifecycle bridges/spawners. | Hardcoded domain protocol rules (e.g., kanban/task tags) inside generic runtimes, UI assets, `store.commit.before` policy enforcement, multi-agent coordination protocols. |

<!-- mdformat on -->

### 1.3 Five-Directory Repo Root (No `utils/`, No `packages/default/`, No `packages/solo/`)

Impromptu collapses its entire architecture into **five top-level directories**
forming a flat **depth-1 dependency star**. Every default implementation lives
under `packages/` as an equal peer alongside optional and third-party features,
so defaults eat their own dogfood on the exact same `core/` traits — "defaults"
is simply the set of packages `imp init` enables out of the box
(`store`, `agent`, `fs`, `shell`, `net`, `swarm`, `skills`, and `workbench`).

**No junk drawers and no wrapper packages.** Top-level `utils/`, `util/`,
`common/`, `helpers/`, `shared/`, and `contracts/` are forbidden, as are
`packages/default/`, `packages/core-tools/`, and `packages/solo/` (`packages/swarm`
is the **sole default protocol**; Solo = Swarm of 1). Every capability has one
named owner:

<!-- mdformat off(reason: standard GFM table rendering) -->

| Top-Level Dir | Role | What Lives Here | What MUST NOT Live Here |
|---|---|---|---|
| **`core/`** | Pure traits & wire types **ONLY** | Five pure modules `core/src/{state,agent,protocol,tool,pkg}/` (all singular; tiny `[slots.ui]` `UiBlockSpec`/`UiPageSpec` and `SkillMeta` manifest structs live inside `core::pkg` — no `core/src/ui/` or `core/src/skill/`) plus shared pure primitives (`lib.rs`, `types.rs`, `contracts.rs`, `redact.rs`, `kernel.rs`, `emit.rs`). Zero I/O, zero implementations, zero heavy deps. | `rusqlite`, `axum`, `reqwest`, `tokio-postgres`, `tokio-tungstenite`, `image`, `nix`, `process-wrap`, `dirs`, `shellexpand`, `async-trait`, `toml_edit`, `std::{fs,net,process}`, `tokio::{fs,net,process}` (non-I/O `tokio::sync` allowed), UI assets, `ac.*`/`wc.*` constants, or any `packages/*` import. |
| **`imp/`** | Agent process, thin CLI & package runtime | **Every `imp` process *is* an agent** (calls `bind()`, subscribes to `inbox:<ns>:<agent_id>`, feeds `agent/loop`, zero central broker) + thin CLI (`imp state` [alias `imp store`], `imp ui`, `imp agent`, `imp pkg` with permanent `imp pkg install`/`uninstall` AND permanent top-level `imp install`/`uninstall` aliases, plus `init`, `status`, `inspect`, and non-domain ops verbs) + `imp/src/pkg/` installer/resolver/codegen + `imp/src/runtime/` (process supervisor, RPC transport, `MarkdownProtocol`, `PathGuard`/`SpillSink` I/O). | Unconditional `packages/*` deps (all `optional = true`), workflow or JSON protocol DSLs, `workflow/` crate, domain CLI subcommands (e.g., `flywheel` moves behind optional package dispatch). |
| **`ui/`** | Bare UI host shell **ONLY** | `clients/web/manifest` (headless validator leaf), `ui/host` (`StaticUiHost`, auth, router, `@imp/core` Direct-Store TS SDK, `<imp-frame>`, `ViewSpec` renderer, `<imp-confirm-gate>`, `@imp/theme`, `@imp/components`), `clients/web/embedded_assets`. | **`workbench`**, any `packages/*` Rust/TS import, `rusqlite`, or domain `/api/<domain>/*` routes. |
| **`skills/`** *(plural)* | Literal universal `SKILL.md` files | Only literal universal Markdown skills and references (e.g., `create-package`, `verify`, `review`, `hacking-impromptu`, `references/`). **`0` Rust crates.** | Rust loader code (lives in `packages/skills` / `imp/`), feature-specific skills (ship in `packages/<name>/skill/`). |
| **`packages/`** *(plural)* | **ALL** equal-peer implementations | `store`, `postgres-store`, `agent`, `fs`, `shell`, `net`, `skills`, `swarm` (sole default protocol; Solo = Swarm of 1), `workbench`, `tasks`, `flywheel`, `work-calculus`, `diff`, `computer`, `claude`, `codex`, `acp`, `gemini`, `models`, `mcp`, `codemode`, `git`, `github`, `workspace`, `knowledge`, `telemetry`, `speech2text`, `views`, `cron`, `feedback`, `media`, `insights`, `spawn`, `agents-runtime`, `auto-update`, `arch-inspect`, `inbox`, `rag` (optional), etc. | Sibling `packages/A -> packages/B` code imports, `imp/` or `clients/web/` Rust imports, `packages/default/`, `packages/solo/`, `packages/core-tools/`. |

<!-- mdformat on -->

Supporting non-runtime repository directories (`tools/eval/`, `clients/mobile/` including
`clients/mobile/push-relay/`, `specs/`, `tools/verify/`, `tools/scripts/`) keep their existing
roles; `tools/eval/` and `clients/mobile/rust/` are consumers (never imported by `core/`,
`ui/`, or `packages/*`). Downstream distributions MAY maintain a parallel
`<vendor>/packages/` overlay following the exact same six-slot and depth-1 star
rules (`TrustRing::Ring1b` when compiled in, `Ring2` when installed
externally).

### 1.4 Goals

-   **G-1 (Cohesive packaging, zero runtime coupling):** Let an author ship a
    `Protocol + UI + Tool + Skill` (plus optional `State` or `Agent`) feature
    as one installable folder or `.tar.gz`, while mounting every slot into an
    isolated process/trust boundary communicating solely over `Store` and
    `core::rpc`.
-   **G-2 (Atomic single-folder lifecycle):** Install every package into one
    self-contained directory (`~/.config/impromptu/packages/<name>/`) so
    `imp uninstall <name>` removes all package files in one atomic directory
    delete with zero orphaned files scattered across user directories.
-   **G-3 (Clean cross-package composition without code coupling):** Forbid all
    direct Cargo, build-graph, and TypeScript source imports between sibling
    packages, while providing first-class declarative `[requires]` and
    `[provides]` dependencies on versioned contracts, protocols, and `Store`
    schemas so providers stay swappable (`git` <-> Jujutsu, `claude` <->
    `codex`).
-   **G-4 (Pure-traits `core/` & depth-1 star):** Break `store -> turn` and
    every `packages/A -> packages/B` edge so every package depends **only** on
    `core/` (strictly pure traits & wire types, zero I/O, zero heavy deps),
    standardize on two-method `trait Protocol { bind, on }` + `trait Agent` +
    `AgentId` + trigger-driven `Compactor`, ship `packages/swarm` as the sole
    default protocol (Solo = Swarm of 1), and enforce the boundary via three
    `doctor.sh` guardrails including zero-package and minimal-default CI boot
    tests with `workbench` absent.
-   **G-5 (Safe Human UIs & mobile parity):** Make `imp.view@1` (zero JS)
    the portable default and `imp.frame@1` (opaque-origin sandbox) the
    interactive default, eliminate confused-deputy `Ring2` commits via
    host-rendered `<imp-confirm-gate>`, close all eight `[HEAD]` seams
    (`FB-1`–`FB-8`), and unify the 8 duplicated Direct-Store TS adapters into
    one SDK with generated `.d.ts` types.
-   **G-6 (First-class, low-friction DX):** Provide `imp state` (alias
    `imp store`), `imp ui`, `imp agent`, and `imp pkg` (with permanent
    `imp pkg install`/`uninstall` **and** permanent top-level `imp install`/
    `imp uninstall` aliases), per-slot
    enable/disable, five independent hot-reload paths, deterministic
    SHA-256 lock/digest pinning, and a zero-npm, zero-new-crate Rust
    implementation.
-   **G-7 (Incremental, rollback-safe migration):** Unbundle all 34 OSS plugins
    across six independently landable waves (`W0`–`W5`) preserving live `:7700`
    operation, existing `Store` node IDs, and backward compatibility with
    standalone `plugin.toml` and `imp-bundle.toml` v1 during transition.

### 1.5 Strict Non-Goals

-   **NG-1 (No repo edits in this spec):** No code, manifest, or directory
    moves land until this spec is approved and sliced into `W0`–`W5`.
-   **NG-2 (No duplication of Layer 1 or Layer 2 calculi):** Scope semantics,
    IFC lattices, Rosetta KB anchors, `INV-AC-01`–`INV-AC-22`, and
    `GAP-01`–`GAP-06`, `GAP-08`, `GAP-09`, `GAP-11`, `GAP-12` stay canonical in
    [`agentic-calculus.md`](./agentic-calculus.md) and
    [`work-calculus.md`](./work-calculus.md).
-   **NG-3 (No third manifest format or JSON protocol DSL):** This spec does not
    replace `plugin.toml` for single-slot executables, does not embed a
    workflow DSL or custom JSON state-machine protocol schema in `imp/`
    (preserving [`workflows.md`](./workflows.md)), and does not ship
    `packages/default/`, `packages/solo/`, `packages/core-tools/`,
    `packages/race`, or `packages/factory` out of the box.
-   **NG-4 (No hosted public marketplace or in-app iOS storefront):** Packages
    install from local directories, `.tar.gz` archives, Git URLs, or configured
    operator registries onto the user's own self-hosted machine/server. No
    in-app third-party bundle store is added to iOS (preserving Apple App Store
    Guidelines 2.5.2 and 4.7 per [`mobile-native.md`](./mobile-native.md)).
-   **NG-5 (No dynamic native `.so`/`.dylib` loading or arbitrary install
    scripts):** Packages MUST NOT ship `postinstall`/`preuninstall` shell hooks
    or dynamically loaded shared libraries. Executable slots run as
    out-of-process `core::rpc` v1 binaries (or compiled-in `Ring1a`/`Ring1b`
    crates behind Cargo features); binary/auth/secret provisioning uses
    declarative `plugin.toml` `[setup]` gated by `DoorClass::OneWay` per
    [`plugin-setup.md`](./plugin-setup.md).
-   **NG-6 (No SAT-solving multi-version diamond runtime):** At most one
    version of a given package `name` and `namespace` is installed per
    Impromptu config root at a time. Contract/protocol/schema compatibility
    uses integer major versions (`@<major>`), not nested `node_modules`-style
    side-by-side copies. (Historical immutable `ac.protocol` nodes of older
    versions still coexist in `Store`.)
-   **NG-7 (No day-1 big-bang directory rename):** Moving all 34 directories at
    once would churn every in-flight change. `W0`–`W4` enforce the boundary in
    place first; relocation timing is governed by `W5` and `OD-PKG-01`.

### 1.6 Relationship to Sibling Specifications

<!-- mdformat off(reason: standard GFM table rendering) -->

| Sibling Spec | Boundary with `specs/packages.md` |
|---|---|
| [`agentic-calculus.md`](./agentic-calculus.md) | Defines Layer 1 operational semantics, `trait Protocol { bind, on }`, `ProtocolSnapshot` (`ac.protocol`), transactional-outbox pub/sub, `GAP-08`/`GAP-09`/`GAP-11`/`GAP-12`, `RT-01`–`RT-05`, `INV-AC-01`–`INV-AC-22`, and slices `A0`–`A6`. Fully aligned: `AgentId`, `IfcLabel`, `TrustClass`, `RecordClass`, and `RejectionDisposition` live once in `core::types` (zero duplicate enums, zero `core::protocol` ↔ `core::state` ↔ `core::agent` imports). |
| [`work-calculus.md`](./work-calculus.md) | Defines Layer 2 POSIX file-tree engine and `converge` Merge Train (`GAP-01`–`GAP-06`, `M0`–`M6`). Ships as an equal-peer package `packages/work-calculus` (`state/` + `protocol/` + `tool/` + `skill/`), never inside `core/` or `state/store`. |
| [`service-topology.md`](./service-topology.md) | Defines the Option B pure `Store`, `StaticUiHost`, and `S0`–`S5` cutover. This spec aligns the CLI to `imp state` (compatibility alias `imp store`), `imp ui`, `imp agent`, and `imp pkg` (with permanent `imp pkg install`/`uninstall` and `imp install`/`uninstall` aliases), plus the `mvp_plugins.json` producer (`FB-1`). |
| [`concentric-trust-rings.md`](./concentric-trust-rings.md) & [`blocks.md`](./blocks.md) | Define `TrustRing` (`Ring0`, `Ring1a`, `Ring1b`, `Ring2`, `Ring3a`, `Ring3b`), `BrowserTrust`, `OD-5(A)`, `[[ui.blocks]]`, and Stage-A filtering. This spec binds every package slot and install root to those exact rings without self-assertion. |
| [`tool-access.md`](./tool-access.md) & [`plugin-setup.md`](./plugin-setup.md) | Define `DoorClass::{Read, TwoWay, OneWay}`, `ToolAuthorizer`, and declarative `[setup]` + `SecretStore`. Reused verbatim inside `core::tool` and per-slot `plugin.toml` files. |
| [`agent-runtimes.md`](./agent-runtimes.md) | Defines the `agent_runtime = 1` wire contract. External harnesses (`claude`, `codex`, `acp`) mount via `[[slots.agent]]` providing `contract:agent_runtime@1`. |
| [`views.md`](./views.md) & [`mobile-native.md`](./mobile-native.md) | Define `imp.view@1` (`MAX_VIEW_SPEC_BYTES = 32 KiB`), iOS Zone A/Zone B, and direct-Store mode. This spec moves the minimal `ViewSpec` validator/renderer into core `ui/` (keeping the `views` authoring/registry feature in `packages/views`) and mandates Tier-1 fallback for direct-Store iOS. |
| [`workbench.md`](./workbench.md) | Defines the canonical Workbench PWA shell. Under this spec, `workbench` moves to `packages/workbench` (installed by default in the standard bundle, completely uninstallable under zero-package boot). |

<!-- mdformat on -->

--------------------------------------------------------------------------------

## 2. Pure `core/` Contracts & Depth-1 Star Dependency DAG

### 2.1 Depth-1 Dependency Star (Zero Cross-Subsystem Edges)

Every implementation — `ui/` and **every** `packages/*` crate (defaults and
optional features alike) — depends **only** on `core/`. There are zero sibling
code imports, zero intermediate core-implementation crates, and zero cycles.
Inside `core/` itself, `core::protocol`, `core::state`, and `core::agent` have
**zero** cross-imports (shared primitive types `AgentId`,
`RejectionDisposition`, `IfcLabel`, `TrustClass`, `RecordClass`, `RefFut`, and
`BoxFut` sit in `core::types` / `core/src/lib.rs`, and `ToolSpec`/`DoorClass` sit in
`core::tool`):

<!-- mdformat off(reason: standard GFM table rendering) -->

| Directory / Module | Allowed Compile-Time Workspace Deps | Runtime / Wire Composition | Swappability Guarantee |
|---|---|---|---|
| **`core/`** (`state`, `agent`, `protocol`, `tool`, `pkg`) | *(none)* | Pure traits & wire types only (zero I/O, zero heavy deps). `core::protocol`, `core::state`, and `core::agent` MUST NOT import one another (`core::pkg` MAY import `core::{agent,tool}` for `CompactionTrigger`/`DoorClass`). | Single shared ABI hub; swapping any implementation never recompiles unrelated peers. |
| **`packages/*`** (every equal-peer package) | **`core/` only** (Rust); `ui/` slot TS imports only `@imp/core` (non-`host/`), `@imp/theme`, `@imp/components` | Composes with peers strictly via declarative `[provides]`/`[requires]` over `Store` (HTTP/SSE / `core::rpc`) and constructor-injected `core::*` traits. | Zero `packages/A -> packages/B` code imports. Swap `store`, `agent`, `swarm`, `fs`, `git`, or `workbench` independently. |
| **`clients/web/`** (`manifest`, `host`, `embedded_assets`) | **`core/` only** (`ui/host` -> `clients/web/manifest`, `clients/web/embedded_assets`) | Talks to `imp state` strictly over HTTP/SSE (`SyncTransport`); reads `mvp_plugins.json` from disk. | Zero `packages/*` Rust/TS deps; boots cleanly with `workbench` absent. |
| **`skills/`** | *(none — `0` Rust crates)* | Literal universal `SKILL.md` files scanned by `packages/skills` / `imp/` into `core::pkg::SkillMeta`. | Pure Markdown; zero build coupling. |
| **`imp/`** (agent process + CLI + `imp/src/pkg/`) | `core/`, `clients/web/manifest`, `ui/host` (`optional = true`), `packages/*` (**all** `optional = true`) | Single composition root: wires `core::*` traits (e.g., injects `Store` client into `SwarmProtocol::new(store, cfg)`), runs `imp/src/pkg/`, and subscribes each agent process to `inbox:<ns>:<agent_id>`. | `0` `packages/*` crates resolved in zero-package boot. |

<!-- mdformat on -->

```mermaid
flowchart BT
  subgraph CORE["core/ — pure traits & wire types ONLY (0 I/O, 0 heavy deps)"]
    CT["types (AgentId, IfcLabel, TrustClass, RejectionDisposition)"]
    CM["state · agent · protocol · tool · pkg (incl. UiBlockSpec, SkillMeta)"]
  end

  SKILLS["skills/ (literal SKILL.md, 0 Rust)"]

  subgraph UI["ui/ (bare host shell, NO workbench)"]
    UMAN["clients/web/manifest (headless)"]
    UASS["clients/web/embedded_assets (0 deps)"]
    UHOST["ui/host (StaticUiHost + @imp/*)"]
  end

  subgraph PKGS["packages/* (ALL equal peers, 0 sibling code imports)"]
    PSTORE["store · postgres-store"]
    PAGENT["agent · claude · codex · acp"]
    PTOOL["fs · shell · net · rag · computer"]
    PPROTO["swarm (sole default) · tasks · flywheel"]
    POTHER["workbench · work-calculus · git · skills · ..."]
  end

  IMP["imp/ (every imp IS an agent + CLI + imp/src/pkg/)"]

  PSTORE --> CORE
  PAGENT --> CORE
  PTOOL --> CORE
  PPROTO --> CORE
  POTHER --> CORE
  PPROTO -. "declarative [requires] ONLY (Store / core::rpc)" .-> PSTORE
  PPROTO -. "declarative [requires] ONLY" .-> PAGENT

  UMAN --> CORE
  UHOST --> CORE & UMAN & UASS
  UHOST -. "HTTP/SSE SyncTransport only" .-> PSTORE

  IMP --> CORE & UMAN
  IMP -. "optional [ui]" .-> UHOST
  IMP -. "optional Cargo features (0 in zero-pkg boot)" .-> PKGS
  IMP -. "reads SKILL.md" .-> SKILLS
```

*Why `core/` becomes strictly pure traits & wire types:* At `[HEAD]`,
`core/src/` is `16,847` L and already exports `PluginBuilder`
(`core/src/plugin/builder.rs`), `ToolCallResult`
(`core/src/plugin/lifecycle.rs`), `schema_for` and `contract_method_spec`
(`core/src/rpc/schema.rs`), `VALID_DOOR_SLUGS` and `validate_door_slug`
(`core/src/plugin/protocol.rs`), and `BoxFut` / `RefFut` (`core/src/lib.rs`),
with zero `rusqlite`/`axum`/`reqwest`. Moving the `8,102` L of I/O, process,
and transport modules (`child.rs`, `watch.rs`, `stack.rs`, `config.rs`,
`plugin/{discovery,exec,peer,prepare,reload,supervisor}.rs`, and
`rpc/transport/{loop_io,mod,registry}.rs`) plus the disk-I/O helpers in
`core/src/plugin/manifest_parse.rs` (`std::fs::{canonicalize,read_dir}`) out of
`core/` into `imp/src/runtime/` lets `core/` drop `nix`, `process-wrap`, `dirs`,
`shellexpand`, and `tokio::{fs,net,process}` (keeping non-I/O `tokio::sync`)
while hosting one canonical copy of `DoorClass`,
`IfcLabel`, `TrustClass`, `RejectionDisposition`, `AgentId`, `StoreBackend`,
`trait Agent`, `trait Compactor`, `trait Protocol`, `SkillMeta`, and
`PackageManifest` — eliminating duplicate wire enums and `schemars` conversion
shims everywhere. Because `packages/*` and `clients/web/` cannot import `imp/`, `core/`
retains pure zero-I/O config/data structs and narrow traits (`ConfigProvider`
and `ExecPlugins` in `core::pkg`, `ChildSpawner` in `core::tool`); `W4.1a`
migrates all `[HEAD]` callers under `plugins/*/src/` and `clients/web/src/` (`221` files
/ `426` direct `impromptu_core::` path references, plus grouped imports and
`imp/src/`/`tests/`) onto those pure structs,
constructor-injected `imp/src/runtime/` implementations, or local APIs before
`W4.1b` deletes the legacy `core/` I/O modules.

### 2.2 `core::state` & `state/store`: Frozen 6-Primitive `Store` and `state/events`

`core/src/state/` holds **only** pure traits and wire types (zero I/O, zero
`rusqlite`/`axum`/`reqwest`, zero `core::agent`/`core::protocol` imports).
Default implementations ship as equal-peer packages `state/store` and
`packages/postgres-store`, each depending **only** on `core/`:

-   **`core/src/state/` (pure traits & wire types `[planned]`):** The
    6-primitive `StoreBackend` / `StoreClient` traits and wire types (`Node`,
    `Edge`, `StoreEvent`, `CommitOp`, `Precondition`, `Handle`, `StoreRead`,
    `CommitError`, `CommitDiagnostic`, `ObservedMeta` from
    `plugins/store/src/backend.rs` `[HEAD]`), declarative policy model types
    (`ALL_POLICY_NODE_IDS`, `PolicyRole`, `PolicyProvenance`, and the 8
    `policy:*` doc structs from `plugins/store/src/policy/model.rs` `[HEAD]`:
    `policy:protected_writes`, `policy:rbac`, `policy:graph_schema`,
    `policy:table_rules`, `policy:tag_rules`, `policy:node_rules`,
    `policy:edge_rules`, `policy:state_machine`), pure ORM/schema types
    (`store_table!`, `NodeSchema`, `EdgeSchema`, `TableSpec` from
    `plugins/store/src/orm.rs` `[HEAD]` — **only** the pure trait/wire subset
    moves from `backend.rs`, `policy/model.rs`, and `orm.rs`;
    `GraphSchemaRegistry` and runtime helper/validation impls stay in
    `state/store` so `core/src/state/` fits `<= 7,500` L), and **`state/events`** traits/types
    (named `state/events` rather than `command_bus` because it covers both
    queued durable commands and post-commit reactive subscriptions):
    `AGENT_COMMAND_KIND` (`"agent_command"`), `AGENT_COMMAND_ID_PREFIX`
    (`"cmd:"`), `AGENT_COMMAND_LEASE_NAMESPACE` (`"cmd"`),
    `EDGE_COMMAND_ASSIGNED_TO` (`"assigned_to"`), `AgentCommandStatus`,
    `AgentCommandBody`, `AgentCommandNode`, `CommandHandler`, and
    `AfterCommitHandler` (extracted from `plugins/agents/src/command_loop.rs`
    `[HEAD]`, using `core::tool::DoorClass`). Lifting `state/events` drops
    `7/10` dependencies on `impromptu_agents` and deletes the inverted
    `ModelsCommandHandler` adapter in `plugins/agents/src/session_commands.rs`
    `[HEAD]`.
-   **`state/store` (equal-peer default `Store` package, `contract:store@1`):**
    Houses `MemoryBackend`, `SqliteBackend` (opt-in `sqlite` feature),
    `DeclarativePolicyEngine`, `GraphSchemaRegistry`,
    `apply_bundle_overlay_strict` (`FB-3`, §4.5.4, alongside `PolicyDocBundle`
    moved from `imp/src/store_seed.rs` `[HEAD]`), `CommandHandlerRegistry`,
    `CommandExecutor`, and `verify_one_way_approval` (from
    `plugins/agents/src/command_approval.rs` `[HEAD]`), the Option B pure
    HTTP/SSE server and `HttpStoreBackend` (from `plugins/store_http` `[HEAD]`,
    including auth/OIDC, push, traces, WebMCP relay, and `leases_blobs.rs`
    thumbnailing deduplicated with `plugins/services/src/blobs.rs`; clearing its
    misleading `distribution = "external-only"` tag), and — in a separate
    isolated `[[slots.tool]]` slot — the 15 agent-facing `Store` client tools
    from `plugins/store/src/tools.rs` `[HEAD]` (`node_get`, `node_query`,
    `node_put`, `node_delete`, `edge_list`, `edge_put`, `edge_delete`,
    `commit`, etc., plus `rpc_server.rs`'s `OutputTurnExt` tool-dispatch
    branch). The remaining 6 files importing `impromptu_turn` (`adapter.rs`,
    `hooks.rs`, `rpc.rs`, `rpc_server.rs`, `store.rs`, `watcher.rs`) switch to
    `core::rpc::schema::contract_method_spec`, `ExecPlugins`
    (`core/src/plugin/exec.rs` `[HEAD]`, trait retained in `core::pkg`),
    `core::plugin::lifecycle::ToolCallResult`, `core::tool::DoorClass` /
    `validate_door_slug`, and `core::tool::TrustedConfig` (replacing
    `ContextTurnExt::trusted`) — **breaking `store -> turn`** so
    `state/store` depends on **`core/` only**.
-   **`packages/postgres-store` (equal-peer `StoreBackend`, `contract:store@1`):**
    Multi-tenant PostgreSQL `StoreBackend` (`plugins/postgres_store` `[HEAD]`),
    implementing `core::state::StoreBackend` directly with **zero** dependency
    on `state/store` or `packages/agent` (`100%` `turn`-free).

*Externalized State vs. Context vs. Outside Knowledge (RAG is a `Tool`, not a
`Store` primitive):* **Context** is what sits inside one agent's ephemeral
prompt window. **State** (`Store`) is **externalized, durable agent state**
(exact lineage, values/fingerprints, attested proofs, leases, cursors, and
events). It stays frozen strictly at its 6 tiny primitives (`Node`, `Edge`,
`Event`, `Table`, `Lease`, `Blob`) plus `policy:*` and `state/events` — with
**zero** semantic/RAG predicates, **zero** RAG verbs, and **zero** index-driver
hooks added to `Store`'s `query` API, so SQLite, PostgreSQL, and any external
`StoreBackend` remain drop-in interchangeable. Large external blobs
(`> 16 MiB`, matching `GAP-05` in [`work-calculus.md`](./work-calculus.md)
§3.4) add zero new API verbs either: `GET /api/v1/blobs/<id>` returns a
standard HTTP `302` redirect when backed externally while `Store` retains the
fingerprint and locator. **Outside knowledge** — RAG / semantic retrieval —
ships strictly as an optional **read-only `Tool` package** (e.g.,
`packages/rag`, `[[slots.tool]]`, `door = "read"`) that subscribes to
`state/events` (observe-only) to maintain its own derived index and exposes a
normal read-only tool (`query -> Vec<NodeId>`), just like `grep` or `ripgrep`.
Callers read returned `NodeId`s through normal RBAC-gated `Store` reads. To
prevent existence-oracle leaks, `packages/rag` MUST scope/filter returned
`NodeId`s to caller-visible `policy:rbac` (never indexing or surfacing
unauthorized scopes to a caller) and MUST evict entries immediately on
`node.redacted` so `Hidden`/`Purging`/`Purged` nodes are never returned
(`INV-AC-20`). Domain artifact algebras (such as POSIX Merkle trees in
`packages/work-calculus`) and external `StoreBackend`s remain swappable
`[[slots.state]]` packages.

### 2.3 `core::agent` & `packages/agent`: `trait Agent`, `Compactor`, `models_wire`, and `agent/loop`

`core/src/agent/` holds strictly pure **single-agent** traits and wire types
(zero I/O, zero `core::state` or `core::protocol` imports). `packages/agent` is
the equal-peer default native `Agent` package (kept out of `imp/` so
`imp state` and `imp ui` never drag in LLM turn-loop code, and so `tools/eval/` can
embed it without pulling in the CLI). It has **zero** `swarm` hardcoded inside
it — it speaks `swarm` simply because `packages/swarm` is installed.

#### 2.3.1 Why `turn` Exists — and Why Nothing Else Depends on It

When a participant is a human in `ui/`, `packages/claude`, `packages/codex`, or
a `packages/acp` peer, it already owns its execution loop and simply speaks
protocol moves over `Store`. `packages/agent`'s `turn` module is needed for
**one** job: running a native LLM agent directly against stateless raw model
APIs (`prompt -> text | tool_call`), where it:

1.  Assembles the KV-cache-safe 4-slot prompt (`tools -> system[0] ->`
    epoch-frozen `Protocol system[1] -> messages`, with
    `preserve_wire_tool_specs` in `plugins/turn/src/turn/context.rs` `[HEAD]`,
    per [`agentic-calculus.md`](./agentic-calculus.md) §4.3).
2.  Journals durable, crash-safe phases via `TurnJournal` and `TurnPhase`
    (`plugins/turn/src/durable_journal.rs` `[HEAD]`) so a crash mid-tool never
    double-fires a `ToolReplaySafety::Unsafe` side effect.
3.  Enforces `ToolAuthorizer`, IFC taint, budgets, and `MPA`/`HITL` gates
    before every tool call.
4.  Dispatches lifecycle events to the configured `Compactor` (never hardcoding
    a single compaction schedule).

Thus `packages/agent` is simply **Impromptu's default built-in native-LLM
`Agent` implementation**, cleanly swappable for `packages/claude`,
`packages/codex`, `packages/acp`, or any `[[slots.agent]]` provider implementing
`contract:agent_runtime@1`.

#### 2.3.2 `trait Agent` and Generic Trigger-Driven `Compactor` (`core/src/agent/` `[planned]`)

Compaction is **not** tied to `turn` or chat messages. It is a **budgeted,
lineage-preserving projection over a record span**, and **when** compaction
runs is part of the algorithm — not hardcoded in the host. A single `Compactor`
trait unifies three jobs that are otherwise separate subsystems:

<!-- mdformat off(reason: standard GFM table rendering) -->

| Use Case | Caller | Typical Trigger(s) | `NodeSpan` Input | `PinnedSlots` (Untouched) | Output Destination |
|---|---|---|---|---|---|
| **1. Intra-agent tape compaction** | `packages/agent` (`turn`) | `tool.done` (eager output fold), `high_water` (e.g., `> 70%`/`88%`), `turn.done` | Active `tape` messages & tool outputs | `tools`, `system[0]`, frozen `Protocol system[1]`, active `ToolCall`/`ToolResult` tail | Compacted context window + `derived_from` lineage |
| **2. Inter-agent Rosetta KB consolidation** | `packages/knowledge` (via `core::rpc` / `imp/`) | `scope.closed`, `idle.tick` (async sleep-time) | Completed scope/thread `Store` nodes | `NormativePolicy` (read-only), `protocol_ref`, required `6+1` anchors | `ac.rosetta` index node (`<= 8,192` B target, `12,288` B hard cap) |
| **3. Human UI digests & briefs** | Package coordinator (e.g., `swarm` brief) | `turn.done`, `scope.closed`, `idle.tick` | Window of raw `Store` events/nodes (e.g., 200 events) | Open `NeedsElicitation` / unresolved approval IDs | Bounded summary `Node` (e.g., 5-line digest card) read by `ui/` |

<!-- mdformat on -->

Provider-specific wire quirks (such as preserving `Message.signature` and
`ToolCall.signature` verbatim, cache-breakpoint tags, and keeping
`ToolCall`/`ToolResult` pairs intact via `align_cut_backward` and
`tool_pairing_is_valid` in `plugins/compaction/src/strategies.rs` `[HEAD]`)
stay in the thin model-wire adapter and `packages/agent` boundary so
`Compactor` algorithms remain model-agnostic. `core::agent` stays `Store`-free
and reuses `RefFut` (`core/src/lib.rs` `[HEAD]`) so `async-trait` remains banned
in `core/Cargo.toml` (`imp/tests/architecture_test.rs` `[HEAD]`):

```rust
// core/src/agent/mod.rs [planned] — pure traits & wire types, zero I/O,
// zero async-trait, zero imports from core::state or core::protocol.

use crate::RefFut;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Single-agent execution contract shared by default `packages/agent` and
/// adapters wrapping external `contract:agent_runtime@1` packages.
pub trait Agent: Send + Sync {
    /// Stable runtime identifier (e.g., "imp.agent", "claude", "codex", "acp").
    fn id(&self) -> &str;
    /// Run one bounded agent invocation within an active scope/session.
    fn run(&self, req: AgentRunRequest) -> RefFut<'_, Result<AgentRunOutcome, AgentError>>;
    /// Request cooperative cancellation of an in-flight invocation.
    fn cancel<'a>(&'a self, run_id: &'a str) -> RefFut<'a, Result<(), AgentError>>;
}

/// Lifecycle hooks on which a `Compactor` may elect to fire.
/// The host emits these events; the algorithm decides whether to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
pub enum CompactionTrigger {
    /// Immediately after a tool call finishes (e.g., eager giant-output pruning).
    #[serde(rename = "tool.done")]
    ToolDone,
    /// After a single agent turn finishes.
    #[serde(rename = "turn.done")]
    TurnDone,
    /// When estimated usage crosses a configured ratio or hard ceiling.
    #[serde(rename = "high_water")]
    HighWater,
    /// When a structured `with_scope` / phase reaches a terminal state.
    #[serde(rename = "scope.closed")]
    ScopeClosed,
    /// Out-of-band background tick (e.g., sleep-time pre-compaction into Store).
    #[serde(rename = "idle.tick")]
    IdleTick,
}

/// Lightweight, zero-I/O snapshot passed to `Compactor::should_run`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompactionProbe {
    pub trigger: CompactionTrigger,
    pub scope_id: String,
    pub item_count: usize,
    pub est_tokens: u64,
    pub total_bytes: u64,
    pub budget: CompactionBudget,
    /// Present on `tool.done` (bytes of the just-completed tool result).
    pub last_tool_output_bytes: Option<u64>,
    /// Present on `idle.tick` (elapsed idle milliseconds since last activity).
    pub idle_ms: Option<u64>,
    /// Monotonic count of prior compactions in this scope/epoch.
    pub prior_compactions: u32,
    /// True when the caller is already inside a compaction pass (prevents recursion).
    pub in_compaction: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CompactionDecision {
    Skip,
    /// Run synchronously before the next model step or scope exit.
    RunBlocking,
    /// Run asynchronously out-of-band (e.g., pre-write a summary node to Store).
    RunBackground,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompactionBudget {
    pub max_output_tokens: u64,
    pub max_output_bytes: u64,
    pub min_kept_tail_items: usize,
    pub max_derived_from: usize, // e.g., 32 for ac.rosetta (INV-AC-18)
    pub max_wall_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpanItem {
    pub id: String,
    pub kind: String,
    pub est_tokens: u64,
    pub bytes: u64,
    /// Optional atomic grouping key (e.g., ToolCall/ToolResult pair ID);
    /// the host rejects cuts that split items sharing a `pair_group`.
    pub pair_group: Option<String>,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeSpan {
    pub scope_id: String,
    pub epoch: u64,
    pub items: Vec<SpanItem>,
}

/// Byte-identical, immutable slots that a `Compactor` may inspect for context
/// (or budget accounting) but MUST NEVER rewrite, drop, or fold into `compressed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PinnedSlots {
    pub reserved_tokens: u64,
    pub reserved_bytes: u64,
    /// Opaque SHA-256 digests of pinned slots (e.g., tools, system[0], system[1]).
    pub slot_digests: Vec<(String, String)>,
    /// Item IDs inside `span` that MUST remain verbatim in `kept_tail` or pinned output.
    pub pinned_item_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompactionOutput {
    /// Replacement summary item(s); serialized bytes MUST be <= `budget.max_output_bytes`.
    pub compressed: Vec<SpanItem>,
    /// Contiguous suffix of `span.items` IDs preserved verbatim (no split `pair_group`).
    pub kept_tail: Vec<String>,
    /// Non-empty lineage back-pointers covering dropped/folded `span.items` IDs.
    pub derived_from: Vec<String>,
    /// Count of folded source IDs omitted when `derived_from` hit `max_derived_from`.
    /// When `> 0`, callers writing `ac.rosetta` MUST set `ac_lineage:partial` (INV-AC-18).
    pub sources_elided: u64,
}

/// Generic, trigger-driven, lineage-preserving compaction contract.
/// Swappable packages expose this over `core::rpc` via `contract:compactor@1`.
pub trait Compactor: Send + Sync {
    fn id(&self) -> &str;
    /// Non-empty static set of hooks this algorithm subscribes to.
    fn triggers(&self) -> &[CompactionTrigger];
    /// Pure, fast, deterministic predicate (no I/O, no LLM call).
    /// MUST return `Skip` when `probe.in_compaction == true`.
    fn should_run(&self, probe: &CompactionProbe) -> CompactionDecision;
    /// Produce a budgeted, lineage-preserving projection of `span`.
    fn compact(
        &self,
        span: NodeSpan,
        pinned: PinnedSlots,
        budget: CompactionBudget,
    ) -> RefFut<'_, Result<CompactionOutput, CompactionError>>;
}
```

**Host-enforced `Compactor` postconditions:** Because a swappable `Compactor`
may come from a `Ring2` package (via `[[slots.agent]]` with
`contract:compactor@1`), the host MUST verify every `CompactionOutput` before
accepting it: (1) `probe.in_compaction` suppresses recursive invocation
(`no_recurse`, matching `INV-AC-19`); (2) `pinned` slots remain byte-identical
outside `compressed` (including `system[1]` active `ac.protocol`, matching
`INV-AC-14`) and every `pinned_item_ids` entry is retained; (3) `kept_tail` is
a valid suffix of `span.items` that never splits a `pair_group` (`INV-AC-06`);
(4) `compressed` fits `budget.max_output_bytes` and `budget.max_output_tokens`;
(5) every ID in `derived_from` is distinct and belongs to the folded
(non-`kept_tail`) prefix of `span.items`, `derived_from` is non-empty whenever
any item is folded, and `derived_from.len() as u64 + sources_elided` equals the
folded item count (with `sources_elided > 0`
triggering `UntrustedExternal` + `ac_lineage:partial` on `ac.rosetta` per
`INV-AC-18`); (6) IFC trust labels join monotonically across all folded inputs
(`INV-AC-05`); and (7) if a package `Compactor` errors, times out past
`max_wall_ms`, or returns an invalid output on `high_water`, the host fails
over cleanly to the built-in minimal fallback `Compactor` in
`packages/agent` (which preserves minimal-default boot safety and never
overflows context).

**Remaining pure types in `core/src/agent/` vs. implementation in `packages/agent`:**

-   **`core/src/agent/` (pure wire types):** `agent_runtime = 1` wire types
    lifted from `plugins/agents/src/wire.rs` (`1,131` L at `[HEAD]`),
    `models_wire` pure-data wire types from `plugins/models/src/wire/`
    (`2,652` L at `[HEAD]`: `quota_contract.rs`, `usage.rs`, `catalog.rs`,
    `quota_window.rs`, `mod.rs`) plus `TAG_QUOTA_STATE`, `Model`/`Message`/
    `ToolCall`/`StreamChunk` wire types, and the narrow `InboxQueue` +
    `TurnJournal` traits. Zero `reqwest`, zero `axum`, zero `rusqlite`, zero UI
    assets.
-   **`packages/agent` (equal-peer default `Agent` package, `core/` only):**
    Combines (1) `turn` (default native LLM loop, `Store`-free, plus
    `loop_breaker.rs` moved from `plugins/shell`), (2) `tape` (slimmed
    append-only JSONL journal, `branch_state`/`branch_ops`, `context_deltas`,
    `compact`, `replay` — **zero `store`, zero `rusqlite`**; `trace_db.rs`
    becomes an opt-in `sqlite` `state` sidecar and `lightbulb.rs`,
    `friction.rs`, `skill_telemetry.rs` move to `packages/insights`), (3) the
    single minimal fallback `Compactor` (`TwoTierThresholds` / `compact_slice`
    from `plugins/compaction/src/lib.rs` `[HEAD]`, providing
    `contract:compactor@1`; richer algorithms ship as swappable `packages/*`
    selected in `config.toml`), and (4) **`agent/loop`** (replacing the legacy
    `command_loop` / `cmd loop` name) — the single ordered event-queue runner
    reading `InboxQueue` + `TurnJournal` and dispatching to the active `Agent`.
    `imp/` binds the agent's `inbox:<ns>:<agent_id>` SSE subscription and the
    `Store`-backed `TurnJournal` lease adapter (from
    `plugins/agents/src/command_loop.rs` `[HEAD]`) into `agent/loop`.

### 2.4 `core::protocol`, `trait Protocol { bind, on }`, and Transactional-Outbox Pub/Sub

There is **no** top-level `protocols/` crate and **no** custom JSON protocol
DSL. `core/src/protocol/` (`<= 600` L `[planned]`) contains strictly the pure,
two-method, `Store`-free `trait Protocol` and its wire types (canonical
definition in [`agentic-calculus.md`](./agentic-calculus.md) §4.2):

```rust
// core/src/protocol/mod.rs [planned] — namespace comes from package.toml.
// Zero &StoreView in the signature; zero imports from core::state or core::agent.
pub trait Protocol: Send + Sync {
    fn bind(&self) -> Binding; // { agent_id: AgentId, pinned_instructions: String, tools: Vec<ToolSpec> }
    fn on(&self, event: &Event) -> Vec<Action>;
}
```

-   **Constructor injection, zero trait coupling:** `AgentId` lives in
    `core::types` (alongside `IfcLabel`, `TrustClass`, `RecordClass`, and
    `RejectionDisposition`) and `ToolSpec` lives in `core::tool`, so
    `core::protocol`, `core::state`, and `core::agent` have **zero**
    cross-imports. Durable protocols such as `packages/swarm` receive a `Store`
    client (and any protocol-local config, such as a `swarm`-local role) in
    their constructor (`SwarmProtocol::new(store, cfg)`), never in `bind` or
    `on`. In-memory protocols need no `Store` at all.
-   **`bind()` mints `AgentId`; multi-protocol via namespaces:** `bind()` takes
    no arguments, registers the joining agent in the protocol's roster, and
    returns `Binding { agent_id, pinned_instructions, tools }` (e.g., `worker42`
    under namespace `swarm`, qualified `swarm:worker42`). Agents are usually
    monolingual and MAY bind multiple namespaced protocols (e.g., `[swarm,
    tasks, work-calculus]`) at startup, freezing the combined `tools` and
    `system[1]` prefix for the compaction epoch; conflicts across protocols are
    resolved by the protocols.
-   **Sole default protocol (`packages/swarm`; Solo = Swarm of 1):** Impromptu
    ships `packages/swarm` as its single default protocol (no `packages/solo`,
    `packages/race`, or `packages/factory` shipped out of the box). With 1 agent
    it runs with zero ceremony (direct human ↔ agent thread, zero kanban/review
    tools); adding a second agent scales seamlessly inside the same protocol.
    Zero-code disposable sprints use `imp/`'s tiny `MarkdownProtocol` over a
    plain `PROTOCOL.md` (`on` returns `vec![]`).
-   **Transactional-outbox pub/sub (zero central broker, zero client-side
    scanning):** Every `Store` commit atomically publishes
    `EmitEvent(topic, payload)` (mapped onto `[HEAD]`
    `CommitOp::EmitEvent { kind, actor, target: topic, payload }` in
    `plugins/store/src/backend.rs`). Each `imp` agent process subscribes
    strictly to
    `GET /api/v1/events?topic=inbox:<ns>:<agent_id>&since=last_seq` `[planned]`
    (extending `[HEAD]` `parse_sse_params` in `plugins/store_http/src/sse.rs`,
    which currently accepts `since_seq`, `Last-Event-ID`, `handle`/`handles`,
    and `WatchFilter` and rejects unknown params; `topic` MUST match
    `inbox:<ns>:<agent_id>` and `channel:<id>` by **exact** equality so
    `worker1` never receives `worker10`'s events, and `<ns>.*` by
    delimiter-bounded `<ns>.` prefix). Idle agents receive **0 bytes**; restarts
    replay only missed events on that topic via `since=last_seq`. (Optional
    shared `channel:<id>` broadcast topics are attached by `imp/` from `Store`
    membership/config, keeping `Binding` unchanged; synchronous `bind()`/`on()`
    run off the async executor, e.g. `spawn_blocking`, when a durable protocol
    performs blocking `Store` I/O.)
    -   *Visibility & RBAC:* At `[HEAD]`, `is_event_visible_observed`
        (`plugins/store/src/rpc_server/read_policy.rs`) calls
        `backend_node_visible` on `ev.target` and `is_non_node_handle` excludes
        `inbox:` and `<ns>.*` (silently dropping unbacked `inbox:` events).
        Never add `inbox:` unconditionally to `is_non_node_handle`; instead,
        gate `inbox:<ns>:<agent_id>` in `read_policy.rs` via a backing
        principal-owned inbox/roster `Node` (or declarative `policy:rbac` /
        `is_event_visible_observed` owner rule) so only the owning bound
        principal (or `Admin`/`Owner`) can read/subscribe (others get `0` events
        / `OPAQUE_PERMISSION_DENIED`). Keep `<ns>.*` and `channel:<id>` gated by
        `policy:rbac`/`can_read_event`, keep `inbox:` payloads to minimal wake
        refs/metadata (never `ac.blind_move` bodies), and enforce §3.5 emit
        scoping on `Action::{Send,Emit,Schedule}`.
    -   *Direct moves (~90%, zero extra hop):* a protocol tool commits the node
        and emits `inbox:<ns>:<agent_id>` in the exact same atomic transaction.
    -   *Reactive moves (~10% — UI direct-writes, `k`-of-`N` barriers, timers,
        crashes/budget caps, Merge Train batches):* a lease-held coordinator
        subscribed to `topic=<ns>.*` runs `protocol.on(&event)` and commits the
        follow-up transaction + targeted `inbox:<ns>:<agent_id>` events
        atomically.
-   **Four `1 → 10,000+` scaling invariants (zero change to `trait Protocol`;
    full table in [`agentic-calculus.md`](./agentic-calculus.md) §4.5):**
    (1) **per-scope coordinator leases** (shard `<ns>.*` by
    `scope_id`/`channel_id` at `100–1,000` agents); (2) **capped direct
    broadcast fan-out `<= 32`** (publish wider broadcasts once to a shared
    `channel:<id>` topic); (3) **per-topic sharded cursors**
    `(topic, commit_ts/seq)` on PostgreSQL / distributed SQL backends (avoiding
    a global monotonic `events.seq` hotspot at `1,000–10,000+` agents); and
    (4) **batched shared-pointer advances** (e.g., Merge Train `<= 16`) plus
    **stateless `store_http` SSE fan-out replicas** over HTTP/2.

### 2.5 `core::tool` & Equal-Peer Tool Packages (`fs`, `shell`, `net`, `rag`, …)

There is **no** top-level `tools/` directory and **no** `packages/core-tools/`
wrapper. `core/src/tool/` holds only the pure, zero-I/O tool ABI; every tool
implementation is an equal-peer package depending **only** on `core/`:

-   **`core/src/tool/` (pure ABI `[planned]`):** Non-LLM tool traits and wire
    types extracted from `plugins/turn` `[HEAD]`: `DoorClass`
    (`plugins/turn/src/turn/model.rs`), `ToolSpec`, `ToolAuthorizer`,
    `FuncToolExt`, `ContextToolExt` (`plugins/turn/src/tools.rs`),
    `TrustedConfig`, `OutputTurnExt` (`plugins/turn/src/turn/context.rs`), and
    `plugin::tool_decl_from_func` (reusing `PluginBuilder` in
    `core/src/plugin/builder.rs`, `ToolCallResult` in
    `core/src/plugin/lifecycle.rs`, and `schema_for` / `contract_method_spec` in
    `core/src/rpc/schema.rs` `[HEAD]`), plus pure zero-I/O `PathGuard` /
    `SpillSink` traits and `RemoteSpec` / `WatchdogConfig` wire types replacing
    the cross-plugin `plugins/shell` (`path_guard.rs` `428` L, `spill.rs`
    `194` L, `remote_spec.rs` `540` L) and `plugins/net` (`watchdog.rs` `538` L)
    edges (actual filesystem/timer I/O lives in `imp/src/runtime/` and is
    injected at construction, or stays local to the owning package — zero
    `utils/` crate and zero I/O in `core/`).
-   **`packages/fs` (`impromptu_fs`):** Path-jailed file tools + `SafeFs` +
    `notify` watcher (issues `watched_paths` table calls over `core::rpc`; zero
    dep on `state/store` or `packages/shell`).
-   **`packages/shell` (`impromptu_shell`):** `run_shell_command` + `SafeShell`
    only. `loop_breaker.rs` (`1,378` L, hooks `turn.*`/`step.*`) moves to
    `packages/agent`; `net_access.rs` (`1,546` L) moves its grant check behind
    `ToolAuthorizer` instead of reading `tool_grants` directly from `Store`
    (dropping `shell -> store`).
-   **`packages/net` (`impromptu_net`):** Inbound HTTP/Unix `/events` transport
    + `SafeNet` SSRF policy + `tailscale.rs`.
-   **Other equal-peer tool packages:** `packages/rag` (optional read-only
    semantic retrieval, §2.2), `packages/computer`, `packages/github`,
    `packages/speech2text`, `packages/auto-update`, `packages/arch-inspect`,
    and the isolated `[[slots.tool]]` `Store` client inside `state/store`.

### 2.6 `clients/web/`: Bare Host Shell Only, 100% Outside `core/` (`workbench` Is Uninstallable)

There is **no** `core/src/ui/` module: `ui/` stays 100% its own top-level
directory outside `core/` (owning components, themes, CSS tokens, shell,
Direct-Store TS SDK, `<imp-frame>` / `ViewSpec` renderer, `StaticUiHost`, and
`clients/web/manifest`), while only the tiny `[slots.ui]` manifest structs (`UiSlot`,
`UiBlockSpec`, `UiPageSpec`, `TrustRing`, and the `UiManifestValidator` trait)
live in `core::pkg`. **`workbench` is an uninstallable equal-peer package in
`packages/workbench`, NOT part of `ui/`.**

-   **`clients/web/manifest` (`impromptu_ui_manifest` `[planned]`):** Headless,
    zero-network, zero-DB, zero-asset crate carved from
    `plugins/services/src/blocks.rs` (`1,588` L), `shortcuts` (`3,389` L), and
    `plugins/services/src/contracts/arch_pages.rs` (`2,486` L) (`7,463` L
    total), plus the `imp.view@1` validator and its referenced `ViewSpec` model
    types (`plugins/views/src/validate.rs` `2,153` L +
    `plugins/views/src/validate/{containers,doc,spec}.rs` `3,178` L = `5,331` L
    with zero direct `turn`/`store` imports, plus the `ViewSpec` subset of
    `plugins/views/src/model.rs`, `2,306` L whole — `12,794` L before
    `model.rs`, up to `15,100` L total, fitting `manifest <= 16,000` L).
    Switches the `impromptu_turn::DoorClass` imports in
    `plugins/services/src/blocks.rs`, `plugins/services/src/shortcuts.rs`, and
    `plugins/views/src/model.rs` directly to `core::tool::DoorClass` (and
    `model.rs`'s `impromptu_turn::JsonSchema` to `schemars::JsonSchema`), so
    `clients/web/manifest` depends on **`core/` only**. Because it is headless (not
    `impromptu_ui`), `imp/` wires it into `imp/src/pkg/`'s
    `UiManifestValidator` hook to validate `[[ui.blocks]]`, `[[ui.pages]]`,
    `[[ui.shortcuts]]`, and `*.view.json` without pulling `axum`, `reqwest`,
    `image`, or `nix`, preserving `tools/verify/doctor.sh` rule `11a`
    (`boundary-imp-no-ui`). To keep `packages/views` strictly `core/`-only
    (never importing `clients/web/manifest` and keeping `ViewSpec` out of `core/`),
    `imp/` also injects `core::pkg::UiManifestValidator` (exposing
    `validate_view_spec(&serde_json::Value)`) into `packages/views` at
    construction; `packages/views` operates on `serde_json::Value` and its own
    authoring/registry types.
-   **`ui/host` (`impromptu_ui`):** `StaticUiHost` (`clients/web/src/static_host.rs`
    `[HEAD]`), auth/device-auth/pairing, minimal shell router (rendering an
    empty authenticated "No packages installed — run `imp install workbench`"
    state when `mvp_plugins.json` has `enabled: []`), `/api/frame` and
    `/api/frame/{cap}` (`clients/web/src/frame.rs` `[HEAD]`), `/api/mvp/plugins`,
    `/plugin-assets/<name>/<sha16>/*`, shared Direct-Store TS SDK in
    `@imp/core` (`SyncTransport`, `StoreTransport`, `FrameTransport`, and the
    unified `dispatchCommand` helper), sandboxed `<imp-frame>`
    (`clients/web/components/frame.ts` `[HEAD]`), client-side `imp.view@1` renderer,
    host-owned `<imp-confirm-gate>` (`clients/web/components/confirm_gate.ts` `[HEAD]`),
    and `@imp/theme` CSS tokens.
-   **`clients/web/embedded_assets` (`impromptu_ui_assets` `[HEAD]`):** Zero-dependency
    leaf embedding built core `ui/dist/` assets (`40` L).
-   **Decoupling `workbench` from `ui/`:** In
    `plugins/services/src/contracts/arch_pages.rs` `[HEAD]`,
    `WORKBENCH_PLUGIN`, `SETTINGS_PAGE_ID`, `WORKBENCH_SIBLING_PREFIXES`, and
    `WORKBENCH_SIBLING_VIEW_IDS` currently hardcode `workbench` and four
    sibling package names. In `W4`/`W5`, the bare host shell owns the minimal
    fallback route (`empty` + host auth/pairing/package-status chrome), and
    `packages/workbench` declares `provides = ["contract:ui_shell@1"]` with no
    hardcoded sibling prefixes in `clients/web/manifest`.

### 2.7 `skills/`, `core::pkg`, and `imp/`

-   **`skills/` (plural, `0` Rust crates, 100% outside `core/`):** There is
    **no** `core/src/skill/` module. Top-level `skills/` holds literal universal
    `SKILL.md` files and `references/` only. Actual `SKILL.md` scanning,
    `SkillGuards`, loading, and matching live outside `core/` in
    `packages/skills` (`plugins/skills` `[HEAD]`, `11,093` L, depending on
    **`core/` only** via injected `core::tool::PathGuard` and
    `core::state::StoreClient`).
-   **`core/src/pkg/` (pure types) & `imp/src/pkg/` (package runtime
    `[planned]`):** `core/src/pkg/` holds pure `PackageManifest`, `SlotKind`,
    `PackageSlots`, `SealedBundleV2`, `PackageProvides`, `PackageRequires`,
    `PkgErrorCode`, the tiny `[slots.ui]` manifest structs (`UiSlot`,
    `UiBlockSpec`, `UiPageSpec`, `TrustRing`, `UiManifestValidator`), the tiny
    `~50`-line `SkillMeta` struct (`name`, `description`, `path`, optional
    `tags` / `argument_hint`, zero I/O), the `PolicyAndStoreSeeder` trait, and
    existing pure `plugin.toml` manifest/protocol/RPC-schema wire types. `imp/src/pkg/`
    implements the headless package runtime reusing existing workspace
    dependencies only (`serde`, `serde_json`, `schemars`, `toml`, `toml_edit`,
    `sha2`, `hex`, `flate2` — **zero** new external crates, respecting
    `doctor.sh` `11p`, and reusing the pure-Rust POSIX ustar + gzip codec from
    `imp/src/cli/plugin_archive.rs` `[HEAD]`): (1) `package.toml` and
    `imp-bundle.toml` (`schema_version` 1/2) parsing and strict validation, (2)
    `[provides]`/`[requires]` graph resolution, (3) atomic single-directory
    install/uninstall and `packages.lock.toml`, (4) per-slot `PluginSpec`
    mounting and `config.toml` toggling, (5) hot-reload orchestration, (6)
    deterministic bounded JSON Schema -> `.d.ts` codegen, and (7) two
    **fail-closed** trait hooks: `UiManifestValidator` (backed by `clients/web/manifest`
    for `[[ui.blocks]]`/`[[ui.pages]]`/`*.view.json` and provenance-stamped
    `mvp_plugins.json`, `FB-1`) and `PolicyAndStoreSeeder` (backed by
    `state/store`'s `apply_bundle_overlay_strict` + CAS seeding of
    `policy:*`, `ac.protocol` snapshots, and `view_class`, `FB-3`). If a
    package populates a slot requiring a hook and no hook is supplied,
    `imp/src/pkg/` MUST fail closed rather than skip validation.
-   **`imp/` (`impromptu`):** **Every `imp` process *is* an agent** plus the
    thin CLI and single composition root (`EngineCommand` in
    `imp/src/cli/mod.rs` `[HEAD]`). Exposes `imp state` (compatibility alias
    `imp store`), `imp ui`, `imp agent`, and `imp pkg` (with permanent
    `imp pkg install`/`uninstall` **and** permanent top-level `imp install`/
    `imp uninstall` aliases), plus lightweight utilities (`imp init`,
    `imp status`, `imp inspect`) and existing non-domain commands (`run`,
    `emit`, `serve`, `repl`, `setup`, `pair`, `secret`, `doctor`, `upgrade`).
    `imp/src/runtime/` receives the `8,102` L of I/O/supervisor/transport
    modules extracted from `core/src/` plus `MarkdownProtocol` and the protocol
    binder/inbox subscriber. The hardcoded `EngineCommand::Flywheel` variant
    moves behind an optional `pkg-flywheel` feature (or generic package CLI
    dispatch) so zero-package `imp` compiles with zero `packages/*`
    dependencies.

### 2.8 Explicit Crate & LOC Ceilings (5-Dir Budget Table)

Every non-package top-level directory has a hard crate-count ceiling, a hard
non-test Rust LOC ceiling (ratcheted in `tools/verify/arch_ratchet.toml`), and a
banned-dependency list. This intentionally replaces the legacy mixed `16,850` L
`core/src/` ceiling (`16,847` L at `[HEAD]`) with a **pure-traits-only**
`27,000` L post-`W5` ceiling (exact sum of the five module caps plus the shared
primitives cap below; transitional `<= 35,102` L = `27,000 + 8,102` during
`W2`–`W3` while the `8,102` L of legacy I/O
modules migrate from `core/src/` into `imp/src/runtime/`):

<!-- mdformat off(reason: standard GFM table rendering) -->

| Top-Level Dir | Max Crates | Target Non-Test Rust LOC Cap (Post-`W5`) | Banned External / Internal Deps | Notes & Exact Sub-Module Breakdown |
|---|---:|---:|---|---|
| `core/` | 1 | `27,000` *(pure traits/types only; `0` I/O)* | `rusqlite`, `axum`, `reqwest`, `tokio-postgres`, `tokio-tungstenite`, `image`, `nix`, `process-wrap`, `dirs`, `shellexpand`, `async-trait`, `toml_edit`, `std::{fs,net,process}`, `tokio::{fs,net,process}` (non-I/O `tokio::sync` allowed), any other workspace crate | Exact sum of sub-caps: `state <= 7,500` (pure trait/wire subset only; `GraphSchemaRegistry` & runtime helpers stay in `state/store`), `agent <= 5,500` (absorbs `plugins/agents/src/wire.rs` `1,131` L + `models/src/wire/` `2,652` L), `protocol <= 600`, `tool <= 2,500` (incl. `ChildSpawner`), `pkg <= 7,900` (incl. `UiBlockSpec`/`UiPageSpec`/`TrustRing`, `~50` L `SkillMeta`, pure config structs, `ConfigProvider`/`ExecPlugins`; excl. `manifest_parse.rs` disk I/O), shared (`lib,types,contracts,redact,kernel,emit`) `<= 3,000` (`2,618` L at `[HEAD]`). |
| `imp/` | 1 (+ `imp/tests/common`) | `55,000` (`src/pkg <= 10,000`, `src/runtime <= 10,000`) | Unconditional `packages/*` deps (all `packages/*` MUST be `optional = true`); `impromptu_ui` `optional = true`; `0` new external crates | `33,326` L at `[HEAD]` + `~8,102` L I/O/supervisor moved from `core/` + `imp/src/pkg/` + `services` host-setup wiring, minus `PolicyDocBundle` overlay logic (to `state/store`) and `Flywheel`. |
| `clients/web/` | 3 (`manifest`, `host`, `embedded_assets`) | `45,000` (`manifest <= 16,000`, `embedded_assets <= 100`) | `imp/`, `packages/*`, `rusqlite`; `manifest` bans `axum`/`reqwest`/`image`/`nix` | Strictly `core/` only + `imp state` HTTP/SSE at runtime. `manifest` holds up to `15,100` L; `clients/web/` down from `152,347` L post-`W5`. |
| `skills/` | `0` | `0` *(Markdown only)* | Any `Cargo.toml` or `.rs` file | Literal universal `SKILL.md` files + `references/`. Loader lives in `packages/skills` (`11,093` L at `[HEAD]`). |
| `packages/*` | 1+ per equal-peer package | Per-package ratchet (no new monoliths) | Any sibling `packages/B`, `imp/`, `clients/web/*` (Rust), `tools/eval/`, `clients/mobile/rust`, `clients/mobile/push-relay`; `packages/agent` bans `rusqlite`/`axum`/`reqwest` | Strictly `core/` only (depth-1 star). No `packages/default/`, `packages/solo/`, or `packages/core-tools/`. |

<!-- mdformat on -->

### 2.9 Three Mechanical `doctor.sh` Guardrails

The five-directory depth-1 star stays clean only when enforced by deterministic,
fail-closed CI checks in `tools/verify/doctor.sh --strict` (and `check_g1_dag` in
`arch_gates.rs`):

1.  **Guardrail 1 — Strict Depth-1 Star DAG (`boundary-core-pkg-dag`):**
    -   Every `packages/*` Rust crate MAY depend **only** on `impromptu_core`
        (never `imp/`, `ui/*`, `tools/eval/`, `clients/mobile/rust`, `clients/mobile/push-relay`, or
        any sibling `packages/B`). Fixes the `[HEAD]` `check_g1_dag` bug in
        `plugins/services/src/contracts/arch_gates.rs` where
        `!plugin_pkgs.contains(dep)` accidentally permits depending on
        `impromptu_eval` (replace with `dep == "impromptu_core"`).
    -   `core/` and `clients/web/` MUST NEVER import any `packages/*` crate (only `imp/`
        MAY list `packages/*` as `optional = true` Cargo features).
    -   **Zero sibling code imports:** `packages/A` MUST NEVER import
        `packages/B` via Cargo `[dependencies]`/`[build-dependencies]`,
        downstream build-graph targets, or TypeScript/JS `import`/`export`
        (and `0` cross-package `/api/<other>/*` literals). Cross-package
        dependencies MUST use declarative `[requires]` (§3.4) over `Store` and
        `core::rpc`.
    -   **No junk drawers or wrapper packages:** Reject creation of top-level
        `utils/`, `util/`, `common/`, `helpers/`, `shared/`, `contracts/`, and
        reject `packages/default/`, `packages/solo/`, `packages/core-tools/`,
        and any `.rs`/`Cargo.toml` inside `skills/`.
    -   **Pure `core/` & intra-`core` isolation:** Reject any import edge among
        `core::protocol`, `core::state`, and `core::agent`, and (post-`W4` I/O
        extraction) reject any `{std,tokio}::{fs,net,process}` or banned heavy/I/O crate
        in `core/`.
2.  **Guardrail 2 — Explicit Crate, LOC & Anti-Monolith Ceilings
    (`core-dir-budgets`):**
    -   Enforce every row of §2.8 (crate count, non-test Rust LOC, `core/`
        per-module sub-caps summing to `27,000` L, and banned dependencies).
    -   Enforce downward-only ratchets in `tools/verify/arch_ratchet.toml`:
        `imp.module@1` blocks (`<= 27` ceiling), `reads: ['*']` (`8 -> 0`),
        `@imp/core/host/client` imports in package UIs (`9 -> 0`),
        `include_str!`/`include_bytes!` of `ui/` in non-asset Rust crates
        (`143 -> 0`), cross-package `/api/<other>/*` literals (`-> 0`), and
        expanded G10 `ui_domain_api_loc` covering both `clients/web/src/api_*.rs`
        (`24,960` L) and the 20 previously uncounted domain/RPC/cache files
        (`34,497` L; `59,457` L total -> `0`).
    -   Enforce `0` `cmd` in any `[slots.ui]` manifest and `0`
        `store.commit.before` / `turn.*` / `step.*` / `model.*` callbacks in
        any `[slots.protocol]` or `[[slots.tool]]` manifest.
3.  **Guardrail 3 — Zero-Package & Minimal-Default CI Boot Tests
    (`zero-package-boot`):**
    -   *Strict zero-package boot:* Compile `imp` with `--no-default-features
        --features "ui"` (**zero** `packages/*` crates in `cargo metadata`
        resolved graph, including `workbench`, `store`, `agent`, and `swarm`
        absent). Boot `imp ui` (`StaticUiHost`) against an empty
        `XDG_CONFIG_HOME` and assert: (a) `GET /api/mvp/plugins` returns HTTP
        `200` with `enabled: []`, `blocks: []`, `pages: []`, and `0`
        `workbench` references; (b) the shell authenticates and renders the
        empty host shell with `0` console errors, `0` uncaught exceptions, and
        `0` failed asset requests (`404`/`500`); (c) `imp pkg list`,
        `imp status`, and `imp inspect` succeed, while `imp state` and
        `imp agent` exit cleanly with a structured missing-provider diagnostic
        (`contract:store@1` / `contract:agent_runtime@1`).
    -   *Minimal-default boot (no `workbench`):* Compile `imp` with
        `--no-default-features --features "ui,pkg-store,pkg-agent,pkg-swarm"`
        (`workbench`, `tasks`, `flywheel`, `diff`, `computer`, `claude`,
        `codex`, `rag` all absent). Boot `imp state --http` (temp SQLite DB),
        `imp ui`, and `imp agent` (Swarm of 1 = Solo, calling `bind()` and
        subscribing to `inbox:swarm:<agent_id>`), verify health check, and run
        `imp install ./fixtures/race-1.0.0.tar.gz` followed by
        `imp uninstall race` (and verify `imp pkg install` /
        `imp pkg uninstall` parity) transitioning cleanly from `0 -> 1 -> 0`
        external packages without restarting `imp state`.

--------------------------------------------------------------------------------

## 3. Package Format & Parsing Specification

### 3.1 On-Disk Layout: One Self-Contained Folder + Optional Bare Drop-Ins

Every installed package lives in **exactly one self-contained directory** under
the operator's config root (`$XDG_CONFIG_HOME/impromptu/packages/<name>/`,
defaulting to `~/.config/impromptu/packages/<name>/`). Unlike v1
`collect_bundle_asset_moves` (`imp/src/cli/plugin_share/install.rs` `[HEAD]`),
which scattered files across six sibling directories under
`plugins_data_dir()` (`$XDG_DATA_HOME/impromptu/plugins`), packages **never**
copy files into sibling `skills/`, `layouts/`, `themes/`, `widgets/`,
`shared_sessions/`, or `shared_configs/` folders.

<!-- mdformat off(reason: standard GFM table rendering) -->

| Path (under `$XDG_CONFIG_HOME/impromptu/`, default `~/.config/impromptu/`) | Purpose | Derived `TrustRing` | Managed By |
|---|---|---|---|
| `packages/<name>/` | Self-contained installed package (all 1–6 slots, `package.toml`, `imp-bundle.toml` if installed from archive). Single atomic delete on uninstall. | `Ring2` (external archive/Git/registry) or `Ring3a` (local operator-authored `--local` / linked dir) | `imp install` / `imp uninstall` |
| `packages/.staging/<name>-<nonce>/` | Ephemeral same-filesystem staging dir for atomic `rename(2)` install/upgrade and rollback. | Never mounted | `imp/src/pkg/` (cleaned on exit/startup) |
| `packages.lock.toml` | Deterministic lockfile recording installed package versions, provenance, `TrustRing`, `package_sha256`, per-file digests, and resolved `[requires]` bindings. | Host metadata (never package-writable) | `imp/src/pkg/` (atomic write) |
| `packages/.generated/mvp_plugins.json` | Derived, provenance-stamped Stage-A UI index regenerated atomically from mounted packages (plus compiled-in `Ring1a`/`Ring1b`). | Host-generated cache | `imp/src/pkg/` (rebuildable at any time) |
| `packages/.generated/deprecated_schemas.json` | Host-owned record of read-only/deprecated `<ns>.*` schema stubs retained after uninstalling an overlay-bearing package with live `Store` nodes (unioned with `Store`-retained deprecated stubs on every `policy:*` recomposition, §4.5.4). | Host metadata (never package-writable) | `imp/src/pkg/` (atomic write) |
| `protocols/*.md` | **Optional bare drop-in sugar** for one-off local `PROTOCOL.md` files wrapped by `MarkdownProtocol` (no `package.toml`, no `policy:*` overlay, no `cmd`). | `Ring3a` | Operator |
| `tools/*.toml` | **Optional bare drop-in sugar** for one-off local declarative tool definitions (existing `load_dropin_tools` seam in `plugins/shell/src/lib.rs` `[HEAD]`). | `Ring3a` | Operator |
| `skills/<skill>/SKILL.md` | **Optional bare drop-in sugar** for one-off personal `SKILL.md` playbooks. | `Ring3a` | Operator |
| `<repo>/.impromptu/packages/<name>/` | Optional repo-local workspace package (declarative-only, unconditionally tainted, read-only, `0` `cmd` executed unless explicitly promoted/installed by operator). | `Ring3b` | Repository (untrusted) |

<!-- mdformat on -->

*Compiled-in first-party packages* (`packages/*` linked via optional Cargo
features in `imp` with `!cmd_overridden`) receive `TrustRing::Ring1a` (OSS) or
`TrustRing::Ring1b` (downstream distribution), matching `TrustRing` in
`plugins/services/src/blocks.rs` `[HEAD]`. If an operator overrides a
compiled-in package's `cmd` or installs a package into
`~/.config/impromptu/packages/<name>/`, its ring is **never** `Ring1a`/`Ring1b`.
A `Ring2`/`Ring3a`/`Ring3b` package MUST NOT silently shadow a compiled-in
`Ring1a`/`Ring1b` package `name` or `namespace` (closing the shadowing gap
noted in [`concentric-trust-rings.md`](./concentric-trust-rings.md) §1);
replacing a built-in requires disabling the built-in explicitly or passing
`--replace-builtin` (which downgrades the active entry's ring to `Ring2` /
`Ring3a` and prints a loud warning).

**Inside a single package directory** (example: `race/`):

-   `package.toml` — authored manifest (required; no per-file SHA-256 list).
-   `imp-bundle.toml` — sealed archive envelope (present in packed `.tar.gz`
    and retained after archive install; lists SHA-256 of every file including
    `package.toml`).
-   `README.md`, `LICENSE` — optional documentation (never executed).
-   `ui/` — optional asset-only UI slot: `ui/plugin.toml`, `ui/types.gen.d.ts`,
    `ui/race.view.json`, `ui/board.ts`, `ui/board.css`, `ui/dist/board.js`.
-   `protocol/` — optional protocol slot: `protocol/PROTOCOL.md`, optional
    `protocol/policy.overlay.json`, optional
    `protocol/coordinator/plugin.toml` + `protocol/coordinator/bin/race-coord`
    (implementing `trait Protocol { bind, on }`).
-   `tool/<id>/` — optional tool slot(s): `tool/bench/plugin.toml` +
    `tool/bench/bin/race-bench`.
-   `skill/<id>/` — optional skill slot(s): `skill/race/SKILL.md` (+
    optional `references/`).
-   `state/<id>/` — optional state slot(s): `state/<id>/plugin.toml` (+
    optional `schemas/*.schema.json`, `bin/...`).
-   `agent/<id>/` — optional agent slot(s): `agent/<id>/plugin.toml` (+
    optional `bin/...`).
-   `tests/`, `<pkg>/verifiers/verify.sh` — optional authoring tests (excluded from
    runtime mounting; `imp pkg pack` omits them unless `--include-tests` is
    passed).

**Path-resolution rule (critical for `[HEAD]` validators):** All `ui/`
manifest asset paths (`entry`, `spec_ref`, `frame_entry`, `detail_frame_entry`,
`styles`) are validated and resolved **relative to the package root**
(`packages/<name>/`), NOT relative to `packages/<name>/ui/`. This satisfies
`validate_frame_entry_path` (`plugins/services/src/contracts/arch_pages.rs`
`[HEAD]`), which strictly requires the `ui/dist/` prefix and a `.js` or `.mjs`
extension (e.g., `ui/dist/board.js`), and `is_valid_block_rel_path`
(`plugins/services/src/blocks.rs` `[HEAD]`), with zero duplicated `<pkg>/ui/ui/`
prefixing. Executable slot sub-manifests (`protocol/coordinator/plugin.toml`,
`tool/<id>/plugin.toml`, `state/<id>/plugin.toml`, `agent/<id>/plugin.toml`)
resolve their `cmd` and `cwd` relative to their own sub-manifest directory
(matching `PluginSpec::root_dir` in `core/src/plugin/manifest.rs` `[HEAD]`),
confined strictly inside `packages/<name>/`.

**Bare drop-in normalization:** At load time, `imp/src/pkg/` wraps each bare
drop-in file into a synthetic, read-only, single-slot in-memory `PackageManifest`
under the reserved `local` provenance (`RESERVED_LOCAL_PLUGIN_NAME = "local"`
in `core/src/plugin/validate.rs` `[HEAD]`, e.g., `local.protocol.<stem>`,
`local.tool.<stem>`, `local.skill.<stem>`), so drop-ins pass the exact same
validators (`<= 16,384` B `PROTOCOL.md` cap, `DoorClass`, `SkillGuards`) as
packaged slots. Drop-ins
never write to `packages.lock.toml` and cannot carry `policy:*` overlays.

### 3.2 `package.toml` and `imp-bundle.toml` Schema

`imp/src/pkg/` parses `package.toml` with `#[serde(deny_unknown_fields)]` and
**zero** silent `.unwrap_or_default()` on invalid values: unknown keys, wrong
types, duplicate slot IDs, or missing required fields fail closed at parse time.

#### 3.2.1 Canonical Rust Types (`core/src/pkg/manifest.rs` `[planned]`)

```rust
// core/src/pkg/manifest.rs [planned] — pure wire types extending BundleManifest /
// BundleKind from imp/src/cli/plugin_share.rs [HEAD] (zero I/O).

pub const PACKAGE_MANIFEST_FILE: &str = "package.toml";
pub const BUNDLE_MANIFEST_FILE: &str = "imp-bundle.toml"; // [HEAD]
pub const BUNDLE_SCHEMA_VERSION: u32 = 1;                // [HEAD] (v1 legacy)
pub const PACKAGE_SCHEMA_VERSION: u32 = 2;
pub const MAX_PACKAGE_MANIFEST_BYTES: usize = 64 * 1024;
pub const MAX_SLOTS_PER_KIND: usize = 16;
pub const MAX_REQUIRES_PER_PACKAGE: usize = 32;
pub const MAX_PROVIDES_PER_PACKAGE: usize = 32;

/// Additive extension of `BundleKind` (`imp/src/cli/plugin_share.rs` [HEAD]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BundleKind {
    // v1 variants [HEAD] (accepted only when schema_version == 1):
    Plugin, Skill, Layout, Theme, Widget, Session, Config, Mixed,
    // Package variant [planned] (required when schema_version == 2):
    Package,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SlotKind {
    Ui,
    Protocol,
    Tool,
    Skill,
    State,
    Agent,
}

/// Authored `package.toml` (schema_version = 2). Contains NO per-file SHA-256 list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackageManifest {
    /// MUST equal 2.
    pub schema_version: u32,
    /// Package identifier; matches `^[a-z][a-z0-9_-]{0,63}$`, passes
    /// `validate_plugin_name` [HEAD], and is not in `RESERVED_PACKAGE_NAMES`.
    pub name: String,
    /// Strict `MAJOR.MINOR.PATCH[-prerelease]` (ASCII, <= 64 B, parsed in-crate).
    pub version: String,
    /// MUST equal `BundleKind::Package` (`"package"`).
    pub kind: BundleKind,
    /// Owned namespace slug; matches `^[a-z][a-z0-9_]{0,31}$` (no hyphens so it
    /// equals `plugin_block_prefix(namespace)` [HEAD] verbatim) and is not reserved.
    /// Scopes node kinds (`<ns>.*`), tags (`<ns>:*`), IDs (`<ns>:*`), tables
    /// (`<ns>_*`), edges (`<ns>.*`), commands (`<ns>.*`), and block kinds (`<ns>.*`).
    /// MUST also be `_`-prefix-free against all reserved/installed/deprecated
    /// namespaces (neither `a` starts with `b_` nor `b` starts with `a_`).
    pub namespace: String,
    #[serde(default)]
    pub description: String, // <= 512 B, no control chars
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>, // SPDX expression, <= 64 B
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>, // validated by `is_strict_https_url` [HEAD]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_imp_version: Option<String>, // `MAJOR.MINOR.PATCH`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_enabled: Option<bool>, // defaults to true; MUST be false if providing agent_runtime/model_provider
    #[serde(default)]
    pub provides: PackageProvides,
    #[serde(default)]
    pub requires: PackageRequires,
    /// At least one of the 6 slots MUST be populated.
    pub slots: PackageSlots,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackageSlots {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui: Option<UiSlot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<ProtocolSlot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool: Vec<ToolSlot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill: Vec<SkillSlot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub state: Vec<StateSlot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent: Vec<AgentSlot>,
}

/// Sealed `imp-bundle.toml` (`schema_version = 2`) emitted by `imp pkg pack`.
/// Reuses `BundleFileEntry` (`imp/src/cli/plugin_share.rs` [HEAD]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SealedBundleV2 {
    pub schema_version: u32, // MUST equal 2
    pub kind: BundleKind,    // MUST equal `BundleKind::Package`
    pub name: String,        // MUST match `package.toml`
    pub version: String,     // MUST match `package.toml`
    pub namespace: String,   // MUST match `package.toml`
    /// UTC epoch ms; set to `0` (or `SOURCE_DATE_EPOCH * 1000`) for reproducible packs.
    pub created_at_ms: i64,
    /// Lowercase 64-hex SHA-256 over the canonical sorted `files` digest lines (§5.4).
    pub package_sha256: String,
    /// Target triple (e.g., "x86_64-unknown-linux-gnu") or "any" for pure data/JS/script packages.
    pub target: String,
    /// Sorted lexicographically by `path`; MUST include `package.toml`,
    /// MUST NOT include `imp-bundle.toml`, and MUST be a 1:1 bijection with archive files.
    pub files: Vec<BundleFileEntry>,
}
```

**Reserved names and namespaces:** `RESERVED_PACKAGE_NAMES` forbids `local`
(`RESERVED_LOCAL_PLUGIN_NAME` `[HEAD]`), `core`, `imp`, `impromptu`, `state`,
`protocol`, `protocols`, `tool`, `tools`, `ui`, `skill`, `pkg`, `packages`,
`policy`, `ac`, `system`, `host`, `default`, `solo`, `core-tools`, `empty`,
`providers`, `inbox`, `channel`, and any prototype-pollution segment
(`core::pkg` enforces the exact same 13-key `Object.prototype` check as
`is_proto_segment` in `plugins/services/src/blocks.rs` `[HEAD]` — `__proto__`,
`prototype`, `constructor`, `toString`, `valueOf`, `hasOwnProperty`,
`isPrototypeOf`, `propertyIsEnumerable`, `toLocaleString`, `__defineGetter__`,
`__defineSetter__`, `__lookupGetter__`, `__lookupSetter__`). The first-party
names/namespaces `store`, `agent`, and `skills` (plus `namespace = "wc"` for
`packages/work-calculus`) are reserved strictly to compiled-in
`TrustRing::Ring1a` provenance as `packages/{store,agent,skills,work-calculus}`
(never granted on a self-asserted `name`; note `packages/agents-runtime` uses
`agents_runtime` and `packages/postgres-store` uses `postgres_store`, neither
overlapping `agent_` or `store_`, and replacing a built-in still requires
explicit `--replace-builtin`). `namespace` additionally forbids `cmd`, `lease`,
`node`, `edge`, `blob`, `human`, `role`, `status`, and any prefix matching
`is_reserved_core_table` (`core/src/plugin/validate.rs` `[HEAD]`).

**Underscore-prefix-free `namespace` rule (prevents `<ns>_*` overlap):**
Because `namespace` permits `_` while tables, tools, and overlays are scoped by
`<ns>_*`, two distinct namespaces `foo` and `foo_bar` would otherwise both
match `foo_bar_items`. `imp/src/pkg/` MUST reject (`E_PKG_RESERVED_NAME`) any candidate
`namespace` `a` where `a == b`, `a.starts_with(&format!("{b}_"))`, or
`b.starts_with(&format!("{a}_"))` for any `b` in `RESERVED_PACKAGE_NAMES`, the
reserved namespace list above, any compiled-in or installed package, or any
retained-deprecated namespace in `packages/.generated/deprecated_schemas.json`
(except when re-installing/upgrading `a` itself).

**Why `namespace` forbids hyphens while `name` allows them:** A package may be
named `work-calculus`, while its `namespace` is `work_calculus` (or `wc`).
Because `plugin_block_prefix` (`plugins/services/src/blocks.rs` `[HEAD]`)
normalizes `-` to `_` and lowercases, requiring `namespace` to match
`^[a-z][a-z0-9_]{0,31}$` guarantees `plugin_block_prefix(&pkg.namespace) ==
pkg.namespace` and matches `is_valid_block_kind`'s 32-character prefix cap.

### 3.3 Exact Schema for All Six Isolated Slots

<!-- mdformat off(reason: standard GFM table rendering) -->

| TOML Table | Cardinality | Fields (`*` = required, all `deny_unknown_fields`) | Confined Prefix |
|---|---|---|---|
| **`[slots.ui]`** | `0..=1` | `manifest*` (`"ui/plugin.toml"`), `protocol_refs` (`Vec<String>`, e.g. `["race@1"]`), `types_out` (`Option<String>`, default `"ui/types.gen.d.ts"`), `default_enabled` (`bool`, default `true`), `requires_tier1_fallback` (`bool`, default `true` for packages declaring `protocol_refs`). | `ui/` |
| **`[slots.protocol]`** | `0..=1` | `instructions` (`Option<String>`, path to `PROTOCOL.md`, `<= 16,384` B snapshot cap), `policy_overlay` (`Option<String>`, optional `Owner`-only JSON file), `coordinator` (`Option<String>`, path to `plugin.toml` implementing `trait Protocol { bind, on }`), `owns_commands` (`Vec<String>`, each matching `<ns>.<op>` or `<ns>.*`), `protocol_version` (`Option<u16>`, `1..=9999`, defaults to package major; required for `0.x` packages), `default_enabled` (`bool`, default `true`). At least one of `instructions`, `policy_overlay`, `coordinator` MUST be set. | `protocol/` |
| **`[[slots.tool]]`** | `0..=16` | `id*` (`^[a-z][a-z0-9_-]{0,31}$`), `manifest*` (path to `plugin.toml`), `default_enabled` (`bool`, default `true`). | `tool/<id>/` |
| **`[[slots.skill]]`** | `0..=16` | `id*` (`^[a-z][a-z0-9_-]{0,31}$`), `path*` (path to `SKILL.md`), `default_enabled` (`bool`, default `true`). | `skill/<id>/` |
| **`[[slots.state]]`** | `0..=16` | `id*` (`^[a-z][a-z0-9_-]{0,31}$`), `manifest` (`Option<String>`, path to `plugin.toml`), `schemas` (`Vec<String>`, `*.schema.json` in bounded §4.2 JSON Schema subset), `default_enabled` (`bool`, default `true`). At least one of `manifest` or `schemas` MUST be non-empty. | `state/<id>/` |
| **`[[slots.agent]]`** | `0..=16` | `id*` (`^[a-z][a-z0-9_-]{0,31}$`), `role*` (`"runtime" \| "model_provider" \| "model_router" \| "compactor" \| "bridge" \| "spawner"`), `manifest*` (path to `plugin.toml`), `compactor_triggers` (`Vec<CompactionTrigger>`, required non-empty iff `role = "compactor"`), `default_enabled` (`bool`, default `true`; MUST be `false` when `role` is `"runtime"` or `"model_provider"` per `doctor.sh` `11d1` — `imp init` enables `packages/agent` explicitly in `config.toml`). | `agent/<id>/` |

<!-- mdformat on -->

**Canonical slot address and derived `PluginSpec::name`:** Every slot instance
has a unique address `<pkg>/<slot>` (for singular slots: `race/ui`,
`race/protocol`) or `<pkg>/<slot>/<id>` (for repeated slots:
`race/tool/bench`, `race/skill/race`, `race/state/tree`,
`race/agent/folder`). Because `core::plugin` keys `PluginSpec` by a flat
`name` passing `is_valid_plugin_ident` (`[A-Za-z0-9_-]{1,128}`):

-   `[slots.ui]` `ui/plugin.toml` sets `name = "<namespace>"` (e.g., `"race"`),
    so `parse_ui_blocks_toml` and `plugin_block_prefix` validate
    `kind = "race.board"` both standalone and through `imp/src/pkg/`.
-   Executable sub-manifests MUST set a distinct, namespace-prefixed `name`:
    `<namespace>_coord` (for `protocol.coordinator`), `<namespace>_tool_<id>`,
    `<namespace>_state_<id>`, or `<namespace>_agent_<id>` (with `-` mapped to
    `_`; if a package has only a single executable slot and no `[slots.ui]`,
    `name = "<namespace>"` is also permitted for zero-churn compatibility with
    existing `plugins/{git,github,claude,codex,acp,gemini}/plugin.toml`).
-   `imp/src/pkg/` rejects any duplicate `PluginSpec::name` within a package or across
    installed packages at install/validate time.

### 3.4 Declarative Cross-Package Dependencies (`[provides]` & `[requires]`)

**Forbidden code imports vs. allowed declarative dependencies:** Sibling
packages MUST NEVER import each other's Rust crates, build targets, or
TypeScript/JS source files — direct code imports break sandboxing, independent
hot-reload, and clean uninstall. Instead, packages compose freely through
**first-class declarative `[provides]` and `[requires]`** on versioned
**contracts**, **protocols**, and **`Store` schemas**, keeping every runtime
interaction strictly on the audited `Store` or `core::rpc` boundary and keeping
providers cleanly swappable (`git` <-> Jujutsu, `claude` <-> `codex`,
`sqlite` <-> `postgres_store`).

```rust
// core/src/pkg/deps.rs [planned]

/// Canonical capability reference: `<kind>:<ident>@<major>`
/// where `kind` is `contract | protocol | schema`,
/// `ident` matches `^[a-z][a-z0-9_.-]{0,63}$` (no `..`, no proto segments),
/// and `major` is a positive integer `1..=9999` (no leading zeros).
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackageProvides {
    /// e.g., ["contract:diff_provider@1", "protocol:race@1", "schema:race.summary@1"]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequirementSpec {
    /// Canonical ref, e.g. "contract:diff_provider@1", "protocol:work-calculus@1",
    /// "contract:agent_runtime@1", or "schema:tasks.task@1".
    pub target: String,
    /// When true, the package installs and mounts without a provider; features
    /// gated on this requirement degrade gracefully via `host.availability` / absence checks.
    #[serde(default)]
    pub optional: bool,
    /// Optional non-binding hint naming a default provider package for `imp install`
    /// to suggest/prompt when zero installed packages satisfy `target` (e.g., "git").
    /// NEVER restricts which provider may satisfy `target` and NEVER auto-installs silently.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_provider: Option<String>,
    /// Optional subset of this package's slot addresses that need `target`
    /// (e.g., ["protocol", "ui"]). Disabling those slots relaxes the requirement.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub for_slots: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackageRequires {
    /// Shorthand required refs: `["contract:diff_provider@1", "protocol:work-calculus@1"]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<String>,
    /// Rich entries carrying `optional`, `default_provider`, or `for_slots`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<RequirementSpec>,
}
```

**Three requirement kinds and verification rules:**

<!-- mdformat off(reason: standard GFM table rendering) -->

| Kind | Example | How `[provides]` Is Proven (No Self-Spoofing) | Runtime Seam |
|---|---|---|---|
| **`contract`** | `contract:diff_provider@1`, `contract:agent_runtime@1`, `contract:model_provider@1`, `contract:compactor@1`, `contract:store@1`, `contract:computer_use@1`, `contract:ui_shell@1` | Must match an actual `[contracts] <ident> = <major>` entry inside one of the package's slot `plugin.toml` files (including equal-peer defaults: `contract:store@1` from `state/store`, `contract:agent_runtime@1` and `contract:compactor@1` from `packages/agent`). Verified against `core::rpc` `MethodSpec` handshake at mount time. | `core::rpc` v1 (or host UI slot for `ui_shell@1`). |
| **`protocol`** | `protocol:swarm@1`, `protocol:work-calculus@1`, `protocol:tasks@1` | Must be owned by the package (`<ident> == <ns>`, `<ident> == <name>`, or `<ident>` starts with `<ns>.` — preventing a `Ring2` package `evil` from claiming `protocol:tasks@1`) **and** be backed by a populated `[slots.protocol]` (`instructions`, `coordinator`, or `policy_overlay`) whose `protocol_version` (defaulting to package major; `0.x` packages MUST either start at `1.0.0` or set explicit `protocol_version` in `1..=9999`) matches `<major>`. | `trait Protocol { bind, on }` + `inbox:<ns>:<agent_id>` + `Store` `ac.move` / `agent_command`. |
| **`schema`** | `schema:tasks.task@1`, `schema:race.summary@1`, `schema:ac.rosetta@1` | Must be owned by the package's `namespace` (`<ident>` starts with `<ns>.`, except core `ac.*`) and backed by a `[[slots.state]].schemas` file or `policy_overlay` `policy:graph_schema` node kind. | `Store` `Node`/`Edge`/`Table` reads & CAS commits (still gated by `policy:rbac`). |

<!-- mdformat on -->

**Resolution, swappability, and uninstall semantics:**

1.  **No package-name pinning:** `[requires]` MUST reference
    `contract:`/`protocol:`/`schema:` — never `package:<name>`.
    `default_provider` is strictly an advisory UX hint (ignored if any enabled
    package or core already satisfies `target`).
2.  **Install-time resolution (`imp install`):** If a non-optional `target` is
    unsatisfied by core or currently enabled packages, `imp install` prints the
    missing `target` and any matching `default_provider` (or candidate from the
    configured registry / `--with <pkg>`), prompts the operator once to install
    it (with full per-slot capability disclosure; never silently downloading or
    installing), and fails closed with `E_PKG_UNSATISFIED_REQ` if declined or
    unavailable (unless `--no-deps` is passed, which installs the package in
    `disabled` state).
3.  **Multiple providers:** Multiple packages MAY provide the same `contract`
    (e.g., `claude` and `codex` both provide `contract:agent_runtime@1`; `git`
    and a Jujutsu package both provide `contract:diff_provider@1`). The
    operator selects the active default in `config.toml`
    (`[packages.providers] diff_provider = "git"`) or per-scope; consumers
    require zero code or manifest changes when swapping providers.
4.  **Cycle detection:** `imp/src/pkg/` rejects hard (non-optional) dependency cycles
    across `requires -> provides` at install/enable time
    (`E_PKG_DEP_CYCLE`). Optional requirements MAY form cycles (e.g.,
    `flywheel` optionally linking to `schema:tasks.task@1` and `tasks`
    optionally navigating to `protocol:flywheel@1`).
5.  **Uninstall / disable guard:** `imp uninstall <name>` (or `imp pkg disable`)
    checks whether `<name>` is the **sole** enabled provider of a non-optional
    requirement of another enabled package/slot. If so, it prints the exact
    reverse dependents and fails closed with `E_PKG_REQUIRED_BY` unless the
    operator passes `--cascade` (disabling dependent slots/packages atomically)
    or `--force` (leaving dependents marked `degraded`).
6.  **No implicit privilege grant:** Declaring `requires =
    ["schema:tasks.task@1"]` does **not** grant `Store` read/write permission;
    the slot's own `reads`/`writes` and `Store` `policy:rbac` still govern
    every access.

### 3.5 Slot-Level Validation & Capability Envelope Matrix

Every sub-manifest is parsed by `core::plugin::parse_plugin_manifest_str`
`[HEAD]` and then checked by `imp/src/pkg/` against the strict
per-slot ceiling below. All capability tokens are the exact 12 variants of
`Capability` in `core/src/plugin/protocol.rs` `[HEAD]` (`tools`,
`events.blocking`, `events.async`, `events.observe`, `events.emit`, `skills`,
`widgets`, `layouts`, `themes`, `tables`, `models`, `tools.invoke`):

<!-- mdformat off(reason: standard GFM table rendering) -->

| Slot | `cmd` Allowed? | Allowed `Capability` (`[capabilities].allow`) | Forbidden `Capability` & Manifest Fields | Allowed Callback Patterns | Allowed `[contracts]` |
|---|---|---|---|---|---|
| **`[slots.ui]`** | **NO** (MUST be absent) | `widgets`, `layouts`, `themes` | `tools`, `tools.invoke`, `models`, `tables`, `skills`, `events.*`; `[[tools]]`, `[[callbacks]]`, `[[events]]`, `[[models]]`, `[[tables]]`, `[[skills]]`, `[setup]` binaries | None | `ui_shell` (1P/shell only) |
| **`[slots.protocol]`** (`coordinator`) | Optional (`0..=1`) | `events.observe`, `events.async`, `events.emit`, `tables` (plus `tools` only for `<ns>_*` move helpers) | `events.blocking`, `models`, `widgets`, `layouts`, `themes`, `skills`, `tools.invoke`; `[ui]`, `[[models]]`, `[[widgets]]` | `store.commit.after`, `app.start`, `app.stop`, `config.reload`, `<ns>.*`. **FORBIDDEN:** `turn.*`, `step.*`, `model.*`, `tool.*`, `store.commit.before` | Protocol-scoped service contracts (not `store`, `model_provider`, `agent_runtime`) |
| **`[[slots.tool]]`** | Yes (or one-shot `ToolDecl.command`) | `tools`, `events.observe` (e.g., read-only indexers like `packages/rag` subscribing to `state/events`), `events.emit`, `tables` (only `<ns>_*` cursor/sync tables) | `events.blocking`, `models`, `widgets`, `layouts`, `themes`, `skills`, `tools.invoke`; `[ui]`, `[[models]]`, `[[widgets]]` | `app.start`, `app.stop`, `config.reload`, `store.commit.after` (observe-only). **FORBIDDEN:** `turn.*`, `step.*`, `model.*`, `store.commit.before` | `computer_use`, `review_provider`, `transcribe`, or tool contracts |
| **`[[slots.skill]]`** | **NO** (no `plugin.toml`) | *(none — pure `SKILL.md`)* | Any `cmd`, `plugin.toml`, `policy:*`, or executable hook | None | None |
| **`[[slots.state]]`** | Optional (absent for schema-only) | `tools` (typed `hash`/`diff`/`join`/`materialize` ops), `tables` (`<ns>_*`) | `events.blocking`, `models`, `widgets`, `layouts`, `themes`, `skills`, `tools.invoke`; `[ui]`, `[[models]]` | `app.start`, `app.stop`, `config.reload` only. **FORBIDDEN:** `turn.*`, `step.*`, `model.*`, `store.commit.before` | `store`, `diff_provider`, `workspace`, `artifact_engine` |
| **`[[slots.agent]]`** | Yes | `models`, `tools`, `tools.invoke` (only `role = "bridge"`/`"runtime"`), `events.observe`, `events.async`, `events.blocking` (only `Ring1a`/`Ring1b` or explicit operator grant), `events.emit`, `tables` (`<ns>_*`) | `widgets`, `layouts`, `themes`, `skills`; `[ui]`, `[[widgets]]` | Single-agent lifecycle (`turn.*`, `step.*`, `model.*`, `compaction.*`, `app.*`, `config.reload`). **FORBIDDEN:** `store.commit.before` | `agent_runtime`, `model_provider`, `compactor` |

<!-- mdformat on -->

Additional mandatory per-slot validation rules:

-   **Explicit tool doors:** Every `[[tools]]` entry in a package MUST
    explicitly set `door` to one of `VALID_DOOR_SLUGS` (`"read"`, `"two_way"`,
    `"one_way"` in `core/src/plugin/protocol.rs` `[HEAD]`); relying on
    `ToolDecl::effective_door_slug`'s implicit `"two_way"` fallback is rejected
    by `imp/src/pkg/` (matching `doctor.sh` `11d`).
-   **Provider onboarding (`doctor.sh` `11d1` `[HEAD]`):** Any `[[slots.agent]]`
    declaring `agent_runtime` or `model_provider` MUST set
    `default_enabled = false` (at package, slot, sub-manifest, and every
    `[[groups]]` level) and carry a valid `[setup]` section (`docs_url` passing
    `is_strict_https_url`, non-empty `update_instructions`, `last_verified`
    `YYYY-MM-DD` within 90 days, validated by `validate_manifest_setup`
    `[HEAD]`).
-   **No secrets in `argv` or manifests:** `check_no_secret_refs`
    (`core/src/plugin/validate.rs` `[HEAD]`) runs on every sub-manifest;
    secrets are declared strictly via `[[setup.secrets]]`
    ([`plugin-setup.md`](./plugin-setup.md)).
-   **Table & emit scoping:** `write_tables` and `tables_allow` in a `Ring2` /
    `Ring3a` slot MUST be prefixed with `<ns>_` and MUST NOT match
    `is_reserved_core_table` `[HEAD]`. `emit_allow` / `emit_schemes` MUST be **equal to `<ns>` or prefixed with
    `<ns>.` or own `inbox:<ns>:`** (never a bare prefix, so `foo` cannot match
    `foobar`, and never `inbox:<other>:` or an unauthorized `channel:<id>`).
    Likewise, `imp/` scopes `Ring2`/`Ring3a` `Action::Send { to, .. }` strictly
    to `inbox:<ns>:<to>` and `Action::Emit` / `Action::Schedule` to `<ns>`,
    `<ns>.*`, or own `inbox:<ns>:*` (`channel:<id>` requires explicit
    `policy:rbac` write authority).
-   **`Ring3b` (untrusted repo-local) clamp:** For any `Ring3b` package,
    `imp/src/pkg/` refuses to start **any** `cmd` (skipping `coordinator`,
    executable `tool`/`state`/`agent`), refuses `policy_overlay`, strips `imp.module@1`
    and `imp.frame@1` / `mode = "frame"` pages (leaving only declarative
    `is_declarative_paradigm` offers), and marks all blocks `tainted = true`
    (read-only, zero commits, zero `agent_command` dispatches).

### 3.6 Capability Scopes & Exact `[HEAD]` Validator Alignment

All UI block and page declarations inside `[slots.ui]` `ui/plugin.toml` MUST
satisfy the exact `[HEAD]` validators in `plugins/services/src/blocks.rs` and
`plugins/services/src/contracts/arch_pages.rs` (zero drift between spec and
code):

1.  **Scope syntax (`is_valid_capability_scope` `[HEAD]`):** Accepts `"*"`,
    `"<seg>"`, or `"<seg>:*"` (colon-star, **never** dot-star `.*`), with body
    length `1..=MAX_CAPABILITY_SCOPE_LEN` (`96`), ASCII `[A-Za-z0-9_.:-]`, no
    empty `:`/`. `-separated segments, and no `is_proto_segment`. Thus
    namespace-wildcard scopes are written `race:*` and `agent_command:race:*`
    (never `race.*` or `agent_command:race.*`).
2.  **Ring-dependent wildcard rule (`is_wildcard_scope` &
    `is_forbidden_sandboxed_capability` `[HEAD]`):**
    -   **`Ring1a` / `Ring1b` (first-party):** MAY declare namespace-scoped
        wildcards `<ns>:*` and `agent_command:<ns>:*` in `reads`/`writes`.
        (Global `"*"` is frozen and ratcheted down from `8 -> 0` by Guardrail 2.)
    -   **`Ring2` / `Ring3a` / `Ring3b` (sandboxed, non-Ring-1):** At `[HEAD]`,
        `validate_block_decls` rejects **any** `is_wildcard_scope` (`"*"` or
        `"...:*"`) in `reads` or `writes` with `capability_denied`, and
        `is_forbidden_sandboxed_capability` rejects `"agent.spawn"`, `"shell"`,
        bare `"plugin.action"`, and any `"...:*"` in `capabilities`. Bare
        `"state.read"` requires a non-empty `reads` list; bare `"state.write"`
        requires a non-empty `writes` list. Therefore, portable `Ring2`/`Ring3a`
        packages MUST list **concrete, non-wildcard** scopes (e.g.,
        `reads = ["ac.scope", "ac.scope_state", "ac.move", "ac.protocol",
        "race:summary", "race:entry"]`,
        `writes = ["ac.move:race", "agent_command:race.select_winner"]`).
        Whether to relax `is_wildcard_scope` specifically for a `Ring2`
        package's *own* `<ns>:*` is tracked in `OD-PKG-02` (default: keep
        concrete-only).
3.  **Owned block prefix (`plugin_block_prefix` `[HEAD]`):** `kind` MUST match
    `^[a-z][a-z0-9_-]{0,31}\.[a-z][a-z0-9_-]{0,47}$` (`is_valid_block_kind`),
    and its prefix MUST equal `plugin_block_prefix(plugin)`. Because
    `ui/plugin.toml` sets `name = "<namespace>"` (and `imp/src/pkg/` passes
    `&pkg.namespace` to `parse_ui_blocks_toml`), `kind = "race.board"` passes
    without `unowned_kind_prefix` (whereas `name = "race_ui"` with
    `kind = "race.board"` would fail!).
4.  **Cold offline mode (`requires_cold_online_only` `[HEAD]`):**
    `imp.frame@1`, `mcp.app@2026-01-26`, and `imp.stream.*@<v>` representations
    **MUST** declare `offline = "online_only"` (declaring `"interactive"` or
    `"snapshot"` fails with `invalid_offline_mode`, because `/api/frame/{cap}`
    mints a fresh server-nonced CSP document). Pair an `imp.frame@1` offer with
    an `imp.view@1` offer declaring `offline = "snapshot"` for offline and
    direct-Store iOS viewing.
5.  **Page declarations (`parse_plugin_pages_checked` / `TomlPluginPage`
    `[HEAD]`):** `id` matches `^[a-z][a-z0-9_-]{0,31}$` (not in
    `SHELL_RESERVED_PAGE_IDS`: `settings`, `default`, `omnibox`, `feedback`,
    `back`, `thread`, `empty`); `title` and **`icon`** (`^[a-z][a-z0-9-]{0,31}$`)
    are both required; `mode = "frame"` requires `frame_entry` (not `widget`)
    passing `validate_frame_entry_path` (`ui/dist/<rel>.{js,mjs}`), plus
    `detail_frame_entry` iff `layout = "split"`; `params` (`<= 16`) MUST NOT
    contain `RESERVED_PARAM_KEYS` (`view`, `layout`, `token`); and `slash` MUST
    NOT collide with `SHELL_RESERVED_SLASH_TRIGGERS`. At most
    `MAX_PAGES_PER_PLUGIN = 8` pages and `MAX_BLOCKS_PER_PLUGIN = 64` blocks.
6.  **Namespace confinement on `writes` (`imp/src/pkg/` `[planned]`):** Even for
    `Ring1a`/`Ring1b`, a package's `[slots.ui]` `writes` MUST stay within
    `<ns>`, `<ns>:<sub_or_*>`, `ac.move:<ns>`, or `agent_command:<ns>.<op>`
    (and `agent_command:<ns>:*` for `Ring1a`/`Ring1b` only). Writing
    `policy:*`, `policy`, or another package's namespace is rejected at
    validate time (`E_PKG_SCOPE_ESCAPE`).

### 3.7 Complete Validated Example: Illustrative `race` Package (`Protocol + UI + Tool + Skill`)

*Note: `race` is an **illustrative, non-shipped** third-party/future example
(Impromptu ships `packages/swarm` as its sole default protocol; Solo = Swarm of
1).* Every snippet below conforms verbatim to `package.toml` and to all
`[HEAD]` validators in `core/src/plugin/`, `blocks.rs`, and `arch_pages.rs`
(including for a sandboxed `Ring2` install):

```toml
# race/package.toml [planned]
schema_version = 2
name = "race"
version = "1.0.0"
kind = "package"
namespace = "race"
description = "Blinded k-way candidate race protocol, leaderboard UI, benchmark oracle, and skill."
license = "Apache-2.0"
min_imp_version = "0.0.1"

[provides]
items = [
  "protocol:race@1",
  "schema:race.summary@1",
]

[requires]
items = ["contract:agent_runtime@1"] # satisfied by packages/agent, claude, codex, or acp

[[requires.entries]]
target = "contract:diff_provider@1"
optional = true
default_provider = "git"
for_slots = ["ui"]

[slots.protocol]
instructions = "protocol/PROTOCOL.md"
# policy_overlay = "protocol/policy.overlay.json" # optional (Rung 3, Owner-only)
coordinator = "protocol/coordinator/plugin.toml"
owns_commands = ["race.select_winner", "race.cancel"]

[slots.ui]
manifest = "ui/plugin.toml"
protocol_refs = ["race@1"]
types_out = "ui/types.gen.d.ts"
requires_tier1_fallback = true

[[slots.tool]]
id = "bench"
manifest = "tool/bench/plugin.toml"

[[slots.skill]]
id = "race"
path = "skill/race/SKILL.md"

[[slots.state]]
id = "schemas"
schemas = ["state/schemas/summary.schema.json"] # backs `schema:race.summary@1` in [provides]
```

```toml
# race/ui/plugin.toml — passes [HEAD] parse_plugin_manifest_str,
# parse_ui_blocks_toml("race", ..., TrustRing::Ring2), and parse_plugin_pages_checked.
name = "race"
version = "1.0.0"
rpc_version = 1
# Asset-only: NO `cmd`!

[capabilities]
allow = ["widgets"]

[ui]
entry = "ui/dist/board.js"
styles = ["ui/board.css"]

[[ui.blocks]]
kind = "race.board"
title = "Race Leaderboard"
description = "Compare blinded k-way race candidates and select a winner after the barrier opens."
icon = "flag"
cardinality = "singleton_per_target"

[ui.blocks.capabilities]
capabilities = [
  "ui.read",
  "ui.navigate",
  "state.read:ac.scope",
  "state.read:ac.scope_state",
  "state.read:ac.move",
  "state.read:ac.protocol",
  "state.read:race",
  "state.write:race",
  "plugin.action:race.select_winner",
  "plugin.action:race.cancel",
]
# Concrete non-wildcard scopes pass Ring2/Ring3a `is_wildcard_scope` [HEAD].
# (Ring1a/Ring1b packages may instead write "race:*" and "agent_command:race:*".)
reads = ["ac.scope", "ac.scope_state", "ac.move", "ac.protocol", "race:summary", "race:entry"]
writes = ["ac.move:race", "agent_command:race.select_winner", "agent_command:race.cancel"]

# Tier 1: zero-JS portable default & fallback (Web, offline, iOS direct-Store, Ring3b).
[[ui.blocks.representations]]
paradigm = "imp.view@1"
min_version = 1
max_version = 1
display_modes = ["inline", "glance", "pane"]
size_slots = ["sm", "md"]
offline = "snapshot"
spec_ref = "ui/race.view.json"

# Tier 2: interactive sandboxed UI (opaque-origin <imp-frame>, untainted Ring1a-Ring3a).
[[ui.blocks.representations]]
paradigm = "imp.frame@1"
min_version = 1
max_version = 1
display_modes = ["pane", "drawer", "fullscreen"]
offline = "online_only"
entry = "ui/dist/board.js"

[[ui.pages]]
id = "race"
title = "Races"
description = "Open active and completed candidate races."
icon = "flag"
nav = "primary"
mode = "frame"
layout = "pane"
frame_entry = "ui/dist/board.js"
params = ["scope"]
```

```toml
# race/protocol/coordinator/plugin.toml — isolated out-of-process `trait Protocol { bind, on }`.
name = "race_coord"
version = "1.0.0"
rpc_version = 1
scope = "store"
cmd = ["bin/race-coord"]

[capabilities]
allow = ["events.observe", "events.emit", "tables"]
emit_allow = ["race.*"]
write_tables = ["race_rollups"]
```

```toml
# race/tool/bench/plugin.toml — isolated pure input -> output oracle (reusable standalone).
name = "race_tool_bench"
version = "1.0.0"
rpc_version = 1
cmd = ["bin/race-bench"]

[capabilities]
allow = ["tools"]

[[tools]]
name = "race_bench_run"
description = "Run a deterministic read-only benchmark harness against a candidate snapshot."
door = "read"
timeout_ms = 30000
parameters = { type = "object", required = ["candidate_id", "suite"], additionalProperties = false, properties = { candidate_id = { type = "string" }, suite = { type = "string" } } }
```

For a **zero-Rust Rung 1–2** feature (omitting `schema:race.summary@1`,
`coordinator`, and `tool`), a package needs only four files: `package.toml`,
`protocol/PROTOCOL.md` (served by `MarkdownProtocol`), `ui/plugin.toml`, and
`ui/race.view.json` — zero binaries, zero `cmd`, and zero build step.

### 3.8 Compatibility with Existing `plugin.toml` and `imp-bundle.toml` v1

<!-- mdformat off(reason: standard GFM table rendering) -->

| Input Format | Detection Rule | Behavior in `W3`–`W4` | Behavior in `W5`+ |
|---|---|---|---|
| `package.toml` (`schema_version = 2`) | `package.toml` at root (or inside sealed `imp-bundle.toml` with `schema_version = 2`) | Native 6-slot validation, install into `~/.config/impromptu/packages/<name>/`. | Canonical format. |
| `imp-bundle.toml` (`schema_version = 1`) | `imp-bundle.toml` with `schema_version = 1` (`BundleKind != Package`) | Verified via existing `verify_staged_bundle` `[HEAD]`; installed into `~/.config/impromptu/packages/<name>/` (no new scattering!) via a synthetic wrapper with a deprecation warning. | Removed (`imp pkg init --from-v1` converts offline). |
| Standalone `plugin.toml` (no `package.toml`) | `plugin.toml` at root | Accepted if `ManifestArchMeta.slot` `[planned]` (or inferred single slot: `models`/`agent_runtime` -> `agent`, `store`/`diff_provider` -> `state`, `[ui]`-only -> `ui`, `skills`-only -> `skill`, `tools`-only -> `tool`) resolves unambiguously to **one** slot. Multi-slot legacy `plugin.toml` emits a deprecation warning (only allowlisted for existing `plugins/*` during migration). | Single-slot standalone `plugin.toml` stays supported as a convenience wrapper; multi-slot `plugin.toml` without `package.toml` is rejected. |
| Legacy `plugins_data_dir()` installs | Existing dirs in `$XDG_DATA_HOME/impromptu/plugins/` | Discovered read-only with a one-line `imp doctor` migration hint; never silently deleted or overwritten. | Migrated via `imp install --migrate-legacy` and legacy loader retired. |

<!-- mdformat on -->

### 3.9 Archive Bounds & Deterministic Parse/Validation Error Codes

`imp/src/pkg/` reuses `imp/src/cli/plugin_archive.rs` `[HEAD]` bounds and guards:
`MAX_BUNDLE_FILE_BYTES = 32 MiB`, `MAX_BUNDLE_TOTAL_BYTES = 128 MiB`,
`MAX_BUNDLE_ENTRIES = 4096`, `validate_bundle_rel_path` (rejects NUL,
backslash, leading `/`, leading/trailing whitespace, `.` and `..`) **plus** an
explicit `imp/src/pkg/` guard rejecting any ASCII or Unicode control character
(`c.is_control()`, including `\n` and `\r`, which `validate_bundle_rel_path` at
`[HEAD]` does not reject, preventing line-injection into `package_sha256`
framing), zero
symlinks, zero hardlinks, zero FIFOs/devices/special tar entries (also closing
a minor gap in `collect_staged_files` where non-file/non-dir/non-symlink
entries are skipped — package validation rejects them explicitly and rejects
`read_dir` entry errors instead of `.flatten()`), and gzip decompression
byte-capped *while streaming* (zip-bomb guard).

<!-- mdformat off(reason: standard GFM table rendering) -->

| Error Code | Trigger | Disposition |
|---|---|---|
| `E_PKG_MANIFEST_INVALID` | Malformed TOML, unknown field, `schema_version != 2`, wrong `kind`, `> 64 KiB`, empty `slots`, or invalid `name`/`version`/`namespace`. | Fail closed before staging commit. |
| `E_PKG_RESERVED_NAME` | `name` or `namespace` in `RESERVED_PACKAGE_NAMES`, non-`Ring1a` `store`/`agent`/`skills`/`wc`, duplicate or `_`-prefix-overlapping `namespace` (`foo` vs. `foo_bar`), or unapproved shadowing of a `Ring1a`/`Ring1b` package. | Fail closed. |
| `E_PKG_ARCHIVE_UNSAFE` | Symlink, hardlink, special file, path traversal, control char (`c.is_control()`) in path, duplicate entry, size/entry cap exceeded, or `imp-bundle.toml` listed in `[[files]]`. | Abort & remove `.staging/` dir. |
| `E_PKG_DIGEST_MISMATCH` | File SHA-256, byte count, `package_sha256`, or `packages.lock.toml` pin mismatch, or extra/missing file vs. `[[files]]`. | Abort & remove `.staging/` dir. |
| `E_PKG_SLOT_VIOLATION` | `cmd` in `[slots.ui]`, forbidden `Capability` or callback pattern for slot, path escaping slot prefix, missing explicit `door`, or missing `11d1` `[setup]`. | Fail closed. |
| `E_PKG_SCOPE_ESCAPE` | `writes`, `write_tables`, `emit_allow`, `owns_commands`, or block `kind` outside `<ns>`, or wildcard scope on non-Ring-1 block. | Fail closed. |
| `E_PKG_OVERLAY_DENIED` | `policy_overlay` sets `replace_defaults`, mutates global RBAC fields, widens permissions, touches non-`<ns>` entries, or lacks `Owner` auth. | Fail closed (zero `Store` writes). |
| `E_PKG_SCHEMA_INVALID` | `PROTOCOL.md` snapshot exceeds `16,384` B or mismatches its SHA-256 digest, or a `*.schema.json` / tool schema uses unsupported JSON Schema keywords or exceeds §4.2 bounds. | Fail closed. |
| `E_PKG_UNSATISFIED_REQ` | Required `[requires]` target has no enabled provider (and operator declined/omitted install). | Fail closed (unless `--no-deps` -> `disabled`). |
| `E_PKG_PROVIDES_UNBACKED` | `[provides]` entry lacks a matching `[contracts]`, owned `[slots.protocol]`, or owned schema in the package. | Fail closed. |
| `E_PKG_DEP_CYCLE` | Non-optional `[requires]` -> `[provides]` cycle detected. | Fail closed. |
| `E_PKG_REQUIRED_BY` | Uninstall/disable would remove the sole enabled provider of another enabled package's non-optional requirement. | Fail closed (unless `--cascade` or `--force`). |
| `E_PKG_TARGET_MISMATCH` | `SealedBundleV2.target` is neither `"any"` nor the current host target triple. | Fail closed. |
| `E_PKG_CODEGEN_STALE` | `ui/types.gen.d.ts` differs from deterministic `imp pkg codegen` output (or schema uses unsupported keyword). | Fail closed in `validate --strict` / CI. |

<!-- mdformat on -->

--------------------------------------------------------------------------------

## 4. Runtime Isolation, Security & UI Mounting

### 4.1 End-to-End Flow: `Protocol + UI + Tool + Skill` with Zero Cross-Slot Coupling

When `imp install race-1.0.0.tar.gz` mounts the illustrative `race` package from §3.7, `imp/src/pkg/`
reads **one** directory (`~/.config/impromptu/packages/race/`) and fans each
slot out into its own independent runtime and trust boundary. No slot imports
another slot's Rust crate, shares another slot's OS process, or inherits
another slot's `[capabilities]` envelope.

```mermaid
flowchart LR
  subgraph PKGDIR["~/.config/impromptu/packages/race/ (packaging ONLY)"]
    direction TB
    PROTO["[slots.protocol]<br/>PROTOCOL.md (ac.protocol snapshot)<br/>optional policy.overlay.json"]
    COORD["[slots.protocol].coordinator<br/>race_coord: Protocol { bind, on }<br/>(own PID, outside imp state)"]
    STATE["[[slots.state]] schemas<br/>summary.schema.json (§4.2 subset)"]
    UI["[slots.ui] (0 cmd, 0 Rust)<br/>race.view.json (imp.view@1)<br/>dist/board.js (imp.frame@1)<br/>types.gen.d.ts"]
    TOOL["[[slots.tool]] bench<br/>race_tool_bench (own PID, own caps)<br/>pure input -> output RPC"]
    SKILL["[[slots.skill]] race<br/>SKILL.md (advisory text)"]
  end

  STORE[("imp state (Option B TCB)<br/>6 primitives + 8 policy:*<br/>+ outbox + GAP-08/09/11/12")]
  HOST["ui/host (StaticUiHost / iOS)<br/>SyncTransport + FrameTransport<br/>+ host &lt;imp-confirm-gate&gt;"]
  AGENT["imp Agent (packages/agent or claude/codex)<br/>inbox:race:&lt;agent_id&gt; + ToolAuthorizer"]

  PROTO -- "seed ac.protocol snapshot<br/>(or Owner-approved overlay)" --> STORE
  UI -- "static asset + mvp_plugins.json<br/>(0 Rust link, 0 /api/race/*)" --> HOST
  HOST -- "read/SSE + commit.cas (ac.move)<br/>or cmd:&lt;uuid&gt; (status:queued)" --> STORE
  COORD -- "topic=race.* -> on(event)<br/>+ commit.cas + EmitEvent(inbox)" --> STORE
  AGENT -- "commit.cas + EmitEvent(inbox)" --> STORE
  AGENT -- "core::rpc tool call<br/>(DoorClass-gated)" --> TOOL
  SKILL -- "read-only playbook<br/>(SkillMeta)" --> AGENT
  STATE -. "imp pkg codegen .d.ts<br/>(build-time only)" .-> UI
  STATE -. "schemars golden diff<br/>(build-time only)" .-> COORD
```

**What is structurally absent:**

-   Zero `UI -> Coordinator` Rust import and zero `include_str!` /
    `include_bytes!` embedding of UI assets inside a coordinator crate.
-   Zero bespoke `/api/race/*` HTTP route in `clients/web/src/` or `imp state`.
-   Zero `Coordinator -> turn` hook and zero `Coordinator ->
    store.commit.before` hook (all hard invariants live in `Store` `policy:*`).
-   Zero `Tool -> Protocol` or `Tool -> Store` import: another package (such as
    `swarm`, including a Swarm-of-1 `Solo` session) can enable `race/tool/bench`
    alone via `imp pkg disable race/ui race/protocol`.
-   Zero coupling between a protocol and one UI: an operator can run `race`
    **headless** (`race/ui` disabled, CLI + LLM agents only), or install an
    alternative UI package targeting `protocol:race@1` over the exact same
    `Store` schemas.

**Process & secret isolation:** Each executable slot runs as a separate
`core::plugin` subprocess supervised via `core/src/plugin/supervisor.rs`
`[HEAD]` with its own `PluginSpec`, its own `PluginPolicyConfig`
(`grant_manifest = false` by default for external packages until the operator
approves the per-slot disclosure), and only the `[[setup.secrets]]` env vars
declared in **that slot's** `plugin.toml` (never leaked across sibling slots in
the same package). If `race_tool_bench` crashes or hangs, `race_coord` and
`race/ui` continue serving; if `race_coord` restarts, `race/ui` stays mounted
and receives `host.availability` (`FrameAvailability` in
`clients/web/core/transports/frame.ts` `[HEAD]`).

### 4.2 Single-Source Schema, Deterministic `.d.ts` Codegen, and Mid-Run Evolution

A package's `Store` validator, Rust coordinator, and TypeScript UI share
**one** source of truth with zero shared Rust crate and zero npm dependencies:
the bounded JSON Schema subset over `core/src/rpc/schema.rs` `[HEAD]`
(`max_schema_bytes <= 12,288`, `max_depth <= 16`, `max_eval_steps <= 4,096`,
rejecting unsupported keywords, local `#` RFC 6901 `$ref` only, no cyclic
`$ref`, no `pattern` regex) applied to `[[slots.state]].schemas` and declared
`[[tools]].parameters` (no custom JSON protocol DSL).

1.  **`Store` & protocol tools:** `Store` validates `<ns>.*` nodes against
    `policy:graph_schema` / `policy:node_rules` (for overlay-bearing packages)
    and `ac.move.protocol_ref == ac.scope.protocol_ref` (`GAP-03`); protocol
    move tools validate typed parameters at call time.
2.  **Rust protocol / tool:** derives `schemars::JsonSchema` (`Cargo.toml`
    `[HEAD]`, `schemars = "1"`) and asserts byte-equal canonical JSON against
    `state/<id>/*.schema.json` and tool schemas in a golden-diff test.
3.  **TypeScript UI:** `imp pkg codegen` runs a pure, deterministic Rust
    emitter in `imp/src/pkg/` (zero npm packages, zero runtime JS emitted, keys sorted
    lexicographically, LF line endings, header stamped with source schema
    SHA-256) to generate `ui/types.gen.d.ts`. `imp pkg validate --strict` and
    `tools/verify/doctor.sh` fail with `E_PKG_CODEGEN_STALE` on any diff.

<!-- mdformat off(reason: standard GFM table rendering) -->

| Bounded JSON Schema Construct | Emitted TypeScript (`ui/types.gen.d.ts`, `readonly`) | Notes |
|---|---|---|
| `true` / `false` (boolean schema) | `JsonValue` / `never` | `JsonValue` imported as `import type` from `@imp/core/idb`. |
| `type: "string" \| "number" \| "integer" \| "boolean" \| "null"` | `string` / `number` / `number` / `boolean` / `null` | Numeric bounds (`minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`) emitted as JSDoc `@minimum` / `@maximum` (and `@integer`). |
| `type: [t1, t2, ...]` | `T1 \| T2 \| ...` | Deduplicated and sorted deterministically. |
| `const` / `enum` | Exact JSON literal / union of JSON literals | Strings JSON-escaped; prototype keys rejected via `core::pkg`'s prototype-segment check (matching `is_proto_segment`). |
| `type: "array"` + `items` | `readonly T[]` | `minItems`/`maxItems` emitted in JSDoc; `prefixItems` emits `readonly [T0, T1, ...]` (with `...T[]` tail when `items` is present and not `false`). |
| `type: "object"` + `properties` + `required` | `{ readonly k: T; readonly opt?: U }` | Keys sorted; `additionalProperties: false` closes the object; `additionalProperties: S` adds `readonly [key: string]: S` (omitted when conflicting with `properties`, using intersection). |
| `$defs` + local `$ref: "#/$defs/Foo"` | `export type <Prefix>Foo = ...` | External `$ref` and cyclic `$ref` rejected before emission; RFC 6901 unescaping (`~1`, `~0`). |
| `anyOf` / `oneOf` / `allOf` | `(A \| B)` / `(A \| B)` / `(A & B)` | Total visit count capped at `4,096` (blocks acyclic diamond blowup). |
| Unsupported (`pattern`, `format`, `minLength`, `maxLength`, `not`, `if`/`then`/`else`, `patternProperties`, `uniqueItems`) | **Rejected (`E_PKG_SCHEMA_INVALID`)** | Never silently widened to `any` or `unknown`. |

<!-- mdformat on -->

For each `[[slots.state]].schemas` file, declared protocol/tool
`[[tools]].parameters` schema, and `[provides]` `protocol:<name>@<major>`,
`imp pkg codegen` emits `export interface <SchemaName>`,
`export interface <Ns>ToolParams { readonly <tool>: <Tool>Params; }`, and
`export type <Proto>ProtocolRef = '<name>@<major>';` (pure type aliases — zero
runtime bytes and no phantom runtime binding in `.d.ts`).

**Mid-run schema evolution:** Per
[`agentic-calculus.md`](./agentic-calculus.md) §4.8, an active `ac.protocol`
snapshot is never mutated in place; `v2` publishes a new immutable snapshot with
`extends: Some(v1_id)`. Before mounting a package's `imp.frame@1` or
`imp.module@1` block for a scope, the host checks `scope.protocol_ref` against
`[slots.ui].protocol_refs`. If the scope's major version is outside
`protocol_refs` (or newer than the UI understands), the host MUST NOT silently
mis-render; it falls back to the matching Tier-1 `imp.view@1` or a generic
host-rendered `ac.move` timeline inspector showing the version-mismatch banner.

### 4.3 UI as a Human Lens & Shared Direct-Store TS SDK

A package UI is a **Human projection over `Store`**, never a client of a
bespoke backend controller. At `[HEAD]`, `8/10` plugin UIs hand-rolled separate
`/api/v1` or `agent_command` adapters (`plugins/agents/ui/agents_panel.ts`,
`plugins/diff/ui/diff_direct_store.ts`,
`plugins/flywheel/ui/flywheel_offline.ts`,
`plugins/models/ui/quota_direct_store.ts`,
`plugins/swarm/ui/channel_crud.ts`, `plugins/swarm/ui/swarm_aux.ts`,
`plugins/tasks/ui/index.ts`, `plugins/views/ui/views_types.ts`, and
`plugins/workbench/ui/direct_store.ts`, plus
`plugins/computer/ui/watch_app.ts` building `'/api' + '/v1/blobs/'`). That
duplication already produced **two live wire-drift bugs** in
`plugins/tasks/ui/index.ts`: both the `tasks.pipeline.control` branch and the
`/nudge` (`tasks.nudge`) branch emit `id: "cmd-${clientOpId}"` (hyphen instead
of `AGENT_COMMAND_ID_PREFIX = "cmd:"`), omit `"status:queued"` (required by
`AgentCommandStatus::ALL_STATUS_TAGS`), and omit the required
`AgentCommandBody` `door` and `params` envelope (spreading fields flat into
`body`), even though `plugins/tasks/src/command_handlers.rs` defines
`OP_TASKS_PIPELINE_CONTROL` and `OP_TASKS_NUDGE` against `AgentCommandBody`
(and checks `door = one_way` for `reset_breaker` and bulk `unpark_all`).

To eliminate drift permanently (`FB-6`), core `ui/` lifts **one** frame-safe,
zero-dependency Direct-Store helper module into `@imp/core/commands`
(`clients/web/core/commands.ts` `[planned]`, intentionally **outside** `clients/web/core/host/`
so it works identically over `StoreTransport` in `clients/web/core/host/store.ts`
`[HEAD]` and `FrameTransport` in `clients/web/core/transports/frame.ts` `[HEAD]`, and
stays within `doctor.sh`'s `@imp/core` gzip budget):

```ts
// clients/web/core/commands.ts [planned] — frame-safe, wraps SyncTransport / FrameTransport only.
import type { JsonObject, JsonValue } from './idb.js';
import type { SyncTransport, TransportCommitResult } from './transports/types.js';

export type CommandDoor = 'read' | 'two_way' | 'one_way';

export interface DispatchCommandRequest<P extends JsonObject = JsonObject> {
  readonly storeId: string;
  /** Namespaced command op, e.g. "race.select_winner" or "tasks.nudge". */
  readonly op: string;
  /** Explicit DoorClass matching AgentCommandBody.door [HEAD]. */
  readonly door: CommandDoor;
  /** Structured arguments matching AgentCommandBody.params [HEAD]. */
  readonly params: P;
  /** Idempotency key; generates a fresh UUIDv4 if omitted. */
  readonly clientOpId?: string;
  /** Optional assignee handle ("agent:<id>" or "role:<r>") for `assigned_to` edge. */
  readonly assignee?: string;
  /** Optional TTL / timeout matching DEFAULT_COMMAND_TIMEOUT_MS (60_000) / MAX (600_000). */
  readonly timeoutMs?: number;
  readonly expiresAtMs?: number;
}

export interface DispatchedCommand {
  /** Always `cmd:<clientOpId>` (never `cmd-`). */
  readonly commandId: `cmd:${string}`;
  readonly clientOpId: string;
  readonly commit: TransportCommitResult;
}

/**
 * Commits a canonical `agent_command` node (`id: "cmd:<clientOpId>"`,
 * `tags: ["agent_command", "status:queued"]`, `body: AgentCommandBody`) plus
 * optional `assigned_to` edge. Inside `<imp-frame>`, routes through
 * `FrameTransport.dispatch` / `frame.state('commit')`, where the host checks
 * `writes` scope and renders `<imp-confirm-gate>` for `door === 'one_way'`.
 */
export declare function dispatchCommand<P extends JsonObject>(
  transport: SyncTransport,
  req: DispatchCommandRequest<P>,
  signal: AbortSignal,
): Promise<DispatchedCommand>;

/** Subscribes via `SyncTransport.connect` until terminal status tag arrives. */
export declare function awaitCommandResult(
  transport: SyncTransport,
  storeId: string,
  commandId: `cmd:${string}`,
  signal: AbortSignal,
): Promise<{ readonly status: 'succeeded' | 'failed' | 'expired' | 'cancelled'; readonly result?: JsonValue; readonly error?: JsonObject }>;

/** Commits a typed `ac.move` node with CAS preconditions and `clientOpId`. */
export declare function commitProtocolMove<M extends string, P extends JsonObject>(
  transport: SyncTransport,
  req: {
    readonly storeId: string;
    readonly scopeId: string;
    readonly protocolRef: string;
    readonly moveKind: M;
    readonly role: string;
    readonly payload: P;
    readonly expectedScopeStateVersion: number;
    readonly clientOpId?: string;
  },
  signal: AbortSignal,
): Promise<TransportCommitResult>;
```

-   **Reads:** Package UIs read via `SyncTransport.read` and `connect` using the
    8 canonical `FRAME_READ_KINDS` (`nodes`, `node`, `edges`, `table`,
    `table_get`, `tag_counts`, `sync_meta`, `snapshot` in
    `clients/web/core/transports/frame.ts` and `clients/web/core/transports/types.d.ts`
    `[HEAD]`), or `sources.<k>.read` in `imp.view@1`
    (`plugins/views/src/validate/spec.rs` `[HEAD]`). When a protocol needs an
    expensive derived rollup (such as a dashboard or leaderboard), its
    **coordinator** materializes a bounded summary `Node` (e.g.,
    `race:summary:<scope>`) into `Store`; the UI reads that `Node` directly.
    Payloads larger than `DEFAULT_FRAME_MAX_BYTES` (`65,536` B) MUST use
    paginated `read` queries or `Store` `Blob` references (`/api/v1/blobs/*`
    fetched via capability-scoped host handles).
-   **Writes (human moves):** (a) Direct `commitProtocolMove` /
    `SyncTransport.commit` with `clientOpId` and CAS `preconditions`;
    `imp state` validates via `policy:*` + `GAP-03` + `monotonic_min_enum` `[HEAD]` and server-stamps
    `observed.{caller, is_human: true, provenance, record_time_ms}` (`GAP-08`).
    (b) Async/host-side coordinator work uses `dispatchCommand`.
-   **Cross-package UI composition (zero `/api/<other>/*` calls):** Instead of
    `flywheel/ui` fetching `/api/tasks` or `tasks/ui` calling
    `/api/flywheel/triage/`, a package UI MUST use one of three seams: (a)
    emit `frame.open` / `ui.navigate` (`?view=tasks&id=<id>`), (b) ask the host
    to mount a sibling's declared `[[ui.blocks]]` by `kind` (e.g.,
    `tasks.detail` in a drawer), or (c) read shared `ac.rosetta` or a
    `[requires]`-declared `schema:<other>.*@<major>` node listed explicitly in
    the block's `reads`.

### 4.4 Three-Tier UI Rendering Ladder & Mobile/iOS Direct-Store Fallback

Allowed rings below match `is_paradigm_allowed` and `is_declarative_paradigm`
in `plugins/services/src/blocks.rs` `[HEAD]` and `clients/web/src/mvp_pages.rs` `[HEAD]`
verbatim:

<!-- mdformat off(reason: standard GFM table rendering) -->

| Tier | Paradigm(s) | Allowed `TrustRing` (Stage-A `[HEAD]`) | `offline` Mode | JS / Origin | Web PWA | iOS ([`mobile-native.md`](./mobile-native.md)) | When to Use |
|---|---|---|---|---|---|---|---|
| **1 (Default)** | `imp.view@1` (`<= 32 KiB`, `MAX_VIEW_SPEC_BYTES`), `imp.doc@1`, `imp.markdown@1`, `a2ui@1` | All (`Ring1a`–`Ring3b`, including `tainted`) | `snapshot` / `interactive` / `online_only` | **Zero JS** (pure declarative data) | Rendered client-side by core `ui/host` | Works in **both** Zone B **and** direct-Store mode (pure `view_class` data node; zero App Store 2.5.2 risk) | Default for ~80% of protocol UIs: tables, KPIs, boards, forms, approvals, inline/glance cards, mandatory fallback |
| **2 (Interactive)** | `imp.frame@1` (`<= 256 KiB`, `MAX_FRAME_SOURCE_BYTES`), `mcp.app@2026-01-26` | **Untainted `Ring1a`–`Ring3a`** (stripped on `Ring3b` and whenever `tainted == true`) | **MUST be `online_only`** (`requires_cold_online_only`) | Opaque-origin `<imp-frame>`, nonced CSP, `clients/web/core/host/` & `clients/web/shell/` withheld | Served via `POST /api/frame` -> `GET /api/frame/{cap}` (`clients/web/src/frame.rs`, `StaticUiHost`) | Zone B via server `/api/frame/{cap}` (no native `ImpHost` bridge); **direct-Store iOS** falls back to Tier 1 | Custom visualizations, drag-and-drop, canvases, live watchers (e.g., `computer.watch`) |
| **3 (1P Escape Hatch)** | `imp.module@1` | **`Ring1a` / `Ring1b` only** (`OD-5(A)`) | `interactive` / `snapshot` / `online_only` | Same-origin ES module | Served from `/plugin-assets/<name>/<sha16>/*` (separate asset pack, **never** `include_str!` in coordinator) | Zone B (or Ed25519-signed `UiBundleManifest` in `clients/mobile/rust/src/bundle.rs` `[HEAD]`) | Shell chrome (`packages/workbench`) & latency-critical 1P views (`chat`, `diff`) only; **no new `imp.module@1` without owner sign-off** |

<!-- mdformat on -->

*Stream paradigms* (`imp.stream.pty@1`, `imp.stream.bytes@1`) remain gated by
`StageAFilter::allow_streams` (untainted `Ring1a`–`Ring3a` only,
`offline = "online_only"`). `TrustRing::Ring0` is mechanism-only and may never
declare domain `[[ui.blocks]]`.

**Mobile / iOS compliance & direct-Store fallback (`FB-8`):**

-   Downloaded package JS **never** enters iOS Zone A (the trusted native
    shell). Packages install on the user's own self-hosted server/Store, with
    no in-app third-party package storefront (Apple Guidelines 2.5.2 and 4.7).
-   Because `clients/mobile/ios/App/DirectStoreAppCoordinator.swift` `[HEAD]` connects
    directly to `imp state --http` without a server `/api/frame/{cap}` host,
    every `[slots.ui]` block with `requires_tier1_fallback = true` (default
    whenever `protocol_refs` is non-empty) MUST declare at least one Tier-1
    declarative representation (typically `imp.view@1`), seeded as a
    `view_class` node in `Store` on `imp install`. Direct-Store iOS renders
    that Tier-1 view directly from `Store` (or displays a graceful "Open in
    web host for interactive view" card for `requires_tier1_fallback = false`
    blocks such as live `computer.watch`).
-   `clients/mobile/rust/Cargo.toml` feature-gates `EmbeddedDemoServer`
    (`clients/mobile/rust/src/runtime.rs` `[HEAD]`) behind `demo`, dropping its 16
    unconditional OSS plugin dependencies from the production mobile library,
    and loads `policy:*` JSON + zero-dep UI asset packs instead of calling
    compiled-in `register_*_graph_schemas`.

### 4.5 Defense in Depth, Confused-Deputy Protection & Strict `policy:*` Overlays

#### 4.5.1 Layer 1 — Host / Browser Sandbox Gate

-   **Server-derived provenance:** `PluginProvenance` (`clients/web/src/mvp_blocks.rs`
    `[HEAD]`) derives `TrustRing`, `BrowserTrust`, `tainted`, and
    `widgets_granted` strictly from install root and `packages.lock.toml` —
    never from a field inside `package.toml` or `plugin.toml`
    (`deny_unknown_fields` rejects any self-asserted `ring` or `trust` key).
-   **Importmap & CSP withholding:** `clients/web/src/frame.rs` `[HEAD]` serves
    `<imp-frame>` with a `blob:`-free, nonced HTTP-header CSP,
    `PERMISSIONS_POLICY` (`camera=(), microphone=(), geolocation=(),
    payment=(), usb=()`), `MAX_FRAME_SOURCE_BYTES = 256 KiB`,
    `MAX_FRAME_MINT_BODY_BYTES = 320 KiB`, single-use `60 s` frame caps, and
    `is_frame_excluded_ui_asset` withholding `HOST_CORE_PREFIX`
    (`clients/web/core/host/`), `SW_CORE_ENTRY` (`clients/web/core/sw.js`),
    `FRAME_EXCLUDED_CORE_SUFFIXES` (`.host`, `.sw`, `.worker`), `clients/web/shell/`,
    `ui/shell_boot.js`, and ESM chunks.
-   **Private `MessageChannel` guard:** `FrameBridgeMsg`
    (`clients/web/core/transports/frame.ts` `[HEAD]`) enforces `FRAME_VERSION = 1`,
    `DEFAULT_FRAME_MAX_BYTES = 65_536`, `DEFAULT_FRAME_RATE = 60` msg/s,
    `DEFAULT_FRAME_BURST = 120`, prototype-key rejection, and **zero
    `frame.confirm` message type** (a frame can never approve its own action).
-   **Role intersection & taint clamping:** `CapabilityManifest`
    `reads`/`writes` are intersected with the signed-in caller's
    `PrincipalRole` (`plugins/services/src/rbac.rs` `[HEAD]`) / `PolicyRole`
    (`plugins/store/src/policy/model.rs` `[HEAD]`). On tainted surfaces,
    `clamp_tainted_manifest` and `is_taint_safe_capability` retain only
    `ui.read` and `state.read[:<scope>]`.

#### 4.5.2 Confused-Deputy Defense for `Ring2` / `Ring3a` Human Commits

Because a `Ring2` frame's `frame.state` (`method: 'commit'`) and
`frame.dispatch` execute under the **signed-in human's** session credentials, a
buggy or malicious frame MUST NOT be able to silently mint a human `approves`
edge, `endorse`/`declassify` move, or `one_way` command. The host frame bridge
MUST enforce **four** rules before forwarding any write to `Store`:

1.  **Strict namespace & `protocol_ref` write scoping:** Every `CommitOp` in
    `frame.state('commit')` MUST match an entry in the block's validated
    `writes` list and target only the package's own `<ns>` (or an `ac.move`
    whose `scope.protocol_ref` resolves to an `ac.protocol` snapshot in
    `[slots.ui].protocol_refs` owned by `<ns>`). Writes to `policy:*`,
    `ac.reclassify`, `store_members`, another package's nodes/edges/tables, or
    any `agent_command` outside the block's declared `agent_command:<ns>.<op>`
    are rejected locally with `E_CAP_DENIED` (never sent to `Store`).
2.  **Mandatory host-rendered `<imp-confirm-gate>` (Store-sourced copy only):**
    Every `door = "one_way"` `agent_command`, every `ac.move` whose registered
    tool/command spec declares `DoorClass::OneWay` / `EffectClass::OneWay` (or
    is a human-only / judge-gated move), every `endorse`/`declassify`
    request, and every `MPA` approval vote MUST pause and open a
    **host-rendered** `<imp-confirm-gate>` (`clients/web/components/confirm_gate.ts`
    `[HEAD]`) **outside** the iframe (top-layer, blocking iframe pointer
    overlay/clickjacking, requiring a fresh user gesture with `isTrusted ==
    true`). The gate MUST render the package `name` + `TrustRing` badge,
    `storeId`/`storeUid`, `op`/`moveKind`, canonical `params_sha256`, and the
    target node's title/summary **fetched directly from `Store` by the host** —
    **never** iframe-supplied display text or labels. (A frame also cannot
    downgrade a command's `door`: the host looks up the declared `door` /
    `effect_class` from the registered `ToolSpec` / command spec or `policy:*`,
    and takes `max(declared, requested)`, failing closed to `one_way` if
    unknown.)
3.  **Rate & batch cap on `two_way` commits:** Non-`one_way` `Ring2` commits
    still require explicit `writes` scope, a recent user-activation window for
    `frame.dispatch`, and `<= 1` active `<imp-confirm-gate>` prompt per frame
    (preventing prompt-flooding fatigue; excess prompts fail with `E_BUSY`).
4.  **`Ring3b` unconditionally read-only:** `Ring3b` blocks are strictly
    declarative (`is_declarative_paradigm`), `tainted = true`, and allow `0`
    commits, `0` `agent_command` dispatches, and `0` `frame.send` calls.

#### 4.5.3 Layer 2 — `Store` Physics

Even a compromised `Ring1a` `imp.module@1` cannot bypass `imp state`:
`policy:rbac`, `policy:protected_writes`, `policy:graph_schema`,
`policy:state_machine`, `policy:edge_rules` (`forbid_self_target_owner` and
controller-conflict checks), `NodePolicyRule::monotonic_min_enum` `[HEAD]`,
`GAP-03` reference/binding checks, `GAP-08` server-stamped `observed` and IFC
joins (rejecting client-forged `observed`), `GAP-09` budget bounds, `GAP-11`
redaction, `INV-AC-08` (`HITL != MPA`), and `INV-AC-13` (separation of duty) all
execute inside `imp state`.

#### 4.5.4 Layer 3 — `apply_bundle_overlay_strict` (`FB-3`) Across All 8 `policy:*` Docs

At `[HEAD]`, `apply_overlay_to_bundle` (`imp/src/store_seed.rs`) permits
`ov.replace_defaults` (wiping `PolicyProtectedWritesDoc`), overwrites global
`PolicyRbacDoc` fields (`tenancy`, `members_table`, `scope_acl_table`,
`elevations_table`, `blob_ref`, `guest_*`), and overwrites existing
`PolicyGraphSchemaDoc` node/edge entries of any kind. `state/store` replaces
it for package overlays with `apply_bundle_overlay_strict(bundle, namespace,
overlay)` `[planned]` (invoked by `imp/src/pkg/` through its
`PolicyAndStoreSeeder` trait hook so `imp/src/pkg/` stays decoupled from
`state/store`), requiring authenticated `Owner` confirmation and enforcing:

<!-- mdformat off(reason: standard GFM table rendering) -->

| `policy:*` Document (`ALL_POLICY_NODE_IDS` `[HEAD]`) | Allowed in Package Overlay (Strictly `<ns>`-Scoped) | Strictly Forbidden (`E_PKG_OVERLAY_DENIED`) |
|---|---|---|
| `policy:protected_writes` | Add tags `<ns>:*`, node ID prefixes `<ns>:`, tag prefixes `<ns>:`, tables `<ns>_*`, edge kinds `<ns>.*`, event prefixes `<ns>.` to protective sets. | `replace_defaults = true`; explicit `"enforce_leases": false` in raw JSON (checked pre-deserialization since omitted deserializes to `false`; merged monotonically via `\|=`); any entry outside `<ns>`; adding to `delegable_tag_prefixes` / `mutable_tag_prefixes` / `store_mutable_tag_prefixes` for any non-`<ns>` prefix. |
| `policy:rbac` | Add `restricted_read_tables` (`<ns>_*`), `table_rules` (`<ns>_*`), `node_kind_rules` (`<ns>.*`), `node_id_prefix_rules` (`<ns>:`), `event_rules` (`<ns>.*`), narrowing-only `scope_acl_rules` for `<ns>`. | Mutating `tenancy`, `members_table`, `scope_acl_table`, `scope_acl_node_prefix`, `scope_tag_prefix`, `scope_body_fields`, `scope_node_id_prefix`, `scope_parent_edge_kind`, `scope_parent_body_field`, `scope_acl_manage_party`, `elevations_table`, `elevations_node_prefix`, `acl_tables`, `acl_manage_elevation`, `revoked_tags`, `blob_ref`, `guest_allow_read_own_node`, or any `guest_*_allow_*` list. |
| `policy:graph_schema` | Add new node kinds `<ns>.*`, edge kinds `<ns>.*`, and `isolated_edge_kinds` `<ns>.*`. | Overwriting an existing node/edge kind owned by core or another package; explicit `false` in raw JSON for global `enforce_registered_schemas` or `require_non_empty_edge_kinds` (merged monotonically via `\|=`); any kind outside `<ns>.*`. |
| `policy:table_rules` | Add rules for tables `<ns>_*` (never `is_reserved_core_table`). | Modifying or shadowing any non-`<ns>_*` table rule. |
| `policy:tag_rules` | Add rules targeting tags `<ns>:*`. | Any rule matching non-`<ns>:*` tags or wildcards. |
| `policy:node_rules` | Add rules targeting node kinds `<ns>.*` or ID prefix `<ns>:`. | Any rule matching non-`<ns>` kinds/IDs or global defaults. |
| `policy:edge_rules` | Add rules targeting edge kinds `<ns>.*`. | Any rule matching canonical shared edges or non-`<ns>.*` edges. |
| `policy:state_machine` | Add state machines where `kind` is `<ns>.*` and `tag_prefix` is `<ns>:` (or `status:` scoped strictly to `kind = <ns>.*`). | Extending `allowed_values` or mutating any existing machine owned by core or another package. |

<!-- mdformat on -->

**Deterministic recomposition:** `imp/src/pkg/` never patches `policy:*` irreversibly
in place. The effective `PolicyDocBundle` is always recomputed as a pure
function: `base_policy` folded with (1) the retained read-only/deprecated
schema stubs persisted in `packages/.generated/deprecated_schemas.json` unioned
with any existing deprecated schema stubs already stored in
`policy:graph_schema` (so uninstalling `alpha` and later installing `gamma` —
even from another host or after clearing `.generated/` — never wipes
`alpha`'s retained historical schemas), and (2) every enabled package's
verified overlay read from its declared `[slots.protocol].policy_overlay` path
(`packages/<name>/<policy_overlay>`, not a hardcoded filename) in
**lexicographic `namespace` order**, then committed atomically with
`Precondition::NodeVersion` CAS on each modified `policy:*` node. Because
namespaces are `_`-prefix-free (§3.2) and overlays are strictly disjoint by
`namespace`, composition is commutative and uninstall cleanly removes `<name>`'s
active contribution (see §5.2 for live-node deprecation handling; re-installing
`<name>` supersedes its own deprecated stub only with `Owner` approval).

### 4.6 Exact Remediation of All Eight `[HEAD]` Seams (`FB-1`–`FB-8`)

<!-- mdformat off(reason: standard GFM table rendering) -->

| ID | `[HEAD]` Seam (Path & Symbol) | Exact Gap at `[HEAD]` | Normative Fix (`[planned]`) | Wave |
|---|---|---|---|---|
| **`FB-1`** | `clients/web/src/static_host.rs` (`handle_mvp_plugins`, `build_mvp_plugins_json`) | `handle_mvp_plugins` reads `mvp_plugins.json`, which has **0 producers** in the repo. Fallback `build_mvp_plugins_json` scans only `embedded` keys, hardcodes `trust: "first-party"`, `ring: "ring1a"`, `omnibox: false`, `blocks: []`, `attachmentSources: []`, and omits `pages`, `views`, `commands`, `shortcuts`, and external `Ring2`/`Ring3` packages. | `imp::pkg::emit_mvp_plugins_json` invokes `clients/web/manifest` Stage-A logic via the `UiManifestValidator` hook wired in `imp/` (`filter_blocks_stage_a`, `parse_plugin_pages_checked`, 3-pass page/alias/slash collision resolution from `clients/web/src/mvp_pages.rs`, shortcuts from `clients/web/src/mvp_shortcuts.rs`) at build time and on every `imp install`/`uninstall`/`pkg enable`/`disable`. Stamps every external package strictly `sandboxed` (`ring2`/`ring3a`/`ring3b`); `StaticUiHost` rejects any `ui_dir` entry claiming `ring1a`/`ring1b` unless present in the compiled-in embedded manifest. | `W3` |
| **`FB-2`** | `imp/src/cli/plugin_share.rs` (`BundleManifest`, `BundleKind`), `imp/src/cli/plugin_share/install.rs` (`collect_bundle_asset_moves`) | v1 supports only `plugin, skill, layout, theme, widget, session, config, mixed`; scatters assets across 6 sibling dirs under `plugins_data_dir()`; no `protocol/`, `policy_overlay`, `views/`, `[requires]`, or multi-slot `plugin.toml`s; does not seed `Store` or refresh `mvp_plugins.json`. | Define `package.toml` + `SealedBundleV2` (`schema_version = 2`, `BundleKind::Package`, 6 slots, `[provides]`/`[requires]`) in `core::pkg` and implement the installer in `imp/src/pkg/`. Install atomically into `~/.config/impromptu/packages/<name>/` (resolving `ui/` paths relative to package root), disclose per-slot capabilities, seed `ac.protocol` snapshot & `view_class` nodes, update `packages.lock.toml`, and rebuild `mvp_plugins.json`. | `W3` |
| **`FB-3`** | `imp/src/store_seed.rs` (`apply_overlay_to_bundle`, `PolicyDocBundle`) | Allows `ov.replace_defaults`, overwrites global `PolicyRbacDoc` fields and existing `PolicyGraphSchemaDoc` entries, and lacks namespace ownership or uninstall recomposition. | Add `apply_bundle_overlay_strict` (§4.5.4) with `Owner` auth, namespace confinement, narrowing-only checks, and deterministic lexicographic CAS recomposition on install/disable/uninstall. | `W3` |
| **`FB-4`** | `core/src/plugin/manifest.rs` (`PluginManifest`), `core/src/contracts.rs` (`PluginGroupKind`) | Single `cmd`, single flat `capabilities`; `PluginGroupKind` is `Capability/Policy/Adapter/Observer` (not the 6 slots); `core/src/` has only `3` L headroom (`16,847 / 16,850`). | Keep `plugin.toml` single-slot (1 `plugin.toml` per executable slot), group slots in `package.toml` (`core::pkg::SlotKind`), and parse optional `slot = "ui"\|"protocol"\|"tool"\|"skill"\|"state"\|"agent"` in `ManifestArchMeta` (`plugins/services/src/contracts/arch.rs` `[HEAD]`) for standalone/migrating `plugin.toml`s (moving `core/src/` I/O out to `imp/src/runtime/` in `W2`–`W4`). | `W0` / `W3` |
| **`FB-5`** | `clients/web/src/views_render.rs`, `plugins/flywheel/ui/views/flywheel.view.json` | `views_render.rs` hardcodes `rpc.endpoint` strictly to `/api/flywheel/dashboard`, `/api/flywheel/health`, and `/api/flywheel/triage`, silently skipping all others. `flywheel.view.json` uses `rpc.endpoint` instead of `read`. | Standardize `imp.view@1` on `sources.<k>.read` (`plugins/views/src/validate/spec.rs` `[HEAD]`) + coordinator-materialized summary nodes + `agent_command` actions; run `ViewSpec` compilation client-side for `StaticUiHost`; reject `rpc.endpoint` in packages and retire the 3 hardcoded paths. | `W3` |
| **`FB-6`** | 8 plugin UI adapters, `plugins/tasks/ui/index.ts`, `plugins/workbench/ui/aux_views.ts` (`runComputerDirect`) | 8/10 plugin UIs duplicate Direct-Store adapters; `tasks/ui/index.ts` has 2 live `cmd-${clientOpId}` drift sites (`tasks.pipeline.control` and `tasks.nudge`, missing `cmd:`, `status:queued`, `door`, and `params`); `aux_views.ts` hardcodes `runComputerDirect` and `/api/computer/${p}`. | Fix both `tasks/ui/index.ts` sites immediately in `W1`. In `W3`, ship `@imp/core/commands` (`dispatchCommand`, `awaitCommandResult`, `commitProtocolMove`, §4.3), delete the 8 duplicate adapters, and replace `aux_views.ts`'s `computer` branch with generic `frame.dispatch` -> `agent_command`. | `W1` / `W3` |
| **`FB-7`** | `plugins/*/src` (`143` `include_*!`), `clients/web/core/transports/frame.ts`, `clients/web/src/frame.rs` | 10 Rust crates bake UI via `143` `include_str!`/`include_bytes!`; `frame.state('commit')` needs namespace-scoped `writes` + host `<imp-confirm-gate>` for `one_way` moves; `64 KiB` frame message / `256 KiB` frame doc caps. | Move 1P package `ui/dist/` into zero-dep asset packs (mirroring `clients/web/embedded_assets/`) or `packages/<name>/ui/`; enforce §3.6 scope rules (`<ns>:*` / `agent_command:<ns>:*` for `Ring1a`/`Ring1b`, concrete scopes for `Ring2`/`Ring3a`) + §4.5.2 host `<imp-confirm-gate>`; use paginated `read` + `/api/v1/blobs/*` for `> 64 KiB` payloads. | `W3` |
| **`FB-8`** | `clients/mobile/rust/Cargo.toml`, `clients/mobile/rust/src/runtime.rs` (`EmbeddedDemoServer`), `clients/mobile/ios/App/DirectStoreAppCoordinator.swift` | `clients/mobile/rust` unconditionally links 16 OSS plugins (incl. `flywheel`, `swarm`, `rusqlite`) for demo/seed/assets/schemas; direct-Store iOS has no `/api/frame/{cap}` host. | Feature-gate `EmbeddedDemoServer` behind `demo`; load `policy:*` JSON + zero-dep UI asset packs; enforce Tier-1 `imp.view@1` fallback (`requires_tier1_fallback = true`) on direct-Store iOS (§4.4). | `W3` |

<!-- mdformat on -->

--------------------------------------------------------------------------------

## 5. Authoring & Lifecycle DX

### 5.1 CLI Surface: `imp state` / `ui` / `agent` / `pkg`

> **Shipped CLI (2026-12-30):** Superseded by the 10-command `imp` grammar in
> `imp/src/cli/mod.rs` (`Lifecycle`: `up`, `down`, `status`, `upgrade`;
> `Services`: `state`, `ui`, `agent`; `Configure`: `pair`, `secret`, `pkg`).
> Top-level `imp install`, `imp uninstall`, `imp store`, `imp plugin`,
> `imp init`, and `imp doctor` are removed (`imp inspect` remains a hidden
> diagnostic command). Use
> `imp pkg install` / `imp pkg uninstall` (`--state-url` was removed: it never
> changed a State server), `imp pkg check` (replacing `imp pkg validate`),
> `imp pkg check --lock` (replacing `imp pkg verify`), `imp pkg setup` (for
> `[setup]` readiness and actions), `imp up` (for workspace bootstrap), and
> `imp status --check` (for diagnostics). The prose and table below preserve the
> original 2026-12-27 proposal for historical context.

The top-level CLI maps 1:1 onto the architecture: **`imp state`** (externalized
`Store` + `events` server; **`imp store`** kept as a compatibility alias),
**`imp ui`** (bare UI host shell + mounted package views), **`imp agent`** (run
an agent process — `packages/agent` by default, speaking `packages/swarm`, where
1 agent = Solo), and **`imp pkg`** (package lifecycle and authoring), plus
lightweight utilities (**`imp init`**, **`imp status`**, **`imp inspect`**).
**`imp pkg install` and `imp pkg uninstall` are permanent subcommands**, and
top-level **`imp install` and `imp uninstall` are permanent first-class
aliases** for them (never deprecated or removed).

**Collision check against `EngineCommand` (`imp/src/cli/mod.rs` `[HEAD]`):**
The 15 existing top-level variants are `run` (alias `spawn`), `emit`, `serve`,
`repl`, `store`, `agent`, `ui`, `plugin`, `inspect`, `setup`, `pair`, `secret`,
`doctor`, `upgrade`, and `flywheel`. **`state`, `install`, `uninstall`, `pkg`,
`init`, and `status` all have zero collisions** with any existing top-level
variant or alias (`imp ui state`, `imp setup init`, and `imp plugin status` are
nested subcommands).

<!-- mdformat off(reason: standard GFM table rendering) -->

| Command (`[planned]`) | Purpose | Key Flags | Replaces (`PluginCommand` `[HEAD]`) |
|---|---|---|---|
| **`imp pkg install <source>`** *(permanent alias: **`imp install`**)* | Install or upgrade a package from a `.tar.gz`, local dir, Git URL (`github:owner/repo`), or configured registry name into `~/.config/impromptu/packages/<name>/`. Resolves `[requires]` and prompts for missing providers. | `--yes`, `--local` (`Ring3a` operator dir), `--link` (dev-mode watch, `Ring3a`), `--sha256 <hex>`, `--with <pkg>`, `--no-deps` (install disabled), `--slots <csv>`, `--store <url>`, `--replace-builtin`, `--dry-run`, `--json` | `imp plugin add` |
| **`imp pkg uninstall <name>`** *(permanent alias: **`imp uninstall`**)* | Atomically unmount and delete `~/.config/impromptu/packages/<name>/`, update `packages.lock.toml` & `mvp_plugins.json`, recompose `policy:*`, and retain immutable `ac.protocol` nodes. | `--yes`, `--cascade` (disable reverse dependents), `--force`, `--store <url>`, `--keep-policy-readonly`, `--dry-run`, `--json` | `imp plugin remove` |
| **`imp pkg init <name>`** | Idempotently scaffold a validated package directory (`package.toml`, chosen slot stubs, `tests/`, `<pkg>/verifiers/verify.sh`). | `--slots ui,protocol,tool,skill,state,agent`, `--namespace <ns>`, `--ui-tier view\|frame`, `--dir <path>`, `--from-v1 <path>` | `imp plugin init` + `skills/create-plugin/scripts/scaffold.py` |
| **`imp pkg validate [path]`** | Validate `package.toml`, all 6 slot sub-manifests, `PROTOCOL.md` size/digest, `*.schema.json` (§4.2 bounds), `policy_overlay` (strict), `*.view.json`, `[[ui.blocks]]`/`[[ui.pages]]`, `[provides]`/`[requires]`, and `.d.ts` freshness. | `--all`, `--strict`, `--ring ring1a\|ring2\|ring3a\|ring3b` (default `ring2`), `--live` (spawn out-of-process slots to check `tools/list` & `MethodSpec`), `--json` | `imp plugin check` |
| **`imp pkg codegen [path]`** | Deterministically emit `ui/types.gen.d.ts` from `[[slots.state]].schemas` and declared `[[tools]].parameters` (zero npm deps). | `--check` (exit non-zero on diff, `E_PKG_CODEGEN_STALE`), `--out <path>`, `--all` | *(new)* |
| **`imp pkg pack [path]`** | Run `validate --strict`, emit sealed `imp-bundle.toml` (`package_sha256` + sorted `[[files]]`), and write a reproducible `.tar.gz`. | `-o <file.tar.gz>`, `--target <triple\|any>`, `--include-tests`, `--reproducible` (`created_at_ms = 0`, honors `SOURCE_DATE_EPOCH`) | `imp plugin share` |
| **`imp pkg list`** | List installed packages, compiled-in `Ring1a`/`Ring1b` packages, and bare drop-ins with version, `TrustRing`, per-slot state, `[provides]`, and `[requires]` status. | `--slots`, `--providers`, `--json` | `imp plugin list` |
| **`imp pkg enable <target>`** | Enable a whole package (`race`) or a single slot (`race/ui`, `race/tool/bench`) with `[requires]` preflight and `mvp_plugins.json` refresh. | `--with-connected` (alias `--cascade`), `--yes`, `--dry-run`, `--json` | `imp plugin enable` |
| **`imp pkg disable <target>`** | Disable a whole package (`race`) or a single slot (`race/ui`, `race/protocol`) without deleting its folder; checks reverse `[requires]`. | `--with-connected` (alias `--cascade`), `--yes`, `--dry-run`, `--json` | `imp plugin disable` |
| **`imp pkg status [target]`** & **`imp pkg setup <target>`** | Report/complete declarative `[setup]` readiness (`ready`, `needs_binary`, `outdated`, `needs_auth`, `needs_secret`, `error`) per slot ([`plugin-setup.md`](./plugin-setup.md)). | `--json` (same flags as `PluginSetupCliArgs` `[HEAD]`) | `imp plugin status` / `imp plugin setup` |
| **`imp pkg update [name]`** & **`imp pkg verify [name]`** | Update Git/registry-installed package(s) (re-prompting on any capability/overlay delta); verify installed disk bytes against `packages.lock.toml`. | `--yes`, `--dry-run`, `--json` | `imp plugin update` / `imp plugin sync` |

<!-- mdformat on -->

*Permanent vs. transitional aliases:* Both `imp pkg {install, uninstall}` and
top-level `imp {install, uninstall}` are **permanent** (zero deprecation
notice), and `imp store` stays a compatibility alias for `imp state`. During
`W3`–`W4`, legacy `imp plugin {add, remove, share, check, init, list, enable,
disable, status, setup, update, sync}` forwards with a one-line deprecation
notice on stderr (and `imp plugin {test, schema, sync-manifest}` move under
`imp pkg`); in `W5`, only the deprecated `imp plugin` alias is deleted once
callers and docs migrate. Note that `imp install --yes` **never** bypasses
`Owner` authentication for a `policy_overlay` and **never** runs
`DoorClass::OneWay` `[setup]` install recipes automatically (those remain
explicit via `imp pkg setup`).

### 5.2 Atomic Install, Upgrade & Uninstall State Machine

All lifecycle operations are **idempotent** (re-installing the exact same
`package_sha256` is a clean no-op exit `0`; uninstalling an absent package
exits cleanly with a diagnostic, or `0` with `--if-present`) and serialize
under an advisory lockfile (`packages/.lock`).

**`imp install <source>` (7 steps, rollback-safe):**

1.  **Stage & verify archive:** Extract (or copy without symlinks, via
    `extract_tar_gz_verified` / `copy_verified_dir_no_symlinks` `[HEAD]`) into
    `packages/.staging/<name>-<nonce>/` on the **same filesystem** as
    `packages/`. Verify `SealedBundleV2` (if present), `package_sha256`,
    optional `--sha256` pin, `target` triple, and 1:1 `[[files]]` bijection.
2.  **Parse & validate:** Run full `imp pkg validate` against the derived
    `TrustRing` (`Ring2` default, `Ring3a` for `--local`/`--link`). Check
    reserved names, `namespace` uniqueness and `_`-prefix-freedom (§3.2),
    `PluginSpec::name` uniqueness, and built-in shadowing.
3.  **Resolve `[requires]`:** Check all non-optional requirements against core
    + enabled packages (rejecting cycles with `E_PKG_DEP_CYCLE`). Collect any
    missing providers (using `default_provider` hints or `--with`).
4.  **Disclose & confirm once:** Print a single structured **per-slot**
    disclosure: `TrustRing`, `package_sha256`, each slot's `cmd` +
    `[capabilities]` + `reads`/`writes` + tool `DoorClass` counts, any
    `[requires]` providers to co-install, and (if `policy_overlay` is present) the exact diff of
    `policy_overlay` across `ALL_POLICY_NODE_IDS`. Prompt `[y/N]` (requiring
    `Owner` credentials if `policy_overlay` is present). On upgrade, highlight
    only **added/widened** capabilities (and require re-confirmation even if
    previously installed).
5.  **Seed `Store` (CAS, idempotent):** (a) If `[slots.protocol]` is present,
    commit its immutable `ac.protocol` `ProtocolSnapshot` node (skipping if the
    identical content-addressed `ac_proto:sha256:<hex>` node already exists).
    (b) If `policy_overlay` is present, compute the new
    `PolicyDocBundle` via `apply_bundle_overlay_strict` and commit modified
    `policy:*` docs atomically with `Precondition::NodeVersion` CAS. (c) Seed
    or CAS-update `view_class` node(s) for each `imp.view@1` spec. If `5(c)`
    fails after `5(b)` succeeded, recompose `policy:*` back to the prior
    overlay set via CAS (matching step 6; immutable content-addressed
    `ac.protocol` nodes from `5(a)` stay harmlessly unreferenced per
    `INV-AC-03`). On any `Store` write failure, delete
    `.staging/<name>-<nonce>/` and abort with zero local state changed.
6.  **Atomic filesystem swap:** On upgrade, `rename(2)` existing
    `packages/<name>/` to `packages/.staging/<name>-prev-<nonce>/`. Then
    `rename(2)` `packages/.staging/<name>-<nonce>/` to `packages/<name>/`.
    Atomically write (temp + `fsync` + `rename`) `packages.lock.toml`,
    `packages/.generated/mvp_plugins.json`, and per-slot entries in
    `config.toml` (via `toml_edit`, preserving user comments). If any local
    write fails, restore `-prev-` (or remove `packages/<name>/`) and recompose
    `policy:*` back to the prior overlay set.
7.  **Mount & clean up:** Signal `PluginReloadHandle`
    (`core/src/plugin/reload.rs` `[HEAD]`) to start enabled executable slots
    and refresh `StaticUiHost`'s `ui_version`. Delete `-prev-`.

**`imp uninstall <name>` (5 steps, single-folder delete):**

1.  **Preflight:** Verify `<name>` is not the sole enabled provider of another
    enabled package's non-optional `[requires]` (else `E_PKG_REQUIRED_BY`,
    unless `--cascade` or `--force`). If `<name>` is overlay-bearing
    (`has_policy_overlay = true`), require authenticated `Owner` credentials
    up front (else fail `E_PKG_OVERLAY_DENIED`, matching `INV-PKG-13`'s
    `is_owner` gate).
2.  **Stop executable slots:** Gracefully stop `coordinator`, `tool/*`,
    `state/*`, and `agent/*` subprocesses owned by `<name>` (releasing held
    `agent_command` leases; emitting `host.availability = 'disabled'` to any
    open `<imp-frame>`).
3.  **Recompose `Store` metadata (non-destructive to history):**
    -   **Retain** all immutable `ac.protocol` nodes in `Store` (preserving
        `INV-AC-03` so historical `ac.move` and `ac.rosetta` lineage stays
        permanently self-describing).
    -   If overlay-bearing (authenticated `Owner` required), remove `<name>`'s
        `policy_overlay` and deterministically recompose `policy:*` from
        `base_policy`, retained deprecated stubs, and the remaining enabled
        packages' declared `[slots.protocol].policy_overlay` files via
        `Precondition::NodeVersion` CAS. If live `<ns>.*` nodes still exist in
        `Store` and `enforce_registered_schemas` is enabled, keep those
        `<ns>.*` node/edge schemas marked **read-only / deprecated** (denying
        new writes while preserving reads of historical records), persist those
        stubs in both `policy:graph_schema` and
        `packages/.generated/deprecated_schemas.json` (so subsequent installs
        never wipe them), and print a clear notice, instead of breaking
        strict-schema validation.
    -   Archive/soft-disable `<name>`'s `view_class` nodes (never deleting user
        data nodes or `ac.move` records).
    -   If any `Store` CAS write fails, **abort before steps 4–5** (restarting
        any slots stopped in step 2 and leaving `packages/<name>/`,
        `packages.lock.toml`, and `policy:*` consistent so disk and `Store`
        never diverge).
4.  **Update host indexes:** Atomically remove `<name>` from `config.toml` and
    `packages.lock.toml`, and regenerate `packages/.generated/mvp_plugins.json`
    (advancing `ui_version`).
5.  **Atomic directory delete:** `rename(2)` `packages/<name>/` to
    `packages/.staging/<name>-trash-<nonce>/`, then `remove_dir_all` it. Zero
    files remain anywhere else under `~/.config/impromptu/`. (On startup,
    `imp/src/pkg/` sweeps any leftover `.staging/*` directories older than an active
    lock, guaranteeing crash-safe recovery.)

### 5.3 Per-Slot Toggles & `config.toml` Layout

Operators toggle packages, individual slots, and default contract providers in
`~/.config/impromptu/config.toml` without touching `packages/<name>/`:

```toml
# ~/.config/impromptu/config.toml [planned]
[packages.providers]
store = "store"              # swap to "postgres-store" or any contract:store@1 package
agent_runtime = "agent"      # swap to "claude", "codex", or "acp" with 0 consumer edits
compactor = "agent"          # swap to any installed contract:compactor@1 package
protocol = "swarm"           # sole default protocol (Solo = Swarm of 1)
diff_provider = "git"        # swap to any installed contract:diff_provider@1 package
ui_shell = "workbench"       # omit/unset when running zero-package bare host shell

[packages.race]
enabled = true

[packages.race.slots]
ui = false                   # run `race` headless (CLI + LLM agents only)
protocol = true
"tool/bench" = true          # reusable by any other protocol
"skill/race" = true
"state/schemas" = true
```

At mount time, `imp/src/pkg/` compiles `[packages.<name>]` + `[packages.<name>.slots]`
into in-memory `PluginSpec` and `PluginPolicyConfig` entries (via
`load_spec_from_path_with_overlay` and `filter_spec` in
`core/src/plugin/manifest_parse.rs` and `core/src/plugin/prepare.rs` `[HEAD]`),
requiring **zero** edits to `core::plugin::PluginsConfig`. Disabling a slot
never disables its sibling slots unless a `[requires]` constraint or
`--cascade` applies (e.g., disabling `race/protocol` keeps `race/tool/bench`
usable, and transitions `race/ui`'s coordinator status to
`host.availability = 'disabled'`).

### 5.4 Deterministic Packing, `package_sha256`, and `packages.lock.toml`

`imp pkg pack` produces **byte-reproducible** archives when `--reproducible`
(or `SOURCE_DATE_EPOCH`) is set:

-   Files are sorted lexicographically by normalized UTF-8 POSIX relative path
    (excluding `imp-bundle.toml`, `.git/`, `target/`, `node_modules/`, and
    `tests/`/`verifiers/` unless `--include-tests`).
-   ustar headers normalize `uid = 0`, `gid = 0`, `uname = ""`, `gname = ""`,
    `mtime = created_at_ms / 1000`, and `mode = 0o755` (if `executable`) or
    `0o644` (otherwise); gzip header `mtime = 0`, `os = 255`.
-   `package_sha256` is the lowercase 64-hex SHA-256 of the UTF-8 concatenation
    of one line per sorted `BundleFileEntry`:
    `<sha256>  <exec:0|1>  <bytes>  <path>\n` (prefixed with domain separator
    `imp-pkg-v2\n`). Because `imp/src/pkg/` rejects all control characters
    (`c.is_control()`, including `\n` and `\r`, §3.9) in `<path>`, the framing
    is strictly injective; and because `package.toml` is inside `[[files]]`,
    changing a single byte of `package.toml`, a file's contents, its path, or
    its executable bit changes `package_sha256`.

```toml
# ~/.config/impromptu/packages.lock.toml [planned] — managed exclusively by imp/src/pkg/
schema_version = 1

[[package]]
name = "race"
version = "1.0.0"
namespace = "race"
ring = "ring2"
source = "archive:race-1.0.0.tar.gz"
target = "x86_64-unknown-linux-gnu"
package_sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
installed_at_ms = 1798383000000
provides = ["protocol:race@1", "schema:race.summary@1"]
protocol_snapshot_ids = ["ac_proto:sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210"]
has_policy_overlay = false

[package.resolved_requires]
"contract:agent_runtime@1" = "agent"
"contract:diff_provider@1" = "git"
```

At boot (and on `imp pkg verify`), `imp/src/pkg/` walks every non-`--link`
`Ring2` package directory, verifies **every** file in `[[files]]` (including
`package.toml`, `SKILL.md`, `policy_overlay`, `PROTOCOL.md`, `*.schema.json`,
executables, and UI files) plus its executable bit and byte count, rejects any
missing or unexpected extra file (1:1 bijection, excluding only
`imp-bundle.toml`), and recomputes `package_sha256` against
`packages.lock.toml`. Any mismatch fails closed (`E_PKG_DIGEST_MISMATCH`): the
tampered package is **not** mounted, its `cmd` is never spawned, and
`imp doctor` surfaces the exact offending path. (Optional cryptographic
Ed25519 publisher signatures layered on top of `package_sha256` are tracked in
`OD-PKG-04`.)

### 5.5 Independent Hot-Reload Semantics (Zero Full Rebuild)

<!-- mdformat off(reason: standard GFM table rendering) -->

| Changed Artifact | Reload Path | Affected Boundary | What Stays Live |
|---|---|---|---|
| **UI JS / CSS (`[slots.ui]`)** | Recomputes 16-hex asset digest `/plugin-assets/<ns>/<sha16>/*` and `ui_version` in `mvp_plugins.json`; PWA swaps `ver:<uiVersion>` SW cache; iOS Zone B stages atomically with `10 s` churn debounce ([`mobile-native.md`](./mobile-native.md)). | Only that package's UI assets & open frame. | `imp state`, `imp agent`, coordinator, tools, and all other packages. |
| **`imp.view@1` (`*.view.json`)** | Validates via `validate_view_spec`, CAS-updates `view_class` node in `Store`; SSE delta re-renders open views live. | Only open instances of that `view_class`. | Zero binary restart, zero JS/SW asset reload. |
| **`PROTOCOL.md` (`ac.protocol` snapshot)** | Validates `<= 16,384` B & digest, publishes immutable `v2` snapshot (`extends: Some(v1_id)`). New scopes use `v2`; active scopes finish on `v1` or migrate via successor scope ([`agentic-calculus.md`](./agentic-calculus.md) §4.8). | New scopes only (active `system[1]` stays byte-identical, `INV-AC-14`). | All active scopes, KV caches, and running processes. |
| **Out-of-process slot `cmd` (`protocol`/`tool`/`state`/`agent`)** | `PluginReloadHandle` / `config/reload` (`core/src/plugin/reload.rs` `[HEAD]`, moving to `imp/src/runtime/`) restarts **only** that slot's subprocess after draining in-flight calls (bounded timeout). | That single slot PID. | UI stays live (receives `host.availability`: `starting` -> `ready`), sibling slots stay up, `imp state` untouched. |
| **`SKILL.md` (`[[slots.skill]]`)** | `packages/skills` watcher re-validates frontmatter + `SkillGuards` and swaps the registry entry on the next turn/scope boundary (never mutating a frozen mid-epoch `system[1]`). | Next turn/scope prompt hydration. | All processes, UI, and active `Store` state. |

<!-- mdformat on -->

*Note on `Ring2` hot-reload:* In-place filesystem watch hot-reload applies only
to `Ring3a` `--link` dev packages and bare drop-ins. `Ring2` packages reload
strictly through an atomic `imp install` / `imp pkg update` that updates
`packages.lock.toml` (so an unexpected disk edit cannot silently execute).

### 5.6 Authoring Workflow & Migrating `create-plugin` -> `create-package`

Typical end-to-end authoring loop for a new package:

```bash
imp pkg init race --slots protocol,ui,tool,skill,state --ui-tier frame
# Edit protocol/PROTOCOL.md, protocol/coordinator/, and state/schemas/summary.schema.json
imp pkg codegen ./race                 # writes ui/types.gen.d.ts (0 npm deps)
# Edit ui/race.view.json, ui/board.ts (compile to ui/dist/board.js), tool/bench/, skill/race/SKILL.md
imp pkg check ./race --strict --live
./race/verifiers/verify.sh
imp pkg pack ./race --reproducible -o race-1.0.0.tar.gz
imp pkg install ./race-1.0.0.tar.gz    # or `imp pkg install --link ./race` during local dev
```

**Migrating `skills/create-plugin` -> `skills/create-package`:**

-   At `[HEAD]`, `skills/create-plugin/SKILL.md` wraps
    `skills/create-plugin/scripts/scaffold.py` (Python 3) and
    `skills/create-plugin/templates/` with three flavors (`asset`, `oop`,
    `inproc`) and states the legacy two-tier `core/` + `plugins/` rule.
-   In `W3`, `imp pkg init` (implemented in Rust inside `imp/src/pkg/`, reusing the
    exact same `PackageManifest` types and validators so generated scaffolds
    can **never** drift from `imp pkg validate`) replaces `scaffold.py`.
-   Add `skills/create-package/SKILL.md` `[planned]` guiding authors to pick
    the lightest subset of the 6 slots (defaulting to bare drop-in for a single
    `SKILL.md`/`PROTOCOL.md`, `imp.view@1` before `imp.frame@1`, and
    `[requires]` contracts instead of sibling imports), wired to `imp pkg init`,
    `imp pkg codegen`, `imp pkg validate --strict`, and mandatory
    `tests/` + `<pkg>/verifiers/verify.sh`.
-   Update `skills/hacking-impromptu/SKILL.md` and `skills/README.md` to point
    to `create-package`; keep `skills/create-plugin/SKILL.md` as a thin
    deprecation alias during `W3`–`W4` and delete it (along with `scaffold.py`)
    in `W5`.

--------------------------------------------------------------------------------

## 6. Unbundling Today's 34 OSS Plugins

### 6.1 Baseline Inventory & Disposition Tally

At the 2026-12-27 `[HEAD]` snapshot, all 34 open-source directories under
`plugins/*` (`1:1` `Cargo.toml` + `plugin.toml`, zero missed directories) total
`623` non-test Rust files / `721,110` L and `117` non-test TypeScript files /
`225,678` L. Half (`17/34`, `50.0%`) need **zero crate splits**; another `6/34`
stay together as single cohesive packages with decoupled slot seams; only
`11/34` require targeted extraction or splitting (with the top 5 representing
`340,045 / 721,110` L, `47.2%` of all OSS plugin Rust).

<!-- mdformat off(reason: standard GFM table rendering) -->

| Disposition | OSS Count | Share | Action |
|---|---:|---:|---|
| **Clean — keep untouched** | 7 | `20.6%` | Zero crate split; no spurious edges outside baseline ABI (`compaction`, `feedback`, `git`, `github`, `mcp`, `postgres_store`, `workspace`). |
| **Clean — minor edge trim** | 10 | `29.4%` | Keep as 1 crate; drop 1–2 tiny accidental deps or adjust manifest metadata (`acp`, `claude`, `codex`, `codemode`, `cron`, `fs`, `gemini`, `net`, `skills`, `store_http`). |
| **Mixed-bag — cohesive package** | 6 | `17.6%` | Keep as 1 installable package; detach `include_str!` UI assets, switch to `state/events`, and replace bespoke `/api/*` (`computer`, `diff`, `speech2text`, `tasks`, `views`, `workbench`). |
| **Mixed-bag — unbundle / split** | 11 | `32.4%` | Extract thin core leaf or split unrelated slots: 2 foundation (`store`, `turn`), 5 top-leverage (`agents`, `services`, `swarm`, `flywheel`, `tape`), 4 secondary (`knowledge`, `models`, `shell`, `telemetry`). |
| **Total** | **34** | **`100.0%`** | **Pure traits/wire types lift into `core/src/{state,agent,protocol,tool,pkg}/`, headless UI validators lift into `clients/web/manifest`, host-setup wiring moves into `imp/`, and ALL runtime implementations ship as equal-peer `packages/*` (zero sibling code imports).** |

<!-- mdformat on -->

*Non-plugin Cargo crates at `[HEAD]` (6 workspace members + 2 standalone = 43
total `Cargo.toml` files including root workspace):* `core/` (`29f / 16,847` L,
`0` plugin deps), `imp/` (`56f / 33,326` L, `31/34` direct plugin deps — omits
only `git`, `speech2text`, `views`), `imp/tests/common/` (`2f / 795` L, `1`
dep: `turn`), `tools/eval/` (`9f / 6,680` L, `2` deps: `compaction`, `turn`), `ui/`
(`97f / 152,347` L, `10/34` direct plugin deps: `feedback`, `models`,
`services`, `skills`, `store`, `swarm[f=store]`, `tape`, `tasks`, `telemetry`,
`turn`; `tools/verify/arch_ratchet.toml` baseline `ui_plugin_dep_count = 11`),
`clients/web/embedded_assets/` (`1f / 40` L, `0` deps), standalone `clients/mobile/rust/`
(`6f / 3,799` L, `16/34` direct plugin deps), and standalone
`clients/mobile/push-relay/` (`12f / 3,987` L, `0` deps). Note that
`plugins/{computer,diff,git}` are
workspace members via `"plugins/*"` in `Cargo.toml` while omitted from
`[workspace.dependencies]`.

### 6.2 Complete 34-Plugin OSS Disposition Table (Mapped to Core & the 6 Slots)

**Direct Intra Deps** lists exact `[dependencies]` from
`plugins/<name>/Cargo.toml` `[HEAD]` with the `impromptu_` prefix dropped
(`core` is present on all `34/34`; `[opt]` = optional, `[f=...]` = enabled
feature). **Target Slots** uses the six canonical singular slot names (`ui`,
`protocol`, `tool`, `skill`, `state`, `agent`).

<!-- mdformat off(reason: standard GFM table rendering) -->

| # | Plugin (`crate`) | Rust / TS (L) | Disposition | Direct Intra Deps (`+core`) | Target Home | Target Slot(s) | Exact Unbundling / Edge-Trim Plan & Contracts |
|---:|---|---:|---|---|---|---|---|
| 1 | `acp` (`impromptu_acp`) | 7,601 / 0 | Clean — minor edge trim | `agents`, `turn` | `packages/acp` | `agent` | Provides `contract:agent_runtime@1`. Switch `PluginBuilder` from `turn` to `core::plugin::PluginBuilder`; drop fat `agents` dep for `core::agent` (incl. `plugins/agents/src/wire.rs`). Feature-gate in `imp` (`external-only`). |
| 2 | `agents` (`impromptu_agents`) | 25,688 / 4,107 | **Split (TOP 5 #1)** | `models`, `store`, `turn` | `core::{state,agent}` + `packages/agent` (`agent/loop`) + `packages/agents-runtime` | `agent`, `ui` | Extract `state/events` (`CommandHandler`, `AfterCommitHandler`, `CommandExecutor`, `command_approval.rs`) and `agent/loop` (`TurnJournal` lease driver) from `command_loop.rs` (`2,459` L). Delete `ModelsCommandHandler` inverse adapter. Move `mcp_tools_lead.rs` (`1,270` L) & `cron_trigger_*` to registered tool-provider seam. Detach `4` `include_*!` UI assets (`agents.runtimes`). |
| 3 | `claude` (`impromptu_claude`) | 7,748 / 0 | Clean — minor edge trim | `agents`, `store`, `turn` | `packages/claude` | `agent` | Provides `contract:agent_runtime@1`. Replace `store::epoch_now_ms` with `std::time::SystemTime`; switch `PluginBuilder` to `core`. Feature-gate in `imp` (`external-only`). |
| 4 | `codemode` (`impromptu_codemode`) | 2,837 / 0 | Clean — minor edge trim | `shell`, `turn` | `packages/codemode` | `agent` | `boa_engine` tool-dispatch sandbox (`role = "bridge"`). **G1 fix:** replace `shell` `ceil_char_boundary`/`floor_char_boundary` (`contract.rs`) with `std::str`, dropping transitive `store` + `nix`. |
| 5 | `codex` (`impromptu_codex`) | 6,819 / 0 | Clean — minor edge trim | `agents`, `store`, `turn` | `packages/codex` | `agent` | Provides `contract:agent_runtime@1`. Replace `store::epoch_now_ms` with `std::time::SystemTime`; switch `PluginBuilder` to `core`. Feature-gate in `imp` (`external-only`). |
| 6 | `compaction` (`impromptu_compaction`) | 4,842 / 0 | **Clean — keep untouched** | `turn` | `packages/agent` (fallback) | `agent` | Default minimal fallback implementing `Compactor` (`contract:compactor@1`, zero `store` dep). Richer future algorithms ship as `packages/*`. |
| 7 | `computer` (`impromptu_computer`) | 38,633 / 677 | Cohesive package | `agents`, `store`, `turn` | `packages/computer` | `tool`, `agent`, `ui` | Provides `contract:computer_use@1`. Exemplar `imp.frame@1` UI (`computer.watch`, `0` `@imp/core/host/client`, `requires_tier1_fallback = false`). Switch `agents` -> `state/events`; isolate `pruning.rs` (`185` L screenshot `step.start` hook) into `[[slots.agent]]` (or `Compactor`); reclaim computer-specific approval bits from `services/src/computer_approval.rs`; detach `3` `include_*!`. |
| 8 | `cron` (`impromptu_automations`) | 3,968 / 0 | Clean — minor edge trim | `store`, `turn` | `packages/automations` | `protocol` | Provides `protocol:automations@1`. Scheduled triggers & digest coordinator. Decouple `presence.rs` model-assisted auto-title (`Message`, `Model`, `StreamChunk`) and blocking `turn.start` callback behind an optional `agent_command` / `[[slots.agent]]` hook. |
| 9 | `diff` (`impromptu_diff`) | 16,435 / 10,341 | Cohesive package | `agents`, `store`, `turn` | `packages/diff` | `state`, `protocol`, `agent`, `ui` | Requires `contract:diff_provider@1` (hint: `git`). Patch/reanchor/Jujutsu snapshot (`state`), `review.rs` (`1,997` L, `protocol`), LLM `tour.rs` (`agent`), `diff.view` (`ui`, detach `12` `include_*!`). Switch `agents` -> `state/events`; replace `diff_direct_store.ts` with `@imp/core/commands`. |
| 10 | `feedback` (`impromptu_feedback`) | 2,289 / 0 | **Clean — keep untouched** | `store`, `turn` | `packages/feedback` | `protocol` (+ `ui` opt) | Provides `protocol:feedback@1`. Switch `turn` -> `core::tool`, `store` -> `core::state`. Optionally absorb `workbench.feedback` (`plugins/workbench/ui/feedback.ts`) into `packages/feedback/ui/` in `W4`/`W5`. |
| 11 | `flywheel` (`impromptu_flywheel`) | 92,913 / 15,901 | **Split (TOP 5 #4)** | `agents`, `store`, `turn` | `packages/flywheel` + `packages/media` | `protocol`, `tool`, `state`, `skill`, `ui` | Extract `media/` (`8,236` L) to `packages/media`; extract `ui_latency_health/cdp.rs` (drop `tokio-tungstenite`); replace `cycle_time_health.rs` raw `rusqlite` on `traces.db` with `trace/*` RPC (drop `rusqlite`); delete `github_http.rs` dup (use `Store`/`core::rpc` + optional `[requires]`); align `proof_receipt.rs`/`tree_digest.rs` with `packages/work-calculus`; migrate `flywheel.view.json` off `rpc.endpoint` (`FB-5`); detach `8` `include_*!`; keep `SKILL.md` in `skill/`. |
| 12 | `fs` (`impromptu_fs`) | 5,118 / 0 | Clean — minor edge trim | `shell`, `store`, `turn` | `packages/fs` | `tool` | Equal-peer default tool (`SafeFs` + `notify` + declarative `[ui.attachment_sources]`, `0` JS). **G1 fix:** `shell` -> `core::tool` (`PathGuard`/`SpillSink`/`RemoteSpec`, I/O injected by `imp/`); `turn` -> `core::tool`; `store` dropped (`watched_paths` speaks `core::rpc`). |
| 13 | `gemini` (`impromptu_gemini`) | 5,752 / 0 | Clean — minor edge trim | `models`, `store`, `turn` | `packages/gemini` | `agent` | Provides `contract:model_provider@1` (`default_enabled = false`). Switch `models` -> `core::agent`, `store` -> `core::state`, `turn` -> `core::{agent,tool}`; emit `catalog.delta` instead of directly writing `models`/`quota_profiles`/`quota_snapshots` tables. |
| 14 | `git` (`impromptu_git`) | 9,426 / 0 | **Clean — keep untouched** | `turn` | `packages/git` | `state` | Provides `contract:diff_provider@1`. Textbook `Store`-free state engine (snapshots, 3-way interdiff, patch bundles). Switch 4 tool-ABI symbols from `turn` -> `core::tool`. |
| 15 | `github` (`impromptu_github`) | 5,619 / 0 | **Clean — keep untouched** | `store`, `turn` | `packages/github` | `tool` | Opt-in GitHub Issues/commit edge adapter (`github_poll`, 7 tools, leak guard). Switch 4 tool-ABI symbols from `turn` -> `core::tool`. |
| 16 | `knowledge` (`impromptu_knowledge`) | 7,095 / 0 | Split (secondary) | `store`, `turn` | `packages/knowledge` | `state`, `agent`, `protocol` | Separate versioned KB artifacts/index (`state`), `memory.rs` (`1,526` L prompt hydration, `agent`), and `dream.rs` (`1,349` L offline consolidation, `protocol` / `Compactor` on `idle.tick`) during `agentic-calculus.md` `A5` (`ac.rosetta`). |
| 17 | `mcp` (`impromptu_mcp`) | 3,626 / 0 | **Clean — keep untouched** | `turn` | `packages/mcp` | `agent` | Stateless MCP client (`stdio` + Streamable-HTTP, `role = "bridge"`, zero `store` dep). Switch 4 symbols from `turn` -> `core::tool`. |
| 18 | `models` (`impromptu_models`) | 16,621 / 18,105 | Split (secondary) | `store`, `turn` | `core::agent` (wire) + `packages/models` | `agent`, `ui` | Extract pure `wire/` (`2,652` L + `TAG_QUOTA_STATE`) to `core::agent`. Keep router, `virtual_model`, `quota_guard`, `advisor.rs`, `auto_mode_judge.rs` in `packages/models` (`role = "model_router"`); unify `quota_io.rs` with `telemetry` via shared `schema:telemetry.quota@1`; detach `13` `include_*!` UI assets (3 blocks); drop `quota_direct_store.ts`. |
| 19 | `net` (`impromptu_net`) | 3,686 / 0 | Clean — minor edge trim | `turn` | `packages/net` | `tool` | Equal-peer default tool (HTTP/Unix `/events`, `SafeNet` SSRF, `tailscale.rs`). Lift `WatchdogConfig` to `core::tool` (timer I/O in `imp/src/runtime/`); switch `turn` -> `core::tool`. |
| 20 | `postgres_store` (`impromptu_postgres_store`) | 20,865 / 0 | **Clean — keep untouched** | `store` | `packages/postgres-store` | `state` | Provides `contract:store@1`. Implements `core::state::StoreBackend` directly (`0` dep on `state/store`, `100%` `turn`-free in `W2`). |
| 21 | `services` (`impromptu_services`) | 75,210 / 0 | **Split (TOP 5 #2)** | `agents`, `shell`, `store`, `turn` | `clients/web/manifest` + `state/store` (`policy:*`) + `imp/` + `packages/{auto-update,arch-inspect,inbox}` | `ui`, `state`, `protocol`, `tool`, `agent` | Split along existing subdirs (§6.4): `blocks.rs` + `shortcuts` + `arch_pages.rs` -> `clients/web/manifest`; `rbac` commit checks -> `policy:*` (keep thin elevation protocol); `plugin_setup`/`secrets`/`settings`/`policy` -> `imp/`; `blobs.rs` deduped into `state/store` (`store_http`); `computer_approval.rs` -> generic `inbox` + `packages/computer`; `auto_update*` -> `packages/auto-update`; `contracts/`+`inspect/` -> `packages/arch-inspect`. **G1 fix:** `shell` -> `core::tool`. |
| 22 | `shell` (`impromptu_shell`) | 11,360 / 0 | Split (secondary) | `store`, `turn` | `packages/shell` | `tool` | Equal-peer default tool (`run_shell_command` + `SafeShell`). Lift pure `PathGuard`/`SpillSink`/`RemoteSpec` to `core::tool` (I/O in `imp/src/runtime/`, fixing `4/6` G1 edges). Move `loop_breaker.rs` (`1,378` L) to `packages/agent`; move `net_access.rs` (`1,546` L) behind `ToolAuthorizer` (drops `shell -> store`). |
| 23 | `skills` (`impromptu_skills`) | 11,093 / 0 | Clean — minor edge trim | `agents[opt]`, `shell`, `store[opt]`, `turn` | `packages/skills` | `tool`, `agent` | Equal-peer `SKILL.md` loader/registry (literal skills stay in top-level `skills/`). **G1 fix:** drop `shell`, `agents[opt]`, `store[opt]`, and `turn` (`core/` only); consume `core::pkg::SkillMeta`, injected `core::tool::PathGuard`, and `core::state`. |
| 24 | `speech2text` (`impromptu_speech2text`) | 2,372 / 2,228 | Cohesive package | `turn` | `packages/speech2text` | `tool`, `ui` | Provides `contract:transcribe@1` (exposing `TranscribeBackend` over `core::rpc` so external audio providers do not pull `axum` + UI). Switch `PluginBuilder` to `core`; detach `4` `include_*!` UI assets (`speech2text.mic`). |
| 25 | `store` (`impromptu_store`) | 66,708 / 0 | Split (foundation) | `turn` | `core::state` (traits) + `state/store` | `state`, `tool`, `skill` | Provides `contract:store@1`. Lift pure 6-primitive/`policy:*`/ORM traits to `core::state`; isolate `tools.rs` (15 tools) into `[[slots.tool]]`; switch remaining 6 files off `turn` to `core/` — **breaks `store -> turn` (`core/` only)!** |
| 26 | `store_http` (`impromptu_store_http`) | 31,011 / 0 | Clean — minor edge trim | `store` | `state/store` (`state` slot) | `state` | Option B pure HTTP/SSE server + `HttpStoreBackend` (incl. scoped tokens, invites, OIDC, push, traces, relay). Clear misleading `external-only` flag; dedup `image` thumbnailing with `services/src/blobs.rs`; `100%` `turn`-free in `W2`. |
| 27 | `swarm` (`impromptu_swarm`) | 127,464 / 52,448 | **Split (TOP 5 #3)** | `agents[opt]`, `knowledge[opt]`, `models[opt]`, `store[opt]`, `turn` | `packages/swarm` + `packages/spawn` | `protocol`, `agent`, `ui` | **Sole default protocol** `protocol:swarm@1` (Solo = Swarm of 1; implements `trait Protocol { bind, on }`) (`17.7%` of OSS Rust, `23.2%` of OSS TS). Extract `spawn/` (`9,874` L) + `actor_bridge/` (`27,114` L) to `packages/spawn` (`agent`, reusable by `Solo`/`Race`/`Factory`/`Lab`). **G1 fix:** drop `knowledge` (trigger dream via `agent_command`). Switch `models` -> `core::agent`, `agents`/`store` -> `core::state`, `turn` -> `core::tool`. Detach `47` `include_*!` UI assets (`chat`, `brief`, `agents`); replace all `7` `reads: ['*']` with explicit scopes; migrate `store.commit.before` to `policy:*`. |
| 28 | `tape` (`impromptu_tape`) | 18,770 / 0 | **Split (TOP 5 #5)** | `store[f=sqlite]`, `turn` | `packages/agent` (`tape`) + `packages/insights` (+ opt-in `trace_db`) | `agent`, `state`, `protocol` | Keep `tape` JSONL/branch/replay in `packages/agent` (**zero `store`, zero `rusqlite`**). Split `trace_db.rs` (`993` L) into opt-in `sqlite` sidecar (`state`). Extract `lightbulb.rs` (`1,510` L), `friction.rs` (`1,232` L), `skill_telemetry.rs` (`1,929` L) to `packages/insights` (`protocol`, reading `trace/*` RPC). |
| 29 | `tasks` (`impromptu_tasks`) | 25,604 / 28,904 | Cohesive package | `agents`, `store`, `turn` | `packages/tasks` | `protocol`, `state`, `ui` | Provides `protocol:tasks@1`, `schema:tasks.task@1`. Cleanest flagship `Protocol + UI` package. Fix **both** `cmd-${clientOpId}` drift sites (`tasks.pipeline.control`, `tasks.nudge`) in `W1`; switch `agents`/`store` -> `core::state`, `turn` -> `core::tool`; replace `/api/flywheel/triage/` & `/api/inbox/` calls; detach `8` `include_*!` UI assets. |
| 30 | `telemetry` (`impromptu_telemetry`) | 16,893 / 0 | Split (secondary) | `models`, `store`, `turn` | `packages/telemetry` | `state`, `agent` | Provides `schema:telemetry.quota@1`. Switch `models` -> `core::agent`, `store` -> `core::state`, `turn` -> `core::tool` (stops pulling `models` router + `13` UI assets); become sole schema owner of `quota_profiles`/`quota_snapshots` (eliminating dual ownership with `models`). |
| 31 | `turn` (`impromptu_turn`) | 15,873 / 0 | Split (foundation) | *(none — `core` only)* | `core::{tool,agent}` + `packages/agent` | `agent` | Lift non-LLM tool ABI (`DoorClass`, `ToolAuthorizer`, `FuncToolExt`, `ContextToolExt`, `TrustedConfig`, `OutputTurnExt`, `tool_decl_from_func`) to `core::tool` and `Model`/`Message` wire types to `core::agent` (reusing `ExecPlugins` and `ToolCallResult`). Keep `turn` inside `packages/agent` as the `Store`-free default native `Agent` (plus `loop_breaker.rs` from `shell`). |
| 32 | `views` (`impromptu_views`) | 26,727 / 10,958 | Cohesive package | `store`, `turn` | `packages/views` (+ validator in `clients/web/manifest`) | `state`, `tool`, `ui` | Lift minimal `validate_view_spec` into `clients/web/manifest` (and client-side renderer into `ui/host`); `packages/views` stays `core/`-only via injected `core::pkg::UiManifestValidator` over `serde_json::Value` (zero `clients/web/manifest` import). Keep CAS `view_class`/`view_instance`/`view_record` registry, 32 authoring tools, and 4 blocks in `packages/views`; detach `12` `include_*!`; replace `/api/reply` call and `views_types.ts` adapter. |
| 33 | `workbench` (`impromptu_workbench`) | 369 / 82,009 | Cohesive package | `turn` | `packages/workbench` | `ui` | **Uninstallable** canonical PWA shell (`36.3%` of OSS TS); provides `contract:ui_shell@1`. Switch `PluginBuilder` to `core`; detach `32` `include_*!` UI assets (becomes pure asset-only `ui/` package!); lift `direct_store.ts` into `@imp/core`; replace `aux_views.ts` `runComputerDirect` + `/api/computer/${p}` with generic `frame.dispatch`; narrow `workbench.omnibox` `reads: ['*']`; drop `/api/reply`, `/api/channels`, `/api/feedback` literals. |
| 34 | `workspace` (`impromptu_workspace`) | 4,075 / 0 | **Clean — keep untouched** | `turn` | `packages/workspace` | `state` | Provides `contract:workspace@1` (`WorkspaceBackend`: `GitWorktree`, `TempDir`, 6 tools, `Store`-free). **G1 fix:** 5 tool-ABI symbols switch from `turn` -> `core::tool`. |

<!-- mdformat on -->

### 6.3 Exact 73 Direct OSS Edges, 6 G1 Violations & Hidden Coupling

Every one of the **73** direct OSS `plugins/<a> -> plugins/<b>`
`[dependencies]` edges at `[HEAD]` (including optional) terminates in **only 6
crates** (`31 + 23 + 10 + 4 + 4 + 1 = 73`):

<!-- mdformat off(reason: standard GFM table rendering) -->

| Target Crate | Direct In-Degree | Transitive (of 33) | Direct Dependents | Root Cause |
|---|---:|---:|---|---|
| `impromptu_turn` | **31** | **33 (`100%`)** | All except `turn`, `postgres_store`, `store_http` | 5 use only `PluginBuilder`; ~10 use only tool ABI; `store` uses 7 top-level paths (10 leaf symbols) across 7 files; only native-LLM crates need `Turn`/`Model`/`Message`. |
| `impromptu_store` | **23** | **25** (`+acp`, `codemode`) | `agents, claude, codex, computer, cron, diff, feedback, flywheel, fs, gemini, github, knowledge, models, postgres_store, services, shell, skills, store_http, swarm, tape, tasks, telemetry, views` | `claude`/`codex` = `epoch_now_ms` only; `fs` = 4 `rpc` table items; `shell` = `net_access.rs` reading `tool_grants`; `tape` alone enables `features = ["sqlite"]`. |
| `impromptu_agents` | **10** | **10** | `acp, claude, codex` (runtime) + `computer, diff, flywheel, services, skills[opt], swarm[opt], tasks` (events) | `7/10` import only `CommandHandler` and/or `AfterCommitHandler` (moved to `state/events`). |
| `impromptu_models` | **4** | **13** | `agents, gemini, swarm[opt], telemetry` | `telemetry` = `wire` only; `swarm` = `TAG_QUOTA_STATE` + `wire`; `gemini` = `catalog` + `wire`; `agents` = `wire` + `ModelsCommandHandler`. |
| `impromptu_shell` | **4** | **4** | `codemode, fs, services, skills` | All 4 are G1 violations; **none** execute shell commands (all use `path_guard`/`spill`/`remote_spec`). |
| `impromptu_knowledge` | **1** | **1** | `swarm[opt]` | G1 violation: `spare_quota.rs` (dream consolidation) + `tools/promote.rs` (3 artifact constants/enums). |

<!-- mdformat on -->

-   **Exact 6 G1 violations** (`tools/verify/arch_ratchet.toml`
    `l2_sibling_dep_edges = 6`): (1) `impromptu_codemode -> impromptu_shell`,
    (2) `impromptu_fs -> impromptu_shell`, (3) `impromptu_services ->
    impromptu_shell`, (4) `impromptu_skills -> impromptu_shell`, (5)
    `impromptu_swarm -> impromptu_knowledge`, and (6) `impromptu_workspace ->
    impromptu_turn`.
-   **Declared OSS `[contracts]` at `[HEAD]` (8 plugins, 5 contract names):**
    `agent_runtime = 1` (`acp`, `claude`, `codex`), `store = 1` (`store`,
    `postgres_store`), `diff_provider = 1` (`git`), `model_provider = 1`
    (`gemini`), and `computer_use = 1` (`computer`).
-   **Cross-plugin HTTP/API coupling inside `plugins/*/ui/`:**
    `plugins/flywheel/ui/{index.ts,flywheel_offline.ts}` -> `/api/tasks`;
    `plugins/tasks/ui/index.ts` -> `/api/flywheel/triage/` and `/api/inbox/`
    (bidirectional with `flywheel`);
    `plugins/swarm/ui/{brief_detail.ts,channel_crud.ts}` -> `/api/tasks/` and
    `/api/models/catalog`; `plugins/views/ui/views_api.ts` -> `/api/reply`;
    `plugins/workbench/ui/{aux_views.ts,shell.ts,sync_engine.ts}` ->
    `/api/computer/${p}`, `/api/reply`, `/api/channels`, `/api/feedback`.
-   **Seven OSS shadow/mirrored schemas & side-channel reads (eliminated via
    `[requires]` + `Store` / `core::rpc`):**
    1.  `plugins/flywheel/src/cycle_time_health.rs` — opens Tape's `traces.db`
        directly via `rusqlite` instead of `trace/*` RPC.
    2.  `plugins/flywheel/src/github_http.rs` — duplicates GitHub REST +
        `github_issue` helpers.
    3.  `plugins/flywheel/src/cleanup.rs` — mirrors
        `impromptu_swarm::PoolBinding::GoalShepherd`.
    4.  `plugins/models/src/quota_io.rs` — duplicates `quota_*` `store_table!`
        schemas owned by `plugins/telemetry`.
    5.  `plugins/shell/src/net_access.rs` — reads `services`-owned
        `tool_grants` table directly from `Store`.
    6.  `plugins/agents/src/mcp_tools_lead.rs` — hardcodes `task_*`, `swarm_*`,
        `channel:`, and `tasks:dag_epoch` inside L1 `agents`.
    7.  `plugins/swarm/src/schema.rs` — duplicates `impromptu_tasks::AboutEdge`.
-   **`clients/web/src/` G10 ratchet blind spot (`34,497` L across 20 files outside
    `24,960` L of top-level `clients/web/src/api_*.rs`):** `flywheel_index.rs`
    (`4,132`), `diff_rpc.rs` (`2,480`), `feed_cache.rs` (`2,377`),
    `brief_rpc/sources.rs` (`2,277`), `views_rpc.rs` (`2,211`),
    `views_pages.rs` (`2,031`), `computer_rpc.rs` (`1,929`), `brief_rpc.rs`
    (`1,928`), `flywheel_snapshot.rs` (`1,883`),
    `api_flywheel_health_hot/policy.rs` (`1,655`), `brief_rpc/collectors.rs`
    (`1,638`), `agents_rpc.rs` (`1,583`), `flywheel_rpc.rs` (`1,573`),
    `tasks_pipeline.rs` (`1,568`), `api_flywheel_hot/verdict.rs` (`1,492`),
    `tasks_cache.rs` (`1,201`), `views_graduate.rs` (`984`), `views_render.rs`
    (`960`), `views_overlays.rs` (`327`), and `trace_rpc.rs` (`268`).
-   **Stale doc & manifest drift (fixed in `W0`):** `ARCHITECTURE.md` lists
    `tape` and `telemetry` as Layer 1 and still mentions the deleted
    `ProjectionRegistry`; `ARCHITECTURE.md` and `AGENTS.md` cite `core/ <=
    16,000` L instead of `16,850` L; `AGENTS.md` says `imp/` has zero SQLite
    deps while `imp/Cargo.toml` enables `impromptu_store`
    `features = ["sqlite"]`; and `6/9` `distribution = "external-only"` plugins
    (`acp`, `claude`, `codex`, `computer`, `diff`, `store_http`) are
    unconditionally linked in `imp/Cargo.toml`.

### 6.4 Top 5 Highest-Leverage Mixed-Bag OSS Splits

<!-- mdformat off(reason: standard GFM table rendering) -->

| Rank | Plugin | Rust / TS (L) | Why Top 5 | Concrete Split (No Logic Rewrite) |
|---:|---|---:|---|---|
| **1** | `plugins/agents` | `25,688 / 4,107` | Highest cross-slot fan-in after `turn`/`store` (`10` OSS dependents); `7/10` pull `axum` + `models` + `17` UI assets solely for event/command handlers. | (1) Extract `state/events` (`~1.5–2k` L) + `agent/loop` (`TurnJournal` lease driver); delete `ModelsCommandHandler`. (2) Move `mcp_tools_lead.rs` (`1,270` L) + `cron_trigger_*` behind a registered tool-provider seam. (3) Detach `4` `include_*!` UI assets; keep `packages/agents-runtime` as pure peer-runtime coordinator. |
| **2** | `plugins/services` | `75,210 / 0` | Reincarnated host crate (`plugin.toml` says `name = "rbac"`); straddles 5 slots; `68` symbols imported by `ui/`. | (1) `rbac` + `elevations` (`13,185` L) -> fold commit checks into `state/store` `policy:*`, keep thin elevation protocol. (2) `blocks.rs` (`1,588` L) + `shortcuts` (`3,389` L) + `arch_pages.rs` (`2,486` L) -> `clients/web/manifest`. (3) Remaining `contracts/` + `inspect/` (`~7.4k` L) -> `packages/arch-inspect`. (4) `blobs.rs` (`2,148` L) -> dedup with `state/store` `leases_blobs.rs`. (5) `computer_approval.rs` (`1,691` L) -> generic `inbox` `decision_request` + `packages/computer`. (6) `auto_update*` -> `packages/auto-update`; keep `plugin_setup`/`secrets`/`settings`/`policy` in `imp/`. |
| **3** | `plugins/swarm` | `127,464 / 52,448` | `17.7%` of OSS Rust, `23.2%` of OSS TS; `269` symbols imported by `ui/`; mixes spawning, 3 UI pages, and 7 `scope = "store"` groups. | (1) Extract `spawn/` (`9,874` L) + `actor_bridge/` (`27,114` L) -> `packages/spawn` (`agent`). (2) Keep `packages/swarm` as sole default `protocol:swarm@1` (Solo = Swarm of 1, `trait Protocol { bind, on }`) (`task_dispatch`, `review_gate`, `path_locks`, `wake_router`, `waiting`, `role_pool`, `workflow`), migrating `store.commit.before` to `policy:*` + `AfterCommitHandler`. (3) Drop `swarm -> knowledge` (G1) via `agent_command` + declared schema. (4) Detach `47` `include_*!` UI assets into scoped `chat`/`brief`/`agents` blocks; replace all `7` `reads: ['*']`. |
| **4** | `plugins/flywheel` | `92,913 / 15,901` | `12.9%` of OSS Rust; `45` `Command::new` calls; pulls `rusqlite` + `tokio-tungstenite` + `reqwest` + `nix` into a coordination protocol. | (1) Extract `media/` (`8,236` L) -> `packages/media`. (2) Extract `ui_latency_health/cdp.rs` (`1,180` L, drops `tokio-tungstenite`) and switch `cycle_time_health.rs` (`2,008` L) to `trace/*` RPC (drops `rusqlite`). (3) Delete `github_http.rs` dup (use `packages/github` over `Store`/`core::rpc`). (4) Align `proof_receipt.rs` + `tree_digest.rs` with `packages/work-calculus`; detach `8` `include_*!` UI assets; migrate `flywheel.view.json` to `sources.*.read`. |
| **5** | `plugins/tape` | `18,770 / 0` | Only plugin forcing `impromptu_store[f=sqlite]` + `rusqlite`; drags SQLite and `task`-creating policies into `ui/` and trajectory recording. | (1) Keep `tape` JSONL/branch/replay in `packages/agent` (`0` `store`, `0` `rusqlite` once `decode_scope_segment`/`encode_scope_segment` are inlined in `packages/agent` and `register_tape_graph_schemas` moves to `policy:graph_schema`). (2) Split `trace_db.rs` (`993` L) into opt-in `sqlite` sidecar. (3) Extract `lightbulb.rs` (`1,510` L) + `friction.rs` (`1,232` L) + `skill_telemetry.rs` (`1,929` L) -> `packages/insights`. |

<!-- mdformat on -->

### 6.5 Concrete Before & After Dependency DAGs

**Before (`[HEAD]` — 73 direct OSS plugin-to-plugin edges, `store -> turn`
inverted, fat L1 hubs, `143` baked UI assets):**

```mermaid
flowchart BT
  CORE["core (16,847 / 16,850 L)"]
  TURN["plugins/turn (LLM + tool ABI)<br/>in-deg: 31 direct / 33 trans"]
  STORE["plugins/store (6 prims + 15 tools + ExecPlugins)<br/>in-deg: 23 direct / 25 trans"]
  MODELS["plugins/models (router + wire + 13 UI)<br/>in-deg: 4 direct / 13 trans"]
  AGENTS["plugins/agents (runtime + command_loop + axum + 4 UI)<br/>in-deg: 10 direct"]
  SHELL["plugins/shell (exec + loop_breaker + net_access + helpers)<br/>in-deg: 4 (ALL G1)"]
  KNOW["plugins/knowledge (KB + memory + dream)"]
  TAPE["plugins/tape (JSONL + TraceDb + lightbulb + rusqlite)"]
  SWARM["plugins/swarm (127.5k L: proto + spawn + bridge + 47 UI)"]
  FLY["plugins/flywheel (92.9k L: proto + media + CDP + rusqlite + 8 UI)"]
  SVC["plugins/services (75.2k L: RBAC + host + blocks + blobs + arch)"]
  TASKS["plugins/tasks (proto + 8 UI)"]
  DIFF["plugins/diff (state + proto + tour + 12 UI)"]
  COMP["plugins/computer (tool + 3 UI)"]
  WB["plugins/workbench (32 UI, PluginBuilder only)"]
  SKILLS["plugins/skills"]
  FS["plugins/fs"]
  CM["plugins/codemode"]
  UI["ui/ (152.3k L, 10 plugin deps)"]

  TURN --> CORE
  STORE -- "INVERTED (7 files)" --> TURN
  MODELS --> STORE & TURN
  AGENTS --> MODELS & STORE & TURN
  SHELL --> STORE & TURN
  KNOW --> STORE & TURN
  TAPE -- "f=sqlite" --> STORE
  TAPE --> TURN
  SWARM --> AGENTS & MODELS & KNOW & STORE & TURN
  FLY --> AGENTS & STORE & TURN
  FLY -. "raw rusqlite traces.db" .-> TAPE
  SVC --> AGENTS & SHELL & STORE & TURN
  TASKS --> AGENTS & STORE & TURN
  DIFF --> AGENTS & STORE & TURN
  COMP --> AGENTS & STORE & TURN
  WB --> TURN
  SKILLS --> AGENTS & SHELL & STORE & TURN
  FS --> SHELL & STORE & TURN
  CM -- "2 UTF-8 fns" --> SHELL
  UI --> SWARM & TASKS & SVC & MODELS & TAPE & SKILLS & STORE & TURN
```

**After (Post-`W5` — 5-dir depth-1 star, `0` G1 violations, `0` sibling package
code imports, `0` baked UI assets in coordinator crates):**

```mermaid
flowchart BT
  CORE["core/ (pure traits & wire types ONLY, 0 I/O)<br/>state · agent · protocol · tool · pkg"]
  SKILLS["skills/ (literal SKILL.md, 0 Rust)"]
  UI["ui/ (manifest + StaticUiHost + @imp/*, NO workbench)"]
  IMP["imp/ (every imp IS an agent + CLI + src/pkg + src/runtime)"]

  subgraph PKG_TIER["packages/* (ALL equal peers, 0 sibling code imports)"]
    P_STORE["store / postgres-store"]
    P_AGENT["agent / claude / codex / acp / gemini / models / mcp / codemode / spawn / agents-runtime"]
    P_PROTO["swarm (sole default) / tasks / flywheel / cron / feedback / media / insights / inbox"]
    P_STATE["work-calculus / git / workspace / diff / knowledge / telemetry / views"]
    P_TOOL["fs / shell / net / skills / rag / computer / github / speech2text / auto-update / arch-inspect"]
    P_WB["workbench (ui only, 0 Rust)"]
  end

  P_STORE --> CORE
  P_AGENT --> CORE
  P_PROTO --> CORE
  P_STATE --> CORE
  P_TOOL --> CORE
  UI --> CORE
  IMP --> CORE & UI
  IMP -. "optional Cargo features (0 in zero-pkg boot)" .-> PKG_TIER
  IMP -. "reads SKILL.md" .-> SKILLS
  P_WB -. "static assets + SyncTransport" .-> UI
  P_PROTO -. "[requires] contract/protocol/schema" .-> P_STATE
  P_PROTO -. "[requires] contract:agent_runtime@1" .-> P_AGENT
  UI -. "HTTP/SSE + policy:*" .-> P_STORE
```

--------------------------------------------------------------------------------

## 7. Rollback-Safe Migration Waves `W0`–`W5`

### 7.1 Pragmatism & Live `:7700` Safety Rules

1.  **Zero big-bang rewrite:** Every slice in §7.3 is a single-concern,
    file-disjoint, independently revertible change with zero destructive `Store`
    migrations. Existing `Store` node IDs, edge kinds, table names, and
    `plugin.toml` `[[groups]]` names stay stable across waves.
2.  **Do not churn clean crates:** Do not split the 7 clean plugins or the 10
    minor-trim plugins, and do not break apart the 6 cohesive packages
    (`computer`, `diff`, `speech2text`, `tasks`, `views`, `workbench`).
3.  **Metadata-first, relocate cleanly:** Do not rename all 34 `plugins/*`
    directories on day 1 while active Option B, multi-user, multiplayer, and
    read-cache slices are landing. Enforce slot and DAG rules in `W0`; land new
    pure modules directly in `core/src/{state,agent,protocol,tool,pkg}/`,
    `imp/src/{pkg,runtime}/`, and `clients/web/manifest/`; relocate `plugins/*` ->
    `packages/*` cleanly in `W5` (per `OD-PKG-01`).
4.  **Preserve live `:7700`:** Every wave runs with zero downtime for live
    `:7700`. New `policy:*` enforcement and `mvp_plugins.json` generation
    dual-run with parity tests before deleting legacy `store.commit.before`
    hooks or `clients/web/src/api_*.rs` routes. Temporary re-exports live for at most one
    wave and are deleted once callers switch.
5.  **Downstream distribution overlays:** Any downstream `<vendor>/plugins/*`
    overlay follows the same cadence — dropping dead/1-symbol edges in `W1`,
    switching to `core::{tool,agent,state}` in `W2`, replacing compiled-in
    `register_*_graph_schemas` registries with `policy:graph_schema` JSON
    overlays in `W3`, and migrating remaining sibling imports onto `[requires]`
    + `Store` / `core::rpc` in `W5`.

### 7.2 Wave Summary (`W0`–`W5`)

<!-- mdformat off(reason: standard GFM table rendering) -->

| Wave | Focus & Mode | Entry Gate | Exit Gate (Measurable) | Live `:7700` Impact & Rollback |
|---|---|---|---|---|
| **`W0`** | **Freeze & ratchet** *(lint + docs, 0 runtime changes)* | Immediate (owner-approved plan). | `doctor.sh --strict` green; `0` new regressions; `core/src/` `16,847` L; `T-PKG-01` ratchet subset green. | **Zero runtime change.** Revert ratchet change. |
| **`W1`** | **Zero-split 0–2 symbol trims & live drift fix** *(dep trim + bugfix)* | Parallel with `W0` (disjoint files). | OSS direct sibling edges `73 -> 65` (`-8`); G1 `6 -> 5`; both `tasks/ui` `cmd:` drift sites pass `CommandExecutor` (`T-PKG-13` subset). | **Fixes silent direct-Store command drop.** Revert per-slice change. |
| **`W2`** | **Pure `core/` 5-module traits, `trait Protocol`, & break `store -> turn`** | `W1` green; active `store_http`/`agents` slices clear. | `core/src/{state,agent,protocol,tool,pkg}/` live (`<= 35,102` L transitional); `store`/`postgres_store`/`store_http`/`git`/`workspace` `100%` `turn`-free; G1 `5 -> 1`; `agents` in-degree `10 -> 3`; `GET /api/v1/events?topic=&since=` live; `T-PKG-03` (W2) & `T-PKG-04` green. | **Identical wire/Store format.** Re-export 1 slice, migrate, delete. |
| **`W3`** | **`imp/src/pkg/`, `FB-1`–`FB-8`, CLI & `imp install` MVP** | `W2` green (`W3.1` may overlap `W2`). | `include_*!` UI `143 -> 0`; `0` duplicate Direct-Store adapters; `imp state` (alias `store`) + `imp pkg {install,uninstall}` + `imp {install,uninstall}` live; `race` test fixture `0 -> 1 -> 0` with `0` `clients/web/src/` edits; `T-PKG-05`–`T-PKG-16` green. | **Additive:** v1 + `imp plugin` remain; flag-gate `mvp_plugins.json` & `policy:graph_schema` parity. |
| **`W4`** | **Extract `core/` I/O, unbundle Top 5 & `SwarmProtocol`** | `W3` green; `48 h` `mvp_plugins.json` parity on `:7700`. | `core/` `0` I/O (`8,102` L moved to `imp/src/runtime/`, `<= 27,000` L); G1 `1 -> 0`; `agents` in-degree `3 -> 0`; `tape`/`flywheel` drop unconditional `rusqlite`; `flywheel` drops `tokio-tungstenite`; `reads: ['*']` `8 -> <= 1`; `packages/swarm` implements `trait Protocol` (Solo = Swarm of 1). | One sub-crate per change; dual-run `policy:*` parity before deleting hooks. |
| **`W5`** | **Depth-1 star completion, zero-pkg boot & 5-dir relocation** | `W4` green; `7 d` `StaticUiHost` soak on `:7700`. | All `73 -> 0` sibling package edges; `clients/web/` `packages/*` deps `0`; `ui_domain_api_loc = 0`; `reads: ['*'] = 0`; `plugins/*` relocated to `packages/*`; all §2.8 caps & `T-PKG-01`–`T-PKG-16` (incl. `T-PKG-02`) green. | Revert subtraction/relocation change; `packages/` data untouched. |

<!-- mdformat on -->

### 7.3 Disjoint Single-Concern Execution Slices (1-Change-per-Card)

Each slice below owns a disjoint file set within its parallel tier so cards can
be dispatched immediately without merge overlap:

<!-- mdformat off(reason: standard GFM table rendering) -->

| Slice | Single Concern | Owned / Touched Paths | Depends On | Exit Gate |
|---|---|---|---|---|
| **`W0.1`** | Add `slot` (`ui\|protocol\|tool\|skill\|state\|agent`) to `ManifestArchMeta` (`FB-4` p1); fix `check_g1_dag` allowlist (block `impromptu_eval`). | `plugins/services/src/contracts/{arch,arch_gates}.rs` | — | `arch_gates` tests green. |
| **`W0.2`** | Ban `utils/`/`util/`/`common/`/`helpers/`/`shared/`/`contracts/`, `packages/{default,solo,core-tools}/`, and Rust in `skills/`; lock ratchets (G10 `59,457` L, `imp.module@1` `27`, `reads: ['*']` `8`, `include_*!` `143`, `@imp/core/host/client` `9`, cross-plugin `/api/<other>/*`). | `tools/verify/{doctor.sh,arch_ratchet.toml}` | — | `doctor.sh --strict` green. |
| **`W0.3`** | Fix stale `ARCHITECTURE.md` & `AGENTS.md` notes (`16,850` L, `ProjectionRegistry`, `tape`/`telemetry`, `imp` SQLite note). | `ARCHITECTURE.md`, `AGENTS.md` | — | `doctor.sh --changed-only --strict`. |
| **`W1.1`** | Drop `codemode -> shell` via `str::{floor,ceil}_char_boundary` (`-1` edge, G1 `6 -> 5`). | `plugins/codemode/` | — | `codemode` tests; `0` `shell` dep. |
| **`W1.2`** | Drop `claude`/`codex -> store` (`epoch_now_ms` -> `SystemTime`) and switch `acp, claude, codex, speech2text, workbench` to `impromptu_core::plugin::PluginBuilder` (`-7` edges). | `plugins/{acp,claude,codex,speech2text,workbench}/` | — | 5 crate tests; `73 -> 65` edges. |
| **`W1.3`** | Fix both live `cmd-${clientOpId}` drift sites (`tasks.pipeline.control`, `tasks.nudge`): `cmd:`, `status:queued`, `AgentCommandBody` (`door: "one_way"` for `reset_breaker` & bulk `unpark_all`; `FB-6` p1). | `plugins/tasks/ui/index.ts` + test | — | Both claimed by `CommandExecutor`. |
| **`W2.1`** | Update `core/` budget rule (transitional `<= 35,102` L, pure-traits denylist, intra-`core` isolation check); declare empty `pub mod {state,agent,protocol,tool,pkg};` stubs in `core/src/lib.rs`; register shared test target(s) in `core/Cargo.toml` (`autotests = false`) and pre-wire/sequence any explicit build-manifest source lists (so `W2.2`–`W2.5` add tests inside existing targets without parallel manifest edits); add `AgentId`, `RejectionDisposition`, `IfcLabel`, `TrustClass`, `RecordClass`, `is_uuid_v7` to `core/src/types.rs` (aligns `A0`). | `core/Cargo.toml`, `core/src/{lib,types}.rs`, `core/src/{state,agent,protocol,tool,pkg}/mod.rs`, `imp/tests/architecture_test.rs`, `tools/verify/doctor.sh` | `W0.2` | `core` + `architecture_test` green. |
| **`W2.2`** | Lift pure tool ABI (`DoorClass`, `ToolSpec`, `ToolAuthorizer`, `FuncToolExt`, `ContextToolExt`, `TrustedConfig`, `OutputTurnExt`, `tool_decl_from_func`) + `PathGuard`/`SpillSink`/`RemoteSpec`/`WatchdogConfig` into `core/src/tool/`; add `core/src/protocol/` (`trait Protocol { bind, on }`, `Binding`, `Event`, `Action`, `ScopeBudget`, `EffectClass`, `VisibilityMode`, `OperationalProfile`). | `core/src/{tool,protocol}/`, `plugins/turn/` (re-exports) | `W2.1` | `0` `state`/`agent` imports in `core::protocol`. |
| **`W2.3`** | Add `core/src/agent/`: `trait Agent` + `trait Compactor` (using `RefFut`, `0` `async-trait`), `models_wire` (`2,652` L + `TAG_QUOTA_STATE`), `plugins/agents/src/wire.rs` (`1,131` L), `Model`/`Message` wire types, `InboxQueue`/`TurnJournal` traits. | `core/src/agent/`, `plugins/models/src/wire/`, `plugins/agents/src/wire.rs` | `W2.1` | `core` tests; `T-PKG-04` green. |
| **`W2.4`** | Add `core/src/state/`: pure 6-primitive `StoreBackend`/`StoreClient`, `policy/model.rs`, pure ORM types, `state/events` (`CommandHandler`, `AfterCommitHandler`, `AgentCommand*`); break `store -> turn` (isolate `tools.rs` 15 tools; switch 6 files to `core/`). | `core/src/state/`, `plugins/store/` | `W2.2` | `store`/`postgres_store`/`store_http` `100%` `turn`-free. |
| **`W2.5`** | Add `core/src/pkg/`: `PackageManifest`, `SlotKind`, `SealedBundleV2`, `[provides]`/`[requires]`, `PkgErrorCode`, `UiSlot`/`UiBlockSpec`/`UiPageSpec`/`TrustRing`/`UiManifestValidator` (incl. `validate_view_spec(&Value)`), `SkillMeta`, `PolicyAndStoreSeeder` (no `core/src/ui/` or `core/src/skill/`; imports `CompactionTrigger`/`DoorClass` from `core::{agent,tool}`). | `core/src/pkg/` | `W2.2`, `W2.3` | `core` tests; `0` I/O. |
| **`W2.6`** | Migrate 7 event-only callers off `impromptu_agents` onto `core::state` (`state/events`); delete `ModelsCommandHandler`; move `CommandExecutor`/`verify_one_way_approval` to `store` and `agent/loop` (over `InboxQueue`/`TurnJournal`) to `turn`/agent. | `plugins/agents/src/{command_loop,command_approval,session_commands}.rs`, `plugins/{store,turn}/`, 7 caller manifests | `W2.3`, `W2.4` | `agents` in-degree `10 -> 3`. |
| **`W2.7`** | Drop `shell` G1 edges & `workspace -> turn`: move `loop_breaker.rs` -> `turn`, `net_access.rs` behind `ToolAuthorizer`, `fs` `watched_paths` -> `core::rpc`, `skills` -> `core::tool::PathGuard` + `core::pkg::SkillMeta`, `git`/`workspace`/`net` -> `core::tool`. | `plugins/{shell,fs,net,skills,git,workspace,turn}/` | `W2.5`, `W2.6` | G1 `5 -> 1`; `git`/`workspace` `turn`-free. |
| **`W2.8`** | Add server-side `topic=` (exact `inbox:<ns>:<agent_id>` / `channel:<id>`, bounded `<ns>.*`) and `since` alias to `parse_sse_params` on `GET /api/v1/events`, owner-gated `inbox:` visibility in `read_policy.rs` (no unconditional `is_non_node_handle` entry), `Ring2`/`Ring3a` emit scoping, & `<= 32` direct-inbox fan-out guard (aligns `A1`). | `plugins/store/src/rpc_server/read_policy.rs`, `plugins/store_http/src/{sse,client_sse,handlers}.rs` | `W2.6` | `worker1` & foreign `worker2` get `0` B / opaque denial on `worker10` inbox; cross-ns emit rejected. |
| **`W3.1`** | Carve headless `clients/web/manifest` (`blocks.rs` + `shortcuts` + `arch_pages.rs` + `validate_view_spec` + `ViewSpec` model, `<= 16,000` L, `core/` only); switch `plugins/views/src/` callers onto injected `core::pkg::UiManifestValidator` (`0` `clients/web/manifest` dep); add `clients/web/manifest` workspace member. | `Cargo.toml`, `clients/web/manifest/`, `plugins/services/src/{blocks,shortcuts,contracts/arch_pages}.rs`, `plugins/services/src/shortcuts/`, `plugins/views/src/` (incl. `validate/`, `model.rs`) | `W2.5`, `W2.6` | `clients/web/manifest` -> `core/` only; `views` `0` `clients/web/*` dep. |
| **`W3.2`** | Implement `apply_bundle_overlay_strict` (`FB-3`) + `deprecated_schemas.json` recomposition in `store`, `StaticUiHost` non-embedded `ring1a`/`ring1b` rejection (`FB-1`), and `imp/src/pkg/` (`FB-1`, `FB-2`, resolver, lockfile, `codegen`) + CLI `imp state` (alias `store`), `imp init`, `imp status`, `imp pkg` (permanent `install`/`uninstall`) + permanent `imp install`/`uninstall` aliases. | `imp/src/{pkg,cli}/`, `imp/src/store_seed.rs`, `plugins/store/src/policy/`, `clients/web/src/static_host.rs` | `W2.4`, `W2.5`, `W2.6`, `W3.1` | `T-PKG-05`–`T-PKG-09`, `T-PKG-11`, `T-PKG-12`, `T-PKG-15`. |
| **`W3.3`** | Ship `@imp/core/commands` (`FB-6` p2); delete 8 duplicate Direct-Store adapters; replace `aux_views.ts` `runComputerDirect` with generic `frame.dispatch`. | `clients/web/core/commands.ts`, 8 `plugins/*/ui/` adapters | `W1.3` | `0` duplicate adapters; `T-PKG-13`. |
| **`W3.4`** | Migrate `imp.view@1` to client-side `sources.<k>.read`; retire 3 hardcoded `/api/flywheel/*` `rpc.endpoint`s (`FB-5`). | `clients/web/src/views_render.rs`, `plugins/flywheel/ui/views/flywheel.view.json` | `W3.1` | `0` `rpc.endpoint` in package specs. |
| **`W3.5`** | Detach all `143` `include_*!` UI assets into zero-dep asset packs; enforce scoped `frame.state('commit')` + host `<imp-confirm-gate>` (`FB-7`). | `clients/web/src/frame.rs`, `clients/web/core/transports/frame.ts`, 10 plugin asset registrations | `W3.2` | `include_*!` `143 -> 0`; `T-PKG-10`. |
| **`W3.6`** | Feature-gate `clients/mobile/rust` `EmbeddedDemoServer` (`demo`) + Tier-1 fallback (`FB-8`). | `clients/mobile/rust/`, `clients/mobile/ios/` | `W3.1` | `T-PKG-16` (mobile subset). |
| **`W3.7`** | Add `skills/create-package/SKILL.md` (alias `create-plugin`) + `race` E2E test fixture (not shipped as a default package). | `skills/{create-package,create-plugin,hacking-impromptu,README.md}`, test fixture | `W3.2` | `T-PKG-14` + `0 -> 1 -> 0` install. |
| **`W4.1a`** | Add pure zero-I/O config/data structs + `ConfigProvider`/`ExecPlugins` (`core::pkg`) and `ChildSpawner` (`core::tool`), implement `imp/src/runtime/` (+ `MarkdownProtocol` & inbox binder), and migrate all `plugins/*/src/` + `clients/web/src/` callers (`221` files / `426` direct path refs, plus grouped imports & tests) onto pure structs, injected traits, or local APIs. | `core/src/{pkg,tool}/`, `imp/src/runtime/`, `plugins/*/src/` & `clients/web/src/` callers | `W2.7`, `W2.8`, `W3.2`, `W3.4`, `W3.5` | `0` `plugins/*` or `clients/web/` imports of `core/` I/O modules. |
| **`W4.1b`** | Delete `8,102` L of I/O/supervisor/transport + `core/src/plugin/manifest_parse.rs` `std::fs::{canonicalize,read_dir}` helpers from `core/src/` (now in `imp/src/runtime/`); drop `nix`/`process-wrap`/`dirs`/`shellexpand` & `tokio` I/O features; add `packages/*` workspace glob; tighten `core/` cap to `<= 27,000` L. | `Cargo.toml`, `core/src/`, `core/Cargo.toml`, `imp/src/runtime/`, `imp/tests/architecture_test.rs`, `tools/verify/arch_ratchet.toml` | `W4.1a` | `0` `{std,tokio}::{fs,net,process}` in `core/`; `<= 27,000` L. |
| **`W4.2`** | Split `tape`: opt-in `trace_db` (`sqlite`) + `packages/insights` (`lightbulb`/`friction`/`skill_telemetry`); drop `store` + `rusqlite` from `tape` core. | `plugins/tape/`, `packages/insights/` | `W4.1b` | `tape` `0` `rusqlite`. |
| **`W4.3`** | Split `flywheel`: extract `packages/media`, `ui_latency_health/cdp.rs` (drop `tokio-tungstenite`), `cycle_time_health.rs` -> `trace/*` RPC (drop `rusqlite`), delete `github_http.rs`. | `plugins/flywheel/`, `packages/media/` | `W4.1b` | `flywheel` `0` `rusqlite`/`tokio-tungstenite`. |
| **`W4.4`** | Finish `services` split: `packages/{arch-inspect,auto-update,inbox}`, dedup `blobs.rs` into `store_http`, `computer_approval.rs` -> `computer` + `inbox`, `rbac` checks -> `policy:*`, host setup -> `imp/`. | `plugins/{services,computer,store_http}/`, `packages/{arch-inspect,auto-update,inbox}/`, `imp/src/` | `W4.1b` | `services` monolith retired. |
| **`W4.5`** | Finish `agents`: move `mcp_tools_lead.rs` + `cron_trigger_*` out; migrate `acp, claude, codex` off `impromptu_agents` onto `core::agent` (`plugins/agents/src/wire.rs`, `1,131` L) + `contract:agent_runtime@1`; feature-gate `acp, claude, codex, computer, diff` + `EngineCommand::Flywheel` in `imp/Cargo.toml`; clear `external-only` on `store_http`. | `plugins/{agents,acp,claude,codex}/`, `plugins/store_http/plugin.toml`, `imp/Cargo.toml`, `imp/src/cli/mod.rs` | `W4.4` | `agents` in-degree `3 -> 0`. |
| **`W4.6`** | Split `swarm` & wire `SwarmProtocol` (`trait Protocol { bind, on }`, sole default, Solo = Swarm of 1): drop `swarm -> knowledge` (**G1 = 0**), extract `packages/spawn` (`spawn/` + `actor_bridge/`), narrow 7 `reads: ['*']`, migrate `store.commit.before` -> `policy:*` (aligns `A4`). | `plugins/swarm/`, `packages/spawn/` | `W4.1b` | G1 `0`; `reads: ['*'] <= 1`; Solo + multi-agent green. |
| **`W5.1`** | Split `knowledge` (`memory.rs` + `dream.rs` `Compactor`, aligns `A5`); unify `quota_*` under `schema:telemetry.quota@1`; switch remaining `-> store`/`-> turn`/`-> models` callers onto `core::{state,tool,agent}` (incl. `postgres_store`). | `plugins/{knowledge,telemetry,models,gemini,postgres_store,cron,diff,feedback,github,mcp,tasks,views}/` | `W4.2`–`W4.6` | `0` sibling package code edges (`73 -> 0`). |
| **`W5.2`** | Uninstallable `workbench`: remove `WORKBENCH_PLUGIN`/`WORKBENCH_SIBLING_*` from `clients/web/manifest`; narrow `workbench.omnibox` `reads: ['*']`; make all `packages/*` `optional = true` in `imp/Cargo.toml`; enable Guardrail 3 CI boot tests. | `clients/web/manifest/`, `plugins/workbench/`, `imp/Cargo.toml`, `tools/verify/` | `W5.1` | `reads: ['*'] = 0`; `T-PKG-02` green. |
| **`W5.3`** | Delete legacy `clients/web/src/api_*.rs` + 20 uncounted domain/RPC files (up to `59,457` L) post-`StaticUiHost` soak. | `clients/web/src/`, `clients/web/Cargo.toml` | `W5.2` | `ui_domain_api_loc = 0`; `ui/` `0` pkg deps. |
| **`W5.4`** | Relocate `plugins/*` -> `packages/*` (assembling `state/store` from `store`+`store_http` and `packages/agent` from `turn`+`tape`+`compaction`+`agent/loop`); enforce all §2.8 caps. | `Cargo.toml`, `packages/`, `tools/verify/arch_ratchet.toml` | `W5.3` | 5-dir root live; `T-PKG-01` green. |
| **`W5.5`** | Delete transitional shims: `imp-bundle.toml` v1, legacy `imp plugin` alias (**keeping** `imp pkg {install,uninstall}`, `imp {install,uninstall}`, and `imp store`!), `skills/create-plugin` + `scaffold.py`, legacy `plugins_data_dir()` loader. | `imp/src/{pkg,cli}/`, `skills/create-plugin/` | `W5.4` | All `T-PKG-01`–`T-PKG-16` green. |

<!-- mdformat on -->

### 7.4 Monotonic Ratchet Trajectory

> **Note (2026-12-30):** All LOC-based caps and ratchets (including the
> `core/src/` LOC ceiling and `ui_domain_api_loc`) have been removed. The table
> below records the original 2026-12-27 migration trajectory; structural gates
> (`l2_sibling_dep_edges = 0`, `ui_plugin_dep_count = 0`) remain enforced in
> `tools/verify/arch_ratchet.toml`.

<!-- mdformat off(reason: standard GFM table rendering) -->

| Metric | `[HEAD]` | `W0` | `W1` | `W2` | `W3` | `W4` | `W5` |
|---|---:|---:|---:|---:|---:|---:|---:|
| `core/src/` LOC (pure-traits cap post-`W4`) | `16,847` | `16,847` | `16,847` | `<= 35,102` | `<= 35,102` | `<= 27,000` | `<= 27,000` |
| `core/src/` I/O modules (`{std,tokio}::{fs,net,process}`) | `8,102` L | `8,102` L | `8,102` L | `<= 8,102` L | `<= 8,102` L | `0` | `0` |
| OSS direct sibling edges (`plugins`/`packages`) | `73` | `73` | `65` | `<= 50` | `<= 50` | `<= 25` | `0` |
| OSS `l2_sibling_dep_edges` (G1) | `6` | `6` | `5` | `1` | `1` | `0` | `0` |
| `store`/`postgres_store`/`store_http` trans. `turn` | `3/3` | `3/3` | `3/3` | `0/3` | `0/3` | `0/3` | `0/3` |
| `impromptu_agents` direct in-degree | `10` | `10` | `10` | `3` | `3` | `0` | `0` |
| `include_*!` of `ui/` in non-asset crates | `143` | `143` | `143` | `143` | `0` | `0` | `0` |
| Duplicate Direct-Store TS adapters | `8` | `8` | `8` (0 drift) | `8` | `0` | `0` | `0` |
| `imp.module@1` blocks (no new w/o sign-off) | `27` | `<= 27` | `<= 27` | `<= 27` | `<= 27` | `<= 27` | `<= 27` (ceiling) |
| `reads: ['*']` blocks | `8` | `8` | `8` | `8` | `8` | `<= 1` | `0` |
| `@imp/core/host/client` in package UIs | `9` | `9` | `9` | `9` | `<= 1` | `<= 1` | `0` |
| Expanded G10 `ui_domain_api_loc` | `59,457` | `59,457` | `59,457` | `59,457` | `<= 59,457` | `<= 59,457` | `0` |
| `ui/` direct `packages/*` deps | `10` | `10` | `10` | `10` | `<= 10` | `<= 10` | `0` |
| Unconditional `packages/*` in `imp` | `31` (plugins) | `31` | `31` | `<= 31` | `<= 31` | `<= 25` | `0` |

<!-- mdformat on -->

--------------------------------------------------------------------------------

## 8. Formal Invariants, Adversarial Behavioral Test Matrix & Open Decisions

### 8.1 Formal Invariants (`INV-PKG-01`–`INV-PKG-18`)

Every invariant below maps symmetrically to the adversarial behavioral test
oracles `T-PKG-01`–`T-PKG-16` in §8.2 (an edge `(INV, T)` appears here if and
only if it appears in §8.2; zero orphan invariants, zero orphan tests).

<!-- mdformat off(reason: standard GFM table rendering) -->

| ID | Scope | Invariant Statement | Enforcement Layer | Test Oracle |
|---|---|---|---|---|
| `INV-PKG-01` | Depth-1 Star DAG | `core/` and `clients/web/` NEVER import `packages/*` (only `imp/` MAY list `packages/*` as `optional = true`). Every `packages/*` Rust crate depends **only** on `core/` — NEVER `imp/`, `clients/web/*`, `tools/eval/`, `clients/mobile/rust`, `clients/mobile/push-relay`, or any sibling `packages/B` via Cargo, build graph, TS/JS imports, or `/api/<other>/*` literals. | `doctor.sh` (`boundary-core-pkg-dag`) + `check_g1_dag` | `T-PKG-01` |
| `INV-PKG-02` | Pure `core/` & No `utils/` | `core/src/` holds strictly 5 pure trait/type modules (`state`, `agent`, `protocol`, `tool`, `pkg`; no `core/src/ui/` or `core/src/skill/`), `0` I/O post-`W4`, and `<= 27,000` L (replacing legacy mixed `16,850` L). `skills/` has `0` Rust files. Every dir meets §2.8. Top-level `utils/`, `util/`, `common/`, `helpers/`, `shared/`, `contracts/`, and `packages/{default,solo,core-tools}/` are forbidden. `0` new external Cargo crates. | `doctor.sh` (`core-dir-budgets`, `11p`) + `imp/tests/architecture_test.rs` | `T-PKG-01` |
| `INV-PKG-03` | Zero-Package & Minimal Boot | `imp` compiles with `0` `packages/*` crates resolved (`workbench` absent), boots `imp ui` (`enabled: []`, `0` console/network errors) + `imp pkg`/`status`/`inspect`, and exits cleanly with missing-provider diagnostics for `imp state`/`imp agent`. With `packages/{store,agent,swarm}` only (no `workbench`), `imp state --http`, `imp ui`, and `imp agent` (Swarm of 1) boot and pass health checks. | CI `zero-package-boot` + `ui/host` | `T-PKG-02` |
| `INV-PKG-04` | Intra-`core` & `Protocol` Isolation | `core::protocol`, `core::state`, and `core::agent` have `0` cross-imports. `trait Protocol` has strictly `bind(&self) -> Binding` and `on(&self, event: &Event) -> Vec<Action>` (zero `&StoreView`; `Store` injected at construction). `packages/agent` is `rusqlite`-free; `ui/` reaches `imp state` strictly over HTTP/SSE. `imp/src/pkg/` fails closed when a required validator/seeder hook is omitted. | `cargo metadata` + `doctor.sh` + `imp/src/pkg/` | `T-PKG-03` |
| `INV-PKG-05` | `Compactor` Contract | Every `Compactor` declares non-empty `triggers` (`tool.done`, `turn.done`, `high_water`, `scope.closed`, `idle.tick`) and pure `should_run` (returning `Skip` when `in_compaction == true`). Host rejects outputs violating `budget`, mutating `pinned`, splitting `pair_group`, or breaking `derived_from.len() + sources_elided == folded_count`, joins IFC labels monotonically, and falls back to `packages/agent`'s minimal `Compactor` on `high_water` failure/timeout. | `imp/` host wrapper + `packages/agent` | `T-PKG-04` |
| `INV-PKG-06` | Single-Dir Atomic Lifecycle | Every installed package writes files strictly inside `~/.config/impromptu/packages/<name>/` (plus host-owned `packages.lock.toml`, `packages/.generated/{mvp_plugins,deprecated_schemas}.json`, and `config.toml`); `0` files scatter into sibling dirs. `imp pkg {install,uninstall}` and permanent aliases `imp {install,uninstall}` are idempotent, atomic via same-FS `rename(2)`, roll back on failure, and clean stale `.staging/*` on restart. | `imp/src/pkg/` installer + `.lock` | `T-PKG-05` |
| `INV-PKG-07` | Fail-Closed Parsing & Archive | `package.toml` and `SealedBundleV2` enforce `deny_unknown_fields`, `<= 64 KiB`, reserved names/namespaces, no silent built-in shadowing, streaming-capped archive bounds (`32 MiB` file / `128 MiB` total / `4096` entries), and reject symlinks, hardlinks, special files, traversal, control chars (`c.is_control()`) in paths, duplicate/extra/missing entries, and self-listed `imp-bundle.toml`. | `imp/src/pkg/` parser + `plugin_archive` | `T-PKG-06` |
| `INV-PKG-08` | Six-Slot Isolation | Every slot conforms to §3.5 (`0` `cmd` in `ui`/`skill`, `0` `turn.*`/`step.*`/`model.*`/`store.commit.before` in `protocol`/`tool`/`state`, explicit `VALID_DOOR_SLUGS`, `11d1` `[setup]` on providers, no secrets in `argv`). Each executable slot runs in its own PID with its own `[capabilities]` and `[[setup.secrets]]`; a crash in one slot never kills sibling slots. | `imp/src/pkg/` validator + `core::plugin` supervisor | `T-PKG-07` |
| `INV-PKG-09` | Declarative `[requires]` | Cross-package deps reference only `contract:`/`protocol:`/`schema:` `@<major>` (never `package:<name>`). Every `[provides]` is backed by a real contract, owned `[slots.protocol]` (`<ident>` matches `<ns>`, `<name>`, or `<ns>.*`), or owned schema. `default_provider` never restricts swappability and never installs silently. Hard cycles fail (`E_PKG_DEP_CYCLE`); uninstalling a sole required provider fails (`E_PKG_REQUIRED_BY`) without `--cascade`/`--force`; `[requires]` grants `0` implicit `Store` privilege. | `imp/src/pkg/` resolver + `Store` `policy:rbac` | `T-PKG-08` |
| `INV-PKG-10` | Server-Derived `TrustRing` | `TrustRing` is derived strictly from install provenance (never self-asserted in manifests). `mvp_plugins.json` is emitted by `imp/src/pkg/` with Stage-A filtering (`FB-1`); external packages are always `sandboxed` (`ring2`/`ring3a`/`ring3b`), and `StaticUiHost` rejects any `ui_dir` entry claiming `ring1a`/`ring1b` absent from the embedded manifest. | `imp/src/pkg/` + `clients/web/manifest` + `StaticUiHost` | `T-PKG-09` |
| `INV-PKG-11` | UI Slot Purity & Validators | `[slots.ui]` has `0` `cmd`, `0` `include_*!` in non-asset Rust crates, resolves `ui/` paths relative to package root, matches `plugin_block_prefix(namespace)`, enforces `offline = "online_only"` on `imp.frame@1`/`mcp.app@2026-01-26`/streams, requires `icon` + `frame_entry` on `mode = "frame"` pages, enforces `is_wildcard_scope` on non-Ring-1, and strips `imp.module@1` outside `Ring1a`/`Ring1b` and `imp.frame@1` on `Ring3b`/tainted. | `clients/web/manifest` + `imp/src/pkg/` + `doctor.sh` | `T-PKG-09`, `T-PKG-10` |
| `INV-PKG-12` | Confused-Deputy Defense | `FrameBridgeMsg` has `0` `frame.confirm` and withholds `clients/web/core/host/` and `clients/web/shell/`. `Ring2`/`Ring3a` writes stay confined to declared `<ns>` scopes (never `policy:*` or sibling namespaces). Every `one_way`, human-only/judge-gated, `endorse`/`declassify`, or `MPA` action triggers a host-rendered `<imp-confirm-gate>` (`isTrusted`, `<= 1` active/frame) using `Store`-fetched copy and `max(declared, requested)` door. `Ring3b` allows `0` commits and `0` dispatches. | `ui/host` frame bridge + `Store` `policy:*` | `T-PKG-10` |
| `INV-PKG-13` | Strict `policy:*` Overlays | `apply_bundle_overlay_strict` requires `Owner` auth (on both install and overlay-bearing uninstall), enforces `_`-prefix-free namespaces, rejects `replace_defaults`, explicit `false` on monotonic booleans (`enforce_leases`, `enforce_registered_schemas`, `require_non_empty_edge_kinds`), global RBAC/`guest_*` mutations, and any non-`<ns>` entry or overwrite of existing kinds/machines (`FB-3`). Recomposition folds `base_policy` + persisted retained deprecated schema stubs + enabled packages' declared `policy_overlay` files in lexicographic `namespace` order via CAS (rolling back `5(b)` on `5(c)` failure and aborting uninstall before disk delete on CAS failure); uninstall with live `<ns>.*` nodes under `enforce_registered_schemas` persists them read-only/deprecated across later installs. | `imp/src/pkg/` + `imp state` (`is_owner` + CAS) | `T-PKG-11` |
| `INV-PKG-14` | Snapshot Retention & Evolution | `imp uninstall` NEVER deletes or mutates immutable `ac.protocol` snapshot nodes (`INV-AC-03`) or user `ac.move` records. Updating `PROTOCOL.md` publishes an immutable `v2` snapshot (`extends: Some(v1_id)`) without altering active scopes. When `scope.protocol_ref` is outside `[slots.ui].protocol_refs`, the host falls back to Tier-1 `imp.view@1` or the generic `ac.move` inspector. | `imp/src/pkg/` + `imp state` + `ui/host` | `T-PKG-11`, `T-PKG-12` |
| `INV-PKG-15` | Deterministic `.d.ts` Codegen | `imp pkg codegen` is pure, deterministic, zero-npm, and emits `0` runtime JS over the bounded §4.2 JSON Schema subset (`<= 12,288` B, depth `<= 16`, steps `<= 4,096`). Unsupported keywords, external/cyclic `$ref`, and prototype keys fail closed (`E_PKG_SCHEMA_INVALID`); stale `ui/types.gen.d.ts` fails `E_PKG_CODEGEN_STALE`. | `imp/src/pkg/` codegen + `doctor.sh` | `T-PKG-12` |
| `INV-PKG-16` | Canonical Direct-Store SDK | All package UIs dispatch commands via `@imp/core/commands` emitting `id: "cmd:<clientOpId>"`, `tags: ["agent_command", "status:queued"]`, and `AgentCommandBody` (`op`, `door`, `params`, `client_op_id`) — `0` `cmd-` drift and `0` duplicate adapters (`FB-6`). Package `imp.view@1` specs use `sources.<k>.read` only (`0` hardcoded `rpc.endpoint`, `FB-5`). | `@imp/core/commands` + `clients/web/manifest` + `doctor.sh` | `T-PKG-13` |
| `INV-PKG-17` | Toggles, Hot-Reload & Pinning | Per-slot `enable`/`disable` and the 5 hot-reload paths affect only the targeted slot (UI stays live with `host.availability` on subprocess restart; active `system[1]` stays frozen). `imp pkg pack --reproducible` is byte-deterministic; `Ring2` packages reject boot/mount on any `packages.lock.toml` `package_sha256` mismatch (no silent in-place watch reload). | `imp/src/pkg/` + `PluginReloadHandle` + `StaticUiHost` | `T-PKG-14`, `T-PKG-15` |
| `INV-PKG-18` | Mobile Fallback & Option B Purity | `clients/mobile/rust` without `demo` links `0` domain packages; downloaded package JS never enters iOS Zone A; `requires_tier1_fallback = true` mandates a seeded Tier-1 `imp.view@1` for direct-Store iOS (`FB-8`). `imp state` stays `100%` pure Option B (`0` domain plugins, `0` `--dialect`), and `specs/packages.md` + `imp/src/pkg/` stay `100%` OSS-pure. | `imp/src/pkg/` + `clients/mobile/` + `pre_push_audit.sh` | `T-PKG-16` |

<!-- mdformat on -->

### 8.2 Adversarial Behavioral Test Matrix (`T-PKG-01`–`T-PKG-16`)

Tests exercise real public boundaries (no mocked internal helpers): `imp/src/pkg/`
against temp `XDG_CONFIG_HOME` + `MemoryBackend`/`SqliteBackend` +
`imp state --http`, `StaticUiHost` + headless browser/CDP for `<imp-frame>` and
`<imp-confirm-gate>`, `cargo metadata` + `tools/verify/doctor.sh --strict` for
build-graph gates, and `CommandExecutor` for `agent_command` round-trips.

<!-- mdformat off(reason: standard GFM table rendering) -->

| Test ID | Covers | Adversarial Scenario | Exact Pass Oracle |
|---|---|---|---|
| `T-PKG-01` | `INV-PKG-01`, `INV-PKG-02` | Inject: (a) `packages/a -> packages/b` Cargo dep, (b) `packages/a -> impromptu_eval` or `clients/web/manifest`, (c) `packages/a/ui` importing `packages/b/ui` or `/api/b/foo`, (d) `ui/ -> packages/a`, (e) top-level `utils/`/`contracts/`, `packages/{default,solo,core-tools}/`, `core/src/ui/`, `core/src/skill/`, or a `.rs` file in `skills/`, (f) `std::fs` or `rusqlite` in `core/src/` (post-`W4`), (g) `core/src/` exceeding `27,000` L (or a sub-cap), (h) a new external crate in `imp/Cargo.toml`. | `doctor.sh --strict` / `architecture_test` exits non-zero naming each exact violation; clean tree exits `0` within all §2.8 caps. |
| `T-PKG-02` | `INV-PKG-03` | (1) Build `imp --no-default-features --features "ui"`; boot `imp ui` + run `imp pkg list`/`status`/`inspect`/`state`/`agent` with empty `XDG_CONFIG_HOME`. (2) Build with `--features "ui,pkg-store,pkg-agent,pkg-swarm"` (no `workbench`); boot `imp state --http` (and alias `imp store`), `imp ui`, `imp agent` (Swarm of 1); run `imp install`/`imp uninstall` and `imp pkg install`/`imp pkg uninstall` on `race-1.0.0.tar.gz`. | (1) `0` `packages/*` in `cargo metadata`; `GET /api/mvp/plugins` `200` with `enabled: []` and `0` `workbench` refs; `0` console/`404`/`500` errors; `imp state`/`agent` exit cleanly naming missing contract. (2) Swarm-of-1 boots cleanly; `0 -> 1 -> 0` lifecycle succeeds via both command forms without restarting `imp state`. |
| `T-PKG-03` | `INV-PKG-04` | Inspect `cargo metadata` for `clients/web/*` and every `packages/*` plus `use` edges inside `core/src/`. Run an in-memory `trait Protocol` (`bind` + `on`, zero `Store`), run `agent/loop` with stub `InboxQueue` + stub `Agent` (no `state/store` linked), test `GET /api/v1/events?topic=inbox:swarm:worker1` vs. `worker10` (plus foreign `worker2` requesting `inbox:swarm:worker10`), and call `imp/src/pkg/` on a `[slots.ui]` package with `UiManifestValidator = None`. | Every `packages/*` and `clients/web/*` depends only on `core/`; `0` imports among `core::protocol`, `core::state`, and `core::agent`; `packages/agent` has `0` `rusqlite`; `bind()` mints `AgentId`; `worker1` receives `0` bytes for `worker10` and `worker2` gets `0` events / `OPAQUE_PERMISSION_DENIED`; missing hook fails closed. |
| `T-PKG-04` | `INV-PKG-05` | Register 5 `Compactor`s (`tool.done`, `turn.done`, `high_water`, `scope.closed`, `idle.tick`) plus adversarial `Ring2` compactors that: (a) return `RunBlocking` when `in_compaction = true`, (b) exceed `max_output_bytes`, (c) drop a `pinned_item_id`, (d) split a `pair_group`, (e) forge/duplicate `derived_from` or misreport `sources_elided`, (f) sleep past `max_wall_ms` on `high_water`. | Each valid compactor fires only on its declared trigger; (a)–(e) are rejected with `pinned` slot digests byte-identical; (f) falls back to `packages/agent`'s fallback `Compactor` within budget; `sources_elided > 0` sets `ac_lineage:partial` + `UntrustedExternal`; IFC label equals join of folded inputs. |
| `T-PKG-05` | `INV-PKG-06` | Install `race`, snapshot full `XDG_CONFIG_HOME` & `XDG_DATA_HOME` tree, re-install identical archive, simulate crash/failure at step 5 (`Store` CAS error) and step 6 (lockfile write error) during upgrade from `1.0.0` to `1.1.0`, leave orphan `.staging/` dir, then run `imp uninstall race`. | Zero files created outside `packages/race/` (+ lock/generated/`config.toml`); re-install is no-op exit `0`; failed upgrade leaves `1.0.0` intact and `policy:*` unchanged; startup sweeps orphan `.staging/`; uninstall removes `packages/race/` completely with `0` orphans. |
| `T-PKG-06` | `INV-PKG-07` | Feed `imp install`: unknown TOML key, `schema_version = 1` with `kind = "package"`, `> 64 KiB` `package.toml`, `name = "providers"` / `"local"` / `"__proto__"`, `namespace = "work-calculus"` (hyphen), silent shadow of `Ring1a` `tasks`, symlink, hardlink, FIFO, `../escape`, path containing `\n`/`\r` control char, `imp-bundle.toml` inside `[[files]]`, extra unlisted file, `129 MiB` gzip bomb, wrong `target` triple. | Every case fails closed with the exact §3.9 error code (`E_PKG_MANIFEST_INVALID`, `E_PKG_RESERVED_NAME`, `E_PKG_ARCHIVE_UNSAFE`, `E_PKG_DIGEST_MISMATCH`, `E_PKG_TARGET_MISMATCH`), zero `Store` writes, and empty `.staging/`. |
| `T-PKG-07` | `INV-PKG-08` | Attempt: `cmd` in `[slots.ui]`, `turn.start` and `store.commit.before` in `[slots.protocol]`/`[[slots.tool]]`, missing `door` on `[[tools]]`, `model_provider` with `default_enabled = true` or missing `[setup]`, secret ref in `argv`, cross-slot secret read (`race_tool_bench` inspecting `race_coord`'s secret env var), and `SIGKILL` on `race_tool_bench`. | All invalid manifests fail `E_PKG_SLOT_VIOLATION`; distinct PIDs verified; sibling secret env var is absent; `race_coord` and `race/ui` remain healthy after `race_tool_bench` is killed. |
| `T-PKG-08` | `INV-PKG-09` | Test: (a) `requires = ["package:git"]`, (b) unbacked `provides = ["schema:race.fake@1"]` and `Ring2` package `evil` claiming `provides = ["protocol:tasks@1"]` with a `[slots.protocol]` slot, (c) missing `contract:diff_provider@1` with `default_provider = "git"` (decline prompt vs. satisfy with alternate `jujutsu` provider), (d) hard cycle `A <-> B` vs. optional cycle `A <-> B`, (e) `imp uninstall git` while sole provider vs. with `--cascade`, (f) reading `tasks` node after declaring `requires = ["schema:tasks.task@1"]` without `reads`/RBAC grant. | (a) rejected; (b) `E_PKG_PROVIDES_UNBACKED`; (c) decline fails `E_PKG_UNSATISFIED_REQ` with `0` downloads, alternate provider satisfies with `0` consumer edits; (d) hard fails `E_PKG_DEP_CYCLE`, optional passes; (e) fails `E_PKG_REQUIRED_BY`, `--cascade` disables dependent atomically; (f) denied by RBAC. |
| `T-PKG-09` | `INV-PKG-10`, `INV-PKG-11` | Install external package attempting `ring = "ring1a"` / `trust = "first-party"`, `imp.module@1` offer, `name = "race_ui"` with `kind = "race.board"`, `imp.frame@1` with `offline = "interactive"`, `mode = "frame"` missing `icon` or using `widget` or `frame_entry = "dist/board.js"`, `Ring2` `writes = ["agent_command:race:*"]`, and hand-edit `ui_dir/mvp_plugins.json` to claim `ring1a`. Also test `Ring1a` with `agent_command:race:*` and `Ring3b` with `imp.frame@1` + `imp.view@1`. | All invalid/spoofed cases rejected (`deny_unknown_fields`, `unowned_kind_prefix`, `invalid_offline_mode`, `capability_denied`, `StaticUiHost` rejects forged `ring1a`); `Ring1a` accepts `agent_command:race:*`; `Ring3b` keeps only `imp.view@1` and strips `mode = "frame"` page. |
| `T-PKG-10` | `INV-PKG-11`, `INV-PKG-12` | From a mounted `Ring2` `<imp-frame>`: (a) import `@imp/core/host/client`, (b) send forged `{ v: 1, type: "frame.confirm" }`, (c) commit to `policy:rbac` and `tasks:1`, (d) dispatch `one_way` `race.select_winner` spoofing `door: "read"` and misleading label `"Click to refresh"`, (e) flood 5 concurrent `one_way` prompts, (f) attempt commit from `Ring3b`. | (a) blocked by importmap/CSP; (b) dropped by `FrameBridgeMsg` guard; (c) rejected locally with `E_CAP_DENIED` (`0` `Store` writes); (d) opens host `<imp-confirm-gate>` showing `Store`-fetched target + `one_way` + `params_sha256` (never `"Click to refresh"`), commits only on `isTrusted` confirm; (e) prompts 2–5 return `E_BUSY`; (f) `0` commits/dispatches. |
| `T-PKG-11` | `INV-PKG-13`, `INV-PKG-14` | Submit `policy_overlay` files with: (a) non-`Owner` caller, (b) `replace_defaults = true` or explicit `"enforce_leases": false`, (c) `rbac.tenancy` or `guest_write_allow_tags` change, (d) overwriting `tasks.task` in `policy:graph_schema`, (e) `foo` then `foo_bar` (and `foo` with `emit_allow = ["foobar"]`) plus `Ring2` `name = "work-calculus"` claiming `namespace = "wc"`, (f) simulated `5(c)` `view_class` CAS failure after `5(b)`. Then install valid `alpha` (with custom `policy_overlay = "protocol/custom.json"`) and `beta` in both orders (`alpha,beta` vs. `beta,alpha`), write a live `alpha.item` node + `ac.move`, attempt non-`Owner` `imp uninstall alpha` and simulated CAS-failing uninstall, then `Owner` `imp uninstall alpha`, followed by `imp install gamma`. | (a)–(d) fail `E_PKG_OVERLAY_DENIED` with `0` `Store` writes; (e) `foo_bar` and `Ring2` `wc` fail `E_PKG_RESERVED_NAME`, `foobar` fails `E_PKG_SCOPE_ESCAPE`; (f) rolls `policy:*` back to prior overlay set and deletes `.staging/`; both install orders produce byte-identical `PolicyDocBundle`; non-`Owner` and CAS-failing uninstalls abort leaving `packages/alpha/` and `policy:*` intact; `Owner` uninstall retains `ac.protocol` + `ac.move` intact, keeps `alpha.item` schema read-only/deprecated (reads pass, new writes fail) **both immediately and after `imp install gamma`**, and leaves `beta` untouched. |
| `T-PKG-12` | `INV-PKG-14`, `INV-PKG-15` | Run `imp pkg codegen` twice with shuffled JSON object keys; feed `pattern`, external `$ref`, cyclic `$ref`, 20-level acyclic `allOf` diamond (`> 4,096` steps), and `__proto__` property; mutate 1 char of `ui/types.gen.d.ts` and run `validate --strict`; mount `race@1` UI against a scope referencing `race@2` (`extends: v1`). | Identical `.d.ts` bytes across runs (`0` runtime JS); adversarial schemas fail `E_PKG_SCHEMA_INVALID`; mutated `.d.ts` fails `E_PKG_CODEGEN_STALE`; `race@2` scope renders Tier-1/generic `ac.move` fallback with mismatch banner (never crashes or mis-renders). |
| `T-PKG-13` | `INV-PKG-16` | Call `dispatchCommand` over both `StoreTransport` and `FrameTransport` for `tasks.pipeline.control` (incl. `reset_breaker` and bulk `unpark_all` with `door: "one_way"`) and `tasks.nudge`; scan `packages/*/ui/` for `cmd-` and duplicate adapters; validate a package `imp.view@1` containing `rpc.endpoint = "/api/flywheel/dashboard"`. | Committed nodes have `id: "cmd:<clientOpId>"`, `tags: ["agent_command", "status:queued"]`, valid `AgentCommandBody`, and succeed through `CommandExecutor`; `0` `cmd-` literals; package `imp.view@1` with `rpc.endpoint` is rejected, `sources.<k>.read` renders client-side. |
| `T-PKG-14` | `INV-PKG-17` | Run `imp pkg disable race/ui` (verify headless `race/protocol` + `race/tool/bench`), re-enable, then on a `Ring3a --link` package sequentially modify: (a) `ui/dist/board.js`, (b) `ui/race.view.json`, (c) `protocol/PROTOCOL.md` (`v2`), (d) `race_coord` binary, (e) `skill/race/SKILL.md`. | Each reload updates only its own boundary; (a) bumps `sha16`/`ui_version` without restarting `race_coord`; (b) updates via SSE with `0` SW swap; (c) keeps active `v1` scope `system[1]` byte-identical; (d) delivers `host.availability` `starting -> ready` while `race_tool_bench` PID stays unchanged; (e) applies on next turn boundary. |
| `T-PKG-15` | `INV-PKG-17` | Run `imp pkg pack --reproducible` twice across different mtimes/UIDs/dirs; flip 1 executable bit and re-pack; install `Ring2` `race`, then tamper 1 byte of `packages/race/ui/dist/board.js` (and separately `bin/race-coord`, `skill/race/SKILL.md`, and `protocol/PROTOCOL.md`, plus drop an unexpected extra file `extra.txt`) on disk and run `imp pkg verify` + boot. | Reproducible tarballs and `package_sha256` are byte-identical; flipping exec bit changes `package_sha256`; tampered `Ring2` package fails `E_PKG_DIGEST_MISMATCH`, is not mounted, and never spawns `race-coord`. |
| `T-PKG-16` | `INV-PKG-18` | Build `clients/mobile/rust` without `demo`; validate a `protocol_refs` package missing a Tier-1 `imp.view@1` offer; open `race` in direct-Store iOS mode (no `/api/frame` endpoint); run `pre_push_audit.sh` and `doctor.sh --strict` (incl. `11k`/`11l`/`11o`) and check `imp state` routes. | `clients/mobile/rust` (no `demo`) links `0` domain packages; missing Tier-1 fails validation; direct-Store iOS renders seeded `view_class` `imp.view@1` with `0` JS in Zone A; `imp state` has `0` domain routes or `--dialect`; OSS audit exits `0` with `0` leaks. |

<!-- mdformat on -->

### 8.3 Open Decisions for Sign-Off (`OD-PKG-01`–`OD-PKG-04`)

<!-- mdformat off(reason: standard GFM table rendering) -->

| ID | Decision | Options | Recommendation | Blocks |
|---|---|---|---|---|
| **`OD-PKG-01`** | **Physical directory relocation timing** (`plugins/*` -> `packages/*`) | **(A)** Metadata-first in `W0`–`W4`, new modules (`core/src/{state,agent,protocol,tool,pkg}/`, `imp/src/{pkg,runtime}/`, `clients/web/manifest/`) born in their final homes, bulk relocation of `plugins/*` -> `packages/*` in `W5.4`. **(B)** Relocate each existing crate immediately when touched in `W2`–`W4`. **(C)** Keep existing crates under `plugins/` indefinitely. | **(A)** — zero churn to in-flight Option B/multi-user changes while landing the exact 5-dir root in `W5` without a permanent split-brain tree. | `W2` |
| **`OD-PKG-02`** | **`Ring2`/`Ring3a` own-namespace wildcard scopes** (`<ns>:*`, `agent_command:<ns>:*`) | **(A)** Keep `[HEAD]` `is_wildcard_scope` strict: `Ring2`/`Ring3a` list concrete non-wildcard scopes only; `<ns>:*` and `agent_command:<ns>:*` stay `Ring1a`/`Ring1b`-only. **(B)** Allow `Ring2`/`Ring3a` to use `<ns>:*` and `agent_command:<ns>:*` strictly for their own `package.namespace` (still banning `"*"` and cross-namespace `:*`). | **(A)** at launch — zero weakening of `blocks.rs` `[HEAD]` and makes install-time disclosure enumerate every exact command a `Ring2` UI can fire; revisit **(B)** only if a real package exceeds ~32 concrete scopes. | `W3` |
| **`OD-PKG-03`** | **New 1P UI paradigm gate & `external-only` Cargo features** | **(A)** Default all new 1P packages to Tier 1 `imp.view@1` / Tier 2 `imp.frame@1` (owner sign-off required for any new `imp.module@1`), put `acp, claude, codex, computer, diff` behind opt-in Cargo features in `imp`, and clear `external-only` on `store_http`. **(B)** Allow 1P packages to add `imp.module@1` freely and keep all 5 linked by default. | **(A)** — 1P packages dogfood the exact same sandboxed `SyncTransport` seam as 3P packages, and `imp/Cargo.toml` matches `plugin.toml` `distribution` truthfully (and moves straight toward zero-package boot). | `W0` / `W4` |
| **`OD-PKG-04`** | **Ed25519 signing & remote registry resolution** | **(A)** Ship `W3` with `apply_bundle_overlay_strict` + `ProtocolSnapshot` seeding + SHA-256 `packages.lock.toml` + local/Git/configured-registry `imp install` immediately; add optional Ed25519 detached signatures (reusing `clients/mobile/rust`'s signing pattern) as a follow-up. **(B)** Block `W3` on mandatory Ed25519 signing + a remote registry protocol. | **(A)** — unblocks `FB-1`–`FB-8` and `imp install` immediately with zero new Cargo dependencies, while keeping `package_sha256` ready as the canonical signed payload. | `W3` |

<!-- mdformat on -->

<!-- enableFinding(SNIPPET_EM_DASH) -->
<!-- enableFinding(LINE_OVER_80) -->
