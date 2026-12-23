---
title: Swarm Coordination, Proactive Pulse & Project Management
status: draft
summary: Multi-agent coordination, PM gates, pulse loop, and flywheel backlog.
updated: 2026-12-22
---

# Swarm Coordination, Proactive Pulse, Flywheel & Project Management

Human-gated roadmap items covering multi-agent `Store` coordination, maintenance
flywheels, proactive pulse loops, and project-management boundaries
(`plugins/swarm/`, `plugins/store/`, `plugins/flywheel/`, `plugins/workspace/`,
`plugins/cron/`, `plugins/services/`, `ui/`).

--------------------------------------------------------------------------------

## Project Management (`Requires human thinking`)

-   **`[P0]` Goal/epic lifecycle & step-DAG binding over a domain-free `Store`
    (`plugins/swarm/`, `plugins/store/`)**: Decide how multi-task goals and
    ordered steps (`goal -> step -> task`) bind onto `Store` `Node`s and `Edge`s
    (`EDGE_KIND_CHILD_OF`, `EDGE_KIND_DEPENDS_ON`, `EDGE_KIND_BLOCKS`) via
    atomic `Precondition` / `CommitOp` CAS (and optional plugin-owned
    `TableSchema` records) while keeping `plugins/store/` strictly domain-free.
    Settle the boundary between deterministic `TaskDag` step-readiness
    projection vs. LLM-assisted goal synthesis, splitting, and progress rollups
    — and whether goal lifecycle policy lives in a thin `plugins/swarm/` plugin
    group or external workflows over `impromptu::spawn` (`specs/workflows.md`).
-   **`[P0]` Edge-case-first task contracts, disjoint path-ownership validation
    & rework-reduction gates (`plugins/swarm/`, `specs/workflows.md`)**
    *(consolidates static disjoint owned-path DAG validation)*: Decide how to
    enforce structured task acceptance contracts (concrete boundary/failure edge
    cases, test oracles, and explicit non-goals) and shift-left rework gates
    across `TaskDag`, `PathLocks`, and `ReviewGate` — weighing prompt/skill
    checklists against deterministic `store.commit.before` / pre-dispatch hooks
    for static disjoint owned-path validation across parallel DAG tasks before
    dispatch, optional pre-coding reviewer sanity checks on complex specs,
    mandatory 30s pre-review self-diff audits, and single-pass `1/1` vs.
    escalated `2/2` approval rules (keeping non-blocking fold-before-submit nits
    from stalling `ReviewGate`).
-   **`[P1]` Autonomous PM capacity/stall sweep & cooldown-bounded escalation
    (`plugins/swarm/`)**: Extend shipped `ActorLiveness`, `PoolCaps`, and opt-in
    `SwarmCapacityWatchdog` (`CapacityWatchdogConfig`,
    `NudgeKind::{Checkpoint, Escalate}`) with reliable stall classification and
    capacity rebalancing — distinguishing healthy long-running `working_silent`
    turns (active builds or tool streams) from genuinely wedged actors,
    enforcing cooldown-bounded checkpoint-then-escalate nudges and automatic
    `EDGE_KIND_WORKING_ON` lease release, and deciding when an autonomous PM
    sweep may re-queue or retire burst workers vs. escalating to a lead or human
    owner.
-   **`[P1]` Human-decision queuing, attention budgeting & cross-goal dependency
    visibility (`plugins/swarm/`, `ui/`)**: Decide how `WakeRouter`,
    `AttentionCap`, and the unified `Inbox` surface human-blocking decisions
    (`waiting_on_you`) alongside cross-goal dependency visibility without
    stalling unrelated autonomous work — covering explicit decision-request
    routing, owner-only vs. delegable escalation tiers, attention/aging budgets
    that keep routine status chatter from burying blocking decisions, and
    cross-goal critical-path rollups ranking which pending human decision
    unblocks the most downstream `TaskDag` work.
-   **`[P2]` Project-management boundary: `plugins/swarm/` primitives vs.
    external PM workflows (`specs/workflows.md`)**: Draw a durable graduation
    boundary between general-purpose OSS coordination primitives in
    `plugins/swarm/` (`TaskDag`, `ReviewGate`, `PoolCaps`, `AttentionCap`,
    `WakeRouter`, `PathLocks`) and team-specific PM policies (triage cadences,
    release-train batching, milestone views, and recurring status digests) that
    stay external scripts/skills over `imp spawn` / `impromptu::spawn` and
    `Store`.

--------------------------------------------------------------------------------

## Multi-Human Collaboration (`Requires human thinking`)

-   **`[P1]` Multi-human channel ACLs, per-actor `reply_policy` & live
    trajectory streaming** *(Source: hosted multi-user workspace)*: If `Store`
    boards expand past single-owner sessions to shared multi-human and
    multi-agent rooms, design channel-level ACLs (`all` vs. `restricted`,
    `owner` / `editor` / `viewer` roles), explicit per-actor `reply_policy`
    (`mentions_only` | `solo_channel` | `all_messages`), and real-time
    structured step/trajectory streaming (`agent_state` trees decoupled from
    storage backend specifics) — while deliberately preserving durable tasks,
    goals, review verdicts, nested threads, and Aux Artifacts over flat chat +
    ephemeral plan files.
-   **`[P2]` Multi-human user model (`plugins/swarm/`, `plugins/store/`,
    `ui/`)**: Decide how multi-human user support should work past single-owner
    sessions and the channel ACLs above — covering `human:<id>` identity and
    attribution, shared vs. per-human ownership, approvals, trust/permissions,
    and coordination alongside agents — and whether to keep it here or under a
    dedicated human-swarm `.md` doc (e.g., `HUMAN_SWARM.md`).

--------------------------------------------------------------------------------

## Malleable Tools & Friction Visibility (`Requires human thinking`)

-   **`[P2]` Curated defaults vs. tools molding to people (`ui/`,
    `plugins/swarm/`)**: Most people prefer a curated experience and do not
    naturally customize, so the thesis that tools should mold to people requires
    a behavior change. Design how to (1) surface friction that otherwise goes
    invisible, (2) make the barrier to removing it visibly and genuinely low,
    and (3) consistently deliver high-taste, reversible changes so speaking up
    feels worthwhile and safe — while balancing papercut accretion (local maxima
    vs. coherent subtraction) and personal molding vs. shared multi-human
    invariants. Nail out-of-the-box onboarding (open question: single sharp
    default vs. guided walkthrough vs. sharp default + a small real "first mold"
    early on) and tasteful, high-signal happy-path nudges so users recognize
    friction exists, feel empowered to change it, and see real change land.

--------------------------------------------------------------------------------

## Proactive Pulse Loop (`Requires human thinking`)

-   **`[P1]` Ambient proactive Pulse design learnings & composition over
    `plugins/{cron,store,services,swarm}`** *(Source: proactive agent & pulse
    landscape survey; extends shipped `Inbox`, deterministic digest triggers,
    and `SourceWatchdog`)*:
    -   *Two-tier triggering & adaptive backoff*: Pair a zero-LLM parallel delta
        collector (`~3-5s` read-only CLI/API probes, deterministic state
        fingerprinting, `<untrusted_data>` payload wrapping) with debounced
        wakeups (`~90s` event bursts + `15m` poll -> `45m` quiet backoff ->
        `60m` idle sleep with `±25%` jitter) rather than firing unconditional
        back-to-back LLM checks (which need empty-run backoff, e.g. `5m` pause
        after 3 sub-`5m` empty checks). Auto-pause after `7d` of user inactivity
        (and check `24h` activity before remote cron runs). Keep the local
        workstation sidecar (fast VCS/worktrees, `90s` debouncing) and an
        optional always-on remote runner (scanning while the workstation sleeps)
        symmetric over the same `Store` digest seam.
    -   *Work-ahead workspace isolation*: Choose explicitly between (a) isolated
        reversible draft worktrees (`prep-<slug>`) that stage patches without
        touching the user's active working tree, (b) a single wiped/synced check
        workspace (low disk, serialized, no persistent drafts), and (c)
        zero-workspace scans that materialize a worktree lazily only when the
        user accepts an action (composed over `plugins/workspace/`).
    -   *Hard read-only sandboxing vs. prompt-only rules*: Prompt-only read-only
        rules fail against prompt injection in untrusted diffs, threads, or
        issues. Route untrusted inputs into tool-sandboxed read-only subagents
        (`no shell`, `no writes`, `no arbitrary MCP`, fail-closed) fed by a
        strict `argv` allowlist in the collector, and gate outbound mutations at
        the send/publish boundary (`AUTONOMOUS_SEND` vs.
        `CONFIRMATION_REQUIRED`, aligned with `DoorClass`, sink-mediation
        permits, and deferred `"prompt-user"` checkpoints).
    -   *Multi-stage editorial gating & noise caps*: Decompose scans into
        `Collector -> Finder -> Blind Reviewer -> Dedup -> Brief` (or workers ->
        policy pre-gate -> unified zero-tool editorial gate) with calibrated
        confidence thresholds (e.g. `>=70` surface, `>=80` ping-only, `>=75`
        update/retire/wake), server-enforced card caps (e.g. max 3 visible / 10
        prepped + per-run and `24h` caps), `24-72h` TTL expiry on unactioned
        items, entity/thread matching so updates attach to existing open threads
        instead of spawning duplicates, and a full-discussion hold gate in
        review copilots before recommending approval.
    -   *Graduated autonomy, review cards & isolated outcome learning*: Default
        to a draft-only copilot tier inside a 5-level autonomy dial (`Inbox`
        **Approve & Run / Done / Snooze / Dismiss** items); capture explicit
        *"Not useful"* dismissal reasons (condensed daily from append-only
        JSONL) and one-click *"Wrong?"* corrections (`pending_rules` ->
        user-approved `## Explicit Rules`) alongside soft implicit signals like
        `opened_without_action` (`30m` after viewing with no follow-through).
        Store pulse dossiers, explicit rules, coverage ledgers, and decision
        logs in an isolated plugin namespace separate from main user memory, and
        tag pulse trajectories so scan noise never pollutes core session memory.
    -   *Open design questions*: (1) Compose Pulse purely as an external
        recipe/skill over `[[cron]]` + `Store` + `Inbox` + `Spawn`, or add a
        thin `plugins/pulse/` crate owning confidence, TTL decay, noise caps,
        and condensed dismissal logs (zero `core/` changes)? (2) Default to
        zero-workspace scans with lazy workspace creation or eager `prep-<slug>`
        draft worktrees? (3) Share `[P1]` async isolated reviewer (`Guardian`)
        machinery for the editorial/policy gate?

--------------------------------------------------------------------------------

## Automatic Maintenance Flywheel & Plugin Hooks (`Requires human thinking`)

-   **`[P0]` Automatic Maintenance Flywheel (demo server, live-store snapshots,
    two-tier programmatic + agentic audits, skill grounding & fixed-point
    stability)** *(see `specs/flywheel.md`)*: Unify the autonomous maintenance
    loop across isolated demo server sync, periodic online-safe live-store
    snapshotting, deterministic + multimodal UI audits, two-tier Code Health
    sweeps, and canonical Visual/Code style evaluation rubrics:
    -   Maintain an isolated demo instance synced to HEAD (atomic frontend +
        release binary staging with rollback and `/readyz` `boot_id` gating)
        backed by periodic `SQLITE_OPEN_READ_ONLY` + `VACUUM INTO` live-store
        snapshots (zero lock contention on primary store, credentials/sockets
        scrubbed, realistic scale & demo overlays preserved).
    -   Pair frequent deterministic checks (DOM/CDP/network,
        `api_truth_consistency`, `<= 100ms` RAIL UI transitions + `<= 16.7ms`
        frame pacing, per-component code health) with periodic holistic sweeps
        (agentic multimodal screenshot/walkthrough inspection + whole-system
        Trust Ring coupling, duplication, and messiness checks), grounded
        directly in canonical Visual/Code style references
        (`plugins/flywheel/skills/`, `skills/review/`,
        `specs/concentric-trust-rings.md`).
    -   Enforce **fixed-point stability** (`0` spurious churn or duplicate
        tickets across unchanged builds/stores, firing only when commits,
        snapshots, or style specs disturb the fixed point) via canonical
        signatures, severity normalization, failed-batch carry-forward, and
        noise-resistant `p50`/`p95` timing gates.
    -   Decide: (1) OSS vs. downstream ops split (generic audit schemas/CLI vs.
        external runners/timers), (2) Ring 3a operator placement & untrusted-UI
        prompt-injection isolation, (3) strictly read-and-file vs. gated
        `TwoWay` auto-remediation, (4) `<= 100ms` screencast timing calibration,
        and (5) live-store snapshot cadence & scrubbing policy.
-   **`[P1]` Maintenance Loops & Plugin Flywheel Hooks** *(`plugins/cron/`,
    `plugins/models/`, `host::plugin`, `Store`)*: Let plugins and capabilities
    keep themselves, their registries/catalogs (e.g., periodic model
    discovery/probing via `models.refresh` / `catalog.delta`), and their cached
    data fresh automatically via shared flywheel/maintenance primitives instead
    of ad-hoc external timers or bespoke daemons:
    -   *Declarative hooks & `plugins/cron/` wiring*: Allow `plugin.toml` and
        `core::Plugin`s to register periodic maintenance hooks (backed by
        `plugins/cron/` + `Source` / `core::emit`) alongside CLI/UI pause and
        on-demand refresh controls.
    -   *Capability vs. policy & budgets*: Keep scheduling and rate-limit policy
        decoupled from capability plugins — per-plugin cadence overrides,
        jitter, exponential backoff, single-flight concurrency locks, and
        token/API budget caps (`QuotaGuard`) so background probes never starve
        active turns.
    -   *Reliability, observability & flywheel feedback*: Enforce idempotent
        runs, fail-closed error handling (preserving last-known-good catalog and
        cached data on transient errors), and `Store` + `Tape` outcome/staleness
        tracking; optionally emit structured flywheel tasks/signals when probes
        detect drift or degradation (dropped/aliased models, broken endpoints,
        or schema skew).
    -   *Decide*: (1) declarative `plugin.toml` schedule hooks vs. explicit
        `plugins/cron/` `Source` + `core::emit` wiring, (2) single-flight lock
        and budget-cap ownership (`plugins/cron/` vs. `QuotaGuard` / `Store`),
        (3) fail-closed last-known-good retention and staleness TTLs, and (4)
        self-healing drift threshold before escalating into a flywheel task.
