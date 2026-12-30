---
title: Agent Tool Access, Risk Tiers & Dynamic Escalation
status: landed
summary: Default agent toolsets, DoorClass risk tiers, and safe escalation.
updated: 2026-12-30
---

# Agent Tool Access, Risk Tiers & Dynamic Escalation

Design specification for how Impromptu scopes default agent toolsets, classifies
tool risk, and lets agents ask for additional tools safely before `v0.0.1`.

--------------------------------------------------------------------------------

## 1. Current Baseline in Impromptu

Impromptu already provides the core building blocks for capability gating:

-   **Reversibility tiers (`core/src/types.rs`, `clients/web/core/doors.ts`)**:
    `DoorClass::{Read, TwoWay, OneWay}` classifies tools on the harness side,
    paired 1:1 with `@imp/doors` (`TwoWay`, `OneWay`, `ConfirmGate`, and
    `clampTaintedManifest`) in `clients/web/`.
-   **Dispatch enforcement (`packages/services/src/policy/`)**: `ToolPolicy`
    filters model `tool_specs` and gates runtime execution via
    `allow`/`deny`/`exempt` globs, active skill `allowed_patterns`, `max_door`
    ceilings (failing closed to `DoorClass::Read` on invalid
    `IMP_TOOL_POLICY_MAX_DOOR` values), `one_way_allow`, and `confirm_one_way`
    (`GetInput::into_door_confirm`).
-   **Plugin boundary (`core/src/plugin/manifest.rs`)**: OOP plugins declare
    `[capabilities]` (`ManifestCapabilities`), while `PluginPolicyConfig`
    defaults `grant_manifest = false` (default-deny for untrusted third-party
    plugins).

### Gaps Before `v0.0.1`

1.  **Role-scoped defaults live in env vars, not `[roles.<name>]`:**
    `ToolPolicy::from_env()` reads process-wide env vars rather than declarative
    per-role profiles (`chat`, `reviewer`, `worker`, `lead`) in `config.toml` or
    `Store`.
2.  **No structured "ask for more tools" (Access-on-Demand) flow:** Tools hidden
    by `max_door` or `allow`/`deny` are invisible to the model, and `OneWay`
    confirmation blocks synchronously on `GetInput` rather than resolving
    asynchronously via `Store` `Inbox` / UI prompts with scoped TTL grants.
3.  **Coarse `OneWay` classification on shell & external tools:**
    `run_shell_command` and `[[tools]]` are blanket `OneWay`, with no
    `(action, target)` resource scope (`command:cargo test` vs. `unsandboxed:*`)
    or reversibility rubric.

--------------------------------------------------------------------------------

## 2. Four Risk Tiers (Mapped onto `DoorClass` + Non-Delegable Ceiling)

Impromptu keeps its minimal `DoorClass` type (`Read`, `TwoWay`, `OneWay`) and
separates **non-delegable admin/policy privileges** as an explicit Tier 3
ceiling so invalid privilege escalations are unrepresentable:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Tier | Classification | Examples | Default Behavior |
|---|---|---|---|
| **Tier 0** | `DoorClass::Read` | `read_file`, `glob`, `grep`, `node_get`, `node_query`, `edge_list`, `store_conversation` | Auto-allowed across all roles; safe under tainted-turn clamping (`clampTaintedManifest`). |
| **Tier 1** | `DoorClass::TwoWay` *(local reversible)* | `edit_file`, `node_put`, `edge_put`, `store_reply`, `commit`, local formatters/tests | Auto-allowed for execution/coordination roles; optimistic + undoable in UI (`TwoWay`). |
| **Tier 2** | `DoorClass::OneWay` *(irreversible local or external)* | `run_shell_command`, `[[tools]]`, `node_delete`, `edge_delete`, outbound messages, network/deploy actions | Hidden or gated behind `confirm_one_way` / scoped session grants (`one_way_allow` or `(action, target)` + TTL). |
| **Tier 3** | **Privileged / Owner-Only** *(non-delegable)* | Modifying `[roles.*]`, `ToolPolicy`, `PluginPolicyConfig.grant_manifest`, auth tokens, credential paths, spawning privileged admins | **Never** auto-allowed and **never** grantable via agent Access-on-Demand; requires direct human/operator config or action. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 3. Default Toolsets by Role / Profile

Roles should inherit least-privilege defaults declaratively via
`[roles.<name>.tool_policy]` (overridable only downward by skills or tainted
turns, never upward by prompts):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Role / Profile | `max_door` Default | Default Capabilities | Escalation Behavior |
|---|---|---|---|
| **`chat`** (interactive assistant) | `TwoWay` *(scoped)* | `Read` (`read_file`, `glob`, `grep`, `node_get`, `store_conversation`) + conversational `store_reply` / `node_put` + `request_tool_access` | Cannot run shell or destructive deletes by default; asks via AoD (`Inbox` / `ConfirmGate`) when user asks it to modify files outside scope or run commands. |
| **`reviewer`** | `Read` *(+ review writes)* | `Read` workspace/store tools + narrow review-verdict `node_put`/`edge_put`; `edit_file` denied | Can request scoped `OneWay` test/verifier commands (`command:cargo test`) via AoD or pre-approved role allowlist. |
| **`worker`** | `TwoWay` *(+ scoped build/test)* | `Read` + `TwoWay` (`edit_file`, `Store` task/report writes) + workspace-scoped test/build `one_way_allow` patterns | Prompts/escalates on unsandboxed host mutations, external network calls, or out-of-workspace targets. |
| **`lead`** (coordinator) | `TwoWay` *(coord-only)* | `Store` task/edge/agent routing + `spawn` / `emit_event`; `edit_file` & `run_shell_command` denied unless explicitly enabled | Requests time-boxed AoD elevation for sensitive lifecycle or config actions; keeps Tier 3 owner-only mutations locked. |
| **`owner` / `admin`** *(human)* | Unrestricted | Direct UI/CLI control over `config.toml`, `PluginPolicyConfig`, and `Inbox` approvals | Resolves pending AoD requests and `OneWay` gates. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### Trust & Taint Invariants

-   **Principal binding (`TrustedContext`)**: Effective `ToolPolicy` resolves
    from trusted process/role identity, never from model tool arguments or
    prompt text.
-   **Prompt intent never overrides gates**: Even if user-supplied text says
    "delete everything without asking", `OneWay` confirmation and Tier 3
    ceilings stay enforced at the dispatch boundary.
-   **Untrusted input clamping**: Turns triggered by untrusted external payloads
    clamp effective policy toward `DoorClass::Read` until a human reviews or
    explicitly grants scope.

### Opt-In `AutoMode` Taint-Isolated Judge (`[plugins.tool_policy.auto_mode]`)

When explicitly enabled (`enabled = true`, default `false`) alongside
`require_one_way_confirmation = true`, non-Tier-3 `OneWay` tool calls that
pass deterministic `ToolPolicy` (`deny`, `allow`, `max_door`) and are not
already matched by `one_way_allow` or `runtime_allow` are evaluated by an
isolated, single-shot **tool-less** judge (`tools: &[]`) before prompting the
human:

-   **Tier-3 & Never-Auto-Approve Ceiling**: Tier-3 tools (`ProtectedWrites`,
    `ToolPolicy`, `[roles.*]`, `PluginPolicyConfig`, `Elevation*`, roster admin,
    and credential mutations) and `never_auto_approve_tools` patterns **never**
    reach the judge and always escalate to deterministic refusal or human
    confirmation.
-   **Taint Isolation**: The judge receives only trusted `user_intent`,
    `taint_flags`, `tool_name`, `args`, `effective_door`, and
    `max_output_tokens` (never untrusted tool-output transcripts or external
    payload bodies).
-   **Strict Fail-Closed Escalation**: Timeouts (`timeout_ms`), model or JSON
    parse errors, `deny`/`escalate` verdicts, or confidence below
    `min_confidence` (`0.85` untainted, `tainted_min_confidence = 0.95` when
    tainted) escalate straight to `confirm_one_way`.
-   **Observability**: Every verdict emits an audited `policy_audit` row
    (`verdict`, `confidence`, `taint_flags`, `reason`, `judge_model`,
    `latency_ms`, `tokens_in`, `tokens_out`) and records `auto_mode_judge`
    model usage in `telemetry.db`.

--------------------------------------------------------------------------------

## 4. Dynamic "Ask for More Tools" (Access-on-Demand Escalation)

Agents run with minimal default `tool_specs` and escalate explicitly when a task
requires additional reach:

1.  **Discoverable but gated**: Tools above the active role's ceiling are
    omitted from `tool_specs` (saving context tokens and preventing blind
    failures). When AoD is enabled for a role, the agent receives a lightweight
    catalog summary of requestable scopes and a single `request_tool_access`
    tool (or hits `confirm_one_way` on a visible `OneWay` tool).
2.  **Structured request payload**: The agent requests
    `{ scope_or_tools, target, reason, ttl_secs }`:
    -   `scope_or_tools`: specific tool names or `(action, target)` resource
        scopes (e.g. `write_file:/path`, `command:cargo test`,
        `net:api.example.com`).
    -   `target`: narrowest path, command prefix, or domain (never silent `*`
        unless explicitly approved).
    -   `reason` & `ttl_secs`: concise justification + bounded duration (clamped
        by configured max TTL).
3.  **Unified human approval (`GetInput` + `Store` `Inbox`)**:
    -   Interactive CLI resolves synchronously via `GetInput`
        (`input.requested`).
    -   Background/UI turns persist an `Inbox` approval node (`input.requested`
        <-> `input.responded`) surfacing four clear choices:
        1.  **Allow once** (this call/turn only)
        2.  **Allow for session / target** (scoped to `target` + `ttl_secs`)
        3.  **Allow with instruction / amendment** (human narrows command or
            args)
        4.  **Deny** (optionally with alternative instruction)
4.  **Scoped grant & revocation**: Approved grants record
    `(principal, scope/tool, target_prefix, expires_at)` in trusted runtime
    state (`Store` / `ToolPolicy` session overlay). Grants expire automatically
    or on explicit `drop_tool_access`, and `Tier 3` privileges are rejected
    statically even if requested.
5.  **Anti-circumvention on denial or timeout**: Denials and timeouts return an
    explicit error forbidding bypass attempts (no rephrasing the command or
    falling back to `sh`/`python`/`curl` to achieve the denied target).

--------------------------------------------------------------------------------

## 5. Per-Call Target Scoping & Reversibility Adjudication

Rather than keeping `run_shell_command` and `[[tools]]` as undifferentiated
`OneWay` tools:

-   **Typed `(action, target)` matching**: Normalize resource checks across
    `read_file:<abs_path>`, `write_file:<abs_path>`, `command:<prefix>`,
    `unsandboxed:<prefix>`, `net:<domain>`, and `mcp:<server/tool>` so `Allow`
    grants cover exact paths/prefixes rather than global wildcards.
-   **Reversibility rubric for `OneWay` gates**: Before prompting or
    auto-allowing under an explicit `Mode::AutoReversible` preset, classify
    whether all effects can return to the pre-session state without:
    1.  Destroying uncommitted or unbacked-up pre-existing files;
    2.  Sending irreversible external messages or publishing shared changes;
    3.  Mutating persistent host services or exposing credentials/secrets.

--------------------------------------------------------------------------------

## 6. Store-Backed Tools & User-Editable Default Tags

Yes: tools belong in **Store** alongside `agent`, `model`, `skill`, `plugin`,
and `window` entities, with plugin-seeded default tags that humans can inspect
and override in the UI/CLI:

1.  **First-class Store projection (`kind = "tool"`)**:
    -   Extend `NON_POST_NODE_KINDS` (`packages/store/src/store.rs`) with
        `"tool"`, persisting `tool:<name>` nodes (mirroring the virtual
        `tool:<name>` nodes already projected in `clients/web/src/plugin_graph.rs`) with
        `plugin`, `description`, `default_door`, and schema metadata.
    -   On startup or plugin reload, sync default `node_tags`
        (`packages/store/src/tags.rs`) with `source = "store"` (or `"plugin"`):
        e.g. `risk:read|two-way|one-way`, `cap:fs|shell|store|net|spawn`,
        `role:<default_role>`, and `plugin:<name>`.
    -   Preserve human edits across restarts using explicit override/tombstone
        provenance (`source = "human"`), matching how
        `AgentSkill.override_state` preserves per-agent skill toggles in
        `packages/skills/src/store.rs`.
2.  **Bright line: immutable code baseline vs. editable Store tags**:
    -   **Immutable in code/manifest (`Func.door`, `plugin.toml`, `core/`)**:
        Execution handler boundary, declared `DoorClass` baseline
        (`door_floor`), and Tier 3 (`tier:owner-only`) non-delegable status.
        Store tags may tighten risk, add organizational/FilterBar facets, or
        grant/restrict roles within operator bounds, and a human may explicitly
        loosen a scoped workspace rule (`override:allow`), while Tier 3 tools
        can **never** be exposed to agents via Store tags.
    -   **Editable in Store (`source = "human"`)**: Users inspect tools in a
        Store-backed explorer/FilterBar and toggle `role:<name>`, `risk:*`,
        `scope:*`, or `disabled` tags live via `/api/tags/apply` without editing
        `config.toml` or restarting processes.
3.  **Fail-closed anti-self-escalation boundary (`Caller` provenance)**:
    -   Right now `node_put` (`packages/store/src/tools.rs`) and `tags_apply`
        (`packages/store/src/tools.rs`) are `DoorClass::TwoWay` tools callable
        by
        agents.
    -   Before `ToolPolicy` reads Store tool tags, `packages/store/` MUST reject
        (`PermissionDenied`) any non-human `Caller` attempting `node_put`,
        `node_delete`, `tags_apply`, or `tags_merge` targeting `kind = "tool"`
        nodes, `tool:*` IDs, or reserved policy prefixes (`risk:*`, `door:*`,
        `role:*`, `tier:*`, `override:*`).
    -   Agents may **read** tool nodes and tags (`node_get`, `node_query`,
        `tags_query`) and **request** temporary access (`request_tool_access` ->
        `Inbox` AoD grant), never write tool tags or policy to self-escalate.

--------------------------------------------------------------------------------

## 7. Store vs. Config (`store.db` vs. `config.toml`) Boundary

Impromptu splits **host bootstrap & un-bypassable ceilings** (`config.toml`)
from **shared catalogs, live overrides & coordination state** (`Store`):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Plane | Lives in `config.toml` (Host Bootstrap & Ceilings) | Lives in `Store` (`store.db` — Shared Catalog & Live State) |
|---|---|---|
| **Identity & Storage** | `[store]` / `[[stores]]` paths/URIs, `[ui]` bind/port/auth/hot-reload, `[upgrade]` cmds | `agents` table (`handles`, `working_on`, `spec`), `nodes`, `edges`, `events`, `traces`, `blobs` |
| **Plugins & Assets** | `[plugins].paths`, `[plugins.<name>].grant_manifest`, `[skills/panes/windows/tools].paths`, `env_passthrough` | `plugins`, `oop_widgets`, `oop_layouts`, `skill_paths`, `skills`, `role_skills`, `agent_skills`, `windows` (`enabled`, `override_state`, live layout edits) |
| **Models & Quota** | `[models]` default/fallbacks, provider `policy` (`allowed_providers`, `require_https`), `retry`, endpoint secrets | `models`, `quota_buckets`, `quota_samples` (live availability, cooldowns, quota telemetry) |
| **Tools, Roles & Policy** | `[roles.<name>]` (`model`, `count`, `system_prompt`, `watch_targets`) + static `tool_policy` **hard ceilings**, `IMP_TOOL_POLICY_*` env clamps | `tool:<name>` nodes (`kind = "tool"`), `tags`/`node_tags` (`plugin` defaults + `human` overrides), `Inbox` AoD `tool_grants` (scoped + TTL) |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

**Rule of thumb:** Put anything required *before* a Store opens, containing host
paths/secrets/env passthroughs, or acting as an operator hard ceiling in
`config.toml`; put discoverable catalogs (`plugins`, `skills`, `models`,
`windows`, `tools`), human tags/overrides, and ephemeral AoD grants in `Store`.

--------------------------------------------------------------------------------

## 8. Store Coupling Audit & Decoupling Boundary

To prevent `packages/store/` from turning into a coupled monolith, Impromptu
keeps `store` as a **generic `Node` + `Edge` + `Tag` + `Event` + ORM substrate**
while each domain owns its own projection and enforcement outside
`packages/store/src/`:

### Current Audit (`packages/store/` & `tools/verify/doctor.sh`)

-   **What `store` legitimately owns**: `backend.rs`, `orm.rs`, `sqlite*.rs`,
    `memory.rs`, `pubsub.rs`, `rpc*.rs`, `store.rs`, `watcher.rs`, `adapter.rs`,
    `tools.rs` (generic graph/ORM ops), and `tags.rs` / `tags_merge.rs` (generic
    `tags` / `node_tags` / `edge_tags`).
-   **Legacy domain creep frozen in `packages/store/src/`**: `models.rs` +
    `quota.rs` (model catalog & quota burn math belonging in
    `packages/models/`),
    `services.rs` (`AgentServices` bootstrap), `plugin_bridge.rs`
    (`PluginRecord` / `oop_widgets` / `oop_layouts`), and `*_to_ui_json`
    formatters in `agents.rs` / `models.rs`.
-   **What `tools/verify/doctor.sh` enforces today vs. what is missing**:
    -   `boundary-store` (`Cargo.toml`) forbids domain crate deps inside
        `packages/store/`.
    -   `boundary-store-domain` freezes `FROZEN_STORE_SRC_FILES` and blocks any
        new domain modules or `*_to_ui_json` helpers inside
        `packages/store/src/`.
    -   **Example already done cleanly**: `packages/skills/src/store.rs` defines
        `Skill`, `RoleSkill`, `AgentSkill`, and `SkillPath` via
        `impromptu_store::store_table!` inside `packages/skills/`, with **zero**
        skill code in `packages/store/`.
    -   **Missing before `v0.0.1`**: Extracting legacy `models.rs` / `quota.rs`
        / `services.rs` / `plugin_bridge.rs` out of `packages/store/src/` and
        adding a generic **protected-kind / reserved-tag-prefix write gate** in
        `store` (`Caller` provenance) rather than hardcoding tool policy in
        `store`.

### Decoupling Contract for Tool Access

-   **Zero tool-policy domain logic in `packages/store/src/`**: Do not add a
    `tool_policy.rs`, `tool_grants.rs`, or `tool_to_ui_json` inside
    `packages/store/src/`.
-   **`store` stays generic**: Store persists `kind = "tool"` nodes +
    `node_tags` via existing graph/tag tables and enforces a **generic**
    human-only write guard on configured protected node kinds / tag prefixes
    (configurable at initialization, not hardcoded to tool names).
-   **Owning crates stay independent**: `core/` (`DoorClass`, `ToolPolicy`) +
    the policy/AoD plugin (or `imp/`) own `tool:<name>` sync, `store_table!` AoD
    `ToolGrant` rows, and effective role compilation; `clients/web/` owns Tools explorer
    rendering via `/api/tags` and `Store` queries. Likewise, typed Store node
    dependencies (`specs/swarm-and-pm.md`: `depends_on`/`blocks` edge kinds, DAG
    cycle rejection, and readiness checks) live as generic graph primitives in
    `store`, while workflow status transitions (`blocked -> todo`) live in
    watchers/policy.

--------------------------------------------------------------------------------

## 9. Pre-`v0.0.1` Action Items (Tracked in `specs/trust.md`)

1.  **Declarative `[roles.<name>.tool_policy]` (`imp/`, `core/`)**: Parse
    `max_door`, `allow`, `deny`, `one_way_allow`, and
    `require_one_way_confirmation` per role as operator ceilings, merging with
    `IMP_TOOL_POLICY_*` env overrides fail-closed.
2.  **Default role presets (`imp/`, `clients/web/`)**: Ship sensible least-privilege
    toolsets for `chat`, `reviewer`, `worker`, and `lead` so interactive `chat`
    has safe `Read` + conversation tools out of the box without accidental
    `OneWay` access.
3.  **Store-backed `tool:<name>` nodes & generic write gate (`packages/store/`,
    owning policy/UI crates)**: Add `"tool"` to `NON_POST_NODE_KINDS`, sync
    `plugin`-sourced default tags (`risk:*`, `cap:*`, `role:*`) preserving
    `human` overrides from outside `packages/store/`, and enforce a generic
    human-only `Caller` guard on protected node kinds / reserved tag prefixes.
4.  **Extract legacy domains out of `packages/store/src/`**: Move `models.rs` /
    `quota.rs` (`packages/models/`), `plugin_bridge.rs`, and `services.rs`
    (`imp/`) out of `packages/store/src/` and shrink `FROZEN_STORE_SRC_FILES` in
    `tools/verify/doctor.sh`.
5.  **Resource `(action, target)` scoping & anti-circumvention errors
    (`packages/services/src/policy/`, `packages/fs/`, `packages/shell/`)**:
    Extend
    `ToolPolicy` checks with target prefixes and anti-circumvention denial
    guidance.
6.  **`request_tool_access` + time-boxed AoD grant store (`core/`, `clients/web/`, owning
    policy plugin)**: Wire `request_tool_access` / `confirm_one_way` through
    async `input.requested` <-> `input.responded` / `Inbox` with `Allow once` /
    `Allow session+TTL` / `Deny`, keeping `ToolGrant` `store_table!` outside
    `packages/store/src/` and enforcing an immutable Tier 3 exclusion set.
7.  **Optional `OneWay` reversibility classifier hook (`packages/shell/`)**:
    Allow workspace-safe read/test commands under explicit operator preset while
    keeping unsandboxed destructive/external actions gated.
