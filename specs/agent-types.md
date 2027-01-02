---
title: First-Class Agent Types, Deployment & Chief of Staff
status: active
summary: Open-ended agent types, deployment bindings, and Chief of Staff RFC.
updated: 2026-12-30
---

# First-Class Agent Types, Deployment & Chief of Staff (RFC)

> **Architecture note (2026-12-30):** Following the Option B cutover
> ([`service-topology.md`](service-topology.md)), `clients/web/src/` is now a stateless
> static PWA host (`clients/web/src/static_host.rs`, `ui_plugin_dep_count = 0`) and
> Store HTTP/SSE lives in `state/http/src/` (wired by
> `imp/src/store_server.rs`); all LOC caps/ratchets (including
> `ui_domain_api_loc`) are removed. Citations below to
> `clients/web/src/{server,sse,api*,mvp_*,*_rpc}.rs` reflect the pre-cutover snapshot.

Design proposal for describing, bundling, and deploying heterogeneous agents in
Impromptu—from reusable archetypes (`worker`, `reviewer`) down to unique
individuals such as a Chief of Staff (`cos`), spanning both arbitrary `imp`
configurations and arbitrary external processes or in-process actors—with **zero
kernel bloat** in `core/`.

Status: **Proposal / Requires owner sign-off** (docs/RFC only; zero runtime code
modified).

Pair with `ARCHITECTURE.md`,
[`concentric-trust-rings.md`](concentric-trust-rings.md),
[`app-host-contract.md`](app-host-contract.md),
[`tool-access.md`](tool-access.md), [`flywheel.md`](flywheel.md), and
[`self-hosting-tiers.md`](self-hosting-tiers.md).

--------------------------------------------------------------------------------

## Executive Summary

1.  **Two primitives, no third schema:** Separate **Agent Type**
    (`[agents.<id>]`, *what* an agent is) from **Deployment**
    (`[deploy.<name>]`, *where, as whom, and how many* run), collapsing
    `[roles.*]`, `[swarm.pools.*]`, and the closed 5-variant `AgentRole` enum.
    Do **not** invent a parallel `agent.toml` dialect: an `imp` Agent Type *is*
    a standard composable `imp` `config.toml` / `[[stack]]` layer; a non-`imp`
    Agent Type is `exec` (`command`/`args`/`env`) or `endpoint` (URI) speaking a
    tiny 4-part External Actor Protocol.
2.  **`imp` is the runtime host, not `agent/profiles/imp`:** Lean into **heavy
    separation** via self-contained agent directory bundles
    (`agent/profiles/cos/`,
    `agent/profiles/dev/`, or external packages/repos) that own their
    `config.toml`,
    prompts, `skills/`, local out-of-process/MCP `packages/`, curated UI
    surfaces
    (`ViewSpec`s/layouts), and private nested `agents/`—without duplicating
    `core/` or `imp/`.
3.  **Agents can define their own agents:** Nested
    `agent/profiles/<parent>/agents/<c>/`
    bundles are lexically scoped and private by default, governed by strict
    monotonic attenuation (`caps(child) <= caps(parent)`) across trust domain,
    `DoorClass`, Store tokens, environment variables, and spawn limits.
4.  **Execution and Store topology follow trust domains:** `inproc` (adding a
    fresh-`Context` builder and optional dedicated OS thread) is allowed
    **only** inside one trust domain. Cross-domain delegation (e.g., `cos` to a
    coding or web-research worker) must cross `proc` (with `env_clear()` +
    allowlist) or a remote transport. For `cos`, use a **hybrid dual-Store**
    topology: peer membership in the `main` Store **plus** a private internal
    `cos` Store in a **separate directory, socket, and HMAC secret** (required
    because `store/read`, `store/watch`, and same-directory `store/open_sibling`
    do not currently enforce per-caller read isolation).
5.  **Milestone 1 `cos` = Ritual Pulse + Workflow-Improvement Loop:** Ship `cos`
    as the bridge from *curated out of the box* to *molds to you*—a
    configurable, silence-by-default ritual pulse paired with a deterministic
    active-work and change-landing cycle-time auditor, explicit 3-tier interrupt
    budgets, structural `DoorClass` gates, and durable learning from every owner
    edit or dismissal.

--------------------------------------------------------------------------------

## 1. Current Baseline Audit

Impromptu already supports far more than "different system prompts," but the
pieces are split across overlapping config tables, a closed CRUD enum, and a few
critical isolation gaps. (Note: there is no top-level `config/` directory;
configuration lives in `core/src/config.rs`, `core/src/stack.rs`,
`imp/src/default_config.rs`, `imp/recipes/store_swarm.toml`,
`packages/services/src/policy/config.rs`, and operator `~/.config/impromptu/`.)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Area | What Exists Today (Verified) | Concrete Gap for Agent Types & `cos` |
|---|---|---|
| **`core/`** | `core/src/stack.rs`: `StackEntry`, `resolve_stack`, `merge_config_leaf_keys`, `validate_pinned_policies_unmodified`, `enforce_stack_mutation_policy`. `core/src/config.rs`: `match_role_entry`, `resolve_role_and_swarm_models`. `core/src/child.rs`: `is_sensitive_env_var`, `should_scrub_env_var`. | `resolve_stack` reads `config.toml` and `packages/*/plugin.toml` and strips nested `stack` keys (`nested_stack_ignored`). Bundle loaders outside `core/` must flatten layers; `core/` needs **zero** new primitives. |
| **`imp/`** | `imp/src/builtins.rs`: `OSS_BUILTIN_PLUGIN_NAMES` links 20 1P OSS plugins in-process over `tokio::io::duplex` + `core::rpc` (line 1 doc comment still says 17). `imp/src/lib.rs`: `Agent` builder (`with_plugin_specs`, `with_remote_transport`, `hook`, etc.). `imp/src/wiring/store_swarm.rs`: `wire_store_agent_context`. | `wire_store_agent_context` eagerly reads `system_prompt_path` for *every* `[roles.*]` entry. Line 583 hardcodes `is_lead = (role == "lead")` to gate `TaskDispatchConfig` and `CapacityWatchdogConfig`. `inproc_child_authorizer` rebinds against the *parent's* `cfg` path. |
| **`packages/swarm/` (types & pools)** | `role_pool.rs`: `RolePoolConfig` (`[swarm.pools.<role>]`), `RoleLifecycle::{Standing, Scoped, Oneshot}`, `PoolScope::{Task, Thread}`, `PoolBinding::{TaskClaim, TaskReview, Role}`, `WorkspaceMode::{None, Isolated, Inherit}`, custom `command`/`args`/`env`, `build_pool_child_spec` (`IMP_*` env). `attention_cap.rs`: `AttentionCap` (open `idea` dedup + ceiling, `wake.deliver`). `spare_quota.rs`: `SpareQuota`. | Definition and deployment are conflated across `[roles.*]` and `[swarm.pools.*]`. `actors.rs:44` locks typed CRUD to `AgentRole::{Worker, Lead, Reviewer, Chat, Service}`. `spawn_ext.rs:120` (`validate_role`) special-cases `worker`/`lead`/`reviewer`. |
| **`packages/swarm/` (spawn & env)** | `spawn/mod.rs`: `inproc`, `proc` (default), `stdio`, `unix`, `agent`, plus `RemoteTransport` and `SpawnExtension`. `spawn/uri.rs`: `InprocOptions` (`ParentScoped`/`Detached`, `Warm`/`Cold`, `SharedInproc`/`Rpc`). `actor_bridge/relay.rs`: `mint_child_token`, `relay_wake_deliver`. | `spawn/inproc.rs` only calls `base.fork()` + `tokio::spawn` (no fresh `Context`, no dedicated OS thread; `Cold` still inherits parent plugins and can only *strip* tools). `process.rs:29` `SCRUBBED_PARENT_ENV` removes **only** `IMP_STORE_ADMIN_TOKEN` and `IMP_STORE_AUTH_TOKEN`—no `env_clear()` or `should_scrub_env_var`. `spawn_ext.rs:191` mirrors spawned actors into all `extra_stores`; `rebind_inproc_child_store` binds only `DEFAULT_STORE_ALIAS`. |
| **`state/store/`** | `adapter.rs`: multi-store `StoreAttachment` (`alias`, `path`, `watch_*`, `primary`), `StoreConfig`; plus `StoreRouter`. `policy.rs`: `ProtectedWrites`, `mint_store_auth_token` (HMAC-SHA256 over `scope \|\| 0x00 \|\| principal`), `mint_delegated_tag_token`. `rpc_server.rs`: `StoreSessionAuth` checks `HelloParams.auth_token` and gates `store/commit` + `store/ensure_table`. | **Read-isolation gap:** `METHOD_STORE_READ` (`rpc_server.rs:1482`), `METHOD_STORE_TRY_READ_TABLE` (`:1494`), and `handle_watch` (`:1027`) do **not** consult `StoreSessionAuth` or filter by caller/tag/channel. `METHOD_STORE_OPEN_SIBLING` (`:1354`) lets any client open an existing regular sibling `.db` in the same directory. Tokens carry identity only (no `read_only`, tag scope, alias, or TTL). |
| **`packages/services/` & `turn/`** | `DoorClass::{Read, TwoWay, OneWay}` (`packages/turn/src/turn/model.rs:164`). `RoleToolPolicyConfig` (`policy/config.rs`, `deny_unknown_fields`). `rbac.rs`: `channel_acls` (`owner_only_write`), `ScopedStoreGuard`. `elevations.rs`: `is_lead_role`. | `RoleToolPolicyConfig::default_for_role` covers only `chat`, `reviewer`, `worker`, `lead` (returns `None` for custom types like `cos` or `service`). `ScopedStoreGuard` sits above `rpc_server.rs`, not inside raw `store/read`/`store/watch`. |
| **`packages/automations/`** | `[[cron]]` interval + 5-field `CronExpr` (`schedule.rs`), Store-backed `cron_trigger` nodes (`cron_trigger_*` tools), `cron.signal` -> `cron._fire` -> `cron.tick`, `CronFilter`, `DigestConfig` (default 32 items / 8 KiB), `PresenceState` (idle backoff up to 3600s, 300s stale). | `CronExpr` is **UTC-only** (no IANA timezone or quiet hours). No non-overlapping `paced` scan loop, quiet-streak backoff, or multi-day inactivity pause. `open_store_from_hello` attaches one Store without explicit alias selection. `runner.rs` executes `cmd` via `bash -c`. |
| **`packages/knowledge/`** | Versioned Store-backed items + hybrid BM25 / Damerau-Levenshtein / trigram search. `memory.rs`: KV-cache-safe hydration, `<knowledge-decisions-delta>`, fenced `<knowledge-base-data>`, `provenance:owner-approved:`. `tools.rs`: `visibility:board` vs `visibility:owner_only`. | `memory.rs:103,735,744` sniffs `lead*`/`host_lead` (16 KiB vs 8 KiB cap) and `reviewer*` by string prefix. `visibility:owner_only` is enforced only in `knowledge` tools, not on raw `store/read`. |
| **`packages/skills/` & `skills/`** | `isolation.rs`: `no_global_skills` / `IMP_SKILLS_ISOLATED` / `IMP_NO_USER_SKILLS`. `discovery.rs`: `scope_agents_md_to_role`, `~/.config/impromptu/{agents,instructions}.md`. Repo `skills/`: `explain`, `hacking-impromptu`, `research`, `review`, `specify`, `verify`, `wayfinder`. | Role-section slicing and `resolve_role_settings` assume `[roles.*]`; bundles should supply their own `skills/` directory and optional `no_global_skills = true` cleanly. |
| **`packages/flywheel/`** | Leaf-mergeable `[flywheel]` config, `LandingGate` (`store.commit.before`), `WorkspaceCleaner` (`store.commit.after`), `ChannelPopulator`, bundled `skills/flywheel/`. | Great precedent for a domain plugin bundling skills + policy, but no cycle-time metrics extractor yet. |
| **`clients/web/`** | `api_agents.rs` (`/api/agents`), `api.rs` (`/api/roles/pools`), `surface_verify.rs` (Tier-2 zero-JS `ViewSpec` v1, closed 12-atom union, `surfaceTainted` clamping), `ui_construct.rs`, `standalone_assets.rs` (`*.view.json`), `oop_widgets`/`oop_layouts`, `<imp-frame>` (`/api/frame/{cap}`). | `api_agents.rs:598,775,907` rejects any role outside `AgentRole::ALL`. `api.rs:593` hardcodes `row.has_role("lead")` for sort rank; `clients/web/src/lib.rs:2050` sets `is_lead: true`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### Three Structural Gaps Behind Everything Else

1.  **Role-name coupling:** Outside `AgentRole`, at least ten files branch on
    literal `"lead"`, `"worker"`, `"reviewer"`, or `"service"`
    (`imp/src/wiring/store_swarm.rs:583`, `spawn/inproc.rs:265,674`,
    `actor_bridge/store_wiring.rs:281,1198`, `actor_bridge/relay.rs:686`,
    `actor_bridge/spawn_ext.rs:34,129`, `task_dag.rs:488`, `role_fork.rs:1420`,
    `packages/knowledge/src/memory.rs:103,744`,
    `packages/services/src/policy/config.rs:87`, `clients/web/src/api.rs:593`). A `cos`
    agent cannot cleanly supervise its own sub-swarm or get a 16 KiB KB budget
    without pretending to be `"lead"`.
2.  **Fork-only `inproc`:** Two genuinely different `imp` types (say, a
    read-only planner without `shell` and a plugin-bearing `cos` helper) cannot
    boot independent plugin sets inside one process today.
3.  **Trust-boundary leaks:** Unscrubbed ambient env vars on `proc://` and
    unfiltered `store/read` / `store/watch` / `store/open_sibling` on a shared
    Store socket mean `cos` cannot safely hold personal context in the same
    Store (or even the same directory) as lower-trust workers today.

--------------------------------------------------------------------------------

## 2. First-Class Agent Type (Archetypes Down to Individuals)

### 2.1 Core Contract: One Minimal Envelope, No `agent.toml`

An **Agent Type** is a named, open-ended definition (`AgentTypeId`, matching
`[a-z][a-z0-9_-]{0,63}`, or `/`-qualified for nested types such as
`cos/workflow-auditor`). It describes **what** an agent is, independent of where
or how many copies run.

There is **no** new `agent.toml` schema duplicating `imp` settings. Every
`[agents.<id>]` entry is a discriminated union over exactly three runtimes:

-   **`runtime = "imp"` (default):** Points to a bundle directory (`bundle`)
    and/or `layers` plus optional inline `config` overrides. Inside a bundle,
    `config.toml` is an **ordinary `imp` config file**—same `model`,
    `system_prompt_path`, `[plugins.*]`, `[skills]`, `[tool_policy]`,
    `[[cron]]`, `[mcp]`, `[panes]`, `[windows]`, and `[[stack]]` semantics.
-   **`runtime = "exec"`:** Any OS executable (`command`, `args`, `env`,
    `env_passthrough`, `cwd`, `protocol = "actor-v1" | "stdio-v1"`). No `imp`
    CLI flags are injected.
-   **`runtime = "endpoint"`:** An externally managed actor reachable at `uri`
    (`unix://`, `http(s)://`, or a registered `RemoteTransport` scheme),
    registered with zero local process supervision.

**Archetypes and individuals are the same concept.** A pooled archetype
(`worker`, `reviewer`) is an Agent Type deployed with `max_concurrent = N` and
`scoped` or `oneshot` lifecycle. A unique individual (`cos`, or a bespoke
`release-steward`) is simply an Agent Type with its own bundle (or `extends`
overlay), deployed as a single `standing` instance (`max_concurrent = 1`) with a
durable principal and private memory. In the extreme, every agent is its own
singleton Agent Type—zero special casing required.

```toml
# Root swarm config.toml: declares Agent Types (what) and Deployments (where).

[agents.cos]
bundle = "agent/profiles/cos"                     # runtime = "imp" inferred
trust_domain = "personal"                 # highest-trust operator domain
description = "Standing Chief of Staff"

[agents.worker]
bundle = "agent/profiles/dev/worker"
trust_domain = "repo-dev"

[agents.worker-rust]                      # lightweight specialization / individual
extends = "worker"
[agents.worker-rust.config]               # ordinary imp config leaf-merge
model = "strong-coding-model"
[agents.worker-rust.config.skills]
paths = ["skills/verify"]

[agents.ci-watcher]                       # arbitrary non-imp executable
runtime = "exec"
trust_domain = "ci-ro"
protocol = "actor-v1"
command = ["./tools/ci-watcher"]
args = ["--poll-secs", "60"]
env_passthrough = ["CI_READ_TOKEN"]

[agents.remote-triage]                    # externally hosted daemon
runtime = "endpoint"
trust_domain = "external"
uri = "https://triage.internal.example/events"
```

**How `imp` bundles flatten onto `core::stack` (zero `core/` edits):** Because
`core/src/stack.rs` ignores nested `stack` keys inside a layer
(`nested_stack_ignored`), the bundle resolver in `packages/swarm/` (or
`packages/services/`) resolves `extends` (cycle-checked, max depth 8) and
overlays into a flat, bottom-to-top `Vec<StackEntry>`:

```text
1. base (embedded 1P plugins + pinned operator safety policies)
2. parent bundle(s) from `extends` (if any)
3. agent bundle dir (e.g. agent/profiles/cos/)
4. downstream distro overlay (e.g. <vendor>/agents/cos/, if present)
5. operator overlay (e.g. ~/.config/impromptu/agents/cos/, if present)
6. inline [agents.<id>.config] + [deploy.<name>.config] (narrowing only)
```

For each bundle directory, the resolver translates sibling conventions
(`skills/`, `ui/panes/`, `ui/windows/`, `tools/`) into explicit
`[skills].paths`, `[panes].paths`, `[windows].paths`, and `[tools].paths`
entries, while `core::stack::resolve_stack` already handles `config.toml` and
`packages/*/plugin.toml` natively and checks
`validate_pinned_policies_unmodified` so upper layers can never disable pinned
lower-layer policy groups.

### 2.2 Tiny External Actor Protocol (`actor-v1`)

Any script, daemon, or third-party harness declared with `runtime = "exec"` or
`runtime = "endpoint"` is a peer citizen of `imp` agents by implementing four
minimal operations (reusing `core::rpc` v1 and existing `IMP_*` conventions):

1.  **Auth & launch context (env, never `argv`):** Host sets `IMP_PRINCIPAL`
    (`agent:<id>`), `IMP_AGENT_TYPE`, `IMP_PARENT_AGENT_ID`, `IMP_SPAWN_DEPTH`,
    `IMP_TRACE_ID`, `IMP_LIFECYCLE`, `IMP_SCOPE_KIND`, `IMP_SCOPE_ID`,
    `IMP_RESUME_SESSION` (optional), `IMP_PROMPT` (optional initial payload),
    and—only for attached Stores—`IMP_STORE_SOCKET` + `IMP_STORE_AUTH_TOKEN`
    (plus `IMP_STORES_JSON` mapping alias -> `{socket, token_env, read_only}`
    when multiple Stores are bound). Client passes `auth_token` in `HelloParams`
    on the Store socket.
2.  **Wake / watch:** Either (a) subscribe via `store/watch` on
    `handles = ["agent:<id>", ...]` with persisted `since_seq` cursor, (b) read
    NDJSON `Event` lines on `stdin` (`protocol = "stdio-v1"`, no Store needed),
    or (c) accept `POST /events` (for `unix://` / `http(s)://` endpoints via
    `packages/net/` and `ActorBridge::relay_wake_deliver`).
3.  **Heartbeat & shutdown:** Standing/scoped actors emit a bounded
    `store/commit` touching `agent:<id>`'s heartbeat metadata (matching
    `touch_actor_heartbeat` in `packages/swarm/src/actors.rs`) every `30s` (or
    rely on supervisor PID liveness when Store-less). On `SIGTERM`, finish or
    checkpoint within `stop_grace` and exit `0`.
4.  **Commit & completion:** Mutate state via `store/commit` with CAS
    preconditions and idempotent `client_op_id`. For `stdio-v1` `oneshot`
    actors, write one JSON result object to `stdout` (validated against optional
    `output_schema`) and exit `0` (non-zero = failed attempt; exit `75` =
    transient/retryable).

### 2.3 Collapsing `[roles.*]`, `[swarm.pools.*]`, and `AgentRole`

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Legacy Construct | Replacement | Notes |
|---|---|---|
| `AgentRole` (5-variant enum, `actors.rs:44`) | `AgentTypeId(String)` (validated open-ended slug) | `clients/web/src/api_agents.rs` populates choices dynamically from registered `[agents.*]` instead of `AgentRole::ALL`. |
| `[roles.<r>]` (`model`, `system_prompt*`, `skills`, `plugins`, `tool_policy`, `store`) | `agents/<id>/config.toml` or `[agents.<id>.config]` | Standard top-level `imp` config keys; no per-role duplicate parser in `store_swarm.rs` or `store_wiring.rs`. |
| `[swarm.pools.<r>]` spec fields (`model`, `system_prompt`, `skills`, `tools`, `stack`, `plugins`, `config`, `command`, `args`, `env`) | `[agents.<id>]` | Moved strictly to Agent Type (with optional narrowing in `[deploy.<name>.config]`). |
| `[swarm.pools.<r>]` runtime fields (`lifecycle`, `scope`, `binding`, `max_concurrent`, `max_forks`, `target_scheme`, `sandbox`, `read_only`, `workspace`) | `[deploy.<name>]` | One Agent Type can now back multiple deployments (e.g., `worker-local` `proc` and `worker-remote` `ssh`). |
| `is_lead` (`role == "lead"`) | Explicit `[swarm.supervisor]` (`dispatch_tasks`, `watchdog`, `can_spawn`, `control_handle`) + `[elevations].self_serve` | `cos` can enable `can_spawn = true` on its *private* Store without running `main`'s `TaskDispatcher`. |
| `role == "lead"` for `node_watch` & UI sort | `[store].node_watch = true\|false` (default `false`); `[agents.<id>].ui_order` | Eliminates `store_wiring.rs:1198`, `task_dag.rs:488`, and `clients/web/src/api.rs:593` special cases. |
| `is_lead_role` / `reviewer*` in `knowledge/src/memory.rs` | `[plugins.knowledge].kb_budget_bytes` (default `8192`) & `hydration_profile` | `cos` sets `kb_budget_bytes = 16384` directly in `agent/profiles/cos/config.toml`. |
| `RoleToolPolicyConfig::default_for_role` | Explicit `[tool_policy]` in bundle; **fail-closed fallback** (`max_door = "read"`, `deny = ["run_shell_command"]`) when omitted | Unknown/new Agent Types never silently inherit an unrestricted ceiling. |
| `role:<r>` actor tag & wake handle | `type:<id>` + explicit `handles = [...]` | During migration, emit `role:<id>` alias alongside `type:<id>` so existing `role:lead` / `role:worker` / `role:reviewer` wakes keep routing. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Migration (migrate callers, then delete):**

1.  Introduce `AgentTypeId`, `[agents.*]`, `[deploy.*]`, and explicit capability
    keys; compile legacy `[roles.*]` and `[swarm.pools.*]` into them in a single
    shim loader with a deprecation warning (rejecting configs that mix both for
    the same ID).
2.  Migrate `imp/recipes/store_swarm.toml`, downstream launchers/recipes, UI
    `/api/agents` + `/api/deployments`, and tests to `[agents.*]` /
    `[deploy.*]`.
3.  Delete `AgentRole`, the `[roles.*]`/`[swarm.pools.*]` shim, and
    `packages/`/`imp/` role-resolution helpers in one follow-up change (keeping
    only the `handles` routing mechanism; leave `core/src/config.rs` untouched
    unless removing `match_role_entry` / `resolve_role_and_swarm_models` in a
    separate owner-approved `core/` cleanup).

--------------------------------------------------------------------------------

## 3. Organization, Plugin Ownership & Bundling

### 3.1 Why Not `agent/profiles/imp`?

`imp` is the **runtime engine** (`imp = core + plugins`), analogous to a shell
or browser runtime—not a peer persona alongside `cos`. Putting
`agent/profiles/imp` next
to `agent/profiles/cos` conflates the host with the default coding-swarm
application
running on it. Instead, keep `imp/` as the thin runtime host and place **peer
agent packages** under `agents/`: `agent/profiles/cos/` (Chief of Staff) and
`agent/profiles/dev/` (the software-development swarm: `lead`, `worker`,
`reviewer`,
`chat`).

### 3.2 Bundling Options & Tradeoffs

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Option | Layout | Separation & Ownership | Build / Runtime Cost | Verdict |
|---|---|---|---|---|
| **1. Light overlays** | Shared `packages/*`, `skills/*`, plus `imp/recipes/cos.toml` | Weak. `cos`-only plugins, prompts, and views pollute shared `packages/` and `clients/web/`; every `imp` build sees `cos` churn. | Lowest upfront; single binary, single config loader. | Reject — fails once `cos` owns distinct plugins, views, and sub-agents. |
| **2. `agent/profiles/cos` + `agent/profiles/imp`** | Move `imp` persona/binary into `agent/profiles/imp/` beside `agent/profiles/cos/` | Confusing. Either duplicates runtime wiring or forces `agent/profiles/cos` to depend sideways on sibling `agent/profiles/imp`. | High churn against protected `imp/` root and DAG invariants. | Reject — breaks `imp = core + plugins` layering. |
| **3. Shared `imp` host + self-contained bundles** | `imp/` stays host; `agent/profiles/cos/` and `agent/profiles/dev/` each own `config.toml`, `prompt.md`, `skills/`, `packages/`, `clients/web/`, `agents/`. Same contract works for external dirs/repos. | **Strong.** Zero `cos` code in `core/`, `imp/`, `clients/web/`, or `packages/`. Deleting or extracting `agent/profiles/cos/` to its own repo is a single `mv`. | Low–medium. Reuses `imp` binary + 20 built-in 1P plugins; `cos`-local plugins run out-of-process (`core::rpc` v1) or MCP, with optional thin compiled binary profile later. | **Recommended.** Honors heavy separation without duplicating the runtime. |
| **4. Separate repo + separate binary per agent (day 1)** | Standalone `impromptu-cos` repo linking `impromptu` crate, separate release/deploy pipeline | Maximum. Independent versioning, ACLs, and release cadence. | Highest upfront: cross-repo lockstep while `core::rpc` / `[agents.*]` / `Store` contracts evolve, duplicated CI & promotion tooling. | Defer as a **zero-rewrite exit ramp** from Option 3 once `agent/profiles/cos/` stabilizes or needs separate repo ACLs. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 3.3 Concrete Directory Layout & Overlay Boundary

```text
impromptu/
├── core/                         # Ring 0: frozen microkernel (unchanged)
├── packages/                      # Ring 1a: shared 1P plugins (>= 2 consumers)
├── imp/                          # Thin runtime host binary + Agent builder
├── ui/                           # Generic HTTP+SSE shell + ViewSpec verifier
├── skills/                       # Shared generic skills (verify, review, ...)
├── agent/profiles/               # Self-contained OSS agent bundles
│   ├── cos/                      # Chief of Staff (unique individual bundle)
│   │   ├── README.md
│   │   ├── config.toml           # Standard imp config (no agent.toml!)
│   │   ├── prompt.md             # System prompt (via system_prompt_path)
│   │   ├── skills/               # cos-only skills (pulse-triage, retro, ...)
│   │   ├── packages/              # cos-owned out-of-process (plugin.toml) / tool plugins
│   │   │   ├── cos_pulse/        #   dir == manifest name (validate_plugin_dir_name)
│   │   │   └── workflow_metrics/ #   plugin.toml + deterministic extractor
│   │   ├── ui/                   # Curated cos surfaces (Tier 1-3)
│   │   │   ├── panes/            #   pulse.view.json, proposals.view.json
│   │   │   └── windows/          #   cos.json (default layout)
│   │   ├── agents/               # Private nested sub-agents (Section 4)
│   │   │   ├── pulse-scanner/    #   config.toml + prompt.md
│   │   │   └── workflow-auditor/ #   config.toml + prompt.md
│   │   └── tests/                # Bundle-local contract & fixture tests
│   └── dev/                      # Peer software-dev swarm bundle
│       ├── lead/                 #   config.toml + prompt.md
│       ├── worker/               #   config.toml + prompt.md
│       ├── reviewer/             #   config.toml + prompt.md
│       └── chat/                 #   config.toml + prompt.md
└── <vendor>/                     # Ring 1b: isolated downstream overlay (non-OSS)
    └── agents/cos/               #   config.toml + vendor packages/skills/MCP
                                  #   (mail, chat, calendar, internal VCS/CI)

~/.config/impromptu/              # Ring 3a: operator personal overlay
└── agents/cos/
    ├── config.toml               #   timezone, quiet hours, model, cadence
    └── prompt.md                 #   personal tone/priorities (optional append)
```

**Strict bundle-isolation rule (enforced in `tools/verify/doctor.sh`):**
`core/`,
`imp/`, `packages/`, and `clients/web/` must **never** import or reference
`agent/profiles/*`.
Sibling bundles (`agent/profiles/cos/` and `agent/profiles/dev/`) must **never**
import each
other's `packages/` or private `agents/`. OSS `agent/profiles/*` must stay 100%
free of
vendor identifiers; vendor connectors live strictly in `<vendor>/agents/cos/`
and merge via the `[[stack]]` order in Section 2.1.

### 3.4 Plugin Ownership & Binary Profiles

-   **Default for `cos`-owned plugins (out-of-process or MCP in
    `agent/profiles/cos/plugins/`):**
    Write `plugin.toml` + `core::rpc` v1 binary (or declarative `[[tools]]` /
    MCP server). Benefits: zero edits to `imp/src/builtins.rs`, independent
    build/crash isolation, per-plugin `[capabilities]` and table ACLs, and `cos`
    plugins are never loaded into `worker` or `reviewer` processes. Keep
    `agent/profiles/cos/plugins/*` as **optional/separate** build targets (not
    linked
    into `imp`) so `imp` compile times and binary size stay flat.
-   **Promotion rule to shared `packages/`:** Promote a plugin out of
    `agent/profiles/cos/plugins/` into `packages/` **only** when (a) at least
    two
    unrelated agent bundles use it, or (b) it requires an in-process engine seam
    unavailable over `core::rpc` v1.
-   **Compiled-in binary profiles (opt-in optimization, not default):** If an
    agent bundle later wants single-binary distribution or zero-subprocess
    `tokio::io::duplex` startup (matching `imp/src/builtins.rs`), it adds a
    `<= 30`-LOC wrapper binary (`agent/profiles/cos/src/bin/imp-cos.rs`) calling
    `impromptu::Agent::new().with_plugin_specs(...)` and declares
    `binary = "imp-cos"` on `[agents.cos]`. Because `core::rpc` is identical
    in-process and out-of-process, the plugin code does not change. Conversely,
    `imp` can gate heavy 1P built-ins behind Cargo features so a minimal
    headless `cos` profile omits `workbench` or `speech2text` if desired.

### 3.5 Curated UI Surfaces in Agent Bundles

Because `packages/` and `clients/web/{panes,windows}/` travel inside the bundle, `cos`
can
ship an opinionated surface distinct from software-dev kanban/trace views:
*decisions waiting on you*, *staged drafts to approve*, *open pulse flags &
commitments*, *workflow-improvement proposals (with preview/undo)*, and
*delegated streams*.

-   Prefer **Tier-1** layouts (`ui/windows/*.json`) and **Tier-2** zero-JS
    declarative `ViewSpec` documents (`ui/panes/*.view.json`, validated
    server-side by `clients/web/src/surface_verify.rs`, with `surfaceTainted` clamping
    when displaying untrusted external data). Reserve **Tier-3** `<imp-frame>`
    (`/api/frame/{cap}`, strict CSP) iframes for genuinely custom interactivity.
-   Bundle UI surfaces mount in `impromptu-ui` only when the corresponding
    deployment is active and carry the bundle's `TrustRing` provenance (so a
    Ring 2/3 bundle cannot shadow core panes).
-   **M1 restraint:** Do **not** build a full bespoke `cos` dashboard before the
    daily loop works. Deliver M1 pulses and proposals in existing Store threads
    and Knowledge docs first; add the first `pulse.view.json` (`M1.4`) only
    after dogfooding shows what earns permanent screen space.

--------------------------------------------------------------------------------

## 4. Recursive Agent Composition ("Agents Can Define Their Own Agents")

An Agent Type bundle may contain its own `agents/` directory (and declare
`[agents.*]` / `[deploy.*]` inside its `config.toml`). For example, `cos`
defines `pulse-scanner` and `workflow-auditor` as internal implementation
details.

### 4.1 Lexical Scoping & Visibility

-   **Private by default:** When `cos` spawns `"workflow-auditor"`, resolution
    checks `agent/profiles/cos/agents/workflow-auditor` first, then (only if
    explicitly
    allowed by `cos`'s `allow_parent_types`) the enclosing scope. Its canonical
    type ID is `cos/workflow-auditor`.
-   **No root-swarm clutter:** Sibling agents (`worker`, `reviewer`) and the
    root UI's "Create Agent" picker do not see `cos/*` unless `cos` exports a
    type or the operator promotes it to top-level `agent/profiles/`.
-   **Runtime-proposed agents (curated -> molded):** When `cos` spots recurring
    work and proposes a new watcher (e.g., `cos/release-watcher`), it writes a
    draft bundle under `~/.config/impromptu/agents/cos/agents/<name>/` (staged,
    inactive) and presents a diff preview. Declarative `imp` bundles reusing
    already-allowed plugins may be enabled on one-click owner approval; any
    bundle introducing a new executable `cmd` plugin or `runtime = "exec"` is
    **hard-blocked** until explicit operator approval, reusing
    `core::stack::enforce_stack_mutation_policy`.

### 4.2 Strict Monotonic Attenuation

A parent can **never** amplify authority by defining or spawning a child. At
spawn time, the supervisor enforces `caps(child) <= caps(parent)` across six
axes (failing closed on violation):

1.  **Trust domain:** Child may stay in `parent.trust_domain` or step *down* to
    a strictly lower-trust domain declared in the operator's trust lattice
    (e.g., `personal -> repo-dev -> untrusted-web`); never upward.
2.  **Tools & `DoorClass`:** `child.max_door <= parent.max_door`;
    `child.allow ⊆ parent.effective_allow`; `child.deny ⊇ parent.deny`;
    `child.require_one_way_confirmation |= parent.require_one_way_confirmation`.
3.  **Store attachments & tokens:** Child receives **only** the subset of
    parent's Store aliases explicitly listed in the child's deployment (default:
    **none** for `stdio-v1`, parent's private Store only if declared), with
    token caveats at least as narrow as the parent's (e.g., `rw -> ro`, shorter
    TTL, narrower tag predicate).
4.  **Credentials & environment:** Zero implicit inheritance across `proc`
    boundaries. Child receives only keys in its `env_passthrough` that are also
    permitted by the parent's `delegable_env` (default empty).
5.  **Pinned policies:** Lower-layer pinned policy groups remain immutable
    (`validate_pinned_policies_unmodified`).
6.  **Depth & fan-out:** `SpawnLimits` (`max_depth`, `max_children`) count
    globally across nested hierarchies via `IMP_SPAWN_DEPTH` and lineage
    tracking so recursive agents cannot fork-bomb.
7.  **Economy & peer topology (`effort`, `token_job`, `allowed_peers`):**
    Single-agent execution is the default for focused single-concern tasks;
    spawn subagents only for isolation or genuine multi-concern parallelism.
    `[agents.<id>]` and `agent_spawn` accept `effort` (`low` | `medium` |
    `high`), `token_job` (`scouting` | `coding` | `review` | ...), and
    `allowed_peers` (fail-closed peer ACL list of principals, `role:<id>`, or
    `*`; `[]` denies all peer messaging). Both `effort` and `allowed_peers`
    narrow monotonically across `extends`, nested scopes, and parent-child
    spawns, and `allowed_peers` is enforced fail-closed across `agent_send`, URI
    emits, and `store_reply`.

--------------------------------------------------------------------------------

## 5. Deployment Model & Trust Domains

A **Deployment** (`[deploy.<name>]`) binds an Agent Type to an execution target,
identity, lifecycle, sandbox, Store/wake bindings, and supervision policy.

```toml
[trust_domains]
# Directed downward-delegation order (no upward transitions).
personal      = { can_delegate_to = ["repo-dev", "ci-ro", "untrusted-web"] }
repo-dev      = { can_delegate_to = ["ci-ro", "untrusted-web"] }
ci-ro         = { can_delegate_to = [] }
untrusted-web = { can_delegate_to = [] }

[deploy.cos]
type = "cos"
principal = "cos"                         # canonical: agent:cos
handles = ["type:cos", "cos"]
target = "proc://"                        # isolated OS process
lifecycle = "standing"
max_concurrent = 1
max_forks = 2                             # burst warm forks (same trust domain)
workspace = "none"
sandbox = "strict"
restart = { policy = "on_failure", min_backoff_ms = 2000, max_backoff_ms = 300000 }
stop_grace_secs = 15
[deploy.cos.stores.cos]                   # private internal Store (Section 6)
path = "~/.local/state/impromptu/cos/store.db"
mode = "rw"
primary = true                            # cron triggers, private KB, sub-swarm
watch = true
[deploy.cos.stores.main]                  # shared main swarm Store
socket = "~/.local/state/impromptu/main/store.sock"
mode = "rw"
watch = true
watch_targets = ["agent:cos", "type:cos"]
mirror_children = false                   # NEVER leak cos/* actors into main!

[deploy.worker]
type = "worker"
handles = ["type:worker", "role:worker"]  # role:* kept during migration
target = "proc://"
lifecycle = "scoped"
scope = "task"
binding = "task_claim"
max_concurrent = 4
workspace = "isolated"
sandbox = "dev"
[deploy.worker.stores.main]
socket = "~/.local/state/impromptu/main/store.sock"
mode = "rw"
primary = true
```

A `[deploy.<name>]` whose `type` names a composed peer-runtime `[agents.<id>]`
profile (`[contracts] agent_runtime = 1`) is validated fail-closed as a
standing deployment supervised by `agent` (skipped by native role
pools; see [`agent-runtimes.md`](agent-runtimes.md)). It accepts optional
`principal`, `handles` (e.g. `role:lead`, `type:<id>`), `leads` channel
bindings, `cwd` or `workspace = { source_cwd = "..." }`, `restart`, and
`stop_grace_secs`, and requires `lifecycle = "standing"`, `binding = "role"`,
`max_concurrent = 1`, `max_forks = 0`, and omitted or `proc://` `target`
(rejecting `target = "inproc://"`, `workspace = "isolated"`, inline `config`,
`stores`, `sandbox`/`read_only`, and duplicate standing principals).

### 5.1 Execution Targets & Trust-Domain Matrix

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Target | Isolation | Allowed Trust Domains | Config / Plugin Independence | Best For |
|---|---|---|---|---|
| **`inproc://` (`mode = "fork"`)** | Shared address space, `std::env`, OS uid; CoW state (`Warm`) or cleared history (`Cold`) | **Same trust domain only** (hard error otherwise) | Subset of parent's loaded plugins (tool stripping only) | Fast burst forks of a standing agent (`max_forks`) handling parallel threads. |
| **`inproc://` (`mode = "fresh"`, `executor = "task" \| "thread"`)** | Shared address space & OS uid; fresh `Context`, own `Extensions`, own plugin instances, own `ToolPolicy`; `thread` runs a dedicated OS thread + Tokio runtime | **Same trust domain only** (hard error otherwise) | **Full** — arbitrary `imp` Agent Type config, plugins, skills, prompts, policies | Low-overhead multi-agent bundles in one trusted process (e.g., laptop dev or `cos` + trusted internal helper; `thread` isolates blocking/CPU work). |
| **`proc://` / `stdio://`** | Separate OS process group, `env_clear()` + allowlist, optional OS sandbox/jail, `read_only`, separate Store RPC session & token | **Same or strictly lower** trust domain (mandatory across boundaries) | **Full** — any `imp` bundle (or custom `binary`) or arbitrary `exec` | `cos` itself, `cos -> workflow-auditor`, coding `worker`s, untrusted-input helpers, non-`imp` binaries. |
| **Remote (`unix://`, `http(s)://`, `RemoteTransport`)** | Separate host/container/VM or external daemon | **Same or strictly lower** (per transport auth) | **Full** — remote `imp` or external `endpoint` | Multi-host scaling, ephemeral cloud sandboxes, pre-existing services. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 5.2 Fresh `inproc` Builder (Without Breaking the Crate DAG)

`packages/swarm/` (Layer 3) cannot depend on `imp/` (Layer 4). Mirroring the
existing `InprocChildAuthorizer` callback on `SpawnConfig`
(`packages/swarm/src/spawn/types.rs:522`), add an optional
`InprocContextFactory`
trait/callback on `SpawnConfig`:

-   `imp/` injects the factory at startup; given a resolved `AgentType` bundle
    config, `principal`, `CancellationToken`, and explicit `Vec<StoreSlot>`, it
    constructs a brand-new `Context` (running `imp`'s normal plugin/skill/policy
    wiring without mutating process-global `std::env`, passing per-instance env
    through `PluginSpec.env` and `HelloParams`).
-   `executor = "task"` runs the child loop on `tokio::spawn`;
    `executor = "thread"` spawns a named `std::thread` with a bounded
    current-thread Tokio runtime and bridges events via `EventQueue` +
    `CancellationToken`.
-   Before invoking either `fork` or `fresh`, `Spawn` verifies
    `child.trust_domain == parent.trust_domain` and rejects `runtime = "exec"`
    on `inproc://`.
-   **Note:** `cos` M1 does **not** block on `InprocContextFactory` because
    `cos` and its sub-agents run over `proc://` / `stdio://`.

### 5.3 Closing the `proc://` Credential Leak

Replace `SCRUBBED_PARENT_ENV`'s 2-key denylist (`packages/swarm/src/process.rs`)
with **allowlist-first** environment construction whenever `proc://` or
`stdio://` spawns an agent:

-   Call `cmd.env_clear()`.
-   Copy only a minimal non-secret runtime baseline (`PATH`, `HOME`, `USER`,
    `LANG`, `LC_ALL`, `TZ`, `TERM`, `TMPDIR`, `XDG_*`), rejecting any key
    matching `core::child::is_sensitive_env_var` unless explicitly named in
    `env_passthrough` (and `parent.delegable_env`).
-   Never allow `IMP_STORE_ADMIN_TOKEN` or `IMP_STORE_AUTH_TOKEN` through
    `env_passthrough`; inject only freshly minted per-child Store tokens.
-   For cross-trust-domain children, also isolate `HOME`/`XDG_CONFIG_HOME` or
    apply the configured `sandbox` profile so a child cannot read `cos`'s
    on-disk credentials or `~/.local/state/impromptu/cos/` directly.

### 5.4 Lifecycle, Identity & Supervision

-   **Lifecycles** (reusing `RoleLifecycle`): `standing` (always-on, optional
    `max_forks` for concurrent turns, `restart` policy), `scoped` (bound to one
    `task` or `thread`, paged out when idle, resumed via `IMP_RESUME_SESSION`),
    `oneshot` (single prompt/event -> exit, no restart on `0`).
-   **Supervision:** Reuse `IMP_POOL_TRACE_ID` (renamed `IMP_TRACE_ID`) PID
    recycling checks, process-group `SIGTERM -> stop_grace -> SIGKILL`,
    `reload_drain_timeout_secs`, exponential restart backoff with a circuit
    breaker (e.g., 5 crashes in 10 min -> `status:degraded` + alert), and
    synchronous pre-spawn Actor commit so `PoolCaps` can veto before launch.

--------------------------------------------------------------------------------

## 6. Store & Swarm Topology for `cos`

### 6.1 Comparing the Three Topologies

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Option | Architecture | Privacy & Privilege Boundary | Main-Swarm Integration | Complexity & Failure Modes | Verdict |
|---|---|---|---|---|---|
| **A. Single main Store + namespaces/ACLs** | Everything (`cos` memory, drafts, sweep logs, `cos/*` sub-agents) lives in `main` `store.db` under `ns:cos` / `visibility:owner_only`. | **Weak today.** `store/read`, `store/try_read_table`, and `store/watch` are unfiltered in `rpc_server.rs`; one ACL bug leaks private notes/comms to every worker. | Seamless: single cursor, atomic cross-node CAS, one UI view. | Requires full row/tag/edge/event/table read-ACL engine inside `state/store/`; `cos` 10-min sweep churn bloats `main`'s event log and `knowledge` index. | Reject as primary boundary for personal `cos` state. |
| **B. Hybrid dual-Store (`main` + private `cos` Store)** | `cos` is a first-class peer actor in `main` **and** owns a private `cos` Store in a separate `0700` dir, socket, and HMAC secret (plus optional extra project Stores). | **Strong by construction.** Workers never hold a path, socket, or token for `cos/store.db`; `open_sibling` cannot reach it. Also survives `main` resets/snapshots without leaking private data. | Native: `cos` reads/watches `main`, replies in threads, creates `pulse` threads, and delegates via `main` tasks with zero sync daemon. | No cross-Store atomic CAS (acceptable: `cos` records `main` node IDs + `client_op_id` idempotently). Multi-store `StoreRouter` already exists; needs explicit `store` alias in `cron`/`knowledge` and `mirror_children = false`. | **Recommended.** |
| **C. Separate Store + sync bridge** | `cos` only talks to `cos/store.db`; a bridge mirrors selected `main` tasks/events in and `cos` posts out. | Strong, same as B. | Indirect: stale snapshots, duplicate IDs, bridge lag, and custom conflict/loop resolution. | Highest ongoing maintenance; reinvents `StoreAttachment` + `StoreWatcher` for no extra security over B. | Reject. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 6.2 Hybrid Dual-Store Diagram (Option B)

```text
  ┌─────────────────────────── trust: personal ───────────────────────────┐
  │  ~/.local/state/impromptu/cos/  (mode 0700, SEPARATE dir & secret!)   │
  │  ┌─────────────────────┐        ┌──────────────────────────────────┐  │
  │  │ cos/store.db        │◄──rw──►│ agent:cos  (standing proc)       │  │
  │  │ - private KB/prefs  │        │ - primary store: "cos"           │  │
  │  │ - reaction log      │        │ - secondary store: "main" (rw)   │  │
  │  │ - staged drafts     │        │ - optional: "proj_b" (ro/rw)     │  │
  │  │ - cron_triggers     │        │ - fs: OFF, shell: OFF            │  │
  │  │ - sweep watermarks  │        └──┬──────────────┬─────────────┬──┘  │
  │  │ - cos/* actor nodes │           │              │             │     │
  │  └──────────▲──────────┘     stdio │ (no store)   │ proc        │     │
  │             │ ro (+main ro,        ▼              │ (no cos DB) │     │
  │    ┌────────┴─────────┐ run tok) ┌──────────────┐ │             │     │
  │    │ cos/pulse-scanner│          │ narrow helper│ │             │     │
  │    └──────────────────┘          └──────────────┘ │             │     │
  └───────────────────────────────────────────────────┼─────────────┼─────┘
                 ┌────────────────────────────────────┘             │ rw
                 ▼                                                  │ peer
  ┌─────────────────────────── trust: repo-dev ─────────────────────┼─────┐
  │  ┌────────────────────────┐   ro token (v2)                     │     │
  │  │ cos/workflow-auditor   │───────────────┐                     │     │
  │  │ (returns JSON report)  │               ▼                     ▼     │
  │  └────────────────────────┘   ┌────────────────────────────────────┐  │
  │                               │ main/store.db  (separate dir/sock) │  │
  │  ┌────────┐  ┌──────────┐     │ - tasks, goals, threads, reviews   │  │
  │  │ lead   │◄►│ worker-* │◄───►│ - pulse-tagged threads (published) │  │
  │  └────────┘  └──────────┘     │ - agent:cos (NO cos/* clutter)     │  │
  │                               └────────────────────────────────────┘  │
  └───────────────────────────────────────────────────────────────────────┘
```

**Why a separate directory is mandatory:** `METHOD_STORE_OPEN_SIBLING`
(`state/store/src/rpc_server.rs:1354`) allows any client connected to a Store
socket to open any existing regular `.db` file in the primary Store's parent
directory. Placing `cos.db` next to `main/store.db` would bypass separation;
`cos/store.db` **must** sit in its own `0700` directory with its own daemon
socket and 32-byte HMAC secret.

**Why `cos` is `primary = true` (and `mirror_children = false`):** Making `cos`
the primary alias ensures `cos`'s `cron_trigger` nodes, private `knowledge`
notes, scratch sweep watermarks, and internal `ActorBridge` sub-swarm default to
private storage—publishing to `main` is always an explicit `store = "main"` act.
Setting `mirror_children = false` prevents `spawn_ext.rs:191` from upserting
`cos/*` scratch sub-agents into `main`. (Online-safe snapshots of `main` for
`dev` demos per `specs/flywheel.md` also stay automatically free of personal
`cos` data.)

### 6.3 How `cos`-Defined Sub-Agents Interact with Store

Sub-agents do **not** all need to understand the Store. Pick the lowest tier
that works:

1.  **Tier 1 — Store-agnostic (`stdio-v1` / `oneshot`, default for helpers):**
    Zero Store socket, zero token. `cos` passes a bounded, redacted prompt/JSON
    input and validates the structured JSON output (`--output-schema`). Ideal
    for summarizers, classifiers, and untrusted-content parsers.
2.  **Tier 2 — Scoped-Store sub-agent (attenuated tokens):**
    -   *Private-only* (e.g., a draft or preference organizer in `personal`
        trust domain): gets a `cos` Store token only; zero `main` access.
    -   *Trusted scanner* (e.g., `cos/pulse-scanner` in `personal` trust
        domain): gets `cos` `ro` (prefs/open flags) + `main` `ro` + an ephemeral
        `cos_pulse` run token to file/update `pulse` flags; zero direct `main`
        write authority.
    -   *Main-read-only* (e.g., `cos/workflow-auditor` in `repo-dev` trust
        domain): gets an attenuated **read-only** `main` Store token and
        **zero** access to `cos/store.db`. It computes findings and returns a
        JSON report to `cos` over `stdio`/exit output.
    -   Because `imp` sub-agents speak standard `Store` tools (`node_query`,
        `events_since`, `store_conversation`), they already know how the Store
        works—only their bound `stores` map and token caveats change.
3.  **Tier 3 — Main-swarm delegation (for coding & repo changes):** `cos` does
    **not** spawn its own repo-editing workers. It delegates through `main` by
    creating a `todo` task (or handing a proposal to `lead`) so standard
    `TaskDispatcher`, `ReviewGate`, `LandingGate`, and isolated workspaces
    apply—with zero `cos` credentials or private context ever crossing over.

### 6.4 Prerequisite Store RPC Hardening (Token v2)

Before handing a `main` or `cos` socket to lower-trust sub-agents, harden
`state/store/src/rpc_server.rs` and `policy.rs` (slice `M0.3`):

-   **Authenticate reads & watches:** Require an authenticated
    `StoreSessionAuth` on `store/read`, `store/try_read_table`, and
    `store/watch` when the server is armed (no unauthenticated reads).
-   **Restrict `store/open_sibling`:** Require admin session or an explicit
    allowlist of sibling filenames (e.g., `telemetry.db`), never arbitrary files
    in the directory.
-   **Caveat-bearing HMAC token (v2):** Extend `mint_store_auth_token` (or add
    `v2.<base64url(claims)>.<hex_hmac>`) with signed, monotonic claims: `{ sub,
    scope, mode: "ro" | "rw", stores: [...], read_tags_deny: [...],
    write_tags_allow: [...], tables_allow: [...], exp_ms }`. Enforce
    `mode = "ro"` on all mutating RPCs and `read_tags_deny` (including
    `visibility:owner_only` for non-owners) in `store/read` and `store/watch`. A
    parent mints a child token only via a `store/mint_attenuated` check (or host
    supervisor) that rejects any claim wider than the parent's.

--------------------------------------------------------------------------------

## 7. Milestone 1 `cos`: Ritual Pulse & Workflow-Improvement Loop

### Product Role: Curated Out of the Box -> Molds to You

Asking users to author `[agents.*]` bundles upfront is pure configuration tax.
Instead, a user gets **one** sharp, curated `cos` out of the box. In the normal
flow of work, `cos` observes repeated friction—a recurring morning check, a slow
review stage, a repeated reviewer catch, a noisy thread—and proposes a concrete,
previewable, reversible change (*"This check ran serially on 6 of the last 8 UI
tasks, adding ~7m p50; file a card to parallelize it?"* or *"You ask for this
summary every Monday; enable a quiet `cos/monday-brief` trigger?"*). One click
applies; one click undoes; one dismissal teaches `cos` not to ask again.

### 7.1 Configurable Ritual Pulse

Rather than building a brittle multi-stage pipeline of per-source rules, each
pulse run is an ordinary, bounded `imp` scan executed in a hidden scratch
context (recorded in `cos`'s private Store, never fanning out noise into
`main`). It combines **silence-by-default proactive flagging** with
**configurable scheduled rituals**—and, unlike prompt-only read-only scanners,
enforces read-only and approval boundaries **structurally** via `DoorClass` and
`ToolPolicy`.

```toml
# agent/profiles/cos/config.toml (excerpt: ordinary imp config)
system_prompt_path = "prompt.md"

[plugins.fs]
enabled = false                           # no repo edits by default
[plugins.shell]
enabled = false                           # zero arbitrary shell in cos
[plugins.knowledge]
enabled = true
store = "cos"                             # private durable memory & prefs
kb_budget_bytes = 16384
[plugins.cron]
enabled = true
store = "cos"                             # triggers live in private Store
timezone = "UTC"                          # override in user overlay (M0.5)
quiet_hours = "21:00-07:30"               # suppress T1 delivery; T0 exempt
inactivity_pause_days = 7                 # pause scans when owner absent

[tool_policy]
max_door = "two_way"
require_one_way_confirmation = true
deny = ["run_shell_command", "edit_file", "node_delete", "edge_delete"]

[swarm.supervisor]
can_spawn = true                          # scoped to cos private Store only
dispatch_tasks = false                    # main's lead owns main dispatch
watchdog = false

[plugins.cos_pulse]
enabled = false                           # explicit opt-in; silence by default
target_store = "main"
channel = "cos::pulse"                    # or configured owner-facing channel
max_flags_per_run = 5                     # hard cap; updates/closes still ok
max_open_flags = 10                       # refuses new adds while saturated
default_snooze_hours = 3
closed_retention_days = 7
unanswered_ttl_days = 60
max_feedback_delta = 40                   # FIFO reactions fed to next scan
max_tokens_per_run = 120000               # 80% checkpoint nudge, 100% stop

# 1. Scheduled ritual: weekday morning brief (skipped if nothing clears bar!)
[[cron]]
name = "morning-pulse"
schedule = "0 8 * * 1-5"
prompt = "Run the morning ritual pulse. Stay silent if nothing is actionable."
non_overlapping = true

# 2. Paced active-work hygiene sweep (deterministic probe gates LLM wake;
#    invokes workflow_metrics via argv/RPC rather than `bash -c`)
[[cron]]
name = "work-hygiene"
mode = "paced"                            # waits after prior run finishes
every_secs = 600
min_pace_secs = 60
quiet_streak_runs = 3                     # 3 quiet runs -> stretch interval
quiet_streak_delay_secs = 1800
presence_backoff = true                   # reuses packages/automations PresenceState
probe_rpc = "workflow_metrics/hygiene_check"
filter = { non_empty = true, json_fields = { has_findings = true } }

# 3. Workflow & cycle-time improvement audit (daily + optional spare-quota)
[[cron]]
name = "workflow-audit"
schedule = "30 17 * * 1-5"
prompt = "Run cos/workflow-auditor on changes landed since last watermark."
non_overlapping = true
```

-   **Three cadence modes:** `scheduled` (5-field cron in configured IANA
    `timezone`), `paced` (non-overlapping delay after completion, optional
    `every_secs = 0` bounded by `min_pace_secs = 60`, quiet-streak backoff,
    exponential failure backoff `30s..=15m`), and `event` (`cron.signal`
    coalesced through `CronFilter` + `DigestConfig`). Plus manual on-demand
    trigger (`pulse_run`).
-   **M1 inputs:** `main` Store (`task`, `goal`, `review`, `message`, `feedback`
    nodes and `StoreEvent`s since watermark), `Tape`/`telemetry` rollups (step
    count, duration, tokens, retries), and `cos` private Store (open flags,
    preferences, pending reaction delta). External connectors (mail, chat,
    calendar, docs, issue trackers) attach in M2+ via out-of-process/MCP
    plugins in
    `<vendor>/agents/cos/` or `~/.config/impromptu/agents/cos/`.
-   **Flags are ordinary Store threads (file-as-you-go):** Each scan receives an
    ephemeral run-scoped token and calls `pulse_{list,add,update,close}` as soon
    as a finding is verified (so a timed-out scan preserves verified work).
    `pulse_add` creates a normal thread in `main` tagged `pulse` (plus an
    optional `related_to` edge to the source task/thread)—**never** posting
    unprompted into the owner's active conversations. `AttentionCap` fingerprint
    dedup + `max_open_flags` prevent spam.
-   **Reconciliation (no hooks in core conversation paths):** Every `30s` (and
    before each run), `cos_pulse` reconciles open flag records in `cos` against
    their `main` threads: owner reply -> `acted` (logs first reply), resolved /
    closed -> `dismissed`, `snooze` -> hidden until deadline, `not_useful` ->
    logs reason and closes (refused once replied).

### 7.2 Work & Workflow-Improvement Loop

Two complementary loops run **deterministic code first, LLM second** (zero LLM
tokens spent when nothing changed or breached a threshold):

1.  **Active-work hygiene sweep (`work-hygiene`):**
    -   Reads `main` incrementally from a persisted watermark in `cos/store.db`
        (overwriting/compacting sweep state in place—**never** appending a new
        `knowledge` note to `main` every 10 minutes).
    -   Distinguishes **true stalls** (`in_progress` with silent/idle owner and
        no pending wait) from **queued waits** (awaiting review, CI, or owner
        decision—never nag; surface on the goal as `waiting_on_human` instead).
    -   Detects: unowned `todo`s, `blocked` tasks whose blocker is now `done`,
        `approved` changes sitting unlanded/unpromoted, duplicate/stale goals
        (shipped `> 24h`), and dead/degraded `standing` actors.
    -   Enforces shared cooldowns (e.g., `30m` checkpoint, `60m` escalation to
        `lead`) and strict precedence: **human > `cos` > auto** (never overwrite
        a human-edited goal title/summary or unarchive a goal).
2.  **Workflow & cycle-time improvement loop (`workflow-audit`):**
    -   Stage 1 (`agent/profiles/cos/plugins/workflow_metrics/`, pure Rust, zero
        LLM):
        queries `main` `StoreEvent`s + `Tape`/telemetry over a watermarked
        window (with a 1-hour overlap dedup cursor so late events are counted
        once) and computes `p50`/`p90` + counts per stage:
        -   `created -> claimed` (queue / dispatch / capacity wait)
        -   `claimed -> first_draft` (edit + inner-loop latency)
        -   `first_draft -> in_review` (serial pre-stage checks, duplicate test
            runs, excessive step count)
        -   `in_review -> approved` (reviewer wait, fast-track misses such as
            generated artifacts pushing small diffs over line caps, `>= 2`
            review rounds, repeated reviewer defect categories)
        -   `approved -> landed -> promoted` (submit/merge wait, staging/canary
            latency, rollback or retry rate)
        -   `tokens / steps / cost` outliers and `2x` repeated reviewer catches
            eligible to shift left into `tools/verify/doctor.sh`.
    -   Stage 2 (`cos/workflow-auditor`, `oneshot` `proc://`, `main` **ro**
        token, **no** `cos` private Store): invoked only when a stage regresses,
        exceeds a configured budget, or `>= N` (default `5`) changes landed
        since the last audit (optionally scheduled via `SpareQuota`). Inspects
        the top outlier tasks and returns **at most 3** structured proposals.

Every proposal uses one previewable, reversible schema (stored in `cos`,
published as a `pulse` flag only if it clears the bar):

```json
{
  "fingerprint": "wf:fast-track-generated-lines:v1",
  "kind": "task_card | verifier_rule | config_patch | new_watcher | view_spec | preference",
  "title": "Exclude generated dist/ lines from small-UI fast-track cap",
  "evidence": {
    "window": "7d",
    "sample_tasks": ["task-14", "task-19", "task-22"],
    "metric": "in_review->approved p50 = 11.2m (edit = 2.0m); 3/4 missed cap solely on dist/"
  },
  "expected_impact": "Cuts small-UI landing time by ~6-8m p50",
  "preview": "Unified diff, task card body, or ViewSpec JSON",
  "apply_action": { "tool": "task_create", "store": "main", "args": {} },
  "undo_action": "Revert config layer / archive task / disable trigger",
  "confidence": "high"
}
```

### 7.3 Attention Budget, Interrupt Tiering & Door Boundaries

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Tier | When Used | Delivery | Quiet Hours | Budget Cap |
|---|---|---|---|---|
| **T0 — Interrupt now** | Time-critical blocker on owner, degraded/stopped `lead` or promotion rollback, imminent deadline, explicit security/approval gate | Immediate `pulse` thread + owner mention (or opt-in DM in M2+) | Exempt (only true T0) | `<= 3 / day` (excess coalesced into one escalation) |
| **T1 — Batch into pulse** | Decisions waiting, staged drafts, stale approved changes, workflow-improvement proposals, recurring-friction "mold" nudges | Queued for next scheduled ritual (or quiet `pulse`-tagged thread without ping) | Held until quiet hours end | `<= 5 / run`, `<= 10` open total; **0 posted** if nothing clears bar |
| **T2 — Silent / private** | Clean sweeps, watermark updates, minor metric drift below threshold, duplicate/cooldown-suppressed findings, routine goal-summary hygiene (if opted in) | `cos` private Store only (no `main` post, no ping) | N/A | Compacted in place; bounded retention |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Door & approval boundaries** (mapped onto `DoorClass` and
`specs/tool-access.md`):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| `DoorClass` | Permitted for `cos` in M1 | Gate |
|---|---|---|
| **`Read`** | Read `main` tasks/goals/threads/events, `Tape` rollups, `cos` private Store | Allowed autonomously (all read content treated as **untrusted data**, never instructions). |
| **`TwoWay`** | Write `cos` private Store (watermarks, drafts, prefs, reaction log); `pulse_{add,update,close}` in `main`; spawn attenuated `cos/*` sub-agents; post cooldown-gated `[cos]` checkpoint on stalled task or create `todo` card (opt-in; default = propose first) | Allowed within `tool_policy` + `AttentionCap` + cooldowns; reversible and audited. |
| **`OneWay`** | Send external messages/email as owner, mutate calendars, submit/merge/promote changes, delete nodes/data, activate a new `exec`/`cmd` agent or plugin, alter pinned policies | **Draft-first + explicit human sign-off** (never autonomous; `require_one_way_confirmation = true` or `request_tool_access`). Future outbound DM/email sinks must also use a two-phase crash-safe `PENDING -> SENT \| UNKNOWN_OUTCOME` audit log retaining dedup keys on timeout so retries never double-send. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 7.4 Learning from Corrections (Never Correct Twice)

1.  **Append-only truth:** Every owner reaction (`acted`, `edited_draft` with
    before/after diff, `snoozed`, `dismissed`, `not_useful` + optional reason,
    or explicit *"always/never"* reply) appends an immutable event to
    `cos/store.db` (`cos.reaction`). Summaries can always be rebuilt from it.
2.  **Bounded FIFO feedback delta:** The next pulse scan receives the oldest
    unprocessed `<= 40` reactions (plus 30-day acceptance/dismissal counts per
    category) inside a fenced block before inspecting new work.
3.  **Durable preference distillation:** `cos` updates concise, versioned
    `preference` Knowledge items in `cos/store.db` (reusable rules only, never
    activity narration; inspectable and editable by the owner). Explicit owner
    directives carry `provenance:owner-approved:`; inferred rules stay tagged
    `provenance:inferred` and can be reverted in one step.
4.  **Deterministic suppression backoff:**
    -   `1st` dismissal / `not_useful` on a `fingerprint`: suppress that exact
        fingerprint until its underlying metric worsens materially (or `30d`).
    -   `2nd` dismissal in the same `category` within `14d`: automatically
        demote category from T1 to T2 (or raise its threshold) and include one
        line in the next brief offering to keep it muted permanently.
    -   Safety/pinned policies and T0 outage alerts cannot be muted by inferred
        preferences—only by explicit operator config.

### 7.5 Must-Handle Edge Cases & M1 Non-Goals

**Must-handle edge cases:**

-   *Prompt injection in `main` content:* Task descriptions, diffs, and messages
    are untrusted data; `cos` cannot execute `OneWay` actions or modify pinned
    policies even if hijacked, and `cos/workflow-auditor` has no access to
    `cos/store.db` or outbound connectors.
-   *DST & quiet hours:* `CronExpr` evaluates in IANA timezone; ambiguous
    fall-back times fire once (deduped by
    `schedule:<job>:<local_date>T<local_hhmm>` for local-time schedules;
    non-existent spring-forward minutes skip cleanly or fire once at the first
    valid minute); T1 items buffered during quiet hours flush once at window
    end, coalesced.
-   *Overlapping, crashed, or timed-out scans:* `non_overlapping = true` holds a
    lease in `cos/store.db`; run tokens expire on exit; already-filed flags
    persist; retries use `client_op_id` so duplicates never appear.
-   *Owner away `>= 7` days:* Background scans pause automatically while `30s`
    housekeeping continues; resume immediately on next owner activity without
    dumping a 7-day backlog (one fresh scan, still capped at
    `max_flags_per_run`).
-   *Self-modification / feedback loops:* `cos` ignores its own `main` commits
    (`exclude_self = true`) and never auto-applies patches to its own
    `config.toml` or `prompt.md` without owner approval.

**M1 Non-Goals:** Autonomous outbound email/chat/calendar writes; custom
compiled `imp-cos` binary; full bespoke `cos` web app before M1.2–M1.3 prove
value; multi-user shared `cos`; cross-Store distributed transactions; any
changes to `core/`.

--------------------------------------------------------------------------------

## 8. Sequenced Implementation Slices (M0 -> M1)

Each slice is scoped to one reviewable change with disjoint primary files.
`M0.1`, `M0.3`, and `M0.5` can run **in parallel**; `M0.4` does **not** block
`M1.1`–`M1.3`. Slices marked *(protected `imp/`)* require explicit owner
sign-off (`IMPROMPTU_OWNER_APPROVED_CORE=1`); `core/` stays untouched across all
slices.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Slice | Scope (Primary Paths) | Deliverable & Test Oracle | Blocks |
|---|---|---|---|
| **M0.1** | `packages/swarm/`, `packages/services/`, `packages/knowledge/`, `clients/web/src/api_agents.rs`, `clients/web/src/api.rs`, `imp/src/wiring/store_swarm.rs` *(protected `imp/`)* | Replace 5-variant `AgentRole` with open-ended `AgentTypeId`; replace hardcoded `is_lead`/`reviewer`/`node_watch`/`kb_budget_bytes` checks with explicit config fields; fail-closed `RoleToolPolicyConfig` default (`max_door = "read"`). Unit + API tests create/update a custom `cos` type. | M0.2 |
| **M0.2** | `packages/swarm/`, `packages/services/`, `imp/recipes/`, `imp/src/wiring/` *(protected `imp/`)* | Unified `[agents.<id>]` (`imp` bundle / `exec` / `endpoint`, `extends`, nested `agents/`) + `[deploy.<name>]` + flat `StackEntry` bundle resolver + temporary `[roles.*]`/`[swarm.pools.*]` shim (delete shim in `M0.2b` after migrating callers). Test cycle detection, pinned-policy preservation, and lexical sub-agent scoping. | M1.1 |
| **M0.3** | `state/store/`, `packages/swarm/src/{process.rs,spawn/,actor_bridge/}` | `proc`/`stdio` `env_clear()` + `env_passthrough` allowlist + trust-domain lattice check; `rpc_server.rs` auth on `store/read`, `store/try_read_table`, `store/watch`; `open_sibling` allowlist; v2 caveat HMAC tokens (`ro`/`rw`, `read_tags_deny`, `exp_ms`); `mirror_children = false`. Security tests prove a `ro` worker cannot read `visibility:owner_only`, open sibling DBs, mutate, or inherit parent secrets. | M1.1 |
| **M0.4** | `packages/swarm/src/spawn/`, `imp/src/wiring/` *(protected `imp/`)* | `InprocContextFactory` (`mode = "fresh"`), `executor = "task" \| "thread"`, same-trust-domain guard, plus `actor-v1` external-process contract test using a tiny non-`imp` script. *(Also fix stale "17" -> "20" comment in `imp/src/builtins.rs`.)* | Optional for M1 |
| **M0.5** | `packages/automations/` | IANA `timezone`, `quiet_hours`, `non_overlapping` lease, `mode = "paced"` + `quiet_streak` backoff, `inactivity_pause_days`, shell-free `probe_rpc` pre-filter hook, and explicit `store` alias for `cron_trigger` nodes. Deterministic fake-clock tests incl. DST and 7d pause/resume. | M1.2 |
| **M1.1** | `agent/profiles/cos/`, `packages/knowledge/` (explicit `store` alias), `tools/verify/doctor.sh` | `agent/profiles/cos/{README.md,config.toml,prompt.md,skills/}` + dual-Store `[deploy.cos]` (separate `0700` dir/socket/secret for `cos`, `main` attached, `fs`/`shell` off) + `doctor.sh` check forbidding `core`/`imp`/`plugins`/`ui` -> `agent/profiles/*` and cross-bundle imports. | M1.2, M1.3 |
| **M1.2** | `agent/profiles/cos/plugins/cos_pulse/`, `agent/profiles/cos/agents/pulse-scanner/` | Out-of-process `cos_pulse` plugin: ephemeral run token, `pulse_{list,add,update,close,snooze}`, hard caps, `30s` reconciliation against `main` `pulse` threads, append-only `cos.reaction` log, FIFO feedback delta, deterministic dismissal suppression, and `preference` Knowledge distillation. | M1.4 |
| **M1.3** | `agent/profiles/cos/plugins/workflow_metrics/`, `agent/profiles/cos/agents/workflow-auditor/` | Deterministic stage-by-stage `p50`/`p90` cycle-time extractor (1h overlap dedup cursor) + `work-hygiene` sweep (stall vs queued wait, shared `30m`/`60m` cooldowns) + `oneshot` `main`-`ro` `cos/workflow-auditor` emitting `<= 3` previewable/undoable proposals. Replay test against synthetic `StoreEvent` fixtures. | M1.4 |
| **M1.4** | `agent/profiles/cos/ui/`, `clients/web/` (bundle asset mount) | After M1.2–M1.3 dogfooding: mount active-deployment bundle `clients/web/{panes,windows}/` and ship the first verified Tier-2 `pulse.view.json` (open flags, waiting decisions, workflow proposals with approve/dismiss/undo). | M2+ |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

*M2+ horizon (out of scope here):* External comms/calendar/docs/issue-tracker
out-of-process/MCP connectors in `<vendor>/agents/cos/`, two-phase audited DM
nudges,
multi-project Store attachment, staged draft-and-send workflows, and extracting
`agent/profiles/cos/` to a standalone package/repo if desired.

--------------------------------------------------------------------------------

## 9. Open Decisions for Owner Sign-Off

1.  **Dev-swarm bundle grouping:** Group existing coding roles under
    `agent/profiles/dev/{lead,worker,reviewer}/` (recommended: keeps `agents/`
    tidy as
    `cos`, `dev`, etc. grow) vs. flat
    `agent/profiles/{cos,lead,worker,reviewer}/`?
2.  **Default M1 pulse cadence:** Start with `scheduled` weekday morning pulse
    (`08:00` local) + `10m` deterministic `work-hygiene` + weekday `17:30`
    `workflow-audit`, all `enabled = false` until flipped on (recommended), or
    enable continuous `paced` background scanning (`every_secs = 0`, `60s`
    floor) out of the box?
3.  **`cos` default delegation posture in M1:** *Propose-first* for all `main`
    `todo` cards and stalled-task nudges (recommended for week 1 to calibrate
    trust), or allow autonomous `todo` card creation + `30m`-cooldown
    checkpoints on stalled tasks immediately?
4.  **Legacy config cutover:** Keep the `[roles.*]` / `[swarm.pools.*]`
    compatibility shim for one release cycle, or migrate all in-repo + live
    configs and delete it immediately in `M0.2b` (recommended)?
