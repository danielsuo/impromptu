---
title: Chief of Staff Agent (cos)
status: active
summary: Landed Chief of Staff bundle, policy baseline, and remaining WIP.
updated: 2026-12-29
---

# Chief of Staff (`cos`)

Living specification for `cos`, Impromptu's opt-in Chief of Staff agent bundle
(`agent/profiles/cos/AGENT.md`) and six-slot protocol package (`packages/cos/`,
`protocol:cos@1`, `default_enabled = false`). `cos` acts as a quiet coordinator
and executive attention partner: it synthesizes active work and commitments,
surfaces concise delta-only briefs, runs bounded event-driven loops, stages
drafts for human approval, and protects the user's attention.

Status: **Active (phase `C0` landed; `C1`–`C4` in progress).** This spec uses
`status: active` ("Approved and currently in progress" in
[`README.md`](README.md); see [`agent-docs.md`](agent-docs.md) §3). `cos` adds
zero `core/` LOC, zero sibling crate dependencies (`l2_sibling_dep_edges = 0`),
and zero new top-level ontology concepts outside **Actors**, **Scoped State**,
and **Protocols**.

Pair with `agent/profiles/cos/AGENT.md`, `packages/cos/protocol/PROTOCOL.md`,
[`agent-types.md`](agent-types.md), [`brief.md`](brief.md),
[`packages.md`](packages.md), [`swarm-and-pm.md`](swarm-and-pm.md),
[`tasks.md`](tasks.md), [`tool-access.md`](tool-access.md), and
[`agent-docs.md`](agent-docs.md).

## 1. Role & Related Contracts

Whereas `lead` executes and dispatches incoming requests right away, `cos` stays
in the coordinator seat: it looks across active work, filters down to what
changed or needs a human decision, proposes bounded fixes, and delegates code
edits or deep investigations instead of running them inline. Unlike
`packages/tasks` (an acyclic project execution DAG), `packages/cos` tracks human
attention, recurring or episodic reducible loops, listening triggers, open
commitments, and staged drafts.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Concern | Canonical home |
|---|---|
| Runtime identity, mandate, optional capabilities, and 4-part operating loop | `agent/profiles/cos/AGENT.md` |
| Opt-in protocol package, `cos.*` schemas, strict policy overlay, and `cos.toml` validator | `packages/cos/` (`package.toml`, `protocol/PROTOCOL.md`, `protocol/policy.overlay.json`, `state/schemas/*.schema.json`, `skill/cos/SKILL.md`) |
| Generic `[agents.<id>]` / `[deploy.<name>]` schema, bundle resolution, `extends`, and trust domains | [`agent-types.md`](agent-types.md) |
| Brief front-page projection contract and post-W5 status | [`brief.md`](brief.md) |
| Six-slot `package.toml` manifest, trust rings, and strict overlay rules | [`packages.md`](packages.md) |
| Unified recursive `task` model, provenance, and `waiting:<target>` contracts | [`tasks.md`](tasks.md) |
| `DoorClass` risk tiers, non-delegable Tier 3 ceiling, and dynamic Access-on-Demand | [`tool-access.md`](tool-access.md) |
| `AGENT.md` doc tier, memory hydration profiles, and provisional 30-day TTL policy | [`agent-docs.md`](agent-docs.md) |
| Demo isolation, scrubbed `Store` snapshots, and continuous maintenance lanes | [`flywheel.md`](flywheel.md) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Evolution since the initial RFC:**

1.  `agent/profiles/cos/` remains a single `AGENT.md` file (no bundled
    `config.toml` or
    default-on `[deploy.cos]`).
2.  The standalone `impromptu_pulse` crate was removed (and the former
    `PULSE_COLLECT_REVIEW_DEFECTS` contributor is gone). Signal aggregation is
    replaced by emitted `StoreEvent` triggers observed by `packages/cos`
    (retiring legacy orphaned pulse pull shims in `C1`).
3.  OSS crates moved from `plugins/*` to `packages/*` in W5, and `clients/web/` was
    reduced to a bare host shell (removing `clients/web/src/api_agents.rs` and
    `clients/web/src/brief_rpc.rs`; see [`brief.md`](brief.md)).

## 2. Landed (Current Baseline, Post-`C0`)

Every item below reflects verified in-repo files and separates shipped seams
from what remains in `C1`–`C4`.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Area | Landed in-repo | Still missing (`C1`–`C4`) |
|---|---|---|
| **`packages/cos/` (`C0`)** | Opt-in package (`namespace = "cos"`, `default_enabled = false`, `impromptu_core` only in `[dependencies]`, `0` sibling crate deps): `package.toml`, `protocol/PROTOCOL.md`, `protocol/policy.overlay.json`, 6 bounded `state/schemas/*.schema.json` (`loop_def`, `trigger_def`, `loop_run`, `commitment`, `draft`, `event`) plus generated `ui/types.gen.d.ts`, `skill/cos/SKILL.md`, `verifiers/verify.sh`, and pure `cos.toml` parser + reducible-graph dominator validator (`src/{lib,manifest,graph}.rs`). | Catalog reconciler, `cos_*` runtime tables, and `CosTriggerEnvelope` ingress (`C1`); `CosProtocol` coordinator & single multiplexed pump (`C2`); `[slots.ui]` Tier-1 `cos.view.json` + interactive cockpit (`C3`); dynamic `contract:cos_contributor@1` RPC (`C4`). |
| **Policy overlay & Inbox (`C0`)** | `packages/cos/protocol/policy.overlay.json` passes `apply_bundle_overlay_strict` (`state/store/src/policy/model.rs`): pins all 6 dotted `cos.*` node kinds with `id_prefix` + `id_regex` (including `cos.draft` -> `cos:draft:`), 6 dotted `cos.*` edge kinds, `node_kind_rules["cos.draft"]` and `node_id_prefix_rules["cos:draft:"]` (`sender_and_assignee_only: true`, `assignee_field: "approver_principal"`), `reject_provenance: ["untrusted_data"]` on `cos.{loop_def,trigger_def,loop_binding,commitment,draft}`, `human_only_fields`, `immutable_fields_for_non_human`, `monotonic_max_fields` and non-regressing `monotonic_min_enum` on `cos.loop_run.hwm_trust_class`, and the 8-state `cos.loop_run` `status:` machine. `packages/services/src/inbox.rs` registers `"cos.draft"` and `"cos.loop_run"` in `INBOX_SUBJECT_NODE_KINDS`. | Wiring `PauseForHuman` -> `cos.draft` + `inbox` -> `agent_command` + `verify_one_way_approval` (`state/store/src/command_approval.rs`) in `C2`; Store-enforced per-Scope `paused`, `ScopeBudget`, and `IfcLabel` / `ac.reclassify` integration in `C3`. |
| **Bundle & opt-in loading** | `agent/profiles/cos/AGENT.md` (4-part operating loop). `imp/recipes/store_swarm.toml` declares `[agents.cos]` (`bundle = "../../agent/profiles/cos"`, `trust_domain = "personal"`). `packages/swarm/src/{agent_bundle,agent_types}.rs` load `AGENT.md` and operator overlays (wired in `imp/src/wiring/store_swarm.rs`, tested in `packages/swarm/tests/agent_types_test.rs` and `imp/src/wiring/tests.rs`). `packages/swarm/src/actors.rs` provides `collect_registered_agent_types`, `packages/swarm/ui/agent_crud.ts` populates the Agents modal, and `packages/swarm/src/fast_track.rs` excludes `AGENT.md`, `agents/`, and `agent/profiles/` from review fast-track. | No `[deploy.cos]` entry in `imp/recipes/store_swarm.toml` (no standing instance starts by default). Runtime wiring does not yet enforce `mirror_children` or `[trust_domains]`. |
| **Policy & authority (`packages/services/`, `packages/swarm/`)** | `RoleToolPolicyConfig::fail_closed_default` (`packages/services/src/policy/config.rs`) and `ToolPolicy::resolve_for_role` (`packages/services/src/policy/mod.rs`) give `cos` a fail-closed read-only ceiling (`max_door = "read"`, `deny = ["run_shell_command"]`, `require_one_way_confirmation = true`). `packages/services/src/tool_access_aod.rs` provides `request_tool_access`, `can_self_serve` (`packages/services/src/elevations.rs`) defaults to `false`, and `SupervisorConfig` (`packages/swarm/src/spawn/types.rs`) defaults to all-disabled. | Checked-in scoped reversible `[agents.cos.tool_policy]` preset for a standing `cos`; runtime `OnBehalfOf` approval broker and `auto_schema_bounded` enforcement (`C2`–`C3`). |
| **`packages/knowledge/`** | Versioned `Store` artifacts with CAS revisions, `KB_BUDGET_DEFAULT_BYTES` (`8192`, `packages/knowledge/src/memory.rs`), `provenance:owner-approved:`, `permanent`, 30-day provisional TTL, and `visibility:owner_only` (`packages/knowledge/src/index.rs`). | `cos_reactions` suppression log and `kb:proposed` -> human `endorse` preference learning (`C3`). |
| **`packages/automations/`** | 5-field UTC evaluator (`schedule.rs`), `CronFilter` (`filter.rs`), `DigestConfig` (`digest.rs`), 7-variant `ListenerKind` (`contract.rs`), fenced `CronSlotLease` (`lease:cron:<trigger_id>:<slot_ms>`, `packages/automations/src/lib.rs`), and `cmd` suppression on non-personal Stores (`packages/automations/src/runner.rs`). | Opt-in `emit_to_store: bool` (`CommitOp::EmitEvent` for `cron.tick` and `cron/signal_ingest`) and `quota_reset` `source_kind` alignment (`C1`); IANA `timezone` and `quiet_hours` (`C4`). `cmd` still executes via `bash -c` on `StoreProfile::Personal`. |
| **`packages/swarm/` & `packages/tasks/`** | `AttentionCap` (`packages/swarm/src/attention_cap.rs`), `SpareQuota` (`packages/swarm/src/spare_quota.rs`), durable `waiting:*` and `wait.{opened,resolved}` (`packages/swarm/src/waiting.rs`), `/?view=brief` UI (`packages/swarm/ui/brief.ts`), and retired-overlay validator (`packages/swarm/src/brief_policy.rs`). `packages/tasks/plugin.toml` exposes `task_freshness` (`trace.task_nudge`). | Opt-in contributor `cos.toml` sidecars in `packages/{tasks,flywheel,github,media}` (`C2`); direct-Store cockpit / `brief` unification and shared `Listening` pill in `clients/web/components/` (`C3`). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 2.1 `cos.toml` & Reducible-Graph Contract (`C0`)

Because `PackageManifest` enforces `#[serde(deny_unknown_fields)]`, contributing
packages do not add a `[cos]` key to `package.toml`. Instead, they place a
regular, non-symlink `cos.toml` sidecar (`schema_version = 1`, `<= 64 KiB`)
beside `package.toml` (or `plugin.toml`) and optionally declare
`[[requires.entries]]` with `target = "protocol:cos@1"` and `optional = true`.
`packages/cos` validates every sidecar strictly at the boundary:

-   **Trust rings (server-assigned, never self-asserted):** `Ring1a`/`Ring1b`
    map to `available`; `Ring2`/`Ring3a` map to `pending_approval`; `Ring3b` and
    symlinked `cos.toml` files fail closed with `E_TAINT_BLOCKED`; `Ring0` is
    rejected. Self-asserted `ring`/`trust`/`provider_ring` keys and all unknown
    fields fail via `#[serde(deny_unknown_fields)]`.
-   **Bounded reducible graph:** `1..=16` steps, unique
    `^[a-z][a-z0-9_]{0,31}$` IDs, every step reachable from `entry`, no dead-end
    steps, and at least one `allow_done = true` step (or `singleton_per_scope`
    with a `wait` step or `min_cooldown_ms >= 60_000`). Iterative dominator +
    deterministic DFS analysis requires every back-edge `u -> v` to target a
    `loop_header = true` step `v` that strictly dominates `u` (`v != u`),
    rejecting self-loops, non-header back-edges, and multi-entry irreducible
    cycles. Natural-loop nesting depth is capped at `2`.
-   **Bounds & safety:** `default_enabled = false`, `acting_mode =
    "agent_self"`, `max_iterations` in `1..=1000` (standing loops also bound
    `max_iterations_per_burst` in `1..=100` and `max_iterations_per_24h` in
    `1..=1440`), `min_cooldown_ms >= 10_000`, `max_event_hops` in `1..=4`,
    `max_coalesce_items` in `1..=256`, and non-negative `LoopBudget` converted
    to `ScopeBudget` via `started_at_ms + ttl_ms`. Triggers default to
    `untrusted_data` / `untrusted_external` and cannot default to `directive`.
    `probe` (`door = "read"`) and `agent` (`max_door = "read"`,
    `context_mode = "clear"`) stay read-only; `actuate_draft` cannot be `entry`
    and forces `requires_human_approval = true` and
    `execution_door = "one_way"`.
-   **No fourth cron parser:** `schedule` strings on `listener_kind =
    "schedule"` triggers stay opaque in `packages/cos` and are validated by
    `packages/automations` at binding time.

### 2.2 Policy Semantics & Sharp Edges

1.  **Deployments cannot widen the fail-closed default:**
    `[deploy.cos.config.tool_policy]` is strictly narrowing-only
    (`packages/swarm/src/agent_bundle.rs`). Grants must live on
    `[agents.cos.tool_policy]`, never widened on `[deploy.cos]`.
2.  **Explicit custom `[tool_policy]` replaces `fail_closed_default()`:** In
    `ToolPolicy::resolve_for_role` (`packages/services/src/policy/mod.rs`), an
    explicit custom role table replaces rather than merges the fallback, so any
    `[agents.cos.tool_policy]` must restate `max_door`, `deny`, and
    `require_one_way_confirmation = true`.
3.  **`two_way` outbound & shell sharp edges:** `cron_trigger_upsert` is
    `door = "two_way"` and still runs `cmd` via `bash -c` on
    `StoreProfile::Personal` (`packages/automations/src/runner.rs`). Likewise,
    `github_issue_comment` is `door = "two_way"`
    (`packages/github/plugin.toml`), so `cos` cannot rely on `DoorClass` alone:
    `actuate_draft` upgrades staged outbound actions to
    `execution_door = "one_way"` behind `always_review` human approval, and
    `cos:managed` triggers carry `cmd = None` and `prompt = None`.

## 3. Phased Roadmap (`C0`–`C4`)

Every phase keeps `core/` at `0` LOC, `l2_sibling_dep_edges = 0`, and
`oss_cross_plugin_ts_imports = 0`.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Phase | Status | Primary paths | Deliverable & exit gate |
|---|---|---|---|
| **`C0` — Skeleton, Schemas & Policy Overlay** | Landed | `packages/cos/`, `packages/services/src/inbox.rs`, `specs/{cos,brief}.md` | `packages/cos` package, 6 bounded schemas + `ui/types.gen.d.ts`, `protocol/policy.overlay.json`, `protocol/PROTOCOL.md`, `skill/cos/SKILL.md`, pure `cos.toml` parser + reducible-graph validator, and `INBOX_SUBJECT_NODE_KINDS` entries. |
| **`C1` — Unified Event Bus & Catalog Reconciler** | In progress | `agent/`, `packages/{cos,cron,tasks,swarm}/`, `imp/src/` | Opt-in `emit_to_store: bool` on `packages/automations`, `quota_reset` `source_kind` alignment, retirement of orphaned legacy pulse pull shims, `cos_{timers,dedupe,coalesce,watermarks}`, `CosTriggerEnvelope`, `cos.toml` catalog reconciler, and disable/startup pause sweep for `cos:managed` triggers. |
| **`C2` — Structured Loop Engine & 4 OSS Loops** | Planned | `packages/cos/`, `imp/src/runtime/inbox_binder.rs`, `packages/{tasks,flywheel,github,media}/cos.toml` | `CosProtocol` + single multiplexed pump (`lease:cos:*`, `ScopeBudget`, `LoopTransition::{Goto, WaitForEvent, PauseForHuman, Done}`, `Scope.paused` CAS, `circuit_open`, `silent: true` quiet ticks), 2-phase `client_op_id` `actuate_draft` via `verify_one_way_approval`, and 4 opt-in OSS `cos.toml` sidecars. |
| **`C3` — CoS Cockpit UI & Store-Side Scope/IFC** | Planned | `packages/cos/ui/`, `clients/web/components/`, `state/store/src/policy/`, `packages/swarm/ui/brief.ts` | Tier-1 `ui/cos.view.json` + interactive 5-band direct-Store cockpit (unifying with `/?view=brief` when enabled), shared `Listening` pill, Store-enforced per-Scope `paused`/`ScopeBudget`/`IfcLabel`/`ac.reclassify`, `OnBehalfOf` broker, and `cos_reactions` -> `kb:proposed` preference learning. |
| **`C4` — Downstream Overlays, 3P `cos_contributor` & IANA TZ** | Planned | `packages/{cos,cron}/`, downstream overlays | Opt-in downstream connector `cos.toml` overlays, dynamic `contract:cos_contributor@1` RPC discovery, `Ring2`/`Ring3a` `approved_sha256` diff UI, and IANA timezone + `quiet_hours` in `packages/automations`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

## 4. Must-Handle Edge Cases

-   **Infinite `goto` & ping-pong storms:** Reducible-graph check blocks
    irreducible/non-header/self-loop back-edges; runtime clamps back-edge delay
    to `min_cooldown_ms >= 10_000`, increments monotonic `iteration`, caps
    `hop_count <= 4`, drops `visited_loops` cycles, and debits `ScopeBudget`.
-   **Duplicate trigger storms & crashes:** `cos_dedupe` + `client_op_id`
    `op_dedupe`, windowed coalescing, and fenced `lease:cos:run:*` prevent
    double execution; `actuate_draft` timeouts stay `Unknown` -> `circuit_open`
    (never auto-retried). Returning after inactivity emits at most one fresh,
    capped catch-up run rather than a backlog dump.
-   **Untrusted payloads & draft bypass:** External payloads stay
    `UntrustedData` / `UntrustedExternal`; `cos.draft` enforces `cos:draft:`
    `id_prefix` + `id_regex`, `node_kind_rules` + `node_id_prefix_rules`
    `sender_and_assignee_only`, and `reject_provenance: ["untrusted_data"]`;
    `cos.loop_run.hwm_trust_class` cannot regress.
-   **Cross-Scope bleed & unattended OBO:** Each `cos.loop_run` stays pinned to
    one immutable `scope_id`; unattended loops run strictly as `agent_self`
    (never shared personal logins or silent fallback to human OAuth).
-   **Offline disable & sidecar drift:** `cos:managed` triggers carry no `cmd`
    or `prompt` and pause on startup sweep when `cos` or the contributor is
    disabled; `Ring2`/`Ring3a` SHA-256 changes pause bindings to
    `pending_approval`.
-   **Quiet waits & safety alerts:** Normal waits do not trigger stall nags;
    inferred preferences never silence critical safety or outage alerts.

## 5. Non-Goals

-   No `core/` edits (no new `package.toml` slot, no `cos` symbols in `core/`,
    no changes to `StoreEvent` or frozen Store primitives).
-   No Turing-complete YAML/TOML/JSON workflow DSL, expression evaluator, or
    regex engine inside `cos.toml`.
-   No fourth 5-field cron parser and no second event broker or webhook daemon.
-   No replacing `packages/flywheel`'s mechanical lanes or `packages/tasks`'s
    Kanban DAG.
-   No autonomous outbound email, chat, calendar edit, public comment, merge,
    submit, or deploy without explicit human confirmation, and no shared
    personal logins.
-   No separate `imp-cos` daemon binary or default-on standing `[deploy.cos]`.
-   No vendor-internal identifiers, hosts, or connectors in OSS `packages/cos`
    or the `cos.toml` schema.
