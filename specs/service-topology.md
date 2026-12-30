---
title: Decoupled Service Topology (imp state, agent, ui)
status: active
summary: Single-binary imp {state, agent, ui}, pure 6-primitive Store (Option B), data-driven schemas/ACLs, and client-side views.
updated: 2026-12-30
---

# Decoupled Service Topology: `imp {state, agent, ui}`

Architecture, wire/security contract, coupling-seam audit, and incremental
cutover plan for severing the direct coupling between Impromptu's UI and agent
runtime while keeping `imp state` a 100% pure, domain-agnostic 6-primitive
Store. Web PWAs, desktop shells, native mobile/Watch apps, CLIs,
chat/issue-tracker bridges, and AI/tool agents all connect to neutral, passive
`imp state` (`--http` / `--listen`) as authenticated peers over one versioned
HTTP/SSE contract, shipped from **one `imp` binary** with three minimal
subcommands: `imp state`, `imp agent`, and `imp ui`. Coordination flavors such
as `packages/swarm` are client/agent-side peer conventions and UI view plugins
over the 6 primitives — never server-side domain plugins or `--dialect` flags
inside `imp state`.

Status: **Active** — approved on 2026-12-26 and locked to **Option B** on
2026-12-27: `imp state --http` is a 100% pure, domain-agnostic 6-primitive
Store binary (`Node`, `Edge`, `Event`, `Table`, `Lease`, `Blob`) with **zero
`--dialect` flag**, **zero mounted domain plugins**, and **zero server-side
domain projections**. Schemas and RBAC/ACL policies live strictly as
declarative data inside the Store itself, and Web PWA / iOS / CLI / `imp agent`
peers compute domain views client-side directly over the 6 primitives
(`/api/v1/{query,read,table_revs,commit,events}` + local cache). Baseline
LOC/route/line-number inventories below reflect the direct `HEAD` audit of
`imp/`, `packages/*`, `clients/web/`, `clients/mobile/`, and `tools/verify/` on 2026-12-25 (with
early `S0` pieces already landed at `HEAD` noted inline). Every proposed crate,
file, type, flag, node kind, or endpoint not yet at `HEAD` is marked
`[planned]`. The full cutover requires **`0 LOC` in `core/`**.

> **Current-state note (2026-12-30):** The decoupled triad now ships as
> top-level `Services:` commands `imp state`, `imp ui`, and `imp agent`
> (supervised locally by `imp up`, with `imp store` removed and `imp serve`
> retained only as a hidden 1-release compatibility shim). Canonical flags use
> `--state` / `--states` / `--state-url` / `--state-listen` / `--endpoint` /
> `--default-state` / `--auth-token-env` (see `imp <cmd> --help`). Legacy
> `clients/web/src/{server,sse,api*,mvp_*,*_rpc}.rs` middleware has been deleted in
> favor of `clients/web/src/static_host.rs` (`ui_plugin_dep_count = 0`) and
> `packages/store_http/src/`, and all LOC caps/ratchets (including
> `ui_domain_api_loc` and the former `imp.rs`/`lib.rs` LOC caps) have been
> removed. The 2026-12-25 baseline inventories in §5 remain below as historical
> audit context.

Pair with [`store.md`](./store.md), [`multi-user.md`](./multi-user.md),
[`concentric-trust-rings.md`](./concentric-trust-rings.md),
[`app-host-contract.md`](./app-host-contract.md),
[`agent-runtimes.md`](./agent-runtimes.md),
[`agent-types.md`](./agent-types.md),
[`instant-local-ui.md`](./instant-local-ui.md), [`offline.md`](./offline.md),
[`mobile-native.md`](./mobile-native.md), [`tailscale.md`](./tailscale.md),
[`views.md`](./views.md), [`blocks.md`](./blocks.md),
[`diff-mode.md`](./diff-mode.md), [`plugin-setup.md`](./plugin-setup.md), and
[`self-hosting-tiers.md`](./self-hosting-tiers.md).

--------------------------------------------------------------------------------

## Executive Summary

Today `imp ui` (`clients/web/`, `impromptu_ui`) is not a thin UI server: it links 11
plugin crates, spans 86 production Rust files (127,890 LOC; 210 unique HTTP
route paths), opens the Store with host-level authority, runs its own
`PluginHost` and `AgentServices`, reads local `traces.db` and `config.toml`,
writes local secrets and `<auth_dir>/devices.db`, and proxies 24,672 LOC of
top-level `clients/web/src/api_*.rs` domain middleware (plus 2,401 LOC in nested
`api_*/*.rs`). When the UI/agent host restarts, upgrades, sleeps, or sits
behind NAT, clients lose access; when a user wants two Stores, each host serves
its own potentially stale UI shell.

This spec replaces that coupling with a **two-part wire model** (passive,
neutral `imp state` servers and outbound peer actors, `human:*` and `agent:*`,
forming a bipartite `Stores <-> Actors` graph) delivered as three decoupled,
single-job subcommands from one `imp` binary, plus `0..N` unbundled external
Capability Servers:

```text
  [imp ui] ── static PWA bundle + strict-CSP <imp-frame> ONLY (never talks
     │        to imp state; optional stateless /stores/<id>/* proxy)
     ▼ (loads static assets)
  [Human Client] ────────────┬─────────────────► [imp state B] ──► Postgres B
  (PWA / iOS / CLI / bridge) │  (6 primitives)   [data schemas/ACLs | store]
     │ (client_accessible)   ▼
     │                [imp state A] ───────────► SQLite / Postgres / OOP
     │                [data schemas/ACLs | store_http+store]
     │                  ▲        ▲
     │   outbound-only  │        │ descriptors + durable pointers
     │   [imp agent 1..N]        │
     │     │ (1..M hosts)────────┴──► [Capability Servers 0..N]
     │     ▼ (optional private)       (RAG, search, speech, blobs, connectors)
     │   [imp state C] ◄── [sub-agents]  (opaque to imp state A)
     └──────────────────────────────► (client_accessible services)
```

1.  **Two domain-free foundations (`core/` + `store` / `store_http`)** — `core/`
    holds pure events, hooks, and trait/RPC contracts (`0 LOC` changed).
    `packages/store/` is the 100% domain-free embedded storage, query, and ACL
    library (`StoreBackend`, SQLite/memory, local Unix-socket/stdio `core::rpc`,
    zero HTTP deps), and `packages/store_http/` `[planned]` is its thin HTTP/SSE
    network transport wrapper over any `StoreBackend` (`sqlite`, `postgres`,
    `memory`, and downstream-compiled distributed SQL or OOP `store/*`
    backends), kept separate so local/embedded callers do not pull in
    `axum`/`reqwest`. **Zero** `swarm`, `diff`, `views`, or `flywheel` imports
    live in either crate; both move to top-level `store/`
    (`core/ -> store/ -> packages/ -> imp/ + ui/`) in a staged pure-mechanical
    change after active Store waves drain (§1.1).
2.  **`imp state` (pure 6-primitive coordination server — NOT a supervisor)** —
    thin, stateless server (`--http`, plus `--listen`/stdio `core::rpc` v1)
    exposing the **6 domain-free Store primitives** (`Node`, `Edge`, `Event`,
    `Table`, `Lease`, `Blob` — realized via 4 data nouns `nodes`/`edges`/
    `tables`/`blobs`, fenced `lease:*` CAS records, and filtered `events` SSE
    inside an **`auth/RBAC` envelope**; §1.2, §2.1, §4.1). It owns the generic
    security, ACL, and transition *mechanism* (`Principal::{Human, Agent}`
    `[planned]`, `store_members`, `SessionReadPolicy`, `ReadAuthorizer`, and
    declarative schema/RBAC/ACL policy evaluation stored strictly as data inside
    the Store itself). **Zero `--dialect` flag, zero mounted domain plugins,
    and zero server-side domain projections.** **Strictly passive:** zero LLM
    loops, zero worker spawning/supervision, zero UI serving, zero RAG or model
    bundling.
3.  **Client/agent-side domain conventions & UI view plugins (`packages/swarm`
    default)** — `packages/swarm` is our default symmetric peer coordination
    convention spoken by clients and agents directly over the 6 primitives —
    not a server-side plugin inside `imp state`: (a) declarative schema and
    RBAC/ACL policy documents stored as data inside the Store, (b) symmetric
    peer conventions spoken by agents and human UI clients over `/api/v1/{query,
    read,table_revs,commit,events}` + local cache (working with `0` agents /
    human-only, `1` agent, or `N` recursive sub-swarm agents), and (c) client
    domain view computation + UI view plugins (`packages/swarm/ui/` plus
    declarative `ViewSpec`s) mounted inside the dialect-agnostic UI shell.
    Alternate domain conventions, agent tools (e.g. `computer`, `tape`, `diff`),
    database backends, and external chat/issue-tracker adapters sit
    symmetrically alongside it.
4.  **`imp agent` (AI/tool & bridge agent peer)** — one independent agent
    process with a pluggable runtime (native `imp`, `claude`, `codex`, `acp`, or
    downstream/OOP `agent_runtime = 1`, plus host/capability or bridge agents),
    connecting outbound-only to `1..N` `imp state` instances over the same
    HTTP/SSE protocol and coordinating via Store events, atomic CAS, and fenced
    leases. Agents may speak multiple dialects across `1..N` Stores, maintain
    private descendant `imp state` instances (sub-swarms) completely abstracted
    from outer peers, and bridge external chat or issue trackers as two-adapter
    peer processes (0-LLM bridge or LLM-backed agent), crossing Stores only via
    normal replies or audited `store_promote` (§1.4).
5.  **`imp ui` (stateless static PWA host)** — strictly serves the static PWA
    bundle (a dialect-agnostic shell with a pluggable surface — `workbench`
    default, or custom layout/bundle/dir — plus configured dialect view plugins)
    and strict-CSP `<imp-frame>` sandbox headers, plus an optional stateless
    single-origin `/stores/<id>/*` pass-through proxy for CORS or single-port
    reverse-proxy setups. **`imp ui` itself never talks to `imp state`
    directly.** The human's device client (browser PWA, native iOS/Android/Watch
    app, desktop shell, CLI, or chat bridge) *is* the human-actor peer
    (`human:<id>`) speaking the exact same HTTP/SSE protocol as `imp agent` to
    `1..N` `imp state` instances (never to the database directly). Elevated
    `Owner` permissions belong to the authenticated `human:<id>` principal via
    RBAC, never to `imp ui`. Store-specific views push as declarative `ViewSpec`
    data; native mobile and CLI clients skip `imp ui` entirely.
6.  **Capability Servers (`0..N`)** — separate binaries/services (RAG, code
    search, speech, large object storage, connectors), never linked into `imp`
    or bundled into `imp state`. The Store holds ACLs, typed
    `service_descriptor` `[planned]` nodes, and durable pointers/citations.

### Non-Goals

-   **No domain plugins, `--dialect` flag, or server-side domain projections in
    `imp state`:** `imp state --http` MUST remain a 100% pure, domain-agnostic
    6-primitive Store binary (`Node`, `Edge`, `Event`, `Table`, `Lease`,
    `Blob`). Do NOT add `--dialect`, `StoreDialect::swarm()`, `imp swarm` server
    subcommands, or server-side domain `ProjectionRegistry` endpoints (such as
    `channels`, `feed`, `thread`, `tasks`, or `agents`). Keeping `imp state`
    pure avoids special-casing any domain, keeps schemas/RBAC/ACLs as
    declarative data inside the Store, and avoids any CLI collision with
    downstream legacy `swarm start` launcher verbs.
-   **No supervisor daemon (`imp state` is strictly passive):** `imp state`
    **never** spawns workers, runs LLM loops, or supervises processes. Do not
    add `imp host` or any middle-management daemon between `imp agent` and
    `imp state`. Elastic spawn-to-zero, automated per-task worktree
    orchestration, and in-process multi-agent packing are strictly additive
    later (§4.4).
-   **No domain logic in `store`, `store_http`, or `imp state`:**
    `packages/store/`, `packages/store_http/`, and `imp state` must never import
    or mount `swarm`, `diff`, `views`, or `flywheel` (nor `impromptu_services`,
    `impromptu_postgres_store`, or `impromptu_feedback` domain policy). Schemas
    and RBAC/ACL policies live strictly as declarative data inside the Store
    itself, evaluated generically by the Store engine.
-   **No second network hop between Store policy enforcement and `store`:** do
    not deploy a separate domain HTTP proxy in front of a remote `imp state`
    daemon; generic data-driven schema/ACL/transition enforcement runs inside
    `imp state` so ACL checks, CAS transitions, and events stay one atomic
    transaction and one network hop.
-   **No server-side UI BFF:** `imp ui` never opens a Store, originates requests
    to `imp state`, holds Store/DB credentials, or runs auth or domain
    middleware (other than optional blind, stateless byte-forwarding under
    `--proxy-store`).
-   **No raw SQL/PostgREST exposure:** browsers, phones, CLIs, and agents never
    hold database credentials or rely on PostgreSQL-only triggers for
    invariants.
-   **No cross-store distributed transactions:** each `imp state` instance is an
    independent consistency, auth, and failure domain; cross-store sharing
    happens only via explicit actor replies or audited `store_promote`.
-   **No `core/` edits or bundled sidecars:** `core/` stays at `0 LOC` changed;
    RAG, embeddings, vector indexes, and heavy connectors stay outside `imp`.

--------------------------------------------------------------------------------

## 1. The Single-Binary Triad (`imp {state, agent, ui}`)

### 1.1 One Binary, Three Processes, Clean Layering

On the wire there are only **two** roles: a passive, neutral `imp state` server
and outbound peer actors (`human:*` and `agent:*`) speaking one HTTP/SSE
contract. An actor is defined purely by speaking that protocol, not by sharing
`imp`'s internal `core` or `AgentRuntime` traits. On the CLI, shipping `store`,
`agent`, and `ui` as three subcommands of one `imp` binary (keeping `imp ui`
distinct rather than `imp agent --human`, since a browser shell host is not an
LLM turn loop) gives decoupled processes from one release artifact, one
download, and one `imp upgrade` path (`imp/src/cli/upgrade.rs`). Each deployment
runs the same binary with distinct flags, config, OS user, and credentials:

-   Only `imp state` receives database credentials and its auth signing/storage
    config; it holds zero model keys, tool secrets, or workspaces.
-   Only `imp agent` receives model/provider secrets, workspace access, and
    principal-scoped credentials for its attached `imp state` instance(s); it
    opens zero inbound ports by default.
-   `imp ui` receives neither database credentials nor model/tool secrets nor
    any Store token, and never talks to `imp state` directly.

**Why pure 6-primitive `imp state` (and why no `imp host` or `--dialect`):**
coordination splits cleanly into two parts. Most of it — channels, threads,
replies, tasks, reviews, claims, wakes, handoffs, and private descendant
sub-swarms — is purely a symmetric peer convention spoken by agents and human UI
clients (even with zero agents online) directly over the 6 neutral Store
primitives (`/api/v1/{query,read,table_revs,commit,events}` + local cache). The
only part that cannot live purely in clients is untrusted-peer enforcement (for
example, rejecting a prompt-injected worker or `Guest` forging a `one-way`
approval or reading a private channel). Under **Option B**, that enforcement
needs **zero** domain plugins, **zero** `--dialect` flags, and **zero**
server-side domain projections in `imp state`: `store` and `store_http` own the
generic security, RBAC/ACL, and schema/transition enforcement *mechanism*,
evaluating declarative schema, RBAC/ACL, and allowed-transition policies stored
strictly as **data inside the Store itself** — analogous to database `CREATE
TABLE`, `CHECK` constraints, and row-level security — so `imp state` stays a
100% pure, domain-agnostic binary. Because `imp state` already provides durable
state, events, CAS, and fenced `lease:*` records, 1 or 20 `imp agent` processes
across `1..M` machines coordinate directly without an `imp host` intermediary.
Standard OS and container schedulers (`systemd`, `launchd`, Docker, Kubernetes,
or a shell script) keep processes alive, restart crashes, and bound CPU/RAM.
Every pair is `N`-to-`M`: swap `sqlite` for `postgres` or a distributed SQL
backend without touching `imp ui` or `imp agent`; swap `workbench` for a custom
UI without touching `imp state`; mix native, `claude`, `codex`, `acp`, bridge,
and human clients on one Store.

**Single-owner layering (eliminating spread-out domain logic):**

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Layer | Owns (Single Source of Truth) | Must NOT Own |
|---|---|---|
| `core/` | Pure events, hooks, and trait/`core::rpc` contracts (`0 LOC` changed) | Storage, HTTP transport, domain policy, plugins, UI |
| `packages/store/` + `packages/store_http/` `[planned]` (target: `store/`) | Domain-free 6 primitives (`Node`, `Edge`, `Event`, `Table`, `Lease`, `Blob`), atomic CAS, `client_op_id` dedupe, `auth/RBAC` mechanism (`Principal::{Human, Agent}` `[planned]`, `store_members`, `SessionReadPolicy`, `ReadAuthorizer`), filtered SSE, `HttpStoreBackend`, and generic data-driven schema/ACL/transition enforcement seams | Any `swarm`, `diff`, `views`, or `flywheel` imports; hardcoded domain state machines; server-side domain projections; UI serving; LLM loops |
| `imp state` (pure Store binary) | 100% domain-agnostic passive `--http` / `--listen` server enforcing declarative schema and RBAC/ACL policies stored as data inside the Store itself over `/api/v1/{query,read,table_revs,commit,events,blobs,leases}` | `--dialect` flags, mounted domain plugins (`swarm`/`diff`/`views`/`flywheel`/`tasks`), server-side domain projections, LLM loops, worker spawning/supervision, model keys, workspaces, UI rendering |
| Domain & capability plugins (`packages/*`) | Client/agent-side peer conventions (`packages/swarm` default), agent tools (`computer`, `tape`, `diff`), external adapters, declarative schema/ACL seed manifests, and UI view plugins (`packages/*/ui/` + `ViewSpec`s) computing views client-side over the 6 primitives | Server-side `--dialect` wiring or domain projection endpoints in `imp state`, separate coordination server daemons, DB credentials, bypassing Store ACL/CAS enforcement |
| `imp agent` | Behavior & execution policy: LLM turns (or 0-LLM bridge loops), agent-attached tools (e.g. local VCS, computer use), code edits, task claiming, local secrets, workspace access, outbound `1..N` Store connections, client-side view computation | Authoritative data-integrity rules, ACL enforcement, DB credentials |
| Human-actor clients (PWA, iOS, CLI, chat bridge) | Dialect-agnostic client shell mounting UI view plugins + declarative `ViewSpec`s, client-side domain view computation (`channels`, `feed`, `thread`, `tasks`, `agents`, etc.) over `/api/v1/{query,read,table_revs,commit,events}` + local cache/outbox, and human input as `human:<id>` | Duplicated authoritative ACLs, privileged auth bypasses, DB credentials, server-side domain middleware |
| `imp ui` | Static PWA bundle delivery + strict-CSP `<imp-frame>` sandbox headers (+ optional stateless `/stores/<id>/*` pass-through proxy) | Direct `imp state` connections or BFF logic, DB/model/Store tokens, auth or domain middleware |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Target directory layout (staged `store/` promotion) `[planned]`:** the target
physical dependency hierarchy is:

```text
  core/ -> store/ -> packages/ -> imp/ + ui/
```

Promoting `packages/store/` and `packages/store_http/` into a top-level `store/`
foundation (keeping `store_http` as a separate crate alongside `store` so
embedded callers stay free of `axum`/`reqwest`) turns the domain-free Store
invariant into a single-line directory rule in `tools/verify/doctor.sh`: nothing
under `store/` may depend on `packages/` (while `clients/web/` still drops to
`ui_plugin_dep_count = 0` at `S5`, hosting only static dialect view assets
injected by `imp` or `--bundle`/`--dir`). To avoid merge storms with active
Store work, `packages/store/` and `packages/store_http/` remain at their current
paths throughout `S1`–`S4`; the promotion runs as a dedicated, pure-mechanical,
zero-logic change at a quiet seam after active Store waves drain (§9).

**Binary-size & crate-budget tradeoff:** carrying all three subcommands plus
embedded frontend assets adds tens of MB on a single-role host, traded for
single-artifact simplicity. At `HEAD`, `imp/Cargo.toml` defines
`default = ["ui"]` (`ui = ["dep:impromptu_ui", "dep:impromptu_ui_assets"]`) and
sets `required-features = ["ui"]` on `[[bin]] name = "imp"`. Dropping
`required-features = ["ui"]` `[planned]` (keeping `default = ["ui"]`) lets
minimal containers opt into headless builds later without splitting binaries.
`Cargo.toml` currently holds 51 external workspace dependencies, matching
`MAX_WORKSPACE_EXTERNAL_CRATES = 51` (`tools/verify/doctor.sh:9418`); `axum`,
`reqwest`, `tokio-stream`, `tokio-util`, `rustls`, `chacha20poly1305`, `hkdf`,
`hmac`, `sha2`, `subtle`, and `zeroize` are already present, so the core triad
adds **zero** new external crates.

**Subsystem-scoped boot & retained utilities:** in the 2026-12-25 baseline,
`imp/src/bin/imp.rs` and `imp/src/lib.rs` (former LOC caps since removed) called
`register_oss_builtins()` unconditionally, registering all 29 entries in
`OSS_BUILTIN_PLUGIN_NAMES` (`imp/src/builtins.rs:23-53`; note the stale "24" doc
comments at lines 508 and 520, and that `packages/` has 33 directories because
`services` registers as `"rbac"` while `computer`, `diff`, `git`, and `views`
are not linked into `imp/Cargo.toml`). After cutover, each subcommand
initializes only its own subsystem before any `AgentServices` or `Context` boot
(extending `dispatch_cli_command` in `imp/src/cli/mod.rs:568`). Non-daemon
utility subcommands in `EngineCommand` (`Emit`, `Serve`, `Repl`, `Plugin`,
`Inspect`, `Setup`, `Pair`, `Secret`, `Doctor`, `Upgrade`, `Flywheel`) stay as
CLI tools, not server nouns.

### 1.2 `imp state` — Pure, Domain-Agnostic 6-Primitive Store Server

`imp state` (`EngineCommand::Store`, extended with `--http` `[planned]`) is the
single neutral, passive coordination server. It hosts domain-free `store` +
`store_http` with **zero `--dialect` flag**, **zero mounted domain plugins**,
and **zero server-side domain projections**, enforcing declarative schemas and
RBAC/ACL policies stored strictly as data inside the Store itself:

```text
  {imp agent, Human UI clients, bridge peers}  (compute domain views client-side)
          │  one versioned HTTP/SSE protocol (6 primitives, 1 network hop)
          ▼
  ┌──────────────────────────────────────────────────────────┐
  │ imp state (100% pure, passive: 0 domain plugins, 0 LLM)  │
  │  ┌────────────────────────────────────────────────────┐  │
  │  │ Data-driven Schema & RBAC/ACL Policy Engine:       │  │
  │  │ reads schema/ACL/transition rules stored as data   │  │
  │  │ inside the Store (zero compiled-in domain crates)  │  │
  │  └─────────────────────────┬──────────────────────────┘  │
  │   generic traits           │  (zero domain imports)      │
  │  ┌─────────────────────────▼──────────────────────────┐  │
  │  │ packages/store_http + packages/store (domain-free):  │  │
  │  │ Node, Edge, Event, Table, Lease, Blob + CAS/SSE    │  │
  │  └─────────────────────────┬──────────────────────────┘  │
  └────────────────────────────┼─────────────────────────────┘
                               ▼
          SQLite / Postgres / memory / downstream or OOP
```

#### 6 Domain-Free Store Primitives + `auth/RBAC` Envelope

Keeping every stored record and wire verb strictly domain-neutral lets all
clients compute domain views client-side over one small bedrock (`Node`, `Edge`,
`Event`, `Table`, `Lease`, `Blob`, surfaced via 4 data nouns × 4 wire verbs):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Axis | Primitive | Role |
|---|---|---|
| Data noun | **`nodes`** | Versioned typed documents (`id`, `kind`, `tags`, `body`) — e.g. messages, tasks, actors, approvals, views, and `lease:*` records |
| Data noun | **`edges`** | Typed directed links (`src -> dst`, `kind`) — e.g. replies, task DAGs, reviews, assignments, and citations |
| Data noun | **`tables`** | Typed KV/relational rows for high-churn state, counters, `store_members` ACLs, `op_dedupe`, read markers, and declarative policy/schema rows |
| Data noun | **`blobs`** | Immutable content-addressed binaries keyed by `sha256` (screenshots, attachments, large spills, bundle archives) |
| Wire op | **`commit`** | `commit(ops, preconditions, client_op_id)` — atomic CAS writes over `nodes`, `edges`, `tables`, and `lease:*` records, validated against data-driven schema/ACL/transition policies |
| Wire op | **`query`** | `read`, `query`, and `table_revs` — bounded reads of `nodes`, `edges`, `tables`, and `O(1)` table revisions with weak `ETag` / `304 Not Modified` so clients compute domain views locally |
| Wire op | **`stream`** | `stream(since_seq, filter)` — lossless, ACL-filtered SSE changefeed (`events`) with `Last-Event-ID` resume and explicit `resync` |
| Wire op | **`blob`** | `blob(put / get)` — content-addressed binary upload/download (or short-TTL signed pointer) kept off the JSON commit path |
| Envelope | **`auth/RBAC`** | Wraps every wire operation: typed `Principal::{Human, Agent}` `[planned]` (`human:*` vs `agent:*`, never conflated), `store_members` roles, `SessionReadPolicy`, `ReadAuthorizer`, and `AuthBackend` `[planned]` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Fenced leases collapse into `commit`:** leases (`Lease`) are not a separate
lock service; they are `lease:*` records (`nodes`) written via `commit` CAS with
server-enforced TTL and a monotonic `fencing_token` (§4.1), plus optional
ergonomic `POST /api/v1/leases/{acquire,renew,release}` `[planned]` wrappers
over that same CAS-fenced `commit` contract (§2.1).

#### Mechanism in `store` vs. Data-Driven Policies & Client-Side Views (Option B)

-   **Generic mechanism (`packages/store/` + `packages/store_http/` +
    `imp state`):** owns `Principal::{Human, Agent}` `[planned]` identity
    binding, `store_members` membership/role enforcement, `SessionReadPolicy`,
    the 6-primitive graph/CAS/dedupe/SSE engine, and HTTP/SSE transport,
    exposing generic traits (`GraphSchemaProvider`, `CommitNormalizer`,
    `CommitValidator`, `ReadAuthorizer`) and data-driven declarative
    schema/ACL/transition rule evaluation `[planned]`. **Zero** `swarm`, `diff`,
    `views`, or `flywheel` crates are imported or mounted into `imp state`.
-   **Client/agent-side domain conventions (`packages/swarm` default):**
    coordination flavors are **not** server-side plugins or `--dialect` flags
    in `imp state`. They consist of:
    1.  *Data-driven schemas & RBAC/ACLs stored inside the Store:* declarative
        schema, channel ACL, and allowed-transition policy records persisted as
        data in the Store itself (never hardcoded Rust dialect crates mounted
        into `imp state --http`), enforced uniformly on every `commit`, `read`,
        `query`, and `events` SSE frame.
    2.  *Symmetric peer conventions over the 6 primitives:* how `imp agent` and
        human UI clients use `nodes`, `edges`, `tables`, `leases`, `events`, and
        `blobs` (channels, threads, replies, `waiting_on`/`@mention` SSE wakes,
        task/review/train `lease:*` claims, handoffs). Works identically with
        **`0` agents** (human-only), **`1` agent**, or **`N` recursive
        sub-swarm agents**.
    3.  *Client-side domain views & UI view plugins:* Web PWA, native iOS, CLI,
        and agents compute domain views (`channels`, `feed`, `thread`, `tasks`,
        `agents`, `brief`, etc.) client-side directly over `/api/v1/{query,read,
        table_revs,commit,events}` + local cache, and render them via
        `packages/swarm/ui/` (and sibling `packages/*/ui/` + declarative
        `ViewSpec`s) mounted inside the dialect-agnostic UI shell (§1.3, §3.3).
-   **Local `core::rpc` compatibility:** `imp state` retains `--listen <sock>`
    and stdio `core::rpc` v1 for co-located host workflows during `S1`–`S4`
    (§9). `imp state` is strictly passive: it **never** runs LLM loops, spawns
    workers, or supervises agent processes.
-   **Zero downstream CLI collision:** because `imp state --http` extends
    existing `EngineCommand::Store` and adds no `EngineCommand::Swarm` variant
    or `--dialect` flag, downstream binaries flattening `EngineCommand` that
    define legacy `swarm` launcher verbs (for example `swarm start` or
    `swarm check-config`) suffer zero CLI collision. Those launchers remain
    completely separate from passive `imp state` server logic and need no
    migration shim for `S1`.

At `HEAD`, `EngineCommand::Store` (`imp/src/cli/mod.rs:152-165`) accepts
`--listen <PATH>`, `--backend`, `--database-url`, and `--scope`, serving only
`core::rpc` v1 NDJSON over a Unix socket or stdio via
`run_store_server_with_opts` (`imp/src/builtins.rs:522-573`). Three `HEAD` gaps
block pluggable, authoritative HTTP serving:

1.  `resolve_store_server_uses_postgres` (`imp/src/builtins.rs:464-505`)
    returns `Result<bool, String>`, rejecting any `--backend` other than
    `sqlite`/`store`/`memory` or `postgres`/`postgresql`/`postgres_store`/
    `postgres-store`.
2.  The PostgreSQL branch (`imp/src/builtins.rs:525-543`) omits
    `PostgresStoreOptions::with_store_initializer`
    (`packages/postgres_store/src/server.rs:106`), unlike the SQLite branch
    (lines 549–551), so strict `GraphSchemaRegistry` setup is not wired there.
    `register_builtin_graph_schemas` (lines 755–789) also omits
    `ViewsSchemaProvider` and `DiffGraphSchemas` because `views` and `diff`
    are external to `imp/Cargo.toml`.
3.  `run_store_server_with_opts` does not call `validate_argv_url_no_password`
    (`packages/postgres_store/src/mirror.rs:228`) on `--database-url`.

`imp state` replaces the boolean switch with a `StoreBackendRegistry`
`[planned]` keyed by `StoreBackendKind` (`packages/store/src/adapter.rs:852`)
and
mapping to `StoreServerOpener` (`packages/store/src/rpc_server.rs:221`):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Backend | `HEAD` Implementation | Selection & Wiring | Multi-Replica |
|---|---|---|---|
| `sqlite` (default) | `SqliteBackend`, `SqliteStoreOpener`, `SharedStoreOpener` (`packages/store/`, `features = ["sqlite"]`) | `--backend sqlite` or `[store].path` / `sqlite://`; SQLite symbols stay isolated to `imp/src/builtins.rs` | Single-host (WAL) |
| `memory` | `MemoryBackend` (`packages/store/src/memory.rs`), `MemoryStoreServerOpener` (`packages/store/src/rpc_server.rs:336`) | `--backend memory` or `memory://` (tests & ephemeral single-process demos) | Single-process |
| `postgres` | `PostgresBackend`, `PostgresStoreOpener` (`packages/postgres_store/`, `tokio-postgres` + `rustls`) | `--backend postgres`, `IMP_POSTGRES_URL`, `IMP_POSTGRES_DIRECT_URL`, `[store.postgres]`, `--scope` | Yes (`is_distributed() == true`) |
| Downstream-compiled | `StoreBackend` + `StoreServerOpener` + `register_extra_graph_schemas` (`imp/src/builtins.rs:743`) | Registered via `Agent::with_store_backend` `[planned]` (e.g. managed distributed SQL engines in downstream builds) | Backend-declared (`is_distributed()`) |
| External OOP `store/*` | `StoreBackendKind::Plugin(name)` -> `impromptu-<name>-store` via `RpcStoreBackend` (`[contracts] store = 1`) | `--backend <name>` resolved from `[[stack]]` / `[plugins].paths`; speaks the 27 `store/*` RPCs (see single-hook rule below) | Backend-declared |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Single-hook rule for OOP `store/*` backends:** in the 2026-12-25 baseline,
`build_authoritative_store_inner` (`packages/store/src/rpc_server.rs:184-188`)
called `ensure_hooks` unconditionally (`packages/store/src/store.rs:166-175`),
unlike `Store::from_backend` (`store.rs:124-135`), which skips hooks when
`backend.is_remote_rpc() == true` (`RpcStoreBackend`,
`packages/store/src/rpc_backend.rs:1925`). To prevent double hook execution and
`Caller::store()` rejection on `state:store:*`/`.after` writes
(`packages/store/src/rpc_server/auth.rs:442-447,478-483`), `imp state` (and
`rpc_server.rs`, landed in `S0a1`) skips `ensure_hooks` (and local
`replay_after_cursor`/`start_periodic_cron_tick`) when
`is_remote_rpc() == true`: an authoritative OOP `store/*` backend runs the full
`StoreHooks` policy set once while `imp state` enforces HTTP auth,
`SessionReadPolicy` + `ReadAuthorizer`, and SSE filtering. An OOP backend that
instead wants `imp state` to run hooks must run unhooked in an explicit
raw-storage mode `[planned]` (adding internal `store`-actor and
`advance_after_cursor` support) or compile in via `StoreServerOpener`.

Planned `imp state` CLI flags `[planned]` (extending existing `--listen <PATH>`
for local Unix sockets, stdio NDJSON, `--backend`, `--database-url`, and
`--scope`): `--http <ADDR:PORT>` (loopback default `127.0.0.1:7710` when
enabled), `--allow-remote` (fails closed without auth, mirroring
`clients/web/src/auth.rs`), `--auth-dir <PATH>` (for single-host `0600` locked JSON
`devices.db`), `--cors-origin <ORIGIN>` (repeatable, strict Bearer-only),
`--public-url <URL>`, `--ui-url <URL>` (optional `/pair` `302` redirect target;
zero HTML served), `--base-path <PREFIX>`, `--enable-tailscale-probe` (opt-in,
default off; see §2.3), `--direct-url <URL>` (password rejected in `argv`;
prefer `IMP_POSTGRES_DIRECT_URL`), and `--target <URI>` (password rejected in
`argv` via `validate_argv_url_no_password`), with **zero `--dialect` flag**
(100% pure domain-free 6-primitive Store).

### 1.3 `imp ui` — Stateless Static PWA Host (Human-Actor Surface)

At `HEAD`, `EngineCommand::Ui(UiCliArgs)` (`imp/src/widgets.rs:28-66`) wraps
`Ui::run_subcommand` (`clients/web/src/lib.rs`, `UiServeArgs`) with `--bind`
(`127.0.0.1`), `--port` (`7700`), `--allow-remote`, `--no-auth`,
`--auth-token`, `--stale-secs`, and `--hot-reload`/`--no-hot-reload`, plus
`UiCommand::{State, Tools, Call, Schema, Check, InitWidget}`
(`imp/src/cli/ui.rs:22`). `imp/src/builtins.rs:375-407`
(`oss_embedded_plugin_ui_assets`) embeds 7 plugin UI packs (`workbench`,
`speech2text`, `models`, `flywheel`, `tasks`, `swarm`, `agents`) alongside
`impromptu_ui_assets` (`clients/web/embedded_assets/`).

After cutover, `imp ui` is strictly a stateless static PWA host + strict-CSP
`<imp-frame>` sandbox server (plus an optional stateless single-origin
pass-through proxy, §3.1). It boots **zero** `Store`, **zero** `AgentServices`,
**zero** `PluginHost`, and **zero** `DeviceAuthStore`, and **never talks to
`imp state` directly** (never acting as a server-side BFF, which would break
offline-first IndexedDB, split web from native mobile, and multiplex multi-user
credentials on a privileged middle tier). The human's **device client** is the
human-actor peer (`human:<id>`): multiple devices (laptop PWA, phone, CLI) may
share one `human:<id>` concurrently, and elevated `Owner` permissions are
enforced by RBAC on the authenticated `human:<id>` principal inside `imp state`
— never by `imp ui` or the client binary.

**Shell vs. dialect view plugins:** the UI *shell* (`clients/web/`, `clients/mobile/`, CLI) is a
standalone, dialect-agnostic client app — not a plugin inside `store/` — and is
optionally served by `imp ui` (feature-gated so headless `imp state` and
`imp agent` builds can omit it). The dialect *views* inside the shell
(chat/threads, tasks, diff, flywheel, and custom dashboards) are plugins
(`packages/swarm/ui/`, `packages/tasks/ui/`, `packages/diff/ui/`,
`packages/flywheel/ui/`, plus declarative `ViewSpec`s) mounted to match the
dialect(s) spoken on each connected Store (§3.3). `imp ui` serves one selected
surface/app `[planned]`:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Surface Mode | Flag `[planned]` | Backing Mechanism | Trust & Notes |
|---|---|---|---|
| Built-in `workbench` (default) | `--app workbench` | `packages/workbench/` (`DEFAULT_LAYOUT_PATH = "ui/layouts/default.layout.json"`, `EMBEDDED_UI_ASSETS`) + `impromptu_ui_assets` | Ring 1 embedded shell; zero disk required |
| Custom layout | `--layout <PATH>` | Validated `*.layout.json` (checked by `imp ui check`) mounted inside the `workbench` shell | Declarative; zero custom JS |
| Verified UI bundle | `--bundle <DIR_OR_ARCHIVE>` | Content-hashed tree with `ui-bundle-manifest.json` (SHA-256 in v1, aligned with `UiBundleManifest` in `clients/mobile/src/ui_bundle.ts` and `clients/mobile/rust/src/bundle.rs`; optional Ed25519 deferred pending a `MAX_WORKSPACE_EXTERNAL_CRATES = 51` audit like `OD-4`, since `ed25519-dalek` is only in standalone `clients/mobile/rust/Cargo.toml:54`, not root `Cargo.toml`) | Fail-closed manifest & symlink check; atomic rollback |
| Custom asset directory | `--dir <PATH>` | Unifies `IMP_UI_ASSETS_ROOT` (`UI_ASSETS_ROOT_ENV`), `frontend_dir`, and `UiAssetOverlay` (`clients/web/src/asset_pack.rs:38,293`) | Operator-supplied local app or dev build; confined canonical root |
| Downstream-compiled app | `--app <name>` | `EmbeddedPluginAssetPack` (`clients/web/src/asset_pack.rs:5507`) registered by a downstream binary | Same strict-CSP shell & `<imp-frame>` host |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Additional `imp ui` flags `[planned]`: `--default-store <URL>` (repeatable
non-secret bootstrap hint injected into the shell's initial store list),
`--allow-store-origin <ORIGIN>` (repeatable `connect-src` allowlist),
`--allow-any-https-store` (opt-in open-origin `connect-src https:`, see
`OD-2`), `--proxy-store <ID=URL>` (repeatable stateless `/stores/<id>/*`
pass-through proxy, §3.1), and `--enable-dev-rebuild` (opt-in, default off,
loopback-only, CSRF-guarded local rebuild endpoints; separate from
`--hot-reload`, §5.3).

**Clients that skip `imp ui`:** native, CLI, and chat-bridge human-actor clients
speak directly to `imp state` over the exact same HTTP/SSE protocol as
`imp agent` (never directly to PostgreSQL or SQLite). At `HEAD`, `clients/mobile/` ships
the zero-npm Zone A shell
(`clients/mobile/src/{discovery,pairing,registry,host_bridge,ui_bundle,controller}.ts`),
the iOS host (`clients/mobile/ios/App/InstanceViewManager.swift`,
`clients/mobile/ios/Sources/ImpromptuIOSCore/` — `DiscoveryAndAuth.swift`,
`PairingCoordinator.swift`, `CredentialStore.swift`, `UIBundleManager.swift` —
and `clients/mobile/ios/LiveActivity/`), and the standalone `impromptu_mobile` crate
(`clients/mobile/rust/src/{bundle,runtime,seed,ffi}.rs`, `EmbeddedDemoServer`). Android,
Watch, and native desktop companions `[planned]` plus `imp` CLI tools and chat
bridges reuse the same `imp state` HTTP/SSE contract without any `imp ui` hop
(iOS may still fetch signed OTA UI bundles from an `imp ui` or static host via
`UIBundleManager`, while `EmbeddedDemoServer` hosts an in-process demo Store).
Note that `imp ui {state,tools,call} --state <url>` (§5.4) are one-shot CLI
client commands acting as a peer, not requests originated by the `imp ui` static
server.

### 1.4 `imp agent` — One Agent Unit, Pluggable Runtime Axis

At `HEAD`, `EngineCommand::Run` (`imp/src/cli/mod.rs:109-117`, alias `spawn`)
runs one native turn (`-p/--prompt`) or keep-alive loop (`--keep-alive`,
`--idle-timeout-ms`), sharing `EngineOpts` (`--store: Option<PathBuf>`,
`--stores: Vec<String>`, `--principal`, `--skills`, `--config`, `--stack`,
`--fork`, `--output-format`, `--output-schema`, `--ui`, `--ui-port`,
`--store-listen`) and `AgentCliWith` (`--model`, `--context-tokens`, `--role`,
`--resume`). External peer runtimes already exist behind
`[contracts] agent_runtime = 1` (`packages/agents/src/wire.rs:18-32`), but are
driven through `AgentCoordinator` (`packages/agents/src/coordinator.rs:635`) and
`clients/web/src/agents_rpc.rs` rather than directly as a top-level `imp agent` unit.

`EngineCommand::Agent` `[planned]` (with `#[command(alias = "run")]`; see §9
for `spawn` retirement) runs **one** agent unit over any registered runtime:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| `--runtime` `[planned]` | `HEAD` Crate & Entry Type | Transport / Contract | Notes |
|---|---|---|---|
| `imp` (default, native) | `packages/turn/` (`Turn`, `run_single_turn_prompt`, `run_turn_loop`) + `packages/{models,compaction}/` | In-process `Context` + `ExecPlugins` | Full native toolset, `SafeFs`/`SafeShell`/`SafeNet`, `DoorClass` |
| `claude` | `packages/claude/` (`Claude`, `ClaudeRuntime`, `impromptu-claude`) | `[contracts] agent_runtime = 1`, PGID-isolated stdio `stream-json` | Ephemeral `0600` MCP config + unified usage/quota |
| `codex` | `packages/codex/` (`Codex`, `CodexRuntime`, `impromptu-codex`) | `[contracts] agent_runtime = 1`, `codex app-server` JSON-RPC 2.0 stdio | Resume/fork/steer/interrupt/revert + quota |
| `acp` (or `acp:<preset>`) | `packages/acp/` (`Acp`, `AcpRuntime`, `BuiltinPreset`, `impromptu-acp`) | `[contracts] agent_runtime = 1`, ACP v1 stdio JSON-RPC 2.0 | Built-in presets: `agy`, `gemini`, `opencode`, `muse`, plus custom profiles |
| Downstream / OOP | `packages/agents/` (`AgentRegistry`, `AgentRuntime`, `RpcAgentRuntime`) | `[contracts] agent_runtime = 1` (`agent_runtime/*` RPCs + `agent.event`) | 9 methods in `wire.rs` + `agent_runtime/auth_status` in `rpc_runtime.rs` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

For non-native runtimes, `imp agent` embeds `AgentCoordinator`, `InboxBroker`,
`McpBridge`, and `UsageBridge` (`packages/agents/src/`) locally around the
single child session: it translates Store wakes/claims into
`agent_runtime/{session_open,turn_start,turn_steer,turn_interrupt}` and
`agent_runtime/{revert,close}`, routes permission prompts to Store `InboxNode`s
via `agent_runtime/interaction_reply`, exposes scoped Store tools over
`McpBridge`, and reports usage via `agent_runtime/usage_snapshot`.

Key `imp agent` flags `[planned]` (extending existing `EngineOpts` and
`AgentCliWith` flags; zero secrets in `argv`):

-   **Runtime & identity:** `--runtime <imp|claude|codex|acp[:preset]|name>`
    (alias `--kind`), `--profile <ID>` (`[agents.<id>]`), `--role <ROLE>`,
    `--principal <ID>`, `--model <MODEL>`, `--skills <PATH>` (repeatable).
-   **Stores (`1..N`):** `--store <[ALIAS=]URL_OR_PATH>` (repeatable; first or
    `default=` is primary; accepts `https://`, loopback `http://` — or
    non-loopback `http://` only with explicit `--allow-insecure-http`
    `[planned]` so Bearer tokens are never sent in cleartext over LAN by
    default — `unix://`, or local SQLite path/auto-daemon; replaces split
    `--store` + `--stores`, keeping `--stores` as a deprecated alias).
    Credentials come strictly from env (`IMP_STORE_AUTH_TOKEN`, or
    `IMP_STORE_TOKEN_<ALIAS>` `[planned]`) or `SecretStore`
    (`packages/services/src/secrets.rs`), never URL userinfo or `argv`.
-   **Lifecycle & coordination:** `--lifecycle <oneshot|standing|scoped>`
    (matching `RoleLifecycle` in `packages/swarm/src/agent_types.rs:273`),
    `--binding <role|task_claim|task_review|goal_shepherd>` (matching
    `PoolBinding`, line 321), `--wake-mode <mentions_only|hybrid>` (matching
    `WakeMode`, `packages/swarm/src/wake_router_mode.rs:16`), `--claim-tag <T>`
    (repeatable selector), `--loops <cron,merge,promote,cleanup>` (opt-in
    lease-guarded background loops, default empty), `-p/--prompt`,
    `--keep-alive`, `--idle-timeout-ms`, `--resume`, `--fork`.
-   **Sandbox & isolation:** `--isolation <shared|worktree|sandbox>` (matching
    `SessionIsolation` in `packages/agents/src/wire.rs:106`), `--cwd <PATH>`,
    and `--sandbox-profile <NAME>` (policy-level `SafeFs`/`SafeShell`/`SafeNet`
    and runtime sandbox profile; OS/container isolation wraps `imp agent`).

**Outbound-only client:** at `HEAD`, `RpcStoreBackend`
(`packages/store/src/rpc_backend.rs:599`) speaks only Unix sockets, stdio, and
in-process `core::rpc`, while `StoreTarget::Uri`
(`packages/store/src/store.rs:80`) already parses `http(s)://`. A new
`HttpStoreBackend` `[planned]` (in domain-free `packages/store_http/`
`[planned]`, keeping `packages/store/` free of `reqwest`) implements
`StoreBackend` with `is_remote_rpc() == true` so commit hooks run once on
`imp state`. It issues authenticated HTTP calls, tails `/api/v1/events` SSE into
a local `PublishHub` for `StoreWatcher`, and mounts into `StoreRouter` /
`StoreAttachment` (`packages/store/src/adapter.rs:32`) for `1..N` `imp state`
instances. Interactive and host-local
capabilities (such as local VCS diffs or computer use) are simply tools attached
to an `imp agent`; `imp state` carries only the control plane (approval cards,
pause/stop signals, and live session pointers), never high-bandwidth media
streams.

#### Bipartite `Stores <-> Actors` Graph, Dialects & Private Sub-Swarms

Because every peer speaks one uniform HTTP/SSE contract, deployments form a
composable **bipartite graph of `Stores <-> Actors`** (humans and agents): every
edge connects an Actor (`human:<id>` or `agent:<id>`) outbound to an `imp state`
instance, and `imp state` instances never federate directly or run cross-store
distributed transactions.

```text
  [Human UI] (human:<id>) ──┐
                            ▼
  [Peer] (human / agent) ─► [imp state A (shared)] ◄── [Agent X (bridge)]
                                                        │  (opaque to A)
                                                        ▼
                            [Sub-agent 1] ──────────► [imp state B (private)]
                            [Sub-agent 2..K] ───────►   (descendant sub-swarm,
                                                         hidden from Store A)
```

-   **Multi-store peers (`1..N`):** both `imp agent` and human-actor clients
    may attach to `1..N` `imp state` instances concurrently (e.g. a personal
    Store, a shared team Store, and an optional read-only view into a descendant
    Store when explicitly granted ACLs), using the same 6-primitive HTTP/SSE
    protocol on every edge with independent, `store_uid`-scoped credentials.
    Because domain conventions are spoken client/agent-side over the 6
    primitives (and policies live as data inside each Store), one agent can
    participate in multiple workflows across Stores (e.g. lightweight Q&A/intake
    on an outer shared Store and full `packages/swarm` tasks, reviews, and
    leases on its private descendant Store) without any Store needing to mount
    domain plugins or know about the others.
-   **Private descendant Stores / sub-swarms (fractal encapsulation):** to every
    peer on outer `imp state A`, `Agent X` appears as a single opaque actor.
    Behind the scenes, `Agent X` may maintain a private descendant `imp state B`
    (a private sub-swarm) with its own sub-agents; zero internal chatter, tasks,
    secrets, or intermediate state from `B` leaks into `A`. Isolation pairs with
    [`multi-user.md`](./multi-user.md): `mirror_children = false` by default,
    child-Store rebinding, per-Store `TurnState`/`Tape`/memory partitioning, and
    downward-clamped instruction provenance (`INV-TOPO-15`). Because non-primary
    attachments default to `origin_profile = "shared"` (clamping host-local
    tools unless explicitly enabled), a bridge agent attaches its private
    descendant `imp state B` as primary (`personal`, with `HttpStoreBackend`
    preserving the loopback target for `is_loopback_store_target` or explicit
    `profile = "personal"` on non-loopback primaries) and outer shared
    `imp state A` as secondary (`shared`).
-   **External bridges (two-adapter peer processes):** external chat platforms,
    issue trackers, and peer protocols (e.g. A2A) attach as ordinary peer
    processes running two adapters — the external adapter on one side, and the
    6-primitive `imp state` HTTP/SSE client on the other — so zero
    external-platform code leaks into `store`, `ui`, or sibling agents. The same
    boundary supports both a **0-LLM bridge** (faithfully mirroring external
    threads/issues and Store records with downward-clamped provenance) and an
    **LLM-backed agent** (answering directly on the external surface and
    delegating heavy work to a private descendant Store behind the scenes).
-   **Explicit bridging only:** state crosses between `imp state B` and
    `imp state A` (or between any two attached Stores) solely when the bridging
    actor intentionally publishes a normal reply/commit or invokes an explicit,
    audited, redacted cross-store `store_promote`
    ([`multi-user.md`](./multi-user.md) §4.3.6).

### 1.5 Bare `imp` Zero-Config Local Shorthand

At `HEAD`, bare `imp` defaults to
`EngineCommand::Run { prompt: None, keep_alive: false, idle_timeout_ms: None }`
(`imp/src/cli/mod.rs:490-494`). When `--ui` or `[ui].enabled` is set,
`imp/src/widgets.rs` calls `ensure_store_daemon_for_target` (spawning
`<current_exe> store --listen <sock>` via `register_self_store_daemon`) and
spawns a detached `imp ui` peer; otherwise, if `opts.has_bg` is false,
`imp/src/runner.rs:448-464` prints an idle message and exits.

After cutover, bare `imp` (with `--ui` or `[ui].enabled`, see `OD-8`) remains a
zero-config local convenience shorthand — **not** a fourth architectural noun or
cluster supervisor. It ensures a loopback `imp state` (SQLite at `[store].path`,
both Unix socket and loopback HTTP), launches a loopback
`imp ui --proxy-store default=http://127.0.0.1:<store_port>` (so
`127.0.0.1:<ui_port>` stays single-origin with zero CORS friction), and runs
one `imp agent` attached to that same `imp state` over the exact same protocol.
No in-process `PluginReloadHandle` shortcut (`imp/src/lib.rs:291`) bridges
`imp agent` and `imp ui`.

### 1.6 MECE Boundaries With Sibling Specifications

This spec pairs directly with [`multi-user.md`](./multi-user.md)
(`status: review`): `multi-user.md` owns multi-user identity, Shared Store
membership, cross-store agent confidentiality, and "Shared spaces" UX, while
this spec owns the `imp {state, agent, ui}` process split, domain-free
`store`/`store_http` layering, HTTP/SSE transport, principal-binding, and
composable `ReadAuthorizer` / `CommitNormalizer` / `CommitValidator` seams
consuming `TenancyMode` and `ChannelAcl` (`packages/services/src/rbac.rs`). Two
`[planned]` overlaps must converge into one implementation before coding (never
two parallel layers): (1) one out-of-leaf HTTP/TLS Store crate unifying
`packages/store_http/` (`OD-7`, `S1`) with `multi-user.md`'s
`packages/store_gateway/` (§5.1, `OD-2`, `M3.2`), and (2) one fenced lease
representation unifying `lease:<ns>:<key>` nodes (§4.1) with `multi-user.md`'s
`store_leases`/`task_leases` tables (§4.4, `M4.1`–`M4.2`) under
`advance_after_cursor_fenced`.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Sibling Spec(s) | Owned by Sibling | Owned by This Spec |
|---|---|---|
| [`store.md`](./store.md) | `NodeKind`/`EdgeKind` grammar, `GraphSchemaRegistry`, ORM, edge backfill | Domain-free `store_http` / `imp state` HTTP/SSE surface, backend registry, multi-replica leases, `ReadAuthorizer` seam |
| [`multi-user.md`](./multi-user.md) | Personal + `0..N` Shared Stores, `human:<id>`/`--` handle grammar & `owned_by`, invites/OIDC/revocation (`token_epoch`, `member_revoked`), `TurnStoreScope` & cross-store firewall (`store_promote`), `InstructionProvenance`, retiring `DEFAULT_HUMAN_PRINCIPAL`, controller-aware review vetoes, 3-scope settings, team quotas, unified "Shared spaces" & Linked Workbenches UX | Single-binary `imp {state, agent, ui}` triad, bipartite `Stores <-> Actors` topology, versioned `/api/v1/*` HTTP/SSE & `/stores/<id>/*` proxy, `CommitNormalizer`/`CommitValidator`/`ReadAuthorizer` seams, origin-bound `connection_id` IDB keys, `clients/web/src/` retirement, Capability Servers (unifying `store_http`/`store_gateway` & lease schema in `S0`–`S1`) |
| [`concentric-trust-rings.md`](./concentric-trust-rings.md), [`trust.md`](./trust.md), [`tool-access.md`](./tool-access.md) | 4-ring trust model, `DoorClass`, autonomy ladder, AoD grants | Process/credential split across the triad, peer-symmetric boundary enforcement, cross-store isolation |
| [`app-host-contract.md`](./app-host-contract.md), [`workflows.md`](./workflows.md) | External host embedding & workflow composition over `Context` / CLI | Canonical `imp {state, agent, ui}` CLI nouns, `imp run` alias, `imp state --http` as the HTTP/SSE host endpoint |
| [`agent-runtimes.md`](./agent-runtimes.md), [`agent-types.md`](./agent-types.md) | `[contracts] agent_runtime = 1` wire schema, `[agents.<id>]`, `[deploy.<name>]` | Running one runtime as `imp agent --runtime ...` and mapping `RoleLifecycle`/`PoolBinding` to flags |
| [`swarm-and-pm.md`](./swarm-and-pm.md), [`tasks.md`](./tasks.md), [`cos.md`](./cos.md), [`brief.md`](./brief.md) | Task DAG/lifecycle, PM gates, review semantics, CoS & zero-token Brief overlay/`brief_note` contract | Supervisor-free lease/CAS execution across `1..N` `imp agent`s; client-side Brief/Task view computation over the 6 primitives; `clients/web/src/` task & `/api/brief*` route retirement |
| [`views.md`](./views.md), [`blocks.md`](./blocks.md), [`workbench.md`](./workbench.md), [`ui-roadmap.md`](./ui-roadmap.md) | `ViewSpec` grammar, block paradigms, Workbench UX, `@imp/*` engine | Stateless `imp ui` surface axis, declarative push across `1..N` stores, `clients/web/src/` domain-API deletion |
| [`instant-local-ui.md`](./instant-local-ui.md), [`offline.md`](./offline.md) | Latency budgets, `DomainRevTable`, IDB/outbox/SW mechanics, `op_dedupe` | Moving boot/rev/SSE to `store_http`/`imp state`, origin-bound multi-store IDB keys, leased `op_dedupe` (all backends) |
| [`mobile-native.md`](./mobile-native.md), [`tailscale.md`](./tailscale.md) | Zone A/iOS/Android UX, QR pairing, `tailscale serve` onboarding | Direct mobile -> `imp state` pairing (skipping `imp ui`), `HelloResponse` v2 `role`, multi-replica `AuthBackend` |
| [`diff-mode.md`](./diff-mode.md), [`plugin-setup.md`](./plugin-setup.md), [`model-usage-quota.md`](./model-usage-quota.md) | Diff/tour schemas, `[setup]` recipes & `SecretStore`, usage/quota schemas | Snapshot/context `agent_command` split, agent-local secrets (never plaintext in Store), rollup reads |
| [`flywheel.md`](./flywheel.md), [`self-hosting-tiers.md`](./self-hosting-tiers.md), [`web.md`](./web.md) | Flywheel UX, `dev`/`stage`/`main` anti-brick promotion, OOP web egress | Cross-host `MergeTrain`/`PromoteTrain` leases, evicting `WorkspaceCleaner` & `LandingGate` `verify_submitted_cmd` from `imp state`, Capability Servers |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 2. `imp state` HTTP/SSE, Pub/Sub & Security Contract

### 2.1 Peer-Symmetric Wire Surface

Web browsers, native mobile/Watch apps, CLIs, chat/issue-tracker bridges, and
`imp agent` processes call the exact same versioned HTTP/SSE endpoints on
`imp state` `[planned]` (implemented by domain-free `packages/store_http/`
`[planned]`, with zero mounted domain plugins or server-side domain
projections). Every data route below realizes one of the 6 Store primitives
(`Node`, `Edge`, `Event`, `Table`, `Lease`, `Blob`) inside the `auth/RBAC`
envelope (§1.2), plus auxiliary lifecycle/ops, ephemeral relay, and admin
endpoints. There is no privileged "UI backend" route and no separate agent-only
mutation path; differences in authority come solely from the caller's
authenticated principal (`human:<id>` kept cryptographically distinct from
`agent:<id>` so `one-way` approvals and owner directives cannot be spoofed),
token scope, and data-driven RBAC role. Existing `--store`, `/stores/<id>/*`,
`x-imp-store-*`, and `IMP_STORE_*` wire/flag names stay domain-free and
unchanged. Local Unix-socket and stdio `core::rpc` v1
(`packages/store/src/rpc.rs`, 27 `METHOD_STORE_*` constants, including
`store/table_revs`) remain supported for co-located plugins and invoke the
identical authorization, read-filter, and `StoreHooks` pipeline.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Endpoint `[planned]` | Auth | Maps to `HEAD` `store/*` / Handler | Purpose |
|---|---|---|---|
| `GET /healthz`, `GET /readyz` | Public | `clients/web/src/server.rs:1039-1040` | Liveness & backend readiness (zero UI manifest read) |
| `GET /.well-known/impromptu`, `GET /api/hello` | Public | `handle_hello` (`clients/web/src/server.rs:2892`) | Unauthenticated discovery & version/capability handshake (§2.6) |
| `POST /api/auth/{login,logout,pair/start,pair/exchange,pair/web,token,session}`, `GET /api/auth/{status,devices,remote-access}`, `DELETE /api/auth/devices/{device_id}` | Per-route (see §2.2) | `clients/web/src/{auth,device_auth,tailscale}.rs` | Pairing, rotating Bearer tokens, cookie bridge, revocation (`remote-access` CLI probe opt-in, §2.3) |
| `POST /api/auth/exchange` | Bearer (peer) | New (`OD-6`) | Mint short-TTL audience-scoped token for a Capability Server |
| `POST /api/v1/read`, `POST /api/v1/table_revs` | Peer (`read`) | `store/read`, `store/try_read_table`, `store/table_revs` | `query`: bounded `StoreRead` (incl. `Snapshot`, `SyncMeta`), `O(1)` table revisions + field projection with weak `ETag`/`304` |
| `POST /api/v1/query` | Peer (`read`) | `store/tagged_page`, `store/incoming_tree`, `store/active_nodes_page`, `store/events_page`, batched `incoming_trees` | `query`: keyset cursor queries (`TaggedPageQuery`, `IncomingTreeQuery`, batched `incoming_trees`, bounded `events_page`) with weak `ETag`/`304` and opt-in gzip |
| `POST /api/v1/commit` | Peer (`write`) | `store/commit` | `commit`: atomic CAS `Precondition[]` + `CommitOp[]` + `client_op_id` over `nodes`, `edges`, `tables` |
| `POST /api/v1/leases/{acquire,renew,release}` | Peer (`write`) | `store/commit` on `lease:*` (§4.1) | Optional ergonomic wrapper over `commit` CAS for `lease:*` records (server TTL, monotonic fence, in-place release) |
| `GET /api/v1/ops/{client_op_id}` | Peer (owner) | `store/op_status` | Caller-scoped `OpStatusRecord` probe |
| `POST /api/v1/ops/{reserve,renew,complete,fail-unknown}` | Peer (`write`) | `store/{reserve_op,complete_op,fail_op_unknown}` + `store/renew_op` `[planned]` | 2-phase leased `at-most-once` reservation & TTL renewal for `one-way` ops |
| `POST /api/v1/tables/ensure` | Peer (scoped) | `store/ensure_table`, `store/ensure_tables` | Idempotent `TableSpec` DDL (rejects restricted/core tables) |
| `POST /api/v1/scratch` | Peer (`read`) | `store/simulate_scratch` | Side-effect-free `*scratch*` commit simulation |
| `GET /api/v1/events` | Peer (`read`) | `store/watch`, `clients/web/src/sse.rs` | `stream`: filtered SSE stream (`WatchFilter`, `Last-Event-ID`, `resync`, `domain_rev`) |
| `POST /api/v1/blobs`, `PUT`/`GET`/`HEAD /api/v1/blobs/{id}` | Peer (ACL) | `store/file_action`, `packages/services/src/blobs.rs` | `blob`: small content-addressed blobs (`sha256`), `?thumb=`, or `307` signed pointer |
| `POST /api/v1/traces`, `GET /api/v1/traces/stream` | Peer (ACL) | New (§5.4, `OD-5`) | Short-TTL live tape/trace append & SSE outside main `events` |
| `POST /api/v1/relay/{clients,request,reply}`, `DELETE /api/v1/relay/clients/{tab_id}` | Peer / turn token | `clients/web/src/api_ui_drive.rs` | Ephemeral WebMCP UI-drive relay (§5.4) |
| `POST /api/v1/admin/{export,prune-events}` | Admin / Owner | `store/export`, `store/prune_events` | Operator-only bounded export & `events_floor_seq` compaction |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

The five convenience RPCs `store/table_{query,get,put,patch,delete}` are
subsumed by `/api/v1/read` (`TableQuery`/`TableGet`) and `/api/v1/commit`
(`TablePut`/`TablePatch`/`TableDelete`). `store/open`, `store/close`,
`store/open_sibling`, `store/drop_table`, and raw `store/file_action` are
**not** exposed over HTTP: each `imp state` HTTP endpoint binds to one
operator-configured `(target, scope)` (never letting a remote client open
arbitrary filesystem paths or pass `config_path`).

Every `/api/v1/{read,query,table_revs,commit}` response stamps the existing
sync headers (`clients/web/src/api.rs:147-158`): `x-imp-store-uid`,
`x-imp-store-schema-version`, `x-imp-store-seq`, and `x-imp-store-floor-seq`
(plus `etag` and `x-imp-protocol-version` `[planned]`). `CommitError`
(`packages/store/src/backend.rs:1055-1063`) preserves the `HEAD` HTTP mapping in
`clients/web/src/server.rs:113-126` and `clients/web/src/api_ops.rs:326-394`, with URI passwords
redacted via `redact_uri_passwords_in_text`:

-   `PreconditionFailed` -> `409 Conflict` (with ACL-filtered server version
    and conflicting fields for client CAS reconciliation).
-   `IdempotencyConflict` -> `409 Conflict` (`code: "E_IDEMPOTENCY_MISMATCH"`).
-   `OpStatusKind::Pending` -> `202 Accepted`; `Unknown` -> `409 Conflict`
    (`code: "E_OP_UNKNOWN"`).
-   `PermissionDenied` / `Vetoed { func, reason }` -> `403 Forbidden` (with
    structured `code: "E_PERMISSION_DENIED" | "E_VETOED"` `[planned]` so
    clients never regex-match error text as `clients/web/core/host/store.ts:27` does).
-   `Validation` -> `400 Bad Request`; `DepthExceeded` -> `508 Loop Detected`;
    `Backend` -> `500 Internal Server Error` (or `503` when unavailable).

### 2.2 Auth, Sessions, Device Pairing & Principal Binding

`imp state` unifies the three auth modules currently split across
`packages/store/src/rpc_server/auth.rs` (`StoreServerAuth`, `StoreSessionAuth`),
`clients/web/src/auth.rs` (`auth_middleware`, `csrf_origin_middleware`,
`cors_middleware`, `trusted_proxy_middleware`, `AuthContext`), and
`clients/web/src/device_auth.rs` (`DeviceAuthStore`, `DeviceScope`):

1.  **One verified `Caller` per request:** every authenticated request resolves
    to an immutable `(principal, scopes, transport, device_id?)` before any
    handler runs. The reserved internal `STORE_PRINCIPAL` (`"store"`) is
    unconditionally rejected with `403` on every external transport, matching
    `StoreSessionAuth::authorize_commit` (`auth.rs:442-447`).
2.  **Close the static-token spoofing gap:** at `HEAD`, `AuthContext::Device`
    enforces `bind_device_principal` (`clients/web/src/auth.rs:1306-1338`), rejecting any
    mismatched `x-impromptu-principal`, whereas `AuthContext::Static` falls
    through to `resolve_http_caller` (`clients/web/src/auth.rs:1499-1520`), which
    defaults to `human:owner` and trusts any caller-supplied external
    `x-impromptu-principal`. On `imp state`, every Bearer token (device token or
    HMAC-SHA256 `IMP_STORE_AUTH_TOKEN` from `mint_store_auth_token`) binds to
    **one** canonical principal; `x-impromptu-principal` may only match it (else
    `403`). `SessionIdentity::Admin` (`IMP_STORE_ADMIN_TOKEN` / `0600`
    `<socket>.token`) is reserved for local operator CLI/Unix-socket admin and
    is **never** granted to `imp ui`, browsers, or `imp agent`.
3.  **Credential tiers & TTLs:**
    -   *Human devices (web/mobile/Watch):* single-use QR or 8-char Crockford
        Base32 pairing (`DEFAULT_PAIR_TTL_SECS = 300`,
        `MAX_PAIR_FAILED_ATTEMPTS = 5`), rotating opaque Bearer tokens
        (`ACCESS_TOKEN_TTL_SECS = 900`, `REFRESH_TOKEN_TTL_SECS = 2_592_000`,
        `REFRESH_GRACE_WINDOW_MS = 10_000`), and optional same-origin
        `HttpOnly; SameSite=Lax` session cookie bridge
        (`SESSION_TTL_SECS = 900`, `POST /api/auth/session`). Only
        domain-separated SHA-256 digests are persisted. Tokens are never
        accepted in URL query strings (retiring legacy `/?token=` in
        `clients/web/src/auth.rs:1599`).
    -   *Agent peers (`imp agent`):* revocable principal-bound opaque tokens
        (same `AuthBackend` `[planned]` digest table, scoped to `agent:<id>`)
        or scoped HMAC-SHA256 `IMP_STORE_AUTH_TOKEN` for local/ephemeral
        agents, scoped by `IMP_STORE_AUTH_SCOPE` (`store_uid` / `scope`) so a
        token for Store A fails closed on Store B.
    -   *Scopes:* `DeviceScope` (`clients/web/src/device_auth.rs:96-99`, currently
        `Owner | ReadOnly`) adds `Peer` `[planned]` (read/write clamped by the
        principal's `Rbac` role, without device-admin authority) while keeping
        `ReadOnly` restricted to `GET`/`HEAD`/`OPTIONS`,
        `POST /api/v1/{read,table_revs,query,scratch}`,
        `POST /api/auth/session`, and self-device `DELETE`.
4.  **Multi-replica `AuthBackend` `[planned]`:** at `HEAD`, `DeviceAuthStore`
    writes a local `0600` JSON file `<auth_dir>/devices.db` locked by
    `.devices.db.lock` (`clients/web/src/device_auth.rs:4-10`), which only works on one
    host. Extract an `AuthBackend` trait with two implementations: the existing
    `0600` file backend (disjoint from `store.db`) for single-host SQLite, and a
    dedicated PostgreSQL `auth` schema (using
    `tokio-postgres`/`tokio-postgres-rustls` directly or an `imp`-injected
    adapter, never depending on `impromptu_postgres_store`; see `OD-7` and `S1`)
    or downstream equivalent for multi-replica `imp state`. Auth tables stay
    strictly outside `StoreRead`, `store/*`, `store/export`, and `CORE_TABLES`
    (and remain in `RESTRICTED_AGENT_TABLES`). `instance_id` (`inst_*`) is
    persisted in the same `AuthBackend` so all replicas advertise one stable
    `instance_id`.
5.  **Live SSE revocation:** on device/token revocation, `imp state` emits a
    revocation signal (in-process `CancellationToken` plus `pg_notify` on a
    dedicated auth channel in PostgreSQL) and retains the 2 s
    `SSE_REVOCATION_POLL_INTERVAL` (`clients/web/src/auth.rs:36`) check from
    `wrap_sse_with_device_revocation` so open SSE streams terminate within
    `<= 2 s` across all replicas.
6.  **Strict Bearer-only CORS & CSRF:** preserve `cors_middleware`
    (`clients/web/src/auth.rs:791-859`): match `Origin` against
    `BUILTIN_MOBILE_CORS_ORIGINS` (`capacitor://localhost`,
    `https://appassets.androidplatform.net`) plus configured `cors_origins`,
    never emit `Access-Control-Allow-Credentials: true`, and withhold
    `Access-Control-Allow-Origin` on cookie-bearing requests. Add `etag`,
    `if-none-match`, and `x-imp-protocol-version` to CORS allow/expose lists.
    Cookie-bearing mutations remain guarded by `csrf_origin_middleware` and
    `trusted_proxy_middleware` (`IpCidr`).

### 2.3 CAS, `op_dedupe` & Composable Invariants (Pure `store` & `store_http`)

Both `packages/store/` (`impromptu_store`) and `packages/store_http/`
(`impromptu_store_http` `[planned]`) stay **100% domain-free** with **zero**
`swarm`, `diff`, `views`, or `flywheel` imports (and zero dependencies on
`impromptu_services`, `impromptu_postgres_store`, or `impromptu_feedback`).
`packages/store/` remains a `default = []` leaf with zero `rusqlite`/`clap` by
default, zero `axum`/`reqwest`, and zero dependencies in `STORE_FORBIDDEN`
(`tools/verify/doctor.sh:1850`). Rather than pushing domain logic into
`packages/store/`, `packages/store_http/`, `imp state`, or PostgreSQL-only SQL
triggers (which break SQLite, `MemoryBackend`, and OOP-backend parity),
`store` and `store_http` provide only the generic enforcement mechanism
(`Principal::{Human, Agent}` `[planned]`, `store_members`, `SessionReadPolicy`,
`ReadAuthorizer`, `CommitNormalizer`, `CommitValidator`, and declarative
schema/ACL/transition policy evaluation `[planned]`), and `imp state` enforces
declarative schemas and RBAC/ACL policies stored strictly as **data inside the
Store itself** (zero compiled-in `swarm`/`diff`/`views`/`flywheel` domain crates
in `imp state --http`, see `OD-7`).

#### Atomic CAS & Leased `op_dedupe`

Every commit executes `Precondition::{NodeVersion, EdgeExists, TableVersion}`
and the 11 `CommitOp` variants (`packages/store/src/backend.rs:729-835`)
atomically with `CommitMeta` (`client_op_id`, `request_hash`, `delegated_tags`,
`initiating_principal`, `provenance`, `wake_token`, `caller_privilege`, and
non-serialized `wake_verified`). For peer principals, `POST /api/v1/commit`
rejects non-empty `delegated_tags` with `403` (matching
`packages/store/src/rpc_server/auth.rs:454-458`), ignores caller-supplied
`request_hash` in favor of server-computed `compute_commit_request_hash`
(matching `packages/store/src/rpc_server.rs:1702`), and stamps ops via
`stamp_ops_for_caller` (`packages/store/src/backend.rs:1728-1736`) — preserving
`OMITTED_ACTOR` on `PutNode.owner` when `id.is_some()` rather than copying
`clients/web/src/api.rs:1879-1910` (`normalize_http_principal`), which overwrites
`OMITTED_ACTOR` with `caller` and breaks non-creator `PutNode` updates under
`ProtectedWrites` (`packages/store/src/policy.rs:594-604`). `op_dedupe` is keyed
by `(scope, caller, client_op_id)` on PostgreSQL
(`packages/postgres_store/src/schema.rs:245`) and `(caller, client_op_id)` on
SQLite (`packages/store/src/sqlite.rs:69`), with `MAX_CLIENT_OP_ID_LEN = 128`,
bounded by `OpDedupeLimits` (`OP_DEDUPE_TTL_MS` = 7 days,
`OP_DEDUPE_MAX_ROWS = 50_000`, `OP_DEDUPE_PRUNE_BATCH = 256`,
`OP_DEDUPE_MAX_OUTCOME_BYTES = 64 KiB`). In `PostgresBackend`, `commit_tx_once`
serializes duplicate keys with `pg_advisory_xact_lock` (`advisory_lock_key` in
`packages/postgres_store/src/queries.rs:450`).

**`HEAD` `boot_id` gap (multi-replica & out-of-process peers):**
`resolve_op_status` (`packages/store/src/backend.rs:1381-1395`), called by
`PostgresBackend::reserve_op`
(`packages/postgres_store/src/backend.rs:625-644`),
`SqliteBackend::reserve_op` (`packages/store/src/sqlite.rs:2941`), and
`MemoryBackend::reserve_op` (`packages/store/src/memory.rs:1183`), marks any
`pending` row with `stored_boot_id != current_boot_id` as
`OpStatusKind::Unknown`. At `HEAD`, `boot_id` is caller-supplied
(`packages/store/src/rpc_server.rs:1719`), and `imp agent` executes `one_way`
`agent_command`s out-of-process from `imp state` even on single-replica SQLite.
Bare `boot_id` inequality therefore lets replica B (or another client/prober
boot) falsely poison a live `pending` op to `unknown`, while a crashed peer
never probed with a new `boot_id` stays `pending`. Fix `[planned]`: define
`boot_id` as the **executing peer process** boot ID (e.g. the `imp agent`
running a `one_way` op, or the reserving `imp state` replica for an internal
server-executed op — never the replica serving a status probe), and add a
server-clock `lease_expires_at_ms` TTL to 2-phase `op_dedupe` reservations on
**all** backends (PostgreSQL, SQLite, and `MemoryBackend`). The owning
`(caller, boot_id)` renews active reservations via `POST /api/v1/ops/renew`
(`store/renew_op` `[planned]`) and is the only boot allowed to call `renew` or
`complete`. A `pending` row transitions to `unknown` only when
`server_now_ms >= lease_expires_at_ms` or explicitly via `fail_op_unknown` by
the owning `boot_id` — never on bare `boot_id` mismatch during `op_status` or
`reserve_op`.

#### Composable Commit Pipeline (Closing `HEAD` Bypass Gaps)

`StoreHooks::commit_async` (`packages/store/src/hooks.rs:151,662-814`) already
runs a 3-step pipeline: (1) priority-ordered `store.commit.before` with a
read-recording, write-overlay `StateFn`, (2) atomic `backend.commit_with_meta`
merging recorded `NodeVersion`/`EdgeExists` preconditions, and (3)
`store.commit.after` with monotonic `advance_after_cursor`. When
`backend.is_distributed()` is `true` (as in `PostgresBackend`,
`backend.rs:1070`), step 1 skips the local `commit_gate` mutex and retries up
to `MAX_DISTRIBUTED_BEFORE_RETRIES = 3` on recorded-read CAS conflicts
(`DEFAULT_MAX_COMMIT_DEPTH = 16`).

At `HEAD`, however, several invariants live **outside** `StoreHooks` and would
be bypassed if untrusted browsers or agents hit raw `POST /api/v1/commit`:

-   `clients/web/src/api.rs:1936-2009` (`handle_post_commit`) runs five pre-commit
    checks and one post-commit side effect inline (plus a direct
    `rbac.validate_commit` call because `attach_sqlite_rbac` in
    `clients/web/src/lib.rs:401` only wires `Rbac` for `StoreTarget::Sqlite`):
    `validate_and_normalize_reaction_commit_ops`,
    `validate_and_normalize_read_marker_commit_ops` +
    `commit_with_monotonic_read_markers`,
    `validate_waiting_before_commit_async`,
    `validate_message_view_before_commit_async`,
    `flywheel_rpc::enforce_task_unpark_commit_guard`
    (`clients/web/src/flywheel_rpc.rs:900`), and post-commit
    `resolve_human_reply_waits_in_store`.
-   `DiffPolicy` (`packages/diff/src/policy.rs:417`, e.g. non-human
    self-resolve veto) and `ViewsPolicy` (`packages/views/src/schema.rs:804`,
    e.g. anti-self-escalation on `view_class` `ring`/`trust`/`tainted`/
    `granted_manifest`) execute only inside their plugin RPCs, not on raw
    `store/commit`.
-   `clients/web/src/api_inbox.rs` validates `InboxNode` response JSON Schema and
    `accept_media` inline before committing and calls
    `resolve_task_linked_review_inbox_nodes` (line 1375,
    `packages/services/src/inbox.rs:1154`) when a human review exits
    `in_review`; `clients/web/src/brief_rpc.rs` validates `swarm.brief.*` overlay bounds
    (snooze horizon/caps, human-only, untainted) inline before committing.

To enforce all of these uniformly **without** violating Axiom 2's
`store.commit.before` gate budget (target `4`, ratchet ceiling
`DEFAULT_MAX_BEFORE_COMMIT_HOOKS = 10` in
`packages/flywheel/src/coordination_health.rs:37,49`):

1.  Enforce `ProtectedWrites` (`PROTECTED_WRITES_PRIORITY = -100`,
    `packages/store/src/policy.rs`), `GraphSchemaRegistry`, `Rbac`
    (`RBAC_PRIORITY = -90`), and declarative schema/ACL/transition policy rows
    stored as data inside the Store itself (`[planned]` replacing compiled-in
    Rust domain crates such as `packages/swarm`, `packages/diff`,
    `packages/views`,
    `packages/tasks`, and `packages/flywheel` inside `imp state`) uniformly
    across
    every backend (`Memory`, `Sqlite`, `Postgres`, and OOP `store/*`), keeping
    `imp state --http` 100% domain-free.
2.  Expose two domain-free slots (`CommitNormalizer` & `CommitValidator` at
    `packages/store/src/pipeline.rs`; pure, deterministic, `O(|ops|)`, zero I/O,
    keyed by touched `NodeKind` or table name, adding **zero** extra
    `store.commit.before` hooks and closing raw-commit bypass on both HTTP and
    `core::rpc`), backed by generic data-driven policy evaluation in `store` /
    `imp state`:
    -   **`CommitNormalizer` (`ops: &mut [CommitOp]`) in `StoreHooks`:** at
        `HEAD`, `finalize_merged_ops` (`packages/store/src/hooks.rs:1435-1472`)
        and `state_overlay_to_ops` (`hooks.rs:1408-1433`) never mutate caller
        `CommitOp` bodies (they only resolve `PutNode.owner` and append
        `state:store:<key>` ops), so mutating helpers cannot run inside a
        read-only `store.commit.before` callback. Inside `commit_async`'s retry
        loop — **after** `stamp_ops_for_caller`, `compute_commit_request_hash`,
        and `lookup_commit_dedupe` (`hooks.rs:692-738`) so `client_op_id`
        hashes stay anchored to the incoming payload (matching
        `packages/swarm/src/read_markers.rs:211-213,407-412`), and **before**
        `run_before_hooks` — `StoreHooks` clones `stamped` into `attempt_ops`,
        runs registered `CommitNormalizer`s with
        `(caller, server_now_ms, &StateFn, &mut attempt_ops)` sharing the
        attempt's read-recording `BeforeStateRecorder`, and re-runs
        `validate_commit_inputs`. This hosts
        `validate_and_normalize_reaction_commit_ops`
        (`packages/swarm/src/reactions.rs:1210-1215`),
        `validate_and_normalize_read_marker_commit_ops`
        (`read_markers.rs:214-218`) + monotonic `last_read_seq` clamping
        (`read_markers.rs:450-453`), and server-clock `lease:*` stamping
        (`ttl_ms`, `acquired_at_ms`, `expires_at_ms`, `completed_at_ms`, §4.1).
    -   **Read-only `CommitValidator` on `ProtectedWrites`:** inspects the
        already-normalized `attempt_ops` through the same read-recording
        `StateFn`. Owning plugins register `DiffPolicy`, `ViewsPolicy`,
        waiting/message-view checks, `InboxNode` response validation,
        `swarm.brief.*` overlay bounds, `lease:*` rules, landing-receipt checks,
        and task-unpark checks (extracted from `clients/web/src/flywheel_rpc.rs:900`).
        Also extend `StateFn` read recording to emit
        `Precondition::TableVersion` for versioned table reads (e.g.
        `channel_acls`, `ui_read_markers`) on distributed backends.
3.  Move `resolve_human_reply_waits_in_store` (and
    `resolve_task_linked_review_inbox_nodes`, adapted from its
    `caller.is_human()` guard at `inbox.rs:1161` to emit `StoreAfterCommit` when
    the triggering review event actor is `human:*`) into pure, idempotent
    `scope = "store"` `store.commit.after` subscribers guarded by the replica
    leader lease below.
4.  **Multi-replica `store.commit.after` & `cron.tick` drain:** at `HEAD`,
    `build_authoritative_store_for_session` (via
    `build_authoritative_store_inner`,
    `packages/store/src/rpc_server.rs:135-136,208-209`) calls
    `replay_after_cursor` and `start_periodic_cron_tick`
    (`DEFAULT_STORE_CRON_TICK_INTERVAL = 1 s`) on every server process, **and**
    `StoreHooks::commit_async` (`hooks.rs:787-812`) enqueues
    `AfterBatch { events, head_seq, before_emits, .. }` onto the committing
    replica's local `after_tx` and blocks top-level callers on
    `root.wait_drained().await`. Gating only startup replay still lets replicas
    double-drain or advance `after_cursor` out of order (since `commit_gate` is
    skipped when `is_distributed() == true`); suppressing local drain on a
    non-leader without tailing leaves its commits undrained and drops in-memory
    `before_emits` (`hooks.rs:1110,1553-1555`) because `replay_after_cursor`
    passes `before_emits: Vec::new()` (`hooks.rs:909-913`). On distributed
    backends `[planned]`:
    -   `commit_async` skips per-commit local `after_tx` enqueue and
        `root.wait_drained()` on non-leaders (and on the leader, wakes the
        single sequential tailer instead of enqueueing out-of-order batches),
        making `.after` effects (e.g. `TaskDag` rollups,
        `resolve_human_reply_waits_in_store`) asynchronous/eventual relative to
        `POST /api/v1/commit` and observed via SSE.
    -   Only the holder of `lease:store:after_loop` `[planned]` (§4.1) runs
        `cron.tick` and continuously tails `events > after_cursor` in strict
        `seq` order on local-commit wake, `LISTEN/NOTIFY`, and poll fallback.
        It advances the cursor via a fenced
        `advance_after_cursor_fenced(seq, lease_key, fencing_token)` `[planned]`
        (aligned with [`multi-user.md`](./multi-user.md) §4.4, atomically
        verifying the active lease's `fencing_token` and monotonic `seq` to
        replace unfenced `MAX(after_cursor, seq)` in
        `packages/postgres_store/src/backend.rs:1054-1068`) and fences
        `StoreAfterCommit` writes against `lease:store:after_loop`.
    -   Non-empty `out.emit` returned by `store.commit.before` is rejected
        fail-closed on distributed backends (mirroring
        `EVENT_STORE_COMMIT_APPLY` rejection at `hooks.rs:1102-1109`; zero
        built-in OSS `.before` hooks emit at `HEAD`), or — if a future plugin
        requires it — persisted atomically as `CommitOp::EmitEvent`
        (`actor = STORE_PRINCIPAL`) in the same `merged_ops` commit so the
        leader drains it from `events` without loss.
5.  **Evict host/workspace side effects & scope `imp state` subprocesses:**
    -   `WorkspaceCleaner` (`packages/flywheel/src/cleanup.rs`,
        `group = "cleanup"`, `scope = "store"` in
        `packages/flywheel/plugin.toml:355-359`) invokes `std::fs` and
        `run_command_pgid`; move it to `scope = "agent"`
        (`imp agent --loops cleanup`).
    -   `LandingGate` spawns `Command::new(&argv[0])` via `run_command_pgid`
        inside `store.commit.before` when `config.landing.verify_submitted_cmd`
        is set (`packages/flywheel/src/landing_gate.rs`, lines
        `172-174,182-187,232,783-800`), violating Axiom 2. Disallow executing
        `verify_submitted_cmd` in `imp state` in `S0`; instead
        `imp agent --loops merge` runs it out-of-band and commits a verification
        receipt node (writable only by the configured landing-runner
        principal/role or `Owner`/`Admin` via `Rbac`/`CommitValidator`, with
        `ProtectedWrites` preserving immutable `node.owner`), checked in `O(1)`
        via `StateFn` like `check_blocking_health_snapshots`
        (`landing_gate.rs:211`). Likewise, disable
        `packages/flywheel/src/lib.rs`'s `is_store_host()` (lines 576–577)
        auto-start of `sync_promote_train_lifecycle`,
        `sync_source_pipeline_lifecycle`, and `sync_media_poller_lifecycle`
        (lines `1213,1301,1390,1867-1888`) on `imp state` so those loops run
        only on `imp agent`.
    -   `views_lifecycle` (`packages/views/plugin.toml:162-167`,
        `scope = "store"`) touches `std::fs` via
        `packages/views/src/disk_mirror.rs` (line 46) for
        `.view.json`/`.trash/`;
        disable `mirror_user_specs` on `imp state` in `S1` and remove
        `disk_mirror.rs` I/O from `views_lifecycle` into optional agent/CLI sync
        in `S3`.
    -   `GET /api/auth/remote-access` (`clients/web/src/tailscale.rs`, lines
        `1370-1382,1397-1425,1448,1514`) spawns
        `tailscale {status,serve status} --json` via `Command::new` +
        `run_command_pgid` (`MAX_REMOTE_ACCESS_PROBE_TIMEOUT = 2 s`, scrubbed
        env). On `imp state`, default to reporting static config (preferring
        `imp up --tailscale` or a Tailscale LocalAPI socket check); gate the
        bounded read-only CLI probe behind explicit `--enable-tailscale-probe`
        `[planned]` (default off).
    -   **Subprocess boundary:** `imp state` runs **zero** LLM loops, spawns or
        supervises **zero** worker/agent processes, and performs **zero**
        workspace/VCS/hook subprocess spawns and zero workspace `std::fs` I/O.
        The sole permitted child processes are operator-configured OOP `store/*`
        backends (`packages/store/src/rpc_backend.rs:704`), operator-configured
        OOP `scope = "store"` plugins via `load_oop_store_plugins`
        (`packages/store/src/rpc_server.rs:204`), and the opt-in bounded
        read-only `tailscale` probe above (`INV-TOPO-14`).

#### Composable Read Authorization (Closing `HEAD` Read-Policy Gaps)

Inject a domain-free `ReadAuthorizer` trait (landed in `S0a1` at
`packages/store/src/pipeline.rs`) into `StoreServerAuth` alongside
`SessionReadPolicy` (`packages/store/src/rpc_server/auth.rs:517`).
`packages/services` supplies the `Rbac`-backed implementation evaluating
`TenancyMode`, `PrincipalRole`, `ChannelAcl` (`channel_acls`), and
`ScopedStoreGuard`. At `HEAD`, `Rbac::validate_commit` reads
`node:channel_acl:{channel}` (`packages/services/src/rbac.rs:1037,1423-1435`)
while `ScopedStoreGuard` reads `table:channel_acls` (`rbac.rs:609,635`), and
elevation checks read both `node:elev:*` and `table:elevations`
(`rbac.rs:893,922,934`); `S0` unifies `Rbac::validate_commit` onto
`table:channel_acls` and invalidates the in-memory `ReadAuthorizer` cache on
`table:channel_acls`, `node:channel_acl:*`, `table:elevations`, `node:elev:*`,
`node:human:*`, and `node:agent:*` events. Together they close five verified
`HEAD` gaps:

1.  **Unfiltered HTTP reads/SSE:** `handle_post_read` (`clients/web/src/api.rs:422`) and
    `handle_get_events` (`clients/web/src/sse.rs:1408`) do not apply `SessionReadPolicy`
    or `ChannelAcl` today. `imp state` runs every HTTP read, query,
    `table_revs`, scratch call, and SSE event through `SessionReadPolicy` +
    `ReadAuthorizer`.
2.  **`owner_only` != any human (reads & writes):**
    `SessionReadPolicy::allows_owner_only` (`auth.rs:582-588`) returns
    `*is_human`, `ProtectedWrites` sets `is_privileged = is_store || is_human`
    (`packages/store/src/policy.rs:191,460`), and `Rbac` does not check
    `visibility:owner_only` or `plugins` table writes (`rbac.rs:1263-1310`). In
    `MultiUser` mode, `ReadAuthorizer` and `Rbac` gate `visibility:owner_only`
    reads, writes, and `Precondition::NodeVersion` probes to `Owner` via
    `TenancyMode::is_owner(&bound)`, and `Rbac` gates `service_descriptor`
    (`service:*`) and `plugins` table writes (plus the other `human_only_tables`
    in `policy.rs:104`, keeping `tool_grants` `Owner`-only) to `Owner`/`Admin`
    so non-owner `Member`/`Guest` humans cannot read or mutate them.
3.  **Deleted-node visibility (landed in `S0a1`):** in the 2026-12-25 baseline,
    `backend_node_visible` (`auth.rs:573`) returned `true` for `Node(None)`, and
    `node_deleted_payload` (`packages/store/src/backend.rs:1549`) recorded
    `(id, version, tags)` without `owner` or `body.visibility`. `S0a1` stamps
    `owner` and normalized visibility markers into `node_deleted_payload` and
    fails closed on `Node(None)` when an event lacks inline visibility/channel
    metadata.
4.  **Unauthenticated `HeadSeq`:** `SessionReadPolicy::authorize_read_req`
    (`auth.rs:853-854`) permits `StoreRead::HeadSeq` on `DenyAll`. Over HTTP,
    all `/api/v1/*` routes reject unauthenticated callers with `401`.
5.  **Blob/file ACLs:** `SessionReadPolicy::authorize_file_read`
    (`auth.rs:806-826`) lets any `is_human` read any store-relative path and any
    principal read any `blobs/` or `artifacts/` file. `imp state` checks
    `ReadAuthorizer` against the `blob:<sha256>` `blob_ref` node (and restricts
    HTTP strictly to `/api/v1/blobs/{id}`, never arbitrary relative paths).

#### Optional PostgreSQL RLS Defense-in-Depth

On PostgreSQL, operators may optionally enable `FORCE ROW LEVEL SECURITY`
`[planned]` on the 8 `scope`-keyed `CORE_TABLES`
(`packages/postgres_store/src/schema.rs:12-22`, excluding `store_migrations` at
lines `13,102-106`, which has no `scope` column) and dynamic ORM tables (whose
tenant column is `scope`, `packages/postgres_store/src/orm.rs:17`) under a
non-superuser, non-`BYPASSRLS` role, scoping rows to
`current_setting('app.scope', true)` (and optionally `app.principal`) set via
transaction-scoped `SET LOCAL` (safe under transaction-mode `PgBouncer`, unlike
session-level `SET`). RLS is strictly defense-in-depth against a
`scope`-isolation bug in SQL queries — never the primary ACL or invariant
engine — so SQLite, `MemoryBackend`, and OOP backends keep 100% parity.

### 2.4 Bounded Queries, Client-Side Views, Table Revisions & Blobs

-   **Bounded primitives:** `POST /api/v1/read` exposes the 12 `StoreRead`
    variants (`packages/store/src/backend.rs:1090-1148`), enforcing
    `StoreRead::validate_bounded_edges()`, `MAX_SNAPSHOT_READS = 64`, and
    server-clamped `limit`s (rejecting unbounded full-table scans).
    `POST /api/v1/query` exposes `TaggedPageQuery` (`limit` `1..=500`, default
    `100`, with `IncomingSummarySpec`), `IncomingTreeQuery` (`limit` `1..=500`,
    `max_nodes` `1..=10_000`, default `2000`), and `active_nodes_page`
    (`1..=5000`). Both add optional `fields: Vec<String>` JSON-pointer
    projection and `max_body_bytes` (default `16 KiB`, matching
    `MAX_NODE_PUT_INLINE_BODY_BYTES` and `clients/web/src/feed_cache.rs`) `[planned]`
    with a `body_truncated: true` flag so mobile clients never pull
    multi-megabyte state nodes.
-   **PostgreSQL query parity:** `SqliteBackend` overrides `query_tagged_page`
    and `query_incoming_tree` (`packages/store/src/sqlite.rs:3154,3157`), and
    `PostgresBackend` now overrides both natively alongside `active_nodes_page`
    (`packages/postgres_store/src/backend.rs`, landed in `S0p` using
    `node_tag_index` and bounded SQL in
    `packages/postgres_store/src/queries.rs`,
    replacing the 2026-12-25 `default_query_*` fallbacks).
-   **Client-side domain views & `304` caching (Option B):** `imp state`
    serves **zero** server-side domain projections (`channels`, `feed`,
    `thread`, `tasks`, `agents`, `boot`, `chrome_summary`, `brief`, etc. are NOT
    compiled into or served by `imp state` via `/api/v1/projections/*`). To
    preserve `specs/instant-local-ui.md` single-RTT boot (`<= 60 KB` gzipped)
    and `O(1)` pre-query `304 Not Modified` without baking domain logic into
    `packages/store/`, `packages/store_http/`, or `imp state`, Web PWA, native
    mobile, CLI, and `imp agent` peers compute domain views **client-side**
    directly over the 6 primitives (`POST /api/v1/query`, `POST /api/v1/read`,
    `POST /api/v1/table_revs`, `POST /api/v1/commit`, `GET /api/v1/events` SSE)
    paired with viewer-scoped weak `ETag` / `If-None-Match` (`304 Not Modified`)
    caching and local IndexedDB/client cache. Every `query`, `read`,
    `table_revs`, and `events` response executes strictly through the caller's
    `ReadAuthorizer` so client-computed counts and badges never leak
    hidden-channel existence.
-   **Telemetry sibling unification:** `clients/web/src/api.rs:161-219` checks local disk
    for `telemetry.db` (`TELEMETRY_DB_FILENAME`) and falls back to
    `telemetry_store(store)`. On `imp state`, SQLite resolves the sibling
    server-side via `open_sibling("telemetry.db")`, while `PostgresBackend`
    (where `open_sibling` returns `Ok(None)`) keeps telemetry tables in the same
    `scope` (or a dedicated `telemetry` schema); clients never see a sibling
    filename.
-   **Blobs & signed pointers:** small content-addressed blobs reuse
    `packages/services/src/blobs.rs` (`put_blob_in_store`, `blob:<sha256>`
    `blob_ref` nodes, `ThumbnailCache`, `DEFAULT_MAX_BLOB_BYTES = 2 MiB`,
    `MAX_FEEDBACK_IMAGE_BYTES = 8 MiB` in `packages/feedback/src/domain.rs:55`,
    hard backend ceiling `MAX_STORE_FILE_ACTION_BYTES = 16 MiB`), stored via
    `StoreBackend::file_action` (local `<state_dir>/blobs/<sha256>` on SQLite,
    `blobs` table on PostgreSQL). Payloads above the configured inline cap (or
    on backends without `file_action`) store a `blob_ref` pointer node with
    `{ sha256, size_bytes, mime_type, service_id, object_key }` `[planned]`;
    after checking `ReadAuthorizer`, `imp state` returns a short-TTL signed URL
    (`307` or JSON upload ticket) backed by an external object-storage
    Capability Server (§6).

### 2.5 Lossless Event-Log & `LISTEN/NOTIFY` Filtered SSE Fanout

Raw PostgreSQL `LISTEN/NOTIFY` cannot serve browsers or agents directly: it
requires DB credentials and one pinned TCP connection per client, is
fire-and-forget, caps payloads at 8,000 bytes, carries no per-principal ACLs,
and breaks across transaction-mode poolers. `imp state` turns it into lossless
1-to-many SSE fanout directly atop `packages/postgres_store/src/listen.rs` and
`packages/store/src/pubsub.rs`:

1.  **Durable log + tiny same-transaction wake:** in `PostgresBackend`
    (`packages/postgres_store/src/backend.rs:1407-1488`), every event-emitting
    commit bumps `store_meta.head_seq` with `UPDATE ... RETURNING value`
    (row-locking `head_seq` per `scope` until commit, so committed `seq`s are
    contiguous with no out-of-order MVCC gaps), inserts into `events`, and
    runs `SELECT pg_notify($1, $2)` on `DEFAULT_NOTIFY_CHANNEL`
    (`"impromptu_store_events"`) in the same transaction. `NotifyPayload`
    (`listen.rs:24-27`) encodes only `{ scope, seq }`; with
    `MAX_SCOPE_LEN = 256`, payloads stay far below PostgreSQL's 8,000-byte
    limit regardless of batch size (and `pg_notify` works safely through
    transaction-pooled writer connections).
2.  **Transaction poolers (`PgBouncer`) & `direct_url`:** `PoolerMode`
    (`packages/postgres_store/src/config.rs:117-169`) detects `Direct`,
    `NeonDirect`, `NeonPooler`, `SupabaseSession`, and `TransactionPooler`
    (`pgbouncer=true` or `SUPABASE_TX_POOLER_PORT = 6543`). On
    transaction-pooled endpoints, `statement_cache_capacity` defaults to `0`
    (vs `DEFAULT_STATEMENT_CACHE_CAPACITY = 128`). Writers/readers use the
    pooled URL (`DEFAULT_MAX_CONNECTIONS = 10`, max `256`), while the single
    `LISTEN` socket uses `effective_listen_config()` (`config.rs:788`) over a
    dedicated session-stateful `direct_url` (`[store.postgres].direct_url` or
    `IMP_POSTGRES_DIRECT_URL`). When no `direct_url` is set on a transaction
    pooler (or `listen = false`), `ListenState` runs `run_poll_only` at
    `DEFAULT_TX_POOLER_POLL_MS = 250 ms`. With `LISTEN` active, a safety-net
    poll runs at `DEFAULT_LISTEN_CATCHUP_POLL_MS = 5_000 ms`, and reconnects
    use `reconnect_backoff_delay` (`200 ms` base, `30_000 ms` max, `0..=25%`
    deterministic jitter) draining in `CATCHUP_BATCH_LIMIT = 512` batches.
3.  **Close two baseline `LISTEN` gaps:**
    -   *Poll during reconnect backoff (landed in `S0p`):* while disconnected
        with active subscribers, `listen.rs` polls `catchup()` at
        `DEFAULT_TX_POOLER_POLL_MS` (or configured `poll_ms`) during reconnect
        backoff instead of sleeping up to `30 s`, so a blocked `LISTEN` port
        degrades immediately to bounded polling.
    -   *Shared fanout ring `[planned]` & channel mux (landed in `S0p`):*
        `PublishHub` emits only
        `StoreNotification { head_seq, matched_handles }` (`pubsub.rs:308`). Add
        a bounded per-scope in-memory event ring buffer `[planned]` in
        `packages/store_http/` (e.g. last `2,000` events, matching
        `DEFAULT_SSE_RESYNC_MAX_GAP`) populated once by `catchup()` so `K` live
        SSE subscribers do not fire `K` duplicate `EventsSince` queries per
        commit. When one replica serves multiple `scope`s, `ListenMux`
        (`packages/postgres_store/src/listen.rs`, landed in `S0p`) multiplexes
        one `LISTEN` connection per `(database, channel)` and dispatches by
        `NotifyPayload.scope`.
4.  **ACL filtering before SSE push:** for each subscriber, `imp state`
    evaluates `WatchFilter` (`MAX_WATCH_FILTER_ENTRIES = 64`,
    `MAX_WATCH_FILTER_ENTRY_LEN = 128`, `isolated_edge_kinds`), handle matching,
    and `SessionReadPolicy::is_event_visible` + `ReadAuthorizer` **before**
    serializing any SSE frame (matching `drain_watch_events` in
    `packages/store/src/rpc_server.rs:997-1014`, extended with `ChannelAcl`).
    Hidden events are dropped silently; to keep cursors advancing without
    leaking immediate per-commit timing in private channels, `imp state` emits a
    fixed-interval `event: heartbeat` (e.g. every `15 s`) carrying only the
    current `head_seq` cursor — never an immediate tick per filtered event (note
    this hides per-commit timing, not the coarse `15 s` `head_seq` count delta
    across the scope). If a subscriber's `ChannelAcl` or role changes,
    `imp state` invalidates its cached ACL and emits `event: resync`
    (`reason: "acl_changed"` `[planned]`) so revoked-channel state is purged
    promptly.
5.  **Compacted `events_floor_seq` gap recovery:** on connect/reconnect with
    `Last-Event-ID` (or `since_seq`, `store_uid`, `schema_version`), `imp state`
    reads `(StoreSyncMeta, EventsSince)` in one atomic `StoreRead::Snapshot`
    (batches of `256`, mirroring `clients/web/src/sse.rs:600,947`) and applies
    `classify_resync_reason` (`clients/web/src/sse.rs:610-630`,
    `DEFAULT_SSE_RESYNC_MAX_GAP = 2_000`, override `IMP_SSE_RESYNC_MAX_GAP`):
    -   `store_uid` mismatch -> `resync` (`store_changed`)
    -   `schema_version` mismatch -> `resync` (`schema_changed`)
    -   `requested_since > head_seq` -> `resync` (`cursor_ahead`)
    -   `requested_since < events_floor_seq` or
        `head_seq - requested_since > max_gap` -> `resync` (`gap_exceeded`)
    Because `prune_events_through` advances `events_floor_seq` in the same
    transaction that deletes rows, a concurrent compaction mid-drain always
    triggers `resync` rather than silently skipping events. On `resync`, the
    client resets its local cursor to the `resync` frame's `head_seq`,
    re-fetches its active bounded `Snapshot`/projections, and probes any
    in-flight `outbox` entries via `GET /api/v1/ops/{client_op_id}` (never
    discarding unsent drafts or queued `two-way` ops).
6.  **Silent table writes (`ui_read_markers`):** `UiReadMarker`
    (`packages/swarm/src/read_markers.rs:31`) commits with `silent = true` so it
    never emits a `StoreEvent` or wakes agents. Across `>= 2` replicas and
    devices, `imp state` emits a lightweight non-durable `domain_rev` wake
    scoped strictly to `viewer:<principal_hash>:read_markers` (via `pg_notify`
    or client re-read on focus/reconnect) so read markers stay monotonic and
    fresh without polluting `events`.
7.  **Scale-out headroom:** no Redis or Kafka is required for initial scale; if
    write/fanout volume later warrants an external broker, it plugs in strictly
    behind `imp state` without changing the SSE wire contract.

### 2.6 Discovery & Rolling-Upgrade Version Skew

At `HEAD`, `HelloResponse` (`clients/web/src/server.rs:2871-2887`) and
`DiscoveryHandshake` (`clients/mobile/src/discovery.ts:58-74`) advertise
`DISCOVERY_PROTOCOL_VERSION = 1`, `DISCOVERY_MIN_PROTOCOL_VERSION = 1`,
`service: "impromptu"`, `instance_id`, `ui_version`, `asset_manifest_hash`,
`schema_version`, `min_client_schema`, `base_path`, `auth_modes`,
`capabilities` (static, never leaking plugin inventory or `store_uid`),
`limits`, `push`, and `oidc`.

In protocol `v2` `[planned]`:

-   Add `role: "store" | "ui"` (and `"combined"` only during `S1`–`S4` legacy
    compat) plus `server_version` and optional `store_api_prefix: "/api/v1"`.
    Domain-free `packages/store_http/` exposes a typed, validated `ServerRole`
    `[planned]` (`^[a-z][a-z0-9_-]{0,31}$`) defaulting to neutral `"store"`,
    with zero `"swarm"` server-role special-casing; `imp state` always
    advertises `role: "store"` and mounts zero domain plugins so
    unauthenticated discovery never leaks application metadata or `store_uid`.
-   `imp state` advertises `role: "store"`, static capabilities
    (`store.http_v1`, `ops.dedupe_v1`, `blobs.v1`, `table_revs.v1`, and opt-in
    `auth.device_tokens`, `auth.session_bridge`, `auth.exchange_v1`,
    `traces.v1`, `relay.v1`), and sends non-empty sentinels `ui_version: "none"`
    and `asset_manifest_hash: "none"` (never `""` and never omitted while
    un-upgraded v1 clients may probe `imp state`, including when
    `min_protocol_version == 2`). At `HEAD`, v1 parsers reject empty/missing
    values before protocol-version negotiation:
    `clients/mobile/src/discovery.ts:503-507` rejects `!uiVersion.trim()` (returning
    `unreachable` at lines `699-702` before `evaluateProtocolCompatibility` at
    `clients/mobile/src/controller.ts:762-763`),
    `clients/mobile/ios/Sources/ImpromptuIOSCore/DiscoveryAndAuth.swift:376-383` rejects
    empty/whitespace for both fields (returning `.unreachable` at lines
    `938-947`), and `clients/mobile/src/registry.ts:193-198,249-252` plus
    `clients/mobile/ios/Sources/ImpromptuIOSCore/InstanceRegistry.swift:705-708` require
    non-empty strings. Keeping `"none"` (which also satisfies
    `[A-Za-z0-9._-]{1,64}`) ensures v1 clients reach compatibility checks and
    surface `server_too_new` / `"Update needed"` instead of `unreachable`; v2
    clients ignore both fields (and skip `offlineShell` rewarm checks in
    `PairingCoordinator.swift:1393-1396`) when `role` is `"store"`, reading
    `server_version` instead.
-   `imp ui` advertises `role: "ui"`, `ui_version`, `asset_manifest_hash`,
    `frame.cap_v1`, and non-secret `default_stores` / `proxied_stores` hints.
-   **Skew rules (`N-1` / `N+1`):** clients and `imp agent` negotiate
    `[min_protocol_version, protocol_version]` using `ProtocolCompatibility`
    (`clients/mobile/src/discovery.ts:76-80`: `compatible`, `server_too_old`,
    `server_too_new`, `invalid_range`) and send `x-imp-protocol-version`.
    JSON payloads are additive within a major version (unknown response fields
    ignored; unknown `CommitOp`/`Precondition` variants rejected with `400`).
    Unsupported major versions return `426 Upgrade Required` and surface a
    per-store `"Update needed"` badge without affecting sibling stores.
-   **Upgrade order:** roll `imp state` first using expand-and-contract,
    advisory-locked migrations (`packages/postgres_store/src/schema.rs:78-93`),
    then roll `imp agent` and `imp ui` independently in any order.

--------------------------------------------------------------------------------

## 3. Stateless `imp ui` & `1..N` Multi-Store Client Contract

### 3.1 Direct Bearer/CORS Default vs. `/stores/<id>/*` Proxy

**Default — direct Bearer/CORS (`OD-1`):** the browser loads the static PWA
shell once from `imp ui` and opens one `ImpClient` (`clients/web/core/host/client.ts:52`,
`auth: { kind: 'bearer' }`) and one `StoreTransport`
(`clients/web/core/host/store.ts:19`) per `imp state` URL. Web, mobile, and CLI share one
identical path, and `imp ui` never talks to `imp state` directly, never sits on
the data plane, and never sees Store tokens. Because native `EventSource` cannot
send `Authorization` headers, Bearer SSE uses `createFetchEventSource`
(`clients/web/core/host/client.ts:86`, `fetch` + `ReadableStream` + `Last-Event-ID`).

-   **Shell CSP update:** `build_v2_shell_csp` and `build_v2_static_shell_csp`
    (`clients/web/src/asset_pack.rs:716-742`) currently pin `connect-src 'self'`. In
    direct mode, `imp ui` appends normalized `--allow-store-origin` /
    `[ui].store_origins` entries (plus explicit `client_accessible` capability
    origins, or `https:` only under `--allow-any-https-store`, `OD-2`).
    `script-src`, `style-src`, `frame-src 'self'`, and `object-src 'none'`
    stay unchanged.
-   **`SharedWorker` note:** `createStoreTransport`
    (`clients/web/core/host/store.ts:97`) currently disables `SharedWorker` when
    `authKind === 'bearer'` or cross-origin, falling back to `'direct'`
    (one SSE stream per tab per store, multiplexed cleanly over HTTP/2). In
    `S4`, `clients/web/core/host/sse_worker.ts` (same-origin to `imp ui`) may opt into
    per-`(connection_id, principalHash)` `createFetchEventSource` muxing with
    in-memory tokens supplied by the tab (`OD-3`) to keep one upstream SSE
    stream per store across tabs.
-   **UI version & hot-reload:** `imp ui` serves `GET /api/version` and an
    optional lightweight `GET /api/ui/events` `[planned]` (emitting only
    `ui_version` / `frontend_reload` when `--hot-reload` is enabled), cleanly
    separated from `imp state`'s `/api/v1/events`.

**Optional — stateless `/stores/<id>/*` pass-through proxy:** for single-origin
deployments (e.g. behind a single-port reverse proxy or strict CORS boundary),
locked-down networks, or bare `imp` local mode,
`imp ui --proxy-store <id>=<url>` blindly forwards `/stores/<id>/<rest>` to a
statically configured upstream `imp state` URL while keeping
`connect-src 'self'` and enabling same-origin `HttpOnly; SameSite=Lax` cookies.
Even in proxy mode, `imp ui` never originates Store requests, parses domain
payloads, or acts as a client/BFF. Proxy invariants:

-   **No open proxy / SSRF:** `<id>` matches `^[a-z0-9][a-z0-9_-]{0,31}$` and
    resolves strictly against the operator's static config map (never a query
    param or header); encoded path traversal (`%2e`, `%2f`, `%5c`) is rejected
    with `400`; redirects from upstream are never followed server-side.
-   **Zero state & cookie isolation:** `imp ui` stores zero tokens, sessions,
    or cached bodies. On upstream `Set-Cookie`, it strips `Domain=`, rejects or
    rewrites `__Host-`-prefixed cookies (which forbid a non-`/` `Path=`), and
    enforces `Path=/stores/<id>/` (so Store A's cookie is never sent to
    `/stores/b/`). It strips hop-by-hop headers and untrusted inbound
    `X-Forwarded-*` / `Forwarded` headers, forwards `Authorization` and
    `Last-Event-ID` verbatim, sets `X-Forwarded-{Proto,Host,For}` only as a
    configured `trusted_proxy`, enforces `X-Content-Type-Options: nosniff` and
    `Content-Security-Policy: sandbox` on proxied blob responses (plus
    `Content-Disposition: attachment` on non-inline blobs, matching
    `clients/web/src/api_blobs.rs:38,48-53`), and streams `text/event-stream` unbuffered
    (`X-Accel-Buffering: no`, no gzip buffering).
-   **Service Worker exclusion:** `DENY_RE` in `clients/web/core/sw.ts:14` currently
    excludes `/api`, `/auth`, `/widget_frame`, `/.well-known`, `/healthz`,
    `/readyz`, `/sw.js`, and `/manifest.json`; add `stores` so the Service
    Worker never caches proxied `/stores/<id>/*` responses (and note
    cross-origin direct Store requests are already skipped at
    `clients/web/core/sw.ts:42`). Closed-app Service Worker push/sync wakes `[planned]`
    target `imp state` explicitly via either the single-origin `/stores/<id>/*`
    proxy or the stored per-`connection_id` URL/auth, and `1..N` IndexedDB
    partitions share one browser-origin storage quota budget.

### 3.2 Per-Store Isolation & Partial-Failure States

At `HEAD`, `formatIdbName(principalHash, storeId, instanceId)`
(`clients/web/core/idb.ts:112-116`) builds
`imp-ui-v2:<instanceId>:<principalHash>:<storeId>`. If two remote Stores
claimed the same `instance_id`, a malicious Store B could collide with Store
A's IndexedDB. In multi-store mode `[planned]`, the client derives an
origin-bound `connection_id` — a client-generated UUIDv4 (matching
`pairing_id` in `clients/mobile/src/registry.ts` `InstanceRegistry`) or
`sha256(normalized_base_url || 0x00 || instance_id)` truncated to 32 hex — and
partitions every client resource by `(connection_id, principalHash, store_uid)`:

-   **Auth & transport:** separate `ImpClient`, `AuthStrategy`, single-flight
    `401` refresh, `StoreTransport`, `ReadCoalescer` (`authScope`), and
    `SseMuxHub` key per `connection_id`. A token for Store A is never attached
    to Store B or to any redirect changing origin.
-   **Storage, outbox & drafts:** separate `IdbStorage` database (records,
    `boot_snapshot`, `pages`, `cachedBlobs`, `stagedBlobs`, `outbox`
    `OutboxEntry` rows, and `drafts` from
    `packages/workbench/ui/offline_cache.ts`, capped by
    `DEFAULT_DRAFT_LIMIT = 64` in `packages/workbench/ui/omnibox_bar.ts:16`),
    separate `LeaderLock` name, and separate `localStorage`/`sessionStorage`
    key prefix.
-   **Scoped purge:** logging out of or revoking Store A calls
    `purgeInstance(connection_id)` (`clients/web/core/idb.ts:154`) and broadcasts
    `{ instanceId: connection_id }` on `imp-ui-v2:purge` — **never**
    `purgeAll()` and never `clearLocal: true` across sibling stores, and never
    unregistering `imp ui`'s shared Service Worker shell cache.
-   **Independent failure states:** each `connection_id` tracks its own
    `ConnectionState` (`live | reconnecting | offline | auth_required`, plus
    `incompatible` `[planned]` for protocol skew):
    -   *Store B offline:* Store B serves its IDB cache, queues `two-way` ops
        in Store B's outbox, and fails closed on `one-way` ops; Store A stays
        `live` and unaffected.
    -   *Store B expired (`401`) or revoked (`403 member_revoked`):* on `401`,
        Store B pauses SSE/outbox, clears optimistic overlays and in-memory
        tokens, and prompts re-auth (purging remote cache on explicit disconnect
        or principal change); on `403 member_revoked` (per
        [`multi-user.md`](./multi-user.md) §6.4), it immediately purges Store
        B's remote IDB cache while preserving unsent local drafts. Store A stays
        `live`.
    -   *Store B `store_changed` or `instance_id` mismatch:* fail closed on
        identity mismatch (never replay Store B's outbox into a different
        `store_uid`); quarantine queued ops for user inspection.
    -   *Store B skewed version:* badge Store B `"Update needed"`, disable
        unsupported capabilities (or freeze writes on `426`), keep Store A
        `live`.
-   **Federated views:** cross-store views (e.g. unified inbox) are pure
    client-side read-only merges tagging every row with `connection_id` (and
    `federated_store_badge` in `packages/views`), replacing server-side
    aggregation in `clients/web/src/multistore.rs`. Every write targets exactly one
    `connection_id`.

### 3.3 Declarative Views, Plugin Bundles & Strict-CSP `<imp-frame>`

One `imp ui` serves the dialect-agnostic shell so different Stores never push
competing or stale application shells. Dialect-specific views mount as plugins
(`packages/swarm/ui/`, `packages/tasks/ui/`, `packages/diff/ui/`,
`packages/flywheel/ui/`), while Store-specific UI pushes dynamically as **data**
inside each Store:

-   **Declarative paradigms (`packages/views/src/schema.rs:156`):** `imp.view@1`
    (`ViewSpec`, `clients/web/src/surface_verify.rs:633`), `imp.doc@1`, and
    `imp.markdown@1` live as CAS-versioned `view_class` / `view_revision` /
    `view_instance` nodes. `imp state` validates them on save via
    `validate_view_spec` and `ViewsPolicy`; the client (or a pure, Store-free
    `surface_verify` + `view_compiler` pass) lowers `imp.view@1` into
    `imp.doc@1` rendered by `clients/web/core/mount.ts` with zero Store-supplied JS.
-   **Sandboxed frames (`imp.frame@1`):** `<imp-frame>`
    (`clients/web/components/frame.ts`) keeps `clients/web/src/frame.rs`'s strict CSP
    (`default-src 'none'`, `script-src 'nonce-...' <allowed>`,
    `connect-src 'none'`, `worker-src 'none'`, `frame-src 'none'`,
    `object-src 'none'`, `sandbox allow-scripts`, `frame-ancestors <origin>`,
    `FrameProtocol::{Imp, McpApps}`), `MAX_FRAME_SOURCE_BYTES = 256 KiB`, and
    structural exclusion of `clients/web/core/host/`, `clients/web/core/sw.js`, and
    `.host`/`.sw`/`.worker` modules from the importmap. The parent shell binds
    each frame's private `MessageChannel` (`clients/web/core/transports/frame.ts`) to
    **one** `connection_id` and its declared `ViewCapabilityManifest`; a frame
    originating from Store A can never read, write, or invoke actions on Store
    B, and never receives any Bearer token.
-   **Stateless frame hosting:** at `HEAD`, `clients/web/src/frame.rs:34-37` holds
    short-lived caps in memory (`FRAME_CAP_TTL = 60 s`,
    `MAX_PENDING_CAPS = 256`, `FRAME_ASSET_CAP_TTL = 15 min`,
    `MAX_ASSET_CAPS = 512`). For single-replica `imp ui` this remains ephemeral
    and Store-free (the client fetches a verified `blob:<sha256>` from
    `imp state` and `POST`s it to same-origin `POST /api/frame`). Because
    `imp ui` is unauthenticated, `POST /api/frame` must **require**
    `Sec-Fetch-Site: same-origin` and a matching `Origin` header (tightening
    `handle_post_frame` at `clients/web/src/frame.rs:1042-1053`, which checks them only
    when present, and dropping `resolve_http_caller` at line 1054), keep
    `Sec-Fetch-Dest: iframe` + `Sec-Fetch-Site: same-origin` on
    `GET /api/frame/{cap}` (`frame.rs:1126-1135`), and enforce per-client and
    global rate limiting so remote callers cannot exhaust
    `MAX_PENDING_CAPS = 256` or `MAX_ASSET_CAPS = 512`. For multi-replica
    `imp ui`, preserve nonced **HTTP-header CSP** delivery strictly — **never**
    `srcdoc` or `blob:` (per [`blocks.md`](./blocks.md) lines `455-460` and
    `clients/web/src/frame.rs:1-4,721-725`: `<meta>` CSP cannot enforce `sandbox` or
    `frame-ancestors`, and `srcdoc` inherits the parent document's CSP) — using
    sticky routing on `/api/frame*`, a shared ephemeral single-use cap store, or
    an HMAC-signed stateless capability referencing an immutable
    content-addressed bundle served with the nonced HTTP-header CSP response
    `[planned]`.
-   **Plugin UI bundles (`imp.module@1`):** Ring 1 first-party modules come
    from `imp ui`'s embedded/configured asset pack (never auto-executed as
    top-level JS from an untrusted Store). Third-party/Store-published bundles
    are stored as content-addressed `blob:<sha256>` archives (referenced by a
    `plugin_bundle` `[planned]` manifest node with SHA-256 integrity) and run
    strictly inside `<imp-frame>` unless explicitly installed into `imp ui`'s
    operator-trusted `--bundle`/`--dir`.

### 3.4 Behavior When Zero `imp agent` Is Online

Because `imp state` and `imp ui` have zero runtime dependency on `imp agent`,
the app remains usable when every agent is offline, sleeping, or upgrading:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Capability | Zero `imp agent` Online Behavior |
|---|---|
| Feed, threads, brief, tasks, inbox, reactions, read markers, feedback, roster | 100% live read/write against `imp state`; `ActorLiveness` marks stale agents `offline` |
| Declarative views (`imp.view@1`/`doc@1`/`markdown@1`) & `<imp-frame>` | 100% live from Store nodes + content-addressed `blob:<sha256>` bundles; `rpc`-backed view actions show `"Agent offline"` |
| Traces / tape | Retained short-TTL rows in `/api/v1/traces/stream` remain readable; live tail shows idle/offline; expired/agent-local JSONL tapes show `"Unavailable while agent offline"` |
| Diffs | Ingested `ChangeSnapshot`, `FileDiff`, `ChangeTour`, comments, replies, and `diff_progress` remain 100% usable; on-demand extra context/blame/remote sync queues or disables with `"Requires online agent"` |
| Speech-to-text | On-device Web Speech and standalone `client_accessible` speech Capability Servers keep working; agent-fulfilled fallback is disabled |
| Host-bound plugins, setup, skills, restart, upgrade | Shared Store config & last-reported `PluginSetupReport` remain readable; `two-way` `agent_command`s queue with TTL (`status:queued`); `one-way` commands (install/uninstall/upgrade) fail closed unless explicitly queued via `<imp-confirm-gate>` |
| Secrets | Last-reported non-secret `SecretMetadata` / `PluginSecretStatus` (present/missing, fingerprint) stays readable; secret writes require local `imp secret` (or queue only as an agent-key-sealed envelope under `OD-4(b)`) — never plaintext in Store |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 4. Standalone `imp agent` Coordination (Without `imp host`)

### 4.1 One Generic Store Lease & Fencing Pattern

Rather than introducing a separate lock service or fifth wire primitive, all
cross-process, cross-machine mutual exclusion uses one typed Store lease record
`lease:<namespace>:<key>` `[planned]` written via `commit` CAS with
server-enforced TTL and monotonic fencing (also reachable via the optional
ergonomic `POST /api/v1/leases/{acquire,renew,release}` `[planned]` endpoints;
`NodeKind = "lease"`, registered in `GraphSchemaRegistry`, zero
`packages/store/`
domain logic; reconcile into one shared schema with
[`multi-user.md`](./multi-user.md) §4.4's `store_leases`/`task_leases` in
`S0`/`M4`, preserving the in-place-release and fencing invariants below, and
honor `multi-user.md`'s `execution:shared` / `execution:owner:human:<id>`
affinity on Shared Stores):

```json
{
  "holder_principal": "agent:worker-1",
  "holder_boot_id": "boot_01j...",
  "fencing_token": 17,
  "acquired_at_ms": 1798218000000,
  "expires_at_ms": 1798218060000,
  "ttl_ms": 60000
}
```

-   **Acquire / steal:** read `lease:<ns>:<key>` (version `v`, `0` if absent).
    When `v == 0`, commit `PutNode` with
    `Precondition::NodeVersion { id, expected: 0 }`, `owner = OMITTED_ACTOR`,
    and `fencing_token = 1`. When `v > 0`, commit `PatchNode` (or `PutNode`
    keeping `owner = OMITTED_ACTOR` via `stamp_ops_for_caller`,
    `packages/store/src/backend.rs:1728-1736` — never overwriting immutable
    `node.owner` with `caller`, which `ProtectedWrites` rejects with `403` at
    `packages/store/src/policy.rs:594-604`) with
    `Precondition::NodeVersion { id, expected: v }` and
    `fencing_token = prev + 1`. The registered `CommitValidator` and
    `CommitNormalizer` `[planned]` (§2.3) enforce `holder_principal == caller`
    and non-empty `holder_boot_id` (with `lease:store:*` restricted to internal
    `STORE_PRINCIPAL`, distinguishing replicas by `holder_boot_id`), verify the
    lease is not tagged `status:completed`, check against `imp state`'s
    **authoritative server clock** (`server_now_ms`, never trusting client wall
    clocks) that `v == 0`, `prev` matches `(holder_principal, holder_boot_id)`,
    or `server_now_ms >= prev.expires_at_ms`, clamp `ttl_ms` to
    `[5_000, 300_000]`, and server-stamp `acquired_at_ms = server_now_ms` and
    `expires_at_ms = server_now_ms + ttl_ms` (overwriting any client-supplied
    timestamps).
-   **Renew & in-place release (never `DeleteNode`):** the active holder
    (`caller == prev.holder_principal`, matching non-empty `holder_boot_id`,
    `server_now_ms < prev.expires_at_ms`) renews at `ttl_ms / 3` via `PatchNode`
    CAS on `v`, keeping `fencing_token` and `acquired_at_ms` unchanged while
    `CommitNormalizer` clamps `ttl_ms` and stamps
    `expires_at_ms = server_now_ms + ttl_ms`. On clean shutdown, the holder
    **expires the lease in place** via `PatchNode` CAS on `v` setting
    `expires_at_ms = 0` and `holder_boot_id = ""` (keeping
    `fencing_token == prev.fencing_token` and `node.owner`; `CommitNormalizer`
    preserves `expires_at_ms = 0` strictly when `holder_boot_id == ""`, and
    `CommitValidator` checks `caller == prev.holder_principal` plus matching
    `fencing_token`). `CommitValidator` forbids peer `DeleteNode` on `lease:*`:
    at `HEAD`, `StoreRead::Node` hides deleted rows
    (`packages/store/src/memory.rs:1714-1716`,
    `packages/store/src/sqlite.rs:2063-2071`,
    `packages/postgres_store/src/queries.rs:40-46`) and
    `Precondition::NodeVersion` treats tombstones as `0` (`memory.rs:507-508`,
    `sqlite.rs:2390`, `packages/postgres_store/src/backend.rs:1543-1546`), so
    deletion would reset `fencing_token` to `1` (deadlocking against
    `fencing_token >= last_fencing_token` or losing to a paused holder at `17`)
    and reopen one-shot leases; `ProtectedWrites` also forbids `DeleteNode` when
    `!is_privileged && cur.owner != caller` (`policy.rs:781-785`), returning
    `403` to a peer that stole another agent's expired lease. If renewal fails
    (`409` or Store unreachable past `expires_at_ms`), the holder stops
    accepting work and aborts/checkpoints before mutating state.
-   **One-shot completion (`lease:wake:*`, `lease:cron:*`):** because
    `op_dedupe` is keyed per-`caller`, `client_op_id` alone does not block a
    second agent. On completion, the active holder commits `PatchNode`
    (`expires_at_ms = 0`, `holder_boot_id = ""`, server-stamped optional
    `completed_at_ms = server_now_ms`) plus `AddTags` `status:completed` under
    CAS on `v`. `CommitValidator` makes `status:completed` terminal and
    non-reclaimable (rejecting re-acquire, steal, `RemoveTags`, and `PutNode`
    tag replacement dropping `status:completed`); a one-shot lease is stealable
    (`fencing_token = prev + 1`) only when
    `server_now_ms >= prev.expires_at_ms` **before** completion.
    Only privileged `store`/admin retention cleanup may prune completed
    one-shot leases once `event_seq < events_floor_seq` (wakes) or `slot_ms` is
    past the retention floor and behind `next_fire_at_ms` (cron, rejecting
    claims below that floor).
-   **Fencing:** downstream state transitions guarded by a lease include
    `Precondition::NodeVersion` on `lease:<ns>:<key>` (or require
    `fencing_token >= last_fencing_token` in the target state node) so a
    paused/partitioned former holder cannot overwrite a successor's commit.
-   **No local PID checks across hosts:** liveness is strictly lease expiry
    and heartbeat TTL — never `kill(pid, 0)` on another machine's PID.

### 4.2 Preventing Double-Wakes, Claims, Cron & Merge Loops

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Coordination Seam | `HEAD` Mechanism & Multi-Host Gap | Decoupled Lease / CAS Contract `[planned]` |
|---|---|---|
| Store `after` & `cron.tick` (`WakeRouter`, `AttentionCap`, `ActorLiveness`) | Startup replay & `cron.tick` run in every `build_authoritative_store_inner` (`rpc_server.rs:135-136,208-209`), and `commit_async` drains local `after_tx` + `before_emits` and awaits `root.wait_drained()` (`hooks.rs:787-812`); `>= 2` replicas double-drain/race or drop `before_emits` (`hooks.rs:909-913`) | Non-leaders skip local `after_tx` & `wait_drained()` (eventual `.after`); `lease:store:after_loop` leader (TTL `15 s`, renew `5 s`) continuously tails `events > after_cursor` on `LISTEN/NOTIFY` + poll with `advance_after_cursor_fenced` + `WakeCursorState.recent_keys` dedupe (`wake_router.rs:161`); `.before` `out.emit` rejected (or persisted as `CommitOp::EmitEvent`, §2.3) |
| Single-principal standing wake (e.g. `agent:lead`) | `WatcherCursor` (`packages/swarm/src/edges.rs:96-106`) is `versioned: false`; `watcher_cursor_set` passes `expected_version: None`, so two `agent:lead` processes both run the same wake | Acquire `lease:actor:<principal>` on startup (fail fast or warm-standby on conflict); migrate `watcher_cursors` to `versioned: true` with `Precondition::TableVersion` CAS + monotonic `last_seq` |
| Shared `role:<r>` wake fan-in | `WakeRouter` emits `wake.dispatch` -> `AttentionCap` (`window_ms = 30_000`) -> `wake.deliver`; `ActorBridge` relay (`actor_bridge/relay.rs`) assumes one local supervisor | Each `imp agent` in `role:<r>` has a distinct `principal` (e.g. `agent:rev-1`, `agent:rev-2`); claim `lease:wake:<event_seq>` (`expected: 0`, stealable via `PatchNode` only on expiry before completion, never deleted) and mark terminal `status:completed` on finish (pruned only past `events_floor_seq`) |
| Task & review claims | `claim_if_unassigned` (`packages/tasks/src/engine.rs:750`), `SELF_CLAIM_GRACE_MS = 60_000`, `STALLED_OWNER_STEAL_MS = 600_000`; `TaskDispatcher` (`task_dispatch.rs:3813`) assumes one supervisor | Worker/reviewer `imp agent` watches SSE and commits one atomic CAS batch: `Precondition::NodeVersion` on task + `assigned_to`/`working_on` edge + `lease:task:<id>` (or `lease:review:<id>:<seat>` for `required_approvals > 1`); losers get `409` and skip. Shared-tree mode also takes opt-in `PathLocks` (`LockLease`, `claims` edge) |
| Scheduled cron jobs | `CronRuntime` (`packages/cron/src/lib.rs:120`) and `CronTriggerNode` (`packages/cron/src/contract.rs:234`; `CRON_TRIGGER_ID_PREFIX = "cron_trigger:"` at `trigger.rs:35`) have zero cross-process firing lease | Only `imp agent --loops cron` evaluates shared `cron_trigger` nodes; it CAS-advances `next_fire_at_ms` `[planned]` and acquires `lease:cron:<trigger_id>:<slot_ms>` (`expected: 0`, `client_op_id = "cron:<id>:<slot_ms>"` for same-caller retry), marking terminal `status:completed` on finish (never deleted; stealable only on pre-completion expiry, pruned only past retention) |
| Merge & promote trains | `PromoteTrain` (`promote_train.rs:1593-1595`) uses in-process `submit_lock`/`promote_lock`/`ui_lane_lock` + local `.promoter_deploy.lock`; `MergeTrainCoordinator` (`merge_train.rs:817,848`) wipes `active_prep` on `!boot_recovered` and probes local `is_prep_pid_alive(active.pid)` | Only `imp agent --loops merge` / `promote` runs lanes, holding `lease:flywheel:submit`, `lease:flywheel:promote:<target>`, and `lease:flywheel:ui_lane:<target>`. Remove unconditional `!boot_recovered` wipe and `is_prep_pid_alive`; store `(holder_boot_id, fencing_token)` in `ActivePrepState` and fence `MergeTrainState`/`PromoteTrainState` saves (keep `.promoter_deploy.lock` only as local-dir guard) |
| Workspace cleanup & agent liveness | `WorkspaceCleaner` (`cleanup.rs`) is `scope = "store"`; `SupervisorLeaseConfig` (`checkpoint.rs:802`) is gated on `is_detached_pool_child_env()` (`packages/swarm/src/actor_bridge/store_wiring.rs:1493`) and probes `store_socket` + supervisor actor liveness + local PID (`store_wiring.rs:1546-1601,1609-1648`); `ActorLiveness` uses `DEFAULT_ACTOR_TTL_MS = 120_000` (manifest schema lists `300000`) | `imp agent --loops cleanup` cleans only workspaces tagged with its own `host_id` after `status:done`; standalone `imp agent` keeps `SupervisorLeaseConfig` disabled (never setting the detached-child gate; checkpoints on `SIGTERM`/`SIGINT` or optional `--store-loss-timeout-ms` `[planned]`); align `ActorLiveness` TTL default |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 4.3 Mapping `HEAD` Behaviors Onto `imp agent` Flags

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| `HEAD` Concept | `imp agent` Invocation `[planned]` | Behavior |
|---|---|---|
| One-shot CLI (`imp run -p`) | `imp agent -p "summarize diff"` (`--lifecycle oneshot`) | Runs one turn (optional `--store`), prints `RunOutcome`, exits |
| Standing coordinator (`RoleLifecycle::Standing`, `WakeMode::MentionsOnly`) | `imp agent --store https://s.example --role lead --principal agent:lead --lifecycle standing --wake-mode mentions_only` | Holds `lease:actor:agent:lead`, heartbeats `ActorBody.heartbeat_ms`, wakes on `wake.deliver` |
| Standing worker loop (`PoolBinding::TaskClaim`) | `imp agent --store https://s.example --role worker --principal agent:w1 --lifecycle standing --binding task_claim --cwd /work/w1` | Sleeps on SSE at zero tokens; CAS-claims one ready `status:todo` task at a time; fresh/resumed tape per task |
| Single-task scoped worker (`RoleLifecycle::Scoped`) | `imp agent --store https://s.example --role worker --lifecycle scoped --binding task_claim --idle-timeout-ms 0` | Claims one task (or `--task <id>`), runs to `in_review`/terminal, exits (for batch/Job schedulers) |
| Peer-runtime reviewer (`PoolBinding::TaskReview`) | `imp agent --store https://s.example --runtime claude --role reviewer --principal agent:rev-1 --lifecycle standing --binding task_review --isolation sandbox` | Claims `status:in_review` seats; `ReviewGate` still enforces self-approval veto & quorum |
| Multi-store Chief of Staff (`WakeMode::Hybrid`) | `imp agent --state-url https://a.example --secondary-state team=https://b.example --role cos --keep-alive` | Attaches 2 `imp state` instances via `StoreRouter`; claims shared `cron_trigger` slots; never merges credentials |
| Bridge agent with private descendant sub-swarm (§1.4) | `imp agent --store inner=http://127.0.0.1:7711 --store outer=https://a.example --role lead --principal agent:bridge-1 --lifecycle standing` | Primary `inner` (`personal`) coordinates private descendants (`mirror_children = false`); secondary `outer` (`shared`) sees one opaque actor; bridges only via normal replies or audited `store_promote` |
| Flywheel landing runner | `imp agent --store https://s.example --role flywheel --principal agent:fw-1 --lifecycle standing --loops merge,promote,cleanup` | Holds `lease:flywheel:*`; runs `MergeTrainCoordinator`, `PromoteTrain`, and local-host `WorkspaceCleaner` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 4.4 Explicitly Deferred (Strictly Additive Later) Layer

Skipping `imp host` intentionally defers three capabilities that are **not**
needed to run `1..N` agents across `1..M` machines:

1.  **Elastic spawn-to-zero ephemeral processes:** instead of a daemon keeping
    zero idle workers and spawning fresh OS processes on demand (today's
    `TaskDispatcher` + `RolePoolConfig` in `packages/swarm/src/role_pool.rs`),
    operators run `K` standing `imp agent --binding task_claim` loops (which
    idle on SSE at zero LLM tokens) or trigger `imp agent --lifecycle scoped`
    from an external scheduler (e.g. Kubernetes Jobs / KEDA / `systemd`
    template units).
2.  **Automated per-task worktree provisioning & prewarming:** fleet-level
    allocation, pooling, and cross-task recycling over `WorkspaceBackend`
    (`GitWorktree`, `TempDir` in `packages/workspace/`) and
    `packages/flywheel/src/prewarm.rs` (plus `HostPlacement` in
    `packages/swarm/src/host_placement.rs`). A single `imp agent` may still use
    its own `--cwd` or invoke `packages/workspace` locally under
    `--isolation worktree` for the one task it currently holds.
3.  **In-process multi-agent packing:** packing dozens of distinct agents into
    one Tokio runtime over `inproc://` (`Spawn` in `packages/swarm/src/spawn/`)
    and multi-seat `RoleForkCoordinator` (`packages/swarm/src/role_fork.rs`)
    warm-fork bursting across idle roles.

When any of these is wanted later, it layers strictly on top — either as an
external launcher invoking `imp agent` or as an additive `--concurrency` / pool
flag — with **zero** changes to `imp state`, `imp ui`, or the wire protocol.
Existing `TaskDispatcher` / `RolePoolConfig` code stays untouched inside
`packages/swarm/` during `S0`–`S4` so current single-host deployments do not
regress mid-cutover.

--------------------------------------------------------------------------------

## 5. `clients/web/src/` Coupling-Seam Audit & Replacement Map

### 5.1 Historical Pre-Cutover Baseline Inventory (2026-12-25)

In the 2026-12-25 pre-cutover snapshot (since deleted; `clients/web/src/` is now the
stateless static host with `ui_plugin_dep_count = 0`), `clients/web/src/` contained
**86 production `.rs` files (127,890 LOC)** and
**11 `*_test.rs` files (13,289 LOC)** (141,179 LOC total), registering **211
`.route(...)` calls across 210 unique paths** (including `BRIEF_ACTIONS_PATH =
"/api/brief/actions"` at `clients/web/src/brief_rpc.rs:61,79-80`;
`/.well-known/impromptu` is registered twice when `base_path` is non-empty,
`clients/web/src/server.rs:1041,1151`), plus `cap_asset_middleware`
(`/plugin-assets/<plugin>/<sha16>/<cap>/{*rest}`,
`/user-assets/<sha16>/<cap>/{*rest}`) and the `handle_static_asset` fallback
(`/`, `/index.html`, `/shell.html`, `/sw.js`, `/manifest.webmanifest`,
`/manifest.json`, `/favicon.svg`, and static icons).

In `tools/verify/arch_ratchet.toml`, `ui_domain_api_loc = 25150` (target `1500`
in
`packages/services/src/contracts/arch.rs:283`) and `ui_plugin_dep_count = 11`
(target `3`, line 277). Note that `check_g10_budgets`
(`packages/services/src/contracts/arch_gates.rs:2222-2226`) counts only
top-level
`clients/web/src/api_*.rs` (`!fname.contains('/')`), giving **24,672 LOC** at `HEAD` and
missing the 2 nested `api_*/*.rs` files (2,401 LOC), `api.rs` (2,422 LOC), and
the RPC/cache layers below.

`clients/web/Cargo.toml`'s 11 plugin dependencies (excluding `impromptu_core` and
optional `impromptu_ui_assets`) are: `impromptu_feedback`, `impromptu_models`,
`impromptu_services`, `impromptu_skills`, `impromptu_speech2text`,
`impromptu_store`, `impromptu_swarm` (`features = ["store"]`),
`impromptu_tape`, `impromptu_tasks`, `impromptu_telemetry`, and
`impromptu_turn`.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Bucket (disjoint, all 86 prod files) | Files | LOC | Post-Cutover Disposition |
|---|---|---|---|
| Top-level `api_*.rs` (`ui_domain_api_loc`) | 26 | 24,672 | Delete from `clients/web/src/` (split across `imp state`, client, `agent_command`, relay) |
| Nested `api_*/*.rs` (`api_flywheel_health_hot/policy.rs`, `api_flywheel_hot/verdict.rs`) | 2 | 2,401 | Delete from `clients/web/src/`; compute client-side over Store queries/rollups or agent-materialized nodes |
| Core router & handlers (`api.rs`) | 1 | 2,422 | Delete; generic read/commit moves to `packages/store_http/` `[planned]` |
| RPC & view relays (`agents_rpc`, `brief_rpc{,/collectors,/sources}`, `diff_rpc`, `flywheel_rpc`, `plugin_setup_rpc`, `trace_rpc`, `views_{rpc,overlays,render,pages,graduate}`, `rpc`) | 14 | 18,025 | Delete relays; pure logic moves to owning client/agent plugins or `imp state` 6-primitive writes |
| Caches, projections & rev table (`boot_seed`, `chrome_summary`, `feed_cache`, `flywheel_{index,snapshot}`, `rev_{classify,http,route_hooks,table}`, `tasks_{cache,pipeline}`, `services`) | 12 | 22,554 | Move generic `table_revs` & ETag/SSE invalidation to `store_http`; compute domain views client-side; delete `UiReadCache` & `AgentServices` from `clients/web/` |
| Auth & remote access (`auth`, `device_auth`, `tailscale`) | 3 | 6,796 | Move to `packages/store_http/` `[planned]` (keep `/pair` static UI view in `imp ui`; `tailscale` CLI probe opt-in, §2.3) |
| Host/runtime, blobs & SSE (`attachments`, `blobs`, `config`, `multistore`, `plugin_graph`, `plugins`, `settings`, `sse`, `ui_construct`, `upgrade`) | 10 | 15,904 | Move `sse`/`blobs` to `imp state`; shrink `settings` to stateless `[ui]`; delete rest from `clients/web/` |
| Shell, frame, assets & compiler (`asset_pack`, `bin/impromptu_ui`, `esm_bundle{,/parse}`, `frame`, `hot_reload`, `lib`, `logo`, `mvp_{blocks,pages,shortcuts}`, `server`, `shortcuts`, `standalone_assets`, `surface_verify{,/grammar}`, `view_compiler{,/containers}`) | 18 | 35,116 | Retain & slim in stateless `imp ui` (strip all Store/`PluginHost` deps, incl. `SHELL_STORE_CACHE` & server-side promoted-view discovery in `asset_pack.rs`; add `/stores/<id>/*` proxy) |
| **Total production `clients/web/src/`** | **86** | **127,890** | **`ui_domain_api_loc -> 0`, `ui_plugin_dep_count -> 0`** |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 5.2 Seam 1 — Domain Reads & Writes -> Store Commits & Queries/Rollups

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Domain | `clients/web/src/` Files (LOC) | Current Routes | Decoupled Replacement |
|---|---|---|---|
| Core Store, ops & SSE | `api.rs` (2,422, part), `api_ops.rs` (2,276, part), `sse.rs` (2,489), `rev_table.rs` (2,361), `rev_classify.rs` (2,482), `rev_http.rs` (884), `rev_route_hooks.rs` (880) | `/api/read`, `/api/commit`, `/api/ops/{client_op_id}`, `/api/events`, `/api/event`, `/api/edge`, `/api/node`, `/api/nodes/{id}`, `/api/nodes/{id}/body` | `imp state` `/api/v1/{read,commit,ops/*,events}` + `DomainRevTable` & `domain_rev` SSE; 5 inline commit checks move to `CommitNormalizer`/`CommitValidator` (§2.3) |
| Boot, state & multi-store | `api_boot.rs` (29), `boot_seed.rs` (749), `chrome_summary.rs` (1,187), `multistore.rs` (1,091), `services.rs` (4,607) | `/api/boot`, `/api/state`, `/api/stores`, `/api/store` | Client-side boot/chrome views over `/api/v1/{read,query,table_revs}` (`If-None-Match` / `304`) + local IDB cache; `/api/state` deleted (bounded `Snapshot`); `/api/stores` & `/api/store` become client-side `1..N` registry (§3.2) |
| Feed, channels, replies & steer | `api_feed.rs` (1,603), `feed_cache.rs` (1,214), `api.rs` (part) | `/api/feed`, `/api/channels`, `/api/channels/{id}`, `/api/reply`, `/api/nodes/{id}/reply`, `/api/steer` | `POST /api/v1/query` (`TaggedPageQuery`, `IncomingTreeQuery`, `16 KiB` body cap) + `POST /api/v1/table_revs` + `POST /api/v1/commit` (`message` node, `replies_to` edge, `channel` node, steer event) |
| Threads & forking | `api_threads.rs` (453) | `/api/threads/branches`, `/api/threads/{id}/fork`, `/api/threads/{id}/lineage` | `POST /api/v1/query` + `StoreRead::Edges` (`forked_from`) + CAS `POST /api/v1/commit` (`Precondition::NodeVersion`) |
| Reactions | `api_reactions.rs` (317) | `/api/nodes/{id}/reactions`, `/api/reactions/catalog` | `StoreRead::TableQuery` & CAS commit on `message_reactions` / `reaction_catalog` (`packages/swarm/src/reactions.rs`), normalized/validated by Store policy |
| Read markers | `api.rs` (part), `feed_cache.rs` (part) | *(no dedicated route; via `/api/commit` & `/api/feed`)* | `TableQuery` & `silent = true` monotonic CAS commit on `ui_read_markers` (`UiReadMarker`), viewer-scoped `domain_rev` (§2.5) |
| Waiting & tags | `api_tags.rs` (351), `api.rs` (part) | `/api/waiting`, `/api/nodes/{id}/waiting`, `/api/tags`, `/api/tags/apply`, `/api/tags/merge`, `/api/tags/similar` | `TaggedPageQuery` (`waiting:`), `StoreRead::TagCounts`, `AddTags`/`RemoveTags` commits; similarity computed client-side |
| Tasks & pipeline | `api_tasks.rs` (1,767), `api_tasks_view.rs` (1,110), `tasks_cache.rs` (807), `tasks_pipeline.rs` (1,528) | `/api/tasks`, `/api/tasks/summary`, `/api/tasks/organize`, `/api/tasks/proposals/{id}/resolve`, `/api/tasks/{id}`, `/api/tasks/{id}/{link,decide,nudge}`, `/api/tasks/pipeline`, `/api/tasks/pipeline/control` | Client-side task/pipeline views over `TaggedPageQuery` + `table_revs` + CAS commits guarded by declarative schema/ACL/transition rules; `pipeline/control` -> `agent_command` or control-node commit |
| Inbox | `api_inbox.rs` (2,154) | `/api/inbox`, `/api/inbox/{id}/respond` | `TaggedPageQuery` on `InboxNode` + CAS `POST /api/v1/commit` guarded by data-driven schema & RBAC/ACL validation |
| Views & overlays | `views_rpc.rs` (2,486), `views_overlays.rs` (327), `views_pages.rs` (2,031), `views_render.rs` (688), `views_graduate.rs` (770) | `/api/views/classes`, `/api/views/classes/{id}`, `/api/views/classes/{id}/{approve-staged,fork,revert,delete-plan,delete,restore}`, `/api/views/instances`, `/api/views/instances/{id}`, `/api/views/instances/{id}/{select,move,delete}`, `/api/views/{render,action}`, `/api/views/{annotations,saved-filters,rollups,triggers}`, `/api/views/{annotations,saved-filters,rollups,triggers}/{id}/delete`, `/api/views/triggers/presence` | CAS commits & queries on `view_*` nodes; `rollups` -> client-side / materialized `view_rollup` node queries; `render` -> client/stateless `view_compiler`; `action` -> Store commit or `agent_command`; `views_lifecycle` `disk_mirror.rs` (`.view.json`/`.trash/`) moves to optional agent/CLI sync in `S3` |
| Feedback | `api_feedback.rs` (1,391) | `/api/feedback`, `/api/feedback/{id}/status` | `POST /api/v1/blobs` (screenshots) + `POST /api/v1/commit` (`feedback` node) + `TaggedPageQuery`; promotion runs in `imp agent` / flywheel |
| Artifacts & briefs | `api_artifacts.rs` (849), `brief_rpc.rs` (1,450), `brief_rpc/sources.rs` (2,192), `brief_rpc/collectors.rs` (1,665) | `/api/artifacts`, `/api/artifacts/{id}`, `/api/brief`, `/api/brief/actions` | Versioned artifact nodes + `blob_ref` commits/queries. Zero-token Brief ([`brief.md`](./brief.md)) computed client-side over `/api/v1/{query,read,table_revs}` (`brief_note` / `BriefNoteGraphNode`, `packages/swarm/src/schema.rs:175`); overlay actions -> CAS + `client_op_id` `POST /api/v1/commit` on `state:<caller>:swarm.brief.<hash>` guarded by `ProtectedWrites` + declarative ACL/schema rules; CoS pulse briefs (`agents/cos/AGENT.md`, `specs/cos.md`) stay messages/`INBOX_KIND_DIGEST`/artifacts, `imp.markdown@1` views stay in `packages/views`, and `RepoBrief` (`packages/flywheel/src/media/distill.rs`) stays agent-local |
| Friction, onboarding & presence | `api_friction.rs` (689), `api_onboarding.rs` (204), `api_presence.rs` (379) | `/api/friction`, `/api/friction/{dismiss,crystallize}`, `/api/onboarding`, `/api/presence` | `idea` & `onboarding_state` nodes (per-principal) via Store commits/queries; `tape/diagnose_friction` emitted by `imp agent` into `idea` nodes; `presence` -> short-TTL `presence` table/node (90 s TTL) replacing in-proc `PresenceRegistry` |
| Quota, usage & model catalog | `api_observatory.rs` (1,999), `api_observatory_usage.rs` (708), `api_agents.rs` (1,321, part) | `/api/models/catalog`, `/api/quota/summary`, `/api/usage/{summary,series,events}` | `TableQuery` on `models`/`quota_profiles`/`quota_snapshots`/`usage_events` + `table_revs` (`If-None-Match` / `304`) with client-side aggregation (agents publish `CatalogDelta` & `UsageBridge` rows) |
| Roster (reads) & flywheel (reads/triage) | `api_agents.rs` (part), `api_flywheel_hot.rs` (1,315), `api_flywheel_hot/verdict.rs` (746), `api_flywheel_health_hot.rs` (1,111), `api_flywheel_health_hot/policy.rs` (1,655), `flywheel_index.rs` (4,023), `flywheel_snapshot.rs` (1,832), `flywheel_rpc.rs` (1,456, part) | `GET /api/agents`, `GET /api/agents/{id}`, `GET /api/roles/pools`, `/api/flywheel/dashboard`, `/api/flywheel/triage`, `/api/flywheel/triage/{binding_id}`, `/api/flywheel/health`, `/api/flywheel/health/findings` | Client-side views over `Actor` node queries + materialized flywheel snapshot/health nodes (`query`/`read`/`table_revs`); triage & findings -> CAS commits on `flywheel_binding` / finding nodes |
| Blobs & recent attachments | `api_blobs.rs` (128), `blobs.rs` (628), `api_attachments.rs` (308, part) | `/api/blobs`, `/api/blobs/{id}`, `/api/attachments/recent` | `imp state` `/api/v1/blobs{,/{id}}` + owner-scoped `TaggedPageQuery` on `blob_ref` (§2.4) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 5.3 Seam 2 — Host/Runtime Control -> Presence & `agent_command`

Each running `imp agent` publishes its live status on its `Actor` node
(`agent:<id>`, `packages/swarm/src/actors.rs:399-433`): `heartbeat_ms`,
`runtime`, `version`, `host_id`, `capabilities`, `loops`, non-secret
`PluginSetupReport` / `SecretMetadata` / `PluginSecretStatus` summaries, loaded
skill names, and (only if `OD-4(b)` is enabled) a public encryption key. Shared
board config lives in `ProtectedWrites`- and `Rbac`-guarded Store nodes/tables;
machine-local actions become typed `agent_command` `[planned]` nodes
(`id = "cmd:<uuid>"`), using a single `assigned_to` edge
(`cmd:<uuid> --assigned_to--> agent:<id>` or `role:<r>`) as the sole assignee
and a single `status:<s>` tag as the sole lifecycle state (per Axiom 1 — no
duplicate `target` or `status` body fields):

-   **Tags & body fields:** lifecycle tag `status:queued | status:claimed |
    status:running | status:succeeded | status:failed | status:expired |
    status:cancelled` (mutable by the claiming agent via `mutable_tag_prefixes`,
    `packages/store/src/policy.rs:112`); body fields `op`, `door`
    (`read | two_way | one_way`), `params` (redacted, zero plaintext secrets),
    `client_op_id`, `expires_at_ms`, `claimed_by`, `fencing_token`, `result`.
-   **Execution:** only authorized human/admin principals (checked by `Rbac`
    + `DeviceScope` + `OneWayGate` for `one_way`) may create control commands.
    The target `imp agent` watches SSE, CAS-claims `status:queued` ->
    `status:claimed` (rejecting if `server_now_ms >= expires_at_ms`), executes
    locally (e.g. `settings_patch`, `HostRecipeExecutor`, `AutoUpdateRunner`),
    and commits the terminal receipt. `one_way` commands use 2-phase leased
    `op_dedupe` (keyed to the executing `imp agent`'s `boot_id` and renewed via
    `POST /api/v1/ops/renew`, §2.3) so a crashed agent transitions to `unknown`
    once `lease_expires_at_ms` passes — on both SQLite and PostgreSQL — rather
    than double-executing.
-   **Secret confinement:** secrets **never** enter `imp state` in plaintext —
    not in `nodes`, `events`, `blobs`, `op_dedupe`, or `agent_command.params`.
    By default (`OD-4(a)`), secrets stay strictly on the agent machine in
    `SecretStore` (`packages/services/src/secrets.rs`: OS keychain
    `dev.impromptu.secrets` -> `0600` ChaCha20-Poly1305 `secrets.vault` ->
    read-only ambient env), managed via `imp secret` (TTY or `--stdin` only) or
    the host's secret manager. The Store records only `SecretMetadata`
    (`secrets.rs:139-155`: key name, scope, backend tier, irreversible
    HMAC-SHA256 fingerprint) and `PluginSecretStatus` (`secrets.rs:159-163`,
    which carries `present: bool`). If remote UI secret entry is later added
    (`OD-4(b)`), the client encrypts directly to the target agent's verified
    public key (X25519/HPKE sealed envelope, deleted immediately after claim,
    omitted from `node.put` inline event payloads) so `imp state` sees only
    ciphertext.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Control Area | `clients/web/src/` Files (LOC) | Current Routes | Decoupled Replacement |
|---|---|---|---|
| Config & settings | `api_config.rs` (327), `config.rs` (908), `api_settings.rs` (2,035), `settings.rs` (1,642) | `/api/config`, `/api/config/schema`, `/api/settings`, `/api/settings/raw` | Split: shared board settings -> Store `config` table/nodes; UI prefs -> client-local; per-agent `config.toml` schema/read/sparse-patch -> agent presence + `agent_command` (`settings.patch`); `settings.rs` shrinks to stateless `[ui]` |
| Plugins & graph | `api_ops.rs` (part), `plugins.rs` (3,653), `plugin_graph.rs` (2,112) | `/api/plugins`, `/api/plugins/{name}`, `/api/plugins/{name}/{toggle,restart}`, `/api/plugins/groups/{group}/{toggle,config}`, `/api/plugin_graph`, `/api/plugin_graph/check` | Store-scope policy toggles -> `ProtectedWrites` + `Rbac` (`Owner`/`Admin` in `MultiUser`) `plugins` table; agent-local plugin install/toggle/restart/graph -> agent-published snapshot node + `agent_command` (`plugin.*`) |
| Plugin setup & secrets | `plugin_setup_rpc.rs` (701) | `/api/plugins/setup`, `/api/plugins/{name}/setup/{install,uninstall,verify}`, `/api/plugins/{name}/secrets` | `PluginSetupReport`, `SecretMetadata` & `PluginSecretStatus` on agent presence; `install`/`uninstall`/`verify` -> `one_way`/`read` `agent_command`; secrets -> local `imp secret` (or sealed envelope, `OD-4`), never plaintext in Store |
| Skills | `api_skills.rs` (649) | `/api/skills/paths`, `/api/skills/paths/toggle`, `/api/skill_content`, `/api/skills/reload`, `/api/agents/{id}/skills` | `skills`/`role_skills`/`agent_skills` Store tables for bindings; local skill paths/reload/content -> `agent_command` (`skills.*`) or shared `blob_ref` skill bundles |
| Agent lifecycle & pools | `api_agents.rs` (part), `api.rs` (part) | `POST /api/agents`, `PATCH`/`DELETE /api/agents/{id}`, `/api/agents/bulk`, `/api/agents/{id}/{action}`, `/api/workers`, `/api/roles/pools/{role}`, `/api/roles/pools/{role}/{model,{action}}` | `Actor` metadata -> Store commit; `stop`/`pause`/`reload`/`model` -> `agent_command` (retiring `pick_live_supervisor_principal` & `supervisor:*` events); spawning new OS processes -> OS/container scheduler (or deferred pool layer, §4.4) |
| Peer-agent sessions | `agents_rpc.rs` (1,451, part) | `/api/agents/{runtimes,profiles,sessions,interactions,quota}`, `/api/agents/sessions/{id}`, `/api/agents/sessions/{id}/{checkpoints,turn,steer,cancel,revert,close}`, `/api/agents/sessions/{id}/quota-wake/cancel`, `/api/agents/interactions/{id}/reply` | `AgentSessionRecord`, checkpoints, runtimes, profiles & quota -> Store nodes/tables; interactions -> `InboxNode` commits; `turn`/`steer`/`cancel`/`revert`/`close`/`quota-wake/cancel` -> `agent_command` to the owning `imp agent` |
| Models refresh, inspect & flywheel control | `api_inspect.rs` (700), `flywheel_rpc.rs` (part), `api.rs` (part) | `/api/models/refresh`, `/api/inspect`, `/api/inspect/dry-run`, `/api/inspect/scratch`, `/api/flywheel/control`, `/api/flywheel/health/run` | `scratch` -> `POST /api/v1/scratch`; `models/refresh`, `inspect`, `dry-run`, `flywheel/control`, `health/run` -> `agent_command` (Store-side `inspect` snapshot from `imp state` for `scope = "store"` hooks) |
| Upgrade, restart & dev rebuild | `upgrade.rs` (632), `api_ops.rs` (part) | `/api/update/check`, `/api/upgrade`, `/api/restart`, `/api/dev/rebuild`, `/api/dev/rebuild/{status,stream}` | Per-process `imp upgrade` / OS scheduler; `imp agent` accepts `one_way` `agent_command` (`upgrade.*`, `restart`); `dev/rebuild*` is off by default and requires explicit opt-in `--enable-dev-rebuild` `[planned]` (separate from `--hot-reload`, which defaults on at `imp/src/widgets.rs:57`), loopback-only, and CSRF-guarded (`Origin` + `Sec-Fetch-Site: same-origin`), or `agent_command` |
| Auth, pairing & Tailscale | `auth.rs` (2,240), `device_auth.rs` (2,483), `tailscale.rs` (2,073) | `/api/auth/{status,login,logout,pair/start,pair/exchange,pair/web,token,session,devices,remote-access}`, `/api/auth/devices/{device_id}`, `/pair` | All `/api/auth/*` move to `imp state` (§2.2; `remote-access` defaults to static config, gating `tailscale.rs`'s `<= 2 s` CLI probe behind opt-in `--enable-tailscale-probe`, §2.3); `/pair` becomes a static `imp ui` route accepting `#store=<url>&code=<secret>` (or `?store=<url>#code=<secret>`); `imp state` keeps `impromptu://pair?v=1&...` and an optional `/pair` `302` redirect to configured `--ui-url` (preserving `#code=`, `Referrer-Policy: no-referrer`, zero HTML served; `404` if unset) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 5.4 Seam 3 — Execution/Workspace Sidecars & Retained `imp ui` Surface

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Sidecar / Surface | `clients/web/src/` Files (LOC) | Current Routes | Decoupled Replacement |
|---|---|---|---|
| Live tape & trace streaming | `trace_rpc.rs` (264), `sse.rs` (part), `agents_rpc.rs` (part) | `/api/agents/{id}/trajectory`, `/api/agents/sessions/{id}/tape`, `/api/agents/sessions/{id}/events`, `/api/agents/events` | Short-TTL `tape` partition **outside** main Store `events` (`POST /api/v1/traces`, `GET /api/v1/traces/stream`, `OD-5`); full JSONL `Tape` & `TraceDb` stay agent-local |
| Diffs & review sync | `diff_rpc.rs` (2,487) | `/api/diff/{changes,snapshot,file,tour,review,sync,progress,reviews}`, `/api/diff/comments/{id}/{reply,addressed,resolve}` | `ChangeSnapshot`, `FileDiff`, `ChangeTour`, `diff_review`, `diff_comment`, `diff_progress` -> Store nodes + `blob_ref` (guarded by `DiffPolicy`); on-demand `diff_provider/{context,blame,file_diff,snapshot_capture}` & `review_provider/{sync,publish}` -> `agent_command` or connector Capability Server |
| Speech-to-text | `api.rs` (part; `handle_post_transcribe`) | `/api/transcribe`, `/api/transcribe/status` | (1) On-device Web Speech (`TranscriptionProvider::WebSpeech`); (2) standalone `client_accessible` speech Capability Server (`MAX_AUDIO_BYTES = 2 MiB`, `TranscribeBackend`); (3) optional audio `blob_ref` + `agent_command` fallback |
| Plugin widgets, themes, attachments & `ui_construct` | `api_ops.rs` (part), `rpc.rs` (57), `attachments.rs` (869), `api_attachments.rs` (part), `ui_construct.rs` (1,880), `api.rs` (part) | `/api/themes`, `/themes/oop/{plugin}/{file}`, `/widgets/plugins/{plugin}/{file}`, `/api/plugins/widgets/{plugin}/{kind}/{tables,store,action}`, `/api/attachments/sources`, `/api/attachments/sources/{plugin}/{id}/{items,attach,upload}`, `/api/ui/construct` | Themes/widgets -> content-addressed `blob:<sha256>` bundles inside `<imp-frame>` (§3.3); widget `tables`/`store` -> `/api/v1/{read,commit}`; widget `action` & attachment `sources/*` -> `agent_command` or Capability Server; `ui_construct` -> `ui_construction` Store node + SSE |
| WebMCP UI-drive relay | `api_ui_drive.rs` (499) | `/api/ui/clients`, `/api/ui/clients/{tab_id}`, `/api/ui/{state,tools,call,drive_reply}` | Ephemeral relay on `imp state` (`/api/v1/relay/*`, `ui_drive_req` SSE event, `x-imp-turn-token` / `TurnTokenSpec`, `MAX_UI_DRIVE_BODY_BYTES = 64 KiB`, `MAX_PROJECTED_TOOLS = 32`, `90 s` tab lease, short-TTL table + `pg_notify` for multi-replica); one-shot CLI client `imp ui {state,tools,call}` takes `--store <url>` |
| Retained stateless `imp ui` | `asset_pack.rs` (10,420), `bin/impromptu_ui.rs` (67), `esm_bundle.rs` (2,477), `esm_bundle/parse.rs` (2,244), `frame.rs` (2,274), `hot_reload.rs` (1,391), `lib.rs` (2,369), `logo.rs` (1,275), `mvp_blocks.rs` (976), `mvp_pages.rs` (499), `mvp_shortcuts.rs` (791), `server.rs` (3,896), `shortcuts.rs` (581), `standalone_assets.rs` (419), `surface_verify.rs` (2,259), `surface_verify/grammar.rs` (454), `view_compiler.rs` (2,491), `view_compiler/containers.rs` (233) | `/healthz`, `/readyz`, `/.well-known/impromptu`, `/api/hello`, `/api/version`, `/api/mvp/plugins`, `/api/frame`, `/api/frame/{cap}`, `/assets`, `/assets/{*rest}`, `/plugin-assets`, `/plugin-assets/{*rest}`, `/guardrails`, `/__gallery`, `/__gallery/{*rest}`, `/llms.txt`, `/custom-elements.json`, plus static fallback (`/`, `/index.html`, `/shell.html`, `/sw.js`, `/manifest.*`, icons) | Stays in `imp ui` (Store-free); `/api/mvp/plugins` reports only `imp ui`'s bundled/configured static manifests (Store-installed bundles read from Store); adds optional `/stores/<id>/*` proxy & `/api/ui/events` `[planned]` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Short-TTL tape/trace details:** at `HEAD`, `clients/web/src/trace_rpc.rs` stats local
`traces.db` / `traces.db-wal` and calls `tape/latest_seq` and `tape/since_seq`
(`packages/tape/src/plugin_rpc.rs:39-40`) over `PluginHost`. In the decoupled
design, `imp agent` keeps writing its full append-only JSONL `Tape` and local
`TraceDb` for replay/debugging, and batches redacted `TraceEntry` deltas
(throttled, e.g. `100-250 ms`) to `POST /api/v1/traces` `[planned]` (or only
when a viewer subscribes / always for active turns). `imp state` stores them in
a separate short-TTL `tape` schema (PostgreSQL, separate `pg_notify` channel) or
sibling `traces.db` (SQLite) with independent retention (default `24-72 h`,
bounded rows/bytes per scope) so high-frequency turn deltas **never** advance
main `events.seq`, trigger `events_floor_seq` resyncs, or bloat `store/export`.
Elastic pooling and automated per-task worktree provisioning remain explicitly
deferred (§4.4).

--------------------------------------------------------------------------------

## 6. Separate Capability Servers (`0..N`)

### 6.1 The Unbundling Boundary

Auxiliary data and compute services — RAG/embeddings, code search, speech
transcription, large object storage, and external connectors — stay **separate
binaries and services**. They are never bundled into `imp state` and never
linked into `imp` (keeping `imp` lean and avoiding another monolith;
`impromptu_speech2text`, linked at `imp/Cargo.toml:107` at `HEAD`, is unlinked
in `S5`). Even if a RAG server shares the same PostgreSQL cluster (e.g.
`pgvector` or full-text search), it lives in its own PostgreSQL schema with its
own DB role and process.

-   **`imp state` owns:** coordination state, canonical ACLs, typed service
    descriptors, and durable pointers/citations (`blob_ref`, `cites` edges).
-   **Capability Servers own:** bulk/derived indexes, embeddings, specialized
    models/GPUs, external API credentials, and heavy streaming I/O. They may
    subscribe to `imp state` `/api/v1/events` as a scoped `agent:<id>` peer
    (e.g. `agent:svc-<slug>`) to incrementally index permitted changes —
    `Caller::from_external` (`packages/store/src/backend.rs:381-401`) and
    `ProtectedWrites` (`packages/store/src/policy.rs:453-456`) reject `service:`
    principals.

### 6.2 Typed `service_descriptor` `[planned]` Node

Each attached Capability Server is registered as a Store node
`id = "service:<slug>"` (`NodeKind = "service_descriptor"`, writable only by
`Owner`/`Admin` via `ProtectedWrites` blocking `agent:*` plus `Rbac` blocking
non-owner `Member`/`Guest` humans in `MultiUser` mode, §2.3; contains **zero**
secrets):

```json
{
  "slug": "docs-rag",
  "capability": "rag.search@1",
  "protocol": "https-json",
  "endpoint_url": "https://rag.example.com/v1",
  "exposure": "client_accessible",
  "auth_mode": "store_token_exchange",
  "audience": "service:docs-rag",
  "required_scopes": ["rag:query"],
  "allowed_roles": ["owner", "admin", "member", "agent"],
  "visibility_channels": [],
  "health_url": "https://rag.example.com/healthz",
  "metadata": { "max_query_bytes": 8192 }
}
```

-   `exposure = "agent_only"`: lives on a private network or holds
    agent-scoped tools (e.g. internal code search, MCP gateway, review-system
    sync). Browsers never call `endpoint_url` directly; `ReadAuthorizer`
    strips `endpoint_url` for non-admin/non-agent callers, and UI features
    request results through an `agent_command` (or a Store-persisted query).
-   `exposure = "client_accessible"`: browsers and mobile apps may call
    `endpoint_url` directly when its origin is permitted by `imp ui`'s
    `connect-src` (and the server configures strict Bearer-only CORS), using
    `https://` (or loopback `http://` in local dev).

### 6.3 Auth, Citations & Reference Catalog

**Never forward raw Store Bearer tokens (`OD-6`):** to prevent a compromised
Capability Server from replaying a user's or agent's token against `imp state`,
a peer calls `POST /api/auth/exchange` `[planned]` with `{ service_id, scopes }`
to obtain a short-TTL (e.g. `60-300 s`), audience-bound
(`aud = "service:<slug>"`, `sub = principal`, `store_uid`, `roles`, `exp`)
signed token (or uses a shared external OIDC IdP). The Capability Server
verifies signature, `aud`, `store_uid`, and `exp`, and enforces ACLs on returned
documents. Results referenced in chat or tasks are committed back to `imp state`
as durable citations
(`{ service_id, uri, digest, snippet_hash, retrieved_at_ms }`, linked via
`cites` edges) so threads stay readable even if the Capability Server is offline
or rebuilt.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Capability Class | Example `capability` | Typical `exposure` | Store Holds | Capability Server Holds |
|---|---|---|---|---|
| RAG / semantic retrieval | `rag.search@1` | `client_accessible` or `agent_only` | Descriptor, query/citation pointers (`cites`) | Chunks, embeddings, `pgvector`/vector index, ranker |
| Code / full-text search | `search.code@1` | `agent_only` (or `client_accessible`) | Descriptor, `file:line` + revision citations | Trigram/inverted indexes, repo mirrors |
| Speech transcription | `speech.transcribe@1` | `client_accessible` | Descriptor, final transcript message (optional short-TTL audio `blob_ref`) | `TranscribeBackend` (`packages/speech2text/`), ASR model/API keys |
| Large object storage | `blobs.object@1` | `client_accessible` (via signed URL) | `blob:<sha256>` `blob_ref` metadata & ACL | Objects `> MAX_STORE_FILE_ACTION_BYTES` (16 MiB), lifecycle/CDN |
| External connectors | `connector.mcp@1`, `review.sync@1` | `agent_only` | Descriptor, synced `diff_review`/task/issue nodes, cursors | Upstream OAuth/API tokens, webhooks, polling, rate limits |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 7. Threat Model & Invariant Matrix

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| ID | Threat / Failure Mode | Structural Invariant | Verification Oracle |
|---|---|---|---|
| `INV-TOPO-01` | Untrusted browser/agent bypasses Store integrity rules via raw `POST /api/v1/commit` | All commits (HTTP & `core::rpc`) run `ProtectedWrites`, `GraphSchemaRegistry`, `Rbac`, and declarative data-driven schema/ACL/transition policy checks stored inside the Store itself identically on every backend (zero compiled-in domain crates in `imp state`) | Adversarial raw-commit parity tests across `Memory`, `Sqlite`, and `Postgres` (self-approve, `view_class` taint-clear, non-human `diff_comment` resolve, non-owner `owner_only`/`plugins` write return `403`/`400`; stale read-marker is monotonically clamped) |
| `INV-TOPO-02` | Principal spoofing, `delegated_tags` escalation, or forging reserved `"store"` caller | Every HTTP Bearer/cookie token binds to one canonical principal; mismatched `x-impromptu-principal`, non-empty peer `delegated_tags`, and any `"store"` claim return `403`; `SessionIdentity::Admin` never exposed to `imp ui`/browsers/agents; `--store` rejects non-loopback `http://` without `--allow-insecure-http` | Auth integration tests for static, device, and HMAC tokens, peer `delegated_tags` rejection, duplicate/mismatched header rejection, and cleartext-LAN `--store` rejection |
| `INV-TOPO-03` | Read, query, blob, or SSE leak across principals/channels | `SessionReadPolicy` + `ReadAuthorizer` (`TenancyMode`, `ChannelAcl`) filter every `read`, `query`, `table_revs`, `409` conflict body, `blob_ref`, and SSE frame before serialization; `node_deleted_payload` carries `owner` + visibility; `acl_changed` emits `resync`; `HeadSeq` requires auth over HTTP | Multi-principal SSE & read tests (member vs owner `owner_only`, denied channel, deleted private node, badge counts, blob fetch, `<= 2 s` revocation cutoff) |
| `INV-TOPO-04` | Cross-store token, IDB, outbox, draft, or SW collision (incl. spoofed `instance_id`) | Client keys all state by origin-bound `(connection_id, principalHash, store_uid)`; tokens scoped by `store_uid`/`scope` and never sent cross-origin or across redirects; `purgeInstance` touches only one `connection_id`; `sw.ts` `DENY_RE` excludes `/stores` | Two-store test where Store B echoes Store A's `instance_id`; verify zero IDB/draft/outbox overlap, zero token leak, and isolated logout purge |
| `INV-TOPO-05` | Malicious Store A pushes JS/frame to attack shell or Store B, or floods `/api/frame` | Store-supplied views are declarative (`imp.view@1`/`doc@1`/`markdown@1`) or run in `<imp-frame>` with nonced HTTP-header CSP only (never `srcdoc`/`blob:`; `connect-src 'none'`, `sandbox allow-scripts`, `clients/web/core/host/` excluded); `POST /api/frame` requires `Sec-Fetch-Site: same-origin`, matching `Origin`, and rate limiting; `MessageChannel` bound strictly to one `connection_id`; zero top-level `imp.module@1` execution from Store blobs | CSP & frame-isolation tests verifying HTTP-header CSP (no `srcdoc`/`blob:`), cross-site/missing-header `403`, rate-limit `429`, and Store A frame cannot fetch network, read tokens, or route messages to Store B |
| `INV-TOPO-06` | `/stores/<id>/*` proxy SSRF, traversal, cookie bleed, or active blob XSS | Static operator-configured `<id -> url>` map; reject `%2e`/`%2f`/`%5c`; no server-side redirect follow; strip untrusted inbound `X-Forwarded-*`/`Forwarded`; `Set-Cookie` strips `Domain=`, rejects/rewrites `__Host-`, and forces `Path=/stores/<id>/`; proxied blobs enforce `nosniff` + `CSP: sandbox`; zero cached/stored credentials; unbuffered SSE | Proxy fuzz/unit tests for unknown `<id>`, encoded traversal, `302` to loopback/metadata IP, spoofed `X-Forwarded-*`, `Domain=`/`__Host-` cookie isolation, and proxied blob headers |
| `INV-TOPO-07` | Plaintext secret leakage into Store, events, or `argv` | `imp state` never stores plaintext provider/plugin secrets; `SecretStore` stays agent-local (or optional sealed ciphertext envelope deleted on claim); `validate_argv_url_no_password` rejects DSN passwords in `argv`; `AuthBackend` stores only SHA-256 digests outside `StoreRead`/`store/export` | `store/export` & `events` scan after setup/pairing; CLI test rejecting `postgres://u:p@h/db` in `--database-url`/`--direct-url` |
| `INV-TOPO-08` | Capability Server replays peer token against `imp state` or another service | Raw Store tokens never leave the Store origin; `POST /api/auth/exchange` mints short-TTL `aud`- and `store_uid`-bound tokens; `agent_only` URLs hidden from unauthorized browsers | Replay test presenting exchanged token to `imp state` and to `service:other` -> both `401`/`403` |
| `INV-TOPO-09` | `op_dedupe` false `unknown` or duplicate/dropped `store.commit.after` | 2-phase `op_dedupe` on all backends uses executing-peer `boot_id` + server-clock `lease_expires_at_ms` renewed via `/api/v1/ops/renew` (never bare `boot_id` inequality); on distributed backends non-leaders skip local `after_tx`/`wait_drained()`, `lease:store:after_loop` leader continuously tails `events > after_cursor` on `LISTEN/NOTIFY` + poll with `advance_after_cursor_fenced`, and `.before` `out.emit` is rejected (or persisted as `CommitOp::EmitEvent`) | Two-replica PG + single-replica SQLite tests: cross-boot probe of live `pending` op stays `202`, `renew` extends TTL, expiry yields `409 E_OP_UNKNOWN`; non-leader B commit is drained once by leader A (exact single `wake.deliver`); `.before` `out.emit` is rejected/persisted |
| `INV-TOPO-10` | Double-wake, double-claim, duplicate cron, or split-brain merge/promote | `lease:*` nodes use `Precondition::NodeVersion`, `holder_principal == caller`, `PatchNode`/`OMITTED_ACTOR` steals, `CommitNormalizer`-stamped `acquired_at_ms`/`expires_at_ms`, monotonic `fencing_token`, in-place expire-on-release (never peer `DeleteNode`), and terminal `status:completed` on one-shot `lease:{wake,cron}:*`; `watcher_cursors` is `versioned: true`; zero cross-host `is_prep_pid_alive` or unconditional `!boot_recovered` wipe | Concurrent `N`-agent race tests (2 `agent:lead`, 10 workers on 1 task, 3 cron runners on 1 slot, 2 `MergeTrainCoordinator`s with different PIDs/boots, non-creator steal + in-place release keeping `fencing_token` monotonic, `DeleteNode` & completed one-shot re-claim -> `403`, stale-holder fenced write -> `409`) |
| `INV-TOPO-11` | `pg_notify` `> 8 KB`, `PgBouncer` drop, `LISTEN` outage, or event compaction | `NotifyPayload` is `{ scope, seq }` only; `direct_url` for `LISTEN` + `statement_cache_capacity = 0` on tx poolers; poll fallback (`250 ms`) in poll-only mode **and** during `LISTEN` reconnect backoff; atomic `Snapshot` check against `events_floor_seq` emits `resync` | `rpc_and_listen_test` with 1 MiB commit batch, simulated `LISTEN` failure during backoff, tx-pooler mode, and concurrent `prune_events_through` mid-drain |
| `INV-TOPO-12` | Offline/degraded Store or zero `imp agent` online | Per-store `ConnectionState`; `two-way` queues in IDB outbox, `one-way` fails closed offline; `imp state` + `imp ui` stay 100% live with 0 agents; `store_changed` quarantines outbox | Chaos test killing all `imp agent`s and taking 1 of 2 `imp state`s offline; verify sibling live, cached diffs/views/traces readable, zero lost drafts |
| `INV-TOPO-13` | Rolling-upgrade protocol skew or `imp state` trace bloat | `HelloResponse` `[min_protocol_version, protocol_version]` negotiation (`426` + per-store `"Update needed"`) with non-empty `"none"` sentinels for `ui_version`/`asset_manifest_hash` on `role: "store"` so v1 parsers reach `server_too_new`; traces live in separate short-TTL `tape` partition, never incrementing main `events.seq` | `N-1`/`N+1` handshake tests (incl. v1 TS/Swift parsers seeing `server_too_new`, not `unreachable`) + high-volume trace append asserting `StoreSyncMeta.head_seq` unchanged |
| `INV-TOPO-14` | Kernel, domain-free Store, passive-server, or DAG erosion | `0 LOC` in `core/`; `packages/store/` stays `default = []` & `STORE_FORBIDDEN`-clean; `packages/store/`, `packages/store_http/`, and `imp state` (plus post-promotion top-level `store/`, enforced as a 1-line `doctor.sh` directory rule) have `0` imports of `swarm`/`diff`/`views`/`flywheel` (and `0` deps on `impromptu_{services,postgres_store,feedback}`), `0` `--dialect` flags, `0` mounted domain plugins, and `0` server-side domain projections; `0` new `l2_sibling_dep_edges`; `imp state` runs `0` LLM loops, spawns/supervises `0` worker processes, and performs `0` workspace/VCS/hook subprocesses and `0` workspace `std::fs` I/O (only operator-configured OOP `store/*` backends and opt-in bounded read-only `tailscale` probe, §2.3); `imp ui` never talks to `imp state` directly (`ui_plugin_dep_count = 0`; legacy `ui_domain_api_loc` ratchet removed after cutover) | `tools/verify/doctor.sh --strict`, `imp inspect arch --check`, `tools/verify/arch_ratchet.toml`, `imp/tests/architecture_test.rs` |
| `INV-TOPO-15` | Private descendant Store / sub-swarm leaks into outer Store (or cross-store drift) | Bipartite `Stores <-> Actors` edges only (no direct store-to-store federation or distributed transactions); `mirror_children = false` by default, per-Store `TurnState`/`Tape`/memory partitioning, downward-clamped provenance, and distinct `store_uid`-scoped tokens; state crosses only via explicit actor reply or audited, redacted `store_promote` (§1.4, [`multi-user.md`](./multi-user.md)) | Two-store bridge-agent test verifying canary messages/tasks/tokens on private `imp state B` never appear on outer `imp state A` absent explicit reply or audited `store_promote` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### Operational Cycle-Time Invariants & Targets

Decoupling `imp state`, `imp agent`, and `imp ui` also eliminates the
process-coupling and queueing bottlenecks that inflate per-task cycle time. The
targets below align with the existing `CycleTimeAuditOptions` defaults in
`packages/flywheel/src/cycle_time_health.rs:156-170`
(`builtin:cycle_time_health`) and gate `S2`–`S5` rollout (with zero domain logic
added to `packages/store/` or `packages/store_http/`):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| ID | Operational Goal | Structural Invariant | Acceptance Target & Oracle |
|---|---|---|---|
| `INV-TOPO-16` | Zero-interrupt rolling promotes (`S2`/`S5`) | Upgrading or restarting `imp state` or `imp ui` **never** kills, aborts, or interrupts running `imp agent` processes (standalone agents run with `SupervisorLeaseConfig` disabled and no shared UI/server process lifetime). Agents reconnect seamlessly over `HttpStoreBackend` SSE using `Last-Event-ID` (with `resync` recovery on `events_floor_seq` gaps), retry in-flight writes safely via `client_op_id` dedupe, and preserve active leases across brief restarts | Rolling-restart integration test restarting `imp state` and `imp ui` mid-turn: `0` killed `imp agent` PIDs, `0` dropped/duplicate commits, seamless SSE catch-up |
| `INV-TOPO-17` | Warm resume-first dispatch (`S2`) | Liveness/cleanup scans must paginate completely (never truncating open task lists) and **never** reap checkpoints, actor records, or workspaces for open/resumable `in_progress` workers. Dispatch and task-claiming prioritize resuming paused `in_progress` tasks (reserving their file scopes while deferred) ahead of claiming fresh `todo` tasks | `<= 20%` cold re-dispatch (`cold_redispatch_target_pct`); dispatch/reaper regression tests + `builtin:cycle_time_health` |
| `INV-TOPO-18` | WIP-bounded / just-in-time queueing (`S2`/`S5`) | Multi-slice coordinator/PM arcs slice and release `todo` tasks just-in-time within bounded WIP aligned to available worker slots and uncontended file scopes, rather than pre-flooding `todo` queues hours ahead of capacity | `<= 60 min` p50 task cycle time (`p50_target_min`); queue-depth/WIP policy checks + `builtin:cycle_time_health` |
| `INV-TOPO-19` | Low `MergeTrain` peel & fast verify tail (`S2`/`S5`) | Decoupled workers keep single-concern, disjoint `file_scopes` (enforced before claim/dispatch and preserved during deferred resumes) and run diff-scoped fast verification (`--changed-only` / scoped test closures) rather than redundant full-workspace runs on every slice, reducing rebase/batch conflicts and verification tail latency | `<= 15%` `MergeTrain` peel rate (`peel_target_pct`) and `<= 120 s` verifier p90 (`verifier_p90_target_secs`); `builtin:cycle_time_health` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 8. Open Decisions (`OD-*`)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| ID | Decision | Options | Recommended Default |
|---|---|---|---|
| **`OD-1`** | **Client -> `imp state` traffic path** | *(a)* Direct Bearer/CORS to `imp state` URLs, with optional stateless `/stores/<id>/*` proxy on `imp ui` for single-origin/local mode; *(b)* always route through `imp ui` as a mandatory BFF proxy. | **`(a)`** — keeps web, mobile, and CLI identical and keeps `imp ui` off the data plane and free of tokens. |
| **`OD-2`** | **`imp ui` shell `connect-src` CSP for multi-store** | *(a)* `'self'` + explicit `--allow-store-origin` / `[ui].store_origins`, plus opt-in `--allow-any-https-store` (`https:`) for hosted multi-tenant shells; *(b)* unconditional `connect-src 'self' https:`; *(c)* `'self'` only (forces proxy). | **`(a)`** — tight default against exfiltration while supporting arbitrary user-added HTTPS Stores when opted in. |
| **`OD-3`** | **Browser token storage & `SharedWorker` SSE mux** | *(a)* Access token in memory only; rotating refresh token in `HttpOnly; SameSite=Lax` cookie (proxy/same-origin) or, in direct mode, session-lived `SharedWorker` memory (clears when all tabs close, requiring re-auth) with opt-in persistent per-`connection_id` IndexedDB refresh-token storage (purged by `purgeInstance`) for "stay signed in", upgrading `sse_worker.ts` to mux Bearer `createFetchEventSource`; *(b)* direct per-tab SSE only (no Bearer `SharedWorker`); *(c)* `localStorage` tokens. | **`(a)`** (session-lived `SharedWorker` default or opt-in per-`connection_id` IDB refresh; ship `(b)` first in `S4` if HTTP/2 suffices; never `(c)`). |
| **`OD-4`** | **Remote secret provisioning for `imp agent`** | *(a)* Agent-local only in v1 (`imp secret`, OS keychain, `0600` `secrets.vault`, env/host secret manager); defer optional X25519/HPKE sealed-envelope `agent_command` (requires auditing `MAX_WORKSPACE_EXTERNAL_CRATES = 51`); *(b)* ship HPKE sealed envelopes in `S3`. | **`(a)`** — smallest attack surface, zero new crypto crates, zero ciphertext-in-Store retention risk in v1. |
| **`OD-5`** | **Short-TTL live tape/trace home** | *(a)* Separate `tape` schema (PostgreSQL) / sibling `traces.db` (SQLite) behind `imp state` `/api/v1/traces/*` with `24-72 h` TTL and separate `pg_notify` channel; *(b)* standalone trace Capability Server; *(c)* pure in-memory ephemeral relay (lost when agent is offline). | **`(a)`** — keeps recent traces readable with zero agents online and zero extra daemon, while keeping main `events` clean; `(b)` remains swappable later. |
| **`OD-6`** | **Capability Server authentication** | *(a)* Short-TTL (`60-300 s`) audience-scoped token via `POST /api/auth/exchange` (HMAC shared key per service or external OIDC JWT), never forwarding raw Store tokens; *(b)* separate per-service user login/API keys only. | **`(a)`** — seamless SSO across attached services without token-replay blast radius; `(b)` stays allowed for `agent_only` connectors. |
| **`OD-7`** | **Domain-free HTTP/SSE crate placement** | *(a)* One new 100% domain-free `packages/store_http/` `[planned]` (`impromptu_store_http`, `StoreHttpServer` + `HttpStoreBackend`, unified with [`multi-user.md`](./multi-user.md) `OD-2`'s `packages/store_gateway/` — reconcile final crate name and HTTP/SSE vs. optional WSS `core::rpc` framing before `S1`/`M3.2`, never shipping both) depending only on `impromptu_{core,store}` + existing workspace crates — **zero** `swarm`/`diff`/`views`/`flywheel` imports and **zero** `impromptu_{services,postgres_store,feedback}` deps (even optional; feature-gated PG `auth` uses `tokio-postgres`/`tokio-postgres-rustls` directly or an `imp`-injected adapter) — with generic data-driven schema/ACL/blob adapters only and **zero** domain plugins or server-side domain projections inside `imp state` (kept under `packages/` during `S1`–`S4`, then promoted alongside `packages/store/` to top-level `store/` in a pure-mechanical change at a quiet seam, §1.1); *(b)* add `axum` inside `packages/services/`; *(c)* feature-gate `axum` inside `packages/store/`. | **`(a)`** — preserves `packages/store/` leaf purity and `packages/store_http/` + `imp state` domain freedom, keeps `packages/services/` HTTP-free, avoids a duplicate gateway crate, and adds `0` `l2_sibling_dep_edges` (neither `services` nor `postgres_store` is in `L1_SUBSTRATE_CRATES`, and optional deps count at `arch.rs:881-893`). |
| **`OD-8`** | **CLI alias retention & bare `imp` default** | *(a)* Keep `imp run` as a long-lived visible alias for `imp agent`, retire legacy `spawn` alias in `S5` (after 1 release), retain `imp state --listen`/stdio for local `core::rpc` compat (with `imp state` strictly domain-free and zero `--dialect` flag), and keep bare `imp` starting the local triad only when `--ui` or `[ui].enabled` (else idle); *(b)* bare `imp` always starts `store` + `agent` + `ui`. | **`(a)`** — zero surprise for existing scripts/CI (`imp run -p`, `specs/app-host-contract.md`) while keeping one-command local dev. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 9. Incremental Cutover Plan (`S0`–`S5`)

Every stage is independently shippable and reversible. **`core/` stays at
`0 LOC` in every stage.** Stages touching `imp/` require explicit owner sign-off
(`IMPROMPTU_OWNER_APPROVED_IMP=1`, or `IMPROMPTU_OWNER_APPROVED_CORE=1`) and
must preserve the thin `imp/src/bin/imp.rs` and `imp/src/lib.rs` structural
boundaries (LOC caps were removed in favor of structural/DAG gates).

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Stage | Goal & Key Deliverables | Owning Crates / Files | Compat & Rollback | Test / Ratchet Oracles | Protected-Root Gate |
|---|---|---|---|---|---|
| **`S0`** | **Authoritative Store invariants & PG parity (`S0p`, `S0a1`, `S0a2`, `S0b1`, `S0b2`):** *`S0p` (landed):* native PG `query_tagged_page`/`query_incoming_tree`, `listen.rs` poll during reconnect backoff, and `(db, channel)` `ListenMux`. *`S0a1` (landed):* domain-free `CommitNormalizer` (`&mut [CommitOp]`), `CommitValidator` & `ReadAuthorizer` traits (`packages/store/src/pipeline.rs`), `TableVersion` read recording, `node_deleted_payload` `owner`/visibility, and skipping `ensure_hooks` when `is_remote_rpc() == true`. *`S0a2` `[planned]`:* `lease_expires_at_ms` + `store/renew_op` on `op_dedupe` (all backends); `lease:store:after_loop` continuous leader tailer, `advance_after_cursor_fenced`, skip non-leader `after_tx`/`wait_drained()`, & reject/persist `.before` `out.emit`. *`S0b1` `[planned]`:* `lease:*` schema & declarative data-driven schema/ACL/transition policy rows stored inside the Store itself (`DiffPolicy`, `ViewsPolicy`, `swarm.brief.*`, `handle_post_commit` checks, `resolve_human_reply_waits_in_store` `.after` hook). *`S0b2` `[planned]`:* `Rbac` `ReadAuthorizer` (`ChannelAcl` reader, unified on `table:channel_acls`, `MultiUser` `owner_only`/`service_descriptor`/`plugins` write gates), `InboxNode` validation, move `WorkspaceCleaner` off `scope = "store"`, evict `LandingGate` `verify_submitted_cmd` (to `O(1)` out-of-band receipt), & gate off `is_store_host()` background-loop auto-start for `imp state` | `packages/store/src/{backend,hooks,memory,pipeline,policy,rpc,rpc_server,rpc_server/auth,sqlite}.rs`, `packages/postgres_store/src/{backend,listen,queries,schema}.rs`, `packages/services/src/{rbac,inbox}.rs`, `packages/swarm/src/{lib,conversation,reactions,read_markers,waiting,waiting_sync}.rs`, `packages/diff/src/policy.rs`, `packages/views/src/schema.rs`, `packages/flywheel/{plugin.toml,src/cleanup.rs,src/landing_gate.rs,src/lib.rs}`, `clients/web/src/flywheel_rpc.rs` | Additive; `clients/web/src/` keeps calling existing paths; `WorkspaceCleaner` stays callable via `flywheel/cleanup`; `verify_submitted_cmd` runs out-of-band in `MergeTrain`/`PromoteTrain` (legacy `--listen` keeps loop opt-in until `S2`) | `packages/store/tests/{backend_parity_test,rpc_store_test,typed_graph_test}.rs`, `packages/postgres_store/tests/{backend_parity_test,rpc_and_listen_test}.rs`, `packages/services/tests/rbac_elevations_test.rs`; `store.commit.before` count `<= 10` (toward `4`); `INV-TOPO-01,03,09,11` | `0 LOC` `core/`; `0 LOC` `imp/` |
| **`S1`** | **Domain-free `store_http`, `HttpStoreBackend` & passive pure `imp state --http` (`S1a1`, `S1a2`, `S1b`):** *`S1a1` `[planned]`:* create 100% domain-free `packages/store_http/` (`plugin.toml`, `StoreHttpServer`, `AuthBackend` `0600` locked JSON file + feature-gated PG `auth` schema using `tokio-postgres`/`tokio-postgres-rustls` directly or an `imp`-injected adapter — **not** `impromptu_postgres_store`, since `parse_cargo_package_and_deps` at `packages/services/src/contracts/arch.rs:881-893` counts optional deps toward `l2_sibling_dep_edges` and `postgres_store` is outside `L1_SUBSTRATE_CRATES` at `arch.rs:293-299` — shared SSE ring buffer, `0` `swarm`/`diff`/`views`/`flywheel` imports); extract `auth.rs`, `device_auth.rs`, `tailscale.rs` `/api/auth/*` (CLI probe behind opt-in `--enable-tailscale-probe`; `/pair` `302` redirect via `--ui-url`, zero HTML), `sse.rs`, `blobs.rs`, `rev_table.rs` into `store_http`; `HelloResponse` v2 (`role: "store" \| "ui"`, `"none"` sentinels, zero `"swarm"` special-casing). *`S1a2` `[planned]`:* outbound-only `HttpStoreBackend` (`is_remote_rpc() == true`), shared Store conformance, and 2-replica PG parity suite. *`S1b` `[planned]`:* `StoreBackendRegistry` `[planned]`; link `impromptu_store_http` into `imp/Cargo.toml`, and wire passive, 100% domain-free 6-primitive `imp state --http` (extending `EngineCommand::Store`, zero `--dialect` flag, zero mounted domain plugins, zero server-side domain projections; zero LLM loops, zero worker spawning/supervision; zero CLI collision with downstream legacy `swarm` launcher verbs), PG `with_store_initializer`, `validate_argv_url_no_password`, and data-driven schema/RBAC/ACL policy enforcement; run side-by-side PG canary | `packages/store_http/` `[planned]`, `Cargo.toml`, `ARCHITECTURE.md`, `packages/README.md`, `packages/postgres_store/src/server.rs`, `clients/web/src/{auth,device_auth,tailscale,sse,blobs,rev_table}.rs` (parallel until `S5`, or delegate only after dropping a replaced dep), `imp/src/{cli/mod.rs,builtins.rs,lib.rs,store_server.rs}`, `imp/Cargo.toml`, `imp/tests/settings_schema_parity_test.rs` | `imp state --listen` & stdio unchanged; `imp ui` continues serving `/api/*` in parallel; `imp state --http` runs side-by-side with zero downtime; `min_protocol_version = 1` | New `store_http` HTTP/SSE/CORS/auth/2-replica suite + `clients/web/tests/{device_auth_test,tailscale_test,offline_ops_api_test,blobs_api_test,sse_mux_presence_test}.rs`; `l2_sibling_dep_edges <= 6`; `ui_plugin_dep_count <= 11`; external crates `<= 51`; `INV-TOPO-02,07,13,14` | `0 LOC` `core/`; **scoped `imp/` gate** (`IMPROMPTU_OWNER_APPROVED_IMP=1`) |
| **`S2`** | **Standalone `imp agent`, multi-store graph & Store leases:** add `EngineCommand::Agent` (`alias = "run"`), repeatable `--store` (loopback-only `http://` unless `--allow-insecure-http`), `--runtime`/`--kind`, `--lifecycle`, `--binding`, `--wake-mode`, `--isolation`, `--loops`; wire `HttpStoreBackend` outbound-only to `1..N` `imp state` instances (supporting bipartite `Stores <-> Actors` multi-store attachment, external bridges, & private descendant sub-swarms, §1.4) + `AgentCoordinator` for `claude`/`codex`/`acp`/OOP; `lease:actor:*`, `versioned: true` `watcher_cursors`, `lease:wake:*`, `lease:task:*`/`lease:review:*`, `lease:cron:*`, `lease:flywheel:*` (remove `is_prep_pid_alive` & `!boot_recovered` wipe; run `verify_submitted_cmd` out-of-band & remove `is_store_host()` loop auto-start); `agent_command` consumer & `WorkspaceCleaner` `--loops cleanup`; keep `SupervisorLeaseConfig` disabled for standalone; seamless `HttpStoreBackend` SSE reconnect (`Last-Event-ID` + `client_op_id`) across `imp state`/`imp ui` restarts, warm resume-first dispatch (never reaping open/resumable workers), WIP-bounded just-in-time queueing, and disjoint-scope diff-scoped verification | `packages/swarm/src/{edges,actors,wake_router,checkpoint,task_dispatch}.rs`, `packages/swarm/src/actor_bridge/`, `packages/tasks/src/engine.rs`, `packages/cron/src/{contract,lib,runner,trigger}.rs`, `packages/flywheel/src/{lib,merge_train,promote_train,cleanup}.rs`, `packages/agents/src/coordinator.rs`, `imp/src/{cli/mod.rs,runner.rs,wiring/store_swarm.rs}` | `imp run` & `imp spawn` alias `imp agent`; `--stores` deprecated alias; existing `TaskDispatcher`/`RolePoolConfig` keep working | Multi-process `N`-agent lease race suite, two-store bridge isolation test, `packages/flywheel/tests/flywheel_test.rs`, `packages/flywheel/src/merge_train_test.rs`, `imp/tests/{cli_test,headless_test,store_skills_test}.rs`; `INV-TOPO-10,15,16,17,18,19` | `0 LOC` `core/`; **scoped `imp/` gate** (`IMPROMPTU_OWNER_APPROVED_IMP=1`) |
| **`S3`** | **Sidecars, Capability Servers & stateless `imp ui` shell:** `/api/v1/traces/*` (short-TTL `tape` schema/sibling); `/api/v1/relay/*` (UI-drive) + CLI client `imp ui {state,tools,call} --state`; `service_descriptor` schema + `POST /api/auth/exchange`; standalone `speech2text` Capability Server wrapper (`packages/speech2text/`); diff snapshot/blob + context/blame/sync `agent_command`; remove `disk_mirror.rs` `std::fs` from `views_lifecycle` (`packages/views/plugin.toml:162-167`) into optional agent/CLI sync; remove server-side domain projections so clients compute domain views directly over `/api/v1/{query,read,table_revs,commit,events}` (`If-None-Match` / `304`); add `imp ui` `--app`/`--layout`/`--bundle` (SHA-256)/`--dir`, `--allow-store-origin`, `--proxy-store` (`/stores/<id>/*`), `--enable-dev-rebuild`, `/api/ui/events`, hardened HTTP-header-CSP `POST /api/frame` (required `Sec-Fetch-Site: same-origin` + rate limit), and `plugin_bundle` frame loading | `packages/store_http/` `[planned]`, `packages/tape/src/`, `packages/diff/src/`, `packages/views/{plugin.toml,src/disk_mirror.rs,src/lifecycle.rs}`, `packages/speech2text/src/`, `packages/swarm/src/`, `packages/flywheel/src/`, `packages/telemetry/src/`, `clients/web/src/{asset_pack,frame,server,settings}.rs`, `imp/src/{widgets.rs,ui_bridge.rs,cli/ui.rs}` | Legacy `clients/web/src/` routes stay mounted behind deprecation flag for 1-step rollback; `IMP_UI_ASSETS_ROOT` aliases `--dir` | Proxy SSRF/cookie/blob/SSE tests, trace-isolation test (`head_seq` unchanged), token-exchange replay test, `clients/web/tests/{brief_api_test,view_spec_and_frame_test,shell_http2_cache_test,usage_quota_test}.rs`; `INV-TOPO-05,06,08,13` | `0 LOC` `core/`; **scoped `imp/` gate** (`IMPROMPTU_OWNER_APPROVED_IMP=1`) |
| **`S4`** | **Client & mobile cutover to direct `1..N` `imp state`:** origin-bound `connection_id` in `formatIdbName` & `purgeInstance`; per-store `ImpClient`/`StoreTransport`/`ReadCoalescer`/drafts/outbox; `sw.ts` `DENY_RE` adds `stores`; structured `403` `code` handling; optional Bearer `SharedWorker` mux (`OD-3`); migrate `packages/*/ui/` and `clients/web/shell/` off bespoke `/api/*` onto client-side views over `/api/v1/{query,read,table_revs,commit,events}` + `agent_command` + `service_descriptor`; update `clients/mobile/` (`DiscoveryHandshake` v2, `APP_MAX_PROTO = 2`, direct `imp state` pairing, `EmbeddedDemoServer` using `store_http`) | `clients/web/core/{idb,sw,state}.ts`, `clients/web/core/host/{client,store,sse_worker,webmcp_server}.ts`, `clients/web/shell/`, `packages/{workbench,swarm,tasks,flywheel,models,views,diff,agents,speech2text}/ui/`, `clients/mobile/src/{discovery,pairing,registry,controller}.ts`, `clients/mobile/ios/Sources/ImpromptuIOSCore/{DiscoveryAndAuth,PairingCoordinator}.swift`, `clients/mobile/rust/{Cargo.toml,src/runtime.rs}` | Dual-run against both `imp state` (`v2`) and legacy `imp ui` (`v1`) during canary soak; `APP_MIN_PROTO = 1` | `clients/web/tests/invariants*.test.ts`, 2-store isolation & 0-agent-online CDP suite, `clients/mobile/tests/zone_a.test.ts`, `cargo test --manifest-path clients/mobile/rust/Cargo.toml`, `specs/instant-local-ui.md` boot/304 budgets; `INV-TOPO-04,12` | `0 LOC` `core/`; `0 LOC` `imp/` |
| **`S5`** | **Delete legacy `clients/web/src/` middleware & tighten ratchets:** delete all 26 `api_*.rs`, 2 nested `api_*/*.rs`, `api.rs`, 14 RPC/view relays, `config.rs`, `multistore.rs`, `services.rs`, `plugins.rs`, `plugin_graph.rs`, `attachments.rs`, `ui_construct.rs`, `upgrade.rs`, and Store-coupled caches from `clients/web/src/`; drop all 11 plugin deps from `clients/web/Cargo.toml`; unlink `impromptu_speech2text` from `imp/Cargo.toml:107` (per §6.1, keeping client dictation UI as a static pack/bundle); expand `check_g10_budgets` to cover nested `clients/web/src/api_*/**/*.rs`, `*_rpc.rs`, and `*_rpc/**/*.rs`; wire `imp up [--service] [--tailscale]` to the triad; remove `PluginReloadHandle` UI bridge & `required-features = ["ui"]` on `imp` bin (adding `#[cfg(feature = "ui")]` gating in `imp/src/bin/imp.rs`, delegating UI setup to `ui_bridge.rs`); retire `imp ui` `--auth-token`/`--no-auth`/`--stale-secs`, `spawn` alias, `/?token=`, and legacy `v1` `/api/*` shims | `clients/web/src/`, `clients/web/Cargo.toml`, `packages/services/src/contracts/{arch,arch_gates}.rs`, `tools/verify/{arch_ratchet.toml,doctor.sh}`, `imp/src/{bin/imp.rs,builtins.rs,default_config.rs,cli/mod.rs,cli/setup.rs,lib.rs,widgets.rs,ui_bridge.rs}`, `imp/Cargo.toml` | `imp run` stays aliased to `imp agent` (`OD-8`); `impromptu-ui` remains a thin alias for stateless `imp ui`; `HelloResponse` keeps `"none"` sentinels for v1 `server_too_new`; `.prev` binary rollback via `imp upgrade --rollback` | `tools/verify/doctor.sh --strict`, `tools/verify/compile.sh`, `tools/verify/test.sh`, `tools/verify/pre_push_audit.sh --skip-tests`, `imp inspect arch --check`: `ui_domain_api_loc = 0`, `ui_plugin_dep_count = 0`; `builtin:cycle_time_health`; `INV-TOPO-14,16,18,19` | `0 LOC` `core/`; **scoped `imp/` gate** (`IMPROMPTU_OWNER_APPROVED_IMP=1`) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### `S0 -> S1` Staging & Handoff Seam

-   **Disjoint `S0` / `S1a1` boundary:** `S0p` and `S0a1` provide the
    domain-free `packages/store/` trait seams and PostgreSQL query/`LISTEN`
    parity. Because `packages/store_http/` is a new, domain-free crate, `S1a1`
    can be developed in parallel with `S0b1`/`S0b2`; `S0a2` (leased `op_dedupe`
    + `store/renew_op`, `pub` batched `SessionReadPolicy::filter_watch_events`,
    and fenced `.after` tailer) must land before finalizing `/api/v1/ops/renew`,
    `S1a2`'s 2-replica PostgreSQL parity suite, or running any second replica
    against a live scope (preventing dual `.after`/`cron.tick` drain and
    cross-boot `pending` `op_dedupe` poisoning). `S1b` ships `imp state --http`
    as a 100% pure, domain-agnostic 6-primitive Store binary with zero
    `--dialect` flag and zero mounted domain plugins.
-   **Land new server routes once:** once `S1` begins, new batched/delta sync
    and multi-user viewer-scoped RBAC/`ETag`/SSE filtering target the 6
    primitives in `packages/store_http/` / `imp state` directly, with domain
    views computed client-side rather than adding duplicate middleware in legacy
    `clients/web/src/api_*.rs` or server-side domain projections.
-   **Zero-downtime peer-by-peer cutover:** `S1` is strictly additive and
    canaries `imp state --http` side-by-side (using a disposable PostgreSQL
    cluster or strictly read-only/isolated scope before serving live writes, and
    never running a second replica on a live scope before `S0a2` or stripping
    legacy domain schemas, `ProtectedWritesRules`, or `is_store_host()` loops
    from co-located `imp state --listen` until `S2`–`S4` migration completes)
    without disrupting live `imp ui` traffic. `S2` flips `imp agent` peers
    outbound first (unlocking multi-store peers and private descendant
    sub-swarms), `S3`–`S4` flip PWA/mobile/CLI human-actor clients onto
    client-side view computation over `imp state`, and `S5` deletes legacy
    `clients/web/src/` middleware and cuts over behind a single origin (reverse proxy or
    stateless `--proxy-store`) with one-step rollback at each stage.
-   **Staged `store/` directory promotion:** keep `packages/store/` and
    `packages/store_http/` in place during `S1`–`S4` to avoid merge storms
    across
    active Store waves. Once those waves drain, promote both to top-level
    `store/` (`core/ -> store/ -> packages/ -> imp/ + ui/`) in a dedicated,
    pure-mechanical, zero-logic change and enforce the domain-free boundary with
    a single-line directory rule in `tools/verify/doctor.sh` (§1.1).

### Backward-Compatibility Alias Summary

-   `imp run` (hidden, alias `spawn`) runs a single turn or `--keep-alive`
    loop; `imp agent` runs an outbound-only agent peer against State servers.
-   `--state` / `--states` / `--state-url` / `--state-listen` are canonical
    (`--store` / `--stores` / `--store-listen` remain hidden compatibility
    aliases).
-   `imp state --listen <sock>` and stdio NDJSON -> retained alongside
    `imp state --http <addr:port>` on `EngineCommand::State` for local
    co-located `core::rpc` backward compatibility, with `imp state --http`
    remaining 100% pure and domain-free (zero `--dialect` flag).
-   Downstream legacy `swarm` launcher verbs (e.g. `swarm start` or
    `swarm check-config` in a downstream binary flattening `EngineCommand`) ->
    unchanged with zero CLI collision because no `EngineCommand::Swarm` server
    subcommand is added; launcher logic stays strictly outside passive
    `imp state`.
-   `IMP_UI_ASSETS_ROOT` / `[ui].frontend_dir` -> mapped to `imp ui --dir` in
    `S3`; `impromptu-ui` (`clients/web/src/bin/impromptu_ui.rs`) stays a thin wrapper
    over stateless `imp ui` (or is retired once callers move to `imp ui`);
    `imp ui` `--auth-token`, `--no-auth`, and `--stale-secs` are retired in `S5`
    (auth and liveness live on `imp state`).
-   Legacy `/api/{read,commit,ops,events,blobs}` -> served alongside
    `/api/v1/*` during `S1`–`S4` (`min_protocol_version = 1`), removed in `S5`
    once `imp ui`, `imp agent`, and `clients/mobile/` all run `v2`.
