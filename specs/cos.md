---
title: Chief of Staff Agent (cos)
status: active
summary: Landed Chief of Staff bundle, policy baseline, and remaining WIP.
updated: 2026-12-22
---

# Chief of Staff (`cos`)

Living specification for `cos`, Impromptu's opt-in Chief of Staff agent layered
onto a general-purpose `imp` via `agents/cos/AGENT.md`. `cos` acts as a quiet
coordinator and triage partner: it synthesizes active work and commitments,
surfaces concise delta-only briefs, spots real stalls and workflow friction,
stages drafts and delegated work, and protects the user's attention.

Status: **Active (partially landed, work in progress).** This spec uses
`status: active` ("Approved and currently in progress" in
[`README.md`](README.md); see [`agent-docs.md`](agent-docs.md) §3) because the
minimal `agents/cos/AGENT.md` bundle, opt-in `[agents.cos]` registration, and
fail-closed read-only policy baseline have landed on disk, while standing
deployment, scoped reversible grants, background pulse wiring and calibration,
structured preference learning, hardened one-way confirmation gates, and
private-state isolation remain in progress.

Pair with `agents/cos/AGENT.md`, [`agent-types.md`](agent-types.md),
`plugins/pulse/README.md`, [`swarm-and-pm.md`](swarm-and-pm.md),
[`tasks.md`](tasks.md), [`tool-access.md`](tool-access.md), and
[`agent-docs.md`](agent-docs.md).

## 1. Role & Related Contracts

Whereas `lead` executes and dispatches incoming requests right away, `cos` stays
in the coordinator seat: it looks across active work, filters down to what
changed or needs a human decision, proposes bounded fixes, and delegates code
edits or deep investigations instead of running them inline. It starts lean and
evolves from real use rather than imposing rigid rituals or templates upfront.

This spec tracks **only** the `cos` baseline, remaining gaps, and open
decisions. It does not duplicate the generic `[agents.<id>]` / `[deploy.<name>]`
mechanism, bundle flattening, `extends`, or nested sub-agent attenuation rules
owned by [`agent-types.md`](agent-types.md), nor the runtime prompt prose in
`agents/cos/AGENT.md`.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Concern | Canonical home |
|---|---|
| Runtime identity, mandate, optional capabilities, and 4-part operating loop | `agents/cos/AGENT.md` |
| Generic `[agents.<id>]` / `[deploy.<name>]` schema, bundle resolution, `extends`, trust domains, dual-Store topology, and original `cos` M1 RFC (§6–§8) | [`agent-types.md`](agent-types.md) |
| Zero-LLM `Pulse` pull/push wire protocol and proactive pulse backlog *(no standalone pulse spec exists yet)* | `plugins/pulse/README.md`, [`swarm-and-pm.md`](swarm-and-pm.md) |
| Unified recursive `task` model, provenance, and proposed `waiting:<target>` / `pulse.collect.{tasks,waiting}` contracts | [`tasks.md`](tasks.md) |
| `DoorClass` risk tiers, non-delegable Tier 3 ceiling, and dynamic Access-on-Demand | [`tool-access.md`](tool-access.md) |
| `AGENT.md` doc tier, memory hydration profiles, and provisional 30-day TTL policy | [`agent-docs.md`](agent-docs.md) |
| Demo isolation, scrubbed `Store` snapshots, and continuous maintenance loop | [`flywheel.md`](flywheel.md) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Evolution since the initial RFC:** Two shipped choices intentionally differ
from the earlier sketch in [`agent-types.md`](agent-types.md) §3.3 and §7.1:

1.  `agents/cos/` landed as a single `AGENT.md` file (no `config.toml`,
    `prompt.md`, `skills/`, `plugins/`, `ui/`, or nested `agents/` yet) so
    behavior can be calibrated before adding bundle scaffolding.
2.  Signal aggregation started as the shared, standalone `plugins/pulse/` crate
    (`impromptu_pulse`) rather than a bundle-local
    `agents/cos/plugins/cos_pulse/` plugin.

## 2. Landed (Current Baseline)

Every item below reflects verified in-repo files and separates shipped seams
from what is still absent.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Area | Landed in-repo | Still missing for full `cos` |
|---|---|---|
| **Bundle** | `agents/cos/AGENT.md` (YAML frontmatter `name: cos`, `description`, `tags`; 4-part operating loop covering pulse & triage, workflow friction, trust/doors/delegation, and learning from corrections). No single connector is required; absent plugins are skipped gracefully. | No `agents/cos/config.toml`, `README.md`, `skills/`, `plugins/`, `ui/`, nested `agents/`, or bundle-local tests. No `verifiers/doctor.sh` check yet for `agents/*` import isolation or `AGENT.md` schema/size budgets. |
| **Opt-in config, loading & UI** | `imp/recipes/store_swarm.toml` declares `[agents.cos]` (`bundle = "../../agents/cos"`, `trust_domain = "personal"`, `description = "Standing Chief of Staff"`). `plugins/swarm/src/agent_bundle.rs` (`strip_yaml_frontmatter`, `read_agent_prompt_file`, `BundleResolveOptions::with_default_operator_overlay`) and `plugins/swarm/src/agent_types.rs` (`AgentTypeId`, `AgentCatalog`, `DeployConfig`, `DeployStoreBinding`) load `AGENT.md` with YAML frontmatter stripped and support `<config_dir>/agents` operator overlays (wired via `imp/src/wiring/store_swarm.rs`, tested in `plugins/swarm/tests/agent_types_test.rs` and `imp/src/wiring/tests.rs`). `ui/src/api_agents.rs` exposes root-visible `agent_types` (via `collect_registered_agent_types`), and `plugins/swarm/ui/agent_crud.ts` populates the Agents Create/Edit modal dynamically. `plugins/swarm/src/fast_track.rs` excludes `AGENT.md` and `agents/` from review fast-track. | No `[deploy.cos]` entry in `imp/recipes/store_swarm.toml` (no standing instance starts by default). `DeployStoreBinding` validates `[deploy.<name>.stores.<alias>]` (including `mirror_children`), but runtime wiring does not yet enforce `mirror_children` or `[trust_domains]`. Legacy `[roles.*]` / `[swarm.pools.*]` shim remains pending removal ([`agent-types.md`](agent-types.md) §2.3). |
| **Policy & authority (`plugins/services/`, `plugins/swarm/`)** | `RoleToolPolicyConfig::fail_closed_default` (`plugins/services/src/policy/config.rs`) and `ToolPolicy::resolve_for_role` (`plugins/services/src/policy/mod.rs`) give `cos` a fail-closed read-only ceiling even when `apply_role_defaults` is `false`: `max_door = "read"`, `deny = ["run_shell_command"]`, `require_one_way_confirmation = true`. `imp/src/wiring.rs` attaches `get_input.into_door_confirm()` when `require_one_way_confirmation` is set and registers `request_tool_access` (`plugins/services/src/tool_access_aod.rs`); `plugins/services/src/inbox.rs` defines `BLOCKED_KIND_ONE_WAY_GATE`. `can_self_serve` (`plugins/services/src/elevations.rs`) defaults to `false` for `cos`. `SupervisorConfig` (`plugins/swarm/src/spawn/types.rs`) defaults to all-disabled (`dispatch_tasks`, `watchdog`, `can_spawn`, `control_handle`), and `resolve_node_watch_enabled` (`plugins/swarm/src/task_dag.rs`) defaults to `false`. | No checked-in scoped reversible `[tool_policy]` preset for a standing `cos`. No structural confirmation gate on `TwoWay` schedule/dispatch tools, no async staged-draft approval workflow, and no two-phase outbound send audit log (§3.4). |
| **`plugins/pulse/`** | Standalone, zero-LLM `Pulse` crate (`plugins/pulse/src/{lib,contract,engine,state}.rs`): dynamic `pulse.collect.<source>` pull discovery (non-`read` tool doors rejected; per-source error/timeout/duplicate isolation), `pulse.signal` push, `pulse.collected` OOP callback capture, `PulseTier::{Silent, Digest, Urgent}`, `(source, dedup_key)` dedup (with `digest -> urgent` escalation), silent-by-default `pulse.urgent` (priority `1`) and `pulse.digest` (priority `0`) with no automatic LLM turn, opt-in `pulse.tick` (`PulseConfig::enabled = false`, `DEFAULT_INTERVAL_MS` = 15 min, `DEFAULT_SOURCE_TIMEOUT_MS` = 5 s, `min_tier = Digest`), optional CAS-guarded `Store` persistence via `Pulse::with_store` (`pulse:state` node, `pulse_state` tag; in-memory by default), and four tools: `pulse_sources` (`read`), `pulse_check` (`read`), `pulse_run` (`two_way`), `pulse_dismiss` (`two_way`: dismiss, snooze, or `clear`). | No `plugin.toml`, no OOP `impromptu-pulse` binary, and **not** registered in `OSS_BUILTIN_PLUGIN_NAMES` (`imp/src/builtins.rs`), so stock `imp` sessions do not equip `pulse_*` tools yet. No subscriber wiring `pulse.{urgent,digest}` to `cos` wakes or `pulse`-tagged threads, no open-flag caps or thread reconciliation, and no reaction log or category-level backoff. |
| **`plugins/knowledge/` (& `plugins/skills/`)** | Versioned `Store` artifacts (`knowledge_read`/`knowledge_search` `read`; `knowledge_create`/`knowledge_update` `two_way` with CAS `expected_version`, last 20 revisions retained) and hybrid search. Standing `cos` (and `fork_of:*` forks) defaults to `HydrationProfile::Default` (`8192`-byte `KB_BUDGET_DEFAULT_BYTES`) and keeps full prose decision projection (`plugins/skills/src/store_decisions.rs`); it can opt into `hydration_profile = "coordinator"` and/or `kb_budget_bytes = 16384` (`plugins/knowledge/plugin.toml`, `plugins/knowledge/src/memory.rs`). Non-fork `ephemeral` agents default to `PullOnly`. Supports `provenance:owner-approved:`, `permanent` / `status:permanent`, 30-day `DEFAULT_PROVISIONAL_TTL_MS` (`expires_at_ms` / `clear_expires_at`) on provisional `decision` and `kb:lessons` items, and `visibility:owner_only` (`plugins/knowledge/src/index.rs`). | No `preference` artifact `kind` and no typed `provenance:inferred` enforcement. No explicit `[plugins.knowledge].store` config key (`store_alias` in `plugins/knowledge/src/lib.rs` is parsed only from the resolved store target — `host.store_target`, `IMP_STORE_TARGET`, or `IMP_STORE_PATH` — for tenancy lookup). `visibility:owner_only` is enforced in `knowledge` tools/hydration and `skills` decision projection, not on raw `Store` RPC reads. |
| **`plugins/cron/`** | `CronExpr` 5-field UTC evaluator (`schedule.rs`), `CronFilter` (`filter.rs`), `DigestConfig` (`digest.rs`), `PresenceState` (`presence.rs`), `cron.signal` / `cron._fire` / `cron.tick`, and Store-backed tools (`plugins/cron/plugin.toml`): `cron_trigger_{get,list}` (`read`), `cron_trigger_{upsert,pause,resume}` (`two_way`), `cron_trigger_delete` (`one_way`). | UTC-only (no IANA `timezone` or `quiet_hours`), no `non_overlapping` lease, no `paced` mode or `quiet_streak` backoff, no `inactivity_pause_days`, no shell-free `probe_rpc` (`runner.rs` executes `cmd` via `bash -c`), and no explicit `[plugins.cron].store` alias (`open_store_from_hello` attaches one Store). |
| **`plugins/swarm/` & `plugins/tasks/`** | `AttentionCap` (`attention_cap.rs`), `SpareQuota` (`spare_quota.rs`), and one non-tool `pulse` pull contributor: `PULSE_COLLECT_REVIEW_DEFECTS` (`pulse.collect.review_defects`, `plugins/swarm/src/tools.rs`) for repeat review-defect shift-left signals. Swarm domain tools: `store_conversation`, `node_readiness`, `store_branch_lineage`, `tags_similar` (`read`); `store_reply`, `store_fork`, `task_create`, `task_update`, `task_review`, `goal_upsert`, `channel_{subscribe,unsubscribe}`, `store_react`, `tags_merge`, `node_merge` (`two_way`). `plugins/tasks/` is linked in `OSS_BUILTIN_PLUGIN_NAMES` with `task_readiness` (`read`), `task_link`/`task_decide`/`task_organize` (`two_way`), and the optional `task_freshness` `trace.task_nudge` fallback on `cron.tick` when `pulse` is absent (`plugins/tasks/plugin.toml`). | No `WaitTarget` / `set_waiting_on` (`waiting:<target>`), no `pulse.collect.tasks`, and no `pulse.collect.waiting` yet (tracked in [`tasks.md`](tasks.md)). No deterministic stage-by-stage cycle-time extractor or `work-hygiene` sweep plugin. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 2.1 Current Policy Semantics & Sharp Edges

Out of the box, `agents/cos/` omits `[tool_policy]`, so `cos` is immediately
safe for one-off read-only CLI sweeps (`--role cos`). Because `store_reply`,
`knowledge_{create,update}`, `task_{create,update}`, `goal_upsert`,
`cron_trigger_{upsert,pause,resume}`, and `pulse_{run,dismiss}` are all
`DoorClass::TwoWay`, a default `cos` session cannot reply in `Store` threads,
save notes, mutate tasks, or change schedules until an operator explicitly
grants reversible tools (or approves a temporary `request_tool_access` call).

Three verified behaviors govern granting tools to `cos` today:

1.  **Deployments cannot widen the fail-closed default:**
    `[deploy.cos.config.tool_policy]` is strictly narrowing-only
    (`plugins/swarm/src/agent_bundle.rs`, tested in
    `plugins/swarm/tests/agent_types_test.rs`). Setting `max_door = "two_way"`
    under `[deploy.cos.config.tool_policy]` while `[agents.cos]` has no explicit
    `tool_policy` fails closed with a `cannot widen` error. Grants must live on
    the agent type (`[agents.cos.tool_policy]`,
    `[agents.cos.config.tool_policy]`, or a bundle/overlay `config.toml`
    `[tool_policy]`); `[deploy.cos.config.tool_policy]` may only narrow them.
2.  **An explicit custom `[tool_policy]` replaces the fallback instead of
    merging it:** In `ToolPolicy::resolve_for_role`
    (`plugins/services/src/policy/mod.rs`), any explicit `RoleToolPolicyConfig`
    on a non-standard agent type goes straight to `ToolPolicy::from_role_config`
    rather than merging with `fail_closed_default()`. Because
    `ToolPolicy::default()` sets `max_door: None`, `deny: []`, and
    `require_one_way_confirmation: false`, every explicit
    `[agents.cos.tool_policy]` **must** restate `max_door`, `deny`, and
    `require_one_way_confirmation = true` (and `IMP_TOOL_POLICY_*` env vars
    still clamp downward via `from_role_and_env`).
3.  **`cron_trigger_upsert` carries a shell-execution field:**
    `cron_trigger_upsert` is `door = "two_way"` (`plugins/cron/plugin.toml`) and
    accepts an optional `cmd` string executed via `bash -c`
    (`plugins/cron/src/runner.rs`). Denying `run_shell_command` alone does not
    block shell commands if `cron_trigger_upsert` is granted unrestricted.

## 3. Work in Progress / Remaining Slices

Items below are **unshipped** (or enforced only by prompt guidance in
`agents/cos/AGENT.md` today). Priority markers follow [`README.md`](README.md).

### 3.1 Standing Deployment & Scoped Reversible Grants (`[P0]`)

-   **Opt-in standing `[deploy.cos]`:** Keep `cos` off by default in starter
    configs until calibrated, and document/ship a clean opt-in standing
    deployment (`lifecycle = "standing"`, `max_concurrent = 1`,
    `target = "proc://"`, `workspace = "none"`) with `plugins.fs` and
    `plugins.shell` disabled and `SupervisorConfig` left off on `main` (so
    `lead` keeps owning `TaskDispatcher` and watchdog duties).
-   **Graduated, reversible grant profiles** (declared on
    `[agents.cos.tool_policy]` or a future `agents/cos/config.toml`, never
    widened in `[deploy.cos.config.tool_policy]`):
    -   *Read-only (landed default):* no `[tool_policy]`; CLI sweeps only.
    -   *Interactive coordinator (recommended first standing step):*
        `max_door = "two_way"`, `require_one_way_confirmation = true`, scoped
        `allow` (or explicit `deny`) permitting read tools plus `store_reply`,
        `knowledge_{create,update}`, and `pulse_{run,dismiss}` (once wired),
        while denying `run_shell_command`, `edit_file`, `node_delete`,
        `edge_delete`, `task_review`, `cron_trigger_upsert`, and raw destructive
        or unrequested write tools. Optionally set
        `hydration_profile = "coordinator"` and `kb_budget_bytes = 16384`.
    -   *Opt-in delegation & scheduling:* add `task_create` / `task_update` /
        `goal_upsert` (and guarded schedule controls once `cron_trigger_upsert`
        is separated from `bash -c` `cmd` execution) only after interactive
        briefs earn trust.
-   **Bundle-isolation & doc-budget gate:** Add the `verifiers/doctor.sh` checks
    proposed in [`agent-types.md`](agent-types.md) §3.3 (`M1.1`) and
    [`agent-docs.md`](agent-docs.md) §5 forbidding `core/`, `imp/`, `plugins/`,
    and `ui/` from importing `agents/*`, blocking cross-bundle imports, and
    validating `agents/*/AGENT.md` frontmatter and size budgets.

### 3.2 Delta Briefs & Background Pulse Calibration (`[P0]`–`[P1]`)

Today, delta-only briefs, stall-vs-wait classification, and silence on empty
checks are prompt instructions in `agents/cos/AGENT.md` §1–§2 plus the unwired
`plugins/pulse/` engine. Remaining work:

-   **Equip `plugins/pulse/` in runtime sessions (`[P0]`):** Add `plugin.toml`
    and an OOP `impromptu-pulse` binary and/or built-in `imp/` wiring (editing
    `imp/` requires explicit owner sign-off, `IMPROMPTU_OWNER_APPROVED_CORE=1`),
    and attach durable persistence via `Pulse::with_store` so cursors, seen
    keys, and dismissals survive restarts.
-   **Wire contributors & wait-aware stall detection (`[P1]`):** Pair the landed
    `pulse.collect.review_defects` contributor with `pulse.collect.tasks` and
    `pulse.collect.waiting` once `plugins/swarm/`'s `WaitTarget` /
    `set_waiting_on` (`waiting:<target>`) contract lands
    ([`tasks.md`](tasks.md)), so normal waits for review, CI, or a human
    decision are surfaced as waiting rather than nagged as stalls.
-   **Bridge signals to `cos` with strict silence-by-default (`[P1]`):**
    Subscribe to non-empty `pulse.urgent` and `pulse.digest` events to wake
    `cos` only when items clear filtering, deduplication, and suppression (zero
    LLM turns and zero "all clear" posts on clean runs). Deliver proactive items
    to `pulse`-tagged threads rather than replying unprompted inside active
    human conversations, and enforce server-side per-run/open-flag caps,
    cooldowns, and thread reconciliation (mapping onto the T0/T1/T2 tiers in
    [`agent-types.md`](agent-types.md) §7.1 & §7.3 and the editorial-gating
    notes in [`swarm-and-pm.md`](swarm-and-pm.md)).
-   **`plugins/cron/` ritual-scheduling primitives (`[P1]`, `M0.5`):** Add IANA
    `timezone` (with DST-safe dedup), `quiet_hours` (holding batched digests
    while keeping urgent blockers exempt), `non_overlapping` scan leases,
    `paced` mode with `quiet_streak` backoff, `inactivity_pause_days` (resuming
    with one fresh capped scan rather than dumping a backlog), a shell-free
    `probe_rpc` pre-filter, and an explicit `store` alias.
-   **Calibrate thresholds & workflow-friction metrics (`[P1]`, `M1.3`):** Tune
    interactive briefs first (decisions waiting -> true stalls -> notable
    deltas), then add a deterministic, zero-LLM stage-by-stage cycle-time and
    active-work hygiene extractor (with persisted in-place watermarks, never
    appending routine sweep logs to `knowledge`) feeding at most 1–3
    evidence-backed, previewable, reversible proposals per audit (optionally
    paced via `SpareQuota`; see [`agent-types.md`](agent-types.md) §7.2).

### 3.3 Explicit vs. Inferred Preference Rules (`[P1]`)

`agents/cos/AGENT.md` §4 instructs `cos` to record compact, reusable rules and
keep explicit user directives separate from inferred preferences. Today,
`plugins/knowledge/` provides `provenance:owner-approved:`, `permanent`, and the
30-day `DEFAULT_PROVISIONAL_TTL_MS` on provisional `decision` and `kb:lessons`
items ([`agent-docs.md`](agent-docs.md) §4 & §6.5), and `pulse_dismiss` stores
per-`(source, dedup_key)` dismiss/snooze suppressions. Still unshipped:

-   **Typed explicit vs. inferred separation:** Enforce a clear contract
    distinguishing owner-confirmed rules (`provenance:owner-approved:<ref>`,
    exempt from default expiry, only settable from verified owner actions) from
    agent-inferred rules (e.g., `provenance:inferred`, bounded by expiry or
    explicit review, and never able to mute critical safety or outage alerts).
-   **Append-only reaction log & bounded feedback delta:** Record owner
    reactions (`acted`, `edited_draft` diffs, `snoozed`, `dismissed`,
    `not_useful` with optional reason, and explicit "always/never" replies) and
    feed a bounded, fenced FIFO delta into the next scan before inspecting new
    work ([`agent-types.md`](agent-types.md) §7.4).
-   **Deterministic suppression backoff:** Move repeat-dismissal handling out of
    prompt memory alone — suppress a dismissed fingerprint unless underlying
    facts materially worsen (stating what changed), and after repeated
    dismissals in one category, quiet that category and offer once to mute it.
-   **Inspect, promote, and revert:** Give the owner a simple one-step path to
    inspect, edit, promote (inferred -> explicit), or revert either rule class
    (reusing `knowledge_update` revision history and `pulse_dismiss` `clear`).

### 3.4 One-Way Confirmation Gates (`[P0]`–`[P1]`)

`DoorClass::OneWay` enforcement, `require_one_way_confirmation`,
`get_input.into_door_confirm()`, `request_tool_access`,
`BLOCKED_KIND_ONE_WAY_GATE`, and `fast_track.rs` review protection for `agents/`
and `AGENT.md` already exist. Closing the gap between `agents/cos/AGENT.md` §3
and structural enforcement requires:

-   **Closing the `TwoWay` confirmation gap:** Several actions `cos` must
    confirm before taking are classified `DoorClass::TwoWay` today: creating or
    altering schedules (`cron_trigger_{upsert,pause,resume}`), dispatching
    `task_create` / `task_update` without being asked, and posting proactive
    nudges. Keep `cron_trigger_upsert` denied (or split/gate `cmd`-bearing
    triggers as `OneWay`) and gate autonomous schedule/dispatch changes through
    explicit policy or staged proposals rather than relying on prompt rules.
-   **Fail-safe explicit `[tool_policy]` defaults:** Decide and enforce whether
    custom agent types declaring an explicit `[tool_policy]` keep
    `require_one_way_confirmation = true` (and/or require explicit `max_door`
    and `deny`) instead of silently inheriting `ToolPolicy::default()`'s `false`
    / `None` / `[]` (§2.1, §5).
-   **Self-modification protection:** Structurally prevent `cos` from altering
    its own `AGENT.md`, `config.toml`, operator overlay, skills, or pinned
    policies without explicit owner approval, aligned with the non-delegable
    Tier 3 ceiling in [`tool-access.md`](tool-access.md) §2 and
    `core::stack::enforce_stack_mutation_policy` for any proposed `exec` or
    `cmd` addition.
-   **Async payload previews & crash-safe outbound sends:** Before attaching
    external connectors (email, chat, calendar, submit/merge/deploy), surface
    exact-payload staged drafts for async human approval (instead of blocking
    only on synchronous `get_input`) and add a two-phase
    `PENDING -> SENT | UNKNOWN_OUTCOME` audit log retaining dedup keys across
    timeouts so retries never double-send ([`agent-types.md`](agent-types.md)
    §7.3).

### 3.5 Private-State Isolation & Dual-Store Hardening (`[P1]`)

Until the hardening in [`agent-types.md`](agent-types.md) §5.3, §6, and `M0.3`
lands, a standing `cos` attached to the shared `main` Store should handle only
board-visible work context — not sensitive personal notes or private external
feeds. Verified gaps remaining on disk:

-   **Dual-Store runtime wiring:** `DeployStoreBinding` parses
    `[deploy.<name>.stores.<alias>]` and `mirror_children`, but
    `imp/src/wiring/store_swarm.rs` still forwards every non-primary store into
    `extra_stores`, and `plugins/swarm/src/actor_bridge/spawn_ext.rs` still
    upserts spawned actors into all `extra_stores`. Add explicit `store` alias
    selection in `plugins/knowledge/` and `plugins/cron/` so private notes,
    watermarks, and triggers default to a separate-directory `0700` `cos` Store
    (separate socket and HMAC secret).
-   **Process & trust-domain isolation:** `spawn_process_group`
    (`plugins/swarm/src/process.rs`) still strips only `SCRUBBED_PARENT_ENV` and
    `SCRUBBED_FORK_ENV` rather than using `env_clear()` plus an explicit
    `env_passthrough` allowlist, and `[trust_domains]` delegation-lattice checks
    are not yet wired in `plugins/swarm/` or `imp/`.
-   **`Store` RPC read isolation:** In `plugins/store/src/rpc_server.rs`,
    `METHOD_STORE_READ`, `METHOD_STORE_TRY_READ_TABLE`, and `handle_watch` do
    not consult `StoreSessionAuth` or filter by caller/tag (leaving
    `visibility:owner_only` unenforced on raw RPC reads),
    `METHOD_STORE_OPEN_SIBLING` still permits opening existing regular sibling
    files in the primary Store's parent directory (blocking unauthenticated or
    read-only creation of new files, not opens of existing ones), and
    caveat-bearing v2 HMAC tokens (`read_tags_deny`, `ro`/`rw`, expiry) do not
    exist yet.

### 3.6 Optional Surfaces & External Connectors (`[P2]`, Deferred)

-   **Curated `cos` UI surface (`M1.4`):** Deliver briefs and proposals in
    existing `Store` threads and `knowledge` docs first; add a verified Tier-2
    `ViewSpec` (e.g., `pulse.view.json`) only after dogfooding shows what earns
    permanent screen space ([`agent-types.md`](agent-types.md) §3.5).
-   **Private nested sub-agents:** Add narrow helpers such as
    `cos/workflow-auditor` only once `M0.3` isolation and deterministic metrics
    justify them.
-   **External connectors:** Attach mail, chat, calendar, docs, and
    issue-tracker OOP/MCP plugins strictly in downstream
    (`<vendor>/agents/cos/`) or operator (`~/.config/impromptu/agents/cos/`)
    overlays, keeping OSS `agents/cos/` vendor-neutral.

### 3.7 Remaining Slice Summary

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Slice | Priority | Primary paths | Deliverable & exit oracle |
|---|---|---|---|
| **C1 — Standing opt-in & grant profile** | `[P0]` | `agents/cos/`, operator config, `verifiers/doctor.sh` | Opt-in `[deploy.cos]` + explicit scoped reversible `[agents.cos.tool_policy]` (restating `max_door`, `deny`, `require_one_way_confirmation = true`, excluding `cron_trigger_upsert` `cmd`); `doctor.sh` `agents/*` isolation and `AGENT.md` check. |
| **C2 — `pulse` runtime wiring** | `[P0]` | `plugins/pulse/`, `imp/` *(owner sign-off if built-in)* | `plugin.toml` + OOP binary and/or built-in wiring with `Pulse::with_store`; integration test shows `cos` calls `pulse_{sources,check,run,dismiss}` and persists `pulse:state` across restart. |
| **C3 — `cron` ritual primitives (`M0.5`)** | `[P1]` | `plugins/cron/` | IANA `timezone`, `quiet_hours`, `non_overlapping` lease, `paced` + `quiet_streak`, `inactivity_pause_days`, shell-free `probe_rpc`, explicit `store` alias; deterministic fake-clock tests (DST, 7-day pause/resume). |
| **C4 — Pulse delivery, calibration & metrics (`M1.2`–`M1.3`)** | `[P1]` | `plugins/{pulse,swarm,tasks}/`, `agents/cos/` | `pulse.{urgent,digest}` -> `cos` wake and `pulse`-tagged thread delivery (0 posts on empty runs), `pulse.collect.{tasks,waiting}` (per [`tasks.md`](tasks.md)), open-flag caps/reconciliation, and deterministic cycle-time/hygiene metrics (`<= 3` proposals). |
| **C5 — Preferences & suppression loop** | `[P1]` | `plugins/{knowledge,pulse}/` | Typed explicit (`provenance:owner-approved:`) vs. inferred rules, append-only reaction log + bounded FIFO delta, deterministic fingerprint/category backoff (safety/outage alerts unmutable by inferred rules), and one-step revert. |
| **C6 — One-way gates & dual-Store hardening (`M0.3`)** | `[P0]`–`[P1]` | `plugins/{services,store,swarm,knowledge}/`, `imp/` *(owner sign-off)* | Gate `cmd`-bearing `cron_trigger_upsert` and custom `[tool_policy]` confirmation defaults; async draft approval + two-phase outbound audit log; `mirror_children`, `env_clear()`, `[trust_domains]`, and `Store` RPC read/sibling/token-v2 hardening. |
| **C7 — Curated UI & overlays (`M1.4`+)** | `[P2]` | `agents/cos/ui/`, `ui/`, external overlays | Post-dogfood Tier-2 `pulse.view.json` and opt-in external comms/calendar/tracker connectors in downstream or operator overlays. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

## 4. Must-Handle Edge Cases

-   **Partial explicit `[tool_policy]`:** Granting `cos` a single field such as
    `max_door = "two_way"` without restating `deny` and
    `require_one_way_confirmation = true` drops `fail_closed_default()`'s
    `run_shell_command` denial and confirmation flag today (§2.1).
-   **Deployment-layer widening:** Putting `max_door = "two_way"` only in
    `[deploy.cos.config.tool_policy]` fails resolution against the minimal
    bundle's implicit `read` ceiling; grants must sit on the agent type.
-   **Indirect shell via `cron_trigger_upsert`:** A `two_way` policy denying
    `run_shell_command` must also deny (or structurally strip `cmd` from)
    `cron_trigger_upsert` while `plugins/cron/src/runner.rs` runs `bash -c`.
-   **Shared-Store privacy & snapshots:** Until `M0.3` and dual-Store wiring
    land, `visibility:owner_only` notes in `main` remain readable over raw
    `store/read` / `store/watch` and must not be treated as isolated from
    lower-trust workers or `main` snapshots.
-   **Prompt injection, self-loops & human precedence:** All messages, tasks,
    diffs, and external feeds are untrusted data; `cos` must ignore its own
    prior posts/commits, never overwrite human-edited goals/priorities or
    unarchive closed items, and never mutate its own prompt, config, or skills
    without explicit owner approval.
-   **Quiet waits, dismissals & return from absence:** Normal waits (review, CI,
    human decision) must not trigger stall nags; dismissed nudges resurface only
    when asked or when facts materially worsen (stating the delta); inferred
    rules never silence critical safety/outage alerts; returning after
    inactivity emits at most one fresh, capped brief rather than a backlog dump.

## 5. Open Questions (`Requires human thinking`)

1.  **Initial standing deployment posture:** Start dogfooding an opt-in standing
    `@cos` on the shared `main` Store with board-visible context only (read +
    `store_reply` + `knowledge_{create,update}`, no scheduled ticks until
    asked), or wait for dual-Store `M0.3` hardening before deploying a standing
    instance?
2.  **`AGENT.md`-only vs. bundled `agents/cos/config.toml`:** Keep `agents/cos/`
    strictly `AGENT.md`-only so each operator sets `[agents.cos.tool_policy]`,
    or ship a default `agents/cos/config.toml`? Note that once a bundle declares
    `[tool_policy]`, upper overlays and inline `[agents.cos]` / `[deploy.cos]`
    layers can only narrow it monotonically.
3.  **Default delegation posture:** Stay strictly *propose-first* for all
    `task_create` dispatches and stalled-task nudges during initial calibration
    (recommended), or allow autonomous `todo` creation and cooldown-gated
    checkpoints once standing (see [`agent-types.md`](agent-types.md) §9.3)?
4.  **`plugins/pulse/` wiring & ownership:** Wire shared `plugins/pulse/` as an
    OOP binary or an `imp` built-in (requires protected `imp/` sign-off), and
    extend `plugins/pulse/` directly for flag caps, thread reconciliation, and
    reaction logs vs. keeping `plugins/pulse/` minimal and placing those in a
    thin `cos`-local plugin?
5.  **Default background cadence & delivery target:** Once interactive briefs
    are calibrated, start with opt-in scheduled rituals (e.g., weekday morning
    brief + periodic deterministic hygiene sweep) or continuous `paced`
    scanning, and deliver into a dedicated channel or `pulse`-tagged threads in
    `main` (see [`agent-types.md`](agent-types.md) §9.2)?
6.  **Preference schema & expiry:** Store inferred preferences as existing
    `kind = "decision"` items tagged `provenance:inferred` (inheriting the
    30-day `expires_at_ms` TTL until promoted to `provenance:owner-approved:`),
    or introduce a dedicated `preference` kind with custom retention and
    category-mute thresholds?
7.  **Custom `[tool_policy]` defaults & `cron` `cmd` gating:** Should
    `ToolPolicy::resolve_for_role` keep applying explicit custom `[tool_policy]`
    tables verbatim, or default `require_one_way_confirmation = true` (and/or
    reject omitted `max_door`)? And should `cron_trigger_upsert` with `cmd` be
    split into a `OneWay` tool or disallowed when `run_shell_command` is denied?

## 6. Non-Goals

-   Modifying `core/`, `imp/`, `plugins/`, `ui/`, or `agents/cos/AGENT.md` in
    this documentation slice.
-   Duplicating generic `[agents.<id>]` / `[deploy.<name>]` rules from
    [`agent-types.md`](agent-types.md) or prompt prose from
    `agents/cos/AGENT.md`.
-   Autonomous outbound email, chat, calendar, or submit/merge/deploy writes
    without explicit human confirmation.
-   Building a bespoke `cos` dashboard or a separate compiled `imp-cos` binary
    before the interactive and scheduled daily loop proves value.
-   Multi-user shared `cos` (see [`swarm-and-pm.md`](swarm-and-pm.md) for the
    multi-human collaboration backlog).
